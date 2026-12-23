//! Offscreen shell regression fixture. Pass a directory to retain AppKit renders.
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use halo_core::{PresenceStore, presence::SessionStatus, sessions::*};
use halo_focus_ui::FocusView;
use halo_platform::{Display, PanelKey};
use halo_sessions_ui::{SessionAction, SessionsView};
use halo_setup::SetupView;
use halo_store::Store;
use halo_system_ui::{
    Panel, SystemBackend, SystemPanels, local_services::*, runtime_usage::*, usage::*,
};
use halo_ui::{AMBIENT_WINGS_WIDTH, Action, Ambient, Layout, RouteView, Surface, Tone};
use objc2::rc::Retained;
use objc2::{MainThreadMarker, Message};
use objc2_app_kit::{
    NSAccessibility, NSApplication, NSApplicationActivationPolicy, NSBitmapImageFileType,
    NSBitmapImageRep, NSButton, NSCell, NSColor, NSLineBreakMode, NSTextField, NSView,
};
use objc2_foundation::{NSDictionary, NSPoint, NSRect, NSSize};

#[path = "../src/session_pet.rs"]
mod session_pet;
#[allow(dead_code)]
#[path = "../src/shell.rs"]
mod shell;

struct NoJobs;
impl SystemBackend for NoJobs {
    fn runtime(&self, _: Vec<RuntimeUsageTarget>) -> Vec<RuntimeUsageSnapshot> {
        unreachable!()
    }
    fn services(&self, _: Vec<LocalServiceOwnerTarget>) -> LocalServicesSnapshot {
        unreachable!()
    }
    fn http_evidence(&self) -> LocalServiceHttpSnapshot {
        unreachable!()
    }
    fn usage(&self, _: UsageProvider) -> Result<UsageSnapshot, String> {
        unreachable!()
    }
    fn control(&self, _: LocalServiceControlRequest) -> LocalServiceControlResult {
        unreachable!()
    }
    fn open(&self, _: &str) -> Result<(), String> {
        unreachable!()
    }
}

fn main() {
    let output = std::env::args_os().nth(1).map(PathBuf::from);
    if let Some(path) = &output {
        std::fs::create_dir_all(path).unwrap();
    }
    let mtm = MainThreadMarker::new().unwrap();
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
    let shell = shell::Shell::new(mtm, true, false);
    let root = shell.view.view();
    check_collapsed(&shell, output.as_deref());

    let system = Rc::new(SystemPanels::with_backend(
        mtm,
        Arc::new(NoJobs),
        Default::default(),
        |_| {},
    ));
    for (surface, panel) in [
        (Surface::Usage, Panel::Usage),
        (Surface::Runtime, Panel::Runtime),
        (Surface::Services, Panel::Services),
    ] {
        let owner = system.clone();
        shell.view.set_route(
            surface,
            Some(
                RouteView::new(system.view(panel))
                    .on_resize(move |frame| owner.layout(panel, frame)),
            ),
        );
    }
    let focus = FocusView::new(mtm, Rc::new(|_| {}));
    shell
        .view
        .set_route(Surface::Focus, Some(RouteView::new(focus.view())));
    let private = tempfile::tempdir().unwrap();
    let setup = SetupView::new(
        mtm,
        Rc::new(Store::open(private.path().join("settings")).unwrap()),
        |_| {},
    );
    shell
        .view
        .set_route(Surface::Setup, Some(RouteView::new(setup.view())));

    let sessions = SessionsView::new(mtm, NSRect::ZERO, {
        let shell = Rc::downgrade(&shell);
        move |action| {
            if let (Some(shell), SessionAction::SelectionChanged(id)) = (shell.upgrade(), action) {
                shell.set_session_selection(id.is_some());
            }
        }
    });
    let art = Rc::new(session_pet::Artwork::default());
    let apply_pet = |appearance| {
        let art = art.clone();
        sessions.set_pet_renderer(move |row, rect, mtm| art.view(appearance, row, rect, mtm));
    };
    apply_pet(session_pet::Appearance::default());
    shell
        .view
        .set_route(Surface::Sessions, Some(RouteView::new(sessions.view())));
    let mut projection = PresenceStore::new().project(0, None);
    projection.sessions.push(SessionSummary {
        conversation_id: "offscreen-fixture".into(),
        project: "Fixture project".into(),
        workspace: "native-shell".into(),
        workspace_path: Some("/fixture/native-shell".into()),
        model: "Synthetic".into(),
        activity: Activity {
            kind: ActivityKind::Asking,
            label: "Question",
            detail: "Offscreen fixture".into(),
        },
        status: SessionStatus::Attention,
        last_activity_at: "2026-01-01T00:00:00Z".into(),
        last_activity_at_ms: 0,
        herdr_target: None,
        tasks: None,
        tasks_observed_at: None,
    });
    sessions.apply(&projection, &[], 0, None);

    for width in [320.0, Surface::WIDTH] {
        for surface in Surface::ALL {
            shell.handle(Action::Select(surface));
            paint(&shell, width, surface.height(1, false), true);
            let bitmap = render(root, output.as_deref(), &format!("{surface:?}-{width}"));
            if surface == Surface::Usage {
                let header = descendants(root)
                    .into_iter()
                    .find_map(|view| {
                        let field = view.downcast_ref::<NSTextField>()?;
                        (field.stringValue().to_string() == "Usage").then(|| field.retain())
                    })
                    .expect("real Usage header");
                let foreground = header.textColor().unwrap();
                let background = pixel(&bitmap, root, NSPoint::new(13.0, 82.0));
                assert!(background.alphaComponent() > 0.99);
                let ratio = contrast(&foreground, &background);
                assert!(
                    ratio >= 7.0,
                    "Usage contrast {ratio:.2}:1 at {width} points"
                );
                println!("Usage header contrast at {width}pt: {ratio:.2}:1");
            } else if surface == Surface::Setup {
                let gear_center = width - 12.0 - 28.0 * 1.5;
                let former_gear_backing = pixel(&bitmap, root, NSPoint::new(gear_center, 48.0));
                assert!(former_gear_backing.redComponent() < 0.01);
            }
        }
        assert!(shell.view.button_for(Surface::Setup).isHidden());
        assert_eq!(shell.view.keyboard_controls().count(), 2);
        shell
            .notch
            .makeFirstResponder(Some(shell.view.back_button()));
        assert!(shell.key(PanelKey::Tab { backward: false }));
        assert!(shell.key(PanelKey::Escape));
        paint(&shell, width, 500.0, true);
        shell
            .notch
            .makeFirstResponder(Some(shell.view.button_for(Surface::Services)));
        assert!(shell.key(PanelKey::NextTab));
        assert_eq!(shell.surface.get(), Surface::Sessions);
        println!("Native offscreen Tab, Escape and tab arrows passed at {width}pt");
    }

    paint(&shell, Surface::WIDTH, 226.0, true);
    let initial = render(root, output.as_deref(), "sessions-overview-default");
    apply_pet(session_pet::Appearance {
        loadout: halo_pet::Loadout::parse("1111").unwrap(),
        ..Default::default()
    });
    let changed = render(root, output.as_deref(), "sessions-overview-custom-pet");
    assert_ne!(
        png(&initial),
        png(&changed),
        "changing loadout must repaint the row artwork"
    );
    shell.set_session_layout(1, false);
    for width in [320.0, Surface::WIDTH] {
        let display_frame = NSRect::new(NSPoint::ZERO, NSSize::new(width + 24.0, 700.0));
        shell.display.replace(Some(Display {
            id: 0,
            name: "Offscreen fixture".into(),
            frame: display_frame,
            visible_frame: display_frame,
            scale: 1.0,
            notch_width: 184.0,
            notch_height: 30.0,
            has_hardware_notch: false,
        }));
        paint(&shell, width, 226.0, true);
        let open = descendants(sessions.view())
            .into_iter()
            .find(|view| {
                view.downcast_ref::<NSButton>().is_some_and(|button| {
                    button
                        .accessibilityLabel()
                        .is_some_and(|label| label.to_string().contains("session details"))
                })
            })
            .unwrap();
        // SAFETY: Dispatch the fixture's own native button action.
        unsafe { open.downcast_ref::<NSButton>().unwrap().performClick(None) };
        assert!(sessions.selected_session_id().is_some());
        assert_eq!(shell.notch.frame().size.height, 500.0);
        sessions.set_detail(Some(SessionDetail {
            summary: projection.sessions[0].clone(),
            agent_name: "Fixture agent".into(),
            cwd: "/fixture/native-shell".into(),
            model: "Synthetic".into(),
            permission_mode: "Fixture only".into(),
            events: Vec::new(),
        }));
        render(root, output.as_deref(), &format!("sessions-detail-{width}"));
        assert!(sessions.handle_escape());
        assert_eq!(shell.notch.frame().size.height, 226.0);
    }
    println!(
        "Sessions artwork changed with the loadout; detail and overview resized in the selection event at 320pt and 1040pt"
    );
    assert!(!shell.notch.isVisible() && !app.isActive());
    println!("PASS AppKit offscreen shell");
}

fn paint(shell: &shell::Shell, width: f64, height: f64, expanded: bool) {
    shell.notch.setFrame_display(
        NSRect::new(NSPoint::ZERO, NSSize::new(width, height)),
        false,
    );
    shell.view.apply_layout(Layout {
        size: NSSize::new(width, height),
        camera: NSSize::new(184.0, 30.0),
        expanded,
        settled: true,
        reveal: f64::from(expanded),
        hardware_notch: false,
    });
}

fn check_collapsed(shell: &shell::Shell, output: Option<&Path>) {
    let root = shell.view.view();
    for (geometry, hardware, camera) in [
        ("notched", true, NSSize::new(190.0, 32.0)),
        ("unnotched", false, NSSize::new(184.0, 30.0)),
    ] {
        let size = NSSize::new(camera.width + AMBIENT_WINGS_WIDTH, camera.height);
        shell
            .notch
            .setFrame_display(NSRect::new(NSPoint::ZERO, size), false);
        shell.view.apply_layout(Layout {
            size,
            camera,
            expanded: false,
            settled: true,
            reveal: 0.0,
            hardware_notch: hardware,
        });
        for (length, label, fits) in [
            ("short", "Work", true),
            ("medium", "native-shell", true),
            (
                "long",
                "native-shell-with-a-very-long-workspace-name",
                false,
            ),
        ] {
            shell.set_ambient(Some(Ambient {
                primary: "Question".into(),
                secondary: label.into(),
                tone: Tone::Attention,
            }));
            let field = descendants(root)
                .into_iter()
                .find_map(|view| {
                    let field = view.downcast_ref::<NSTextField>()?;
                    (field.stringValue().to_string() == label).then(|| field.retain())
                })
                .unwrap();
            assert_eq!(field.maximumNumberOfLines(), 1);
            assert_eq!(field.lineBreakMode(), NSLineBreakMode::ByTruncatingTail);
            let measured = field
                .cell()
                .map(|cell: Retained<NSCell>| cell.cellSize().width)
                .unwrap();
            assert_eq!(
                measured <= field.frame().size.width,
                fits,
                "{geometry} {length}: {measured}pt"
            );
            assert!(descendants(root).into_iter().any(|view| {
                view.downcast_ref::<NSButton>()
                    .and_then(NSAccessibility::accessibilityLabel)
                    .is_some_and(|value| value.to_string().contains(label))
            }));
            render(root, output, &format!("{geometry}-{length}"));
        }
    }
    println!(
        "Short and medium text fit; long text uses tail truncation and keeps its full accessible name in both geometries"
    );
}

fn descendants(view: &NSView) -> Vec<Retained<NSView>> {
    std::iter::once(view.retain())
        .chain(view.subviews().iter().flat_map(|child| descendants(&child)))
        .collect()
}

fn render(view: &NSView, output: Option<&Path>, name: &str) -> Retained<NSBitmapImageRep> {
    let bounds = view.bounds();
    let bitmap = view.bitmapImageRepForCachingDisplayInRect(bounds).unwrap();
    view.cacheDisplayInRect_toBitmapImageRep(bounds, &bitmap);
    if let Some(output) = output {
        std::fs::write(output.join(format!("{name}.png")), png(&bitmap)).unwrap();
    }
    bitmap
}

fn png(bitmap: &NSBitmapImageRep) -> Vec<u8> {
    // SAFETY: Request PNG bytes without optional metadata.
    unsafe {
        bitmap.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new())
    }
    .unwrap()
    .to_vec()
}

fn pixel(bitmap: &NSBitmapImageRep, view: &NSView, point: NSPoint) -> Retained<NSColor> {
    let bounds = view.bounds().size;
    bitmap
        .colorAtX_y(
            (point.x * bitmap.pixelsWide() as f64 / bounds.width) as isize,
            (point.y * bitmap.pixelsHigh() as f64 / bounds.height) as isize,
        )
        .unwrap()
}

fn contrast(one: &NSColor, two: &NSColor) -> f64 {
    let luminance = |color: &NSColor| {
        [
            color.redComponent(),
            color.greenComponent(),
            color.blueComponent(),
        ]
        .into_iter()
        .map(|v| {
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        })
        .zip([0.2126, 0.7152, 0.0722])
        .map(|(value, weight)| value * weight)
        .sum::<f64>()
    };
    let (one, two) = (luminance(one), luminance(two));
    (one.max(two) + 0.05) / (one.min(two) + 0.05)
}
