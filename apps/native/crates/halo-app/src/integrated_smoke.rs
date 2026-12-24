use std::cell::{Cell, OnceCell};
use std::ffi::OsStr;
use std::mem::{MaybeUninit, size_of};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::time::{Duration, Instant};

use halo_ui::{Action, Surface};
use objc2::rc::Retained;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSAccessibility, NSApplication, NSButton, NSControl, NSStatusItem, NSView, NSWindowStyleMask,
};

use crate::product::Product;
use crate::shell::{Shell, timer};
use crate::smoke::{capture, foreground, send_key};

#[path = "persistence_smoke.rs"]
mod persistence;

#[derive(Clone)]
pub(crate) struct Options {
    pub(crate) capture_directory: Option<PathBuf>,
    pub(crate) root: PathBuf,
    pub(crate) reopen: bool,
    pub(crate) completed: Rc<Cell<bool>>,
}

pub(crate) const PROFILE_PREFIX: &str = "agent-halo-app-smoke-";

struct Probe {
    shell: Rc<Shell>,
    product: Rc<Product>,
    tray: Retained<NSStatusItem>,
    options: Options,
    initial_layout: [f64; 3],
    escape_checked: Cell<bool>,
    power_refreshes_before_bg: Cell<u64>,
}

pub(crate) fn start(
    mtm: MainThreadMarker,
    shell: &Rc<Shell>,
    product: Rc<Product>,
    tray: Retained<NSStatusItem>,
    options: Options,
    outcome: Rc<OnceCell<Result<(), String>>>,
) {
    if options.reopen {
        persistence::verify_reopened(mtm, shell, product, outcome);
        return;
    }
    let probe = Probe {
        shell: shell.clone(),
        initial_layout: product.focus_layout(),
        product,
        tray,
        options,
        escape_checked: Cell::new(false),
        power_refreshes_before_bg: Cell::new(0),
    };
    let phase = Cell::new(0);
    let start = Instant::now();
    let last = Cell::new(start);
    timer(0.1, true, move |timer| {
        let result = if start.elapsed() > Duration::from_secs(24) {
            Err(format!(
                "integrated smoke timed out at phase {}",
                phase.get()
            ))
        } else {
            probe.exercise(phase.get(), last.get())
        };
        match result {
            Ok(false) => {}
            Ok(true) if phase.get() == 15 => {
                timer.invalidate();
                probe.options.completed.set(true);
                let result = if probe.escape_checked.get() {
                    Ok(())
                } else {
                    Err("AppKit did not grant a key window for the Setup Escape test".into())
                };
                outcome.set(result).ok();
                crate::stop_product(mtm, &probe.product);
            }
            Ok(true) => {
                phase.set(phase.get() + 1);
                last.set(Instant::now());
            }
            Err(error) => {
                timer.invalidate();
                outcome
                    .set(Err(format!(
                        "integrated smoke phase {}: {error}",
                        phase.get()
                    )))
                    .ok();
                crate::stop_product(mtm, &probe.product);
            }
        }
    });
}

impl Probe {
    fn exercise(&self, phase: u8, since: Instant) -> Result<bool, String> {
        let Self {
            shell,
            product,
            tray,
            options,
            initial_layout,
            escape_checked,
            power_refreshes_before_bg,
        } = self;
        let mtm = shell.view.view().mtm();
        let captures = options.capture_directory.as_deref();
        if foreground()
            .is_some_and(|application| application.processIdentifier() == std::process::id() as i32)
        {
            return Err("Halo became the foreground process".into());
        }
        let settled = || since.elapsed() >= Duration::from_millis(420);
        match phase {
            0 => {
                if !shell.notch.isVisible()
                    || shell.notch.isKeyWindow()
                    || NSApplication::sharedApplication(mtm).isActive()
                {
                    return Err("passive notch launch took focus or did not show".into());
                }
                capture(shell.view.view(), captures, "01-collapsed")?;
                power_refreshes_before_bg.set(shell.power_appearance_refreshes());
                post_power_state_from_background_thread()?;
                let menu = tray.menu(mtm).ok_or("missing native tray menu")?;
                menu.performActionForItemAtIndex(0);
            }
            1 if settled() => {
                mounted(shell, Surface::Usage)?;
                if shell.power_appearance_refreshes() <= power_refreshes_before_bg.get() {
                    return Err(
                        "background power-state notification did not refresh collapsed shell on main thread"
                            .into(),
                    );
                }
                power_refreshes_before_bg.set(shell.power_appearance_refreshes());
                post_power_state_from_background_thread()?;
                println!("Default launch opened on Usage");
                shell.handle(Action::Select(Surface::Focus));
            }
            2 if settled() => {
                if shell.power_appearance_refreshes() <= power_refreshes_before_bg.get() {
                    return Err(
                        "background power-state notification did not refresh expanded shell on main thread"
                            .into(),
                    );
                }
                println!(
                    "Background power-state notifications refreshed shell appearance on the main thread"
                );
                let root = mounted(shell, Surface::Focus)?;
                if initial_layout
                    .iter()
                    .zip([0.40, 0.32, 0.28])
                    .any(|(seen, expected)| (seen - expected).abs() > 1e-9)
                {
                    return Err(
                        "Fresh Focus layout does not match the 40/32/28 Home defaults".into(),
                    );
                }
                let divider = native_control(&root, "focus-divider-0")
                    .ok_or("Missing native Focus divider")?;
                shell.handle(Action::Open);
                if !shell.notch.makeFirstResponder(Some(&divider)) {
                    return Err("Focus divider did not receive keyboard focus".into());
                }
                send_key(shell, "\u{f703}", 124)?;
                if product.focus_layout() == *initial_layout {
                    return Err("Native Focus divider arrow did not change layout".into());
                }
                click(&*button_id(&root, "focus-stopwatch-start")?);
            }
            3 if settled() => {
                if !product.stopwatch_running() {
                    return Err("native stopwatch did not start".into());
                }
                capture(shell.view.view(), captures, "02-focus-running")?;
                let root = mounted(shell, Surface::Focus)?;
                click(&*button_id(&root, "focus-stopwatch-finish")?);
                shell.handle(Action::Select(Surface::Usage));
            }
            4 if settled() => {
                if product.persisted_usage_count() < 4 {
                    if since.elapsed() < Duration::from_secs(5) {
                        return Ok(false);
                    }
                    return Err(
                        "Usage did not write all four validated fixture cache records".into(),
                    );
                }
                let root = mounted(shell, Surface::Usage)?;
                println!("Four validated provider Usage snapshots saved under the isolated root");
                if product.stopwatch_running() {
                    return Err("native stopwatch did not finish".into());
                }
                capture(shell.view.view(), captures, "03-usage")?;
                if product.persisted_focus_layout() != Some(product.focus_layout()) {
                    return Err(
                        "Focus layout did not persist after leaving the mounted view".into(),
                    );
                }
                println!("Focus stopwatch started and finished; native Usage mounted");
                persistence::edit_usage(&root)?;
                shell.handle(Action::Select(Surface::Focus));
            }
            5 if settled() => {
                mounted(shell, Surface::Focus)?;
                if product.persisted_focus_layout() != Some(product.focus_layout())
                    || product.focus_layout() == *initial_layout
                {
                    return Err("Focus layout did not survive unmount and remount".into());
                }
                println!("Focus divider change persisted and survived mount → unmount → remount");
                shell.handle(Action::Select(Surface::Runtime));
            }
            6 if settled() => {
                mounted(shell, Surface::Runtime)?;
                capture(shell.view.view(), captures, "04-runtime")?;
                shell.handle(Action::Select(Surface::Services));
            }
            7 if settled() => {
                mounted(shell, Surface::Services)?;
                capture(shell.view.view(), captures, "05-services")?;
                shell.handle(Action::Select(Surface::Setup));
            }
            8 if settled() => {
                let root = mounted(shell, Surface::Setup)?;
                capture(shell.view.view(), captures, "06-setup-permissions")?;
                click(&*button_id(&root, "setup-display")?);
                persistence::edit_setup_finish(&root)?;
                click(&*button_id(&root, "setup-pet")?);
                persistence::edit_setup(&root)?;
                capture(shell.view.view(), captures, "07-setup-pet")?;
                click(&*button_id(&root, "setup-preview-pet")?);
            }
            9 if settled() => {
                let app = NSApplication::sharedApplication(mtm);
                let pet = app
                    .windows()
                    .iter()
                    .find(|window| {
                        window.windowNumber() != shell.notch.windowNumber()
                            && window.isVisible()
                            && window
                                .styleMask()
                                .contains(NSWindowStyleMask::NonactivatingPanel)
                    })
                    .ok_or("dedicated companion window missing")?;
                if pet.isKeyWindow() {
                    return Err("passive Pet preview became key".into());
                }
                if let Some(view) = pet.contentView() {
                    capture(&view, captures, "08-pet")?;
                }
                if !product.preview_visible() {
                    return Err("Setup did not observe its preview ownership".into());
                }
                shell.handle(Action::HidePet);
            }
            10 if settled() => {
                let app = NSApplication::sharedApplication(mtm);
                let companion_visible = app.windows().iter().any(|window| {
                    window.windowNumber() != shell.notch.windowNumber()
                        && window.isVisible()
                        && window
                            .styleMask()
                            .contains(NSWindowStyleMask::NonactivatingPanel)
                });
                if product.preview_visible() || companion_visible {
                    return Err("A stale Pet action survived explicit Hide".into());
                }
                println!("Passive Pet preview showed and stayed hidden after explicit Hide");
                shell.handle(Action::Open);
                if shell.notch.isKeyWindow() {
                    send_key(shell, "\u{1b}", 53)?;
                    escape_checked.set(true);
                } else {
                    shell.handle(Action::Back);
                }
            }
            11 if settled() => {
                mounted(shell, Surface::Services)?;
                shell.handle(Action::Close);
            }
            12 if settled() => {
                if shell.view.mounted_surface().is_some() || shell.notch.isKeyWindow() {
                    return Err(
                        "collapse did not unmount the last route and release keyboard focus".into(),
                    );
                }
                if escape_checked.get() {
                    println!("Setup Escape returned to Services");
                }
                println!("Collapse detached the Services AppKit view");
                shell.handle(Action::Select(Surface::Usage));
            }
            13 if settled() => {
                let root = mounted(shell, Surface::Usage)?;
                persistence::check_usage(&root, product)?;
                capture(shell.view.view(), captures, "09-usage-remounted")?;
                shell.handle(Action::Select(Surface::Setup));
            }
            14 if settled() => {
                let root = mounted(shell, Surface::Setup)?;
                click(&*button_id(&root, "setup-display")?);
                persistence::check_setup_finish(&root)?;
                capture(shell.view.view(), captures, "10-setup-display")?;
                click(&*button_id(&root, "setup-pet")?);
                persistence::check_setup(&root)?;
                shell.handle(Action::Close);
            }
            15 if settled() => {
                if shell.view.mounted_surface().is_some() {
                    return Err("Persistence sweep left an AppKit route mounted".into());
                }
                println!(
                    "Usage visibility, widths and cached cards plus Setup completion preference survived unmount → remount"
                );
            }
            _ => return Ok(false),
        }
        Ok(true)
    }
}

pub(crate) fn relaunch(root: &Path) -> Result<(), String> {
    let executable = std::env::current_exe().map_err(|error| error.to_string())?;
    let profile = root
        .file_name()
        .ok_or("The smoke profile has no basename")?;
    let status = Command::new(executable)
        .arg("--smoke-reopen")
        .arg(profile)
        .status()
        .map_err(|error| error.to_string())?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("Persistence relaunch failed with {status}"))
    }
}

pub(crate) fn reopen_profile(profile: &OsStr) -> Result<PathBuf, String> {
    let denied = || "Only the parent smoke process can reopen its isolated profile".to_owned();
    let executable = std::env::current_exe()
        .and_then(|path| path.canonicalize())
        .map_err(|error| error.to_string())?;
    // SAFETY: getppid reads this process's current parent PID.
    let parent = process_executable(unsafe { libc::getppid() }).ok_or_else(denied)?;
    if parent != executable
        || !profile.as_bytes().starts_with(PROFILE_PREFIX.as_bytes())
        || profile.as_bytes().contains(&b'/')
    {
        return Err(denied());
    }
    let root = std::env::temp_dir()
        .canonicalize()
        .map_err(|error| error.to_string())?
        .join(profile);
    let metadata = root.symlink_metadata().map_err(|error| error.to_string())?;
    // SAFETY: geteuid reads this process's effective user ID.
    if !metadata.is_dir()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.mode() & 0o077 != 0
    {
        return Err(denied());
    }
    Ok(root)
}

fn process_executable(pid: i32) -> Option<PathBuf> {
    let mut info = MaybeUninit::<libc::proc_bsdinfo>::uninit();
    let size = size_of::<libc::proc_bsdinfo>() as i32;
    let read = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    if read != size {
        return None;
    }
    let mut path = [0_u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    let read = unsafe { libc::proc_pidpath(pid, path.as_mut_ptr().cast(), path.len() as u32) };
    if read <= 0 {
        return None;
    }
    let raw = PathBuf::from(OsStr::from_bytes(&path[..read as usize]));
    raw.canonicalize().ok()
}

fn mounted(shell: &Shell, route: Surface) -> Result<Retained<NSView>, String> {
    let view = shell.view.mounted_view().ok_or("no route view mounted")?;
    if shell.view.mounted_surface() != Some(route) || view.window().is_none() {
        return Err(format!(
            "{} did not attach to the AppKit window",
            route.title()
        ));
    }
    println!(
        "mounted {} {:.0}×{:.0}",
        route.title(),
        shell.notch.frame().size.width,
        shell.notch.frame().size.height
    );
    Ok(view)
}

fn native_control(view: &NSView, id: &str) -> Option<Retained<NSControl>> {
    if view.isHiddenOrHasHiddenAncestor() {
        return None;
    }
    if let Some(control) = view.downcast_ref::<NSControl>()
        && control
            .accessibilityIdentifier()
            .is_some_and(|value| value.to_string() == id)
    {
        use objc2::Message;
        return Some(control.retain());
    }
    view.subviews()
        .iter()
        .find_map(|child| native_control(&child, id))
}

fn button_id(view: &NSView, id: &str) -> Result<Retained<NSButton>, String> {
    find_button(view, |button| {
        button
            .accessibilityIdentifier()
            .is_some_and(|name| name.to_string() == id)
    })
    .ok_or_else(|| format!("Missing native button {id}"))
}

fn find_button(view: &NSView, predicate: impl Fn(&NSButton) -> bool) -> Option<Retained<NSButton>> {
    fn find(view: &NSView, predicate: &impl Fn(&NSButton) -> bool) -> Option<Retained<NSButton>> {
        if view.isHiddenOrHasHiddenAncestor() {
            return None;
        }
        if let Some(button) = view
            .downcast_ref::<NSButton>()
            .filter(|button| button.isEnabled() && predicate(button))
        {
            use objc2::Message;
            return Some(button.retain());
        }
        view.subviews()
            .iter()
            .find_map(|child| find(&child, predicate))
    }
    find(view, &predicate)
}

fn click(button: &NSButton) {
    // SAFETY: Every control was discovered in the mounted AppKit tree, with its original owner/target.
    unsafe { button.performClick(None) };
}

fn post_power_state_from_background_thread() -> Result<(), String> {
    // Do not join synchronously on the main thread: other framework observers for
    // `NSProcessInfoPowerStateDidChangeNotification` may enqueue work onto the main queue and
    // wait for it inside `_CFXNotificationPost`.
    std::thread::Builder::new()
        .name("halo-smoke-bg-power".into())
        .spawn(|| {
            // SAFETY: Process-lifetime Foundation notification constant; NSNotificationCenter is
            // thread-safe for posting notifications from background threads.
            unsafe extern "C" {
                static NSProcessInfoPowerStateDidChangeNotification:
                    &'static objc2_foundation::NSString;
            }
            unsafe {
                objc2_foundation::NSNotificationCenter::defaultCenter()
                    .postNotificationName_object(
                        NSProcessInfoPowerStateDidChangeNotification,
                        None,
                    );
            }
        })
        .map(|_| ())
        .map_err(|error| format!("failed to spawn background power-state thread: {error}"))
}
