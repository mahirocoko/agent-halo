//! Isolated AppKit smoke using only protocol-v2 fixture events.

#[cfg(target_os = "macos")]
mod smoke {
    use std::{cell::RefCell, path::Path, rc::Rc};

    use halo_core::{PresenceStore, presence::SessionStatus, protocol::Event};
    use halo_sessions_ui::{CompletedScope, SessionAction, SessionNotice, SessionsView};
    use objc2::{MainThreadMarker, MainThreadOnly, rc::Retained};
    use objc2_app_kit::{
        NSAccessibility, NSApplication, NSBackingStoreType, NSBitmapImageFileType, NSControl,
        NSFont, NSScrollView, NSTextAlignment, NSTextField, NSView, NSWindow, NSWindowStyleMask,
    };
    use objc2_foundation::{NSDictionary, NSPoint, NSRect, NSSize, NSString};
    use serde_json::{Value, json};

    const NOW: i64 = 1_797_002_720_000;
    const FIXTURE_PET: &str = "◆";

    fn event(
        id: &str,
        session: &str,
        project: &str,
        timestamp: &str,
        kind: &str,
        data: Value,
    ) -> Event {
        let mut event = json!({
            "version": 2, "id": id, "timestamp": timestamp, "type": kind, "data": data,
            "agentName": "Synthetic agent", "conversationId": session,
            "cwd": format!("/fixtures/workspaces/{project}"), "model": "fixture/sol"
        });
        if session == "pi:main" {
            event["agentId"] = json!(session);
            event["agentName"] = json!("Pi");
        }
        if session == "question" {
            event["runtime"] = json!({
                "sourcePid": 42088, "sourceStartedAtMs": NOW - 10_000, "sourceKind": "codexHost",
                "herdr": {
                    "socketPath": "/tmp/halo-fixture.sock", "paneId": "pane-fixture",
                    "sourcePid": 42088, "sourceStartedAtMs": NOW - 10_000
                }
            });
        }
        serde_json::from_value(event).unwrap()
    }

    fn stopped(id: &str, session: &str, project: &str, timestamp: &str) -> Event {
        event(
            id,
            session,
            project,
            timestamp,
            "turn_complete",
            json!({
                "hookEventName": "Stop", "source": "fixture", "message": "Fixture work complete"
            }),
        )
    }

    fn attention(id: &str, session: &str, project: &str, timestamp: &str, kind: &str) -> Event {
        event(
            id,
            session,
            project,
            timestamp,
            "attention_requested",
            json!({
                "hookEventName": "Notification", "source": "fixture", "kind": kind
            }),
        )
    }

    fn attach(store: &PresenceStore, view: &SessionsView, now_ms: i64) {
        let detail = view
            .selected_session_id()
            .and_then(|id| store.session_detail(&id, now_ms, None));
        view.apply(
            &store.project(now_ms, None),
            &store.recent_events().cloned().collect::<Vec<_>>(),
            now_ms,
            detail.as_ref(),
        );
    }

    fn descendants(view: &NSView) -> Vec<Retained<NSView>> {
        view.subviews()
            .iter()
            .flat_map(|child| {
                let descendants = descendants(&child);
                [child].into_iter().chain(descendants)
            })
            .collect()
    }

    fn visible_text(view: &SessionsView, query: &str) -> bool {
        descendants(view.view())
            .into_iter()
            .filter_map(|child| child.downcast::<NSTextField>().ok())
            .any(|label| label.stringValue().to_string().contains(query))
    }

    fn control(view: &SessionsView, id: &str) -> Option<Retained<NSControl>> {
        let id = NSString::from_str(id);
        view.keyboard_controls().into_iter().find(|control| {
            control
                .accessibilityIdentifier()
                .is_some_and(|current| current == id)
        })
    }

    fn focused_control(window: &NSWindow) -> Option<String> {
        window
            .firstResponder()?
            .downcast::<NSControl>()
            .ok()?
            .accessibilityIdentifier()
            .map(|id| id.to_string())
    }

    fn scrollers(view: &SessionsView) -> Vec<Retained<NSScrollView>> {
        descendants(view.view())
            .into_iter()
            .filter_map(|child| child.downcast::<NSScrollView>().ok())
            .collect()
    }

    fn labels(view: &NSView) -> Vec<Retained<NSTextField>> {
        view.subviews()
            .iter()
            .filter_map(|child| child.downcast::<NSTextField>().ok())
            .collect()
    }

    fn assert_row(view: &SessionsView, id: &str, values: [&str; 4], has_pet: bool) -> f64 {
        let control = control(view, id).unwrap_or_else(|| panic!("missing row {id}"));
        let row = control.frame();
        // SAFETY: The mounted control and its siblings belong to this AppKit main thread.
        let doc = unsafe { control.superview() }.unwrap();
        let fields: Vec<_> = labels(&doc)
            .into_iter()
            .filter(|field| {
                let frame = field.frame();
                frame.min().y >= row.min().y
                    && frame.max().y <= row.max().y
                    && frame.min().x >= row.min().x
                    && frame.max().x <= row.max().x
            })
            .collect();
        let field = |needle: &str| {
            fields
                .iter()
                .find(|field| field.stringValue().to_string() == needle)
                .unwrap_or_else(|| panic!("missing {needle:?} in row {id}"))
        };
        let [title, activity, workspace, status] = values.map(field);
        let meta = fields
            .iter()
            .find(|field| field.stringValue().to_string().starts_with("sol  ·"))
            .expect("row metadata");
        let ordered = [title, activity, workspace, meta];
        for pair in ordered.windows(2) {
            let (above, below) = (pair[0].frame(), pair[1].frame());
            assert!(
                above.max().y < below.min().y,
                "{id} has overlapping text: {above:?} then {below:?}"
            );
        }

        let badge = status.frame();
        let natural = status.cell().unwrap().cellSize();
        assert!(
            badge.size.width >= natural.width && badge.size.height >= natural.height,
            "{id} clips status glyphs: badge {badge:?}, text {natural:?}"
        );
        assert!(title.frame().max().x < badge.min().x);
        if values[0].contains('×') {
            assert!(
                title.frame().size.width >= title.cell().unwrap().cellSize().width,
                "{id} truncates the group title or count"
            );
        }
        assert!(badge.max().y < activity.frame().min().y);

        let pet = fields
            .iter()
            .find(|field| field.stringValue().to_string() == FIXTURE_PET);
        assert_eq!(pet.is_some(), has_pet, "{id} Pet visibility");
        if let Some(pet) = pet {
            assert!(pet.frame().size.width >= 33.0 && pet.frame().size.height >= 31.0);
            assert!(
                pet.frame().max().x < title.frame().min().x,
                "{id} Pet and text collide"
            );
        }
        for action in view.keyboard_controls() {
            let frame = action.frame();
            // SAFETY: Each candidate is mounted in the same main-thread window.
            if unsafe { action.superview() }.as_deref() == Some(&*doc)
                && frame.min().x >= row.max().x
                && frame.mid().y >= row.min().y
                && frame.mid().y < row.max().y
            {
                assert!(
                    badge.max().x < frame.min().x,
                    "{id} badge crowds a row action"
                );
            }
        }
        badge.max().x
    }

    fn assert_compact_scroll(view: &SessionsView, capture: Option<&Path>) {
        let scroll = &scrollers(view)[0];
        let doc = scroll.documentView().unwrap();
        let find = |value: &str| {
            descendants(view.view())
                .into_iter()
                .filter_map(|child| child.downcast::<NSTextField>().ok())
                .find(|field| field.stringValue().to_string() == value)
                .unwrap()
        };
        let cue = find("⌄  Scroll for more");
        let heading = find("Completed  0");
        let empty = find("No completed sessions");
        let recent = find("Recent activity  0");
        let heading = heading.convertRect_toView(heading.bounds(), Some(&doc));
        let empty = empty.convertRect_toView(empty.bounds(), Some(&doc));
        let recent = recent.convertRect_toView(recent.bounds(), Some(&doc));
        let clip = scroll.contentView();
        let initial = clip.bounds();
        assert_eq!(initial.origin, NSPoint::ZERO);
        assert!(!cue.isHidden());
        assert!(
            initial.max().y <= heading.min().y,
            "next heading is clipped at rest"
        );
        let max_scroll = doc.frame().size.height - initial.size.height;
        clip.scrollToPoint(NSPoint::new(0.0, (heading.min().y - 8.0).min(max_scroll)));
        scroll.reflectScrolledClipView(&clip);
        let completed = clip.bounds();
        assert!(completed.min().y <= heading.min().y && completed.max().y >= empty.max().y);
        save(view, capture, "compact-scroll-completed");

        clip.scrollToPoint(NSPoint::new(0.0, max_scroll - 3.0));
        scroll.reflectScrolledClipView(&clip);
        assert!(!cue.isHidden(), "scroll cue disappeared before the bottom");
        clip.scrollToPoint(NSPoint::new(0.0, max_scroll));
        scroll.reflectScrolledClipView(&clip);
        let bottom = clip.bounds();
        assert!((bottom.max().y - doc.frame().max().y).abs() <= 0.5);
        assert!(bottom.min().y <= recent.min().y && bottom.max().y >= recent.max().y);
        assert!(cue.isHidden(), "scroll cue remained visible at the bottom");
        save(view, capture, "compact-scroll-bottom");

        clip.scrollToPoint(initial.origin);
        scroll.reflectScrolledClipView(&clip);
        assert_eq!(clip.bounds().origin, NSPoint::ZERO);
        assert!(!cue.isHidden());
    }

    fn assert_recent_viewport(view: &SessionsView, visible_rows: usize) {
        let (scroll, doc, event_lines) = scrollers(view)
            .into_iter()
            .find_map(|scroll| {
                let doc = scroll.documentView()?;
                let fields = labels(&doc);
                let heading = fields.first()?;
                if !heading
                    .stringValue()
                    .to_string()
                    .starts_with("Recent activity")
                {
                    return None;
                }
                Some((scroll, doc, fields.into_iter().skip(1).collect::<Vec<_>>()))
            })
            .expect("independent Recent activity scroller");
        assert_eq!(event_lines.len(), 8);
        let clip = scroll.contentView();
        let viewport = clip.bounds();
        let (rows, remainder) = event_lines.as_chunks::<2>();
        assert!(remainder.is_empty());
        for (index, [first, last]) in rows.iter().enumerate() {
            let first = first.frame();
            let last = last.frame();
            if index < visible_rows {
                assert!(
                    viewport.min().y <= first.min().y && viewport.max().y >= last.max().y,
                    "Recent row {index} is clipped in {viewport:?}"
                );
            } else {
                assert!(
                    viewport.max().y <= first.min().y,
                    "Recent row {index} peeks into {viewport:?}"
                );
            }
        }
        assert!(doc.frame().size.height > viewport.size.height);
        clip.scrollToPoint(NSPoint::new(
            0.0,
            doc.frame().size.height - viewport.size.height,
        ));
        assert!(clip.bounds().max().y >= event_lines.last().unwrap().frame().max().y);
        clip.scrollToPoint(viewport.origin);
    }

    fn click(view: &SessionsView, id: &str, label: &str) {
        let button = control(view, id).unwrap_or_else(|| panic!("missing {id}"));
        assert!(
            button
                .accessibilityLabel()
                .unwrap()
                .to_string()
                .starts_with(label)
        );
        // SAFETY: Dispatch through the mounted NSButton's ordinary target/action.
        unsafe { button.performClick(None) };
    }

    fn save(view: &SessionsView, output: Option<&Path>, name: &str) {
        let Some(output) = output else {
            return;
        };
        std::fs::create_dir_all(output).unwrap();
        let root = view.view();
        let bounds = root.bounds();
        let bitmap = root.bitmapImageRepForCachingDisplayInRect(bounds).unwrap();
        root.cacheDisplayInRect_toBitmapImageRep(bounds, &bitmap);
        // SAFETY: Request a PNG containing the pixels from the AppKit capture.
        let png = unsafe {
            bitmap.representationUsingType_properties(
                NSBitmapImageFileType::PNG,
                &NSDictionary::new(),
            )
        }
        .unwrap();
        let path = output.join(format!("{name}.png"));
        std::fs::write(&path, png.to_vec()).unwrap();
        println!(
            "{name}: {}×{}, {} PNG bytes, {}",
            bitmap.pixelsWide(),
            bitmap.pixelsHigh(),
            png.length(),
            path.display()
        );
    }

    pub fn run() {
        let output = std::env::args_os().nth(1).map(std::path::PathBuf::from);
        let mtm = MainThreadMarker::new().expect("AppKit smoke needs the process main thread");
        let _app = NSApplication::sharedApplication(mtm);
        let bounds = NSRect::new(NSPoint::ZERO, NSSize::new(940.0, 256.0));
        // SAFETY: Private, offscreen AppKit fixture window with no app or bridge integration.
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                bounds,
                NSWindowStyleMask::Borderless,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        unsafe { window.setReleasedWhenClosed(false) };
        let root = NSView::initWithFrame(NSView::alloc(mtm), bounds);
        window.setContentView(Some(&root));

        let actions = Rc::new(RefCell::new(Vec::new()));
        let view = SessionsView::new(mtm, bounds, {
            let actions = actions.clone();
            move |action| actions.borrow_mut().push(action)
        });
        root.addSubview(view.view());
        assert!(visible_text(&view, "No sessions yet"));
        view.set_notice(Some(SessionNotice::Error(
            "Fixture bridge unavailable".into(),
        )));
        assert!(visible_text(&view, "Fixture bridge unavailable"));
        assert!(view.keyboard_controls().is_empty());
        save(&view, output.as_deref(), "empty-error");
        view.set_notice(None);

        let mut store = PresenceStore::new();
        let old = "2026-12-10T00:00:00.000Z";
        let fresh = "2026-12-11T15:25:00.000Z";
        let recent = "2026-12-11T15:25:10.000Z";
        for event in [
            event(
                "inactive-a",
                "retired-a",
                "retired",
                old,
                "turn_start",
                json!({"inputCount": 1}),
            ),
            event(
                "inactive-b",
                "retired-b",
                "retired",
                old,
                "turn_start",
                json!({"inputCount": 1}),
            ),
            attention("ask", "question", "atlas", fresh, "question"),
            attention("approval", "approval", "beacon", fresh, "permission"),
            event(
                "work",
                "pi:main",
                "atlas",
                fresh,
                "llm_start",
                json!({"model": "fixture/sol"}),
            ),
            event(
                "tasks",
                "pi:main",
                "ignored",
                recent,
                "task_snapshot",
                json!({
                    "availability": "available", "omittedCount": 1, "tasks": [
                        {"id": "subagent-1", "role": "test", "status": "aborted", "startedAt": NOW - 3000, "completedAt": NOW - 2000}
                    ]
                }),
            ),
            event(
                "failed",
                "failed",
                "delta",
                fresh,
                "bridge_error",
                json!({"message": "Fixture provider failure"}),
            ),
            stopped("stopped-a", "done-a", "atlas", fresh),
            stopped("stopped-b", "done-b", "atlas", recent),
            stopped("stopped-c", "done-c", "boreal", recent),
        ] {
            store.apply_live(event);
        }
        assert_eq!(
            store
                .project(NOW, None)
                .sessions
                .iter()
                .find(|row| row.conversation_id == "pi:main")
                .unwrap()
                .status,
            SessionStatus::Working
        );
        attach(&store, &view, NOW);
        view.set_pet_renderer(|_, frame, mtm| {
            let pet = NSTextField::labelWithString(&NSString::from_str(FIXTURE_PET), mtm);
            pet.setFont(Some(&NSFont::systemFontOfSize(19.0)));
            pet.setAlignment(NSTextAlignment::Center);
            pet.setFrame(frame);
            Some(pet.into_super().into_super())
        });
        let active_atlas = "group:active:cwd:/fixtures/workspaces/atlas";
        let complete_atlas = "group:completed:cwd:/fixtures/workspaces/atlas";
        let group = [
            "atlas ×2",
            "2 active · 2 sessions",
            "/fixtures/workspaces/atlas",
            "Needs input",
        ];
        let single = [
            "beacon",
            "Approval needed",
            "/fixtures/workspaces/beacon",
            "Needs input",
        ];
        let child = ["pi:main", "sol", "atlas", "Working"];
        let done_group = [
            "atlas ×2",
            "2 done sessions",
            "/fixtures/workspaces/atlas",
            "Done",
        ];
        let done_single = [
            "boreal",
            "Fixture work complete",
            "/fixtures/workspaces/boreal",
            "Done",
        ];
        let assert_columns = || {
            assert_eq!(
                assert_row(&view, active_atlas, group, true),
                assert_row(&view, "open:approval", single, true)
            );
            assert_eq!(
                assert_row(&view, complete_atlas, done_group, true),
                assert_row(&view, "open:done-c", done_single, true)
            );
        };
        assert_columns();
        assert!(visible_text(&view, "Active  6"));
        assert!(visible_text(&view, "Completed  3"));
        assert!(visible_text(&view, "Approval needed"));
        assert!(visible_text(&view, "Fixture provider failure"));
        save(&view, output.as_deref(), "overview");
        root.setFrameSize(NSSize::new(560.0, 300.0));
        assert_eq!(view.view().frame().size.width, 560.0);
        assert_columns();
        assert_recent_viewport(&view, 1);
        save(&view, output.as_deref(), "panel-width");
        root.setFrameSize(NSSize::new(560.0, 360.0));
        assert_recent_viewport(&view, 2);
        root.setFrameSize(bounds.size);

        click(&view, active_atlas, "Expand atlas, 2 sessions");
        assert!(control(&view, "open:question").is_some());
        assert!(control(&view, "open:pi:main").is_some());
        assert_eq!(focused_control(&window).as_deref(), Some(active_atlas));
        assert_columns();
        assert_eq!(
            assert_row(&view, active_atlas, group, true),
            assert_row(&view, "open:pi:main", child, false)
        );
        assert!(visible_text(&view, "Last observed"));
        assert!(visible_text(&view, "Aborted"));
        save(&view, output.as_deref(), "expanded");
        click(
            &view,
            "focus:question",
            "Focus atlas question session in Herdr",
        );
        assert_eq!(
            actions.borrow_mut().pop(),
            Some(SessionAction::Focus {
                conversation_id: "question".into()
            })
        );
        view.set_notice(Some(SessionNotice::Status("Fixture Ghostty match".into())));
        assert!(visible_text(&view, "Fixture Ghostty match"));
        view.set_notice(None);

        click(
            &view,
            "open:question",
            "Open atlas question session details",
        );
        assert_eq!(
            actions.borrow_mut().pop(),
            Some(SessionAction::SelectionChanged(Some("question".into())))
        );
        assert_eq!(
            focused_control(&window).as_deref(),
            Some("back-to-sessions")
        );
        assert!(visible_text(&view, "Question requested"));
        view.set_detail(store.session_detail("approval", NOW, None));
        assert!(visible_text(&view, "Session context unavailable"));
        view.set_detail(store.session_detail("question", NOW, None));
        assert!(visible_text(&view, "Session log"));
        assert!(!visible_text(&view, "Session context unavailable"));
        save(&view, output.as_deref(), "detail");
        click(&view, "delete:question", "Remove history");
        assert!(actions.borrow().is_empty());
        assert!(view.handle_escape());
        click(&view, "delete:question", "Remove history");
        click(&view, "delete:question", "Confirm remove");
        assert!(
            matches!(actions.borrow_mut().pop(), Some(SessionAction::DeleteHistory(targets))
            if targets.len() == 1 && targets[0].conversation_id == "question")
        );
        click(&view, "back-to-sessions", "Back to all 9 sessions");
        assert_eq!(
            actions.borrow_mut().pop(),
            Some(SessionAction::SelectionChanged(None))
        );
        assert!(control(&view, "open:question").is_some());
        assert_eq!(focused_control(&window).as_deref(), Some("open:question"));

        click(&view, complete_atlas, "Expand atlas, 2 sessions");
        click(
            &view,
            "clear:done-a",
            "Clear completed atlas done-a session",
        );
        assert!(
            matches!(actions.borrow_mut().pop(), Some(SessionAction::DismissCompleted { scope: CompletedScope::Session, targets })
            if targets.len() == 1 && targets[0].conversation_id == "done-a")
        );
        click(
            &view,
            &format!("clear-{complete_atlas}"),
            "Clear completed atlas group",
        );
        assert!(
            matches!(actions.borrow_mut().pop(), Some(SessionAction::DismissCompleted { scope: CompletedScope::Workspace, targets })
            if targets.len() == 2 && targets.iter().all(|target| target.status == SessionStatus::Done))
        );
        click(&view, "clear-completed", "Clear completed");
        assert!(actions.borrow().is_empty());
        store.apply_live(stopped("stopped-extra", "done-extra", "cairn", recent));
        attach(&store, &view, NOW);
        click(&view, "clear-completed", "Clear completed");
        click(&view, "clear-completed", "Confirm clear 4");
        assert!(
            matches!(actions.borrow_mut().pop(), Some(SessionAction::DismissCompleted { scope: CompletedScope::Section, targets }) if targets.len() == 4)
        );
        let remove = "remove-group:active:cwd:/fixtures/workspaces/retired";
        click(&view, remove, "Remove 2 inactive retired sessions");
        assert!(actions.borrow().is_empty());
        click(&view, remove, "Confirm remove 2 inactive retired sessions");
        assert!(
            matches!(actions.borrow_mut().pop(), Some(SessionAction::DeleteHistory(targets))
            if targets.len() == 2 && targets.iter().all(|target| target.status == SessionStatus::Inactive))
        );
        click(&view, remove, "Remove 2 inactive retired sessions");
        store.apply_live(attention(
            "fresh",
            "retired-a",
            "retired",
            recent,
            "question",
        ));
        attach(&store, &view, NOW);
        assert!(control(&view, remove).is_none());

        root.setFrameSize(NSSize::new(340.0, 250.0));
        assert_eq!(view.view().frame().size.width, 340.0);
        assert_row(&view, active_atlas, group, true);
        assert_row(&view, "open:approval", single, true);
        assert_row(&view, "open:pi:main", child, false);
        let scrolls = scrollers(&view);
        assert_eq!(scrolls.len(), 1);
        let scroll = &scrolls[0];
        let doc = scroll.documentView().unwrap();
        assert!(doc.frame().size.height > scroll.contentSize().height);
        scroll.contentView().scrollToPoint(NSPoint::new(0.0, 88.0));
        view.set_notice(Some(SessionNotice::Status("Fixture redraw".into())));
        let redrawn = &scrollers(&view)[0];
        assert_ne!(redrawn, scroll);
        assert_eq!(redrawn.contentView().bounds().origin.y, 88.0);
        view.set_notice(None);
        scrollers(&view)[0]
            .contentView()
            .scrollToPoint(NSPoint::ZERO);
        save(&view, output.as_deref(), "compact");

        click(&view, "open:approval", "Open beacon session details");
        assert!(visible_text(&view, "Approval requested"));
        assert_eq!(
            actions.borrow_mut().pop(),
            Some(SessionAction::SelectionChanged(Some("approval".into())))
        );
        let mut filtered = store.project(NOW, None);
        filtered
            .sessions
            .retain(|row| row.conversation_id != "approval");
        view.apply(&filtered, &[], NOW, None);
        assert_eq!(view.selected_session_id(), None);
        assert_eq!(
            actions.borrow_mut().pop(),
            Some(SessionAction::SelectionChanged(None))
        );
        assert!(control(&view, "open:approval").is_none());
        assert!(actions.borrow().is_empty());

        let mut one_session = store.project(NOW, None);
        one_session
            .sessions
            .retain(|row| row.conversation_id == "approval");
        view.apply(&one_session, &[], NOW, None);
        for height in [142.0, 166.0] {
            root.setFrameSize(NSSize::new(296.0, height));
            assert_compact_scroll(&view, output.as_deref().filter(|_| height == 142.0));
            if height == 142.0 {
                save(&view, output.as_deref(), "compact-scroll-at-rest");
            }
        }
        println!(
            "AppKit Sessions smoke passed: aligned status columns, action clearance, compact scroll cue and complete lower headings."
        );
        assert!(!window.isVisible());
        println!(
            "AppKit Sessions smoke passed: distinct row text and badges, Pet clearance, whole Recent rows and offscreen rendering."
        );
        println!(
            "AppKit Sessions smoke passed: overview, attention/error, task context, detail/back, focus, history guards, resize and scroll."
        );
    }
}

fn main() {
    #[cfg(target_os = "macos")]
    smoke::run();
}
