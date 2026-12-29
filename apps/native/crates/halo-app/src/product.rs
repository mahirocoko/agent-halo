use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use halo_companion::{CompanionCoordinator, CompanionDisplay};
use halo_focus::FocusController;
use halo_focus_ui::{FocusIntent, FocusView, MoveState, MovementExercise};
use halo_pet::Exercise;
use halo_power::{ClosedLidTestPhase, KeepAwakeMode, PowerController};
use halo_setup::{
    AssertionStatus, AwakeMode, DisplayOption, DisplayStatus, PetPreviewStatus, SetupAction,
    SetupSettings, SetupStatus, SetupView,
};
use halo_store::Store;
use halo_system::runtime_usage::{DiscoveredAgentHost, discover_official_agent_hosts};
use halo_system_ui::{AgentHost, Panel, PanelEvent, SessionTarget, SystemPanels};
use halo_ui::{Action, Ambient, DragEvent, PetPurpose, RouteView, ShelfView, Surface, Tone};
use objc2::rc::Retained;
use objc2::runtime::AnyClass;
use objc2::{MainThreadMarker, MainThreadOnly, Message, msg_send};
use objc2_app_kit::{NSControl, NSView, NSWorkspace};
use objc2_foundation::{NSTimer, NSURL, ns_string};

use crate::power_product::{BatteryAction, BatteryUi, lid_phase};
use crate::shell::{Shell, timer};
use crate::system_product::{
    FixtureBackend, GuardedBackend, PreferencesWriter, ServiceAccess, read_focus_layout,
    read_preferences, read_usage,
};

const FIXTURE_TICK_SECS: f64 = 0.1;
const ACTIVE_TIMER_TICK_SECS: f64 = 1.0;
const MOUNTED_SYSTEM_TICK_SECS: f64 = 5.0;
const AGENT_COLLAPSED_TICK_SECS: f64 = 15.0;
const TIMED_AWAKE_COLLAPSED_TICK_SECS: f64 = 30.0;
const HOST_DISCOVERY_INTERVAL: Duration = Duration::from_secs(5);
const HOST_DISCOVERY_COLLAPSED_INTERVAL: Duration = Duration::from_secs(15);
const CLI_ACTIVE_CPU_PERCENT: f64 = 5.0;
const GUI_ACTIVE_CPU_PERCENT: f64 = 15.0;

thread_local! {
    static ACTIVE_PRODUCT: RefCell<Option<Weak<Product>>> = const { RefCell::new(None) };
}

static WAKE_PENDING: AtomicBool = AtomicBool::new(false);

fn schedule_product_wake() {
    if WAKE_PENDING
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
        WAKE_PENDING.store(false, Ordering::Release);
        let product = ACTIVE_PRODUCT.with(|slot| slot.borrow().as_ref().and_then(Weak::upgrade));
        if let Some(product) = product {
            product.tick_status();
        }
    }
    // SAFETY: `_dispatch_main_q` is libSystem's static main queue; `drain` takes no owned pointer.
    unsafe {
        dispatch_async_f(&raw const _dispatch_main_q, std::ptr::null_mut(), drain);
    }
}

fn set_timer_next_fire(timer: &NSTimer, delay_secs: Option<f64>, tolerance_secs: f64) {
    let Some(date_cls) = AnyClass::get(c"NSDate") else {
        return;
    };
    // SAFETY: `NSDate` factory methods return autoreleased date objects; `NSTimer` accepts both.
    unsafe {
        let date: *mut objc2::runtime::AnyObject = match delay_secs {
            Some(delay) => msg_send![date_cls, dateWithTimeIntervalSinceNow: delay.max(0.05)],
            None => msg_send![date_cls, distantFuture],
        };
        if !date.is_null() {
            let _: () = msg_send![timer, setFireDate: date];
            let _: () = msg_send![timer, setTolerance: tolerance_secs.max(0.0)];
        }
    }
}

struct HostScanner {
    trigger: mpsc::SyncSender<()>,
}

impl HostScanner {
    fn spawn(send: mpsc::SyncSender<Event>) -> Option<Self> {
        let (trigger, rx) = mpsc::sync_channel::<()>(1);
        std::thread::Builder::new()
            .name("halo-official-hosts".into())
            .spawn(move || {
                while rx.recv().is_ok() {
                    let hosts = discover_official_agent_hosts();
                    if send.send(Event::OfficialHosts(hosts)).is_err() {
                        break;
                    }
                    schedule_product_wake();
                }
            })
            .ok()?;
        Some(Self { trigger })
    }

    fn request(&self) -> bool {
        matches!(
            self.trigger.try_send(()),
            Ok(()) | Err(mpsc::TrySendError::Full(()))
        )
    }
}

enum Event {
    Focus(FocusIntent),
    Setup(Box<SetupAction>),
    System(Box<PanelEvent>),
    Pet(Action),
    Permissions(halo_setup::PermissionStatus, halo_setup::PermissionStatus),
    OfficialHosts(Option<Vec<DiscoveredAgentHost>>),
    LidStarted(Result<ClosedLidTestPhase, String>),
}

struct LocalConfig {
    directory: PathBuf,
    fixture: bool,
}

impl LocalConfig {
    fn open(fixture_root: Option<&Path>) -> Result<Self, String> {
        if let Some(fixture) = fixture_root {
            return Ok(Self {
                directory: fixture.join("settings"),
                fixture: true,
            });
        }
        let home = std::env::home_dir().ok_or("Could not locate the native app home")?;
        let parent = home.join("Library/Application Support");
        if !parent.is_dir() {
            return Err("The user's Application Support directory is unavailable".into());
        }
        Ok(Self {
            directory: parent.join("com.mahirocoko.agent-halo"),
            fixture: false,
        })
    }
}

pub(crate) struct Product {
    shell: Weak<Shell>,
    focus: FocusView,
    setup: SetupView,
    system: SystemPanels,
    shelf: ShelfView,
    companion: RefCell<Option<CompanionCoordinator>>,
    unavailable_focus: FocusController,
    power: RefCell<Option<PowerController>>,
    battery_ui: RefCell<BatteryUi>,
    send: mpsc::SyncSender<Event>,
    permission_pending: Cell<bool>,
    discovery_pending: Cell<bool>,
    last_discovery: Cell<Option<Instant>>,
    host_scanner: RefCell<Option<HostScanner>>,
    official_hosts_active: Cell<bool>,
    host_cpu_baselines: RefCell<HashMap<(i32, u64), (u64, Instant)>>,
    timed_awake_until: Cell<Option<Instant>>,
    store: Rc<Store>,
    service_access: Arc<ServiceAccess>,
    events: mpsc::Receiver<Event>,
    preferences: PreferencesWriter,
    move_state: RefCell<MoveState>,
    status: RefCell<SetupStatus>,
    settings: RefCell<Option<SetupSettings>>,
    display: RefCell<Option<(halo_platform::Display, bool)>>,
    status_timer: RefCell<Option<Retained<NSTimer>>>,
    motion_timer: RefCell<Option<Retained<NSTimer>>>,
    ticking: Cell<bool>,
    closing: Cell<bool>,
    config: LocalConfig,
}

impl Product {
    pub(crate) fn start(
        mtm: MainThreadMarker,
        shell: &Rc<Shell>,
        fixture_root: Option<&Path>,
        cached_usage_only: bool,
    ) -> Result<Rc<Self>, String> {
        let config = LocalConfig::open(fixture_root)?;
        let fixture = config.fixture;
        let store = Rc::new(Store::open(&config.directory).map_err(|error| error.to_string())?);
        let settings = SetupSettings::read(&store).ok();
        let preferences = store
            .snapshot()
            .as_ref()
            .map(read_preferences)
            .unwrap_or_default();
        let (send, events) = mpsc::sync_channel(64);
        let focus = FocusView::new(mtm, Rc::new(callback(send.clone(), Event::Focus)));
        let shelf = ShelfView::new(mtm);
        let setup = SetupView::new(
            mtm,
            store.clone(),
            callback(send.clone(), |action| Event::Setup(Box::new(action))),
        );
        let panel_event = callback(send.clone(), |event| Event::System(Box::new(event)));
        let service_access = Arc::new(ServiceAccess::default());
        let system = if fixture {
            SystemPanels::with_backend(
                mtm,
                Arc::new(FixtureBackend { cached_usage_only }),
                preferences,
                panel_event,
            )
        } else {
            SystemPanels::with_backend(
                mtm,
                Arc::new(GuardedBackend::new(0, service_access.clone())),
                preferences,
                panel_event,
            )
        };
        for encoded in read_usage(&config.directory) {
            let _ = system.seed_usage_cache(&encoded);
        }
        if cached_usage_only {
            system.set_usage_polling(false);
        } else if !fixture {
            system.set_usage_polling(true);
        }
        if fixture {
            system.set_session_targets(Vec::new());
        } else {
            system.clear_session_targets();
        }
        let companion =
            CompanionCoordinator::new(mtm, &config.directory).map_err(|error| error.to_string());
        let (companion, move_state, pet_preview) = match companion {
            Ok(companion) => (Some(companion), MoveState::Ready, PetPreviewStatus::Ready),
            Err(error) => (
                None,
                MoveState::Failed(error.clone()),
                PetPreviewStatus::Failed(error),
            ),
        };
        let power = if fixture {
            None
        } else {
            let path = config.directory.join("power");
            Store::open(&path)
                .ok()
                .and_then(|_| PowerController::new(&path, |_| schedule_product_wake()).ok())
        };
        let preferences = PreferencesWriter::new(config.directory.clone())?;
        let product = Rc::new(Self {
            shell: Rc::downgrade(shell),
            focus,
            setup,
            system,
            shelf,
            companion: RefCell::new(companion),
            unavailable_focus: FocusController::default(),
            power: RefCell::new(power),
            battery_ui: RefCell::default(),
            send: send.clone(),
            permission_pending: Cell::new(false),
            discovery_pending: Cell::new(false),
            last_discovery: Cell::new(None),
            host_scanner: RefCell::new(
                (!fixture)
                    .then(|| HostScanner::spawn(send.clone()))
                    .flatten(),
            ),
            official_hosts_active: Cell::new(false),
            host_cpu_baselines: RefCell::default(),
            timed_awake_until: Cell::new(None),
            store,
            service_access,
            events,
            preferences,
            move_state: RefCell::new(move_state),
            status: RefCell::new(SetupStatus {
                pet_preview,
                ..SetupStatus::default()
            }),
            settings: RefCell::new(settings),
            display: RefCell::default(),
            status_timer: RefCell::default(),
            motion_timer: RefCell::default(),
            ticking: Cell::new(false),
            closing: Cell::new(false),
            config,
        });
        ACTIVE_PRODUCT.with(|slot| {
            slot.replace(Some(Rc::downgrade(&product)));
        });
        shell.on_pet(Rc::new(callback(send, Event::Pet)));
        product.mount(shell);
        product.check_permissions();
        product.poll_official_hosts(true);
        product.apply_settings();
        product.reload_layouts();
        let weak = Rc::downgrade(&product);
        product
            .status_timer
            .replace(Some(timer(ACTIVE_TIMER_TICK_SECS, true, move |timer| {
                if let Some(product) = weak.upgrade() {
                    product.tick_status();
                } else {
                    timer.invalidate();
                }
            })));
        product.tick_status();
        Ok(product)
    }

    fn mount(self: &Rc<Self>, shell: &Shell) {
        let weak = Rc::downgrade(self);
        let reveal = Rc::downgrade(self);
        let inactive = Rc::downgrade(self);
        let save = Rc::downgrade(self);
        self.focus.on_layout_changed(move |ratios| {
            if let Some(product) = save.upgrade() {
                product.preferences.write_focus_layout(ratios);
            }
        });
        shell.view.set_route(
            Surface::Focus,
            Some(
                RouteView::new(self.focus.view())
                    .on_active(move |active| {
                        if let Some(product) = inactive.upgrade() {
                            if active {
                                product.project_focus();
                            } else {
                                product.focus.deactivate();
                            }
                            product.reschedule_status_timer();
                        }
                    })
                    .on_keyboard(move || {
                        weak.upgrade().map_or_else(Vec::new, |product| {
                            product
                                .focus
                                .keyboard_controls()
                                .map(|control| {
                                    let view: &NSView = control;
                                    view.retain()
                                })
                                .collect()
                        })
                    })
                    .on_focus_reveal(move |view| {
                        if let (Some(product), Some(control)) =
                            (reveal.upgrade(), view.downcast_ref::<NSControl>())
                        {
                            product.focus.reveal_control(control);
                        }
                    }),
            ),
        );
        let weak = Rc::downgrade(self);
        let resize = Rc::downgrade(self);
        shell.view.set_route(
            Surface::Tray,
            Some(RouteView::new(self.shelf.view()).on_resize(move |frame| {
                if let Some(product) = resize.upgrade() {
                    product.shelf.layout(frame);
                }
            })),
        );
        if let Some(shell) = self.shell.upgrade() {
            let drag_weak = weak;
            let shell_weak = Rc::downgrade(&shell);
            shell.view.on_drag(Some(Rc::new(move |event| {
                let (Some(product), Some(shell)) = (drag_weak.upgrade(), shell_weak.upgrade())
                else {
                    return;
                };
                match event {
                    DragEvent::Entered => {
                        product.shelf.set_drag_hover(true);
                        if shell.surface.get() != Surface::Tray || !shell.expanded.get() {
                            shell.handle(Action::Select(Surface::Tray));
                        }
                    }
                    DragEvent::Exited => {
                        product.shelf.set_drag_hover(false);
                    }
                    DragEvent::Dropped(paths) => {
                        product.shelf.stage_paths(paths);
                        if shell.surface.get() != Surface::Tray || !shell.expanded.get() {
                            shell.handle(Action::Select(Surface::Tray));
                        }
                    }
                }
            })));
        }
        let weak = Rc::downgrade(self);
        let current_settings = Rc::downgrade(self);
        shell.view.set_route(
            Surface::Setup,
            Some(
                RouteView::new(self.setup.view())
                    .on_active(move |mounted| {
                        if let Some(product) = current_settings.upgrade() {
                            if mounted {
                                let _ = product.setup.reload_settings();
                                product.check_permissions();
                                product.refresh_setup();
                            }
                            product.reschedule_status_timer();
                        }
                    })
                    .on_keyboard(move || {
                        weak.upgrade()
                            .map_or_else(Vec::new, |product| product.setup.keyboard_controls())
                    }),
            ),
        );
        for (surface, panel) in [
            (Surface::Usage, Panel::Usage),
            (Surface::Runtime, Panel::Runtime),
            (Surface::Services, Panel::Services),
        ] {
            let resize = Rc::downgrade(self);
            let active = Rc::downgrade(self);
            let escape = Rc::downgrade(self);
            let keyboard = Rc::downgrade(self);
            shell.view.set_route(
                surface,
                Some(
                    RouteView::new(self.system.view(panel))
                        .on_resize(move |frame| {
                            if let Some(product) = resize.upgrade() {
                                product.system.layout(panel, frame);
                            }
                        })
                        .on_active(move |mounted| {
                            if let Some(product) = active.upgrade() {
                                product.system.set_active(mounted.then_some(panel));
                                if mounted && matches!(panel, Panel::Runtime | Panel::Services) {
                                    product.poll_official_hosts(true);
                                }
                                product.reschedule_status_timer();
                            }
                        })
                        .on_escape(move || {
                            escape
                                .upgrade()
                                .is_some_and(|product| product.system.cancel_active_confirmation())
                        })
                        .on_tab(move |position, reverse| {
                            keyboard.upgrade().is_some_and(|product| match position {
                                halo_ui::RouteTab::Inside => {
                                    product.system.focus_is_in_active_panel()
                                }
                                halo_ui::RouteTab::Enter => {
                                    product.system.focus_active_panel(reverse)
                                }
                                halo_ui::RouteTab::Advance => {
                                    product.system.advance_panel_focus(reverse)
                                }
                            })
                        }),
                ),
            );
        }
    }

    fn tick_status(self: &Rc<Self>) {
        if self.closing.get() || self.ticking.replace(true) {
            return;
        }
        struct TickGuard<'a>(&'a Cell<bool>);
        impl Drop for TickGuard<'_> {
            fn drop(&mut self) {
                self.0.set(false);
            }
        }
        let _guard = TickGuard(&self.ticking);
        for event in self.events.try_iter().take(32) {
            match event {
                Event::Focus(intent) => self.focus_intent(intent),
                Event::Setup(action) => self.setup_action(*action),
                Event::System(event) => self.system_event(*event),
                Event::Pet(action) => self.pet_action(action),
                Event::Permissions(camera, notifications) => {
                    self.permission_pending.set(false);
                    let mut status = self.status.borrow_mut();
                    status.camera = camera;
                    status.notifications = notifications;
                }
                Event::OfficialHosts(hosts) => self.finish_official_hosts(hosts),
                Event::LidStarted(result) => {
                    let previous = self.status.borrow().closed_lid.clone();
                    self.status.borrow_mut().closed_lid = match result {
                        Ok(phase) => lid_phase(phase, &previous),
                        Err(error) => halo_setup::ClosedLidStatus::StartFailed(error),
                    };
                }
            }
        }
        self.reconcile_timed_awake();
        self.poll_official_hosts(false);
        self.sync_display();
        self.refresh_setup();
        self.adjust_companion_clock();
        self.project_focus();
        self.reschedule_status_timer();
    }

    fn reconcile_timed_awake(&self) {
        if let Some(deadline) = self.timed_awake_until.get()
            && deadline <= Instant::now()
        {
            self.timed_awake_until.set(None);
            self.sync_power();
        }
    }

    fn needs_agent_polling(&self) -> bool {
        let mounted = self
            .shell
            .upgrade()
            .and_then(|shell| shell.view.mounted_surface());
        let system_open = matches!(mounted, Some(Surface::Runtime | Surface::Services));
        let agent_awake = self.settings.borrow().as_ref().is_some_and(|settings| {
            settings.display_awake == AwakeMode::Agent || settings.system_awake == AwakeMode::Agent
        });
        let pet_visible = self.companion_panel_visible();
        system_open || agent_awake || pet_visible
    }

    fn companion_panel_visible(&self) -> bool {
        self.shell.upgrade().is_some_and(|shell| {
            let app = objc2_app_kit::NSApplication::sharedApplication(shell.view.view().mtm());
            app.windows().iter().any(|window| {
                window.windowNumber() != shell.notch.windowNumber()
                    && window.isVisible()
                    && window
                        .styleMask()
                        .contains(objc2_app_kit::NSWindowStyleMask::NonactivatingPanel)
            })
        })
    }

    fn reschedule_status_timer(&self) {
        if self.closing.get() {
            return;
        }
        let timer_ref = self.status_timer.borrow();
        let Some(timer) = timer_ref.as_ref() else {
            return;
        };
        let mounted = self
            .shell
            .upgrade()
            .and_then(|shell| shell.view.mounted_surface());
        let focus_running = self.companion.borrow().as_ref().is_some_and(|owner| {
            let focus = owner.focus();
            focus.pomodoro().status == halo_focus::TimerStatus::Running
                || focus.stopwatch().status == halo_focus::TimerStatus::Running
        });
        let timed_remaining = self.timed_awake_remaining_secs();
        let agent_awake = self.settings.borrow().as_ref().is_some_and(|settings| {
            settings.display_awake == AwakeMode::Agent || settings.system_awake == AwakeMode::Agent
        });
        let (delay, tolerance) = if self.config.fixture && mounted.is_some() {
            (Some(FIXTURE_TICK_SECS), 0.02)
        } else if focus_running || (timed_remaining.is_some() && mounted == Some(Surface::Setup)) {
            (Some(ACTIVE_TIMER_TICK_SECS), 0.1)
        } else if matches!(mounted, Some(Surface::Runtime | Surface::Services)) {
            (Some(MOUNTED_SYSTEM_TICK_SECS), 0.5)
        } else if let Some(remaining) = timed_remaining {
            (
                Some((remaining as f64).clamp(1.0, TIMED_AWAKE_COLLAPSED_TICK_SECS)),
                1.0,
            )
        } else if agent_awake || self.companion_panel_visible() {
            (Some(AGENT_COLLAPSED_TICK_SECS), 2.0)
        } else {
            (None, 0.0)
        };
        set_timer_next_fire(timer, delay, tolerance);
    }

    fn timed_awake_remaining_secs(&self) -> Option<u64> {
        let deadline = self.timed_awake_until.get()?;
        let now = Instant::now();
        if deadline > now {
            Some(deadline.saturating_duration_since(now).as_secs().max(1))
        } else {
            self.timed_awake_until.set(None);
            None
        }
    }

    pub(crate) fn start_timed_awake(&self, minutes: u64) {
        let clamped = minutes.clamp(1, 24 * 60);
        self.timed_awake_until
            .set(Some(Instant::now() + Duration::from_secs(clamped * 60)));
        self.sync_power();
        self.refresh_setup();
        self.project_focus();
        self.reschedule_status_timer();
    }

    pub(crate) fn cancel_timed_awake(&self) {
        self.timed_awake_until.set(None);
        self.sync_power();
        self.refresh_setup();
        self.project_focus();
        self.reschedule_status_timer();
    }

    fn poll_official_hosts(&self, force: bool) {
        if self.config.fixture || self.discovery_pending.get() {
            return;
        }
        if !force && !self.needs_agent_polling() {
            return;
        }
        let mounted = self
            .shell
            .upgrade()
            .and_then(|shell| shell.view.mounted_surface());
        let interval = if matches!(mounted, Some(Surface::Runtime | Surface::Services)) {
            HOST_DISCOVERY_INTERVAL
        } else {
            HOST_DISCOVERY_COLLAPSED_INTERVAL
        };
        let due = force
            || self
                .last_discovery
                .get()
                .is_none_or(|seen| seen.elapsed() >= interval);
        if !due {
            return;
        }
        let Some(scanner) = self.host_scanner.borrow().as_ref().map(|s| s.request()) else {
            return;
        };
        if scanner {
            self.discovery_pending.set(true);
        }
    }

    fn finish_official_hosts(&self, hosts: Option<Vec<DiscoveredAgentHost>>) {
        self.discovery_pending.set(false);
        let sampled_at = Instant::now();
        self.last_discovery.set(Some(sampled_at));
        let Some(hosts) = hosts else {
            self.host_cpu_baselines.borrow_mut().clear();
            self.official_hosts_active.set(false);
            self.service_access.replace_session_hosts(None);
            self.system.clear_session_targets();
            if let Some(companion) = self.companion.borrow_mut().as_mut() {
                companion.update_working(false);
            }
            self.sync_power();
            return;
        };
        let working = official_hosts_working(
            &hosts,
            sampled_at,
            &mut self.host_cpu_baselines.borrow_mut(),
        );
        let now = epoch_ms();
        let targets: Vec<SessionTarget> = hosts
            .into_iter()
            .filter_map(|host| map_discovered_host(host, now))
            .collect();
        self.official_hosts_active.set(working);
        self.service_access.replace_session_hosts(Some(&targets));
        self.system.set_session_targets(targets);
        if let Some(companion) = self.companion.borrow_mut().as_mut() {
            companion.update_working(working);
        }
        self.sync_power();
    }

    fn adjust_companion_clock(self: &Rc<Self>) {
        let needs_frames = self.companion_panel_visible();
        if needs_frames {
            if self.motion_timer.borrow().is_none() {
                let weak = Rc::downgrade(self);
                self.motion_timer
                    .replace(Some(timer(1.0 / 30.0, true, move |timer| {
                        if let Some(product) = weak.upgrade() {
                            product.tick_companion();
                        } else {
                            timer.invalidate();
                        }
                    })));
            }
        } else {
            if let Some(timer) = self.motion_timer.take() {
                timer.invalidate();
            }
            self.tick_companion();
        }
    }

    fn tick_companion(&self) {
        if self.closing.get() {
            return;
        }
        let open_focus = self
            .companion
            .borrow_mut()
            .as_mut()
            .is_some_and(|companion| {
                if let Err(error) = companion.tick() {
                    let unavailable = MoveState::Failed(error.to_string());
                    if *self.move_state.borrow() != unavailable {
                        self.move_state.replace(unavailable);
                    }
                }
                companion.take_open_focus()
            });
        if open_focus && let Some(shell) = self.shell.upgrade() {
            shell.handle(Action::Select(Surface::Focus));
        }
    }

    fn project_focus(&self) {
        let owner = self.companion.borrow();
        let focus = owner
            .as_ref()
            .map_or(&self.unavailable_focus, CompanionCoordinator::focus);
        let now = epoch_ms();
        if self
            .shell
            .upgrade()
            .is_some_and(|shell| shell.view.mounted_surface() == Some(Surface::Focus))
        {
            self.focus.update(focus, now, &self.move_state.borrow());
        }
        let timed_remaining = self.timed_awake_remaining_secs();
        let active_hosts = self.active_host_summary();
        if let Some(shell) = self.shell.upgrade() {
            shell.set_ambient(ambient(focus, now, timed_remaining, active_hosts));
        }
    }

    fn active_host_summary(&self) -> Option<String> {
        if !self.official_hosts_active.get() {
            return None;
        }
        let hosts = self.service_access.active_host_count();
        if hosts == 0 {
            return None;
        }
        if hosts == 1 {
            self.service_access
                .single_host_label()
                .or_else(|| Some("1 agent".into()))
        } else {
            Some(format!("{hosts} agents"))
        }
    }

    fn focus_intent(&self, intent: FocusIntent) {
        let mut owner = self.companion.borrow_mut();
        let Some(companion) = owner.as_mut() else {
            return;
        };
        let result = match intent {
            FocusIntent::Timer(action) => {
                if self.config.fixture
                    && !matches!(
                        action,
                        halo_focus::FocusAction::StartStopwatch
                            | halo_focus::FocusAction::PauseStopwatch
                            | halo_focus::FocusAction::FinishStopwatch
                    )
                {
                    return;
                }
                companion.dispatch(action)
            }
            FocusIntent::ShowCompanion => companion.show_companion(),
            FocusIntent::StartMovement(exercise) if !self.config.fixture => companion
                .show_exercise(match exercise {
                    MovementExercise::Squat => Exercise::Squat,
                    MovementExercise::OverheadReach => Exercise::OverheadReach,
                }),
            FocusIntent::StartMovement(_) => return,
        };
        if let Err(error) = result {
            self.move_state
                .replace(MoveState::Failed(error.to_string()));
        }
    }

    fn pet_action(&self, action: Action) {
        let mut owner = self.companion.borrow_mut();
        let Some(companion) = owner.as_mut() else {
            return;
        };
        let result = match action {
            Action::ShowPet(PetPurpose::Preview) => companion.show_preview(),
            Action::HidePet => companion.hide_pet(),
            Action::ShowPet(PetPurpose::Companion) | Action::TogglePet => {
                companion.show_companion()
            }
            _ => return,
        };
        if let Err(error) = result {
            self.status.borrow_mut().pet_preview = PetPreviewStatus::Failed(error.to_string());
        }
    }

    fn setup_action(&self, action: SetupAction) {
        match action {
            SetupAction::PreviewPet => self.pet_action(Action::ShowPet(PetPurpose::Preview)),
            SetupAction::RefreshDisplays => {
                if let Some(shell) = self.shell.upgrade() {
                    shell.refresh_displays();
                }
            }
            SetupAction::PreferenceSaved { settings, .. } => {
                self.settings.replace(Some(settings));
                self.apply_settings();
            }
            SetupAction::OpenPermissionSettings(permission) => {
                self.open_permission_settings(permission)
            }
            SetupAction::SetBatterySleepThreshold(percent) => {
                self.apply_battery(BatteryAction::Threshold(percent))
            }
            SetupAction::SetBatterySleepArmed(armed) => {
                self.apply_battery(BatteryAction::Armed(armed))
            }
            SetupAction::StartTimedAwake(minutes) => self.start_timed_awake(minutes),
            SetupAction::CancelTimedAwake => self.cancel_timed_awake(),
            SetupAction::StartClosedLid => self.start_closed_lid(),
            SetupAction::StopClosedLid => self.stop_closed_lid(),
        }
    }

    fn check_permissions(&self) {
        if self.config.fixture || self.permission_pending.replace(true) {
            return;
        }
        let send = self.send.clone();
        std::thread::spawn(move || {
            use halo_setup::PermissionStatus;
            use objc2_av_foundation::{AVAuthorizationStatus, AVCaptureDevice, AVMediaTypeVideo};
            // SAFETY: AVMediaTypeVideo is AppKit's process-lifetime media type for this query.
            let camera = unsafe {
                AVMediaTypeVideo
                    .map(|media| AVCaptureDevice::authorizationStatusForMediaType(media))
            };
            let camera = match camera {
                Some(AVAuthorizationStatus::Authorized) => PermissionStatus::Allowed,
                Some(AVAuthorizationStatus::Denied) => PermissionStatus::Denied,
                Some(AVAuthorizationStatus::Restricted) => PermissionStatus::Restricted,
                Some(AVAuthorizationStatus::NotDetermined) => PermissionStatus::NotDetermined,
                _ => PermissionStatus::Unavailable,
            };
            use halo_focus::NotificationPermission as Notification;
            let notifications = match halo_focus::NativeNotifications::permission_state() {
                Ok(
                    Notification::Authorized | Notification::Provisional | Notification::Ephemeral,
                ) => PermissionStatus::Allowed,
                Ok(Notification::Denied) => PermissionStatus::Denied,
                Ok(Notification::NotDetermined) => PermissionStatus::NotDetermined,
                Ok(Notification::Unsupported) => PermissionStatus::Unavailable,
                Err(error) => PermissionStatus::Failed(error),
            };
            let _ = send.send(Event::Permissions(camera, notifications));
            schedule_product_wake();
        });
    }

    fn open_permission_settings(&self, permission: halo_setup::Permission) {
        if self.config.fixture {
            return;
        }
        let link = match permission {
            halo_setup::Permission::Camera => {
                ns_string!("x-apple.systempreferences:com.apple.preference.security?Privacy_Camera")
            }
            halo_setup::Permission::Notifications => {
                ns_string!("x-apple.systempreferences:com.apple.Notifications-Settings.extension")
            }
        };
        if let Some(url) = NSURL::URLWithString(link) {
            let _ = NSWorkspace::sharedWorkspace().openURL(&url);
        }
    }

    fn apply_battery(&self, action: BatteryAction) {
        let owner = self.power.borrow();
        let Some(owner) = owner.as_ref() else { return };
        let status = self.battery_ui.borrow_mut().apply(owner, action);
        if let Some(preference) = status.preference.filter(|_| status.error.is_none()) {
            self.preferences.write_battery(preference);
        }
        self.status.borrow_mut().battery = status.clone();
        self.setup.set_battery_status(status);
    }

    fn start_closed_lid(&self) {
        let owner = self.power.borrow();
        let Some(owner) = owner.as_ref() else { return };
        if self.status.borrow().closed_lid == halo_setup::ClosedLidStatus::Authorizing {
            return;
        }
        match owner.begin_closed_lid() {
            Ok(request) => {
                self.status.borrow_mut().closed_lid = halo_setup::ClosedLidStatus::Authorizing;
                let send = self.send.clone();
                if let Err(error) = std::thread::Builder::new()
                    .name("halo-lid-authorization".into())
                    .spawn(move || {
                        let _ = send.send(Event::LidStarted(request.run()));
                        schedule_product_wake();
                    })
                {
                    self.status.borrow_mut().closed_lid =
                        halo_setup::ClosedLidStatus::StartFailed(error.to_string());
                }
            }
            Err(error) => {
                self.status.borrow_mut().closed_lid =
                    halo_setup::ClosedLidStatus::StartFailed(error);
            }
        }
    }

    fn stop_closed_lid(&self) {
        let owner = self.power.borrow();
        let Some(owner) = owner.as_ref() else { return };
        let previous = self.status.borrow().closed_lid.clone();
        self.status.borrow_mut().closed_lid = match owner.stop_closed_lid() {
            Ok(phase) => lid_phase(phase, &previous),
            Err(error) => halo_setup::ClosedLidStatus::RestoreFailed(error),
        };
    }

    fn system_event(&self, event: PanelEvent) {
        match event {
            PanelEvent::PreferencesChanged(preferences) => self.preferences.write(preferences),
            PanelEvent::UsageUpdated(snapshot) => self.preferences.write_usage(snapshot),
        }
    }

    fn apply_settings(&self) {
        let settings = self.settings.borrow();
        if let Some(settings) = settings.as_ref() {
            if let Some(shell) = self.shell.upgrade() {
                shell.set_finish(match settings.shell_finish {
                    halo_setup::ShellFinish::DynamicGlass => halo_ui::ShellFinish::DynamicGlass,
                    halo_setup::ShellFinish::OledBlack => halo_ui::ShellFinish::OledBlack,
                });
                shell.set_file_tray_enabled(settings.file_tray_enabled);
                if !settings.file_tray_enabled {
                    self.shelf.clear();
                }
                shell.set_display(settings.display.as_ref().map(|preference| {
                    halo_platform::DisplayPreference {
                        id: preference.macos_id().unwrap_or(u32::MAX),
                        fingerprint: Some(preference.fingerprint.clone()),
                    }
                }));
            }
            if let Some(companion) = self.companion.borrow_mut().as_mut() {
                let pet = halo_pet::Settings {
                    identity: settings.pet,
                    loadout: settings.loadout,
                    size: settings.pet_size,
                    motion_map: settings.motion,
                    completion_enabled: settings.completion_pet && !self.config.fixture,
                    offer_movement_after_focus: settings.movement_offer,
                    reduce_motion: NSWorkspace::sharedWorkspace()
                        .accessibilityDisplayShouldReduceMotion(),
                };
                if let Err(error) = companion.update_settings(pet) {
                    self.status.borrow_mut().pet_preview =
                        PetPreviewStatus::Failed(error.to_string());
                }
            }
        }
        drop(settings);
        self.sync_power();
    }

    fn reload_layouts(&self) {
        if let Ok(snapshot) = self.store.snapshot() {
            self.focus
                .set_layout_ratios(read_focus_layout(&snapshot).unwrap_or([0.40, 0.32, 0.28]));
            self.system.apply_preferences(read_preferences(&snapshot));
        }
    }

    fn sync_display(&self) {
        let Some(shell) = self.shell.upgrade() else {
            return;
        };
        let selected = shell.get_display();
        if *self.display.borrow() == selected {
            return;
        }
        if let Some(companion) = self.companion.borrow_mut().as_mut() {
            companion.update_display(selected.as_ref().map(|(display, _)| CompanionDisplay {
                id: format!("macos:{}", display.id),
                fingerprint: display.fingerprint(),
                visible_frame: display.visible_frame,
            }));
        }
        self.display.replace(selected);
    }

    fn refresh_setup(&self) {
        let Some(shell) = self.shell.upgrade() else {
            return;
        };
        if shell.view.mounted_surface() != Some(Surface::Setup) {
            return;
        }
        self.sync_power();
        let mut status = self.status.borrow().clone();
        if self
            .companion
            .borrow()
            .as_ref()
            .is_some_and(CompanionCoordinator::preview_visible)
        {
            status.pet_preview = PetPreviewStatus::Showing;
        }
        let screens = halo_platform::displays(shell.view.view().mtm());
        status.display = DisplayStatus::Ready {
            displays: screens
                .into_iter()
                .enumerate()
                .map(|(index, display)| DisplayOption {
                    preference: halo_setup::DisplayPreference {
                        id: format!("macos:{}", display.id),
                        fingerprint: display.fingerprint(),
                        name: display.name,
                    },
                    resolution: format!(
                        "{:.0} × {:.0}",
                        display.frame.size.width * display.scale,
                        display.frame.size.height * display.scale
                    ),
                    primary: index == 0,
                })
                .collect(),
            active_id: self
                .display
                .borrow()
                .as_ref()
                .map(|(display, _)| format!("macos:{}", display.id)),
            fallback: self
                .display
                .borrow()
                .as_ref()
                .is_some_and(|(_, fallback)| *fallback),
        };
        self.setup.set_status(status);
    }

    fn sync_power(&self) {
        let power = self.power.borrow();
        let settings = self.settings.borrow();
        let timed_remaining = self.timed_awake_remaining_secs();
        let (Some(power), Some(settings)) = (power.as_ref(), settings.as_ref()) else {
            self.status.borrow_mut().timed_awake_remaining_secs = timed_remaining;
            return;
        };
        let working = self.official_hosts_active.get();
        let timed_active = timed_remaining.is_some();
        let mode = |mode| {
            if timed_active {
                KeepAwakeMode::On
            } else {
                match mode {
                    AwakeMode::On => KeepAwakeMode::On,
                    AwakeMode::Agent => KeepAwakeMode::Agent,
                    AwakeMode::Off => KeepAwakeMode::Off,
                }
            }
        };
        let assertion = |result| match result {
            Ok(true) => AssertionStatus::Active,
            Ok(false) => AssertionStatus::Standby,
            Err(error) => AssertionStatus::Failed(error),
        };
        let mut status = self.status.borrow_mut();
        status.timed_awake_remaining_secs = timed_remaining;
        status.display_awake =
            assertion(power.set_display_awake(mode(settings.display_awake), working));
        status.system_awake =
            assertion(power.set_system_awake(mode(settings.system_awake), working));
        let battery = power.battery_sleep_status();
        let lid = power.closed_lid_phase();
        status.closed_lid = if battery.supported
            || matches!(
                lid,
                ClosedLidTestPhase::Starting
                    | ClosedLidTestPhase::Active
                    | ClosedLidTestPhase::Restoring
            ) {
            lid_phase(lid, &status.closed_lid)
        } else {
            halo_setup::ClosedLidStatus::Unavailable
        };
        status.battery = self.battery_ui.borrow().project(battery);
    }

    pub(crate) fn shutdown(&self) {
        if self.closing.replace(true) {
            return;
        }
        ACTIVE_PRODUCT.with(|slot| {
            slot.take();
        });
        self.timed_awake_until.set(None);
        self.host_scanner.take();
        if let Some(timer) = self.motion_timer.take() {
            timer.invalidate();
        }
        if let Some(timer) = self.status_timer.take() {
            timer.invalidate();
        }
        if let Some(shell) = self.shell.upgrade() {
            shell.view.unmount();
        }
        if let Some(companion) = self.companion.borrow_mut().as_mut() {
            let _ = companion.shutdown();
        }
        if let Some(mut power) = self.power.take() {
            let _ = power.shutdown();
        }
        self.preferences.request_shutdown();
    }

    pub(crate) fn is_stopped(&self) -> bool {
        let mut owner = self.companion.borrow_mut();
        let capture_released = owner.as_mut().is_none_or(|companion| {
            if !companion.capture_released() {
                let _ = companion.tick();
            }
            companion.capture_released()
        });
        if capture_released {
            owner.take();
        }
        capture_released && self.preferences.is_stopped()
    }

    pub(crate) fn preview_visible(&self) -> bool {
        self.companion
            .borrow()
            .as_ref()
            .is_some_and(CompanionCoordinator::preview_visible)
    }

    pub(crate) fn focus_layout(&self) -> [f64; 3] {
        self.focus.layout_ratios()
    }

    pub(crate) fn persisted_usage_count(&self) -> usize {
        read_usage(&self.config.directory).len()
    }

    pub(crate) fn usage_preferences(&self) -> halo_system_ui::PanelPreferences {
        self.system.preferences()
    }

    pub(crate) fn persisted_usage_preferences(
        &self,
    ) -> Result<halo_system_ui::PanelPreferences, String> {
        self.store
            .snapshot()
            .as_ref()
            .map(read_preferences)
            .map_err(ToString::to_string)
    }

    pub(crate) fn persisted_focus_layout(&self) -> Option<[f64; 3]> {
        self.store
            .snapshot()
            .ok()
            .as_ref()
            .and_then(read_focus_layout)
    }

    pub(crate) fn stopwatch_running(&self) -> bool {
        self.companion.borrow().as_ref().is_some_and(|owner| {
            owner.focus().stopwatch().status == halo_focus::TimerStatus::Running
        })
    }
}

fn map_discovered_host(host: DiscoveredAgentHost, now_ms: u64) -> Option<SessionTarget> {
    if host.process_id <= 1 || host.start_time_ms == 0 {
        return None;
    }
    let agent = match host.kind {
        "agyHost" => AgentHost::Antigravity,
        "cursorHost" => AgentHost::Cursor,
        "codexHost" => AgentHost::Codex,
        "claudeHost" => AgentHost::Claude,
        _ => return None,
    };
    let id = format!("{}-{}-{}", host.kind, host.process_id, host.start_time_ms);
    Some(SessionTarget {
        conversation_id: id.clone(),
        event_id: id,
        process_id: host.process_id,
        started_at_ms: host.start_time_ms,
        cwd: host.cwd,
        project: host.project,
        host: agent,
        last_activity_ms: now_ms,
        quiet: false,
    })
}

fn callback<T>(send: mpsc::SyncSender<Event>, event: impl Fn(T) -> Event + 'static) -> impl Fn(T) {
    move |value| {
        if let Err(mpsc::TrySendError::Full(_)) = send.try_send(event(value)) {
            eprintln!("Agent Halo action queue is busy");
        } else {
            schedule_product_wake();
        }
    }
}

pub(crate) fn epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_millis() as u64)
}

fn ambient(
    focus: &FocusController,
    now: u64,
    timed_awake_remaining_secs: Option<u64>,
    active_host_summary: Option<String>,
) -> Option<Ambient> {
    use halo_focus::TimerStatus;
    let timer = focus.pomodoro();
    let stopwatch = focus.stopwatch();
    if timer.status != TimerStatus::Idle {
        let seconds = timer.remaining_at(now).div_ceil(1000);
        return Some(Ambient {
            primary: format!("{:02}:{:02}", seconds / 60, seconds % 60),
            secondary: if stopwatch.status != TimerStatus::Idle {
                format!("SW {}", stopwatch.compact_elapsed_at(now))
            } else {
                timer.phase.label().into()
            },
            tone: if timer.status == TimerStatus::Running {
                Tone::Working
            } else {
                Tone::Neutral
            },
        });
    }
    if stopwatch.status != TimerStatus::Idle {
        return Some(Ambient {
            primary: stopwatch.compact_elapsed_at(now),
            secondary: if stopwatch.status == TimerStatus::Paused {
                "Paused"
            } else {
                "Stopwatch"
            }
            .into(),
            tone: if stopwatch.status == TimerStatus::Running {
                Tone::Working
            } else {
                Tone::Neutral
            },
        });
    }
    if let Some(secs) = timed_awake_remaining_secs {
        let mins = secs.div_ceil(60).max(1);
        let right = if mins >= 60 {
            format!("{}h {}m", mins / 60, mins % 60)
        } else {
            format!("{mins}m left")
        };
        return Some(Ambient {
            primary: "Awake".into(),
            secondary: right,
            tone: Tone::Attention,
        });
    }
    if let Some(host_label) = active_host_summary {
        return Some(Ambient {
            primary: host_label,
            secondary: "Working".into(),
            tone: Tone::Working,
        });
    }
    None
}

fn official_hosts_working(
    hosts: &[DiscoveredAgentHost],
    sampled_at: Instant,
    baselines: &mut HashMap<(i32, u64), (u64, Instant)>,
) -> bool {
    let mut active = false;
    let mut next_baselines = HashMap::with_capacity(hosts.len());
    for host in hosts {
        let Some(total_cpu_ns) = host.total_cpu_ns else {
            continue;
        };
        let key = (host.process_id, host.start_time_ms);
        if let Some(&(prev_cpu_ns, prev_at)) = baselines.get(&key) {
            let elapsed = sampled_at.saturating_duration_since(prev_at);
            if elapsed >= Duration::from_secs(1) && total_cpu_ns >= prev_cpu_ns {
                let cpu_percent =
                    ((total_cpu_ns - prev_cpu_ns) as f64 / elapsed.as_nanos() as f64) * 100.0;
                let threshold = if host.is_gui_app {
                    GUI_ACTIVE_CPU_PERCENT
                } else {
                    CLI_ACTIVE_CPU_PERCENT
                };
                if cpu_percent >= threshold {
                    active = true;
                }
            }
        }
        next_baselines.insert(key, (total_cpu_ns, sampled_at));
    }
    *baselines = next_baselines;
    active
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn official_host_mapping_accepts_only_supported_official_providers() {
        let mapped = map_discovered_host(
            DiscoveredAgentHost {
                kind: "claudeHost",
                process_id: 4242,
                start_time_ms: 12_000,
                cwd: Some("/workspace/agent-halo".into()),
                project: "agent-halo".into(),
                process_name: "claude".into(),
                is_gui_app: false,
                total_cpu_ns: Some(100_000_000),
            },
            99_000,
        )
        .expect("official claude host");
        assert_eq!(mapped.host, AgentHost::Claude);
        assert_eq!(mapped.process_id, 4242);

        let rejected = map_discovered_host(
            DiscoveredAgentHost {
                kind: "lettaHost",
                process_id: 4243,
                start_time_ms: 12_000,
                cwd: None,
                project: "Letta".into(),
                process_name: "letta".into(),
                is_gui_app: false,
                total_cpu_ns: None,
            },
            99_000,
        );
        assert!(rejected.is_none());
    }

    #[test]
    fn idle_gui_app_does_not_hold_agent_working_while_active_cli_does() {
        let start = Instant::now();
        let mut baselines = HashMap::new();
        let idle_gui = vec![DiscoveredAgentHost {
            kind: "cursorHost",
            process_id: 500,
            start_time_ms: 10_000,
            cwd: None,
            project: "Cursor".into(),
            process_name: "Cursor".into(),
            is_gui_app: true,
            total_cpu_ns: Some(1_000_000_000),
        }];
        assert!(!official_hosts_working(&idle_gui, start, &mut baselines));

        // 1% CPU over 5s on Cursor.app remains idle.
        let idle_gui_later = vec![DiscoveredAgentHost {
            total_cpu_ns: Some(1_050_000_000),
            ..idle_gui[0].clone()
        }];
        assert!(!official_hosts_working(
            &idle_gui_later,
            start + Duration::from_secs(5),
            &mut baselines
        ));

        // Active CLI agent using 10% CPU over 5s triggers working.
        let cli_t0 = vec![DiscoveredAgentHost {
            kind: "codexHost",
            process_id: 600,
            start_time_ms: 20_000,
            cwd: None,
            project: "Codex".into(),
            process_name: "codex".into(),
            is_gui_app: false,
            total_cpu_ns: Some(2_000_000_000),
        }];
        assert!(!official_hosts_working(
            &cli_t0,
            start + Duration::from_secs(10),
            &mut baselines
        ));
        let cli_t1 = vec![DiscoveredAgentHost {
            total_cpu_ns: Some(2_500_000_000),
            ..cli_t0[0].clone()
        }];
        assert!(official_hosts_working(
            &cli_t1,
            start + Duration::from_secs(15),
            &mut baselines
        ));
    }

    #[test]
    fn ambient_priority_orders_timers_then_timed_awake_then_working_agents() {
        let focus = FocusController::default();
        assert_eq!(ambient(&focus, 0, None, None), None);
        assert_eq!(
            ambient(&focus, 0, None, Some("Codex".into())),
            Some(Ambient {
                primary: "Codex".into(),
                secondary: "Working".into(),
                tone: Tone::Working,
            })
        );
        assert_eq!(
            ambient(&focus, 0, Some(2700), Some("Codex".into())),
            Some(Ambient {
                primary: "Awake".into(),
                secondary: "45m left".into(),
                tone: Tone::Attention,
            })
        );
    }
}
