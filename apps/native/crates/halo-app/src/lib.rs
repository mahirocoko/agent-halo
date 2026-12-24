mod integrated_smoke;
mod power_product;
mod product;
mod shell;
mod smoke;
mod system_product;

use std::cell::{Cell, OnceCell, RefCell};
use std::ffi::c_void;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, Ordering};

use halo_platform::{Display, DisplayPreference};
use halo_ui::{Action, Ambient, Board, PetPurpose, Surface};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject, Sel};
use objc2::{
    AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, extern_methods,
    msg_send, sel,
};
use objc2_app_kit::{
    NSAccessibility, NSApplication, NSApplicationActivationPolicy, NSApplicationDelegate,
    NSApplicationDidChangeScreenParametersNotification, NSApplicationTerminateReply, NSEvent,
    NSEventModifierFlags, NSEventType, NSImage, NSMenu, NSMenuItem, NSStatusBar, NSStatusItem,
    NSVariableStatusItemLength, NSWorkspace, NSWorkspaceActiveSpaceDidChangeNotification,
};
use objc2_foundation::{
    NSData, NSNotification, NSNotificationCenter, NSObject, NSObjectProtocol, NSPoint, NSSize,
    ns_string,
};
use product::Product;
use shell::Shell;

const TRAY_ICON_PNG: &[u8] = include_bytes!("../../../resources/tray-icon.png");

thread_local! {
    static ACTIVE_SHELL: RefCell<Option<Weak<Shell>>> = const { RefCell::new(None) };
}

static POWER_APPEARANCE_PENDING: AtomicBool = AtomicBool::new(false);

fn schedule_power_appearance_refresh() {
    if POWER_APPEARANCE_PENDING
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    unsafe extern "C" {
        static _dispatch_main_q: c_void;
        fn dispatch_async_f(
            queue: *const c_void,
            context: *mut c_void,
            work: extern "C" fn(*mut c_void),
        );
    }
    extern "C" fn drain(_context: *mut c_void) {
        POWER_APPEARANCE_PENDING.store(false, Ordering::Release);
        let shell = ACTIVE_SHELL.with(|slot| slot.borrow().as_ref().and_then(Weak::upgrade));
        if let Some(shell) = shell {
            shell.refresh_power_appearance();
        }
    }
    // SAFETY: `_dispatch_main_q` is libSystem's static main queue; `drain` takes no owned pointer.
    unsafe {
        dispatch_async_f(&raw const _dispatch_main_q, std::ptr::null_mut(), drain);
    }
}

define_class!(
    // SAFETY: Stateless AnyThread NSObject subclass with no ivars. Foundation posts
    // `NSProcessInfoPowerStateDidChangeNotification` on a background GCD queue; this handler
    // only flips an atomic flag and enqueues a main-queue drain via `dispatch_async_f`.
    #[unsafe(super(NSObject))]
    #[name = "AgentHaloPowerObserver"]
    struct PowerObserver;

    impl PowerObserver {
        #[unsafe(method(haloPowerAppearanceChanged:))]
        fn power_appearance_changed(&self, _notification: &NSNotification) {
            schedule_power_appearance_refresh();
        }
    }
);

impl PowerObserver {
    extern_methods!(
        #[unsafe(method(new))]
        fn new() -> Retained<Self>;
    );
}

/// Main-thread projection handle. It stops targeting the shell after the AppKit run loop exits.
#[derive(Clone)]
pub struct ShellHandle(Weak<Shell>);

impl ShellHandle {
    pub fn set_board(&self, surface: Surface, board: Board) {
        if let Some(shell) = self.0.upgrade() {
            shell.set_board(surface, board);
        }
    }

    pub fn set_ambient(&self, ambient: Option<Ambient>) {
        if let Some(shell) = self.0.upgrade() {
            shell.set_ambient(ambient);
        }
    }

    pub fn set_display(&self, preference: Option<DisplayPreference>) {
        if let Some(shell) = self.0.upgrade() {
            shell.set_display(preference);
        }
    }

    pub fn current_display(&self) -> Option<(Display, bool)> {
        self.0.upgrade()?.get_display()
    }

    pub fn show_pet(&self, purpose: PetPurpose) {
        if let Some(shell) = self.0.upgrade() {
            shell.handle(Action::ShowPet(purpose));
        }
    }

    pub fn hide_pet(&self) {
        if let Some(shell) = self.0.upgrade() {
            shell.handle(Action::HidePet);
        }
    }
}

type Ready = Box<dyn FnOnce(ShellHandle)>;

#[derive(Clone)]
enum Mode {
    Production,
    ShellSmoke(smoke::Options),
    IntegratedSmoke(integrated_smoke::Options),
}

struct DelegateState {
    ready: RefCell<Option<Ready>>,
    shell: OnceCell<Rc<Shell>>,
    power_observer: OnceCell<Retained<PowerObserver>>,
    tray: OnceCell<Retained<NSStatusItem>>,
    mode: Mode,
    product: OnceCell<Rc<Product>>,
    quit_started: std::cell::Cell<bool>,
    outcome: Rc<OnceCell<Result<(), String>>>,
}

define_class!(
    // SAFETY: This delegate is installed only on sharedApplication and receives main-thread events.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "AgentHaloAppDelegate"]
    #[ivars = DelegateState]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl NSApplicationDelegate for Delegate {
        #[unsafe(method(applicationDidFinishLaunching:))]
        fn did_finish_launching(&self, _notification: &NSNotification) {
            self.launch();
        }

        #[unsafe(method(applicationShouldTerminate:))]
        fn should_terminate(&self, _app: &NSApplication) -> NSApplicationTerminateReply {
            // TerminateNow exits inside AppKit and bypasses the smoke runner's cleanup.
            if !matches!(self.ivars().mode, Mode::Production) {
                if let Some(product) = self.ivars().product.get() {
                    stop_product(self.mtm(), product);
                } else {
                    stop(self.mtm());
                }
                return NSApplicationTerminateReply::TerminateCancel;
            }
            let Some(product) = self.ivars().product.get() else {
                return NSApplicationTerminateReply::TerminateNow;
            };
            product.shutdown();
            if product.is_stopped() {
                return NSApplicationTerminateReply::TerminateNow;
            }
            let mtm = self.mtm();
            let product = Rc::downgrade(product);
            shell::timer(0.025, true, move |timer| {
                if product.upgrade().is_none_or(|product| product.is_stopped()) {
                    timer.invalidate();
                    NSApplication::sharedApplication(mtm).replyToApplicationShouldTerminate(true);
                }
            });
            NSApplicationTerminateReply::TerminateLater
        }
    }

    impl Delegate {
        #[unsafe(method(openNotch:))]
        fn open_notch(&self, _sender: &AnyObject) {
            if let Some(shell) = self.ivars().shell.get() {
                shell.handle(Action::Open);
            }
        }

        #[unsafe(method(togglePet:))]
        fn toggle_pet(&self, _sender: &AnyObject) {
            if let Some(shell) = self.ivars().shell.get() {
                shell.handle(Action::TogglePet);
            }
        }

        #[unsafe(method(quitHalo:))]
        fn quit(&self, _sender: &AnyObject) {
            if self.ivars().quit_started.replace(true) {
                return;
            }
            if let Some(product) = self.ivars().product.get() {
                stop_product(self.mtm(), product);
            } else {
                stop(self.mtm());
            }
        }

        #[unsafe(method(haloScreensChanged:))]
        fn screens_changed(&self, _notification: &NSNotification) {
            if let Some(shell) = self.ivars().shell.get() {
                shell.refresh_displays();
            }
        }

        #[unsafe(method(haloSpaceChanged:))]
        fn space_changed(&self, _notification: &NSNotification) {
            if let Some(shell) = self.ivars().shell.get() {
                shell.space_changed();
            }
        }

        #[unsafe(method(stayAwakeHour:))]
        fn stay_awake_hour(&self, _sender: &AnyObject) {
            if let Some(product) = self.ivars().product.get() {
                product.start_timed_awake(60);
            }
        }

        #[unsafe(method(cancelTimedAwake:))]
        fn cancel_timed_awake(&self, _sender: &AnyObject) {
            if let Some(product) = self.ivars().product.get() {
                product.cancel_timed_awake();
            }
        }
    }
);

impl Delegate {
    fn new(mtm: MainThreadMarker, state: DelegateState) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(state);
        // SAFETY: NSObject's designated initializer.
        unsafe { msg_send![super(this), init] }
    }

    fn launch(&self) {
        let state = self.ivars();
        let mtm = self.mtm();
        let app = NSApplication::sharedApplication(mtm);
        if app.activationPolicy() != NSApplicationActivationPolicy::Accessory {
            app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
            if app.activationPolicy() != NSApplicationActivationPolicy::Accessory {
                state
                    .outcome
                    .set(Err(
                        "AppKit could not enter accessory activation policy".into()
                    ))
                    .ok();
                stop(mtm);
                return;
            }
        }
        let shell_smoke = matches!(state.mode, Mode::ShellSmoke(_));
        let shell = Shell::new(mtm, !matches!(state.mode, Mode::Production), shell_smoke);
        let tray = self.create_tray();
        let power_observer = PowerObserver::new();
        ACTIVE_SHELL.with(|slot| {
            slot.replace(Some(Rc::downgrade(&shell)));
        });
        self.observe_display_changes(&power_observer);
        state.shell.set(shell.clone()).ok();
        state.power_observer.set(power_observer).ok();
        state.tray.set(tray.clone()).ok();

        let before = smoke::foreground();
        shell.prepare();
        match state.mode.clone() {
            Mode::ShellSmoke(options) => {
                smoke::start(mtm, &shell, tray, before, options, state.outcome.clone())
            }
            mode => {
                let options = match mode {
                    Mode::IntegratedSmoke(options) => Some(options),
                    _ => None,
                };
                let product = Product::start(
                    mtm,
                    &shell,
                    options.as_ref().map(|options| options.root.as_path()),
                    options.as_ref().is_some_and(|options| options.reopen),
                );
                match product {
                    Ok(product) => {
                        if let Some(ready) = state.ready.take() {
                            ready(ShellHandle(Rc::downgrade(&shell)));
                        }
                        state.product.set(product.clone()).ok();
                        if let Some(options) = options {
                            integrated_smoke::start(
                                mtm,
                                &shell,
                                product,
                                tray,
                                options,
                                state.outcome.clone(),
                            );
                        }
                    }
                    Err(error) => {
                        state.outcome.set(Err(error)).ok();
                        stop(mtm);
                    }
                }
            }
        }
    }

    fn create_tray(&self) -> Retained<NSStatusItem> {
        let mtm = self.mtm();
        let tray = NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
        if let Some(button) = tray.button(mtm) {
            let title = ns_string!("Agent Halo");
            let image = NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(TRAY_ICON_PNG))
                .inspect(|image| image.setSize(NSSize::new(18.0, 18.0)))
                .or_else(|| {
                    if objc2::available!(macos = 11.0) {
                        NSImage::imageWithSystemSymbolName_accessibilityDescription(
                            ns_string!("circle.dotted.circle"),
                            Some(title),
                        )
                    } else {
                        None
                    }
                });
            if let Some(image) = image {
                image.setTemplate(true);
                button.setImage(Some(&image));
            } else {
                button.setTitle(ns_string!("Halo"));
            }
            button.setToolTip(Some(title));
            button.setAccessibilityLabel(Some(title));
        }
        let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), ns_string!("Agent Halo"));
        self.menu_item(
            &menu,
            ns_string!("Open Agent Halo"),
            sel!(openNotch:),
            ns_string!(""),
        );
        self.menu_item(
            &menu,
            if matches!(self.ivars().mode, Mode::ShellSmoke(_)) {
                ns_string!("Show or hide Pet")
            } else {
                ns_string!("Show Pet")
            },
            sel!(togglePet:),
            ns_string!(""),
        );
        if matches!(self.ivars().mode, Mode::Production) {
            menu.addItem(&NSMenuItem::separatorItem(mtm));
            self.menu_item(
                &menu,
                ns_string!("Stay Awake 1 Hour"),
                sel!(stayAwakeHour:),
                ns_string!(""),
            );
            self.menu_item(
                &menu,
                ns_string!("Cancel Timed Awake"),
                sel!(cancelTimedAwake:),
                ns_string!(""),
            );
        }
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        self.menu_item(
            &menu,
            ns_string!("Quit Agent Halo"),
            sel!(quitHalo:),
            ns_string!("q"),
        );
        tray.setMenu(Some(&menu));
        tray
    }

    fn menu_item(
        &self,
        menu: &NSMenu,
        title: &objc2_foundation::NSString,
        action: Sel,
        key: &objc2_foundation::NSString,
    ) {
        // SAFETY: All selectors are implemented above with the NSMenuItem target/action signature.
        unsafe {
            let item = NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(self.mtm()),
                title,
                Some(action),
                key,
            );
            item.setTarget(Some(self));
            menu.addItem(&item);
        }
    }

    fn observe_display_changes(&self, power_observer: &PowerObserver) {
        // SAFETY: Notification names are process-lifetime constants exported by Foundation/AppKit,
        // and all selectors below match the single-NSNotification observer signature.
        // Power/accessibility appearance notifications are routed to the stateless `AnyThread`
        // `PowerObserver` so background GCD posts never touch `MainThreadOnly` state.
        unsafe extern "C" {
            static NSProcessInfoPowerStateDidChangeNotification:
                &'static objc2_foundation::NSString;
            static NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification:
                &'static objc2_foundation::NSString;
        }
        unsafe {
            NSNotificationCenter::defaultCenter().addObserver_selector_name_object(
                self,
                sel!(haloScreensChanged:),
                Some(NSApplicationDidChangeScreenParametersNotification),
                None,
            );
            NSNotificationCenter::defaultCenter().addObserver_selector_name_object(
                power_observer,
                sel!(haloPowerAppearanceChanged:),
                Some(NSProcessInfoPowerStateDidChangeNotification),
                None,
            );
            NSWorkspace::sharedWorkspace()
                .notificationCenter()
                .addObserver_selector_name_object(
                    self,
                    sel!(haloSpaceChanged:),
                    Some(NSWorkspaceActiveSpaceDidChangeNotification),
                    None,
                );
            NSWorkspace::sharedWorkspace()
                .notificationCenter()
                .addObserver_selector_name_object(
                    power_observer,
                    sel!(haloPowerAppearanceChanged:),
                    Some(NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification),
                    None,
                );
        }
    }

    fn cleanup(&self) {
        // SAFETY: Remove registered selectors before clearing ACTIVE_SHELL or releasing receivers.
        unsafe {
            NSNotificationCenter::defaultCenter().removeObserver(self);
            NSWorkspace::sharedWorkspace()
                .notificationCenter()
                .removeObserver(self);
            if let Some(power_observer) = self.ivars().power_observer.get() {
                NSNotificationCenter::defaultCenter().removeObserver(power_observer);
                NSWorkspace::sharedWorkspace()
                    .notificationCenter()
                    .removeObserver(power_observer);
            }
        }
        ACTIVE_SHELL.with(|slot| {
            slot.replace(None);
        });
        if let Some(tray) = self.ivars().tray.get() {
            NSStatusBar::systemStatusBar().removeStatusItem(tray);
        }
        if let Some(shell) = self.ivars().shell.get() {
            shell.cleanup();
        }
    }
}

/// Runs one native accessory app on the main thread until the tray Quit action.
pub fn run(on_ready: impl FnOnce(ShellHandle) + 'static) -> Result<(), String> {
    launch(Some(Box::new(on_ready)), Mode::Production)
}

/// Runs the native shell against synthetic fixtures and optionally writes view captures.
pub fn run_shell_smoke(capture_directory: Option<PathBuf>) -> Result<(), String> {
    launch(None, Mode::ShellSmoke(smoke::Options { capture_directory }))
}

pub fn run_smoke(capture_directory: Option<PathBuf>) -> Result<(), String> {
    let owned_root = tempfile::Builder::new()
        .prefix(integrated_smoke::PROFILE_PREFIX)
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir()
        .map_err(|error| error.to_string())?;
    let root = owned_root
        .path()
        .canonicalize()
        .map_err(|error| error.to_string())?;
    let completed = Rc::new(Cell::new(false));
    let smoke_result = launch(
        None,
        Mode::IntegratedSmoke(integrated_smoke::Options {
            capture_directory,
            root: root.clone(),
            reopen: false,
            completed: completed.clone(),
        }),
    );
    // Instrumented probe runs can supply their own stopping condition.
    let result = if completed.get() {
        match (smoke_result, integrated_smoke::relaunch(&root)) {
            (Err(smoke), Err(reopen)) => Err(format!("{smoke}. {reopen}")),
            (smoke, reopen) => smoke.and(reopen),
        }
    } else {
        smoke_result
    };
    match owned_root.close() {
        Ok(()) => {
            println!("Removed isolated smoke profile {}", root.display());
            if completed.get() && result.is_ok() {
                println!("PASS integrated native AppKit smoke");
            }
            result
        }
        Err(error) => {
            let cleanup = format!("Could not remove the isolated smoke profile: {error}");
            Err(match result {
                Ok(()) => cleanup,
                Err(error) => format!("{error}. {cleanup}"),
            })
        }
    }
}

#[doc(hidden)]
pub fn run_smoke_reopen(profile: &std::ffi::OsStr) -> Result<(), String> {
    let root = integrated_smoke::reopen_profile(profile)?;
    launch(
        None,
        Mode::IntegratedSmoke(integrated_smoke::Options {
            capture_directory: None,
            root,
            reopen: true,
            completed: Rc::new(Cell::new(false)),
        }),
    )
}

pub(crate) fn stop_product(mtm: MainThreadMarker, product: &Rc<Product>) {
    product.shutdown();
    let product = Rc::downgrade(product);
    shell::timer(0.025, true, move |timer| {
        if product.upgrade().is_none_or(|product| product.is_stopped()) {
            timer.invalidate();
            stop(mtm);
        }
    });
}

fn launch(ready: Option<Ready>, mode: Mode) -> Result<(), String> {
    let mtm = MainThreadMarker::new().ok_or("AppKit must run on the main thread")?;
    let app = NSApplication::sharedApplication(mtm);
    // LSUIElement bundles can already have accessory policy. Unbundled Cargo launches
    // request it before launch, and the delegate verifies the effective policy after launch.
    if app.activationPolicy() != NSApplicationActivationPolicy::Accessory {
        app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    }
    let is_smoke = !matches!(mode, Mode::Production);
    let outcome = Rc::new(OnceCell::new());
    let delegate = Delegate::new(
        mtm,
        DelegateState {
            ready: RefCell::new(ready),
            shell: OnceCell::new(),
            power_observer: OnceCell::new(),
            tray: OnceCell::new(),
            mode,
            product: OnceCell::new(),
            quit_started: std::cell::Cell::new(false),
            outcome: outcome.clone(),
        },
    );
    app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    app.run();
    delegate.cleanup();
    app.setDelegate(None);
    outcome.get().cloned().unwrap_or_else(|| {
        if is_smoke {
            Err("AppKit smoke stopped before completion".into())
        } else {
            Ok(())
        }
    })
}

fn stop(mtm: MainThreadMarker) {
    let app = NSApplication::sharedApplication(mtm);
    app.stop(None);
    // A timer or notification callback can stop the loop while it is waiting for an event.
    if let Some(event) = NSEvent::otherEventWithType_location_modifierFlags_timestamp_windowNumber_context_subtype_data1_data2(
        NSEventType::ApplicationDefined, NSPoint::ZERO, NSEventModifierFlags::empty(), 0.0,
        0, None, 0, 0, 0,
    ) {
        app.postEvent_atStart(&event, true);
    }
}
