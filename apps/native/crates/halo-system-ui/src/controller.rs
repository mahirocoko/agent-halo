use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

thread_local! {
    static WAKE_TIMERS: RefCell<Vec<Weak<Inner>>> = const { RefCell::new(Vec::new()) };
}

static JOB_WAKE_PENDING: AtomicBool = AtomicBool::new(false);

fn schedule_job_wake() {
    if JOB_WAKE_PENDING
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
    extern "C" fn wake(_context: *mut c_void) {
        JOB_WAKE_PENDING.store(false, Ordering::Release);
        let targets: Vec<Rc<Inner>> = WAKE_TIMERS.with(|list| {
            let mut list = list.borrow_mut();
            let mut alive = Vec::with_capacity(list.len());
            list.retain(|weak| {
                if let Some(rc) = weak.upgrade() {
                    alive.push(rc);
                    true
                } else {
                    false
                }
            });
            alive
        });
        for controller in targets {
            controller.tick();
        }
    }
    // SAFETY: `_dispatch_main_q` is libSystem's static main queue; `wake` uses no owned pointer.
    unsafe {
        dispatch_async_f(&raw const _dispatch_main_q, std::ptr::null_mut(), wake);
    }
}

use halo_system::local_services::{
    LocalService, LocalServiceControlMode, LocalServiceControlRequest, LocalServiceControlResult,
    LocalServiceControlStatus, LocalServiceHttpSnapshot, LocalServiceKind, LocalServiceOwnerTarget,
    LocalServicesSnapshot, LocalServicesStatus,
};
use halo_system::runtime_usage::{RuntimeUsageSnapshot, RuntimeUsageStatus};
use halo_system::usage::UsageSnapshot;
use objc2::rc::Retained;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{NSAccessibility, NSScrollView, NSView};
use objc2_foundation::{NSDate, NSObject, NSPoint, NSRect, NSSize, NSTimer};

use crate::backend::{NativeBackend, SystemBackend};
use crate::model::{
    HostGroup, Panel, PanelPreferences, ProcessKey, SessionTarget, USAGE_PROVIDERS, UsageCard,
    group_targets, provider_index, usage_diagnostic,
};
use crate::native::{Canvas, panel_controls, scroll_to};
use crate::{monitor, usage_view};

const SAMPLE_INTERVAL: Duration = Duration::from_secs(5);
const FORCE_WINDOW: Duration = Duration::from_secs(15);
const AI_STATS_CACHE_TTL: Duration = Duration::from_secs(5 * 60);
const RUNTIME_LIMIT: usize = 64;
const START_TOLERANCE_MS: u64 = 2_000;
const BACKGROUND_FAILED: &str = "Background worker unavailable";

/// Events are delivered synchronously on the AppKit main thread.
#[derive(Debug, Clone)]
pub enum PanelEvent {
    PreferencesChanged(PanelPreferences),
    /// Suitable for host-managed last-good storage. Degraded responses never emit this.
    UsageUpdated(UsageSnapshot),
}

/// Owns stable main-thread NSViews, their state and associated worker jobs.
pub struct SystemPanels {
    inner: Rc<Inner>,
    timer: Retained<NSTimer>,
}

define_class!(
    // NSTimer invokes this target on the same AppKit run loop on which it is installed.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "AgentHaloSystemTimerTarget"]
    #[ivars = Weak<Inner>]
    struct TimerTarget;

    impl TimerTarget {
        #[unsafe(method(tick:))]
        fn fire(&self, timer: &NSTimer) {
            if let Some(controller) = self.ivars().upgrade() {
                controller.tick();
                let (date, tolerance) = controller.next_tick_schedule();
                timer.setFireDate(&date);
                timer.setTolerance(tolerance);
            }
        }
    }
);

impl SystemPanels {
    pub fn new(
        mtm: MainThreadMarker,
        bridge_port: u16,
        preferences: PanelPreferences,
        event: impl Fn(PanelEvent) + 'static,
    ) -> Self {
        let controller = Self::with_backend(
            mtm,
            Arc::new(NativeBackend::new(bridge_port)),
            preferences,
            event,
        );
        controller.set_usage_polling(true);
        controller
    }

    pub fn with_backend(
        mtm: MainThreadMarker,
        backend: Arc<dyn SystemBackend>,
        mut preferences: PanelPreferences,
        event: impl Fn(PanelEvent) + 'static,
    ) -> Self {
        preferences.normalize();
        let inner = Rc::new(Inner {
            backend,
            event: Box::new(event),
            roots: std::array::from_fn(|_| Canvas::shell_root(mtm)),
            render_state: std::array::from_fn(|_| RefCell::new(RenderState::default())),
            data: RefCell::new(State {
                preferences,
                ..State::default()
            }),
            active: Cell::new(None),
            usage_polling: Cell::new(false),
        });
        let weak = Rc::downgrade(&inner);
        inner.root(Panel::Services).on_cancel(move || {
            let Some(inner) = weak.upgrade() else {
                return false;
            };
            inner.cancel_active_confirmation()
        });
        let target = TimerTarget::alloc(mtm).set_ivars(Rc::downgrade(&inner));
        // SAFETY: NSObject's initializer and a retained, main-thread target with matching selector.
        let target: Retained<TimerTarget> = unsafe { msg_send![super(target), init] };
        let timer = unsafe {
            NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(
                0.25,
                &target,
                sel!(tick:),
                None,
                true,
            )
        };
        timer.setTolerance(0.05);
        WAKE_TIMERS.with(|list| list.borrow_mut().push(Rc::downgrade(&inner)));
        Self { inner, timer }
    }

    pub fn view(&self, panel: Panel) -> &NSView {
        self.inner.root(panel)
    }

    /// Apply the frame in the mounted view's parent's coordinate system.
    pub fn layout(&self, panel: Panel, frame: NSRect) {
        let root = self.inner.root(panel);
        let resize = self.inner.render_state[panel.index()].borrow().size != frame.size;
        root.setFrame(frame);
        if resize || root.subviews().is_empty() {
            self.inner.render(panel);
        }
    }

    /// Select which mounted board polls automatically. Pass None when the shell closes.
    pub fn set_active(&self, panel: Option<Panel>) {
        let previous = self.inner.active.replace(panel);
        if previous == panel {
            return;
        }
        if previous == Some(Panel::Services) {
            let mut state = self.inner.data.borrow_mut();
            state.confirmation = None;
            state.force = None;
        }
        self.timer
            .setFireDate(&NSDate::dateWithTimeIntervalSinceNow(0.1));
        if let Some(panel) = panel {
            self.inner.start(panel, false);
            self.inner.render(panel);
        }
    }

    /// Control automatic Usage refresh while a different board is visible or the shell is closed.
    /// The production constructor enables this to keep the established Cursor cadence.
    pub fn set_usage_polling(&self, enabled: bool) {
        if self.inner.usage_polling.replace(enabled) != enabled {
            self.timer
                .setFireDate(&NSDate::dateWithTimeIntervalSinceNow(0.1));
        }
    }

    pub fn refresh(&self, panel: Panel) {
        if panel != Panel::Usage && self.inner.active.get() != Some(panel) {
            return;
        }
        self.inner.start(panel, true);
        self.timer
            .setFireDate(&NSDate::dateWithTimeIntervalSinceNow(0.1));
        self.inner.render(panel);
    }

    /// Replace the complete set of trusted targets. An empty set is valid once known.
    pub fn set_session_targets(&self, targets: Vec<SessionTarget>) {
        self.inner.set_targets(Some(targets));
    }

    /// Mark the target population unknown and invalidate pending Services controls.
    pub fn clear_session_targets(&self) {
        self.inner.set_targets(None);
    }

    pub fn focus_is_in_active_panel(&self) -> bool {
        let Some(panel) = self.inner.active.get() else {
            return false;
        };
        focused_view(self.inner.root(panel)).is_some()
    }

    /// Enter the active panel at the first control, or the last for reverse traversal.
    pub fn focus_active_panel(&self, reverse: bool) -> bool {
        let Some(panel) = self.inner.active.get() else {
            return false;
        };
        let root = self.inner.root(panel);
        let controls = panel_controls(root);
        let view = if reverse {
            controls.last()
        } else {
            controls.first()
        };
        view.is_some_and(|view| focus_control(root, view))
    }

    /// Move within the active panel. A false result leaves navigation to the shell.
    pub fn advance_panel_focus(&self, reverse: bool) -> bool {
        let Some(panel) = self.inner.active.get() else {
            return false;
        };
        let root = self.inner.root(panel);
        let Some(current) = focused_view(root) else {
            return false;
        };
        let controls = panel_controls(root);
        let Some(index) = controls.iter().position(|view| *view == current) else {
            return false;
        };
        let next = if reverse {
            index.checked_sub(1)
        } else {
            index.checked_add(1)
        };
        next.and_then(|index| controls.get(index))
            .is_some_and(|view| focus_control(root, view))
    }

    /// Consume Escape when the active Services board is showing a confirmation.
    pub fn cancel_active_confirmation(&self) -> bool {
        self.inner.cancel_active_confirmation()
    }

    /// Restore one last-good provider snapshot from the host's cache.
    pub fn seed_usage_cache(&self, json: &str) -> Result<(), String> {
        self.seed_usage(crate::cache::decode_usage_cache(json)?);
        Ok(())
    }

    pub fn preferences(&self) -> PanelPreferences {
        self.inner.data.borrow().preferences.clone()
    }

    /// Apply host-owned state without emitting a change event.
    pub fn apply_preferences(&self, mut preferences: PanelPreferences) {
        preferences.normalize();
        if preferences == self.preferences() {
            return;
        }
        {
            let mut state = self.inner.data.borrow_mut();
            if preferences.usage.refresh != state.preferences.usage.refresh {
                state.next_due[Panel::Usage.index()] = None;
            }
            state.preferences = preferences;
        }
        for panel in Panel::ALL {
            self.inner.render(panel);
        }
    }

    /// Supply an optional last-good snapshot from the host's cache at startup.
    /// Seeded data is always dated and stale until a successful fresh read.
    pub fn seed_usage(&self, snapshot: UsageSnapshot) {
        let mut state = self.inner.data.borrow_mut();
        let card = &mut state.usage[provider_index(snapshot.provider_id)];
        if card.snapshot.is_some() || usage_diagnostic(&snapshot).is_some() {
            return;
        }
        card.snapshot = Some(snapshot);
        card.stale = true;
        drop(state);
        self.inner.render(Panel::Usage);
    }
}

impl Drop for SystemPanels {
    fn drop(&mut self) {
        self.timer.invalidate();
    }
}

struct Job<T>(mpsc::Receiver<T>);

impl<T: Send + 'static> Job<T> {
    fn spawn(task: impl FnOnce() -> T + Send + 'static) -> Self {
        let (send, receive) = mpsc::sync_channel(1);
        // A failed spawn or worker panic closes the channel and surfaces as unavailable.
        let _ = thread::Builder::new()
            .name("halo-system-panel".into())
            .spawn(move || {
                let output = task();
                let _ = send.send(output);
                schedule_job_wake();
            });
        Self(receive)
    }
}

fn take<T>(job: &mut Option<Job<T>>) -> Option<Result<T, &'static str>> {
    let result = match job.as_ref()?.0.try_recv() {
        Ok(value) => Ok(value),
        Err(mpsc::TryRecvError::Disconnected) => Err(BACKGROUND_FAILED),
        Err(mpsc::TryRecvError::Empty) => return None,
    };
    *job = None;
    Some(result)
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct ListenerKey {
    pid: i32,
    start: Option<u64>,
    bind: String,
    port: u16,
}

impl ListenerKey {
    pub(crate) fn new(service: &LocalService) -> Self {
        Self {
            pid: service.process_id,
            start: service.process_start_time_ms,
            bind: service.bind_address.clone(),
            port: service.port,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum UsageViewMode {
    #[default]
    Quota,
    Receipt,
}

fn stats_range_index(range: halo_system::ai_stats::StatsRange) -> usize {
    match range {
        halo_system::ai_stats::StatsRange::Today => 0,
        halo_system::ai_stats::StatsRange::Week => 1,
        halo_system::ai_stats::StatsRange::AllTime => 2,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Control {
    Stop,
    Force,
}

#[derive(Default)]
pub(crate) struct State {
    pub(crate) preferences: PanelPreferences,
    pub(crate) groups: Vec<HostGroup>,
    pub(crate) runtime: HashMap<ProcessKey, RuntimeUsageSnapshot>,
    pub(crate) ended: HashSet<ProcessKey>,
    pub(crate) hidden: HashSet<ProcessKey>,
    pub(crate) runtime_error: Option<String>,
    runtime_job: Option<Job<Vec<(ProcessKey, RuntimeUsageSnapshot)>>>,
    pub(crate) services: Vec<LocalService>,
    pub(crate) service_error: Option<String>,
    pub(crate) http_error: Option<String>,
    pub(crate) notice: Option<String>,
    pub(crate) service_link_error: Option<String>,
    pub(crate) expanded: Option<ListenerKey>,
    pub(crate) confirmation: Option<(ListenerKey, Control)>,
    pub(crate) force: Option<(ListenerKey, Instant)>,
    inventory: Option<Job<LocalServicesSnapshot>>,
    http: Option<Job<LocalServiceHttpSnapshot>>,
    control: Option<Job<LocalServiceControlResult>>,
    open: Option<(Panel, Job<Result<(), String>>)>,
    controlling: Option<(ListenerKey, Control)>,
    pub(crate) usage: [UsageCard; 4],
    usage_jobs: [Option<Job<Result<UsageSnapshot, String>>>; 4],
    pub(crate) usage_settings_open: bool,
    pub(crate) usage_detail_slot: Option<usize>,
    pub(crate) usage_view_mode: UsageViewMode,
    pub(crate) stats_range: halo_system::ai_stats::StatsRange,
    pub(crate) ai_stats: Option<halo_system::ai_stats::LocalAiStats>,
    pub(crate) ai_stats_fetched_at: Option<Instant>,
    ai_stats_cache: [Option<(halo_system::ai_stats::LocalAiStats, Instant)>; 3],
    ai_stats_job: Option<Job<halo_system::ai_stats::LocalAiStats>>,
    pub(crate) usage_daily_open: [bool; 4],
    pub(crate) usage_notice: Option<String>,
    next_due: [Option<Instant>; 3],
    trusted_targets_known: bool,
    owner_generation: u64,
    inventory_generation: Option<u64>,
    sampled_generation: Option<u64>,
    inventory_sampled_ms: u64,
    control_fresh_until: Option<Instant>,
    usage_clock: Option<Instant>,
}

impl State {
    pub(crate) fn runtime_loading(&self) -> bool {
        self.runtime_job.is_some()
    }
    pub(crate) fn ai_stats_loading(&self) -> bool {
        self.ai_stats_job.is_some()
    }
    pub(crate) fn services_loading(&self) -> bool {
        self.inventory.is_some() || self.http.is_some()
    }
    pub(crate) fn service_url<'a>(&self, service: &'a LocalService) -> Option<&'a str> {
        service.url.as_deref().filter(|_| {
            service.kind == LocalServiceKind::Http
                && self.inventory.is_none()
                && self.sampled_generation == Some(self.owner_generation)
        })
    }

    pub(crate) fn service_busy(&self) -> bool {
        self.control.is_some()
    }
    pub(crate) fn session_targets_known(&self) -> bool {
        self.trusted_targets_known
    }

    pub(crate) fn controls_ready(&self) -> bool {
        self.trusted_targets_known
            && self.inventory.is_none()
            && !self.service_busy()
            && self.sampled_generation == Some(self.owner_generation)
            && self
                .control_fresh_until
                .is_some_and(|until| Instant::now() < until)
    }
}

#[derive(Default)]
struct RenderState {
    size: NSSize,
    scrolls: HashMap<&'static str, Retained<NSScrollView>>,
    offsets: HashMap<&'static str, NSPoint>,
}

pub(crate) struct Inner {
    backend: Arc<dyn SystemBackend>,
    event: Box<dyn Fn(PanelEvent)>,
    roots: [Retained<Canvas>; 3],
    render_state: [RefCell<RenderState>; 3],
    pub(crate) data: RefCell<State>,
    active: Cell<Option<Panel>>,
    usage_polling: Cell<bool>,
}

fn due(deadline: Option<Instant>, now: Instant) -> bool {
    deadline.is_none_or(|deadline| now >= deadline)
}

impl Inner {
    fn root(&self, panel: Panel) -> &Canvas {
        &self.roots[panel.index()]
    }

    pub(crate) fn root_view(&self, panel: Panel) -> &NSView {
        &self.roots[panel.index()]
    }

    pub(crate) fn action<A: Clone + 'static>(
        self: &Rc<Self>,
        action: impl Fn(&Rc<Self>, A) + 'static,
        arg: A,
    ) -> impl Fn() + 'static {
        let weak = Rc::downgrade(self);
        move || {
            if let Some(inner) = weak.upgrade() {
                action(&inner, arg.clone());
            }
        }
    }

    pub(crate) fn remember_scroll(
        &self,
        panel: Panel,
        key: &'static str,
        scroll: Retained<NSScrollView>,
    ) {
        let mut state = self.render_state[panel.index()].borrow_mut();
        if let Some(&offset) = state.offsets.get(key) {
            scroll_to(&scroll, offset);
        }
        state.scrolls.insert(key, scroll);
    }

    pub(crate) fn render(self: &Rc<Self>, panel: Panel) {
        let root = self.root(panel);
        let size = root.bounds().size;
        self.render_state[panel.index()].borrow_mut().size = size;
        if size.width < 80.0 || size.height < 24.0 {
            for subview in root.subviews().iter() {
                subview.setHidden(true);
            }
            return;
        }
        let focus = root
            .window()
            .and_then(|window| window.firstResponder())
            .and_then(|responder| responder.downcast::<NSView>().ok())
            .filter(|view| view.isDescendantOf(root))
            .and_then(|view| view.accessibilityIdentifier());
        {
            let mut state = self.render_state[panel.index()].borrow_mut();
            let old = std::mem::take(&mut state.scrolls);
            for (key, scroll) in old {
                state
                    .offsets
                    .insert(key, scroll.documentVisibleRect().origin);
            }
        }
        for subview in root.subviews().iter() {
            subview.removeFromSuperview();
        }
        let state = self.data.borrow();
        match panel {
            Panel::Runtime => monitor::render_runtime(self, root, &state),
            Panel::Services => monitor::render_services(self, root, &state),
            Panel::Usage => usage_view::render(self, root, &state),
        }
        drop(state);
        if let (Some(id), Some(window)) = (focus, root.window())
            && let Some(view) = find_control(root, &id)
        {
            window.makeFirstResponder(Some(&view));
        }
    }

    fn set_targets(self: &Rc<Self>, targets: Option<Vec<SessionTarget>>) {
        let trusted_targets_known = targets.is_some();
        let new = group_targets(targets.unwrap_or_default());
        let mut state = self.data.borrow_mut();
        let monitor_changed = !new
            .iter()
            .map(runtime_identity_for_view)
            .eq(state.groups.iter().map(runtime_identity_for_view));
        let owners_changed = state.trusted_targets_known != trusted_targets_known
            || owner_fingerprints(&new) != owner_fingerprints(&state.groups);
        state.trusted_targets_known = trusted_targets_known;
        let keys: HashSet<_> = new.iter().map(|group| group.key.clone()).collect();
        state.ended.retain(|key| keys.contains(key));
        state.hidden.retain(|key| keys.contains(key));
        state.runtime.retain(|key, _| keys.contains(key));
        state.groups = new;
        if owners_changed {
            state.owner_generation = state.owner_generation.wrapping_add(1);
            state.confirmation = None;
            state.force = None;
            state.next_due[Panel::Services.index()] = None;
        }
        drop(state);
        if monitor_changed && self.active.get() == Some(Panel::Runtime) {
            self.render(Panel::Runtime);
        }
        if owners_changed && self.active.get() == Some(Panel::Services) {
            self.render(Panel::Services);
        }
    }

    pub(crate) fn start(&self, panel: Panel, manual: bool) {
        let mut state = self.data.borrow_mut();
        let now = Instant::now();
        let index = panel.index();
        if !manual && !due(state.next_due[index], now) {
            return;
        }
        match panel {
            Panel::Runtime if state.runtime_job.is_none() => {
                if manual {
                    state.hidden.clear();
                }
                let targets: Vec<_> = state
                    .groups
                    .iter()
                    .filter(|group| !state.ended.contains(&group.key))
                    .filter_map(|group| Some((group.key.clone(), group.runtime.clone()?)))
                    .take(RUNTIME_LIMIT)
                    .collect();
                state.next_due[index] = Some(now + SAMPLE_INTERVAL);
                if targets.is_empty() {
                    state.runtime.clear();
                    state.runtime_error = None;
                    return;
                }
                let backend = self.backend.clone();
                state.runtime_job = Some(Job::spawn(move || {
                    let by_target: HashMap<_, _> = targets
                        .iter()
                        .map(|(key, target)| {
                            (
                                (target.process_id, target.conversation_id.clone()),
                                key.clone(),
                            )
                        })
                        .collect();
                    let samples =
                        backend.runtime(targets.into_iter().map(|(_, target)| target).collect());
                    samples
                        .into_iter()
                        .filter_map(|sample| {
                            by_target
                                .get(&(sample.process_id, sample.conversation_id.clone()))
                                .map(|key| (key.clone(), sample))
                        })
                        .collect()
                }));
            }
            Panel::Services
                if state.inventory.is_none()
                    && state.http.is_none()
                    && !state.service_busy()
                    && state.confirmation.is_none() =>
            {
                let owners = state
                    .groups
                    .iter()
                    .map(|group| LocalServiceOwnerTarget {
                        source_kind: group.common_host.map(|host| host.wire_kind().into()),
                        related_conversation_count: Some(group.count),
                        conversation_id: group.primary.conversation_id.clone(),
                        process_id: group.key.0,
                        expected_start_time_ms: group.key.1,
                        project: group.primary.project.clone(),
                        herdr_pane_id: None,
                    })
                    .collect();
                let backend = self.backend.clone();
                state.inventory_generation = Some(state.owner_generation);
                state.inventory = Some(Job::spawn(move || backend.services(owners)));
                state.next_due[index] = Some(now + SAMPLE_INTERVAL);
            }
            Panel::Usage => {
                for (slot, provider) in USAGE_PROVIDERS.into_iter().enumerate() {
                    if state.usage_jobs[slot].is_some() {
                        continue;
                    }
                    let backend = self.backend.clone();
                    state.usage[slot].loading = true;
                    state.usage_jobs[slot] = Some(Job::spawn(move || backend.usage(provider)));
                }
                state.next_due[index] = Some(now + state.preferences.usage.refresh.interval());
            }
            _ => {}
        }
    }

    fn next_tick_schedule(&self) -> (Retained<NSDate>, f64) {
        let state = self.data.borrow();
        let pending = state.runtime_job.is_some()
            || state.services_loading()
            || state.service_busy()
            || state.open.is_some()
            || state.ai_stats_job.is_some()
            || state.usage.iter().any(|card| card.loading);
        if pending {
            (NSDate::dateWithTimeIntervalSinceNow(0.5), 0.1)
        } else if self.active.get().is_some() {
            (NSDate::dateWithTimeIntervalSinceNow(1.0), 0.25)
        } else if self.usage_polling.get() {
            let remaining = state.next_due[Panel::Usage.index()].map_or(0.5, |deadline| {
                deadline
                    .saturating_duration_since(Instant::now())
                    .as_secs_f64()
            });
            (
                NSDate::dateWithTimeIntervalSinceNow(remaining.max(0.5)),
                5.0,
            )
        } else {
            (NSDate::distantFuture(), 0.0)
        }
    }

    fn tick(self: &Rc<Self>) {
        let now = Instant::now();
        let mut redraw = [false; 3];
        let mut events = Vec::new();
        let mut state = self.data.borrow_mut();
        if let Some(result) = take(&mut state.runtime_job) {
            redraw[0] = true;
            match result {
                Ok(samples) => {
                    state.runtime_error = None;
                    // A missing row in the response must not retain earlier readings.
                    state.runtime.clear();
                    let keys: HashSet<_> =
                        state.groups.iter().map(|group| group.key.clone()).collect();
                    for (key, sample) in samples {
                        if !keys.contains(&key) {
                            continue;
                        }
                        if matches!(
                            sample.status,
                            RuntimeUsageStatus::Missing | RuntimeUsageStatus::PidReused
                        ) {
                            state.ended.insert(key);
                        } else if sample.status != RuntimeUsageStatus::Ok
                            || sample
                                .process_start_time_ms
                                .is_some_and(|start| start.abs_diff(key.1) <= START_TOLERANCE_MS)
                        {
                            state.runtime.insert(key, sample);
                        }
                    }
                }
                Err(error) => {
                    state.runtime.clear();
                    state.runtime_error = Some(error.into());
                }
            }
        }

        if let Some(result) = take(&mut state.inventory) {
            redraw[1] = true;
            let generation = state.inventory_generation.take();
            if generation == Some(state.owner_generation) {
                self.inventory_finished(&mut state, result, now);
            }
        }
        if let Some(result) = take(&mut state.http) {
            redraw[1] = true;
            match result {
                Ok(result)
                    if state.sampled_generation == Some(state.owner_generation)
                        && result.sampled_at_ms >= state.inventory_sampled_ms =>
                {
                    if result.status == LocalServicesStatus::Ok {
                        state.http_error = result.error;
                        for item in result.evidence {
                            if let Some(service) = state.services.iter_mut().find(|service| {
                                service.process_id == item.process_id
                                    && service.bind_address == item.bind_address
                                    && service.port == item.port
                            }) {
                                service.kind = item.kind;
                                service.web_frontend = item.web_frontend;
                                service.http_title = item.http_title;
                                service.url = item.url;
                            }
                        }
                    } else {
                        state.http_error = Some(
                            result
                                .error
                                .unwrap_or_else(|| "HTTP evidence unavailable".into()),
                        );
                    }
                }
                Err(error) => state.http_error = Some(error.into()),
                _ => {}
            }
        }
        if let Some(result) = take(&mut state.control) {
            redraw[1] = true;
            self.control_finished(&mut state, result, now);
        }

        if let Some((panel, job)) = state.open.take() {
            let mut job = Some(job);
            if let Some(result) = take(&mut job) {
                let message = result
                    .and_then(|opened| opened.map_err(|_| "Could not open link"))
                    .err();
                match panel {
                    Panel::Services => state.service_link_error = message.map(str::to_owned),
                    Panel::Usage => state.usage_notice = message.map(str::to_owned),
                    Panel::Runtime => {}
                }
                redraw[panel.index()] = true;
            } else if let Some(job) = job {
                state.open = Some((panel, job));
            }
        }

        if state.force.as_ref().is_some_and(|(_, until)| now >= *until) {
            state.force = None;
            if state
                .confirmation
                .as_ref()
                .is_some_and(|(_, mode)| *mode == Control::Force)
            {
                state.confirmation = None;
            }
            redraw[1] = true;
        }
        if state.control_fresh_until.is_some_and(|until| now >= until) {
            state.control_fresh_until = None;
            state.confirmation = None;
            redraw[1] = true;
        }

        if let Some(result) = take(&mut state.ai_stats_job) {
            redraw[Panel::Usage.index()] = true;
            if let Ok(stats) = result {
                let idx = stats_range_index(stats.range);
                state.ai_stats_cache[idx] = Some((stats.clone(), now));
                if stats.range == state.stats_range {
                    state.ai_stats = Some(stats);
                    state.ai_stats_fetched_at = Some(now);
                }
            }
        }
        for (slot, provider) in USAGE_PROVIDERS.into_iter().enumerate() {
            if let Some(result) = take(&mut state.usage_jobs[slot]) {
                redraw[2] = true;
                let result = result.map_err(str::to_owned).and_then(|usage| usage);
                if let Some(snapshot) = state.usage[slot].receive(provider, result) {
                    events.push(PanelEvent::UsageUpdated(snapshot));
                }
            }
        }
        if self.active.get() == Some(Panel::Usage) && due(state.usage_clock, now) {
            redraw[2] = true;
            state.usage_clock = Some(now + Duration::from_secs(60));
        }

        let active = self.active.get();
        let due_panels = Panel::ALL.map(|panel| {
            (active == Some(panel) || (panel == Panel::Usage && self.usage_polling.get()))
                && due(state.next_due[panel.index()], now)
        });
        let previous_deadlines = state.next_due;
        drop(state);
        for panel in Panel::ALL {
            if due_panels[panel.index()] {
                self.start(panel, false);
                redraw[panel.index()] |=
                    previous_deadlines[panel.index()] != self.data.borrow().next_due[panel.index()];
            }
        }
        for panel in Panel::ALL {
            if redraw[panel.index()] {
                self.render(panel);
            }
        }
        for event in events {
            (self.event)(event);
        }
    }

    fn inventory_finished(
        &self,
        state: &mut State,
        result: Result<LocalServicesSnapshot, &str>,
        now: Instant,
    ) {
        state.http_error = None;
        let result = result.map_err(str::to_owned).and_then(|snapshot| {
            if snapshot.status == LocalServicesStatus::Ok {
                Ok(snapshot)
            } else {
                Err(snapshot
                    .error
                    .unwrap_or_else(|| "Listener discovery unavailable".into()))
            }
        });
        let snapshot = match result {
            Ok(snapshot) => snapshot,
            Err(error) => {
                state.service_error = Some(error);
                state.sampled_generation = None;
                for service in &mut state.services {
                    service.kind = LocalServiceKind::Tcp;
                    service.web_frontend = false;
                    service.http_title = None;
                    service.url = None;
                }
                return;
            }
        };
        state.service_error = snapshot.error;
        state.inventory_sampled_ms = snapshot.sampled_at_ms;
        state.sampled_generation = Some(state.owner_generation);
        state.control_fresh_until = Some(now + FORCE_WINDOW);
        // HTTP classification belongs to this inventory only. The second pass
        // enriches rows with evidence returned for the current listener.
        state.services = snapshot.services;
        if let Some(expanded) = &state.expanded
            && !state
                .services
                .iter()
                .any(|service| ListenerKey::new(service) == *expanded)
        {
            state.expanded = None;
        }
        if let Some((force, _)) = &state.force
            && !state
                .services
                .iter()
                .any(|service| service.control_available && ListenerKey::new(service) == *force)
        {
            state.force = None;
        }
        if !state.services.is_empty() && self.active.get() == Some(Panel::Services) {
            let backend = self.backend.clone();
            state.http = Some(Job::spawn(move || backend.http_evidence()));
        }
    }

    fn control_finished(
        &self,
        state: &mut State,
        result: Result<LocalServiceControlResult, &str>,
        now: Instant,
    ) {
        let Some((key, mode)) = state.controlling.take() else {
            return;
        };
        state.force = None;
        state.next_due[Panel::Services.index()] = None;
        let result = match result {
            Ok(result)
                if (result.process_id, result.bind_address.as_str(), result.port)
                    == (key.pid, key.bind.as_str(), key.port) =>
            {
                result
            }
            _ => {
                state.notice = Some("Could not verify the process control result".into());
                return;
            }
        };
        use LocalServiceControlStatus::*;
        state.notice = Some(match result.status {
            Stopped | Killed | AlreadyStopped | ListenerStopped => {
                state.services.retain(|service| {
                    let same_process =
                        service.process_id == key.pid && service.process_start_time_ms == key.start;
                    let same_listener = ListenerKey::new(service) == key;
                    if result.status == ListenerStopped {
                        !same_listener
                    } else {
                        !same_process
                    }
                });
                if state.expanded.as_ref() == Some(&key) {
                    state.expanded = None;
                }
                match result.status {
                    Killed => "Process force killed",
                    AlreadyStopped => "Process already stopped",
                    ListenerStopped => "Listener stopped",
                    _ => "Process stopped",
                }
                .into()
            }
            StillRunning
                if mode == Control::Stop
                    && result.still_listening
                    && self.active.get() == Some(Panel::Services)
                    && state.sampled_generation == Some(state.owner_generation) =>
            {
                state.force = Some((key, now + FORCE_WINDOW));
                "Process did not stop.".into()
            }
            _ => result.error.unwrap_or_else(|| {
                match result.status {
                    IdentityChanged => "Process identity changed",
                    NotAllowed => "Process control is no longer available",
                    PermissionDenied => "Permission denied",
                    RevalidationUnavailable => "Could not revalidate this listener",
                    StillRunning => "Process is still running",
                    _ => "Could not control this process",
                }
                .into()
            }),
        });
    }

    pub(crate) fn toggle_listener(self: &Rc<Self>, key: ListenerKey) {
        let mut state = self.data.borrow_mut();
        if state.service_busy() {
            return;
        }
        state.expanded = (state.expanded.as_ref() != Some(&key)).then_some(key);
        state.confirmation = None;
        drop(state);
        self.render(Panel::Services);
    }

    fn eligible(&self, state: &State, key: &ListenerKey, mode: Control) -> bool {
        self.active.get() == Some(Panel::Services)
            && state.expanded.as_ref() == Some(key)
            && state.controls_ready()
            && key.pid > 1
            && key.port > 0
            && key.start.is_some_and(|start| start > 0)
            && state
                .services
                .iter()
                .any(|service| service.control_available && ListenerKey::new(service) == *key)
            && (mode == Control::Stop
                || state
                    .force
                    .as_ref()
                    .is_some_and(|(armed, until)| armed == key && Instant::now() < *until))
    }

    pub(crate) fn request_confirmation(self: &Rc<Self>, (key, mode): (ListenerKey, Control)) {
        let mut state = self.data.borrow_mut();
        if !self.eligible(&state, &key, mode) {
            return;
        }
        state.confirmation = Some((key, mode));
        drop(state);
        self.render(Panel::Services);
        let root = self.root(Panel::Services);
        if let (Some(cancel), Some(window)) = (
            find_control(root, objc2_foundation::ns_string!("Cancel")),
            root.window(),
        ) {
            cancel.scrollRectToVisible(cancel.bounds());
            window.makeFirstResponder(Some(&cancel));
        }
    }

    fn cancel_active_confirmation(self: &Rc<Self>) -> bool {
        if self.active.get() != Some(Panel::Services) || self.data.borrow().confirmation.is_none() {
            return false;
        }
        self.cancel_confirmation(());
        true
    }

    pub(crate) fn cancel_confirmation(self: &Rc<Self>, _: ()) {
        let Some((_, mode)) = self.data.borrow_mut().confirmation.take() else {
            return;
        };
        self.render(Panel::Services);
        let root = self.root(Panel::Services);
        let id = if mode == Control::Stop {
            objc2_foundation::ns_string!("Stop process…")
        } else {
            objc2_foundation::ns_string!("Force kill…")
        };
        if let Some(view) = find_control(root, id) {
            focus_control(root, &view);
        }
    }

    pub(crate) fn confirm(self: &Rc<Self>, (key, mode): (ListenerKey, Control)) {
        let mut state = self.data.borrow_mut();
        if state.confirmation.as_ref() != Some(&(key.clone(), mode)) {
            return;
        }
        state.confirmation = None;
        if let Some(start) = key.start.filter(|_| self.eligible(&state, &key, mode)) {
            let request = LocalServiceControlRequest {
                process_id: key.pid,
                process_start_time_ms: start,
                bind_address: key.bind.clone(),
                port: key.port,
                mode: if mode == Control::Stop {
                    LocalServiceControlMode::Stop
                } else {
                    LocalServiceControlMode::ForceKill
                },
            };
            let control = self.backend.clone().prepare_control(request);
            state.control = Some(Job::spawn(control));
            state.controlling = Some((key, mode));
            state.notice = Some(
                if mode == Control::Stop {
                    "Stopping process…"
                } else {
                    "Force killing process…"
                }
                .into(),
            );
        } else {
            state.notice =
                Some("Refresh Services and confirm the current listener identity".into());
        }
        drop(state);
        self.render(Panel::Services);
    }

    pub(crate) fn open_listener(self: &Rc<Self>, key: ListenerKey) {
        let url = {
            let state = self.data.borrow();
            if self.active.get() != Some(Panel::Services) {
                return;
            }
            state
                .services
                .iter()
                .find(|service| ListenerKey::new(service) == key)
                .and_then(|service| state.service_url(service))
                .map(str::to_owned)
        };
        if let Some(url) = url {
            self.open_link((Panel::Services, url));
        }
    }

    pub(crate) fn open_link(self: &Rc<Self>, (panel, url): (Panel, String)) {
        let mut state = self.data.borrow_mut();
        if state.open.is_some() || self.active.get() != Some(panel) {
            return;
        }
        if !(url.starts_with("https://") || url.starts_with("http://")) {
            return;
        }
        let backend = self.backend.clone();
        state.open = Some((panel, Job::spawn(move || backend.open(&url))));
    }

    pub(crate) fn request_ai_stats(
        self: &Rc<Self>,
        range: halo_system::ai_stats::StatsRange,
        force: bool,
    ) {
        let mut state = self.data.borrow_mut();
        let range_changed = state.stats_range != range;
        state.stats_range = range;
        let idx = stats_range_index(range);
        if !force
            && let Some((cached, fetched_at)) = state.ai_stats_cache[idx].clone()
            && fetched_at.elapsed() < AI_STATS_CACHE_TTL
        {
            state.ai_stats = Some(cached);
            state.ai_stats_fetched_at = Some(fetched_at);
            return;
        }
        if range_changed {
            state.ai_stats = state.ai_stats_cache[idx]
                .as_ref()
                .map(|(cached, _)| cached.clone());
            state.ai_stats_fetched_at = state.ai_stats_cache[idx].as_ref().map(|(_, at)| *at);
        }
        if !force && !range_changed && state.ai_stats_job.is_some() {
            return;
        }
        let backend = self.backend.clone();
        state.ai_stats_job = Some(Job::spawn(move || backend.ai_stats(range)));
    }

    pub(crate) fn preferences_changed(
        self: &Rc<Self>,
        panel: Panel,
        edit: impl FnOnce(&mut PanelPreferences),
    ) {
        let mut state = self.data.borrow_mut();
        let before = state.preferences.clone();
        edit(&mut state.preferences);
        state.preferences.normalize();
        let settings = state.preferences.clone();
        if settings.usage.refresh != before.usage.refresh {
            state.next_due[Panel::Usage.index()] = None;
        }
        drop(state);
        if before != settings {
            self.render(panel);
            (self.event)(PanelEvent::PreferencesChanged(settings));
        }
    }
}

fn runtime_identity_for_view(
    group: &HostGroup,
) -> (
    &ProcessKey,
    usize,
    Option<crate::AgentHost>,
    &str,
    &str,
    bool,
    bool,
) {
    (
        &group.key,
        group.count,
        group.common_host,
        &group.primary.project,
        &group.primary.conversation_id,
        group.primary.quiet,
        group.runtime.is_some(),
    )
}

#[derive(PartialEq, Eq)]
struct OwnerFingerprint<'a> {
    process: &'a ProcessKey,
    count: usize,
    host: Option<crate::AgentHost>,
    exact_session: Option<(&'a str, &'a str)>,
}

fn owner_fingerprints(groups: &[HostGroup]) -> Vec<OwnerFingerprint<'_>> {
    let mut owners: Vec<_> = groups
        .iter()
        .map(|group| OwnerFingerprint {
            process: &group.key,
            count: group.count,
            host: group.common_host,
            exact_session: (group.count == 1).then_some((
                group.primary.conversation_id.as_str(),
                group.primary.project.as_str(),
            )),
        })
        .collect();
    owners.sort_by_key(|owner| (owner.process.0, owner.process.1));
    owners
}

fn find_control(root: &NSView, id: &objc2_foundation::NSString) -> Option<Retained<NSView>> {
    for view in root.subviews().iter() {
        if view.accessibilityIdentifier().as_deref() == Some(id) && view.acceptsFirstResponder() {
            return Some(view);
        }
        if let Some(view) = find_control(&view, id) {
            return Some(view);
        }
    }
    None
}

fn focused_view(root: &NSView) -> Option<Retained<NSView>> {
    root.window()?
        .firstResponder()?
        .downcast::<NSView>()
        .ok()
        .filter(|view| view.isDescendantOf(root))
}

fn focus_control(root: &NSView, view: &NSView) -> bool {
    let Some(window) = root.window() else {
        return false;
    };
    if window.makeFirstResponder(Some(view)) {
        view.scrollRectToVisible(view.bounds());
        true
    } else {
        false
    }
}
