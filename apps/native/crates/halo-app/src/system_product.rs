use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};

use halo_store::{Error, SettingKey, Snapshot, Store};
use halo_system_ui::{
    NativeBackend, PanelPreferences, QuotaMode, ResetMode, SessionTarget, SystemBackend,
    TimeFormat, UsageRefresh,
    local_services::{
        LocalService, LocalServiceControlRequest, LocalServiceControlResult,
        LocalServiceControlStatus, LocalServiceHttpSnapshot, LocalServiceKind,
        LocalServiceOwnerTarget, LocalServicesSnapshot, LocalServicesStatus,
    },
    runtime_usage::{RuntimeUsageSnapshot, RuntimeUsageTarget},
    usage::{UsageMetricLine, UsageProgressFormat, UsageProvider, UsageSnapshot},
};
use serde_json::{Value, json};

const PROVIDERS: [&str; 4] = ["codex", "agy", "claude", "cursor"];
const PROCESS_START_TOLERANCE_MS: u64 = 2_000;

pub(crate) fn read_focus_layout(snapshot: &Snapshot) -> Option<[f64; 3]> {
    snapshot
        .values
        .get(&SettingKey::FocusLayout)?
        .as_array()?
        .iter()
        .map(Value::as_f64)
        .collect::<Option<Vec<_>>>()?
        .try_into()
        .ok()
}

pub(crate) fn read_preferences(snapshot: &Snapshot) -> PanelPreferences {
    use SettingKey::*;
    let mut preferences = PanelPreferences::default();
    let sizes = |key| {
        snapshot
            .values
            .get(&key)
            .and_then(Value::as_array)
            .map(|values| values.iter().filter_map(Value::as_f64).collect::<Vec<_>>())
    };
    if let Some(widths) = sizes(RuntimeLayout).and_then(|widths| widths.try_into().ok()) {
        preferences.runtime_widths = widths;
    }
    if let Some(widths) = sizes(ServicesLayout).and_then(|widths| widths.try_into().ok()) {
        preferences.services_widths = widths;
    }
    if let Some(visible) = snapshot
        .values
        .get(&UsageVisibility)
        .and_then(Value::as_array)
    {
        preferences.usage_visible =
            PROVIDERS.map(|id| visible.iter().any(|value| value.as_str() == Some(id)));
    }
    if let Some(widths) = sizes(UsageLayout) {
        if widths.len() == 4 {
            preferences.usage_widths.copy_from_slice(&widths);
        } else if widths.len()
            == preferences
                .usage_visible
                .iter()
                .filter(|&&visible| visible)
                .count()
        {
            let visible_share = widths.len() as f64 / 4.0;
            for (weight, width) in preferences
                .usage_widths
                .iter_mut()
                .zip(preferences.usage_visible)
                .filter_map(|(weight, visible)| visible.then_some(weight))
                .zip(widths)
            {
                *weight = (width * visible_share).max(0.05);
            }
            let total: f64 = preferences.usage_widths.iter().sum();
            preferences
                .usage_widths
                .iter_mut()
                .for_each(|value| *value /= total);
        }
    }
    if let Some(usage) = snapshot.values.get(&UsageSettings) {
        preferences.usage.refresh = match usage["refreshMs"].as_f64() {
            Some(300_000.0) => UsageRefresh::FiveMinutes,
            Some(1_800_000.0) => UsageRefresh::ThirtyMinutes,
            Some(3_600_000.0) => UsageRefresh::OneHour,
            _ => UsageRefresh::FifteenMinutes,
        };
        preferences.usage.quota = if usage["usageMode"] == "used" {
            QuotaMode::Used
        } else {
            QuotaMode::Left
        };
        preferences.usage.reset = if usage["resetMode"] == "absolute" {
            ResetMode::Absolute
        } else {
            ResetMode::Relative
        };
        preferences.usage.time = match usage["timeFormat"].as_str() {
            Some("12h") => TimeFormat::TwelveHour,
            Some("24h") => TimeFormat::TwentyFourHour,
            _ => TimeFormat::Auto,
        };
    }
    preferences
}

fn changes(settings: &PanelPreferences) -> halo_store::Changes {
    use SettingKey::*;
    let visible: Vec<_> = PROVIDERS
        .into_iter()
        .zip(settings.usage_visible)
        .filter_map(|(id, visible)| visible.then_some(id))
        .collect();
    let quota = match settings.usage.quota {
        QuotaMode::Left => "left",
        QuotaMode::Used => "used",
    };
    let reset = match settings.usage.reset {
        ResetMode::Relative => "relative",
        ResetMode::Absolute => "absolute",
    };
    let time = match settings.usage.time {
        TimeFormat::Auto => "auto",
        TimeFormat::TwelveHour => "12h",
        TimeFormat::TwentyFourHour => "24h",
    };
    [
        (RuntimeLayout, Some(json!(settings.runtime_widths))),
        (ServicesLayout, Some(json!(settings.services_widths))),
        (UsageLayout, Some(json!(settings.usage_widths))),
        (UsageVisibility, Some(json!(visible))),
        (UsageSettings, Some(json!({"refreshMs": settings.usage.refresh.interval().as_millis(), "usageMode": quota, "resetMode": reset, "timeFormat": time}))),
    ].into()
}

#[derive(Default)]
struct Pending {
    preferences: Option<PanelPreferences>,
    focus_layout: Option<[f64; 3]>,
    battery: Option<halo_setup::BatteryPreference>,
    usage: [Option<UsageSnapshot>; 4],
    stop: bool,
}

/// One bounded coalescing slot. Drag events can replace pending state without a disk
/// operation on AppKit. The final committed edit is drained during shutdown.
pub(crate) struct PreferencesWriter {
    pending: Arc<(Mutex<Pending>, Condvar)>,
    worker: JoinHandle<()>,
}

impl PreferencesWriter {
    pub(crate) fn new(directory: PathBuf) -> Result<Self, String> {
        let pending = Arc::new((Mutex::new(Pending::default()), Condvar::new()));
        let owned = pending.clone();
        let worker = thread::Builder::new()
            .name("halo-panel-preferences".into())
            .spawn(move || {
                let Ok(store) = Store::open(&directory) else {
                    eprintln!("Agent Halo could not open panel preferences");
                    return;
                };
                loop {
                    let (lock, ready) = &*owned;
                    let Ok(state) = lock.lock() else { return };
                    let Ok(mut state) = ready.wait_while(state, |state| {
                        state.preferences.is_none()
                            && state.focus_layout.is_none()
                            && state.battery.is_none()
                            && state.usage.iter().all(Option::is_none)
                            && !state.stop
                    }) else {
                        return;
                    };
                    let preferences = state.preferences.take();
                    let focus_layout = state.focus_layout.take();
                    let battery = state.battery.take();
                    let usage = std::mem::take(&mut state.usage);
                    let stop = state.stop;
                    drop(state);
                    if let Some(preferences) = preferences
                        && persist(&store, &preferences).is_err()
                    {
                        eprintln!("Agent Halo could not save panel preferences");
                    }
                    if let Some(ratios) = focus_layout
                        && persist_changes(
                            &store,
                            [(SettingKey::FocusLayout, Some(json!(ratios)))].into(),
                        )
                        .is_err()
                    {
                        eprintln!("Agent Halo could not save the Focus layout");
                    }
                    if let Some(battery) = battery
                        && persist_changes(&store, [(SettingKey::BatterySleep, Some(json!({
                            "armed": battery.armed, "thresholdPercent": battery.threshold_percent,
                        })))].into()).is_err()
                    {
                        eprintln!("Agent Halo could not mirror its confirmed battery preference");
                    }
                    for snapshot in usage.into_iter().flatten() {
                        if save_usage(&directory, &snapshot).is_err() {
                            eprintln!("Agent Halo could not save the last usage sample");
                        }
                    }
                    if stop {
                        return;
                    }
                }
            })
            .map_err(|error| error.to_string())?;
        Ok(Self { pending, worker })
    }

    pub(crate) fn write(&self, preferences: PanelPreferences) {
        let (lock, ready) = &*self.pending;
        if let Ok(mut state) = lock.lock()
            && !state.stop
        {
            state.preferences = Some(preferences);
            ready.notify_one();
        }
    }

    pub(crate) fn write_focus_layout(&self, ratios: [f64; 3]) {
        let (lock, ready) = &*self.pending;
        if let Ok(mut state) = lock.lock()
            && !state.stop
        {
            state.focus_layout = Some(ratios);
            ready.notify_one();
        }
    }

    pub(crate) fn write_battery(&self, preference: halo_setup::BatteryPreference) {
        let (lock, ready) = &*self.pending;
        if let Ok(mut state) = lock.lock()
            && !state.stop
        {
            state.battery = Some(preference);
            ready.notify_one();
        }
    }

    pub(crate) fn write_usage(&self, snapshot: UsageSnapshot) {
        let (lock, ready) = &*self.pending;
        if let Ok(mut state) = lock.lock()
            && !state.stop
        {
            let index = provider_slot(snapshot.provider_id);
            state.usage[index] = Some(snapshot);
            ready.notify_one();
        }
    }

    pub(crate) fn request_shutdown(&self) {
        let (lock, ready) = &*self.pending;
        if let Ok(mut state) = lock.lock() {
            state.stop = true;
            ready.notify_one();
        }
    }

    pub(crate) fn is_stopped(&self) -> bool {
        self.worker.is_finished()
    }
}

impl Drop for PreferencesWriter {
    fn drop(&mut self) {
        self.request_shutdown();
    }
}

fn persist(store: &Store, preferences: &PanelPreferences) -> Result<(), Error> {
    persist_changes(store, changes(preferences))
}

fn persist_changes(store: &Store, changes: halo_store::Changes) -> Result<(), Error> {
    for attempt in 0..4 {
        let revision = store.snapshot()?.revision;
        match store.apply(revision, changes.clone()) {
            Err(Error::StaleRevision { .. }) if attempt < 3 => {}
            result => return result.map(|_| ()),
        }
    }
    unreachable!()
}

/// Deny process control when the host cannot prove complete and fresh protection data.
const MAX_USAGE_CACHE: u64 = 128 * 1024;

fn provider_slot(provider: UsageProvider) -> usize {
    match provider {
        UsageProvider::Codex => 0,
        UsageProvider::Agy => 1,
        UsageProvider::Claude => 2,
        UsageProvider::Cursor => 3,
    }
}

fn cache_path(directory: &std::path::Path, position: usize) -> PathBuf {
    directory.join(format!("last-good-usage-{}.json", PROVIDERS[position]))
}

fn save_usage(directory: &std::path::Path, snapshot: &UsageSnapshot) -> Result<(), String> {
    use std::io::Write;
    let content = halo_system_ui::encode_usage_cache(snapshot)?;
    if content.len() as u64 > MAX_USAGE_CACHE {
        return Err("usage cache exceeds the size limit".into());
    }
    let mut file = tempfile::NamedTempFile::new_in(directory).map_err(|error| error.to_string())?;
    file.write_all(content.as_bytes())
        .map_err(|error| error.to_string())?;
    file.as_file()
        .sync_all()
        .map_err(|error| error.to_string())?;
    file.persist(cache_path(directory, provider_slot(snapshot.provider_id)))
        .map_err(|error| error.to_string())?;
    Ok(())
}

pub(crate) fn read_usage(directory: &std::path::Path) -> Vec<String> {
    use std::io::Read;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    PROVIDERS
        .iter()
        .enumerate()
        .filter_map(|(index, _)| {
            let file = std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(cache_path(directory, index))
                .ok()?;
            let metadata = file.metadata().ok()?;
            // SAFETY: geteuid takes no arguments.
            if !metadata.is_file()
                || metadata.uid() != unsafe { libc::geteuid() }
                || metadata.mode() & 0o777 != 0o600
                || metadata.nlink() != 1
                || metadata.len() > MAX_USAGE_CACHE
            {
                return None;
            }
            let mut content = String::new();
            file.take(MAX_USAGE_CACHE + 1)
                .read_to_string(&mut content)
                .ok()?;
            (content.len() as u64 <= MAX_USAGE_CACHE).then_some(content)
        })
        .collect()
}

pub(crate) struct GuardedBackend {
    native: NativeBackend,
    access: Arc<ServiceAccess>,
}

impl GuardedBackend {
    pub(crate) fn new(port: u16, access: Arc<ServiceAccess>) -> Self {
        Self {
            native: NativeBackend::new(port),
            access,
        }
    }

    fn run_control(
        &self,
        request: LocalServiceControlRequest,
        decision: ControlDecision,
    ) -> LocalServiceControlResult {
        guarded_service_control(&self.access, request, decision, |request, generation| {
            self.native
                .control_with_dispatch_guard(request, || self.access.dispatch_guard(generation))
        })
    }
}

const TRUST_UNAVAILABLE: &str = "Agent host identities are unavailable.";
const IDENTITY_UNAVAILABLE: &str = "Process identity is unavailable.";
const SESSION_HOST_PROTECTED: &str = "Agent host is protected.";
const PROTECTION_CHANGED: &str = "Service protection changed. Refresh Services and confirm again.";

type ControlDenial = (&'static str, LocalServiceControlStatus);
type ControlDecision = Result<u64, ControlDenial>;

#[derive(Default)]
pub(crate) struct ServiceAccess {
    state: Mutex<ServiceAccessState>,
}

#[derive(Default)]
struct ServiceAccessState {
    trusted: bool,
    generation: u64,
    session_hosts: BTreeSet<(i32, u64)>,
    host_labels: Vec<String>,
}

impl ServiceAccess {
    pub(crate) fn replace_session_hosts(&self, targets: Option<&[SessionTarget]>) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        let Some(targets) = targets else {
            state.session_hosts.clear();
            state.host_labels.clear();
            if state.trusted {
                state.invalidate();
            }
            return;
        };
        let hosts: BTreeSet<(i32, u64)> = targets
            .iter()
            .map(|target| (target.process_id, target.started_at_ms))
            .collect();
        state.host_labels = targets
            .iter()
            .map(|target| {
                match target.host {
                    halo_system_ui::AgentHost::Codex => "Codex",
                    halo_system_ui::AgentHost::Antigravity => "Antigravity",
                    halo_system_ui::AgentHost::Claude => "Claude Code",
                    halo_system_ui::AgentHost::Cursor => "Cursor",
                }
                .to_owned()
            })
            .collect();
        if state.session_hosts != hosts {
            state.session_hosts = hosts;
            state.generation = state.generation.wrapping_add(1);
        }
        state.trusted = true;
    }

    pub(crate) fn active_host_count(&self) -> usize {
        self.state
            .lock()
            .map_or(0, |state| state.session_hosts.len())
    }

    pub(crate) fn single_host_label(&self) -> Option<String> {
        self.state
            .lock()
            .ok()
            .and_then(|state| (state.host_labels.len() == 1).then(|| state.host_labels[0].clone()))
    }

    #[cfg(test)]
    pub(crate) fn set_trusted(&self, trusted: bool) {
        if let Ok(mut state) = self.state.lock() {
            if !trusted && state.trusted {
                state.invalidate();
            } else {
                state.trusted = trusted;
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn set_session_hosts(&self, targets: &[SessionTarget]) {
        let hosts = targets
            .iter()
            .map(|target| (target.process_id, target.started_at_ms))
            .collect();
        if let Ok(mut state) = self.state.lock()
            && state.session_hosts != hosts
        {
            state.session_hosts = hosts;
            state.invalidate();
        }
    }

    fn decision(&self, request: &LocalServiceControlRequest) -> ControlDecision {
        let state = self.state.lock().map_err(|_| {
            (
                TRUST_UNAVAILABLE,
                LocalServiceControlStatus::RevalidationUnavailable,
            )
        })?;
        match state.denied(request.process_id, Some(request.process_start_time_ms)) {
            Some(denial) => Err(denial),
            None => Ok(state.generation),
        }
    }

    fn dispatch_guard(&self, generation: u64) -> Option<MutexGuard<'_, ServiceAccessState>> {
        let state = self.state.lock().ok()?;
        (state.trusted && state.generation == generation).then_some(state)
    }

    fn is_current(&self, generation: u64) -> bool {
        self.dispatch_guard(generation).is_some()
    }
}

impl ServiceAccessState {
    fn invalidate(&mut self) {
        self.trusted = false;
        self.generation = self.generation.wrapping_add(1);
    }

    fn denied(&self, pid: i32, start: Option<u64>) -> Option<ControlDenial> {
        if !self.trusted {
            return Some((
                TRUST_UNAVAILABLE,
                LocalServiceControlStatus::RevalidationUnavailable,
            ));
        }
        let Some(start) = start.filter(|start| pid > 1 && *start != 0) else {
            return Some((
                IDENTITY_UNAVAILABLE,
                LocalServiceControlStatus::RevalidationUnavailable,
            ));
        };
        self.session_hosts
            .iter()
            .any(|&(host_pid, host_start)| {
                host_pid == pid && host_start.abs_diff(start) <= PROCESS_START_TOLERANCE_MS
            })
            .then_some((
                SESSION_HOST_PROTECTED,
                LocalServiceControlStatus::NotAllowed,
            ))
    }
}

fn apply_service_gate(snapshot: &mut LocalServicesSnapshot, access: &ServiceAccess) {
    let state = access.state.lock().ok();
    for service in &mut snapshot.services {
        let denied = match &state {
            Some(state) => state
                .denied(service.process_id, service.process_start_time_ms)
                .map(|(reason, _)| reason),
            None => Some(TRUST_UNAVAILABLE),
        };
        if let Some(reason) = denied {
            service.control_available = false;
            service.control_unavailable_reason = Some(reason.into());
        }
    }
}

fn guarded_service_control(
    access: &ServiceAccess,
    request: LocalServiceControlRequest,
    decision: ControlDecision,
    control: impl FnOnce(LocalServiceControlRequest, u64) -> LocalServiceControlResult,
) -> LocalServiceControlResult {
    let (reason, status) = match decision {
        Ok(generation) if access.is_current(generation) => {
            return control(request, generation);
        }
        Ok(_) => (
            PROTECTION_CHANGED,
            LocalServiceControlStatus::RevalidationUnavailable,
        ),
        Err(denial) => denial,
    };
    LocalServiceControlResult {
        process_id: request.process_id,
        bind_address: request.bind_address,
        port: request.port,
        status,
        signal: None,
        still_listening: true,
        error: Some(reason.into()),
    }
}

impl SystemBackend for GuardedBackend {
    fn runtime(&self, targets: Vec<RuntimeUsageTarget>) -> Vec<RuntimeUsageSnapshot> {
        self.native.runtime(targets)
    }

    fn services(&self, owners: Vec<LocalServiceOwnerTarget>) -> LocalServicesSnapshot {
        let mut snapshot = self.native.services(owners);
        apply_service_gate(&mut snapshot, &self.access);
        snapshot
    }

    fn http_evidence(&self) -> LocalServiceHttpSnapshot {
        self.native.http_evidence()
    }

    fn usage(&self, provider: UsageProvider) -> Result<UsageSnapshot, String> {
        self.native.usage(provider)
    }

    fn control(&self, request: LocalServiceControlRequest) -> LocalServiceControlResult {
        let decision = self.access.decision(&request);
        self.run_control(request, decision)
    }

    fn prepare_control(
        self: Arc<Self>,
        request: LocalServiceControlRequest,
    ) -> Box<dyn FnOnce() -> LocalServiceControlResult + Send> {
        let decision = self.access.decision(&request);
        Box::new(move || self.run_control(request, decision))
    }

    fn open(&self, url: &str) -> Result<(), String> {
        self.native.open(url)
    }
}

#[derive(Default)]
pub(crate) struct FixtureBackend {
    pub(crate) cached_usage_only: bool,
}

impl SystemBackend for FixtureBackend {
    fn runtime(&self, _: Vec<RuntimeUsageTarget>) -> Vec<RuntimeUsageSnapshot> {
        Vec::new()
    }

    fn services(&self, _: Vec<LocalServiceOwnerTarget>) -> LocalServicesSnapshot {
        LocalServicesSnapshot {
            sampled_at_ms: crate::product::epoch_ms(),
            status: LocalServicesStatus::Ok,
            error: None,
            services: vec![LocalService {
                process_id: 9991,
                process_start_time_ms: None,
                process_name: "Fixture web frontend".into(),
                parent_process_id: None,
                parent_process_name: None,
                executable_path: None,
                user_id: None,
                physical_footprint_bytes: None,
                resident_size_bytes: None,
                bind_address: "127.0.0.1".into(),
                port: 4173,
                kind: LocalServiceKind::Http,
                web_frontend: true,
                http_title: Some("Isolated fixture".into()),
                url: None,
                cwd: None,
                owner: None,
                control_available: false,
                control_unavailable_reason: Some("Fixture only".into()),
            }],
        }
    }

    fn http_evidence(&self) -> LocalServiceHttpSnapshot {
        LocalServiceHttpSnapshot {
            sampled_at_ms: crate::product::epoch_ms(),
            status: LocalServicesStatus::Ok,
            error: None,
            evidence: Vec::new(),
        }
    }

    fn usage(&self, provider: UsageProvider) -> Result<UsageSnapshot, String> {
        if self.cached_usage_only {
            return Err("Smoke relaunch uses persisted snapshots".into());
        }
        let (display_name, used) = match provider {
            UsageProvider::Codex => ("Codex", 30.0),
            UsageProvider::Agy => ("Antigravity", 45.0),
            UsageProvider::Claude => ("Claude Code", 21.0),
            UsageProvider::Cursor => ("Cursor", 57.0),
        };
        Ok(UsageSnapshot {
            provider_id: provider,
            display_name: display_name.into(),
            plan: Some("Smoke fixture".into()),
            lines: vec![UsageMetricLine::Progress {
                label: "Five-hour quota".into(),
                used,
                limit: 100.0,
                format: UsageProgressFormat::Percent,
                resets_at: None,
                period_duration_ms: None,
            }],
            fetched_at: "2026-01-01T00:00:00Z".into(),
        })
    }

    fn control(&self, request: LocalServiceControlRequest) -> LocalServiceControlResult {
        LocalServiceControlResult {
            process_id: request.process_id,
            bind_address: request.bind_address,
            port: request.port,
            status: LocalServiceControlStatus::Unsupported,
            signal: None,
            still_listening: false,
            error: None,
        }
    }

    fn open(&self, _: &str) -> Result<(), String> {
        Err("Smoke fixture does not open external URLs".into())
    }

    fn ai_stats(
        &self,
        range: halo_system::ai_stats::StatsRange,
    ) -> halo_system::ai_stats::LocalAiStats {
        halo_system::ai_stats::LocalAiStats {
            range,
            ..Default::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_trusted_identities_remove_all_process_control() {
        let mut snapshot = FixtureBackend::default().services(Vec::new());
        snapshot.services[0].control_available = true;
        apply_service_gate(&mut snapshot, &ServiceAccess::default());
        assert!(!snapshot.services[0].control_available);
        assert!(snapshot.services[0].control_unavailable_reason.is_some());
    }

    #[test]
    fn official_host_protection_covers_every_port_and_revalidates_start_time() {
        use halo_system_ui::{AgentHost, local_services::LocalServiceControlMode};

        let access = ServiceAccess::default();
        let host = SessionTarget {
            conversation_id: "codex-9999".into(),
            event_id: "host-9999".into(),
            process_id: 9999,
            started_at_ms: 10_000,
            cwd: None,
            project: "Codex".into(),
            host: AgentHost::Codex,
            last_activity_ms: 10_000,
            quiet: false,
        };
        access.set_session_hosts(std::slice::from_ref(&host));
        access.set_trusted(true);

        let mut snapshot = FixtureBackend::default().services(Vec::new());
        let template = snapshot.services[0].clone();
        snapshot.services = [
            (41001, Some(12_000)),
            (41002, Some(10_000)),
            (41003, None),
            (41004, Some(12_001)),
        ]
        .into_iter()
        .map(|(port, start)| LocalService {
            process_id: host.process_id,
            process_start_time_ms: start,
            port,
            control_available: true,
            control_unavailable_reason: None,
            ..template.clone()
        })
        .collect();
        apply_service_gate(&mut snapshot, &access);
        assert_eq!(
            snapshot
                .services
                .iter()
                .map(|service| service.control_available)
                .collect::<Vec<_>>(),
            [false, false, false, true]
        );

        let request = |port, start| LocalServiceControlRequest {
            process_id: host.process_id,
            process_start_time_ms: start,
            bind_address: "127.0.0.1".into(),
            port,
            mode: LocalServiceControlMode::Stop,
        };
        for (port, start, status) in [
            (41001, 12_000, LocalServiceControlStatus::NotAllowed),
            (41002, 10_000, LocalServiceControlStatus::NotAllowed),
            (41003, 0, LocalServiceControlStatus::RevalidationUnavailable),
        ] {
            let request = request(port, start);
            let decision = access.decision(&request);
            let denied = guarded_service_control(&access, request, decision, |_, _| {
                panic!("blocked process reached control")
            });
            assert_eq!(denied.status, status);
            assert!(denied.signal.is_none());
        }

        let request = request(41004, 12_001);
        let decision = access.decision(&request);
        let reused = guarded_service_control(&access, request, decision, |request, generation| {
            assert!(access.is_current(generation));
            fixture_control_result(request)
        });
        assert_eq!(reused.status, LocalServiceControlStatus::AlreadyStopped);
    }

    fn fixture_control_result(request: LocalServiceControlRequest) -> LocalServiceControlResult {
        LocalServiceControlResult {
            process_id: request.process_id,
            bind_address: request.bind_address,
            port: request.port,
            status: LocalServiceControlStatus::AlreadyStopped,
            signal: None,
            still_listening: false,
            error: None,
        }
    }

    #[test]
    fn confirmation_captures_generation_before_the_worker_starts() {
        use halo_system_ui::{AgentHost, local_services::LocalServiceControlMode};

        let access = Arc::new(ServiceAccess::default());
        access.set_trusted(true);
        let backend = Arc::new(GuardedBackend::new(0, access.clone()));
        let request = LocalServiceControlRequest {
            process_id: 9998,
            process_start_time_ms: 10_000,
            bind_address: "127.0.0.1".into(),
            port: 41000,
            mode: LocalServiceControlMode::Stop,
        };
        let pending = backend.prepare_control(request.clone());
        access.set_session_hosts(&[SessionTarget {
            conversation_id: "codex-9999".into(),
            event_id: "host-9999".into(),
            process_id: 9999,
            started_at_ms: 10_000,
            cwd: None,
            project: "Codex".into(),
            host: AgentHost::Codex,
            last_activity_ms: 10_000,
            quiet: false,
        }]);
        access.set_trusted(true);
        let stale = pending();
        assert_eq!(
            stale.status,
            LocalServiceControlStatus::RevalidationUnavailable
        );
        assert_eq!(stale.error.as_deref(), Some(PROTECTION_CHANGED));
        assert!(stale.signal.is_none());

        let decision = access.decision(&request);
        let fresh = guarded_service_control(&access, request, decision, |request, generation| {
            let _dispatch = access.dispatch_guard(generation).unwrap();
            fixture_control_result(request)
        });
        assert_eq!(fresh.status, LocalServiceControlStatus::AlreadyStopped);
    }

    #[test]
    fn only_session_host_identity_changes_invalidate_confirmations() {
        use halo_system_ui::{AgentHost, local_services::LocalServiceControlMode};

        let access = ServiceAccess::default();
        access.set_trusted(true);
        let request = LocalServiceControlRequest {
            process_id: 9999,
            process_start_time_ms: 10_000,
            bind_address: "127.0.0.1".into(),
            port: 41000,
            mode: LocalServiceControlMode::Stop,
        };
        let generation = access.decision(&request).unwrap();
        let mut target = SessionTarget {
            conversation_id: "fixture".into(),
            event_id: "fixture-1".into(),
            process_id: request.process_id,
            started_at_ms: request.process_start_time_ms,
            cwd: None,
            project: "Fixture".into(),
            host: AgentHost::Codex,
            last_activity_ms: 20_000,
            quiet: false,
        };
        access.set_session_hosts(std::slice::from_ref(&target));
        access.set_trusted(true);
        assert!(access.dispatch_guard(generation).is_none());
        assert_eq!(
            access.decision(&request),
            Err((
                SESSION_HOST_PROTECTED,
                LocalServiceControlStatus::NotAllowed
            ))
        );

        let generation = access.state.lock().unwrap().generation;
        target.event_id = "fixture-2".into();
        target.last_activity_ms += 1;
        access.replace_session_hosts(Some(std::slice::from_ref(&target)));
        assert!(access.is_current(generation));
        // Failing discovery (None) clears trust and invalidates generation atomically.
        access.replace_session_hosts(None);
        assert!(!access.is_current(generation));
        assert_eq!(
            access.decision(&request),
            Err((
                TRUST_UNAVAILABLE,
                LocalServiceControlStatus::RevalidationUnavailable
            ))
        );
        access.replace_session_hosts(Some(&[target]));
        assert_eq!(
            access.decision(&request),
            Err((
                SESSION_HOST_PROTECTED,
                LocalServiceControlStatus::NotAllowed
            ))
        );
    }

    #[test]
    fn bounded_usage_cache_survives_reopening_and_ignores_symlinks() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("settings");
        let _store = Store::open(&directory).unwrap();
        let snapshot = FixtureBackend::default()
            .usage(UsageProvider::Codex)
            .unwrap();
        save_usage(&directory, &snapshot).unwrap();
        std::os::unix::fs::symlink(cache_path(&directory, 0), cache_path(&directory, 1)).unwrap();
        let persisted = read_usage(&directory);
        assert_eq!(persisted.len(), 1);
        assert!(persisted[0].contains("Five-hour quota"));
    }

    #[test]
    fn focus_layout_writer_drains_and_restores_decimal_ratios() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("settings");
        let store = Store::open(&directory).unwrap();
        let writer = PreferencesWriter::new(directory.clone()).unwrap();
        writer.write_focus_layout([0.25, 0.5, 0.25]);
        writer.request_shutdown();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while !writer.is_stopped() {
            assert!(
                std::time::Instant::now() < deadline,
                "Focus layout writer did not drain"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let snapshot = store.snapshot().unwrap();
        assert_eq!(read_focus_layout(&snapshot), Some([0.25, 0.5, 0.25]));
    }

    #[test]
    fn preferences_roundtrip_does_not_change_other_setup_settings() {
        let root = tempfile::tempdir().unwrap();
        let store = Store::open(root.path().join("settings")).unwrap();
        store
            .apply(0, [(SettingKey::KeepAwakeMode, Some(json!("off")))].into())
            .unwrap();
        let expected = PanelPreferences {
            usage_visible: [true, false, true, true],
            usage_widths: [0.4, 0.1, 0.2, 0.3],
            ..Default::default()
        };
        persist(&store, &expected).unwrap();
        let snapshot = store.snapshot().unwrap();
        assert_eq!(read_preferences(&snapshot), expected);
        assert_eq!(snapshot.values[&SettingKey::KeepAwakeMode], "off");
    }
}
