//! Shared Agent Halo runtime. Keep a controller for the application lifetime
//! and drain its latest projection on the main run loop.

mod model;
mod ownership;
mod persistence;
mod worker;

use std::{
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
    thread::{self, JoinHandle},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub use halo_core::{
    bridge::BridgeConnection,
    presence::SessionStatus,
    protocol::{BridgeCapabilities, Event, HerdrTarget},
    sessions::{ActivityKind, SessionDetail, SessionSummary},
};
use tokio::sync::{mpsc as async_mpsc, oneshot};

/// A main-run-loop timer can use this interval to drain the latest update.
pub const DRAIN_INTERVAL: Duration = Duration::from_millis(100);
pub const MAX_SESSIONS: usize = 128;

#[derive(Clone)]
pub struct RuntimeConfig {
    bridge_executable: PathBuf,
    source: ConfigSource,
}

#[derive(Clone)]
enum ConfigSource {
    Production { settings_directory: PathBuf },
    Fixture { directory: PathBuf, port: u16 },
}

impl RuntimeConfig {
    /// Pass the absolute path of the bundled halo-bridge executable and the
    /// app's absolute, dedicated halo-store directory. Its parent must exist.
    pub fn production(
        bridge_executable: impl Into<PathBuf>,
        settings_directory: impl Into<PathBuf>,
    ) -> Self {
        Self {
            bridge_executable: bridge_executable.into(),
            source: ConfigSource::Production {
                settings_directory: settings_directory.into(),
            },
        }
    }

    /// Uses an existing fixture directory with an isolated settings directory,
    /// mod directory, event log, and an explicitly chosen loopback port.
    pub fn fixture(
        bridge_executable: impl Into<PathBuf>,
        directory: impl Into<PathBuf>,
        port: u16,
    ) -> Self {
        Self {
            bridge_executable: bridge_executable.into(),
            source: ConfigSource::Fixture {
                directory: directory.into(),
                port,
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotchProjection {
    pub status: SessionStatus,
    pub activity: ActivityKind,
    pub conversation_id: Option<String>,
    /// Changes when a different activity should trigger an animation.
    pub replay_id: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RuntimeIssues {
    pub supervisor_unavailable: bool,
    pub bridge_data_unavailable: bool,
    pub settings_unavailable: bool,
    pub history_unavailable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeSnapshot {
    pub connection: BridgeConnection,
    pub capabilities: BridgeCapabilities,
    pub sessions: Vec<SessionSummary>,
    pub detail: Option<SessionDetail>,
    pub recent: Vec<Event>,
    pub trusted_session_targets: TrustedSessionTargets,
    /// Deny-only process claims from bridge lifecycle records. These are
    /// never session identities or evidence that ownership is complete.
    pub protected_bridge_hosts: Vec<ProtectedBridgeHost>,
    pub notch: NotchProjection,
    /// Live working activity independent of the winning notch signal. Use it
    /// as the Agent-mode input for both display and system keep-awake.
    pub has_working_activity: bool,
    pub issues: RuntimeIssues,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrustedSessionTargets {
    Unknown,
    Complete(Vec<TrustedSessionTarget>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct ProtectedBridgeHost {
    pub process_id: i32,
    pub source_started_at_ms: u64,
}

impl ProtectedBridgeHost {
    pub fn matches_process(self, process_id: i32, started_at_ms: u64) -> bool {
        self.process_id == process_id
            && self.source_started_at_ms.abs_diff(started_at_ms)
                <= halo_core::liveness::PROCESS_START_TOLERANCE_MS
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedSessionTarget {
    pub conversation_id: String,
    pub event_id: String,
    pub process_id: i32,
    pub started_at_ms: u64,
    pub cwd: String,
    pub project: String,
    pub source_kind: String,
    pub herdr: Option<HerdrTarget>,
    pub last_activity_ms: u64,
    pub quiet: bool,
}

impl RuntimeSnapshot {
    pub fn trusted_session_target(&self, conversation_id: &str) -> Option<&TrustedSessionTarget> {
        let TrustedSessionTargets::Complete(targets) = &self.trusted_session_targets else {
            return None;
        };
        if !self
            .sessions
            .iter()
            .any(|row| row.conversation_id == conversation_id)
        {
            return None;
        }
        targets
            .iter()
            .find(|target| target.conversation_id == conversation_id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryTarget {
    pub conversation_id: String,
    pub last_activity_at_ms: i64,
    pub status: SessionStatus,
}

impl From<&SessionSummary> for HistoryTarget {
    fn from(row: &SessionSummary) -> Self {
        Self {
            conversation_id: row.conversation_id.clone(),
            last_activity_at_ms: row.last_activity_at_ms,
            status: row.status,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryResult {
    Applied,
    /// At least one row disappeared or changed after confirmation.
    Stale,
    StorageUnavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsReloadResult {
    Applied,
    StorageUnavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmitError {
    Busy,
    Stopped,
    InvalidTargets,
}

type Latest = Arc<Mutex<Option<Arc<RuntimeSnapshot>>>>;
pub(crate) type Wake = Arc<dyn Fn() + Send + Sync>;

enum Command {
    Select(Option<String>),
    ReloadSettings(mpsc::SyncSender<SettingsReloadResult>),
    History {
        delete: bool,
        targets: Vec<HistoryTarget>,
        reply: mpsc::SyncSender<HistoryResult>,
    },
}

pub struct RuntimeController {
    commands: async_mpsc::Sender<Command>,
    latest: Latest,
    stop: Option<oneshot::Sender<()>>,
    worker: Option<JoinHandle<()>>,
}

impl RuntimeController {
    /// Starts the worker and returns immediately. Configuration and startup
    /// failures are surfaced in the projection's issues.
    pub fn start(config: RuntimeConfig) -> io::Result<Self> {
        Self::start_inner(config, None)
    }

    /// Starts the worker with a nonblocking wakeup callback invoked whenever a
    /// new snapshot is published, allowing UI run loops to drain immediately
    /// without waiting for `DRAIN_INTERVAL`.
    pub fn start_with_wake(
        config: RuntimeConfig,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> io::Result<Self> {
        Self::start_inner(config, Some(Arc::new(wake)))
    }

    fn start_inner(config: RuntimeConfig, wake: Option<Wake>) -> io::Result<Self> {
        if !config.bridge_executable.is_absolute()
            || match &config.source {
                ConfigSource::Production { settings_directory } => {
                    !settings_directory.is_absolute()
                }
                ConfigSource::Fixture { directory, port } => {
                    !directory.is_absolute() || *port == 0 || *port == halo_bridge::DEFAULT_PORT
                }
            }
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid runtime paths or fixture port",
            ));
        }
        let (commands, requests) = async_mpsc::channel(32);
        let latest = Latest::default();
        let (stop, stopped) = oneshot::channel();
        let worker = {
            let latest = Arc::clone(&latest);
            thread::Builder::new()
                .name("halo-runtime".into())
                .spawn(move || worker::run(config, requests, latest, wake, stopped))?
        };
        Ok(Self {
            commands,
            latest,
            stop: Some(stop),
            worker: Some(worker),
        })
    }

    /// Take the latest changed snapshot. Intermediate snapshots coalesce while
    /// the main loop is busy. This method performs no blocking I/O or locking.
    pub fn drain(&self) -> Option<Arc<RuntimeSnapshot>> {
        self.latest.try_lock().ok()?.take()
    }

    pub fn select_session(&self, conversation_id: Option<String>) -> Result<(), SubmitError> {
        if conversation_id
            .as_ref()
            .is_some_and(|id| !valid_session_id(id))
        {
            return Err(SubmitError::InvalidTargets);
        }
        self.submit(Command::Select(conversation_id))
    }

    /// Queue a refresh after Setup commits an import or rollback. Poll the
    /// receipt with try_recv. Relaxed cutoffs can backfill from bridge replay
    /// asynchronously after the settings projection has been published.
    pub fn reload_settings(&self) -> Result<mpsc::Receiver<SettingsReloadResult>, SubmitError> {
        let (reply, result) = mpsc::sync_channel(1);
        self.submit(Command::ReloadSettings(reply))?;
        Ok(result)
    }

    /// Dismiss a confirmed selection of completed rows. A row, group, or all
    /// visible completions can be submitted in the same atomic operation.
    pub fn dismiss_completed(
        &self,
        targets: Vec<HistoryTarget>,
    ) -> Result<mpsc::Receiver<HistoryResult>, SubmitError> {
        self.history(false, targets)
    }

    /// Delete confirmed local session history through the selected cutoff.
    pub fn delete_history(
        &self,
        targets: Vec<HistoryTarget>,
    ) -> Result<mpsc::Receiver<HistoryResult>, SubmitError> {
        self.history(true, targets)
    }

    fn history(
        &self,
        delete: bool,
        targets: Vec<HistoryTarget>,
    ) -> Result<mpsc::Receiver<HistoryResult>, SubmitError> {
        if targets.is_empty()
            || targets.len() > MAX_SESSIONS
            || targets
                .iter()
                .any(|target| !valid_session_id(&target.conversation_id))
        {
            return Err(SubmitError::InvalidTargets);
        }
        let (reply, result) = mpsc::sync_channel(1);
        self.submit(Command::History {
            delete,
            targets,
            reply,
        })?;
        Ok(result)
    }

    fn submit(&self, command: Command) -> Result<(), SubmitError> {
        if self.stop.is_none() {
            return Err(SubmitError::Stopped);
        }
        self.commands
            .try_send(command)
            .map_err(|error| match error {
                async_mpsc::error::TrySendError::Full(_) => SubmitError::Busy,
                async_mpsc::error::TrySendError::Closed(_) => SubmitError::Stopped,
            })
    }

    /// Nonblocking. Continue the AppKit termination handshake until
    /// is_stopped reports that the worker has reaped the bridge supervisor.
    pub fn request_shutdown(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
    }

    pub fn is_stopped(&self) -> bool {
        self.worker.as_ref().is_none_or(JoinHandle::is_finished)
    }

    /// Request shutdown and wait for completion. Call off the main thread.
    pub fn shutdown_and_wait(mut self) -> thread::Result<()> {
        self.request_shutdown();
        self.worker.take().map_or(Ok(()), JoinHandle::join)
    }
}

impl Drop for RuntimeController {
    fn drop(&mut self) {
        self.request_shutdown();
    }
}

fn valid_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.encode_utf16().count() <= 2048
        && !id.chars().any(char::is_control)
        && !matches!(id, "__proto__" | "constructor" | "prototype")
}

fn epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_millis().min(i64::MAX as u128) as i64)
}

fn fixture_path(root: &Path, leaf: &str) -> io::Result<PathBuf> {
    let path = root.join(leaf);
    if path
        .symlink_metadata()
        .is_ok_and(|metadata| metadata.file_type().is_symlink())
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "fixture path is a symlink",
        ));
    }
    Ok(path)
}
