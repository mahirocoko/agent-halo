use std::cell::{Cell, OnceCell};
use std::ffi::OsStr;
use std::io::{BufRead, BufReader, Read, Write};
use std::mem::{MaybeUninit, size_of};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpStream};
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
    pub(crate) bridge: Option<PathBuf>,
    pub(crate) root: PathBuf,
    pub(crate) reopen: bool,
    pub(crate) completed: Rc<Cell<bool>>,
}

pub(crate) const PROFILE_PREFIX: &str = "agent-halo-app-smoke-";
const SESSION: &str = "native-app-smoke";

struct Probe {
    shell: Rc<Shell>,
    product: Rc<Product>,
    tray: Retained<NSStatusItem>,
    options: Options,
    event: std::sync::mpsc::Receiver<Result<(), String>>,
    port: u16,
    initial_layout: [f64; 3],
    escape_checked: Cell<bool>,
}

pub(crate) fn start(
    mtm: MainThreadMarker,
    shell: &Rc<Shell>,
    product: Rc<Product>,
    tray: Retained<NSStatusItem>,
    options: Options,
    outcome: Rc<OnceCell<Result<(), String>>>,
) {
    let port = product
        .fixture_port()
        .expect("integrated smoke requires a fixture port");
    if options.reopen {
        persistence::verify_reopened(mtm, shell, product, outcome);
        return;
    }
    let event = fixture_event(port, options.bridge.clone());
    let probe = Probe {
        shell: shell.clone(),
        initial_layout: product.focus_layout(),
        product,
        tray,
        options,
        event,
        port,
        escape_checked: Cell::new(false),
    };
    let phase = Cell::new(0);
    let start = Instant::now();
    let last = Cell::new(start);
    timer(0.1, true, move |timer| {
        let result = if start.elapsed() > Duration::from_secs(27) {
            Err(format!(
                "integrated smoke timed out at phase {}",
                phase.get()
            ))
        } else {
            probe.exercise(phase.get(), last.get())
        };
        match result {
            Ok(false) => {}
            Ok(true) if phase.get() == 17 => {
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
            event,
            port,
            initial_layout,
            escape_checked,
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
                match event.try_recv() {
                    Ok(result) => result?,
                    Err(std::sync::mpsc::TryRecvError::Empty) => return Ok(false),
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        return Err("fixture event worker stopped".into());
                    }
                }
                println!("bridge accepted isolated event on port {port}");
            }
            1 => {
                let Some(snapshot) = product.snapshot() else {
                    return Ok(false);
                };
                if !snapshot
                    .sessions
                    .iter()
                    .any(|row| row.conversation_id == SESSION)
                {
                    return Ok(false);
                }
                if !shell.notch.isVisible()
                    || shell.notch.isKeyWindow()
                    || NSApplication::sharedApplication(mtm).isActive()
                {
                    return Err("passive notch launch took focus or did not show".into());
                }
                if !shell.view.view().subviews().iter().any(|view| {
                    view.accessibilityLabel()
                        .is_some_and(|label| label.to_string().contains("Question"))
                }) {
                    return Err(
                        "Question fixture did not get the specific collapsed notch label".into(),
                    );
                }
                capture(shell.view.view(), captures, "01-collapsed")?;
                let menu = tray.menu(mtm).ok_or("missing native tray menu")?;
                menu.performActionForItemAtIndex(0);
            }
            2 if settled() => {
                let root = mounted(shell, Surface::Sessions)?;
                let button = find_button(&root, |button| {
                    button
                        .accessibilityLabel()
                        .is_some_and(|label| label.to_string().contains("session details"))
                })
                .ok_or("fixture session row missing from mounted Sessions view")?;
                click(&button);
                capture(shell.view.view(), captures, "02-sessions")?;
            }
            3 if settled() => {
                if !product
                    .snapshot()
                    .and_then(|snapshot| {
                        snapshot
                            .detail
                            .as_ref()
                            .map(|detail| detail.summary.conversation_id == SESSION)
                    })
                    .unwrap_or(false)
                {
                    return Ok(false);
                }
                capture(shell.view.view(), captures, "03-session-detail")?;
                println!("session row opened selected detail through the runtime controller");
                shell.handle(Action::Select(Surface::Focus));
            }
            4 if settled() => {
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
            5 if settled() => {
                if !product.stopwatch_running() {
                    return Err("native stopwatch did not start".into());
                }
                capture(shell.view.view(), captures, "04-focus-running")?;
                let root = mounted(shell, Surface::Focus)?;
                click(&*button_id(&root, "focus-stopwatch-finish")?);
                shell.handle(Action::Select(Surface::Usage));
            }
            6 if settled() => {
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
                capture(shell.view.view(), captures, "05-usage")?;
                if product.persisted_focus_layout() != Some(product.focus_layout()) {
                    return Err(
                        "Focus layout did not persist after leaving the mounted view".into(),
                    );
                }
                println!("Focus stopwatch started and finished; native Usage mounted");
                persistence::edit_usage(&root)?;
                shell.handle(Action::Select(Surface::Focus));
            }
            7 if settled() => {
                mounted(shell, Surface::Focus)?;
                if product.persisted_focus_layout() != Some(product.focus_layout())
                    || product.focus_layout() == *initial_layout
                {
                    return Err("Focus layout did not survive unmount and remount".into());
                }
                println!("Focus divider change persisted and survived mount → unmount → remount");
                shell.handle(Action::Select(Surface::Runtime));
            }
            8 if settled() => {
                mounted(shell, Surface::Runtime)?;
                capture(shell.view.view(), captures, "06-runtime")?;
                shell.handle(Action::Select(Surface::Services));
            }
            9 if settled() => {
                mounted(shell, Surface::Services)?;
                capture(shell.view.view(), captures, "07-services")?;
                shell.handle(Action::Select(Surface::Setup));
            }
            10 if settled() => {
                let root = mounted(shell, Surface::Setup)?;
                capture(shell.view.view(), captures, "08-setup")?;
                click(&*button_id(&root, "setup-pet")?);
                persistence::edit_setup(&root)?;
                click(&*button_id(&root, "setup-preview-pet")?);
            }
            11 if settled() => {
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
                    capture(&view, captures, "09-pet")?;
                }
                if !product.preview_visible() {
                    return Err("Setup did not observe its preview ownership".into());
                }
                shell.handle(Action::HidePet);
            }
            12 if settled() => {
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
                    // Preserve the keyboard failure while exercising independent persistence checks.
                    shell.handle(Action::Back);
                }
            }
            13 if settled() => {
                mounted(shell, Surface::Services)?;
                shell.handle(Action::Close);
            }
            14 if settled() => {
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
            15 if settled() => {
                let root = mounted(shell, Surface::Usage)?;
                persistence::check_usage(&root, product)?;
                capture(shell.view.view(), captures, "10-usage-remounted")?;
                shell.handle(Action::Select(Surface::Setup));
            }
            16 if settled() => {
                let root = mounted(shell, Surface::Setup)?;
                click(&*button_id(&root, "setup-pet")?);
                persistence::check_setup(&root)?;
                capture(shell.view.view(), captures, "11-setup-remounted")?;
                shell.handle(Action::Close);
            }
            17 if settled() => {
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

pub(crate) fn relaunch(root: &Path, bridge: Option<&Path>) -> Result<(), String> {
    let executable = std::env::current_exe().map_err(|error| error.to_string())?;
    let profile = root
        .file_name()
        .ok_or("The smoke profile has no basename")?;
    let mut command = Command::new(executable);
    command.arg("--smoke-reopen").arg(profile);
    if let Some(bridge) = bridge {
        command.arg(bridge);
    }
    let status = command.status().map_err(|error| error.to_string())?;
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
    let parent = process_identity(unsafe { libc::getppid() }).ok_or_else(denied)?;
    if parent.executable != executable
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

fn fixture_event(
    port: u16,
    bridge: Option<PathBuf>,
) -> std::sync::mpsc::Receiver<Result<(), String>> {
    let (send, receive) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let result = (|| {
            let bridge = match bridge {
                Some(path) => path,
                None => std::env::current_exe()
                    .map_err(|error| error.to_string())?
                    .with_file_name("halo-bridge"),
            };
            let bridge = bridge.canonicalize().map_err(|error| error.to_string())?;
            let body = serde_json::to_vec(&serde_json::json!({
                "version": 2, "id": "integrated-shell-fixture-event",
                "timestamp": chrono::Utc::now().to_rfc3339(), "conversationId": SESSION,
                "cwd": "/fixture/native-shell", "type": "attention_requested",
                "data": { "hookEventName": "AskUserQuestion", "source": "tool", "kind": "question", "toolName": "AskUserQuestion" }
            }))
            .map_err(|error| error.to_string())?;
            let mut stream = connect_owned_bridge(port, &bridge)?;
            send_fixture(&mut stream, port, &body)
        })();
        let _ = send.send(result);
    });
    receive
}

#[derive(Debug, PartialEq, Eq)]
struct ProcessIdentity {
    pid: i32,
    parent: i32,
    started: (u64, u64),
    executable: PathBuf,
}

#[derive(Debug, PartialEq, Eq)]
struct BridgeOwner {
    server: ProcessIdentity,
    supervisor: ProcessIdentity,
}

fn process_identity(pid: i32) -> Option<ProcessIdentity> {
    let mut info = MaybeUninit::<libc::proc_bsdinfo>::uninit();
    let size = size_of::<libc::proc_bsdinfo>() as i32;
    // SAFETY: The output buffer is writable for exactly the supplied size. We
    // read it only after libproc reports a complete PROC_PIDTBSDINFO result.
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
    let info = unsafe { info.assume_init() };
    if i32::try_from(info.pbi_pid).ok()? != pid {
        return None;
    }
    let mut path = [0_u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: libproc fills this fixed-size writable path buffer.
    let read = unsafe { libc::proc_pidpath(pid, path.as_mut_ptr().cast(), path.len() as u32) };
    if read <= 0 {
        return None;
    }
    let end = path.iter().position(|byte| *byte == 0)?;
    let executable = Path::new(OsStr::from_bytes(&path[..end]))
        .canonicalize()
        .ok()?;
    Some(ProcessIdentity {
        pid,
        parent: i32::try_from(info.pbi_ppid).ok()?,
        started: (info.pbi_start_tvsec, info.pbi_start_tvusec),
        executable,
    })
}

fn bridge_owner(server_pid: i32, bridge: &Path) -> Option<BridgeOwner> {
    let server = process_identity(server_pid)?;
    let supervisor = process_identity(server.parent)?;
    if supervisor.parent != i32::try_from(std::process::id()).ok()?
        || supervisor.executable != bridge
        || server.executable != bridge
        || server.started < supervisor.started
    {
        return None;
    }
    Some(BridgeOwner { server, supervisor })
}

#[derive(Debug, PartialEq, Eq)]
struct SocketRecord<'a> {
    pid: i32,
    endpoint: &'a str,
    state: &'a str,
}

// lsof emits a process set followed by its file sets. NUL-separated fields
// avoid ambiguity from paths or whitespace in other records.
fn socket_records(output: &str) -> Vec<SocketRecord<'_>> {
    let mut pid = None;
    let mut records = Vec::new();
    for set in output.lines() {
        if let Some(process) = set.strip_prefix('p') {
            pid = process.trim_end_matches('\0').parse().ok();
        } else if set.starts_with('f') {
            let mut fields = set.split('\0');
            let endpoint = fields.find_map(|field| field.strip_prefix('n'));
            let state = set.split('\0').find_map(|field| field.strip_prefix("TST="));
            if let (Some(pid), Some(endpoint), Some(state)) = (pid, endpoint, state) {
                records.push(SocketRecord {
                    pid,
                    endpoint,
                    state,
                });
            }
        }
    }
    records
}

fn inspect_sockets(port: u16, owner: Option<i32>) -> Result<String, String> {
    let mut command = Command::new("/usr/sbin/lsof");
    command.args(["-nP", "-S", "2", "-F0pfnT", &format!("-iTCP:{port}")]);
    if let Some(pid) = owner {
        command.args(["-a", "-p", &pid.to_string()]);
    } else {
        command.arg("-sTCP:LISTEN");
    }
    let output = command
        .output()
        .map_err(|error| format!("Could not inspect the fixture listener: {error}"))?;
    if output.status.success() {
        String::from_utf8(output.stdout).map_err(|_| "Invalid fixture socket listing".into())
    } else if output.status.code() == Some(1)
        && output.stdout.is_empty()
        && output.stderr.is_empty()
    {
        Ok(String::new())
    } else {
        Err("Could not verify fixture socket ownership".into())
    }
}

fn find_bridge(port: u16, bridge: &Path) -> Result<Option<BridgeOwner>, String> {
    let endpoint = format!("127.0.0.1:{port}");
    let listing = inspect_sockets(port, None)?;
    let sockets = socket_records(&listing);
    match sockets.as_slice() {
        [] if listing.is_empty() => Ok(None),
        [socket] if socket.endpoint == endpoint && socket.state == "LISTEN" => {
            bridge_owner(socket.pid, bridge).map(Some).ok_or_else(|| {
                "Fixture port is already owned by a process outside this app's bridge".into()
            })
        }
        _ => Err("Fixture port has an unexpected or ambiguous listener".into()),
    }
}

fn connect_owned_bridge(port: u16, bridge: &Path) -> Result<TcpStream, String> {
    if port < 1024 || port == halo_core::bridge::DEFAULT_PORT {
        return Err("Expected an isolated fixture port".into());
    }

    let deadline = Instant::now() + Duration::from_secs(8);
    let endpoint = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port));
    let listener_address = endpoint.to_string();
    while Instant::now() < deadline {
        if let Some(owner) = find_bridge(port, bridge)? {
            let stream =
                TcpStream::connect_timeout(&endpoint, Duration::from_secs(1)).map_err(|error| {
                    format!("Could not connect to the owned fixture bridge: {error}")
                })?;
            let local = stream.local_addr().map_err(|error| error.to_string())?;
            let reverse = format!("{endpoint}->{local}");
            // The handshake can complete before the server accepts the socket.
            // Wait for the accepted endpoint without sending any HTTP bytes.
            let accept_deadline = (Instant::now() + Duration::from_secs(1)).min(deadline);
            while Instant::now() < accept_deadline {
                let listing = inspect_sockets(port, Some(owner.server.pid))?;
                let sockets = socket_records(&listing);
                let has_socket = |name: &str, state: &str| {
                    sockets.iter().any(|socket| {
                        socket.pid == owner.server.pid
                            && socket.endpoint == name
                            && socket.state == state
                    })
                };
                if !has_socket(&listener_address, "LISTEN")
                    || bridge_owner(owner.server.pid, bridge).as_ref() != Some(&owner)
                {
                    break;
                }
                // Keep this socket after checking it. A new HTTP connection would
                // let a process that just took over the port receive the fixture.
                if has_socket(&reverse, "ESTABLISHED") {
                    return Ok(stream);
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            return Err("Fixture bridge did not own the established connection".into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err("This app's bridge did not acquire the isolated fixture port".into())
}

fn send_fixture(stream: &mut TcpStream, port: u16, body: &[u8]) -> Result<(), String> {
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .map_err(|error| error.to_string())?;
    stream
        .set_write_timeout(Some(Duration::from_secs(2)))
        .map_err(|error| error.to_string())?;
    write!(
        stream,
        "POST /ingest HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )
    .map_err(|error| error.to_string())?;
    stream.write_all(body).map_err(|error| error.to_string())?;

    let mut status = String::new();
    BufReader::new(stream)
        .take(256)
        .read_line(&mut status)
        .map_err(|error| error.to_string())?;
    let mut fields = status.split_ascii_whitespace();
    if status.ends_with("\r\n") && fields.next() == Some("HTTP/1.1") && fields.next() == Some("202")
    {
        Ok(())
    } else {
        Err("Owned fixture bridge did not accept the event".into())
    }
}

#[cfg(test)]
mod listener_tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn lsof_file_records_keep_listener_and_accepted_endpoint_distinct() {
        let output = concat!(
            "p42\0\n",
            "f3\0n127.0.0.1:9001\0TST=LISTEN\0TQR=0\0\n",
            "f4\0n127.0.0.1:9001->127.0.0.1:9002\0TST=ESTABLISHED\0\n",
            "p43\0\n",
            "f5\0n127.0.0.1:9002->127.0.0.1:9001\0TST=ESTABLISHED\0\n"
        );
        assert_eq!(
            socket_records(output),
            [
                SocketRecord {
                    pid: 42,
                    endpoint: "127.0.0.1:9001",
                    state: "LISTEN"
                },
                SocketRecord {
                    pid: 42,
                    endpoint: "127.0.0.1:9001->127.0.0.1:9002",
                    state: "ESTABLISHED"
                },
                SocketRecord {
                    pid: 43,
                    endpoint: "127.0.0.1:9002->127.0.0.1:9001",
                    state: "ESTABLISHED"
                },
            ],
        );
    }

    #[test]
    fn a_live_unowned_listener_gets_no_connection_or_fixture_data() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let own_executable = std::env::current_exe().unwrap().canonicalize().unwrap();
        let error = connect_owned_bridge(port, &own_executable).unwrap_err();
        assert!(error.contains("outside this app's bridge"), "{error}");
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }
}
