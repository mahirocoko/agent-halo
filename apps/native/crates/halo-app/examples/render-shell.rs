//! Offscreen shell regression fixture. Pass a directory to retain AppKit renders.
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use halo_focus_ui::FocusView;
use halo_platform::PanelKey;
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
    focus.update(
        &halo_focus::FocusController::default(),
        1_700_000_000_000,
        &halo_focus_ui::MoveState::Ready,
    );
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

    for width in [320.0, Surface::WIDTH] {
        for surface in [
            Surface::Usage,
            Surface::Focus,
            Surface::Runtime,
            Surface::Services,
            Surface::Setup,
        ] {
            shell.handle(Action::Select(surface));
            paint(&shell, width, surface.height(), true);
            let bitmap = render(root, output.as_deref(), &format!("{surface:?}-{width}"));
            if surface == Surface::Usage {
                let mounted = shell.view.mounted_view().expect("mounted Usage view");
                let header = descendants(&mounted)
                    .into_iter()
                    .find_map(|view| {
                        let field = view.downcast_ref::<NSTextField>()?;
                        (field.stringValue().to_string() == "Usage").then(|| field.retain())
                    })
                    .expect("real Usage header");
                let foreground = header.textColor().unwrap();
                // Sample inside the mounted Usage header zone over the pitch-black top camera melt.
                let background = pixel(&bitmap, root, NSPoint::new(30.0, 24.0));
                assert!(
                    background.alphaComponent() > 0.97,
                    "Usage background alpha {:.3} at {width}pt",
                    background.alphaComponent()
                );
                let ratio = contrast(&foreground, &background);
                assert!(
                    ratio >= 7.0,
                    "Usage contrast {ratio:.2}:1 at {width} points"
                );
                println!("Usage header contrast at {width}pt: {ratio:.2}:1");
            } else if surface == Surface::Setup {
                // Verify no gear button circle is painted beside Close inside the Setup floating dock.
                let dock_w = 156.0_f64.min((width - 16.0).max(96.0));
                let dock_x = (width - dock_w) / 2.0;
                let dock_y = surface.height() - 34.0;
                let former_gear_edge = pixel(
                    &bitmap,
                    root,
                    NSPoint::new(dock_x + dock_w - 5.0 - 26.0 - 4.0 - 13.0, dock_y + 5.5),
                );
                let plain_dock_bg = pixel(&bitmap, root, NSPoint::new(dock_x + 42.0, dock_y + 5.5));
                assert!(
                    (former_gear_edge.redComponent() - plain_dock_bg.redComponent()).abs() < 0.03,
                    "Unexpected gear backing painted in Setup floating dock"
                );
            }
        }
        assert!(shell.view.button_for(Surface::Setup).isHidden());
        assert!(shell.view.button_for(Surface::Tray).isHidden());
        assert_eq!(shell.view.keyboard_controls().count(), 2);
        shell
            .notch
            .makeFirstResponder(Some(shell.view.back_button()));
        assert!(shell.key(PanelKey::Tab { backward: false }));
        assert!(shell.key(PanelKey::Escape));
        paint(&shell, width, Surface::Services.height(), true);
        shell
            .notch
            .makeFirstResponder(Some(shell.view.button_for(Surface::Services)));
        assert!(shell.key(PanelKey::NextTab));
        assert_eq!(shell.surface.get(), Surface::Usage);
        let shelf = Rc::new(halo_ui::ShelfView::new(mtm));
        let shelf_for_resize = shelf.clone();
        shell.view.set_route(
            Surface::Tray,
            Some(
                RouteView::new(shelf.view()).on_resize(move |frame| shelf_for_resize.layout(frame)),
            ),
        );
        shell.view.set_file_tray_enabled(true);
        shell.handle(Action::Select(Surface::Tray));
        paint(&shell, width, Surface::Tray.height(), true);
        let _ = render(root, output.as_deref(), &format!("Tray-{width}"));
        let sample_dir = private.path().join("tray-samples");
        let _ = std::fs::create_dir_all(sample_dir.join("assets"));
        let sample_a = sample_dir.join("architecture-notes.md");
        let sample_b = sample_dir.join("screenshot-very-long-name.png");
        let sample_c = sample_dir.join("main.rs");
        let sample_d = sample_dir.join("assets");
        let _ = std::fs::write(&sample_a, vec![b'a'; 2048]);
        let _ = std::fs::write(&sample_b, vec![b'b'; 128_000]);
        let _ = std::fs::write(&sample_c, b"fn main() {}\n");
        let staged = shelf.stage_paths(vec![sample_a, sample_b, sample_c, sample_d]);
        assert_eq!(staged, 4, "expected 4 staged sample tray items");
        paint(&shell, width, Surface::Tray.height(), true);
        let _ = render(root, output.as_deref(), &format!("Tray-Populated-{width}"));
        shell.view.set_file_tray_enabled(false);
        println!("Native offscreen Tab, Escape and tab arrows passed at {width}pt");
    }

    let mut running = halo_focus::FocusController::default();
    let _ = running.dispatch(halo_focus::FocusAction::StartPomodoro, 1_700_000_000_000);
    let _ = running.dispatch(halo_focus::FocusAction::StartStopwatch, 1_700_000_000_000);
    focus.update(
        &running,
        1_700_000_001_000,
        &halo_focus_ui::MoveState::Ready,
    );
    shell.handle(Action::Select(Surface::Focus));
    paint(&shell, Surface::WIDTH, Surface::Focus.height(), true);
    let _ = render(root, output.as_deref(), "Focus-Running-780");

    shell.handle(Action::Select(Surface::Usage));
    paint(&shell, Surface::WIDTH, Surface::Usage.height(), true);
    if let Some(settings_btn) = descendants(root).into_iter().find_map(|view| {
        let btn = view.downcast_ref::<NSButton>()?;
        (btn.accessibilityIdentifier()?.to_string() == "Settings").then(|| btn.retain())
    }) {
        // SAFETY: Click the mounted Usage Settings button on the main thread.
        unsafe { settings_btn.performClick(None) };
        paint(&shell, Surface::WIDTH, Surface::Usage.height(), true);
        let _ = render(root, output.as_deref(), "Usage-Settings-780");
        if let Some(back_btn) = descendants(root).into_iter().find_map(|view| {
            let btn = view.downcast_ref::<NSButton>()?;
            (btn.accessibilityIdentifier()?.to_string() == "Back to Usage").then(|| btn.retain())
        }) {
            // SAFETY: Return to Usage overview before switching to Receipt view.
            unsafe { back_btn.performClick(None) };
        }
    }
    paint(&shell, Surface::WIDTH, Surface::Usage.height(), true);
    if let Some(receipt_btn) = descendants(root).into_iter().find_map(|view| {
        let btn = view.downcast_ref::<NSButton>()?;
        (btn.title().to_string() == "Receipt").then(|| btn.retain())
    }) {
        // SAFETY: Click the Receipt segmented pill on the main thread.
        unsafe { receipt_btn.performClick(None) };
        paint(&shell, Surface::WIDTH, Surface::Usage.height(), true);
        let _ = render(root, output.as_deref(), "Usage-Receipt-780");
    }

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
        from_surface: None,
        tab_progress: 1.0,
        animate_mount: false,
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
            from_surface: None,
            tab_progress: 1.0,
            animate_mount: false,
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
