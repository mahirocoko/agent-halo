use std::{
    io,
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};

use halo_bridge::{BridgeConfig, BridgeProbe, probe};
use halo_core::{
    BridgeClient, BridgeOptions, BridgeUpdate,
    bridge::BridgeSnapshot,
    liveness::{
        LIVENESS_INTERVAL_MS, LivenessSample, LivenessStatus, LivenessTarget, ProcessObservation,
    },
    protocol::Event,
    sessions::MAX_SESSION_EVENTS,
};
use halo_store::{Error as StoreError, Snapshot as SettingsSnapshot};
use halo_system::runtime_usage::{
    RuntimeUsageSnapshot, RuntimeUsageState, RuntimeUsageStatus, RuntimeUsageTarget, runtime_usage,
};
use tokio::{
    process::{Child, Command as ProcessCommand},
    sync::{mpsc, oneshot},
    task::JoinHandle,
    time::{self, Instant, MissedTickBehavior},
};

use crate::{
    BridgeConnection, Command, ConfigSource, HistoryResult, HistoryTarget, Latest, MAX_SESSIONS,
    RuntimeConfig, RuntimeIssues, RuntimeSnapshot, SettingsReloadResult, Wake, epoch_ms,
    fixture_path,
    model::{Cutoffs, Model, sanitize, suppressed},
    persistence::{HistoryFile, Settings, deletions, dismissals, ended_identities},
};

const PROJECT_INTERVAL: Duration = Duration::from_millis(250);
const SUPERVISOR_INTERVAL: Duration = Duration::from_secs(1);
const SAVE_INTERVAL: Duration = Duration::from_secs(2);
const TRUST_REFRESH_INTERVAL: Duration = Duration::from_millis(LIVENESS_INTERVAL_MS);
const MAX_DEFERRED_EVENTS: usize = MAX_SESSIONS * (MAX_SESSION_EVENTS + 1);

type ProcessSamples = Vec<(LivenessTarget, RuntimeUsageSnapshot)>;
type HistoryReplay = (Cutoffs, Option<BridgeSnapshot>);

struct ResolvedConfig {
    executable: PathBuf,
    bridge: BridgeConfig,
    settings_directory: PathBuf,
    home: Option<String>,
    fixture_home: Option<PathBuf>,
}

impl ResolvedConfig {
    fn resolve(config: RuntimeConfig) -> io::Result<Self> {
        let (bridge, settings_directory, home, fixture_home) = match config.source {
            ConfigSource::Production { settings_directory } => (
                BridgeConfig::from_home()?,
                settings_directory,
                std::env::var("HOME").ok(),
                None,
            ),
            ConfigSource::Fixture { directory, port } => {
                let root = directory.canonicalize()?;
                let mod_dir = fixture_path(&root, "mods")?;
                fixture_path(&mod_dir, "agent-halo.config.json")?;
                let log_file = fixture_path(&root, "bridge-events.ndjson")?;
                (
                    BridgeConfig {
                        mod_dir,
                        port,
                        log_file,
                    },
                    fixture_path(&root, "settings")?,
                    Some(root.to_string_lossy().into_owned()),
                    Some(root),
                )
            }
        };
        Ok(Self {
            executable: config.bridge_executable,
            bridge,
            settings_directory,
            home,
            fixture_home,
        })
    }

    fn start_supervisor(&self) -> io::Result<Child> {
        let mut command = ProcessCommand::new(&self.executable);
        if let Some(home) = &self.fixture_home {
            command.env("HOME", home);
        }
        command
            .arg("supervise")
            .arg("--parent-stdio")
            .arg("--mod-dir")
            .arg(&self.bridge.mod_dir)
            .arg("--port")
            .arg(self.bridge.port.to_string())
            .arg("--log-file")
            .arg(&self.bridge.log_file)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
    }
}

pub fn run(
    config: RuntimeConfig,
    commands: mpsc::Receiver<Command>,
    latest: Latest,
    wake: Option<Wake>,
    stopped: oneshot::Receiver<()>,
) {
    let resolved = ResolvedConfig::resolve(config);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build();
    match (resolved, runtime) {
        (Ok(config), Ok(runtime)) => {
            runtime.block_on(run_loop(config, commands, latest, wake, stopped));
            runtime.shutdown_timeout(Duration::from_millis(500));
        }
        _ => {
            let mut model = Model::default();
            model.connection = BridgeConnection::Disconnected;
            let issues = RuntimeIssues {
                supervisor_unavailable: true,
                settings_unavailable: true,
                history_unavailable: true,
                ..RuntimeIssues::default()
            };
            let _ = latest
                .lock()
                .map(|mut slot| *slot = Some(Arc::new(model.project(epoch_ms(), None, issues))));
            if let Some(wake) = wake.as_deref() {
                wake();
            }
        }
    }
}

struct State {
    model: Model,
    issues: RuntimeIssues,
    settings: Option<Settings>,
    settings_revision: Option<u64>,
    settings_refreshed_at: Instant,
    settings_reload_failed: bool,
    history: Option<HistoryFile>,
    history_dirty: bool,
    deferred_history: Vec<Event>,
    reversible_deletions: Cutoffs,
    ended_dirty: bool,
    replay_cutoffs: Cutoffs,
}

impl State {
    fn load(config: &ResolvedConfig) -> Self {
        let mut model = Model::default();
        let mut issues = RuntimeIssues::default();
        let now = epoch_ms();
        let mut reversible_deletions = Cutoffs::new();
        let (settings, settings_revision) = match Settings::open(&config.settings_directory) {
            Ok((settings, snapshot)) => {
                model.dismissed = dismissals(&snapshot.active);
                model.deleted = deletions(&snapshot.active);
                model
                    .store
                    .liveness_mut()
                    .restore_ended(ended_identities(&snapshot.active), now);
                reversible_deletions = snapshot.reversible_deletions;
                (Some(settings), Some(snapshot.active.revision))
            }
            Err(_) => {
                issues.settings_unavailable = true;
                (None, None)
            }
        };
        let mut history_dirty = false;
        let mut deferred_history = Vec::new();
        let history = match settings
            .as_ref()
            .map(|_| HistoryFile::open(&config.settings_directory))
        {
            Some(Ok((file, events))) => {
                history_dirty = !events.is_empty();
                let (visible, deferred) =
                    partition_cached(events, &model.deleted, &reversible_deletions, now);
                model.import(visible, now);
                deferred_history = deferred;
                Some(file)
            }
            _ => {
                issues.history_unavailable = true;
                None
            }
        };
        Self {
            model,
            issues,
            settings,
            settings_revision,
            settings_refreshed_at: Instant::now(),
            settings_reload_failed: false,
            history,
            history_dirty,
            deferred_history,
            reversible_deletions,
            ended_dirty: false,
            replay_cutoffs: Cutoffs::new(),
        }
    }

    fn install_settings(&mut self, snapshot: &SettingsSnapshot, reversible_deletions: Cutoffs) {
        let now = epoch_ms();
        self.settings_revision = Some(snapshot.revision);
        self.settings_refreshed_at = Instant::now();
        self.ended_dirty = false;
        let liveness = self.model.store.liveness_mut();
        *liveness = Default::default();
        liveness.restore_ended(ended_identities(snapshot), now);

        self.model.dismissed = dismissals(snapshot);
        self.install_deletions(deletions(snapshot), reversible_deletions, now);
    }

    fn install_deletions(&mut self, deleted: Cutoffs, reversible: Cutoffs, now: i64) {
        if deleted == self.model.deleted && reversible == self.reversible_deletions {
            return;
        }
        for (id, cutoff) in &self.model.deleted {
            if deleted.get(id).is_none_or(|current| current < cutoff) {
                remember_cutoff(&mut self.replay_cutoffs, id.clone(), *cutoff);
            }
        }
        // Save only already-retained native rows. Bridge rows that arrive while
        // suppressed still go through the usual replay recovery on rollback.
        let newly_hidden = self
            .model
            .store
            .history()
            .filter(|event| suppressed(&reversible, event))
            .cloned();
        let (restored, deferred) = partition_cached(
            self.deferred_history.drain(..).chain(newly_hidden),
            &deleted,
            &reversible,
            now,
        );
        self.deferred_history = deferred;
        self.reversible_deletions = reversible;
        self.model.deleted = deleted;
        self.model.rebuild(now);
        self.model.import(restored, now);
        self.history_dirty = true;
    }

    fn refresh_settings(&mut self) -> Option<SettingsSnapshot> {
        let snapshot = self
            .settings
            .as_ref()
            .and_then(|settings| settings.snapshot().ok());
        self.issues.settings_unavailable = snapshot.is_none();
        let snapshot = snapshot?;
        if self.settings_revision != Some(snapshot.active.revision) {
            self.install_settings(&snapshot.active, snapshot.reversible_deletions);
        }
        Some(snapshot.active)
    }

    fn reload_settings(&mut self, directory: &Path) -> SettingsReloadResult {
        self.settings_refreshed_at = Instant::now();
        self.ended_dirty = false;
        let snapshot = match &self.settings {
            Some(settings) => settings.snapshot(),
            None => Settings::open(directory).map(|(settings, snapshot)| {
                self.settings = Some(settings);
                snapshot
            }),
        };
        let Ok(snapshot) = snapshot else {
            self.issues.settings_unavailable = true;
            self.settings_reload_failed = true;
            return SettingsReloadResult::StorageUnavailable;
        };
        self.install_settings(&snapshot.active, snapshot.reversible_deletions);
        self.issues.settings_unavailable = false;
        self.settings_reload_failed = false;
        if self.history.is_none()
            && let Ok((history, events)) = HistoryFile::open(directory)
        {
            let now = epoch_ms();
            let (visible, deferred) =
                partition_cached(events, &self.model.deleted, &self.reversible_deletions, now);
            self.model.import(visible, now);
            self.deferred_history = deferred;
            self.history = Some(history);
            self.history_dirty = true;
            self.issues.history_unavailable = false;
        }
        SettingsReloadResult::Applied
    }

    fn update(&mut self, update: BridgeUpdate) {
        match &update {
            BridgeUpdate::Warning(_) => self.issues.bridge_data_unavailable = true,
            BridgeUpdate::Snapshot(snapshot) => {
                self.issues.bridge_data_unavailable = snapshot.replay_incomplete
                    || snapshot.rejected_events != 0
                    || snapshot
                        .recent
                        .iter()
                        .any(crate::Event::has_invalid_runtime_metadata);
            }
            BridgeUpdate::Event(event) if event.has_invalid_runtime_metadata() => {
                self.issues.bridge_data_unavailable = true;
            }
            _ => {}
        }
        self.history_dirty |= self.model.apply(update, epoch_ms());
    }

    fn project(&self, now_ms: i64, home: Option<&str>) -> RuntimeSnapshot {
        let mut issues = self.issues;
        // Background reads can recover storage, but Setup must explicitly
        // reconcile its settings before the trust gate can open again.
        issues.settings_unavailable |= self.settings_reload_failed;
        self.model.project(now_ms, home, issues)
    }

    fn history_action(&mut self, targets: &[HistoryTarget], delete: bool) -> HistoryResult {
        let now = epoch_ms();
        let Some(baseline) = self.refresh_settings() else {
            return HistoryResult::StorageUnavailable;
        };
        if !self.model.validates(targets, delete, now) {
            return HistoryResult::Stale;
        }
        let Some(settings) = &self.settings else {
            return HistoryResult::StorageUnavailable;
        };
        if self.history.is_none() {
            return HistoryResult::StorageUnavailable;
        }
        let snapshot = match settings.change_history(&baseline, targets, delete, now) {
            Ok(snapshot) => snapshot,
            Err(StoreError::StaleRevision { .. }) => {
                self.refresh_settings();
                return HistoryResult::Stale;
            }
            Err(_) => {
                self.issues.settings_unavailable = true;
                return HistoryResult::StorageUnavailable;
            }
        };
        self.issues.settings_unavailable = false;
        self.settings_revision = Some(snapshot.revision);
        self.model.dismissed = dismissals(&snapshot);
        if self
            .model
            .selected
            .as_ref()
            .is_some_and(|id| targets.iter().any(|target| &target.conversation_id == id))
        {
            self.model.selected = None;
        }
        if delete {
            // Commit the cutoff before rewriting history. Even if the rewrite
            // fails or the app exits, replay and the cache honor the cutoff.
            let deleted = deletions(&snapshot);
            let mut reversible = self.reversible_deletions.clone();
            reversible.retain(|id, cutoff| deleted.get(id) == Some(cutoff));
            self.install_deletions(deleted, reversible, now);
            self.flush();
            if self.issues.history_unavailable {
                return HistoryResult::StorageUnavailable;
            }
        }
        HistoryResult::Applied
    }

    fn flush(&mut self) {
        if !self.history_dirty && !self.ended_dirty {
            return;
        }
        let Some(baseline) = self.refresh_settings() else {
            return;
        };
        if self.history_dirty
            && let Some(history) = &mut self.history
        {
            self.issues.history_unavailable = history
                .save(self.model.store.history(), &self.deferred_history)
                .is_err();
            self.history_dirty = self.issues.history_unavailable;
        }
        if self.ended_dirty
            && let Some(settings) = &self.settings
        {
            match settings.write_ended(&baseline, &self.model.store.liveness().ended_identities()) {
                Ok(snapshot) => {
                    self.settings_revision = Some(snapshot.revision);
                    self.ended_dirty = false;
                }
                Err(StoreError::StaleRevision { .. }) => {
                    self.refresh_settings();
                }
                Err(_) => self.issues.settings_unavailable = true,
            }
        }
    }

    fn recover_history(&mut self, (cutoffs, replay): HistoryReplay) {
        let Some(replay) = replay else {
            for (id, cutoff) in cutoffs {
                remember_cutoff(&mut self.replay_cutoffs, id, cutoff);
            }
            return;
        };
        let events: Vec<_> = replay
            .recent
            .into_iter()
            .filter_map(|mut event| {
                event.normalize_identity();
                event
                    .scope
                    .conversation_id
                    .as_ref()
                    .and_then(|id| cutoffs.get(id))
                    .is_some_and(|cutoff| event.timestamp_ms() <= *cutoff)
                    .then_some(event)
            })
            .collect();
        // Recovered rows are history. Leave current SSE hydration and ambient
        // priority to the active subscription.
        self.history_dirty |= !events.is_empty();
        self.model.import(events, epoch_ms());
    }

    fn record_sample(
        &mut self,
        batch: LivenessSample,
        generation: u64,
        started: Instant,
        samples: ProcessSamples,
    ) {
        if started < self.settings_refreshed_at {
            return;
        }
        // Native observations still drive current activity during a storage
        // failure, but the worker has no reconciled settings to put them in.
        let persist = !self.settings_reload_failed;
        let current = self.model.liveness_targets(epoch_ms());
        for (target, sample) in samples {
            if sample.process_id != target.identity.process_id
                || sample.conversation_id != target.identity.conversation_id
            {
                continue;
            }
            if generation == self.model.ownership.generation() {
                self.model
                    .ownership
                    .record(&target, &sample, started.into_std());
            }
            if !current.iter().any(|candidate| {
                candidate.identity == target.identity && candidate.cwd == target.cwd
            }) {
                continue;
            }
            let tracker = self.model.store.liveness_mut();
            let at = i64::try_from(sample.sampled_at_ms).unwrap_or(0);
            let status = match sample.status {
                RuntimeUsageStatus::Ok => {
                    tracker.observe_for_sample(
                        &target,
                        ProcessObservation::Present {
                            started_at_ms: sample.process_start_time_ms.unwrap_or_default(),
                            // halo-system already verified this cwd, including equivalent symlink paths.
                            cwd: Some(&target.cwd),
                        },
                        batch,
                        at,
                    );
                    self.ended_dirty |= persist && tracker.is_ended(&target.identity);
                    continue;
                }
                RuntimeUsageStatus::PidReused => LivenessStatus::PidReused,
                RuntimeUsageStatus::Missing => LivenessStatus::Missing,
                // An inconclusive sample may contain partial process data.
                // Only a confirmed observation can use a start time to infer reuse.
                RuntimeUsageStatus::IdentityMismatch => LivenessStatus::IdentityMismatch,
                RuntimeUsageStatus::Unavailable => LivenessStatus::Unavailable,
                RuntimeUsageStatus::Unsupported => continue,
            };
            tracker.record_status_for_sample(&target, status, batch, at);
            self.ended_dirty |= persist && tracker.is_ended(&target.identity);
        }
    }
}

fn partition_cached(
    events: impl IntoIterator<Item = Event>,
    deleted: &Cutoffs,
    reversible: &Cutoffs,
    now: i64,
) -> (Vec<Event>, Vec<Event>) {
    let mut visible = Vec::new();
    let mut deferred = Vec::new();
    for event in events.into_iter().filter_map(|event| sanitize(event, now)) {
        if !suppressed(deleted, &event) {
            visible.push(event);
        } else if suppressed(reversible, &event) {
            deferred.push(event);
        }
    }
    if deferred.len() > MAX_DEFERRED_EVENTS {
        deferred.sort_by_key(|event| std::cmp::Reverse(event.timestamp_ms()));
        deferred.truncate(MAX_DEFERRED_EVENTS);
    }
    (visible, deferred)
}

fn remember_cutoff(cutoffs: &mut Cutoffs, id: String, cutoff: i64) {
    let previous = cutoffs.entry(id).or_insert(cutoff);
    *previous = (*previous).max(cutoff);
}

async fn run_loop(
    config: ResolvedConfig,
    mut commands: mpsc::Receiver<Command>,
    latest: Latest,
    wake: Option<Wake>,
    mut stopped: oneshot::Receiver<()>,
) {
    let mut state = State::load(&config);
    let (updates, mut bridge_updates) = mpsc::channel(32);
    let bridge_reader = tokio::spawn(read_bridge(config.bridge.port, updates));
    let mut supervisor = None;
    let mut supervisor_tick = interval(SUPERVISOR_INTERVAL);
    let mut projection_tick = interval(PROJECT_INTERVAL);
    let mut save_tick = interval(SAVE_INTERVAL);
    let mut next_sample = Instant::now();
    let runtime_usage_state = Arc::new(RuntimeUsageState::default());
    let mut sample_job: Option<JoinHandle<(LivenessSample, u64, Instant, ProcessSamples)>> = None;
    let mut replay_job: Option<JoinHandle<HistoryReplay>> = None;
    let mut next_replay_attempt = Instant::now();
    let mut previous = None;

    loop {
        tokio::select! {
            _ = &mut stopped => break,
            request = commands.recv() => match request {
                Some(Command::Select(id)) => state.model.selected = id,
                Some(Command::ReloadSettings(reply)) => {
                    let result = state.reload_settings(&config.settings_directory);
                    previous = None;
                    let published =
                        publish(&state, config.home.as_deref(), &latest, None, &mut previous);
                    let _ = reply.try_send(result);
                    if published && let Some(wake) = wake.as_deref() {
                        wake();
                    }
                }
                Some(Command::History { delete, targets, reply }) => {
                    let result = state.history_action(&targets, delete);
                    let _ = reply.try_send(result);
                }
                None => break,
            },
            Some(update) = bridge_updates.recv() => state.update(update),
            _ = projection_tick.tick() => {
                if replay_job.as_ref().is_some_and(JoinHandle::is_finished)
                    && let Some(job) = replay_job.take()
                    && let Ok(replay) = job.await
                {
                    state.recover_history(replay);
                }
                if replay_job.is_none() && !state.replay_cutoffs.is_empty()
                    && state.model.connection == BridgeConnection::Connected
                    && Instant::now() >= next_replay_attempt
                {
                    next_replay_attempt = Instant::now() + SAVE_INTERVAL;
                    let cutoffs = std::mem::take(&mut state.replay_cutoffs);
                    let port = config.bridge.port;
                    replay_job = Some(tokio::spawn(async move { (cutoffs, recovery_snapshot(port).await) }));
                }
                if sample_job.as_ref().is_some_and(JoinHandle::is_finished)
                    && let Some(job) = sample_job.take()
                    && let Ok((batch, generation, started, samples)) = job.await
                {
                    state.record_sample(batch, generation, started, samples);
                }
                if sample_job.is_none() && Instant::now() >= next_sample {
                    let targets = state.model.sampling_targets(epoch_ms());
                    if !targets.is_empty() {
                        let started = Instant::now();
                        next_sample = started + Duration::from_millis(LIVENESS_INTERVAL_MS);
                        let batch = state.model.store.liveness_mut().begin_sample();
                        let generation = state.model.ownership.generation();
                        let usage = Arc::clone(&runtime_usage_state);
                        sample_job = Some(tokio::task::spawn_blocking(move || {
                            (batch, generation, started, sample(targets, &usage))
                        }));
                    }
                }
            }
            _ = supervisor_tick.tick() => {
                if let Some(process) = &mut supervisor {
                    match Child::try_wait(process) {
                        Ok(None) => state.issues.supervisor_unavailable = false,
                        Ok(Some(_)) => {
                            supervisor = None;
                            state.issues.supervisor_unavailable = true;
                        }
                        Err(_) => {
                            state.issues.supervisor_unavailable = true;
                            stop_supervisor(supervisor.take()).await;
                        }
                    }
                }
                if supervisor.is_none() {
                    supervisor = config.start_supervisor().ok();
                    state.issues.supervisor_unavailable |= supervisor.is_none();
                }
            }
            _ = save_tick.tick() => state.flush(),
        }

        publish(
            &state,
            config.home.as_deref(),
            &latest,
            wake.as_deref(),
            &mut previous,
        );
    }

    bridge_reader.abort();
    let _ = bridge_reader.await;
    if let Some(job) = replay_job.take() {
        job.abort();
    }
    stop_supervisor(supervisor).await;
    state.flush();
    state.update(BridgeUpdate::Connection(BridgeConnection::Disconnected));
    publish(
        &state,
        config.home.as_deref(),
        &latest,
        wake.as_deref(),
        &mut previous,
    );
}

async fn recovery_snapshot(port: u16) -> Option<BridgeSnapshot> {
    if probe(port).await != BridgeProbe::Healthy {
        return None;
    }
    let client = BridgeClient::new(BridgeOptions {
        port,
        request_timeout: SAVE_INTERVAL,
        ..BridgeOptions::default()
    })
    .ok()?;
    client.snapshot().await.ok()
}

fn publish(
    state: &State,
    home: Option<&str>,
    latest: &Latest,
    wake: Option<&(dyn Fn() + Send + Sync)>,
    previous: &mut Option<(Arc<RuntimeSnapshot>, Instant)>,
) -> bool {
    let snapshot = state.project(epoch_ms(), home);
    let now = Instant::now();
    let current = previous.as_ref().is_some_and(|(published, at)| {
        published.as_ref() == &snapshot
            && (!matches!(
                snapshot.trusted_session_targets,
                crate::TrustedSessionTargets::Complete(_)
            ) || now.duration_since(*at) < TRUST_REFRESH_INTERVAL)
    });
    if !current {
        let snapshot = Arc::new(snapshot);
        if let Ok(mut slot) = latest.lock() {
            *slot = Some(Arc::clone(&snapshot));
        }
        *previous = Some((snapshot, now));
        if let Some(wake) = wake {
            wake();
        }
        true
    } else {
        false
    }
}

fn interval(duration: Duration) -> time::Interval {
    let mut tick = time::interval(duration);
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    tick
}

fn sample(targets: Vec<LivenessTarget>, state: &RuntimeUsageState) -> ProcessSamples {
    let requests = targets
        .iter()
        .map(|target| RuntimeUsageTarget {
            conversation_id: target.identity.conversation_id.clone(),
            event_id: target.runtime_event_id.clone(),
            process_id: target.identity.process_id,
            expected_start_time_ms: Some(target.identity.source_started_at_ms),
            cwd: Some(target.cwd.clone()),
        })
        .collect();
    targets
        .into_iter()
        .zip(runtime_usage(requests, state))
        .collect()
}

async fn stop_supervisor(supervisor: Option<Child>) {
    if let Some(mut process) = supervisor {
        drop(process.stdin.take());
        if !matches!(
            time::timeout(Duration::from_secs(3), process.wait()).await,
            Ok(Ok(_))
        ) {
            let _ = process.kill().await;
            let _ = process.wait().await;
        }
    }
}

/// Verify the compatible loopback owner before each subscription. The bridge
/// owns ingest authentication and publishes only its verified runtime metadata.
async fn read_bridge(port: u16, updates: mpsc::Sender<BridgeUpdate>) {
    let options = BridgeOptions {
        port,
        request_timeout: Duration::from_secs(2),
        reconnect_min: Duration::from_millis(250),
        reconnect_max: Duration::from_secs(2),
    };
    let Ok(client) = BridgeClient::new(options.clone()) else {
        let _ = updates.send(BridgeUpdate::Warning(String::new())).await;
        let _ = updates
            .send(BridgeUpdate::Connection(BridgeConnection::Disconnected))
            .await;
        return;
    };
    let mut delay = options.reconnect_min;
    loop {
        match probe(port).await {
            BridgeProbe::Healthy => {
                let started = Instant::now();
                read_subscription(&client, &updates).await;
                if started.elapsed() >= options.reconnect_max {
                    delay = options.reconnect_min;
                }
            }
            BridgeProbe::Occupied => {
                if updates
                    .send(BridgeUpdate::Warning(String::new()))
                    .await
                    .is_err()
                {
                    return;
                }
            }
            BridgeProbe::Offline => {}
        }
        if updates
            .send(BridgeUpdate::Connection(BridgeConnection::Disconnected))
            .await
            .is_err()
        {
            return;
        }
        time::sleep(delay).await;
        delay = delay.saturating_mul(2).min(options.reconnect_max);
    }
}

async fn read_subscription(client: &BridgeClient, updates: &mpsc::Sender<BridgeUpdate>) {
    let (sender, mut receiver) = mpsc::channel(16);
    let read = client.run(sender);
    tokio::pin!(read);
    loop {
        tokio::select! {
            _ = &mut read => return,
            update = receiver.recv() => match update {
                Some(BridgeUpdate::Connection(BridgeConnection::Connecting)) => {}
                Some(BridgeUpdate::Connection(BridgeConnection::Disconnected)) | None => return,
                Some(update) => {
                    if updates.send(update).await.is_err() {
                        return;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use halo_store::{LegacyImport, LegacyNativeFiles, SettingKey, Store};
    use serde_json::json;

    use super::*;

    #[test]
    fn clean_import_and_rollback_restore_only_eligible_cache_history() {
        cache_only_migration(false);
    }

    #[test]
    fn interrupted_import_and_rollback_recover_from_durable_state() {
        cache_only_migration(true);
    }

    fn cache_only_migration(interrupt_after_commit: bool) {
        const KEEP: &str = "codex:cache-only-restore";
        const DELETE: &str = "codex:cache-only-remove";
        const SEED_TEXT: &str = "fixture-private-message-must-never-be-persisted";
        let root = tempfile::tempdir().unwrap();
        let config = ResolvedConfig {
            executable: root.path().join("unused-bridge"),
            bridge: BridgeConfig {
                mod_dir: root.path().join("mods"),
                port: 0,
                log_file: root.path().join("unused-events.ndjson"),
            },
            settings_directory: root.path().join("settings"),
            home: None,
            fixture_home: Some(root.path().to_owned()),
        };
        let setup = Store::open(&config.settings_directory).unwrap();
        let now = epoch_ms();
        let imported_cutoff = now - 10_000;
        let fixture_event = |id: &str, scope: &str, at: i64| -> Event {
            serde_json::from_value(json!({
                "version": 2, "id": id,
                "timestamp": chrono::DateTime::from_timestamp_millis(at).unwrap().to_rfc3339(),
                "conversationId": scope,
                "type": "turn_complete",
                "data": {"hookEventName": "Stop", "source": "hook", "message": SEED_TEXT},
            }))
            .unwrap()
        };
        let files = config.settings_directory.join("presence-history.json");
        let cache_ids = |key: &str| {
            let cache: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&files).unwrap()).unwrap();
            assert!(!cache.to_string().contains(SEED_TEXT));
            cache[key]
                .as_array()
                .into_iter()
                .flatten()
                .map(|row| row["id"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>()
        };
        let mut runtime = State::load(&config);
        runtime.model.import(
            vec![
                fixture_event("old-keep", KEEP, now - 40_000),
                fixture_event("old-delete", DELETE, now - 30_000),
            ],
            now,
        );
        runtime.history_dirty = true;
        runtime.flush();
        drop(runtime);
        assert_eq!(cache_ids("events"), ["old-keep", "old-delete"]);
        let mut runtime = State::load(&config);
        assert_eq!(runtime.project(now, None).sessions.len(), 2);

        let export = LegacyImport::decode(
            &serde_json::to_vec(&json!({
                "schemaVersion": 1,
                "values": {
                    (SettingKey::DeletedSessions.as_str()): {
                        (KEEP): imported_cutoff, (DELETE): imported_cutoff,
                    }
                }
            }))
            .unwrap(),
            LegacyNativeFiles::default(),
        )
        .unwrap();
        let imported = setup.import_legacy(0, &export).unwrap();
        if interrupt_after_commit {
            // Drop the worker before it can reload or flush the committed settings.
            drop(runtime);
            assert_eq!(cache_ids("events"), ["old-keep", "old-delete"]);
            runtime = State::load(&config);
        } else {
            assert_eq!(
                runtime.reload_settings(&config.settings_directory),
                SettingsReloadResult::Applied
            );
        }
        assert!(runtime.project(now, None).sessions.is_empty());
        runtime.flush();
        assert!(cache_ids("events").is_empty());
        assert_eq!(cache_ids("deferred"), ["old-keep", "old-delete"]);

        drop(runtime);
        let mut runtime = State::load(&config);
        assert!(runtime.project(now, None).sessions.is_empty());
        runtime.model.import(
            vec![
                fixture_event("new-keep", KEEP, now - 2_000),
                fixture_event("new-delete", DELETE, now - 1_000),
            ],
            now,
        );
        runtime.history_dirty = true;
        let snapshot = runtime.project(now, None);
        let target = snapshot
            .sessions
            .iter()
            .find(|row| row.conversation_id == DELETE)
            .unwrap();
        assert_eq!(
            runtime.history_action(&[HistoryTarget::from(target)], true),
            HistoryResult::Applied
        );
        assert_eq!(cache_ids("events"), ["new-keep"]);
        assert_eq!(cache_ids("deferred"), ["old-keep"]);
        assert_eq!(
            setup.migration_backup().unwrap().unwrap().revision,
            imported.revision - 1
        );

        let revision = setup.snapshot().unwrap().revision;
        let restored = setup.restore_migration_backup(revision).unwrap();
        assert!(
            restored.values[&SettingKey::DeletedSessions]
                .get(KEEP)
                .is_none()
        );
        assert!(restored.values[&SettingKey::DeletedSessions][DELETE].is_i64());
        if interrupt_after_commit {
            drop(runtime);
            assert_eq!(cache_ids("deferred"), ["old-keep"]);
            runtime = State::load(&config);
        } else {
            assert_eq!(
                runtime.reload_settings(&config.settings_directory),
                SettingsReloadResult::Applied
            );
        }
        assert!(setup.migration_backup().unwrap().is_none());
        runtime.model.selected = Some(KEEP.into());
        let recovered = runtime.project(now, None);
        assert_eq!(recovered.sessions.len(), 1);
        assert_eq!(recovered.sessions[0].conversation_id, KEEP);
        assert_eq!(recovered.sessions[0].last_activity_at_ms, now - 2_000);
        assert!(
            recovered
                .detail
                .unwrap()
                .events
                .iter()
                .any(|event| event.id == "old-keep")
        );
        runtime.flush();
        assert_eq!(cache_ids("events"), ["old-keep", "new-keep"]);
        assert!(cache_ids("deferred").is_empty());
        assert!(!config.bridge.log_file.exists());
    }

    #[test]
    fn inconclusive_and_pre_reload_samples_do_not_tombstone() {
        let mut state = State {
            model: Model::default(),
            issues: RuntimeIssues::default(),
            settings: None,
            settings_revision: None,
            settings_refreshed_at: Instant::now(),
            settings_reload_failed: false,
            history: None,
            history_dirty: false,
            deferred_history: Vec::new(),
            reversible_deletions: Cutoffs::new(),
            ended_dirty: false,
            replay_cutoffs: Cutoffs::new(),
        };
        let started_at = 1_700_000_000_000;
        let event: Event = serde_json::from_value(json!({
            "version": 2,
            "id": "working-event",
            "timestamp": chrono::Utc::now().to_rfc3339(),
            "conversationId": "fixture-session",
            "cwd": "/tmp/workspace-fixture",
            "runtime": {"sourcePid": 42, "sourceStartedAtMs": started_at, "sourceKind": "codexHost"},
            "type": "turn_start",
            "data": {"inputCount": 1},
        })).unwrap();
        state.update(BridgeUpdate::Connection(BridgeConnection::Connected));
        state.update(BridgeUpdate::Event(Box::new(event)));
        let mut targets = state.model.liveness_targets(epoch_ms());
        assert_eq!(targets.len(), 1);
        let target = targets.pop().unwrap();
        let result = |status, process_start_time_ms| {
            vec![(
                target.clone(),
                RuntimeUsageSnapshot {
                    conversation_id: target.identity.conversation_id.clone(),
                    process_id: target.identity.process_id,
                    process_start_time_ms,
                    cwd: None,
                    sampled_at_ms: epoch_ms() as u64,
                    status,
                    error: None,
                    host: None,
                    children: None,
                },
            )]
        };
        let submit = |state: &mut State, status, start_time| {
            let batch = state.model.store.liveness_mut().begin_sample();
            state.record_sample(
                batch,
                state.model.ownership.generation(),
                Instant::now(),
                result(status, Some(start_time)),
            );
        };

        submit(&mut state, RuntimeUsageStatus::Ok, started_at);
        for status in [
            RuntimeUsageStatus::Unavailable,
            RuntimeUsageStatus::IdentityMismatch,
            RuntimeUsageStatus::Unsupported,
        ] {
            submit(&mut state, status, started_at + 10_000);
            assert!(!state.model.store.liveness().is_ended(&target.identity));
            assert!(!state.ended_dirty);
        }
        assert!(
            state
                .model
                .project(epoch_ms(), None, state.issues)
                .has_working_activity
        );

        // A positively identified replacement remains terminal.
        submit(&mut state, RuntimeUsageStatus::Ok, started_at + 1);
        assert!(state.model.store.liveness().is_ended(&target.identity));
        assert!(state.ended_dirty);

        let dispatched_before_rollback = Instant::now() - Duration::from_millis(1);
        let batch = state.model.store.liveness_mut().begin_sample();
        state.install_settings(
            &SettingsSnapshot {
                revision: 1,
                ..SettingsSnapshot::default()
            },
            Cutoffs::new(),
        );
        state.record_sample(
            batch,
            state.model.ownership.generation(),
            dispatched_before_rollback,
            result(RuntimeUsageStatus::Missing, None),
        );
        assert!(!state.model.store.liveness().is_ended(&target.identity));
        assert!(!state.ended_dirty);

        let fixture = tempfile::tempdir().unwrap();
        let settings_directory = fixture.path().join("settings");
        std::fs::write(
            &settings_directory,
            b"fixture blocks the settings directory",
        )
        .unwrap();
        let dispatched_before_failure = Instant::now() - Duration::from_millis(1);
        let batch = state.model.store.liveness_mut().begin_sample();
        assert_eq!(
            state.reload_settings(&settings_directory),
            SettingsReloadResult::StorageUnavailable
        );
        state.record_sample(
            batch,
            state.model.ownership.generation(),
            dispatched_before_failure,
            result(RuntimeUsageStatus::Missing, None),
        );
        assert!(!state.model.store.liveness().is_ended(&target.identity));
        let batch = state.model.store.liveness_mut().begin_sample();
        let dispatched_while_failed = Instant::now();
        state.record_sample(
            batch,
            state.model.ownership.generation(),
            dispatched_while_failed,
            result(RuntimeUsageStatus::Missing, None),
        );
        assert!(state.model.store.liveness().is_ended(&target.identity));
        assert!(!state.ended_dirty);

        std::fs::rename(&settings_directory, fixture.path().join("blocked-settings")).unwrap();
        assert_eq!(
            state.reload_settings(&settings_directory),
            SettingsReloadResult::Applied
        );
        state.record_sample(
            batch,
            state.model.ownership.generation(),
            dispatched_while_failed,
            result(RuntimeUsageStatus::Missing, None),
        );
        assert!(!state.model.store.liveness().is_ended(&target.identity));
        assert!(!state.ended_dirty);
        submit(&mut state, RuntimeUsageStatus::Missing, started_at);
        assert!(state.model.store.liveness().is_ended(&target.identity));
    }

    #[test]
    fn publish_invokes_wake_only_when_snapshot_changes() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let mut state = State {
            model: Model::default(),
            issues: RuntimeIssues::default(),
            settings: None,
            settings_revision: None,
            settings_refreshed_at: Instant::now(),
            settings_reload_failed: false,
            history: None,
            history_dirty: false,
            deferred_history: Vec::new(),
            reversible_deletions: Cutoffs::new(),
            ended_dirty: false,
            replay_cutoffs: Cutoffs::new(),
        };
        let latest = Latest::default();
        let wakes = Arc::new(AtomicUsize::new(0));
        let wake_counter = Arc::clone(&wakes);
        let wake = move || {
            wake_counter.fetch_add(1, Ordering::Relaxed);
        };
        let mut previous = None;

        publish(&state, None, &latest, Some(&wake), &mut previous);
        assert_eq!(wakes.load(Ordering::Relaxed), 1);
        assert!(latest.lock().unwrap().take().is_some());

        // Unchanged projection must not wake the UI run loop.
        publish(&state, None, &latest, Some(&wake), &mut previous);
        assert_eq!(wakes.load(Ordering::Relaxed), 1);
        assert!(latest.lock().unwrap().take().is_none());

        // Connection change publishes a fresh snapshot and wakes once.
        state.model.connection = BridgeConnection::Connected;
        publish(&state, None, &latest, Some(&wake), &mut previous);
        assert_eq!(wakes.load(Ordering::Relaxed), 2);
        assert!(latest.lock().unwrap().take().is_some());
    }
}
