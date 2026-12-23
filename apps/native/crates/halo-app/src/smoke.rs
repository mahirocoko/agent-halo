use std::cell::{Cell, OnceCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use crate::shell::{Shell, timer};
use halo_platform::DisplayPreference;
use halo_ui::{Ambient, Board, PetPurpose, Pointer, Row, Section, Surface, Tone};
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_app_kit::{
    NSAccessibility, NSApplication, NSApplicationActivationPolicy, NSBitmapImageFileType, NSEvent,
    NSEventModifierFlags, NSEventType, NSRunningApplication, NSStatusItem, NSView,
    NSWindowCollectionBehavior, NSWindowStyleMask, NSWorkspace,
};
use objc2_foundation::{NSDictionary, NSPoint, NSString};

#[derive(Clone)]
pub(crate) struct Options {
    pub capture_directory: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug)]
enum Step {
    Launch,
    HoverExpanded,
    HoverCollapsed,
    KeyboardEntry,
    Route(Surface),
    EscapedPanel,
    Companion,
    CompanionClosed,
    Preview,
    Quit,
}

pub(crate) fn foreground() -> Option<Retained<NSRunningApplication>> {
    NSWorkspace::sharedWorkspace().frontmostApplication()
}

pub(crate) fn start(
    mtm: MainThreadMarker,
    shell: &Rc<Shell>,
    tray: Retained<NSStatusItem>,
    before: Option<Retained<NSRunningApplication>>,
    options: Options,
    outcome: Rc<OnceCell<Result<(), String>>>,
) {
    use Step::*;
    let steps = [
        Launch,
        HoverExpanded,
        HoverCollapsed,
        KeyboardEntry,
        Route(Surface::Focus),
        Route(Surface::Usage),
        Route(Surface::Runtime),
        Route(Surface::Services),
        Route(Surface::Setup),
        EscapedPanel,
        Companion,
        CompanionClosed,
        Preview,
        Quit,
    ];
    let index = Cell::new(0);
    let ready_at = Cell::new(Instant::now() + Duration::from_millis(100));
    let previous_pid = before.map(|app| app.processIdentifier());
    let shell = shell.clone();
    let captures = options.capture_directory;
    timer(0.025, true, move |timer| {
        if Instant::now() < ready_at.get() {
            return;
        }
        let step = steps[index.get()];
        let result = exercise(mtm, &shell, &tray, previous_pid, captures.as_deref(), step);
        if let Err(error) = result {
            timer.invalidate();
            outcome.set(Err(format!("smoke {step:?}: {error}"))).ok();
            crate::stop(mtm);
        } else if matches!(step, Quit) {
            timer.invalidate();
            outcome.set(Ok(())).ok();
            println!("PASS AppKit shell smoke");
        } else {
            index.set(index.get() + 1);
            ready_at.set(Instant::now() + Duration::from_millis(620));
        }
    });
}

fn exercise(
    mtm: MainThreadMarker,
    shell: &Shell,
    tray: &NSStatusItem,
    previous_pid: Option<i32>,
    captures: Option<&Path>,
    step: Step,
) -> Result<(), String> {
    let prototype = shell.prototype.as_ref().ok_or("prototype unavailable")?;
    let app = NSApplication::sharedApplication(mtm);
    let menu = tray.menu(mtm).ok_or("tray menu unavailable")?;
    let current_pid = foreground().map(|app| app.processIdentifier());
    // Another application can come forward while timers are running. Fail only
    // when Halo becomes the foreground application or activates while passive.
    if current_pid == Some(std::process::id() as i32)
        || (app.isActive() && !shell.notch.isKeyWindow())
    {
        return Err(format!(
            "foreground {previous_pid:?} → {current_pid:?}; Halo pid={} active={} key={}",
            std::process::id(),
            app.isActive(),
            shell.notch.isKeyWindow()
        ));
    }
    let (display, fallback) = shell.get_display().ok_or("no AppKit display available")?;
    let forced = shell
        .forced_pointer
        .as_ref()
        .ok_or("test pointer unavailable")?;

    match step {
        Step::Launch => {
            verify(
                app.activationPolicy() == NSApplicationActivationPolicy::Accessory,
                "activation policy is not accessory",
            )?;
            verify(
                tray.isVisible() && menu.numberOfItems() == 4,
                "tray is missing or incomplete",
            )?;
            verify(
                !fallback && shell.notch.isVisible() && !shell.notch.isKeyWindow(),
                "notch launch visibility or focus is wrong",
            )?;
            verify(!prototype.panel.isVisible(), "Pet was visible at launch")?;
            for panel in [&shell.notch, &prototype.panel] {
                verify(
                    !panel.isOpaque()
                        && panel
                            .styleMask()
                            .contains(NSWindowStyleMask::NonactivatingPanel),
                    "window is not a transparent nonactivating panel",
                )?;
                verify(
                    panel.collectionBehavior().contains(
                        NSWindowCollectionBehavior::CanJoinAllSpaces
                            | NSWindowCollectionBehavior::FullScreenAuxiliary,
                    ),
                    "window is missing fullscreen Spaces flags",
                )?;
            }
            let prefs = DisplayPreference {
                id: u32::MAX,
                fingerprint: None,
            };
            shell.set_display(Some(prefs));
            verify(
                shell
                    .get_display()
                    .is_some_and(|(primary, fallback)| primary.id == display.id && fallback),
                "unavailable display did not fall back to primary",
            )?;
            shell.set_display(None);
            for route in Surface::ALL {
                shell.set_board(route, fixture(route));
            }
            shell.set_ambient(Some(Ambient {
                primary: "Working".into(),
                secondary: "Codex".into(),
                tone: Tone::Working,
            }));
            let frame = shell.notch.frame();
            verify(
                approx(frame.size.height, display.notch_height),
                "collapsed frame missed the notch height",
            )?;
            verify(
                approx(
                    frame.origin.y + frame.size.height,
                    display.frame.origin.y + display.frame.size.height,
                ),
                "notch did not anchor to the screen top",
            )?;
            capture(shell.view.view(), captures, "01-collapsed")?;
            println!(
                "accessory=true tray-items={} display={:?} hardware-notch={} on-active-space={} notch={:.0}x{:.0} collapsed={:.0}x{:.0} foreground={current_pid:?}",
                menu.numberOfItems(),
                display.name,
                display.has_hardware_notch,
                shell.notch.isOnActiveSpace(),
                display.notch_width,
                display.notch_height,
                frame.size.width,
                frame.size.height
            );
            forced.set(Some(NSPoint::new(
                frame.origin.x + 15.0,
                frame.origin.y + 10.0,
            )));
            shell.pointer(Pointer::Entered);
        }
        Step::HoverExpanded => {
            check_route(shell, Surface::Sessions)?;
            verify(!shell.notch.isKeyWindow(), "hover made the notch key")?;
            capture(shell.view.view(), captures, "02-sessions")?;
            println!(
                "hover expanded={:.0}x{:.0} key=false",
                shell.notch.frame().size.width,
                shell.notch.frame().size.height
            );
            forced.set(None);
            shell.pointer(Pointer::Exited);
        }
        Step::HoverCollapsed => {
            verify(
                !shell.expanded.get()
                    && approx(shell.notch.frame().size.height, display.notch_height),
                "hover exit did not collapse",
            )?;
            println!(
                "hover exit collapsed={:.0}x{:.0}",
                shell.notch.frame().size.width,
                shell.notch.frame().size.height
            );
            menu.performActionForItemAtIndex(0);
        }
        Step::KeyboardEntry => {
            check_route(shell, Surface::Sessions)?;
            verify(
                shell.notch.isKeyWindow(),
                "explicit tray Open did not make the notch key",
            )?;
            verify(
                shell.notch.firstResponder().is_some_and(|responder| {
                    let button: &objc2_app_kit::NSResponder =
                        shell.view.button_for(Surface::Sessions);
                    std::ptr::eq(&*responder, button)
                }),
                "explicit tray Open did not focus the Sessions control",
            )?;
            println!("tray open key=true first-responder=Sessions foreground={current_pid:?}");
            for (code, route) in [
                (124, Surface::Focus),
                (123, Surface::Sessions),
                (123, Surface::Services),
                (115, Surface::Sessions),
                (119, Surface::Services),
                (115, Surface::Sessions),
            ] {
                send_key(shell, "\u{f700}", code)?;
                let responder: &objc2_app_kit::NSResponder = shell.view.button_for(route);
                verify(
                    shell.surface.get() == route
                        && shell
                            .notch
                            .firstResponder()
                            .is_some_and(|selected| std::ptr::eq(&*selected, responder)),
                    "Arrow/Home/End did not select and focus the expected tab",
                )?;
            }
            println!("native roving keys select and focus tabs, including wrap and Home/End");
            send_key(shell, "\t", 48)?;
            let focused: &objc2_app_kit::NSResponder = shell.view.button_for(Surface::Focus);
            verify(
                shell
                    .notch
                    .firstResponder()
                    .is_some_and(|responder| std::ptr::eq(&*responder, focused)),
                "Tab did not move focus to the next native control",
            )?;
            send_key(shell, " ", 49)?;
            println!("keyboard Tab → Focus and Space activated the route");
        }
        Step::Route(route) => {
            check_route(shell, route)?;
            println!(
                "route={} width={:.0} accessible=true key={} foreground={current_pid:?}",
                route.title(),
                shell.notch.frame().size.width,
                shell.notch.isKeyWindow()
            );
            capture(
                shell.view.view(),
                captures,
                &format!("route-{}", route.title().to_lowercase()),
            )?;
            match route {
                Surface::Focus => shell.view.button_for(Surface::Usage).activate(),
                Surface::Usage => shell.view.button_for(Surface::Runtime).activate(),
                Surface::Runtime => shell.view.button_for(Surface::Services).activate(),
                Surface::Services => shell.view.button_for(Surface::Setup).activate(),
                Surface::Setup => {
                    if !shell.notch.isKeyWindow() {
                        menu.performActionForItemAtIndex(0);
                    }
                    verify(
                        shell.notch.isKeyWindow(),
                        "tray Open did not start Setup keyboard entry",
                    )?;
                    send_key(shell, "\u{1b}", 53)?;
                    verify(
                        shell.surface.get() == Surface::Services && shell.notch.isKeyWindow(),
                        "Setup Escape did not return to Services with keyboard navigation",
                    )?;
                    send_key(shell, "\u{1b}", 53)?;
                }
                Surface::Sessions => return Err("unreachable route step".into()),
            }
        }
        Step::EscapedPanel => {
            verify(
                !shell.expanded.get() && !shell.notch.isKeyWindow(),
                "Escape did not close and release keyboard focus",
            )?;
            println!("Escape returned Setup → Services → collapsed");
            menu.performActionForItemAtIndex(1);
        }
        Step::Companion => {
            check_pet(shell, PetPurpose::Companion)?;
            capture(prototype.view.view(), captures, "03-companion")?;
            prototype.view.close_button().activate();
        }
        Step::CompanionClosed => {
            verify(
                !prototype.panel.isVisible() && prototype.purpose.get().is_none(),
                "Hide Pet did not close the companion",
            )?;
            shell.view.button_for(Surface::Setup).activate();
        }
        Step::Preview => {
            check_route(shell, Surface::Setup)?;
            shell.view.pet_button().activate();
            check_pet(shell, PetPurpose::Preview)?;
            capture(prototype.view.view(), captures, "04-preview")?;
            prototype.view.close_button().activate();
            verify(
                !prototype.panel.isVisible(),
                "Close Pet preview did not close the window",
            )?;
        }
        Step::Quit => {
            println!("tray Quit dispatched foreground={current_pid:?}");
            menu.performActionForItemAtIndex(3);
        }
    }
    Ok(())
}

fn check_route(shell: &Shell, route: Surface) -> Result<(), String> {
    verify(
        shell.expanded.get() && shell.surface.get() == route,
        "route did not become visible",
    )?;
    let actual_width = shell.notch.frame().size.width;
    let (display, _) = shell.get_display().ok_or("display unavailable")?;
    let expected_width =
        Surface::WIDTH.min((display.frame.size.width - 24.0).max(display.notch_width));
    verify(
        approx(actual_width, expected_width),
        "route did not reach its target width",
    )?;
    let button = shell.view.button_for(route);
    verify(
        button
            .accessibilityLabel()
            .is_some_and(|label| label.to_string() == route.title()),
        "native navigation label missing",
    )
}

fn check_pet(shell: &Shell, purpose: PetPurpose) -> Result<(), String> {
    let prototype = shell.prototype.as_ref().ok_or("prototype unavailable")?;
    verify(
        prototype.purpose.get() == Some(purpose)
            && prototype.panel.isVisible()
            && !prototype.panel.isKeyWindow(),
        "Pet did not show passively",
    )?;
    let (display, _) = shell.get_display().ok_or("display unavailable")?;
    let expected = display.pet_frame(116.0, 88.0);
    let actual = prototype.panel.frame();
    verify(
        approx(actual.origin.x, expected.origin.x)
            && approx(actual.origin.y, expected.origin.y)
            && approx(actual.size.width, expected.size.width)
            && approx(actual.size.height, expected.size.height),
        "Pet frame does not match the selected display",
    )?;
    println!(
        "Pet {purpose:?} visible=true key=false frame={:.0}x{:.0} at ({:.0}, {:.0})",
        actual.size.width, actual.size.height, actual.origin.x, actual.origin.y
    );
    Ok(())
}

pub(crate) fn send_key(shell: &Shell, key: &str, key_code: u16) -> Result<(), String> {
    let key = NSString::from_str(key);
    let event = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
        NSEventType::KeyDown, NSPoint::ZERO, NSEventModifierFlags::empty(), 0.0,
        shell.notch.windowNumber(), None, &key, &key, false, key_code,
    ).ok_or("could not create native key event")?;
    shell.notch.sendEvent(&event);
    Ok(())
}

pub(crate) fn capture(view: &NSView, directory: Option<&Path>, name: &str) -> Result<(), String> {
    let Some(directory) = directory else {
        return Ok(());
    };
    std::fs::create_dir_all(directory).map_err(|error| error.to_string())?;
    let bounds = view.bounds();
    let bitmap = view
        .bitmapImageRepForCachingDisplayInRect(bounds)
        .ok_or("no native bitmap")?;
    view.cacheDisplayInRect_toBitmapImageRep(bounds, &bitmap);
    // SAFETY: An empty PNG properties dictionary has no mistyped entries.
    let png = unsafe {
        bitmap.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new())
    }
    .ok_or("AppKit could not encode the native bitmap")?;
    std::fs::write(directory.join(format!("{name}.png")), png.to_vec())
        .map_err(|error| error.to_string())
}

fn verify(condition: bool, message: &str) -> Result<(), String> {
    condition.then_some(()).ok_or_else(|| message.to_owned())
}

fn approx(actual: f64, expected: f64) -> bool {
    (actual - expected).abs() < 1.0
}

fn fixture(surface: Surface) -> Board {
    let section = |title: &str, rows: &[(&str, &str, &str)]| Section {
        title: title.into(),
        rows: rows
            .iter()
            .map(|&(title, detail, status)| Row {
                title: title.into(),
                detail: detail.into(),
                status: status.into(),
            })
            .collect(),
    };
    let sections = match surface {
        Surface::Sessions => vec![
            section(
                "Active",
                &[
                    ("example-app", "Codex · Native shell", "Working"),
                    ("docs", "Letta Code · Draft outline", "Needs input"),
                ],
            ),
            section(
                "Completed",
                &[("local-tools", "Cursor · Workspace cleanup", "Done")],
            ),
        ],
        Surface::Focus => vec![section(
            "Focus tools",
            &[
                ("Pomodoro", "Focus · 25 min", "Ready"),
                ("Stopwatch", "Elapsed time", "00:00"),
                ("Move", "Squat and overhead reach", "Ready"),
            ],
        )],
        Surface::Usage => vec![section(
            "Providers",
            &[
                ("Codex", "Five-hour quota", "72%"),
                ("Antigravity", "Weekly quota", "48%"),
                ("Claude Code", "No fixture for this provider", "Unavailable"),
                ("Cursor", "On-demand usage", "31%"),
            ],
        )],
        Surface::Runtime => vec![section(
            "Agent processes",
            &[
                ("Codex", "example-app · one worker", "CPU 3.2%"),
                ("Letta Code", "docs", "MEM 148 MB"),
            ],
        )],
        Surface::Services => vec![section(
            "Detected web frontends",
            &[
                ("example-app", "127.0.0.1:4173", "HTTP"),
                ("docs preview", "127.0.0.1:4321", "HTTP"),
            ],
        )],
        Surface::Setup => vec![section(
            "Companion",
            &[
                ("Display", "Built-in Retina Display", "Primary"),
                ("Pet", "Haloform · preview", "Ready"),
            ],
        )],
    };
    Board {
        summary: "Synthetic preview".into(),
        sections,
    }
}
