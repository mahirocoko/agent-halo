//! Main-thread fixture test. Run with cargo run --example render-smoke -- <output-directory>.
#[cfg(target_os = "macos")]
mod smoke {
    use std::cell::RefCell;
    use std::path::Path;
    use std::rc::Rc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    use halo_system_ui::local_services::*;
    use halo_system_ui::runtime_usage::*;
    use halo_system_ui::usage::*;
    use halo_system_ui::{
        AgentHost, Panel, PanelEvent, PanelPreferences, QuotaMode, SessionTarget, SystemBackend,
        SystemPanels, encode_usage_cache,
    };
    use objc2::rc::Retained;
    use objc2::{MainThreadMarker, MainThreadOnly, msg_send};
    use objc2_app_kit::{
        NSAccessibility, NSApplication, NSBackingStoreType, NSBitmapImageFileType, NSButton,
        NSControlStateValueOff, NSEvent, NSEventModifierFlags, NSEventType, NSResponder,
        NSScrollView, NSScrollerPart, NSTextField, NSView, NSWindow, NSWindowStyleMask,
    };
    use objc2_foundation::{
        NSDate, NSDictionary, NSISO8601DateFormatter, NSPoint, NSRect, NSRunLoop, NSSize, NSString,
    };

    const WEB_PID: i32 = 90101;
    const FIXTURE_PORT: u16 = 49151;

    #[derive(Clone, Copy, Default)]
    enum HttpFixture {
        #[default]
        Web,
        Tcp,
        Failed,
        Omitted,
    }

    #[derive(Default)]
    struct Fixtures {
        controls: Mutex<Vec<LocalServiceControlRequest>>,
        links: Mutex<Vec<String>>,
        released: AtomicBool,
        degraded: AtomicBool,
        http: Mutex<HttpFixture>,
        inventory_failed: AtomicBool,
        slow_inventory: AtomicBool,
        killed: AtomicBool,
    }

    impl SystemBackend for Fixtures {
        fn runtime(&self, targets: Vec<RuntimeUsageTarget>) -> Vec<RuntimeUsageSnapshot> {
            off_main();
            targets
                .into_iter()
                .map(|target| {
                    let ended = target.process_id == 90106;
                    let unavailable = target.process_id == 90105;
                    let metrics = !ended && !unavailable;
                    RuntimeUsageSnapshot {
                        conversation_id: target.conversation_id,
                        process_id: target.process_id,
                        process_start_time_ms: target.expected_start_time_ms,
                        cwd: target.cwd,
                        sampled_at_ms: now_ms(),
                        status: if ended {
                            RuntimeUsageStatus::Missing
                        } else if unavailable {
                            RuntimeUsageStatus::Unavailable
                        } else {
                            RuntimeUsageStatus::Ok
                        },
                        error: unavailable
                            .then_some("Synthetic process metrics unavailable".into()),
                        host: metrics.then_some(RuntimeProcessMetrics {
                            physical_footprint_bytes: 488 * 1024 * 1024,
                            resident_size_bytes: 441 * 1024 * 1024,
                            cpu_percent: None,
                        }),
                        children: metrics.then_some(RuntimeChildMetrics {
                            process_count: 3,
                            physical_footprint_bytes: 2 * 1024 * 1024 * 1024,
                            resident_size_bytes: 510 * 1024 * 1024,
                            cpu_percent: Some(170.0),
                            top_processes: vec![],
                        }),
                    }
                })
                .collect()
        }

        fn services(&self, owners: Vec<LocalServiceOwnerTarget>) -> LocalServicesSnapshot {
            off_main();
            if self.slow_inventory.swap(false, Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(750));
            }

            if self.inventory_failed.load(Ordering::SeqCst) {
                return LocalServicesSnapshot {
                    sampled_at_ms: now_ms(),
                    status: LocalServicesStatus::Error,
                    error: Some("Fixture inventory refresh failed".into()),
                    services: Vec::new(),
                };
            }

            assert!(
                owners.is_empty()
                    || owners
                        .iter()
                        .any(|target| target.source_kind.as_deref() == Some("codexHost")
                            && target.related_conversation_count == Some(2))
            );
            let web = (!self.killed.load(Ordering::SeqCst)).then(|| {
                let mut web = service(WEB_PID, FIXTURE_PORT, "bun");
                if owners.iter().any(|owner| owner.process_id == WEB_PID) {
                    web.control_available = false;
                    web.control_unavailable_reason =
                        Some("New trusted agent host is protected".into());
                }
                web
            });
            let mut agent = service(90102, FIXTURE_PORT + 1, "worker");
            agent.owner = Some(LocalServiceOwner {
                source_kind: Some("codexHost".into()),
                related_conversation_count: 2,
                conversation_id: None,
                project: "Synthetic tests".into(),
                herdr_pane_id: None,
            });
            agent.control_available = false;
            agent.control_unavailable_reason = Some("Agent host is protected".into());
            let other = service(90103, FIXTURE_PORT + 2, "fixture-tcp");
            LocalServicesSnapshot {
                sampled_at_ms: now_ms(),
                status: LocalServicesStatus::Ok,
                error: None,
                services: web.into_iter().chain([agent, other]).collect(),
            }
        }

        fn http_evidence(&self) -> LocalServiceHttpSnapshot {
            off_main();
            let scenario = *self.http.lock().unwrap();
            let evidence = match scenario {
                HttpFixture::Web | HttpFixture::Tcp if self.killed.load(Ordering::SeqCst) => {
                    Vec::new()
                }
                HttpFixture::Web | HttpFixture::Tcp => {
                    let is_web = matches!(scenario, HttpFixture::Web);
                    vec![LocalServiceHttpEvidence {
                        process_id: WEB_PID,
                        bind_address: "127.0.0.1".into(),
                        port: FIXTURE_PORT,
                        kind: if is_web {
                            LocalServiceKind::Http
                        } else {
                            LocalServiceKind::Tcp
                        },
                        web_frontend: is_web,
                        http_title: is_web.then(|| "Fixture web".into()),
                        url: is_web.then(|| format!("http://127.0.0.1:{FIXTURE_PORT}")),
                    }]
                }
                HttpFixture::Omitted => vec![LocalServiceHttpEvidence {
                    process_id: 90103,
                    bind_address: "127.0.0.1".into(),
                    port: FIXTURE_PORT + 2,
                    kind: LocalServiceKind::Http,
                    web_frontend: false,
                    http_title: Some("Fixture sibling HTTP".into()),
                    url: Some(format!("http://127.0.0.1:{}", FIXTURE_PORT + 2)),
                }],
                HttpFixture::Failed => Vec::new(),
            };
            let failed = matches!(scenario, HttpFixture::Failed);
            LocalServiceHttpSnapshot {
                sampled_at_ms: now_ms(),
                status: if failed {
                    LocalServicesStatus::Error
                } else {
                    LocalServicesStatus::Ok
                },
                error: failed.then(|| "Fixture HTTP refresh failed".into()),
                evidence,
            }
        }

        fn usage(&self, provider: UsageProvider) -> Result<UsageSnapshot, String> {
            off_main();
            if provider == UsageProvider::Agy {
                let waited = Instant::now();
                while !self.released.load(Ordering::SeqCst) {
                    assert!(waited.elapsed() < Duration::from_secs(8));
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
            if provider == UsageProvider::Claude {
                return Err("Fixture credentials unavailable".into());
            }
            if provider == UsageProvider::Cursor && self.degraded.load(Ordering::SeqCst) {
                return Err("Fixture direct usage unavailable".into());
            }
            let clock = NSISO8601DateFormatter::new();
            let time = |offset| {
                clock
                    .stringFromDate(&NSDate::dateWithTimeIntervalSinceNow(offset))
                    .to_string()
            };
            let progress = |label: &str, used| UsageMetricLine::Progress {
                label: label.into(),
                used,
                limit: 100.0,
                format: UsageProgressFormat::Percent,
                resets_at: Some(time(5.0 * 3600.0 + 12.0 * 60.0)),
                period_duration_ms: None,
            };
            let mut lines = if provider == UsageProvider::Agy {
                vec![progress("Gemini 5h", 0.0), progress("Gemini Weekly", 100.0)]
            } else {
                vec![progress("Current period", 38.0)]
            };
            lines.extend([
                UsageMetricLine::Text {
                    label: "Credits".into(),
                    value: "Fixture credit balance".into(),
                },
                UsageMetricLine::BarChart {
                    label: "Recent activity".into(),
                    note: None,
                    color: None,
                    points: [("Mon", 9.0), ("Tue", 3.0), ("Wed", 7.0)]
                        .map(|(label, value)| UsageBarChartPoint {
                            label: label.into(),
                            value,
                            value_label: value.to_string(),
                        })
                        .to_vec(),
                },
                UsageMetricLine::Text {
                    label: "Daily Mon".into(),
                    value: "900 tokens".into(),
                },
            ]);
            Ok(UsageSnapshot {
                provider_id: provider,
                display_name: format!("{provider:?}"),
                plan: Some("Fixture plan".into()),
                fetched_at: time(0.0),
                lines,
            })
        }

        fn control(&self, request: LocalServiceControlRequest) -> LocalServiceControlResult {
            off_main();
            assert_eq!(
                (
                    request.process_id,
                    request.process_start_time_ms,
                    request.bind_address.as_str(),
                    request.port
                ),
                (WEB_PID, 1000, "127.0.0.1", FIXTURE_PORT)
            );
            let mut controls = self.controls.lock().unwrap();
            let (status, signal, still_listening) = match request.mode {
                LocalServiceControlMode::Stop => {
                    assert!(controls.is_empty());
                    (
                        LocalServiceControlStatus::StillRunning,
                        LocalServiceSignal::Sigterm,
                        true,
                    )
                }
                LocalServiceControlMode::ForceKill => {
                    assert_eq!(controls.len(), 1);
                    self.killed.store(true, Ordering::SeqCst);
                    (
                        LocalServiceControlStatus::Killed,
                        LocalServiceSignal::Sigkill,
                        false,
                    )
                }
            };
            let result = LocalServiceControlResult {
                process_id: request.process_id,
                bind_address: request.bind_address.clone(),
                port: request.port,
                status,
                signal: Some(signal),
                still_listening,
                error: None,
            };
            controls.push(request);
            result
        }

        fn open(&self, url: &str) -> Result<(), String> {
            off_main();
            assert_eq!(url, format!("http://127.0.0.1:{FIXTURE_PORT}"));
            self.links.lock().unwrap().push(url.to_owned());
            Ok(())
        }
    }

    fn now_ms() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64
    }

    fn off_main() {
        assert!(MainThreadMarker::new().is_none());
    }

    fn service(pid: i32, port: u16, name: &str) -> LocalService {
        LocalService {
            process_id: pid,
            process_start_time_ms: Some(1000),
            process_name: name.into(),
            parent_process_id: Some(90200),
            parent_process_name: Some("fixture-parent".into()),
            executable_path: Some("/fixture/bin/sample".into()),
            user_id: Some(1000),
            physical_footprint_bytes: Some(80 * 1024 * 1024),
            resident_size_bytes: Some(72 * 1024 * 1024),
            bind_address: "127.0.0.1".into(),
            port,
            kind: LocalServiceKind::Tcp,
            web_frontend: false,
            http_title: None,
            url: None,
            cwd: Some("/fixture/workspace".into()),
            owner: None,
            control_available: true,
            control_unavailable_reason: None,
        }
    }

    fn target(pid: i32, id: &str, last_activity_ms: u64) -> SessionTarget {
        SessionTarget {
            conversation_id: id.into(),
            event_id: format!("event-{id}"),
            process_id: pid,
            started_at_ms: 1000,
            cwd: Some("/fixture/workspace".into()),
            project: match pid {
                90105 => "Fixture unavailable",
                90106 => "Fixture ended",
                _ => "Fixture shared host",
            }
            .into(),
            host: AgentHost::Codex,
            last_activity_ms,
            quiet: false,
        }
    }

    fn frame(width: f64, height: f64) -> NSRect {
        NSRect::new(NSPoint::ZERO, NSSize::new(width, height))
    }

    fn descendants(root: &NSView) -> Vec<Retained<NSView>> {
        let mut nodes = Vec::new();
        for view in root.subviews().iter() {
            nodes.extend(descendants(&view));
            nodes.push(view);
        }
        nodes
    }

    fn label(root: &NSView, value: &str) -> bool {
        descendants(root)
            .into_iter()
            .filter_map(|view| view.downcast::<NSTextField>().ok())
            .any(|view| view.stringValue().to_string().contains(value))
    }

    fn button(root: &NSView, value: &str) -> Option<Retained<NSButton>> {
        descendants(root)
            .into_iter()
            .filter_map(|view| view.downcast::<NSButton>().ok())
            .find(|button| {
                button.title().to_string() == value
                    || button
                        .accessibilityLabel()
                        .is_some_and(|label| label.to_string() == value)
            })
    }

    fn click(root: &NSView, value: &str) {
        let button = button(root, value).unwrap_or_else(|| panic!("Button {value:?} missing"));
        assert!(button.isEnabled(), "Button {value:?} disabled");
        // SAFETY: Fixture owns the button's window and AppKit performs its normal target action.
        unsafe {
            button.performClick(None);
        }
    }

    fn usage_divider(root: &NSView) -> Retained<NSView> {
        descendants(root)
            .into_iter()
            .find(|view| {
                view.accessibilityIdentifier()
                    .is_some_and(|id| id.to_string() == "Resize Codex and Antigravity cards")
            })
            .expect("Usage board splitter")
    }

    fn provider_scroll(root: &NSView, name: &str) -> Retained<NSScrollView> {
        descendants(root)
            .into_iter()
            .filter_map(|view| view.downcast::<NSScrollView>().ok())
            .find(|scroll| {
                descendants(scroll)
                    .into_iter()
                    .filter_map(|view| view.downcast::<NSTextField>().ok())
                    .any(|field| field.stringValue().to_string() == name)
            })
            .expect("provider scroll view")
    }

    fn scroll_to(scroll: &NSScrollView, y: f64) {
        let clip = scroll.contentView();
        let requested = NSRect::new(NSPoint::new(0.0, y), clip.bounds().size);
        clip.scrollToPoint(clip.constrainBoundsRect(requested).origin);
        scroll.reflectScrolledClipView(&clip);
    }

    fn scroll_key(window: &NSWindow, code: u16, character: u32) {
        let characters = NSString::from_str(&char::from_u32(character).unwrap().to_string());
        let event = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
            NSEventType::KeyDown, NSPoint::ZERO, NSEventModifierFlags::empty(), 0.0,
            window.windowNumber(), None, &characters, &characters, false, code,
        ).expect("synthetic AppKit scroll key");
        window.sendEvent(&event);
    }

    fn check_usage_scroll_keys(window: &NSWindow, system: &SystemPanels, tray: &NSScrollView) {
        let visible = || tray.documentVisibleRect();
        let height = visible().size.height;
        let bottom = tray
            .documentView()
            .expect("Usage document")
            .bounds()
            .size
            .height
            - height;
        assert!(
            bottom > height,
            "The fixture needs more than one page of overflow"
        );

        assert!(system.focus_active_panel(false));
        for _ in 0..32 {
            if !system.advance_panel_focus(false) {
                break;
            }
        }
        let last = window.firstResponder().expect("last tabbed action");
        let before = visible().origin.y;
        assert!(
            before > 0.0 && before < bottom,
            "Tab offset {before}, bottom {bottom}"
        );

        let assert_key = |code, character, offset: f64, first: &NSResponder| {
            scroll_key(window, code, character);
            let actual = visible().origin.y;
            assert!(
                (actual - offset).abs() < 0.01,
                "Key {code} reached {actual}, expected {offset}"
            );
            assert_eq!(window.firstResponder().as_deref(), Some(first));
        };
        assert_key(121, 0xf72d, (before + height).min(bottom), &last); // Page Down
        assert_key(119, 0xf72b, bottom, &last); // End
        assert_key(126, 0xf700, bottom - 40.0, &last); // Up
        assert_key(125, 0xf701, bottom, &last); // Down
        assert_key(116, 0xf72c, (bottom - height).max(0.0), &last); // Page Up
        assert_key(115, 0xf729, 0.0, &last); // Home
        assert_key(125, 0xf701, 40.0, &last); // Down from top

        assert!(system.focus_active_panel(false));
        let toolbar = window.firstResponder().expect("first toolbar action");
        assert_ne!(toolbar, last);
        assert_key(119, 0xf72b, bottom, &toolbar);
        assert_key(115, 0xf729, 0.0, &toolbar);
        println!(
            "Usage keyboard scrolls from Tab offset {before:.0} to bottom {bottom:.0} and back to 0 with focus preserved"
        );
    }

    fn check_compact(root: &NSView, expected_overview: &str, expected_detail: &str) {
        let scrolls: Vec<_> = descendants(root)
            .into_iter()
            .filter_map(|node| node.downcast::<NSScrollView>().ok())
            .collect();
        assert_eq!(scrolls.len(), 1, "Compact board owns one tray scroller");
        let tray = &scrolls[0];
        let doc = tray.documentView().expect("tray document");
        let cards: Vec<_> = doc.subviews().iter().collect();
        assert_eq!(cards.len(), 2);
        assert_eq!(
            cards[0].accessibilityIdentifier().unwrap().to_string(),
            expected_overview
        );
        assert_eq!(
            cards[1].accessibilityIdentifier().unwrap().to_string(),
            expected_detail
        );
        assert_eq!(cards[0].frame().size.width, root.bounds().size.width);
        assert_eq!(cards[1].frame().size.width, root.bounds().size.width);
        assert!(cards[0].frame().size.height >= 210.0 && cards[1].frame().size.height >= 420.0);
        assert!(cards[1].frame().origin.y >= cards[0].frame().size.height);
        assert!(tray.hasVerticalScroller() && !tray.hasHorizontalScroller());
        scroll_to(tray, 200.0);
        assert_eq!(tray.documentVisibleRect().origin, NSPoint::new(0.0, 200.0));
        scroll_to(tray, 0.0);
        assert_eq!(tray.documentVisibleRect().origin, NSPoint::ZERO);
    }

    fn pump() {
        NSRunLoop::currentRunLoop().runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(0.025));
    }

    fn wait_for(message: &str, condition: impl Fn() -> bool) {
        let start = Instant::now();
        while !condition() {
            assert!(
                start.elapsed() < Duration::from_secs(6),
                "Timed out waiting for {message}"
            );
            pump();
        }
    }

    fn mount(window: &NSWindow, system: &SystemPanels, panel: Panel, width: f64, height: f64) {
        window.setContentSize(NSSize::new(width, height));
        window.setContentView(Some(system.view(panel)));
        system.layout(panel, frame(width, height));
        system.set_active(Some(panel));
    }

    fn capture(root: &NSView, path: &Path, name: &str) {
        let bounds = root.bounds();
        let bitmap = root
            .bitmapImageRepForCachingDisplayInRect(bounds)
            .expect("AppKit bitmap");
        root.cacheDisplayInRect_toBitmapImageRep(bounds, &bitmap);
        let size = (bitmap.pixelsWide(), bitmap.pixelsHigh());
        assert!(size.0 >= bounds.size.width as isize && size.1 >= bounds.size.height as isize);
        let png = unsafe {
            bitmap.representationUsingType_properties(
                NSBitmapImageFileType::PNG,
                &NSDictionary::new(),
            )
        }
        .unwrap();
        assert!(png.length() > 4000, "Screenshot is blank");
        std::fs::write(path.join(format!("{name}.png")), png.to_vec()).unwrap();
        println!("{name}: {}×{} PNG ({} bytes)", size.0, size.1, png.length());
    }

    pub fn run() {
        let mtm = MainThreadMarker::new().unwrap();
        let _app = NSApplication::sharedApplication(mtm);
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                frame(668.0, 378.0),
                NSWindowStyleMask::Borderless,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        // SAFETY: The fixture owns a strong window reference and does not rely on close ownership.
        unsafe {
            window.setReleasedWhenClosed(false);
        }
        window.setBackgroundColor(Some(&halo_design::paint::color(
            halo_design::tokens::SHELL_BG,
            1.0,
        )));
        let output = std::path::PathBuf::from(
            std::env::args_os()
                .nth(1)
                .expect("output directory required"),
        );
        std::fs::create_dir_all(&output).unwrap();
        let fixtures = Arc::new(Fixtures::default());
        let events = Rc::new(RefCell::new(Vec::new()));
        let delivered = events.clone();
        let system = SystemPanels::with_backend(
            mtm,
            fixtures.clone(),
            PanelPreferences::default(),
            move |event| delivered.borrow_mut().push(event),
        );

        let targets = vec![
            target(90100, "shared-new", 5),
            target(90100, "shared-old", 4),
            target(90105, "unavailable", 3),
            target(90106, "ended", 2),
        ];
        mount(&window, &system, Panel::Services, 660.0, 372.0);
        let services = system.view(Panel::Services);
        let expand = format!("Expand Fixture web service details on port {FIXTURE_PORT}");
        wait_for("listener observation before trusted targets", || {
            button(services, &expand).is_some()
        });
        click(services, &expand);
        assert!(label(services, "Waiting for trusted session identities"));
        assert!(button(services, "Stop process…").is_none());
        assert!(!system.cancel_active_confirmation());
        assert!(fixtures.controls.lock().unwrap().is_empty());
        system.set_session_targets(Vec::new());
        wait_for(
            "trusted empty population permits an eligible freshly sampled listener",
            || button(services, "Stop process…").is_some_and(|button| button.isEnabled()),
        );
        click(services, "Stop process…");
        system.clear_session_targets();
        assert!(button(services, "Stop process").is_none());
        assert!(button(services, "Stop process…").is_none());
        assert!(fixtures.controls.lock().unwrap().is_empty());
        let collapse = ["Fixture web", "bun"]
            .map(|name| format!("Collapse {name} service details on port {FIXTURE_PORT}"));
        let action = collapse
            .iter()
            .find(|label| button(services, label).is_some())
            .expect("expanded fixture listener");
        click(services, action);

        system.set_session_targets(targets.clone());
        mount(&window, &system, Panel::Runtime, 660.0, 372.0);
        let runtime = system.view(Panel::Runtime);
        wait_for("Runtime sample", || {
            label(runtime, "170%") && label(runtime, "1 ended hidden")
        });
        assert!(label(runtime, "Shared by 2 conversations"));
        assert!(label(runtime, "Codex"));
        assert!(!label(runtime, "shared-new"));
        assert!(button(runtime, "Stop process…").is_none());
        capture(runtime, &output, "runtime");
        click(
            runtime,
            "Hide unavailable runtime row for Fixture unavailable",
        );
        assert!(!label(runtime, "Fixture unavailable"));
        click(runtime, "Refresh Runtime");
        wait_for("unhidden unavailable Runtime row", || {
            label(runtime, "Fixture unavailable")
        });

        mount(&window, &system, Panel::Runtime, 590.0, 372.0);
        check_compact(runtime, "Runtime", "Process pressure");
        capture(runtime, &output, "runtime-compact");
        let services_ready = || {
            label(services, "Detected web frontends")
                && label(services, "Agent services")
                && label(services, "Other listeners")
                && button(services, "Refresh Services").is_some_and(|button| button.isEnabled())
        };
        mount(&window, &system, Panel::Services, 590.0, 372.0);
        wait_for("compact Services groups", services_ready);
        check_compact(services, "Services", "Listening services");
        capture(services, &output, "services-compact");
        mount(&window, &system, Panel::Services, 660.0, 372.0);
        wait_for("wide Services groups", services_ready);
        capture(services, &output, "services-wide");
        fixtures.slow_inventory.store(true, Ordering::SeqCst);
        click(services, "Refresh Services");
        assert!(label(services, "Refreshing…"));
        capture(services, &output, "services-refreshing");
        wait_for("refresh returns the eligible listener", || {
            button(services, "Refresh Services").is_some_and(|button| button.isEnabled())
        });
        let open_label = format!("Open Fixture web on port {FIXTURE_PORT}");
        for scenario in [HttpFixture::Failed, HttpFixture::Omitted] {
            *fixtures.http.lock().unwrap() = scenario;
            let stale_open = button(services, &open_label).expect("Open from previous HTTP sample");
            click(services, "Refresh Services");
            // SAFETY: Dispatch through a retained button from the retired view hierarchy.
            unsafe {
                stale_open.performClick(None);
            }
            wait_for("replacement HTTP sample completed", || {
                button(services, "Refresh Services").is_some_and(|button| button.isEnabled())
            });
            assert!(
                button(services, &open_label).is_none(),
                "old HTTP evidence must not keep the browser action"
            );
            assert!(!label(services, "Detected web frontends"));
            assert!(
                button(
                    services,
                    &format!("Expand bun service details on port {FIXTURE_PORT}")
                )
                .is_some()
            );
            assert!(
                fixtures.links.lock().unwrap().is_empty(),
                "A previous button must not open during refresh"
            );
            if matches!(scenario, HttpFixture::Failed) {
                assert!(label(services, "Fixture HTTP refresh failed"));
                capture(services, &output, "services-http-failed");
            } else {
                assert!(
                    button(
                        services,
                        &format!("Open Fixture sibling HTTP on port {}", FIXTURE_PORT + 2)
                    )
                    .is_some()
                );
                capture(services, &output, "services-http-partial");
            }
            *fixtures.http.lock().unwrap() = HttpFixture::Web;
            click(services, "Refresh Services");
            wait_for("a later positive HTTP sample restores Open", || {
                button(services, &open_label).is_some()
            });
        }
        fixtures.inventory_failed.store(true, Ordering::SeqCst);
        click(services, "Refresh Services");
        wait_for(
            "failed inventory keeps listeners but clears old HTTP details",
            || label(services, "Fixture inventory refresh failed"),
        );
        assert!(button(services, &open_label).is_none());
        assert!(!label(services, "Detected web frontends"));
        assert!(
            button(
                services,
                &format!("Expand bun service details on port {FIXTURE_PORT}")
            )
            .is_some()
        );
        fixtures.inventory_failed.store(false, Ordering::SeqCst);
        click(services, "Refresh Services");
        wait_for("successful inventory and HTTP refresh restore Open", || {
            button(services, &open_label).is_some()
        });

        *fixtures.http.lock().unwrap() = HttpFixture::Tcp;
        click(services, "Refresh Services");
        wait_for(
            "fresh TCP evidence removes the stale web group and browser action",
            || {
                button(services, "Refresh Services").is_some_and(|button| button.isEnabled())
                    && !label(services, "Detected web frontends")
                    && button(
                        services,
                        &format!("Open Fixture web on port {FIXTURE_PORT}"),
                    )
                    .is_none()
                    && button(
                        services,
                        &format!("Expand bun service details on port {FIXTURE_PORT}"),
                    )
                    .is_some()
            },
        );
        *fixtures.http.lock().unwrap() = HttpFixture::Web;
        click(services, "Refresh Services");
        wait_for("web evidence returns", || {
            button(services, &open_label).is_some()
        });
        assert!(system.focus_active_panel(false));
        assert!(system.focus_is_in_active_panel());
        let desired = button(services, &open_label).unwrap();
        for _ in 0..20 {
            if window.firstResponder().as_deref() == Some(&****desired) {
                break;
            }
            assert!(system.advance_panel_focus(false));
        }
        assert_eq!(window.firstResponder().as_deref(), Some(&****desired));
        let enter = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
            NSEventType::KeyDown, NSPoint::ZERO, NSEventModifierFlags::empty(), 0.0, window.windowNumber(),
            None, objc2_foundation::ns_string!(""), objc2_foundation::ns_string!(""), false, 36,
        ).expect("synthetic Return");
        // SAFETY: The offscreen fixture sends the standard AppKit keyboard event to its focused button.
        let _: () = unsafe { msg_send![&desired, keyDown: &*enter] };
        assert!(system.focus_active_panel(true));
        assert!(!system.advance_panel_focus(false));
        assert!(system.advance_panel_focus(true));
        wait_for("synthetic open", || {
            fixtures.links.lock().unwrap().len() == 1
        });
        click(
            services,
            &format!("Expand worker service details on port {}", FIXTURE_PORT + 1),
        );
        assert!(label(services, "Agent host is protected"));
        assert!(button(services, "Stop process…").is_none());
        click(
            services,
            &format!("Expand Fixture web service details on port {FIXTURE_PORT}"),
        );
        click(services, "Stop process…");
        assert!(label(services, "This ends every listener"));
        let cancel = button(services, "Cancel").unwrap();
        assert!(cancel.acceptsFirstResponder());
        assert_eq!(window.firstResponder().as_deref(), Some(&****cancel));
        capture(services, &output, "services-confirmation");
        assert!(system.cancel_active_confirmation());
        assert!(system.focus_is_in_active_panel());
        assert!(button(services, "Cancel").is_none());
        assert!(fixtures.controls.lock().unwrap().is_empty());

        click(services, "Stop process…");
        let mut now_protected = targets.clone();
        now_protected.push(target(WEB_PID, "newly-protected", 6));
        system.set_session_targets(now_protected);
        assert!(button(services, "Stop process").is_none());
        wait_for("protected host revalidation", || {
            label(services, "New trusted agent host is protected")
        });
        assert!(fixtures.controls.lock().unwrap().is_empty());
        system.set_session_targets(targets);
        wait_for("fresh eligible identity", || {
            button(services, "Stop process…").is_some_and(|button| button.isEnabled())
        });
        click(services, "Stop process…");
        click(services, "Stop process");
        wait_for("graceful failure and exact force offer", || {
            button(services, "Force kill…").is_some_and(|b| b.isEnabled())
        });
        assert!(label(services, "Process did not stop."));
        click(services, "Force kill…");
        assert!(label(services, "Unsaved work may be lost"));
        click(services, "Force kill");
        wait_for("synthetic force result", || {
            label(services, "Process force killed")
        });
        assert_eq!(fixtures.controls.lock().unwrap().len(), 2);
        assert!(
            button(
                services,
                &format!("Open Fixture web on port {FIXTURE_PORT}")
            )
            .is_none()
        );
        capture(services, &output, "services");

        mount(&window, &system, Panel::Usage, 668.0, 345.0);
        let usage = system.view(Panel::Usage);
        wait_for("independent loading, error, and quota", || {
            label(usage, "Checking…")
                && label(usage, "Fetching latest usage")
                && label(usage, "Fixture credentials unavailable")
                && label(usage, "62% left")
        });
        fixtures.released.store(true, Ordering::SeqCst);
        wait_for("Agy quota groups", || {
            label(usage, "Gemini models")
                && label(usage, "Claude and GPT models")
                && label(usage, "Blocked by weekly limit")
        });
        fixtures.degraded.store(true, Ordering::SeqCst);
        click(usage, "Refresh usage");
        wait_for("last-good Cursor state", || {
            label(usage, "Outdated") && label(usage, "Fixture direct usage unavailable")
        });
        assert!(label(usage, "62% left"));
        capture(usage, &output, "usage");
        let agy_scroll = provider_scroll(usage, "Antigravity");
        let cursor_scroll = provider_scroll(usage, "Cursor");
        scroll_to(&agy_scroll, 27.0);
        scroll_to(&cursor_scroll, 55.0);
        assert_eq!(agy_scroll.documentVisibleRect().origin.y, 27.0);
        assert!(cursor_scroll.documentVisibleRect().origin.y > 27.0);
        let divider = usage_divider(usage);
        // SAFETY: The native splitter implements this Cocoa accessibility action.
        let changed: bool = unsafe { msg_send![&divider, accessibilityPerformIncrement] };
        assert!(changed && system.preferences().usage_widths[0] > 0.25);
        assert_eq!(
            provider_scroll(usage, "Antigravity")
                .documentVisibleRect()
                .origin
                .y,
            27.0
        );
        assert!(
            provider_scroll(usage, "Cursor")
                .documentVisibleRect()
                .origin
                .y
                > 27.0
        );
        let before = system.preferences().usage_widths[0];
        let split = usage_divider(usage);
        let arrow = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
            NSEventType::KeyDown, NSPoint::ZERO, NSEventModifierFlags::empty(), 0.0, window.windowNumber(),
            None, objc2_foundation::ns_string!(""), objc2_foundation::ns_string!(""), false, 124,
        ).expect("synthetic arrow");
        // SAFETY: This offscreen NSView implements keyDown: with the AppKit NSEvent signature.
        let _: () = unsafe { msg_send![&split, keyDown: &*arrow] };
        assert!(system.preferences().usage_widths[0] > before);

        let before = system.preferences().usage_widths[0];
        let split = usage_divider(usage);
        let start = split.frame().origin.x;
        let mouse = |kind, x| {
            NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
            kind, NSPoint::new(x, 80.0), NSEventModifierFlags::empty(), 0.0, window.windowNumber(),
            None, 1, 1, 1.0,
        ).expect("synthetic pointer event")
        };
        let down = mouse(NSEventType::LeftMouseDown, start);
        let drag = mouse(NSEventType::LeftMouseDragged, start + 8.0);
        let up = mouse(NSEventType::LeftMouseUp, start + 8.0);
        // SAFETY: The detached fixture window receives these private test events on its AppKit splitter.
        unsafe {
            let _: () = msg_send![&split, mouseDown: &*down];
            let _: () = msg_send![&split, mouseDragged: &*drag];
            assert!(split.frame().origin.x > start);
            let _: () = msg_send![&split, mouseUp: &*up];
        }
        assert!(system.preferences().usage_widths[0] > before);

        click(usage, "Usage settings");
        click(usage, "Used");
        click(usage, "Cursor");
        let settings = system.preferences();
        assert_eq!(settings.usage.quota, QuotaMode::Used);
        assert!(!settings.usage_visible[3]);
        assert!(events.borrow().iter().any(
            |event| matches!(event, PanelEvent::PreferencesChanged(prefs) if prefs == &settings)
        ));
        click(usage, "Back to Usage");
        assert!(!label(usage, "Cursor"));
        assert!(label(usage, "38% used"));
        system.set_active(None);
        mount(&window, &system, Panel::Runtime, 660.0, 372.0);
        mount(&window, &system, Panel::Usage, 385.0, 320.0);
        assert!(label(usage, "38% used") && !label(usage, "Cursor"));
        assert!(descendants(usage).into_iter().all(|view| {
            !view
                .accessibilityIdentifier()
                .is_some_and(|id| id.to_string().starts_with("Resize "))
        }));
        let scrolls: Vec<_> = descendants(usage)
            .into_iter()
            .filter_map(|view| view.downcast::<NSScrollView>().ok())
            .collect();
        assert_eq!(scrolls.len(), 1, "Narrow Usage owns one tray scroller");
        let tray = &scrolls[0];
        assert!(tray.hasVerticalScroller() && !tray.hasHorizontalScroller());
        assert!(!tray.autohidesScrollers());
        assert_eq!(tray.documentVisibleRect().origin, NSPoint::ZERO);
        let doc = tray.documentView().expect("usage tray document");
        assert!(
            doc.frame().size.width == usage.bounds().size.width
                && doc.frame().size.width == tray.contentSize().width,
            "usage document width {} exceeds viewport {}",
            doc.frame().size.width,
            tray.contentSize().width,
        );
        scroll_to(tray, 200.0);
        assert_eq!(tray.documentVisibleRect().origin, NSPoint::new(0.0, 200.0));
        scroll_to(tray, 0.0);
        let rail = tray.verticalScroller().expect("native tray rail");
        let role = rail.accessibilityRole().expect("native scroll role");
        // SAFETY: AppKit exports an immutable process-lifetime accessibility role.
        assert_eq!(&*role, unsafe {
            objc2_app_kit::NSAccessibilityScrollBarRole
        });
        assert!(rail.frame().origin.x < doc.frame().size.width);
        let top_knob = rail.rectForPart(NSScrollerPart::Knob);
        assert!(top_knob.size.height > 0.0);
        scroll_to(tray, 200.0);
        assert_ne!(rail.rectForPart(NSScrollerPart::Knob), top_knob);
        scroll_to(tray, 0.0);
        check_usage_scroll_keys(&window, &system, tray);
        capture(usage, &output, "usage-narrow");

        let mut single_provider = settings.clone();
        single_provider.usage_visible = [true, false, false, false];
        system.apply_preferences(single_provider);
        mount(&window, &system, Panel::Usage, 385.0, 225.0);
        let single_tray = descendants(usage)
            .into_iter()
            .find_map(|view| view.downcast::<NSScrollView>().ok())
            .expect("single-provider tray");
        assert!(system.focus_active_panel(false));
        let focus = window.firstResponder();
        scroll_key(&window, 119, 0xf72b);
        let bottom = single_tray.documentView().unwrap().bounds().size.height
            - single_tray.documentVisibleRect().size.height;
        assert!(bottom > 0.0);
        assert_eq!(single_tray.documentVisibleRect().origin.y, bottom);
        scroll_key(&window, 115, 0xf729);
        assert_eq!(single_tray.documentVisibleRect().origin.y, 0.0);
        assert_eq!(window.firstResponder(), focus);
        system.apply_preferences(settings.clone());

        system.set_active(None);
        let cached = events
            .borrow()
            .iter()
            .find_map(|event| match event {
                PanelEvent::UsageUpdated(snapshot)
                    if snapshot.provider_id == UsageProvider::Codex =>
                {
                    Some(encode_usage_cache(snapshot).expect("encode provider snapshot"))
                }
                _ => None,
            })
            .expect("successful Codex event");
        let restored = SystemPanels::with_backend(mtm, fixtures.clone(), settings, |_| {});
        restored
            .seed_usage_cache(&cached)
            .expect("restore provider snapshot");
        mount(&window, &restored, Panel::Usage, 668.0, 392.0);
        let restored_view = restored.view(Panel::Usage);
        assert!(label(restored_view, "Outdated"));
        assert!(label(restored_view, "38% used"));
        click(restored_view, "Usage settings");
        assert_eq!(
            button(restored_view, "Cursor").unwrap().state(),
            NSControlStateValueOff
        );
        assert!(restored.preferences().usage_widths[0] > 0.25);
        capture(restored_view, &output, "usage-settings");
        restored.set_active(None);
        fixtures.degraded.store(false, Ordering::SeqCst);
        let hidden_events = Rc::new(RefCell::new(Vec::new()));
        let received = hidden_events.clone();
        let hidden = SystemPanels::with_backend(
            mtm,
            fixtures.clone(),
            PanelPreferences::default(),
            move |event| received.borrow_mut().push(event),
        );
        hidden.set_usage_polling(true);
        wait_for("Cursor refresh while the shell has no active board", || {
            hidden_events.borrow().iter().any(|event| {
            matches!(event, PanelEvent::UsageUpdated(snapshot) if snapshot.provider_id == UsageProvider::Cursor)
        })
        });

        println!(
            "PASS: compact trays, failed and partial HTTP refresh recovery, refreshed web classification, trusted-target gating, keyboard and Escape, confirmed Stop/Force, and dated Usage cache restoration"
        );
    }
}

#[cfg(target_os = "macos")]
fn main() {
    smoke::run();
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("AppKit render smoke requires macOS");
}
