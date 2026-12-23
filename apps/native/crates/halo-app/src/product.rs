use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::c_void;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use halo_companion::{CompanionCoordinator, CompanionDisplay};
use halo_core::{PresenceStore, presence::SessionStatus};
use halo_focus::FocusController;
use halo_focus_ui::{FocusIntent, FocusView, MoveState, MovementExercise};
use halo_pet::Exercise;
use halo_power::{ClosedLidTestPhase, KeepAwakeMode, PowerController};
use halo_runtime::{
    ActivityKind, BridgeConnection, HistoryResult, HistoryTarget, RuntimeConfig, RuntimeController,
    RuntimeSnapshot, SettingsReloadResult, TrustedSessionTargets,
};
use halo_sessions_ui::{SessionAction, SessionNotice, SessionsView};
use halo_setup::{
    AssertionStatus, AwakeMode, BridgeStatus, DisplayOption, DisplayStatus, PetPreviewStatus,
    SetupAction, SetupSettings, SetupStatus, SetupView,
};
use halo_store::Store;
use halo_system_ui::{AgentHost, Panel, PanelEvent, SessionTarget, SystemPanels};
use halo_ui::{Action, Ambient, PetPurpose, RouteView, Surface, Tone};
use objc2::rc::Retained;
use objc2::{MainThreadMarker, MainThreadOnly, Message};
use objc2_app_kit::{NSControl, NSModalResponseOK, NSOpenPanel, NSView, NSWorkspace};
use objc2_foundation::{NSRect, NSTimer, NSURL, ns_string};

use crate::power_product::{BatteryAction, BatteryUi, lid_phase};
use crate::session_pet::{Appearance, Artwork};
use crate::shell::{Shell, timer};
use crate::system_product::{
    FixtureBackend, GuardedBackend, PreferencesWriter, ServiceAccess, read_focus_layout,
    read_preferences, read_usage,
};

const DEFAULT_BRIDGE_PORT: u16 = halo_core::bridge::DEFAULT_PORT;

static NEXT_WAKE_TOKEN: AtomicU64 = AtomicU64::new(1);

thread_local! {
    static WAKE_TARGETS: RefCell<HashMap<u64, Weak<Product>>> = RefCell::new(HashMap::new());
}

#[repr(C)]
struct DispatchQueue {
    _opaque: [u8; 0],
}

unsafe extern "C" {
    static _dispatch_main_q: DispatchQueue;
    fn dispatch_async_f(
        queue: *const DispatchQueue,
        context: *mut c_void,
        work: extern "C" fn(*mut c_void),
    );
}

struct WakeContext {
    token: u64,
    pending: Arc<AtomicBool>,
}

extern "C" fn drain_runtime_on_main(context: *mut c_void) {
    if context.is_null() {
        return;
    }
    // SAFETY: `context` was created by `Box::into_raw` in `make_runtime_wake`
    // and is reclaimed exactly once on the main queue.
    let wake = unsafe { Box::from_raw(context.cast::<WakeContext>()) };
    // Pair an AcqRel RMW clear with the worker's AcqRel RMW set so any
    // snapshot stored before a suppressed wake is visible to `drain()`.
    wake.pending.swap(false, Ordering::AcqRel);
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let product = WAKE_TARGETS
            .try_with(|targets| {
                let mut map = targets.borrow_mut();
                match map.get(&wake.token).and_then(Weak::upgrade) {
                    Some(product) => Some(product),
                    None => {
                        map.remove(&wake.token);
                        None
                    }
                }
            })
            .ok()
            .flatten();
        if let Some(product) = product {
            product.tick_status();
        }
    }));
}

fn coalesce_wake(pending: &AtomicBool, dispatch: impl FnOnce()) -> bool {
    if !pending.swap(true, Ordering::AcqRel) {
        dispatch();
        true
    } else {
        false
    }
}

fn make_runtime_wake(token: u64) -> impl Fn() + Send + Sync + 'static {
    let pending = Arc::new(AtomicBool::new(false));
    move || {
        coalesce_wake(&pending, || {
            let context = Box::into_raw(Box::new(WakeContext {
                token,
                pending: Arc::clone(&pending),
            }));
            // SAFETY: `_dispatch_main_q` is libSystem's static main GCD queue
            // and `drain_runtime_on_main` reclaims `context` exactly once.
            unsafe {
                dispatch_async_f(
                    &raw const _dispatch_main_q,
                    context.cast(),
                    drain_runtime_on_main,
                );
            }
        });
    }
}

enum Event {
    Sessions(SessionAction),
    Focus(FocusIntent),
    Setup(Box<SetupAction>),
    System(Box<PanelEvent>),
    Pet(Action),
    LidStarted(Result<ClosedLidTestPhase, String>),
    SetupIo(SetupIo),
    Permissions(halo_setup::PermissionStatus, halo_setup::PermissionStatus),
    TerminalFocus(Result<halo_terminal::TerminalFocusOutcome, String>),
}

struct LocalConfig {
    directory: PathBuf,
    fixture: Option<PathBuf>,
    bridge: PathBuf,
    port: u16,
}

impl LocalConfig {
    fn open(fixture: Option<&Path>, bridge: Option<PathBuf>) -> Result<Self, String> {
        let bridge = match bridge {
            Some(path) if fixture.is_some() => {
                path.canonicalize().map_err(|error| error.to_string())?
            }
            _ => std::env::current_exe()
                .map_err(|error| error.to_string())?
                .with_file_name("halo-bridge"),
        };
        if let Some(fixture) = fixture {
            let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
                .map_err(|error| error.to_string())?;
            let port = listener
                .local_addr()
                .map_err(|error| error.to_string())?
                .port();
            if port == DEFAULT_BRIDGE_PORT || !bridge.is_file() {
                return Err(
                    "Integrated smoke requires a built halo-bridge and an isolated loopback port"
                        .into(),
                );
            }
            return Ok(Self {
                directory: fixture.join("settings"),
                fixture: Some(fixture.to_owned()),
                bridge,
                port,
            });
        }

        let home = std::env::home_dir().ok_or("Could not locate the native app home")?;
        let parent = home.join("Library/Application Support");
        if !parent.is_dir() {
            return Err("The user's Application Support directory is unavailable".into());
        }
        let directory = parent.join("com.mahirocoko.agent-halo-native-preview");
        Ok(Self {
            directory,
            fixture: None,
            bridge,
            port: DEFAULT_BRIDGE_PORT,
        })
    }

    fn runtime(&self) -> RuntimeConfig {
        match &self.fixture {
            Some(root) => RuntimeConfig::fixture(&self.bridge, root, self.port),
            None => RuntimeConfig::production(&self.bridge, &self.directory),
        }
    }
}

pub(crate) struct Product {
    shell: Weak<Shell>,
    sessions: SessionsView,
    session_pet: Rc<Artwork>,
    session_pet_appearance: Cell<Option<Appearance>>,
    focus: FocusView,
    setup: SetupView,
    system: SystemPanels,
    companion: RefCell<Option<CompanionCoordinator>>,
    unavailable_focus: FocusController,
    power: RefCell<Option<PowerController>>,
    battery_ui: RefCell<BatteryUi>,
    send: mpsc::SyncSender<Event>,
    picker: RefCell<Option<Retained<NSOpenPanel>>>,
    permission_pending: Cell<bool>,
    store: Rc<Store>,
    runtime: RefCell<RuntimeController>,
    newest: RefCell<Option<Arc<RuntimeSnapshot>>>,
    service_access: Arc<ServiceAccess>,
    target_stamp: Cell<Option<Instant>>,
    focus_pending: Cell<bool>,
    events: mpsc::Receiver<Event>,
    receipts: RefCell<Vec<mpsc::Receiver<HistoryResult>>>,
    settings_receipt: RefCell<Option<mpsc::Receiver<SettingsReloadResult>>>,
    settings_trust: Cell<SettingsTrust>,
    preferences: PreferencesWriter,
    move_state: RefCell<MoveState>,
    status: RefCell<SetupStatus>,
    settings: RefCell<Option<SetupSettings>>,
    display: RefCell<Option<(halo_platform::Display, bool)>>,
    status_timer: RefCell<Option<Retained<NSTimer>>>,
    motion_timer: RefCell<Option<Retained<NSTimer>>>,
    wake_token: u64,
    ticking: Cell<bool>,
    closing: Cell<bool>,
    config: LocalConfig,
}

impl Product {
    pub(crate) fn start(
        mtm: MainThreadMarker,
        shell: &Rc<Shell>,
        fixture_root: Option<&Path>,
        bridge: Option<PathBuf>,
        cached_usage_only: bool,
    ) -> Result<Rc<Self>, String> {
        let config = LocalConfig::open(fixture_root, bridge)?;
        let fixture = fixture_root.is_some();
        let store = Rc::new(Store::open(&config.directory).map_err(|error| error.to_string())?);
        let settings = SetupSettings::read(&store).ok();
        let preferences = store
            .snapshot()
            .as_ref()
            .map(read_preferences)
            .unwrap_or_default();
        let (send, events) = mpsc::sync_channel(64);
        let session_events = callback(send.clone(), Event::Sessions);
        let session_shell = Rc::downgrade(shell);
        let sessions = SessionsView::new(mtm, NSRect::ZERO, move |action| {
            if let SessionAction::SelectionChanged(id) = &action
                && let Some(shell) = session_shell.upgrade()
            {
                shell.set_session_selection(id.is_some());
            }
            session_events(action);
        });
        let focus = FocusView::new(mtm, Rc::new(callback(send.clone(), Event::Focus)));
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
                Arc::new(GuardedBackend::new(config.port, service_access.clone())),
                preferences,
                panel_event,
            )
        };
        for encoded in read_usage(&config.directory) {
            let _ = system.seed_usage_cache(&encoded);
        }
        if cached_usage_only {
            system.set_usage_polling(false);
        }
        system.clear_session_targets();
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
            // The preview's independent native assertion owner never reads imported battery values.
            Store::open(&path)
                .ok()
                .and_then(|_| PowerController::new(&path, |_| {}).ok())
        };
        let wake_token = NEXT_WAKE_TOKEN.fetch_add(1, Ordering::Relaxed);
        let runtime =
            RuntimeController::start_with_wake(config.runtime(), make_runtime_wake(wake_token))
                .map_err(|error| error.to_string())?;
        let preferences = match PreferencesWriter::new(config.directory.clone()) {
            Ok(preferences) => preferences,
            Err(error) => {
                let _ = runtime.shutdown_and_wait();
                return Err(error);
            }
        };
        let product = Rc::new(Self {
            shell: Rc::downgrade(shell),
            sessions,
            session_pet: Rc::default(),
            session_pet_appearance: Cell::default(),
            focus,
            setup,
            system,
            companion: RefCell::new(companion),
            unavailable_focus: FocusController::default(),
            power: RefCell::new(power),
            battery_ui: RefCell::default(),
            send: send.clone(),
            picker: RefCell::default(),
            permission_pending: Cell::new(false),
            store,
            runtime: RefCell::new(runtime),
            newest: RefCell::default(),
            service_access,
            target_stamp: Cell::new(None),
            focus_pending: Cell::new(false),
            events,
            receipts: RefCell::default(),
            settings_receipt: RefCell::default(),
            settings_trust: Cell::new(SettingsTrust::Open),
            preferences,
            move_state: RefCell::new(move_state),
            status: RefCell::new(SetupStatus {
                bridge: BridgeStatus::Checking,
                pet_preview,
                migration: if fixture {
                    halo_setup::MigrationCapability::Unavailable
                } else {
                    halo_setup::MigrationCapability::Ready
                },
                ..SetupStatus::default()
            }),
            settings: RefCell::new(settings),
            display: RefCell::default(),
            status_timer: RefCell::default(),
            motion_timer: RefCell::default(),
            wake_token,
            ticking: Cell::new(false),
            closing: Cell::new(false),
            config,
        });
        WAKE_TARGETS.with(|targets| {
            targets
                .borrow_mut()
                .insert(wake_token, Rc::downgrade(&product));
        });
        shell.on_pet(Rc::new(callback(send, Event::Pet)));
        product.mount(shell);
        product.integration_action(None);
        product.check_permissions();
        product.apply_settings();
        product.reload_layouts();
        product.tick_status();
        let weak = Rc::downgrade(&product);
        product.status_timer.replace(Some(timer(
            halo_runtime::DRAIN_INTERVAL.as_secs_f64(),
            true,
            move |timer| {
                if let Some(product) = weak.upgrade() {
                    product.tick_status();
                } else {
                    timer.invalidate();
                }
            },
        )));
        Ok(product)
    }

    fn mount(self: &Rc<Self>, shell: &Shell) {
        let weak = Rc::downgrade(self);
        let keyboard = Rc::downgrade(self);
        let escape = Rc::downgrade(self);
        shell.view.set_route(
            Surface::Sessions,
            Some(
                RouteView::new(self.sessions.view())
                    .on_active(move |active| {
                        if !active && let Some(product) = weak.upgrade() {
                            product.sessions.disarm_history_confirmation();
                        }
                    })
                    .on_keyboard(move || {
                        keyboard.upgrade().map_or_else(Vec::new, |product| {
                            product
                                .sessions
                                .keyboard_controls()
                                .into_iter()
                                .map(Retained::into_super)
                                .collect()
                        })
                    })
                    .on_escape(move || {
                        escape
                            .upgrade()
                            .is_some_and(|product| product.sessions.handle_escape())
                    }),
            ),
        );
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
                        if !active && let Some(product) = inactive.upgrade() {
                            product.focus.deactivate();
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
        let current_settings = Rc::downgrade(self);
        shell.view.set_route(
            Surface::Setup,
            Some(
                RouteView::new(self.setup.view())
                    .on_active(move |mounted| {
                        if mounted && let Some(product) = current_settings.upgrade() {
                            let _ = product.setup.reload_settings();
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
                Event::Sessions(action) => self.session_action(action),
                Event::Focus(intent) => self.focus_intent(intent),
                Event::Setup(action) => self.setup_action(*action),
                Event::System(event) => self.system_event(*event),
                Event::Pet(action) => self.pet_action(action),
                Event::SetupIo(result) => self.finish_setup_io(result),
                Event::Permissions(camera, notifications) => {
                    self.permission_pending.set(false);
                    let mut status = self.status.borrow_mut();
                    status.camera = camera;
                    status.notifications = notifications;
                }
                Event::TerminalFocus(result) => self.finish_terminal_focus(result),
                Event::LidStarted(result) => {
                    let previous = self.status.borrow().closed_lid.clone();
                    self.status.borrow_mut().closed_lid = match result {
                        Ok(phase) => lid_phase(phase, &previous),
                        Err(error) => halo_setup::ClosedLidStatus::StartFailed(error),
                    };
                }
            }
        }
        self.receipts
            .borrow_mut()
            .retain(|receipt| match receipt.try_recv() {
                Ok(HistoryResult::Applied) => {
                    self.sessions
                        .set_notice(Some(SessionNotice::Status("Local history updated.".into())));
                    false
                }
                Ok(HistoryResult::Stale) => {
                    self.sessions.set_notice(Some(SessionNotice::Error(
                        "The selected sessions changed. Review the updated list.".into(),
                    )));
                    false
                }
                Ok(HistoryResult::StorageUnavailable) | Err(mpsc::TryRecvError::Disconnected) => {
                    self.sessions.set_notice(Some(SessionNotice::Error(
                        "Local history could not be saved.".into(),
                    )));
                    false
                }
                Err(mpsc::TryRecvError::Empty) => true,
            });
        self.finish_settings_reload();
        if self.settings_receipt.borrow().is_none()
            && let Some(snapshot) = self.runtime.borrow().drain()
        {
            self.update_snapshot(&snapshot);
            self.settings_trust
                .set(self.settings_trust.get().projection_consumed());
            self.newest.replace(Some(snapshot));
            self.sync_power();
        }
        if self
            .target_stamp
            .get()
            .is_some_and(|seen| seen.elapsed() > Duration::from_secs(15))
        {
            self.clear_trust();
        }
        self.sync_display();
        self.refresh_setup();
        self.adjust_companion_clock();
        self.project_focus();
    }

    fn adjust_companion_clock(self: &Rc<Self>) {
        let needs_frames = self.shell.upgrade().is_some_and(|shell| {
            let app = objc2_app_kit::NSApplication::sharedApplication(shell.view.view().mtm());
            app.windows().iter().any(|window| {
                window.windowNumber() != shell.notch.windowNumber()
                    && window.isVisible()
                    && window
                        .styleMask()
                        .contains(objc2_app_kit::NSWindowStyleMask::NonactivatingPanel)
            })
        });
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
            // Reconcile timers and notification replies when no Pet pixels are animating.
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

    fn update_snapshot(&self, snapshot: &RuntimeSnapshot) {
        // SessionsView currently consumes rows plus the independently supplied detail.
        let now = epoch_ms().min(i64::MAX as u64) as i64;
        let mut projection = PresenceStore::new().project(now, None);
        projection.sessions.clone_from(&snapshot.sessions);
        projection.ambient_status = snapshot.notch.status;
        projection.ambient_activity = snapshot.notch.activity;
        projection
            .ambient_conversation_id
            .clone_from(&snapshot.notch.conversation_id);
        projection.has_working_activity = snapshot.has_working_activity;
        self.sessions
            .apply(&projection, &snapshot.recent, now, snapshot.detail.as_ref());
        self.publish_targets(snapshot);
        if let Some(shell) = self.shell.upgrade() {
            shell.set_session_layout(
                snapshot.sessions.len(),
                self.sessions.selected_session_id().is_some(),
            );
        }
        if let Some(companion) = self.companion.borrow_mut().as_mut() {
            companion.update_working(snapshot.has_working_activity);
        }
        self.status.borrow_mut().bridge = match snapshot.connection {
            BridgeConnection::Connected => BridgeStatus::Online("Local bridge connected".into()),
            BridgeConnection::Connecting => BridgeStatus::Checking,
            BridgeConnection::Disconnected => BridgeStatus::Offline(
                if snapshot.issues.supervisor_unavailable {
                    "Bridge executable or supervisor unavailable"
                } else {
                    "Waiting for the local bridge"
                }
                .into(),
            ),
        };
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
        if let Some(shell) = self.shell.upgrade() {
            shell.set_ambient(ambient(self.newest.borrow().as_deref(), focus, now));
        }
    }

    fn session_action(&self, action: SessionAction) {
        let runtime = self.runtime.borrow();
        match action {
            SessionAction::SelectionChanged(id) => {
                if runtime.select_session(id).is_err() {
                    self.session_unavailable();
                }
            }
            SessionAction::Focus { conversation_id } => self.focus_terminal(&conversation_id),
            action @ (SessionAction::DismissCompleted { .. } | SessionAction::DeleteHistory(_)) => {
                let (targets, delete) = match action {
                    SessionAction::DismissCompleted { targets, .. } => (targets, false),
                    SessionAction::DeleteHistory(targets) => (targets, true),
                    _ => unreachable!(),
                };
                let targets = targets
                    .into_iter()
                    .map(|target| HistoryTarget {
                        conversation_id: target.conversation_id,
                        last_activity_at_ms: target.last_activity_at_ms,
                        status: target.status,
                    })
                    .collect();
                let result = if delete {
                    runtime.delete_history(targets)
                } else {
                    runtime.dismiss_completed(targets)
                };
                match result {
                    Ok(receipt) => self.receipts.borrow_mut().push(receipt),
                    Err(_) => self.session_unavailable(),
                }
            }
        }
    }

    fn publish_targets(&self, snapshot: &RuntimeSnapshot) {
        match self
            .service_access
            .remember_bridge_hosts(&snapshot.protected_bridge_hosts)
        {
            Some(true) => self.clear_trust(),
            Some(false) => {}
            None => {
                self.clear_trust();
                return;
            }
        }
        let converted = if self.settings_trust.get().allows_targets(
            snapshot.connection,
            snapshot.issues.settings_unavailable,
            snapshot.issues.bridge_data_unavailable,
        ) {
            match &snapshot.trusted_session_targets {
                TrustedSessionTargets::Complete(targets) => {
                    targets.iter().map(map_target).collect::<Option<Vec<_>>>()
                }
                TrustedSessionTargets::Unknown => None,
            }
        } else {
            None
        };
        if let Some(targets) = converted {
            self.service_access.set_session_hosts(&targets);
            self.system.set_session_targets(targets);
            self.target_stamp.set(Some(Instant::now()));
            self.service_access.set_trusted(true);
        } else {
            self.clear_trust();
        }
    }

    fn clear_trust(&self) {
        self.service_access.set_trusted(false);
        self.target_stamp.set(None);
        self.system.clear_session_targets();
    }

    fn focus_terminal(&self, conversation_id: &str) {
        if self.focus_pending.get() {
            return;
        }
        if self.config.fixture.is_some() {
            self.sessions
                .set_notice(Some(SessionNotice::Status("Fixture terminal focus".into())));
            return;
        }
        let snapshot = self.newest.borrow();
        let Some(target) = snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.trusted_session_target(conversation_id))
            .filter(|target| map_target(target).is_some())
            .filter(|_| {
                self.target_stamp
                    .get()
                    .is_some_and(|seen| seen.elapsed() <= Duration::from_secs(15))
            })
        else {
            self.sessions.set_notice(Some(SessionNotice::Error(
                "Current verified terminal identity unavailable.".into(),
            )));
            return;
        };
        let target = target.clone();
        self.focus_pending.set(true);
        let send = self.send.clone();
        if std::thread::Builder::new()
            .name("halo-terminal-focus".into())
            .spawn(move || {
                let herdr_target = target.herdr.as_ref().and_then(|herdr| {
                    Some(halo_terminal::HerdrFocusTarget {
                        socket_path: &herdr.socket_path,
                        pane_id: &herdr.pane_id,
                        source_pid: target.process_id.try_into().ok()?,
                        source_started_at_ms: target.started_at_ms,
                    })
                });
                let request = halo_terminal::TerminalFocusRequest {
                    conversation_id: &target.conversation_id,
                    cwd: Some(&target.cwd),
                    herdr_target,
                };
                let _ = send.send(Event::TerminalFocus(halo_terminal::focus_terminal(
                    &request,
                )));
            })
            .is_err()
        {
            self.finish_terminal_focus(Err("Terminal focus task could not start.".into()));
        }
    }

    fn finish_terminal_focus(&self, result: Result<halo_terminal::TerminalFocusOutcome, String>) {
        self.focus_pending.set(false);
        match result {
            Ok(outcome) => {
                self.sessions
                    .set_notice(Some(SessionNotice::Status(outcome.message())));
                if outcome.is_exact_match()
                    && let Some(shell) = self.shell.upgrade()
                    && shell.view.mounted_surface() == Some(Surface::Sessions)
                {
                    shell.handle(Action::Close);
                }
            }
            Err(error) => self.sessions.set_notice(Some(SessionNotice::Error(error))),
        }
    }

    fn session_unavailable(&self) {
        self.sessions.set_notice(Some(SessionNotice::Error(
            "Session action unavailable. Try again after the bridge refreshes.".into(),
        )));
    }

    fn focus_intent(&self, intent: FocusIntent) {
        let mut owner = self.companion.borrow_mut();
        let Some(companion) = owner.as_mut() else {
            return;
        };
        let result = match intent {
            FocusIntent::Timer(action) => {
                if self.config.fixture.is_some()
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
            FocusIntent::StartMovement(exercise) if self.config.fixture.is_none() => companion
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
            SetupAction::SettingsReplaced { settings, .. } => {
                let previous = self.settings.replace(Some(settings.clone()));
                if previous.is_some_and(|previous| {
                    previous.battery.threshold_percent != settings.battery.threshold_percent
                }) {
                    // Only migrate the configured threshold. A persisted imported armed
                    // flag never authorizes the preview to arm its separate power owner.
                    self.apply_battery(BatteryAction::Threshold(
                        settings.battery.threshold_percent,
                    ));
                }
                SettingsReplacement {
                    reload_owners: || self.reload_settings_owners(),
                    apply_setup: || {
                        self.apply_settings();
                        self.reload_layouts();
                    },
                }
                .run();
            }
            SetupAction::CheckBridge => {
                self.integration_action(None);
                self.check_permissions();
            }
            SetupAction::OpenPermissionSettings(permission) => {
                self.open_permission_settings(permission)
            }
            SetupAction::Install(kind) => self.integration_action(Some(kind)),
            SetupAction::ChooseLegacyImport => self.choose_import(),
            SetupAction::SetBatterySleepThreshold(percent) => {
                self.apply_battery(BatteryAction::Threshold(percent))
            }
            SetupAction::SetBatterySleepArmed(armed) => {
                self.apply_battery(BatteryAction::Armed(armed))
            }
            SetupAction::StartClosedLid => self.start_closed_lid(),
            SetupAction::StopClosedLid => self.stop_closed_lid(),
        }
    }

    fn reload_settings_owners(&self) {
        self.clear_trust();
        self.submit_settings_reload();
        if let Some(companion) = self.companion.borrow_mut().as_mut()
            && let Err(error) = companion.reload_settings()
        {
            let issue = format!("Settings saved. Focus or Pet state could not reload: {error}");
            self.status.borrow_mut().connection_notice = Some(issue);
        }
    }

    fn submit_settings_reload(&self) {
        self.settings_trust.set(SettingsTrust::Pending);
        // Any earlier receipt no longer authorizes the latest Setup replacement.
        self.settings_receipt.take();
        match self.runtime.borrow().reload_settings() {
            Ok(receipt) => {
                self.settings_receipt.replace(Some(receipt));
            }
            Err(_) => self.defer_settings_reload(),
        }
    }

    fn defer_settings_reload(&self) {
        self.settings_trust
            .set(SettingsTrust::retry_from(Instant::now()));
        self.clear_trust();
        self.status.borrow_mut().connection_notice =
            Some("Settings saved. Waiting for session history to reload.".into());
    }

    fn finish_settings_reload(&self) {
        if self.settings_trust.get().should_retry(Instant::now()) {
            self.submit_settings_reload();
        }
        let outcome = self
            .settings_receipt
            .borrow()
            .as_ref()
            .map(mpsc::Receiver::try_recv);
        match outcome.and_then(|outcome| SettingsTrust::from_receipt(outcome, Instant::now())) {
            Some(SettingsTrust::AwaitingProjection) => {
                self.settings_receipt.take();
                self.settings_trust.set(SettingsTrust::AwaitingProjection);
                let mut status = self.status.borrow_mut();
                if status.connection_notice.as_deref()
                    == Some("Settings saved. Waiting for session history to reload.")
                {
                    status.connection_notice = None;
                }
            }
            Some(SettingsTrust::RetryAt(_)) => {
                self.settings_receipt.take();
                self.defer_settings_reload();
            }
            _ => {}
        }
    }

    fn check_permissions(&self) {
        if self.config.fixture.is_some() || self.permission_pending.replace(true) {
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
        });
    }

    fn open_permission_settings(&self, permission: halo_setup::Permission) {
        if self.config.fixture.is_some() {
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
        if !NSURL::URLWithString(link)
            .is_some_and(|url| NSWorkspace::sharedWorkspace().openURL(&url))
        {
            self.status.borrow_mut().connection_notice =
                Some("Could not open System Settings.".into());
        }
    }

    fn integration_action(&self, install: Option<halo_setup::Integration>) {
        use halo_setup::IntegrationStatus::*;
        if self.config.fixture.is_some() {
            return;
        }
        let Some(home) = std::env::home_dir() else {
            return;
        };
        let bridge = self.config.bridge.clone();
        let targets: Vec<_> = halo_setup::Integration::ALL
            .into_iter()
            .enumerate()
            .filter(|&(index, kind)| {
                install.is_none_or(|selected| selected == kind)
                    && !matches!(
                        self.status.borrow().integrations[index],
                        Checking | Installing
                    )
            })
            .collect();
        for &(index, _) in &targets {
            self.status.borrow_mut().integrations[index] = if install.is_some() {
                Installing
            } else {
                Checking
            };
        }
        let send = self.send.clone();
        std::thread::spawn(move || {
            let statuses = targets
                .into_iter()
                .map(|(index, kind)| {
                    let target = integration_target(&home, &bridge, kind);
                    let status = if install.is_none() {
                        match target.status() {
                            Ok(status) if status.installed => {
                                Installed(status.path.display().to_string())
                            }
                            Ok(status) => Missing(status.path.display().to_string()),
                            Err(error) => Failed(error.to_string()),
                        }
                    } else if !bridge.is_file() {
                        Failed("Packaged bridge executable unavailable".into())
                    } else {
                        match target.install() {
                            Ok(installation) => Installed(installation.backup.map_or_else(
                                || installation.path.display().to_string(),
                                |backup| {
                                    format!(
                                        "{} · backup: {}",
                                        installation.path.display(),
                                        backup.display()
                                    )
                                },
                            )),
                            Err(error) => Failed(error.to_string()),
                        }
                    };
                    (index, status)
                })
                .collect();
            let _ = send.send(Event::SetupIo(SetupIo::Integrations(statuses)));
        });
    }

    fn choose_import(&self) {
        if self.config.fixture.is_some() || self.picker.borrow().is_some() {
            return;
        }
        let Some(shell) = self.shell.upgrade() else {
            return;
        };
        shell.handle(Action::Open);
        let panel = NSOpenPanel::openPanel(shell.view.view().mtm());
        panel.setTitle(Some(ns_string!("Choose Agent Halo settings export")));
        panel.setMessage(Some(ns_string!(
            "Select the export folder to include its native settings, or choose a standalone JSON export."
        )));
        panel.setCanChooseDirectories(true);
        panel.setAllowsMultipleSelection(false);
        self.picker.replace(Some(panel.clone()));
        self.status.borrow_mut().migration = halo_setup::MigrationCapability::Reading;
        let send = self.send.clone();
        let chosen = panel.clone();
        let handler = block2::RcBlock::new(move |response| {
            let send = send.clone();
            let path = if response == NSModalResponseOK {
                chosen
                    .URL()
                    .and_then(|url| url.path())
                    .map(|path| PathBuf::from(path.to_string()))
            } else {
                None
            };
            std::thread::spawn(move || {
                let result = path.as_deref().map(crate::migration::read_legacy);
                let _ = send.send(Event::SetupIo(SetupIo::Import(result)));
            });
        });
        panel.beginSheetModalForWindow_completionHandler(&shell.notch, &handler);
    }

    fn finish_setup_io(&self, result: SetupIo) {
        match result {
            SetupIo::Integrations(statuses) => {
                for (index, status) in statuses {
                    self.status.borrow_mut().integrations[index] = status;
                }
            }
            SetupIo::Import(result) => {
                self.picker.take();
                let result = result.map(|result| {
                    result.and_then(|loaded| {
                        self.status.borrow_mut().connection_notice =
                            (!loaded.notices.is_empty()).then(|| loaded.notices.join(" · "));
                        self.setup
                            .stage_legacy_import(loaded.legacy, 0)
                            .map_err(|error| error.to_string())
                    })
                });
                self.status.borrow_mut().migration = match result {
                    Some(Err(error)) => halo_setup::MigrationCapability::Failed(error),
                    _ => halo_setup::MigrationCapability::Ready,
                };
            }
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
        let appearance = settings
            .as_ref()
            .map_or_else(Appearance::default, |settings| Appearance {
                identity: settings.pet,
                loadout: settings.loadout,
                motion: settings.motion,
            });
        if self.session_pet_appearance.replace(Some(appearance)) != Some(appearance) {
            let artwork = self.session_pet.clone();
            self.sessions
                .set_pet_renderer(move |row, frame, mtm| artwork.view(appearance, row, frame, mtm));
        }
        if let Some(settings) = settings.as_ref() {
            if let Some(shell) = self.shell.upgrade() {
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
                    completion_enabled: settings.completion_pet && self.config.fixture.is_none(),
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
        let (Some(power), Some(settings)) = (power.as_ref(), settings.as_ref()) else {
            return;
        };
        let working = self
            .newest
            .borrow()
            .as_ref()
            .is_some_and(|snapshot| snapshot.has_working_activity);
        let mode = |mode| match mode {
            AwakeMode::On => KeepAwakeMode::On,
            AwakeMode::Agent => KeepAwakeMode::Agent,
            AwakeMode::Off => KeepAwakeMode::Off,
        };
        let assertion = |result| match result {
            Ok(true) => AssertionStatus::Active,
            Ok(false) => AssertionStatus::Standby,
            Err(error) => AssertionStatus::Failed(error),
        };
        let mut status = self.status.borrow_mut();
        status.display_awake =
            assertion(power.set_display_awake(mode(settings.display_awake), working));
        status.system_awake =
            assertion(power.set_system_awake(mode(settings.system_awake), working));
        let battery = power.battery_sleep_status();
        status.closed_lid = if battery.supported {
            lid_phase(power.closed_lid_phase(), &status.closed_lid)
        } else {
            halo_setup::ClosedLidStatus::Unavailable
        };
        status.battery = self.battery_ui.borrow().project(battery);
    }

    pub(crate) fn shutdown(&self) {
        if self.closing.replace(true) {
            return;
        }
        let _ = WAKE_TARGETS.try_with(|targets| {
            targets.borrow_mut().remove(&self.wake_token);
        });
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
        if let Some(panel) = self.picker.take() {
            // SAFETY: Cancel the picker owned by this main-thread app.
            unsafe { panel.cancel(None) };
        }
        self.preferences.request_shutdown();
        self.runtime.borrow_mut().request_shutdown();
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
            // Release the persistent Focus lock before another process opens the profile.
            owner.take();
        }
        capture_released && self.runtime.borrow().is_stopped() && self.preferences.is_stopped()
    }

    pub(crate) fn fixture_port(&self) -> Option<u16> {
        self.config.fixture.as_ref().map(|_| self.config.port)
    }

    pub(crate) fn snapshot(&self) -> Option<Arc<RuntimeSnapshot>> {
        self.newest.borrow().clone()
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

fn map_target(target: &halo_runtime::TrustedSessionTarget) -> Option<SessionTarget> {
    if target.process_id <= 1 || target.started_at_ms == 0 || target.cwd.is_empty() {
        return None;
    }
    let host = match target.source_kind.as_str() {
        "lettaHost" => AgentHost::Letta,
        "agyHost" => AgentHost::Antigravity,
        "cursorHost" => AgentHost::Cursor,
        "codexHost" => AgentHost::Codex,
        "piHost" => AgentHost::Pi,
        _ => return None,
    };
    Some(SessionTarget {
        conversation_id: target.conversation_id.clone(),
        event_id: target.event_id.clone(),
        process_id: target.process_id,
        started_at_ms: target.started_at_ms,
        cwd: Some(target.cwd.clone()),
        project: target.project.clone(),
        host,
        herdr_pane_id: target.herdr.as_ref().map(|herdr| herdr.pane_id.clone()),
        last_activity_ms: target.last_activity_ms,
        quiet: target.quiet,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SettingsTrust {
    Open,
    Pending,
    RetryAt(Instant),
    AwaitingProjection,
}

impl SettingsTrust {
    fn retry_from(now: Instant) -> Self {
        Self::RetryAt(now + Duration::from_secs(2))
    }

    fn from_receipt(
        outcome: Result<SettingsReloadResult, mpsc::TryRecvError>,
        now: Instant,
    ) -> Option<Self> {
        match outcome {
            Ok(SettingsReloadResult::Applied) => Some(Self::AwaitingProjection),
            Ok(SettingsReloadResult::StorageUnavailable)
            | Err(mpsc::TryRecvError::Disconnected) => Some(Self::retry_from(now)),
            Err(mpsc::TryRecvError::Empty) => None,
        }
    }

    fn should_retry(self, now: Instant) -> bool {
        matches!(self, Self::RetryAt(at) if now >= at)
    }

    fn allows_targets(
        self,
        connection: BridgeConnection,
        settings_error: bool,
        bridge_error: bool,
    ) -> bool {
        self == Self::Open
            && connection == BridgeConnection::Connected
            && !settings_error
            && !bridge_error
    }

    fn projection_consumed(self) -> Self {
        if self == Self::AwaitingProjection {
            // The worker's latest slot can still contain a pre-reload projection if
            // deduplication skipped the refresh publication. Stay blocked for that
            // first drain and require the runtime's next trusted heartbeat.
            Self::Open
        } else {
            self
        }
    }
}

struct SettingsReplacement<Reload, Apply> {
    reload_owners: Reload,
    apply_setup: Apply,
}

impl<Reload: FnOnce(), Apply: FnOnce()> SettingsReplacement<Reload, Apply> {
    fn run(self) {
        // The coordinator must recover the authoritative timer snapshot first.
        // Applying Pet preferences can reschedule a running timer notification.
        (self.reload_owners)();
        (self.apply_setup)();
    }
}

enum SetupIo {
    Integrations(Vec<(usize, halo_setup::IntegrationStatus)>),
    Import(Option<Result<crate::migration::LoadedExport, String>>),
}

fn integration_target(
    home: &std::path::Path,
    bridge: &std::path::Path,
    kind: halo_setup::Integration,
) -> halo_integrations::Target {
    use halo_integrations::{HookPaths, LettaPaths, Target};
    let paths = |dir: &str, script: &str| HookPaths {
        config: home.join(dir).join("hooks.json"),
        legacy_script: home.join(dir).join("hooks").join(script),
        bridge: bridge.to_owned(),
    };
    match kind {
        halo_setup::Integration::Letta => Target::Letta(LettaPaths {
            mod_file: home.join(".letta/mods/agent-halo.js"),
            relay: home.join(".letta/hooks/agent-halo-hook.mjs"),
        }),
        halo_setup::Integration::Antigravity => {
            Target::Antigravity(paths(".gemini/config", "agent-halo-agy-hook.mjs"))
        }
        halo_setup::Integration::Cursor => {
            Target::Cursor(paths(".cursor", "agent-halo-cursor-hook.mjs"))
        }
        halo_setup::Integration::Codex => {
            Target::Codex(paths(".codex", "agent-halo-codex-hook.mjs"))
        }
    }
}

fn callback<T>(send: mpsc::SyncSender<Event>, event: impl Fn(T) -> Event + 'static) -> impl Fn(T) {
    move |value| {
        if let Err(mpsc::TrySendError::Full(_)) = send.try_send(event(value)) {
            eprintln!("Agent Halo action queue is busy");
        }
    }
}

pub(crate) fn epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_millis() as u64)
}

fn ambient(
    snapshot: Option<&RuntimeSnapshot>,
    focus: &FocusController,
    now: u64,
) -> Option<Ambient> {
    use halo_focus::TimerStatus;
    let activity = snapshot.and_then(|snapshot| {
        let (primary, tone) = match snapshot.notch.status {
            SessionStatus::Attention => (attention_label(snapshot), Tone::Attention),
            SessionStatus::Error => ("Error", Tone::Error),
            SessionStatus::Working => ("Working", Tone::Working),
            SessionStatus::Done => ("Done", Tone::Done),
            _ => return None,
        };
        let secondary = snapshot
            .notch
            .conversation_id
            .as_ref()
            .and_then(|id| {
                snapshot
                    .sessions
                    .iter()
                    .find(|row| row.conversation_id == *id)
                    .map(|row| row.project.clone())
            })
            .unwrap_or_default();
        Some(Ambient {
            primary: primary.into(),
            secondary,
            tone,
        })
    });
    if activity
        .as_ref()
        .is_some_and(|signal| matches!(signal.tone, Tone::Attention | Tone::Error))
    {
        return activity;
    }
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
    activity
}

fn attention_label(snapshot: &RuntimeSnapshot) -> &'static str {
    let question_row = snapshot.notch.conversation_id.as_ref().is_some_and(|id| {
        snapshot
            .sessions
            .iter()
            .any(|row| &row.conversation_id == id && row.activity.label == "question")
    });
    let question_event = snapshot.notch.replay_id.as_ref().is_some_and(|id| {
        snapshot.recent.iter().any(|event| &event.id == id && matches!(
            &event.data, halo_core::protocol::EventData::AttentionRequested { kind, .. } if kind == "question"
        ))
    });
    if snapshot.notch.activity == ActivityKind::Asking || question_row || question_event {
        "Question"
    } else {
        "Approval needed"
    }
}

impl Drop for Product {
    fn drop(&mut self) {
        let _ = WAKE_TARGETS.try_with(|targets| {
            targets.borrow_mut().remove(&self.wake_token);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_reload_failure_blocks_trust_until_a_successful_reload_and_fresh_projection() {
        let now = Instant::now();
        let connected = BridgeConnection::Connected;
        let mut gate = SettingsTrust::Pending;
        assert!(!gate.allows_targets(connected, false, false));

        let (send, receipt) = mpsc::sync_channel(1);
        assert_eq!(SettingsTrust::from_receipt(receipt.try_recv(), now), None);
        send.send(SettingsReloadResult::StorageUnavailable).unwrap();
        gate = SettingsTrust::from_receipt(receipt.try_recv(), now).unwrap();
        assert!(!gate.should_retry(now));
        assert!(gate.should_retry(now + Duration::from_secs(2)));
        assert!(
            !gate
                .projection_consumed()
                .allows_targets(connected, false, false)
        );

        send.send(SettingsReloadResult::Applied).unwrap();
        gate = SettingsTrust::from_receipt(receipt.try_recv(), now).unwrap();
        assert!(!gate.allows_targets(connected, false, false));
        gate = gate.projection_consumed();
        assert!(!gate.allows_targets(BridgeConnection::Disconnected, false, false));
        assert!(!gate.allows_targets(connected, true, false));
        assert!(!gate.allows_targets(connected, false, true));
        assert!(gate.allows_targets(connected, false, false));
    }

    #[test]
    fn setup_replacement_reloads_timer_owners_before_applying_pet_preferences() {
        let restored_timer = Cell::new("old");
        SettingsReplacement {
            reload_owners: || restored_timer.set("restored"),
            apply_setup: || assert_eq!(restored_timer.get(), "restored"),
        }
        .run();
    }

    #[test]
    fn runtime_wake_coalesces_until_cleared() {
        let pending = AtomicBool::new(false);
        let mut dispatches = 0usize;
        assert!(coalesce_wake(&pending, || dispatches += 1));
        assert!(!coalesce_wake(&pending, || dispatches += 1));
        assert_eq!(dispatches, 1);

        pending.swap(false, Ordering::AcqRel);
        assert!(coalesce_wake(&pending, || dispatches += 1));
        assert_eq!(dispatches, 2);
    }

    #[test]
    fn drain_runtime_on_main_handles_null_and_cleans_stale_token() {
        // Null pointer is a safe no-op.
        drain_runtime_on_main(std::ptr::null_mut());

        // Stale weak target is pruned and `pending` is cleared via AcqRel swap.
        let token = NEXT_WAKE_TOKEN.fetch_add(1, Ordering::Relaxed);
        WAKE_TARGETS.with(|targets| {
            targets.borrow_mut().insert(token, Weak::new());
        });
        let pending = Arc::new(AtomicBool::new(true));
        let ctx = Box::into_raw(Box::new(WakeContext {
            token,
            pending: Arc::clone(&pending),
        }));
        drain_runtime_on_main(ctx.cast());
        assert!(!pending.load(Ordering::Acquire));
        let still_present = WAKE_TARGETS.with(|targets| targets.borrow().contains_key(&token));
        assert!(!still_present);
    }
}
