use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

pub const BATTERY_SLEEP_PREFERENCE_FILE: &str = "battery-sleep-preference.json";
pub const DEFAULT_BATTERY_SLEEP_THRESHOLD_PERCENT: u8 = 10;
pub const CRITICAL_BATTERY_PERCENT: u8 = 15;
const ARM_GUARD_FILE: &str = "battery-sleep-arm-in-progress";
const CRITICAL_EPISODE_FILE: &str = "critical-battery-episode.json";
const ARM_INTERRUPTED: &str = "A battery sleep arm was interrupted. Save Off before arming again";
const SLEEP_EVIDENCE_RETRIES: u8 = 3;

fn default_threshold_percent() -> u8 {
    DEFAULT_BATTERY_SLEEP_THRESHOLD_PERCENT
}

fn validate_threshold_percent(value: u8) -> Result<u8, String> {
    if (1..=100).contains(&value) {
        Ok(value)
    } else {
        Err("Sleep threshold must be a whole percentage from 1 to 100".to_string())
    }
}

fn deserialize_threshold_percent<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<u8, D::Error> {
    validate_threshold_percent(u8::deserialize(deserializer)?).map_err(serde::de::Error::custom)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatteryStatus {
    pub is_battery_powered: bool,
    pub percentage: u8,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct BatterySleepStatus {
    pub supported: bool,
    pub armed: bool,
    pub threshold_percent: u8,
    pub error: Option<String>,
    pub battery_level: Option<u8>,
    pub is_battery_powered: Option<bool>,
    #[serde(default)]
    pub waiting_for_recharge: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct BatterySleepPreference {
    pub armed: bool,
    #[serde(
        default = "default_threshold_percent",
        deserialize_with = "deserialize_threshold_percent"
    )]
    pub threshold_percent: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    prepared_arm: Option<bool>,
}

impl Default for BatterySleepPreference {
    fn default() -> Self {
        Self {
            armed: false,
            threshold_percent: default_threshold_percent(),
            prepared_arm: None,
        }
    }
}

pub trait PowerSourceProvider: Send + Sync {
    fn query_power_status(&self) -> Result<Option<BatteryStatus>, String>;
}

pub trait SleepRequester: Send + Sync {
    fn has_sleep_override(&self) -> bool {
        false
    }

    fn prepare_sleep(&self) -> bool {
        true
    }

    fn sleep_epoch(&self) -> Option<(i64, i32)> {
        Some((0, 0))
    }

    fn sleep_clocks(&self) -> Option<SleepClocks> {
        None
    }

    fn schedule_retry(&self, _callback: Box<dyn FnOnce() + Send>) {}

    fn request_sleep(&self) -> Result<(), String>;
}

pub trait PreferenceStore: Send + Sync {
    fn read_armed(&self) -> Result<bool, String>;
    fn arm(&self) -> Result<Option<String>, String>;
    fn disarm(&self) -> Result<(), String>;
    fn read_threshold(&self) -> Result<u8, String>;
    fn write_threshold(&self, threshold_percent: u8) -> Result<(), String>;

    fn read_critical_episode(&self) -> Result<CriticalEpisode, String> {
        Ok(CriticalEpisode::Ready)
    }

    fn write_critical_episode(&self, _episode: CriticalEpisode) -> Result<(), String> {
        Ok(())
    }
}

pub trait NotificationController: Send + Sync {
    fn start(&self, callback: Arc<dyn Fn() + Send + Sync + 'static>) -> Result<(), String>;
    fn stop(&self);
}

pub struct DiskPreferenceStore {
    path: PathBuf,
    arm_guard: PathBuf,
    critical_episode: PathBuf,
    #[cfg(test)]
    inject_error: Option<InjectWriteError>,
}

#[cfg(test)]
#[derive(Clone, Copy)]
enum WriteStage {
    Replace,
    DirectorySync,
}

#[cfg(test)]
type InjectWriteError = fn(WriteStage, &Path, &[u8]) -> std::io::Result<()>;

impl DiskPreferenceStore {
    pub fn new(config_dir: &Path) -> Self {
        Self {
            path: config_dir.join(BATTERY_SLEEP_PREFERENCE_FILE),
            arm_guard: config_dir.join(ARM_GUARD_FILE),
            critical_episode: config_dir.join(CRITICAL_EPISODE_FILE),
            #[cfg(test)]
            inject_error: None,
        }
    }

    fn read_preference(&self) -> Result<BatterySleepPreference, String> {
        match fs::read_to_string(&self.path) {
            Ok(contents) => serde_json::from_str(&contents)
                .map_err(|e| format!("Failed to parse battery sleep preference: {e}")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                Ok(BatterySleepPreference::default())
            }
            Err(e) => Err(format!("Failed to read battery sleep preference: {e}")),
        }
    }
}

impl PreferenceStore for DiskPreferenceStore {
    fn read_critical_episode(&self) -> Result<CriticalEpisode, String> {
        let mut options = fs::OpenOptions::new();
        options.read(true);
        #[cfg(target_os = "macos")]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let file = match options.open(&self.critical_episode) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(CriticalEpisode::Ready);
            }
            Err(error) => {
                return Err(format!(
                    "Could not open critical battery sleep state: {error}"
                ));
            }
        };
        if !file.metadata().is_ok_and(|metadata| metadata.is_file()) {
            return Err("Critical battery sleep state is not a regular file".to_string());
        }
        let mut contents = Vec::new();
        file.take(513)
            .read_to_end(&mut contents)
            .map_err(|error| format!("Could not read critical battery sleep state: {error}"))?;
        if contents.len() > 512 {
            return Err("Critical battery sleep state is too large".to_string());
        }
        serde_json::from_slice(&contents)
            .map_err(|error| format!("Could not read critical battery sleep state: {error}"))
    }

    fn write_critical_episode(&self, episode: CriticalEpisode) -> Result<(), String> {
        let contents = serde_json::to_vec(&episode)
            .map_err(|error| format!("Could not encode critical battery sleep state: {error}"))?;
        self.write_synced(&self.critical_episode, &contents)
            .map_err(|error| format!("Could not save critical battery sleep state: {error}"))
    }

    fn read_armed(&self) -> Result<bool, String> {
        match fs::symlink_metadata(&self.arm_guard) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let preference = self.read_preference()?;
                Ok(preference.armed || preference.prepared_arm == Some(true))
            }
            Ok(_) => Err(ARM_INTERRUPTED.to_owned()),
            Err(error) => Err(format!("Could not verify saved battery sleep arm: {error}")),
        }
    }

    fn arm(&self) -> Result<Option<String>, String> {
        if self.read_armed()? {
            return Ok(None);
        }
        let threshold_percent = self.read_threshold()?;
        self.write_synced(&self.arm_guard, b"arm in progress\n")?;

        // Keep the legacy flag Off until both the staged preference and its
        // protection against restart have been synced. A failed rollback may
        // leave this record in place. Only a missing guard authorizes resuming it.
        let prepared = BatterySleepPreference {
            armed: false,
            threshold_percent,
            prepared_arm: Some(true),
        };
        if let Err(error) = self.write_preference(&prepared) {
            return Err(self.rollback_failed_arm(error));
        }
        if let Err(error) = fs::remove_file(&self.arm_guard) {
            return Err(self.rollback_failed_arm(format!("Failed to commit saved arm: {error}")));
        }

        // Once the guard is unlinked, the durable prepared record is authorized.
        // Publish the compatible record and sync the directory (including the
        // unlink). On a sync error, reporting a failed arm would be misleading
        // because the unlink may already be durable. Keep monitoring and report
        // any uncertainty about restoring it after restart.
        let committed = BatterySleepPreference {
            armed: true,
            threshold_percent,
            prepared_arm: None,
        };
        match self.write_preference(&committed) {
            Ok(()) => Ok(None),
            Err(error) => {
                let warning = match self.sync_config_dir() {
                    Ok(()) => {
                        format!("Battery sleep is armed. Legacy preference update failed: {error}")
                    }
                    Err(sync_error) => format!(
                        "Battery sleep is armed. Restart persistence could not be confirmed: {error}. {sync_error}"
                    ),
                };
                Ok(Some(warning))
            }
        }
    }

    fn disarm(&self) -> Result<(), String> {
        self.write_threshold(self.read_threshold()?)
    }

    fn read_threshold(&self) -> Result<u8, String> {
        Ok(self.read_preference()?.threshold_percent)
    }

    fn write_threshold(&self, threshold_percent: u8) -> Result<(), String> {
        let pref = BatterySleepPreference {
            armed: false, // Threshold editing is an explicit Off-only operation.
            threshold_percent: validate_threshold_percent(threshold_percent)?,
            prepared_arm: None,
        };
        self.write_preference(&pref)?;
        // Remove the guard only after the replacement is durably Off.
        match fs::remove_file(&self.arm_guard) {
            Ok(()) => self.sync_config_dir(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(format!(
                "Could not clear the interrupted battery sleep arm: {error}"
            )),
        }
    }
}

impl DiskPreferenceStore {
    fn rollback_failed_arm(&self, error: String) -> String {
        match self.disarm() {
            Ok(()) => format!("{error}. Saved battery sleep is Off"),
            Err(rollback) => format!("{error}. {ARM_INTERRUPTED}: {rollback}"),
        }
    }

    fn sync_config_dir(&self) -> Result<(), String> {
        let parent = self.path.parent().ok_or("Invalid preference path")?;
        fs::File::open(parent)
            .and_then(|dir| dir.sync_all())
            .map_err(|error| format!("Failed to sync config dir: {error}"))
    }

    fn write_preference(&self, pref: &BatterySleepPreference) -> Result<(), String> {
        let contents = serde_json::to_vec_pretty(pref)
            .map_err(|e| format!("Failed to serialize preference: {e}"))?;
        self.write_synced(&self.path, &contents)
    }

    fn write_synced(&self, path: &Path, contents: &[u8]) -> Result<(), String> {
        let parent = path
            .parent()
            .ok_or_else(|| "Invalid preference path".to_string())?;
        fs::create_dir_all(parent).map_err(|e| format!("Failed to create config dir: {e}"))?;

        let mut file = tempfile::NamedTempFile::new_in(parent)
            .map_err(|e| format!("Failed to create temporary preference: {e}"))?;
        file.write_all(contents)
            .map_err(|e| format!("Failed to write temporary preference: {e}"))?;

        file.as_file()
            .sync_all()
            .map_err(|e| format!("Failed to sync temporary preference: {e}"))?;

        // Open before mutation so an open failure cannot replace the preference.
        let parent_dir = fs::File::open(parent)
            .map_err(|e| format!("Failed to open config dir for sync: {e}"))?;

        #[cfg(test)]
        if let Some(inject) = self.inject_error {
            inject(WriteStage::Replace, path, contents)
                .map_err(|e| format!("Failed to save preference: {e}"))?;
        }
        file.persist(path)
            .map_err(|e| format!("Failed to save preference: {e}"))?;

        #[cfg(test)]
        if let Some(inject) = self.inject_error {
            inject(WriteStage::DirectorySync, path, contents)
                .map_err(|e| format!("Failed to sync config dir: {e}"))?;
        }
        parent_dir
            .sync_all()
            .map_err(|e| format!("Failed to sync config dir: {e}"))?;

        Ok(())
    }
}

pub struct BatterySleepEngine {
    op_mutex: Mutex<()>,
    inner: Mutex<BatterySleepEngineInner>,
    power_provider: Arc<dyn PowerSourceProvider>,
    sleep_requester: Arc<dyn SleepRequester>,
    preference_store: Arc<dyn PreferenceStore>,
    notification_controller: Arc<dyn NotificationController>,
    emitter: Arc<dyn Fn(BatterySleepStatus) + Send + Sync + 'static>,
}

#[derive(Debug)]
struct BatterySleepEngineInner {
    armed: bool,
    threshold_percent: u8,
    threshold_save_uncertain: bool,
    monitoring: bool,
    last_supported: bool,
    critical_episode: CriticalEpisode,
    pending: Option<PendingSleep>,
    error: Option<String>,
    critical_error: Option<String>,
    power_error: Option<String>,
    sleep_error: Option<String>,
}

#[derive(Debug)]
struct PendingSleep {
    custom_threshold: Option<u8>,
    restoration: SleepEvidence,
    restoration_state: RestorationState,
    evidence_retries: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RestorationState {
    NotNeeded,
    Pending,
    Complete,
}

/// Machine-local runtime state. This is stored separately from the optional preference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CriticalEpisode {
    Ready,
    Restoring(SleepEvidence),
    RecoveredDuringRestore(SleepEvidence),
    Requesting(SleepEvidence),
    Handled,
}

impl CriticalEpisode {
    fn sleep_evidence(self) -> Option<SleepEvidence> {
        if let Self::Requesting(evidence) = self {
            Some(evidence)
        } else {
            self.restoration_evidence()
        }
    }

    fn restoration_evidence(self) -> Option<SleepEvidence> {
        match self {
            Self::Restoring(evidence) | Self::RecoveredDuringRestore(evidence) => Some(evidence),
            _ => None,
        }
    }

    fn recovery_evidence(self) -> Option<SleepEvidence> {
        if let Self::RecoveredDuringRestore(evidence) = self {
            Some(evidence)
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SleepEvidence {
    epoch: Option<(i64, i32)>,
    observed_at: Option<(i64, i32)>,
    #[serde(default)]
    clocks: Option<SleepClocks>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SleepClocks {
    boot: [u8; 16],
    continuous_ns: u64,
    awake_ns: u64,
}

impl SleepClocks {
    fn suspended_since(self, before: Self) -> Option<bool> {
        let continuous = self.continuous_ns.checked_sub(before.continuous_ns)?;
        let awake = self.awake_ns.checked_sub(before.awake_ns)?;
        // Allow for clock sampling jitter when comparing elapsed intervals.
        Some(continuous.saturating_sub(awake) >= 250_000_000)
    }
}

impl SleepEvidence {
    fn capture(requester: &dyn SleepRequester) -> Self {
        let observed_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|time| {
                Some((
                    i64::try_from(time.as_secs()).ok()?,
                    time.subsec_micros() as i32,
                ))
            });
        Self {
            epoch: requester
                .sleep_epoch()
                .filter(|&(seconds, micros)| seconds >= 0 && (0..1_000_000).contains(&micros)),
            observed_at,
            clocks: requester.sleep_clocks(),
        }
    }

    fn slept_since(self, current: Self) -> Option<bool> {
        let suspended = match (self.clocks, current.clocks) {
            (Some(before), Some(after)) if before.boot != after.boot => return Some(false),
            (Some(before), Some(after)) => after.suspended_since(before),
            _ => None,
        };
        if suspended == Some(true) {
            return suspended;
        }
        // An equal or reset kernel timestamp does not establish a new sleep.
        let timestamp = current
            .epoch
            .zip(self.epoch.or(self.observed_at))
            .map(|(after, before)| after > before);
        timestamp.or(suspended)
    }
}

impl Default for BatterySleepEngineInner {
    fn default() -> Self {
        Self {
            armed: false,
            threshold_percent: default_threshold_percent(),
            threshold_save_uncertain: false,
            monitoring: false,
            last_supported: false,
            critical_episode: CriticalEpisode::Ready,
            pending: None,
            error: None,
            critical_error: None,
            power_error: None,
            sleep_error: None,
        }
    }
}

impl BatterySleepEngine {
    pub fn new(
        power_provider: Arc<dyn PowerSourceProvider>,
        sleep_requester: Arc<dyn SleepRequester>,
        preference_store: Arc<dyn PreferenceStore>,
        notification_controller: Arc<dyn NotificationController>,
        emitter: Arc<dyn Fn(BatterySleepStatus) + Send + Sync + 'static>,
    ) -> Arc<Self> {
        let engine = Arc::new(Self {
            op_mutex: Mutex::new(()),
            inner: Mutex::new(BatterySleepEngineInner::default()),
            power_provider,
            sleep_requester,
            preference_store,
            notification_controller,
            emitter,
        });

        engine.initialize();
        engine
    }

    fn initialize(self: &Arc<Self>) {
        let _op = self.op_mutex.lock().unwrap_or_else(|e| e.into_inner());
        let saved = self
            .preference_store
            .read_threshold()
            .and_then(validate_threshold_percent)
            .map(|threshold| (threshold, self.preference_store.read_armed()));
        let armed_pref = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            match self.preference_store.read_critical_episode() {
                Ok(episode) => inner.critical_episode = episode,
                Err(error) => inner.critical_error = Some(error),
            }
            let armed = saved.and_then(|(threshold, armed)| {
                inner.threshold_percent = threshold;
                armed
            });
            match armed {
                Ok(armed) => inner.armed = armed,
                Err(error) => inner.error = Some(error),
            }
            inner.armed
        };
        let _ = self.start_monitoring_locked(armed_pref);
        self.check_power_locked();
    }

    fn start_monitoring_locked(self: &Arc<Self>, was_saved_armed: bool) -> Result<(), String> {
        if self
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .monitoring
        {
            return Ok(());
        }
        let weak = Arc::downgrade(self);
        if let Err(error) = self.notification_controller.start(Arc::new(move || {
            if let Some(engine) = weak.upgrade() {
                engine.handle_power_change();
            }
        })) {
            return Err(self.report_monitor_start_failure(error, was_saved_armed));
        }
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .monitoring = true;
        Ok(())
    }

    fn get_status_locked(&self) -> BatterySleepStatus {
        let (armed, threshold_percent, error, waiting_for_recharge) = {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let error = inner
                .sleep_error
                .as_ref()
                .or(inner.critical_error.as_ref())
                .or(inner.error.as_ref())
                .or(inner.power_error.as_ref());
            (
                inner.armed,
                inner.threshold_percent,
                error.cloned(),
                inner.armed && inner.critical_episode == CriticalEpisode::Handled,
            )
        };
        let power_res = self.power_provider.query_power_status();
        let (supported, battery_level, is_battery_powered) = match power_res {
            Ok(Some(status)) => (
                true,
                Some(status.percentage),
                Some(status.is_battery_powered),
            ),
            Ok(None) => (false, None, None),
            Err(_) => (false, None, None),
        };

        BatterySleepStatus {
            supported,
            armed,
            threshold_percent,
            error,
            battery_level,
            is_battery_powered,
            waiting_for_recharge,
        }
    }

    pub fn get_status(&self) -> BatterySleepStatus {
        let _op = self.op_mutex.lock().unwrap_or_else(|e| e.into_inner());
        self.get_status_locked()
    }

    pub fn set_threshold(&self, threshold_percent: u8) -> Result<BatterySleepStatus, String> {
        let _op = self.op_mutex.lock().unwrap_or_else(|e| e.into_inner());
        let threshold_percent = validate_threshold_percent(threshold_percent)?;
        {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if inner.pending.is_some() {
                return Err("Wait for normal sleep to be restored".to_string());
            }
            if inner.armed {
                return Err("Turn sleep monitoring Off before changing its threshold".to_string());
            }
        }
        // Save the same native preference owner first. Editing never arms or sleeps.
        if let Err(error) = self.preference_store.write_threshold(threshold_percent) {
            {
                let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                // Rename may have succeeded before directory sync failed. Never
                // arm against the old displayed value while disk may hold a new one.
                inner.threshold_save_uncertain = true;
                inner.error = Some(format!(
                    "Threshold save failed; save again before arming: {error}"
                ));
            }
            (self.emitter)(self.get_status_locked());
            return Err(format!(
                "Threshold save failed; save again before arming: {error}"
            ));
        }
        {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.threshold_percent = threshold_percent;
            inner.threshold_save_uncertain = false;
            inner.error = None;
            if inner.critical_episode != CriticalEpisode::Handled {
                inner.sleep_error = None;
            }
        }
        let status = self.get_status_locked();
        (self.emitter)(status.clone());
        Ok(status)
    }

    pub fn set_armed(
        self: &Arc<Self>,
        requested_armed: bool,
    ) -> Result<BatterySleepStatus, String> {
        let _op = self.op_mutex.lock().unwrap_or_else(|e| e.into_inner());

        if !requested_armed {
            // Disarming the optional rule also works when the power source is unknown.
            self.preference_store.disarm()?;
            {
                let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                inner.armed = false;
                if let Some(pending) = &mut inner.pending {
                    pending.custom_threshold = None;
                } else if inner.critical_episode != CriticalEpisode::Handled {
                    inner.sleep_error = None;
                }
                inner.error = None;
            }
            let status = self.get_status_locked();
            (self.emitter)(status.clone());
            return Ok(status);
        }

        // Do not allow an ambiguous failed threshold save to be followed by ON.
        {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if inner.pending.is_some() {
                return Err("Wait for normal sleep to be restored".to_string());
            }
            if inner.threshold_save_uncertain {
                return Err(
                    "Save the threshold successfully before arming sleep monitoring".to_string(),
                );
            }
            if self.preference_store.read_threshold()? != inner.threshold_percent {
                return Err(
                    "Saved threshold changed; reload or save it again before arming".to_string(),
                );
            }
        }

        if self.power_provider.query_power_status()?.is_none() {
            return Err(
                "Battery sleep is only supported on battery-equipped macOS devices".to_string(),
            );
        }

        if self.inner.lock().unwrap_or_else(|e| e.into_inner()).armed {
            self.check_power_locked();
            return Ok(self.get_status_locked());
        }

        let was_saved_armed = match self.preference_store.read_armed() {
            Ok(armed) => armed,
            Err(error) => return Err(self.report_arm_failure(error)),
        };
        self.start_monitoring_locked(was_saved_armed)?;

        let warning = match self.preference_store.arm() {
            Ok(warning) => warning,
            Err(error) => {
                return Err(
                    self.report_arm_failure(format!("Failed to persist armed state: {error}"))
                );
            }
        };
        {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.armed = true;
            inner.error = warning;
            if inner.critical_episode != CriticalEpisode::Handled {
                inner.sleep_error = None;
            }
        }
        self.check_power_locked();
        let status = self.get_status_locked();
        (self.emitter)(status.clone());
        Ok(status)
    }

    fn report_monitor_start_failure(&self, error: String, was_saved_armed: bool) -> String {
        let mut message = format!("Failed to start power notifications: {error}");
        if was_saved_armed && let Err(error) = self.preference_store.disarm() {
            message.push_str(&format!(". Could not confirm saved Off: {error}"));
        }
        self.report_arm_failure(message)
    }

    fn report_arm_failure(&self, error: String) -> String {
        {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.armed = false;
            inner.error = Some(error.clone());
        }
        (self.emitter)(self.get_status_locked());
        error
    }

    pub fn handle_power_change(self: &Arc<Self>) {
        let _op = self.op_mutex.lock().unwrap_or_else(|e| e.into_inner());
        self.check_power_locked();
    }

    fn critical_episode_locked(&self) -> CriticalEpisode {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .critical_episode
    }

    fn set_critical_episode_locked(&self, episode: CriticalEpisode) -> bool {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let state_changed = inner.critical_episode != episode;
        if !state_changed && inner.critical_error.is_none() {
            return false;
        }
        if inner.critical_episode == CriticalEpisode::Handled && episode == CriticalEpisode::Ready {
            inner.sleep_error = None;
        }
        inner.critical_episode = episode;
        let error = self.preference_store.write_critical_episode(episode).err();
        let error_changed = inner.critical_error != error;
        inner.critical_error = error;
        state_changed || error_changed
    }

    fn finish_ineligible_episode_locked(
        &self,
        episode: CriticalEpisode,
        power: Option<BatteryStatus>,
        now: SleepEvidence,
    ) {
        // Once the sequence ends, its evidence cannot count a later sleep on AC.
        let still_low = power.is_none_or(|power| power.percentage <= CRITICAL_BATTERY_PERCENT);
        let handled = still_low
            && episode
                .sleep_evidence()
                .is_some_and(|evidence| evidence.slept_since(now) == Some(true));
        self.set_critical_episode_locked(if handled {
            CriticalEpisode::Handled
        } else {
            CriticalEpisode::Ready
        });
    }

    fn observe_power_locked(&self) -> (Option<BatteryStatus>, bool) {
        let reading = self.power_provider.query_power_status();
        let error = reading
            .as_ref()
            .err()
            .map(|error| format!("Failed to query power status: {error}"));
        let power = reading.ok().flatten();
        let (mut changed, episode, restoration) = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let changed = inner.power_error != error || inner.last_supported != power.is_some();
            inner.power_error = error;
            inner.last_supported = power.is_some();
            (
                changed,
                inner.critical_episode,
                match &inner.pending {
                    Some(pending) => (pending.restoration_state == RestorationState::Pending)
                        .then_some(pending.restoration),
                    None => inner.critical_episode.restoration_evidence(),
                },
            )
        };
        if let Some(power) = power {
            if power.percentage > CRITICAL_BATTERY_PERCENT {
                let recovered = if restoration.is_some() {
                    // Capture the recharge, before critical charge can put the Mac
                    // to sleep ahead of the next power-source callback.
                    let now = SleepEvidence::capture(self.sleep_requester.as_ref());
                    match episode {
                        CriticalEpisode::RecoveredDuringRestore(previous)
                            if previous.slept_since(now) != Some(true) =>
                        {
                            episode
                        }
                        _ => CriticalEpisode::RecoveredDuringRestore(now),
                    }
                } else {
                    CriticalEpisode::Ready
                };
                changed |= self.set_critical_episode_locked(recovered);
            } else if power.is_battery_powered
                && episode == CriticalEpisode::Ready
                && let Some(evidence) = restoration
            {
                changed |= self.set_critical_episode_locked(CriticalEpisode::Restoring(evidence));
            } else if episode != CriticalEpisode::Ready {
                changed |= self.set_critical_episode_locked(episode);
            }
        }
        (power, changed)
    }

    fn armed_threshold_locked(&self, power: Option<BatteryStatus>) -> Option<u8> {
        let power = power.filter(|power| power.is_battery_powered)?;
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        (inner.armed
            && inner.critical_episode != CriticalEpisode::Handled
            && power.percentage < inner.threshold_percent)
            .then_some(inner.threshold_percent)
    }

    fn is_below_threshold_on_battery(&self, threshold: u8) -> bool {
        matches!(self.power_provider.query_power_status(), Ok(Some(power))
            if power.is_battery_powered && power.percentage < threshold)
    }

    fn consume_optional_rule_locked(&self, threshold: u8) -> Option<u8> {
        if !self.is_below_threshold_on_battery(threshold) {
            return None;
        }
        let result = self.preference_store.disarm();
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match result {
            Ok(()) => {
                inner.armed = false;
                inner.error = None;
                Some(threshold)
            }
            Err(error) => {
                inner.error = Some(format!("Persistence failure disarming sleep: {error}"));
                None
            }
        }
    }

    fn check_power_locked(self: &Arc<Self>) {
        let (power, changed) = self.observe_power_locked();
        if changed {
            (self.emitter)(self.get_status_locked());
        }
        let episode = {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if inner.pending.is_some() {
                return;
            }
            inner.critical_episode
        };
        let critical = power.is_some_and(|power| {
            power.is_battery_powered && power.percentage <= CRITICAL_BATTERY_PERCENT
        });
        let custom_threshold = self.armed_threshold_locked(power);
        let saved_restoration = episode.restoration_evidence();
        if !critical && custom_threshold.is_none() && saved_restoration.is_none() {
            if matches!(episode, CriticalEpisode::Requesting(_))
                && power.is_some_and(|power| !power.is_battery_powered)
            {
                let now = SleepEvidence::capture(self.sleep_requester.as_ref());
                self.finish_ineligible_episode_locked(episode, power, now);
                (self.emitter)(self.get_status_locked());
            }
            return;
        }
        let has_override = self.sleep_requester.has_sleep_override();
        // Unplugging can end a new override enabled on AC in a handled low-charge episode.
        let needs_floor = critical && (episode != CriticalEpisode::Handled || has_override);
        let restoration = saved_restoration
            .unwrap_or_else(|| SleepEvidence::capture(self.sleep_requester.as_ref()));
        let needs_sleep_evidence = has_override || episode.sleep_evidence().is_some();
        // Restoring the override may itself put the Mac to sleep. Consume the
        // optional rule durably first. The critical floor has separate state.
        let custom_threshold =
            custom_threshold.and_then(|threshold| self.consume_optional_rule_locked(threshold));
        if !needs_floor && custom_threshold.is_none() && saved_restoration.is_none() {
            (self.emitter)(self.get_status_locked());
            return;
        }

        if critical && needs_sleep_evidence && episode == CriticalEpisode::Ready {
            self.set_critical_episode_locked(CriticalEpisode::Restoring(restoration));
        }
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).pending = Some(PendingSleep {
            custom_threshold,
            restoration,
            restoration_state: if needs_sleep_evidence {
                RestorationState::Pending
            } else {
                RestorationState::NotNeeded
            },
            evidence_retries: 0,
        });
        (self.emitter)(self.get_status_locked());
        self.finish_pending_sleep_locked(critical);
    }

    fn finish_pending_sleep_locked(self: &Arc<Self>, initially_critical: bool) {
        if !self.sleep_requester.prepare_sleep() {
            let evidence = {
                let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                let pending = inner
                    .pending
                    .as_mut()
                    .expect("pending sleep during restoration");
                pending.restoration_state = RestorationState::Pending;
                pending.restoration
            };
            if initially_critical && self.critical_episode_locked() == CriticalEpisode::Ready {
                self.set_critical_episode_locked(CriticalEpisode::Restoring(evidence));
            }
            self.observe_power_locked();
            self.wait_for_sleep_locked("Waiting for normal sleep to be restored");
            return;
        }

        let previous_recovery = self.critical_episode_locked().recovery_evidence();
        let (power, _) = self.observe_power_locked();
        let (mut custom_threshold, mut restoration, retry_limit_reached) = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let pending = inner
                .pending
                .as_mut()
                .expect("pending sleep after restoration");
            if pending.restoration_state == RestorationState::Pending {
                pending.restoration_state = RestorationState::Complete;
            }
            (
                pending.custom_threshold,
                (pending.restoration_state != RestorationState::NotNeeded)
                    .then_some(pending.restoration),
                pending.evidence_retries >= SLEEP_EVIDENCE_RETRIES,
            )
        };
        if custom_threshold.is_none()
            && let Some(threshold) = self.armed_threshold_locked(power)
            && let Some(threshold) = self.consume_optional_rule_locked(threshold)
        {
            // A rule deferred at the start can become eligible after a recharge.
            // Sleep before that recharge belongs to the previous episode.
            custom_threshold = Some(threshold);
            restoration = previous_recovery
                .or_else(|| self.critical_episode_locked().recovery_evidence())
                .or(restoration);
            {
                let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                let pending = inner
                    .pending
                    .as_mut()
                    .expect("pending sleep after restoration");
                pending.custom_threshold = custom_threshold;
                if let Some(evidence) = restoration {
                    pending.restoration = evidence;
                }
            }
        }
        // Power can change during restoration or a durable optional disarm.
        // Use the same fresh reading to qualify the request and decide whether
        // it must be recorded as a critical sleep.
        let (power, _) = self.observe_power_locked();
        let on_battery = power.filter(|power| power.is_battery_powered);
        let critical = on_battery.is_some_and(|power| power.percentage <= CRITICAL_BATTERY_PERCENT);
        let now = SleepEvidence::capture(self.sleep_requester.as_ref());
        let sleep_observed = |evidence: SleepEvidence| {
            evidence
                .slept_since(now)
                .or(retry_limit_reached.then_some(false))
        };
        let custom = match (on_battery, custom_threshold) {
            (Some(power), Some(threshold)) if power.percentage < threshold => match restoration {
                Some(evidence) => sleep_observed(evidence).map(|slept| !slept),
                None => Some(true),
            },
            _ => Some(false),
        };
        let episode = self.critical_episode_locked();
        let critical_request = match episode.sleep_evidence() {
            Some(_) if !critical => {
                self.finish_ineligible_episode_locked(episode, power, now);
                Some(false)
            }
            Some(evidence) => match sleep_observed(evidence) {
                Some(true) => {
                    self.set_critical_episode_locked(CriticalEpisode::Handled);
                    Some(false)
                }
                Some(false) => Some(true),
                None => None,
            },
            None => Some(critical && episode == CriticalEpisode::Ready),
        };
        let mut request = critical_request == Some(true) || custom == Some(true);
        if !request && (critical_request.is_none() || custom.is_none()) {
            self.wait_for_sleep_evidence_locked();
            return;
        }

        let mut checkpointed = false;
        if critical && request && self.critical_episode_locked() != CriticalEpisode::Handled {
            // A relaunch can retry an interrupted intent that has no subsequent
            // sleep evidence. Mark the episode handled after the API returns.
            let evidence = episode.sleep_evidence().unwrap_or(now);
            self.set_critical_episode_locked(CriticalEpisode::Requesting(evidence));
            let latest = self.power_provider.query_power_status().ok().flatten();
            let latest_battery = latest.filter(|status| status.is_battery_powered);
            let still_critical =
                latest_battery.is_some_and(|power| power.percentage <= CRITICAL_BATTERY_PERCENT);
            let after_checkpoint = SleepEvidence::capture(self.sleep_requester.as_ref());
            if !still_critical {
                self.finish_ineligible_episode_locked(episode, latest, after_checkpoint);
                request = custom == Some(true)
                    && latest_battery.is_some_and(|power| {
                        custom_threshold.is_some_and(|threshold| power.percentage < threshold)
                    });
            } else {
                match evidence.slept_since(after_checkpoint) {
                    Some(true) => {
                        self.set_critical_episode_locked(CriticalEpisode::Handled);
                        request = false;
                    }
                    None if episode.sleep_evidence().is_some() && !retry_limit_reached => {
                        self.set_critical_episode_locked(episode);
                        self.wait_for_sleep_evidence_locked();
                        return;
                    }
                    _ => checkpointed = true,
                }
            }
        } else if critical && self.critical_episode_locked() == CriticalEpisode::Handled {
            request = false;
        }
        let error = if request {
            let error = self
                .sleep_requester
                .request_sleep()
                .err()
                .map(|error| format!("System sleep failed: {error}"));
            if checkpointed {
                self.set_critical_episode_locked(CriticalEpisode::Handled);
            }
            error
        } else {
            None
        };
        {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.pending = None;
            inner.sleep_error = error;
        }
        (self.emitter)(self.get_status_locked());
    }

    fn wait_for_sleep_evidence_locked(self: &Arc<Self>) {
        self.inner
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .pending
            .as_mut()
            .expect("pending sleep while checking evidence")
            .evidence_retries += 1;
        self.wait_for_sleep_locked("Waiting to verify the last system sleep time");
    }

    fn wait_for_sleep_locked(self: &Arc<Self>, message: &str) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let changed = inner.sleep_error.as_deref() != Some(message);
        inner.sleep_error = Some(message.to_string());
        drop(inner);
        if changed {
            (self.emitter)(self.get_status_locked());
        }
        let weak = Arc::downgrade(self);
        self.sleep_requester.schedule_retry(Box::new(move || {
            if let Some(engine) = weak.upgrade() {
                let _op = engine.op_mutex.lock().unwrap_or_else(|e| e.into_inner());
                engine.finish_pending_sleep_locked(false);
            }
        }));
    }
}

impl Drop for BatterySleepEngine {
    fn drop(&mut self) {
        self.notification_controller.stop();
    }
}

// ---------------------------------------------------------------------------
// macOS Native Implementations
// ---------------------------------------------------------------------------

#[cfg(target_os = "macos")]
mod platform {
    use core_foundation::{
        array::CFArrayRef,
        base::{CFTypeRef, TCFType},
        dictionary::CFDictionaryRef,
        runloop::CFRunLoopRef,
        string::{CFString, CFStringRef},
    };
    use std::os::raw::c_void;

    pub type IOPowerSourceCallbackType = extern "C" fn(context: *mut c_void);

    #[link(name = "IOKit", kind = "framework")]
    unsafe extern "C" {
        pub fn IOPSCopyPowerSourcesInfo() -> CFTypeRef;
        pub fn IOPSCopyPowerSourcesList(blob: CFTypeRef) -> CFArrayRef;
        pub fn IOPSGetPowerSourceDescription(blob: CFTypeRef, ps: CFTypeRef) -> CFDictionaryRef;
        pub fn IOPSNotificationCreateRunLoopSource(
            callback: IOPowerSourceCallbackType,
            context: *mut c_void,
        ) -> CFTypeRef;

        pub fn IOPMFindPowerManagement(master_device_port: u32) -> u32;
        pub fn IOPMSleepSystem(connect: u32) -> i32;
        pub fn IOServiceClose(connect: u32) -> i32;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        pub static kCFRunLoopCommonModes: CFStringRef;
        pub fn CFRunLoopGetMain() -> CFRunLoopRef;
        pub fn CFRunLoopAddSource(rl: CFRunLoopRef, source: CFTypeRef, mode: CFStringRef);
        pub fn CFRunLoopRemoveSource(rl: CFRunLoopRef, source: CFTypeRef, mode: CFStringRef);
        pub fn CFRelease(cf: CFTypeRef);
        pub fn CFDictionaryGetValue(dict: CFDictionaryRef, key: CFTypeRef) -> CFTypeRef;
        pub fn CFArrayGetCount(array: CFArrayRef) -> isize;
        pub fn CFArrayGetValueAtIndex(array: CFArrayRef, index: isize) -> CFTypeRef;
        pub fn CFNumberGetValue(number: CFTypeRef, the_type: isize, value_ptr: *mut c_void)
        -> bool;
        pub fn CFBooleanGetValue(boolean: CFTypeRef) -> bool;
        pub fn CFEqual(cf1: CFTypeRef, cf2: CFTypeRef) -> bool;
    }

    pub fn query_power_status() -> Result<Option<super::BatteryStatus>, String> {
        unsafe {
            let blob = IOPSCopyPowerSourcesInfo();
            if blob.is_null() {
                return Err("IOPSCopyPowerSourcesInfo returned null".to_string());
            }

            let list = IOPSCopyPowerSourcesList(blob);
            if list.is_null() {
                CFRelease(blob);
                return Ok(None);
            }

            let count = CFArrayGetCount(list);
            if count <= 0 {
                CFRelease(list as CFTypeRef);
                CFRelease(blob);
                return Ok(None);
            }

            let key_ps_state = CFString::new("Power Source State");
            let key_cur_cap = CFString::new("Current Capacity");
            let key_max_cap = CFString::new("Max Capacity");
            let key_is_present = CFString::new("Is Present");
            let key_type = CFString::new("Type");
            let val_battery_type = CFString::new("InternalBattery");
            let val_battery_state = CFString::new("Battery Power");
            let val_ac_state = CFString::new("AC Power");

            let mut found_battery: Option<super::BatteryStatus> = None;

            for i in 0..count {
                let ps = CFArrayGetValueAtIndex(list, i);
                let desc = IOPSGetPowerSourceDescription(blob, ps);
                if desc.is_null() {
                    continue;
                }

                let is_present_val = CFDictionaryGetValue(desc, key_is_present.as_CFTypeRef());
                if !is_present_val.is_null() && !CFBooleanGetValue(is_present_val) {
                    continue;
                }

                let type_val = CFDictionaryGetValue(desc, key_type.as_CFTypeRef());
                if type_val.is_null() || !CFEqual(type_val, val_battery_type.as_CFTypeRef()) {
                    continue;
                }

                let state_val = CFDictionaryGetValue(desc, key_ps_state.as_CFTypeRef());
                if state_val.is_null() {
                    continue;
                }
                let is_battery_powered = CFEqual(state_val, val_battery_state.as_CFTypeRef());
                if !is_battery_powered && !CFEqual(state_val, val_ac_state.as_CFTypeRef()) {
                    continue;
                }

                let mut cur_cap: i32 = 0;
                let cur_val = CFDictionaryGetValue(desc, key_cur_cap.as_CFTypeRef());
                let has_cur = if !cur_val.is_null() {
                    CFNumberGetValue(
                        cur_val,
                        3, // kCFNumberSInt32Type
                        &mut cur_cap as *mut i32 as *mut std::os::raw::c_void,
                    )
                } else {
                    false
                };

                let mut max_cap: i32 = 0;
                let max_val = CFDictionaryGetValue(desc, key_max_cap.as_CFTypeRef());
                let has_max = if !max_val.is_null() {
                    CFNumberGetValue(
                        max_val,
                        3, // kCFNumberSInt32Type
                        &mut max_cap as *mut i32 as *mut std::os::raw::c_void,
                    )
                } else {
                    false
                };

                // (7) If native needs type/value validation, fail closed rather than default guessed capacities!
                if !has_cur || !has_max || max_cap <= 0 || cur_cap < 0 {
                    continue;
                }

                let percentage = ((cur_cap as f64 / max_cap as f64) * 100.0)
                    .round()
                    .clamp(0.0, 100.0) as u8;

                found_battery = Some(super::BatteryStatus {
                    is_battery_powered,
                    percentage,
                });
                break;
            }

            CFRelease(list as CFTypeRef);
            CFRelease(blob);

            Ok(found_battery)
        }
    }

    pub fn sleep_system() -> Result<(), String> {
        unsafe {
            let connect = IOPMFindPowerManagement(0);
            if connect == 0 {
                return Err("Failed to find power management service".to_string());
            }
            let ret = IOPMSleepSystem(connect);
            IOServiceClose(connect);
            if ret == 0 {
                Ok(())
            } else {
                Err(format!("IOPMSleepSystem returned error code {ret}"))
            }
        }
    }
}

#[cfg(target_os = "macos")]
pub struct MacPowerSourceProvider;

#[cfg(target_os = "macos")]
impl PowerSourceProvider for MacPowerSourceProvider {
    fn query_power_status(&self) -> Result<Option<BatteryStatus>, String> {
        platform::query_power_status()
    }
}

#[cfg(target_os = "macos")]
pub struct MacSleepRequester;

#[cfg(target_os = "macos")]
impl SleepRequester for MacSleepRequester {
    fn has_sleep_override(&self) -> bool {
        crate::closed_lid::has_sleep_override()
    }

    fn prepare_sleep(&self) -> bool {
        crate::closed_lid::yield_to_battery_sleep()
    }

    fn sleep_epoch(&self) -> Option<(i64, i32)> {
        let mut time = std::mem::MaybeUninit::<libc::timeval>::uninit();
        let mut size = std::mem::size_of::<libc::timeval>();
        let result = unsafe {
            libc::sysctlbyname(
                c"kern.sleeptime".as_ptr(),
                time.as_mut_ptr().cast(),
                &mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        if result != 0 || size != std::mem::size_of::<libc::timeval>() {
            return None;
        }
        let time = unsafe { time.assume_init() };
        Some((time.tv_sec, time.tv_usec))
    }

    fn sleep_clocks(&self) -> Option<SleepClocks> {
        fn read_clock(clock: libc::clockid_t) -> Option<u64> {
            let mut time = std::mem::MaybeUninit::<libc::timespec>::uninit();
            if unsafe { libc::clock_gettime(clock, time.as_mut_ptr()) } != 0 {
                return None;
            }
            let time = unsafe { time.assume_init() };
            u64::try_from(time.tv_sec)
                .ok()?
                .checked_mul(1_000_000_000)?
                .checked_add(u64::try_from(time.tv_nsec).ok()?)
        }

        static BOOT_ID: std::sync::OnceLock<Option<[u8; 16]>> = std::sync::OnceLock::new();
        let boot = (*BOOT_ID.get_or_init(|| {
            let mut uuid = [0u8; 37];
            let mut size = uuid.len();
            if unsafe {
                libc::sysctlbyname(
                    c"kern.bootsessionuuid".as_ptr(),
                    uuid.as_mut_ptr().cast(),
                    &mut size,
                    std::ptr::null_mut(),
                    0,
                )
            } != 0
                || size != uuid.len()
            {
                return None;
            }
            let uuid = std::ffi::CStr::from_bytes_with_nul(&uuid)
                .ok()?
                .to_str()
                .ok()?
                .replace('-', "");
            Some(u128::from_str_radix(&uuid, 16).ok()?.to_be_bytes())
        }))?;
        // Darwin's raw monotonic clock advances during sleep. The raw uptime
        // clock pauses. Compare elapsed intervals with a sample from this boot.
        let start = read_clock(libc::CLOCK_MONOTONIC_RAW)?;
        let awake_ns = read_clock(libc::CLOCK_UPTIME_RAW)?;
        let end = read_clock(libc::CLOCK_MONOTONIC_RAW)?;
        let sampling_ns = end.checked_sub(start)?;
        (sampling_ns <= 5_000_000).then_some(SleepClocks {
            boot,
            continuous_ns: start + sampling_ns / 2,
            awake_ns,
        })
    }

    fn schedule_retry(&self, callback: Box<dyn FnOnce() + Send>) {
        crate::main_queue::after(std::time::Duration::from_secs(2), callback);
    }

    fn request_sleep(&self) -> Result<(), String> {
        platform::sleep_system()
    }
}

#[cfg(target_os = "macos")]
struct CallbackHolder {
    callback: Arc<dyn Fn() + Send + Sync + 'static>,
}

#[cfg(target_os = "macos")]
extern "C" fn power_source_run_loop_callback(context: *mut std::os::raw::c_void) {
    if context.is_null() {
        return;
    }
    // The main-thread callback can remove its own run loop source.
    let callback = unsafe {
        let holder = &*(context as *const CallbackHolder);
        Arc::clone(&holder.callback)
    };
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| callback())).is_err() {
        eprintln!("Agent Halo power notification panicked");
    }
}

#[cfg(target_os = "macos")]
enum NativeActiveSource {
    RunLoop {
        source: core_foundation::base::CFTypeRef,
        holder: *mut CallbackHolder,
    },
    Polling {
        _lifetime: Arc<()>,
    },
}

// The macOS controller is private and owned by the !Send AppKit PowerController.
// Its source and callback context are only installed, accessed and freed on main.
#[cfg(target_os = "macos")]
unsafe impl Send for NativeActiveSource {}

#[cfg(target_os = "macos")]
pub struct MacNotificationController {
    active: Mutex<Option<NativeActiveSource>>,
}

#[cfg(target_os = "macos")]
impl Default for MacNotificationController {
    fn default() -> Self {
        Self {
            active: Mutex::new(None),
        }
    }
}

#[cfg(target_os = "macos")]
fn schedule_power_poll(
    lifetime: std::sync::Weak<()>,
    callback: Arc<dyn Fn() + Send + Sync + 'static>,
) {
    crate::main_queue::after(
        std::time::Duration::from_secs(15),
        Box::new(move || {
            if lifetime.strong_count() > 0 {
                callback();
                schedule_power_poll(lifetime, callback);
            }
        }),
    );
}

#[cfg(target_os = "macos")]
impl NotificationController for MacNotificationController {
    fn start(&self, callback: Arc<dyn Fn() + Send + Sync + 'static>) -> Result<(), String> {
        self.stop();

        let holder = Box::into_raw(Box::new(CallbackHolder {
            callback: Arc::clone(&callback),
        }));
        let source = unsafe {
            platform::IOPSNotificationCreateRunLoopSource(
                power_source_run_loop_callback,
                holder as *mut std::os::raw::c_void,
            )
        };

        let active_source = if source.is_null() {
            unsafe {
                let _ = Box::from_raw(holder);
            }
            eprintln!("Agent Halo power notifications unavailable. Polling battery status.");
            let lifetime = Arc::new(());
            schedule_power_poll(Arc::downgrade(&lifetime), callback);
            NativeActiveSource::Polling {
                _lifetime: lifetime,
            }
        } else {
            unsafe {
                let main_rl = platform::CFRunLoopGetMain();
                platform::CFRunLoopAddSource(main_rl, source, platform::kCFRunLoopCommonModes);
            }
            NativeActiveSource::RunLoop { source, holder }
        };

        let mut active = self.active.lock().unwrap_or_else(|e| e.into_inner());
        *active = Some(active_source);
        Ok(())
    }

    fn stop(&self) {
        let mut active = self.active.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(NativeActiveSource::RunLoop { source, holder }) = active.take() {
            unsafe {
                let main_rl = platform::CFRunLoopGetMain();
                platform::CFRunLoopRemoveSource(main_rl, source, platform::kCFRunLoopCommonModes);
                platform::CFRelease(source);
                let _ = Box::from_raw(holder);
            }
        }
    }
}

#[cfg(target_os = "macos")]
impl Drop for MacNotificationController {
    fn drop(&mut self) {
        self.stop();
    }
}

// ---------------------------------------------------------------------------

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn disk_preference_roundtrip_uses_real_sync_without_live_preferences() {
        let directory = tempfile::tempdir().unwrap();
        let dir = directory.path();
        let store = DiskPreferenceStore::new(dir);
        assert!(!store.read_armed().unwrap());
        assert_eq!(store.read_threshold().unwrap(), 10);
        fs::write(&store.path, r#"{"armed":false}"#).unwrap();
        assert_eq!(store.read_threshold().unwrap(), 10); // v0.1.18 migration
        store.write_threshold(73).unwrap();
        assert_eq!(store.arm().expect("sync armed preference"), None);
        assert!(store.read_preference().unwrap().armed);
        assert!(store.read_armed().unwrap());
        store.disarm().expect("sync disarmed preference");
        assert!(!DiskPreferenceStore::new(dir).read_armed().unwrap());
        assert_eq!(DiskPreferenceStore::new(dir).read_threshold().unwrap(), 73);
    }

    fn simulate_prepare_sync_failure(
        stage: WriteStage,
        path: &Path,
        contents: &[u8],
    ) -> std::io::Result<()> {
        if path.file_name().unwrap() == BATTERY_SLEEP_PREFERENCE_FILE
            && matches!(stage, WriteStage::DirectorySync)
        {
            let preference: BatterySleepPreference = serde_json::from_slice(contents).unwrap();
            if preference.prepared_arm == Some(true) {
                assert_eq!(fs::read(path).unwrap(), contents);
                return Err(std::io::Error::other(
                    "simulated sync failure after prepare",
                ));
            }
        }
        Ok(())
    }

    fn simulate_rollback_failure(
        stage: WriteStage,
        path: &Path,
        contents: &[u8],
    ) -> std::io::Result<()> {
        simulate_prepare_sync_failure(stage, path, contents)?;
        if path.file_name().unwrap() == BATTERY_SLEEP_PREFERENCE_FILE
            && matches!(stage, WriteStage::Replace)
        {
            let preference: BatterySleepPreference = serde_json::from_slice(contents).unwrap();
            if !preference.armed && preference.prepared_arm.is_none() {
                return Err(std::io::Error::other("simulated rollback replace failure"));
            }
        }
        Ok(())
    }

    fn simulate_rollback_sync_failure(
        stage: WriteStage,
        path: &Path,
        contents: &[u8],
    ) -> std::io::Result<()> {
        simulate_prepare_sync_failure(stage, path, contents)?;
        if path.file_name().unwrap() == BATTERY_SLEEP_PREFERENCE_FILE
            && matches!(stage, WriteStage::DirectorySync)
        {
            let preference: BatterySleepPreference = serde_json::from_slice(contents).unwrap();
            if !preference.armed && preference.prepared_arm.is_none() {
                assert_eq!(fs::read(path).unwrap(), contents);
                return Err(std::io::Error::other(
                    "simulated rollback directory sync failure",
                ));
            }
        }
        Ok(())
    }

    #[test]
    fn replacement_then_sync_failure_cannot_arm_on_relaunch_even_if_rollback_fails() {
        let cases: [(InjectWriteError, Option<bool>, bool); 3] = [
            (simulate_prepare_sync_failure, None, false),
            (simulate_rollback_failure, Some(true), true),
            (simulate_rollback_sync_failure, None, true),
        ];
        for (inject, prepared_arm, guarded) in cases {
            let directory = tempfile::tempdir().unwrap();
            let mut store = DiskPreferenceStore::new(directory.path());
            store.write_threshold(25).unwrap();
            store.inject_error = Some(inject);
            let store = Arc::new(store);
            let power = Arc::new(MockPowerProvider::new(Ok(Some(BatteryStatus {
                is_battery_powered: true,
                percentage: 20,
            }))));
            let sleep = Arc::new(MockSleepRequester::new(Ok(())));
            let notifications = Arc::new(MockNotificationController::new());
            let engine = BatterySleepEngine::new(
                power.clone(),
                sleep.clone(),
                store.clone(),
                notifications.clone(),
                Arc::new(|_| {}),
            );

            let error = engine.set_armed(true).unwrap_err();
            assert!(error.contains("simulated sync failure after prepare"));
            let status = engine.get_status();
            assert!(!status.armed);
            assert_eq!(status.error.as_deref(), Some(error.as_str()));
            assert_eq!(error.contains(ARM_INTERRUPTED), guarded);
            assert_eq!(store.arm_guard.exists(), guarded);
            let raw = store.read_preference().unwrap();
            assert!(!raw.armed, "the legacy reader must see Off");
            assert_eq!(raw.prepared_arm, prepared_arm);
            assert_eq!(sleep.sleep_calls(), 0);
            assert!(notifications.is_started());
            drop(engine);

            let relaunched = BatterySleepEngine::new(
                power,
                sleep.clone(),
                Arc::new(DiskPreferenceStore::new(directory.path())),
                notifications.clone(),
                Arc::new(|_| {}),
            );
            let status = relaunched.get_status();
            assert!(!status.armed);
            assert_eq!(status.error.as_deref(), guarded.then_some(ARM_INTERRUPTED));
            assert_eq!(status.threshold_percent, 25);
            assert_eq!(sleep.sleep_calls(), 0);
            assert!(notifications.is_started());

            if guarded {
                assert!(
                    relaunched
                        .set_armed(true)
                        .unwrap_err()
                        .contains(ARM_INTERRUPTED)
                );
                assert_eq!(sleep.sleep_calls(), 0);
                assert_eq!(relaunched.set_armed(false).unwrap().error, None);
                assert_eq!(store.read_armed(), Ok(false));
                assert!(!store.arm_guard.exists());
            }
        }
    }

    #[test]
    fn legacy_mirror_failure_after_commit_does_not_report_a_failed_arm() {
        fn fail_mirror(stage: WriteStage, path: &Path, contents: &[u8]) -> std::io::Result<()> {
            if path.file_name().unwrap() == BATTERY_SLEEP_PREFERENCE_FILE
                && matches!(stage, WriteStage::Replace)
            {
                let preference: BatterySleepPreference = serde_json::from_slice(contents).unwrap();
                if preference.armed {
                    return Err(std::io::Error::other("simulated legacy mirror failure"));
                }
            }
            Ok(())
        }

        let directory = tempfile::tempdir().unwrap();
        let mut store = DiskPreferenceStore::new(directory.path());
        store.inject_error = Some(fail_mirror);
        let power = Arc::new(MockPowerProvider::new(Ok(Some(BatteryStatus {
            is_battery_powered: false,
            percentage: 5,
        }))));
        let sleep = Arc::new(MockSleepRequester::new(Ok(())));
        let notifications = Arc::new(MockNotificationController::new());
        let engine = BatterySleepEngine::new(
            power.clone(),
            sleep.clone(),
            Arc::new(store),
            notifications.clone(),
            Arc::new(|_| {}),
        );
        let status = engine.set_armed(true).unwrap();
        assert!(status.armed);
        assert!(
            status
                .error
                .unwrap()
                .contains("simulated legacy mirror failure")
        );
        assert!(notifications.is_started());
        drop(engine);

        let store = Arc::new(DiskPreferenceStore::new(directory.path()));
        let relaunched = BatterySleepEngine::new(
            power,
            sleep.clone(),
            store.clone(),
            notifications.clone(),
            Arc::new(|_| {}),
        );
        assert!(relaunched.get_status().armed);
        assert!(!store.read_preference().unwrap().armed);
        assert!(notifications.is_started());
        assert_eq!(sleep.sleep_calls(), 0);
        assert!(!relaunched.set_armed(false).unwrap().armed);
        assert_eq!(store.read_armed(), Ok(false));
    }

    #[test]
    fn legacy_preferences_default_to_ten_and_invalid_thresholds_fail_closed() {
        let legacy: BatterySleepPreference = serde_json::from_str(r#"{"armed":true}"#).unwrap();
        assert_eq!(legacy.threshold_percent, 10);
        for threshold in ["0", "101", "-1", "1.5", "null"] {
            let json = format!(r#"{{"armed":true,"thresholdPercent":{threshold}}}"#);
            assert!(serde_json::from_str::<BatterySleepPreference>(&json).is_err());
        }
    }

    #[test]
    fn editing_threshold_never_sleeps_and_custom_threshold_consumes_once() {
        let (engine, power, sleep, pref, notifications, _) = setup_test_engine(
            BatteryStatus {
                is_battery_powered: true,
                percentage: 50,
            },
            false,
        );
        let status = engine.set_threshold(60).unwrap();
        assert_eq!(status.threshold_percent, 60);
        assert!(!status.armed);
        assert_eq!(sleep.sleep_calls(), 0);
        assert!(notifications.is_started());
        engine.set_armed(true).unwrap(); // explicit ON while already below 60
        assert_eq!(sleep.sleep_calls(), 1);
        assert!(!engine.get_status().armed);
        assert_eq!(pref.read_threshold().unwrap(), 60);

        power.set_status(Ok(Some(BatteryStatus {
            is_battery_powered: true,
            percentage: 60,
        })));
        engine.set_armed(true).unwrap();
        notifications.trigger_callback(); // equality never sleeps
        assert_eq!(sleep.sleep_calls(), 1);
        assert!(engine.get_status().armed);
        power.set_status(Ok(Some(BatteryStatus {
            is_battery_powered: true,
            percentage: 59,
        })));
        notifications.trigger_callback();
        notifications.trigger_callback();
        assert_eq!(sleep.sleep_calls(), 2);
        assert_eq!(engine.get_status().threshold_percent, 60);
    }

    #[test]
    fn threshold_changes_are_rejected_while_armed_and_ac_never_sleeps() {
        let (engine, _, sleep, pref, notifications, _) = setup_test_engine(
            BatteryStatus {
                is_battery_powered: false,
                percentage: 5,
            },
            false,
        );
        engine.set_threshold(100).unwrap();
        engine.set_armed(true).unwrap();
        assert!(engine.set_threshold(80).is_err());
        assert_eq!(engine.get_status().threshold_percent, 100);
        assert_eq!(pref.read_threshold().unwrap(), 100);
        notifications.trigger_callback();
        assert_eq!(sleep.sleep_calls(), 0);
        engine.set_armed(false).unwrap();
        engine.set_threshold(1).unwrap();
        assert_eq!(engine.get_status().threshold_percent, 1);
    }

    #[test]
    fn invalid_or_failed_threshold_write_preserves_the_previous_value() {
        let (engine, _, sleep, pref, _, _) = setup_test_engine(
            BatteryStatus {
                is_battery_powered: true,
                percentage: 50,
            },
            false,
        );
        for invalid in [0, 101, 255] {
            assert!(engine.set_threshold(invalid).is_err());
        }
        *pref.write_fail_on_threshold.lock().unwrap() = true;
        assert!(engine.set_threshold(90).is_err());
        assert_eq!(engine.get_status().threshold_percent, 10);
        assert_eq!(pref.read_threshold().unwrap(), 10);
        assert_eq!(sleep.sleep_calls(), 0);
    }

    #[test]
    fn post_mutation_save_failure_blocks_arming_until_a_confirmed_save() {
        let (engine, power, sleep, pref, notifications, _) = setup_test_engine(
            BatteryStatus {
                is_battery_powered: true,
                percentage: 50,
            },
            false,
        );
        *pref.write_fail_on_threshold.lock().unwrap() = true;
        *pref.threshold_write_mutates_before_error.lock().unwrap() = true;
        assert!(engine.set_threshold(90).is_err());
        assert_eq!(engine.get_status().threshold_percent, 10);
        assert_eq!(pref.read_threshold().unwrap(), 90); // rename succeeded, sync failed
        assert!(!pref.read_armed().unwrap());
        assert!(engine.set_armed(true).is_err());
        engine.set_armed(false).unwrap();
        assert!(engine.set_armed(true).is_err()); // OFF does not clear ambiguity
        assert_eq!(sleep.sleep_calls(), 0);

        // Restart can show the new saved value, but must never silently arm it.
        let restored = BatterySleepEngine::new(
            power,
            sleep.clone(),
            pref.clone(),
            notifications,
            Arc::new(|_| {}),
        );
        assert_eq!(restored.get_status().threshold_percent, 90);
        assert!(!restored.get_status().armed);
        assert_eq!(sleep.sleep_calls(), 0);
        drop(restored);

        *pref.write_fail_on_threshold.lock().unwrap() = false;
        engine.set_threshold(10).unwrap(); // resaving the displayed value is valid recovery
        engine.set_armed(true).unwrap();
        assert_eq!(pref.read_threshold().unwrap(), 10);
        assert_eq!(sleep.sleep_calls(), 0);
    }

    #[test]
    fn off_only_threshold_save_repairs_a_stale_disk_arm() {
        let (engine, _, sleep, pref, _, _) = setup_test_engine(
            BatteryStatus {
                is_battery_powered: true,
                percentage: 50,
            },
            false,
        );
        *pref.armed.lock().unwrap() = Ok(true);
        engine.set_threshold(90).unwrap();
        assert!(!pref.read_armed().unwrap());
        assert!(!engine.get_status().armed);
        assert_eq!(sleep.sleep_calls(), 0);
    }

    #[test]
    fn restart_restores_saved_threshold_without_arming() {
        let (engine, power, sleep, pref, notifications, _) = setup_test_engine(
            BatteryStatus {
                is_battery_powered: true,
                percentage: 50,
            },
            false,
        );
        engine.set_threshold(90).unwrap();
        drop(engine);
        let restored =
            BatterySleepEngine::new(power, sleep.clone(), pref, notifications, Arc::new(|_| {}));
        assert_eq!(restored.get_status().threshold_percent, 90);
        assert!(!restored.get_status().armed);
        assert_eq!(sleep.sleep_calls(), 0);
    }

    struct MockPowerProvider {
        status: Mutex<Result<Option<BatteryStatus>, String>>,
        next_readings: Mutex<std::collections::VecDeque<BatteryStatus>>,
    }

    impl MockPowerProvider {
        fn new(status: Result<Option<BatteryStatus>, String>) -> Self {
            Self {
                status: Mutex::new(status),
                next_readings: Mutex::default(),
            }
        }

        fn set_status(&self, status: Result<Option<BatteryStatus>, String>) {
            *self.status.lock().unwrap() = status;
        }
    }

    impl PowerSourceProvider for MockPowerProvider {
        fn query_power_status(&self) -> Result<Option<BatteryStatus>, String> {
            if let Some(reading) = self.next_readings.lock().unwrap().pop_front() {
                return Ok(Some(reading));
            }
            self.status.lock().unwrap().clone()
        }
    }

    struct MockSleepRequester {
        sleep_calls: Mutex<usize>,
        result: Mutex<Result<(), String>>,
        override_active: Mutex<bool>,
        restored: Mutex<bool>,
        sleep_epoch: Mutex<Option<(i64, i32)>>,
        sleep_clocks: Mutex<Option<SleepClocks>>,
        retry: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    }

    impl MockSleepRequester {
        fn new(result: Result<(), String>) -> Self {
            Self {
                sleep_calls: Mutex::new(0),
                result: Mutex::new(result),
                override_active: Mutex::new(false),
                restored: Mutex::new(true),
                sleep_epoch: Mutex::new(Some((0, 0))),
                sleep_clocks: Mutex::new(None),
                retry: Mutex::new(None),
            }
        }

        fn sleep_calls(&self) -> usize {
            *self.sleep_calls.lock().unwrap()
        }

        fn run_retry(&self) {
            let retry = self.retry.lock().unwrap().take().expect("scheduled retry");
            retry();
        }
    }

    impl SleepRequester for MockSleepRequester {
        fn has_sleep_override(&self) -> bool {
            *self.override_active.lock().unwrap()
        }

        fn prepare_sleep(&self) -> bool {
            let restored = *self.restored.lock().unwrap();
            if restored {
                *self.override_active.lock().unwrap() = false;
            }
            restored
        }

        fn sleep_epoch(&self) -> Option<(i64, i32)> {
            *self.sleep_epoch.lock().unwrap()
        }

        fn sleep_clocks(&self) -> Option<SleepClocks> {
            *self.sleep_clocks.lock().unwrap()
        }

        fn schedule_retry(&self, callback: Box<dyn FnOnce() + Send>) {
            assert!(self.retry.lock().unwrap().replace(callback).is_none());
        }

        fn request_sleep(&self) -> Result<(), String> {
            let mut calls = self.sleep_calls.lock().unwrap();
            *calls += 1;
            self.result.lock().unwrap().clone()
        }
    }

    struct MockPreferenceStore {
        armed: Mutex<Result<bool, String>>,
        threshold: Mutex<u8>,
        write_fail_on_threshold: Mutex<bool>,
        threshold_write_mutates_before_error: Mutex<bool>,
        write_fail_on_false: Mutex<bool>,
        write_calls: Mutex<Vec<bool>>,
        charge_during_checkpoint: Mutex<Option<Arc<MockPowerProvider>>>,
    }

    impl MockPreferenceStore {
        fn new(initial_armed: bool) -> Self {
            Self {
                armed: Mutex::new(Ok(initial_armed)),
                threshold: Mutex::new(default_threshold_percent()),
                write_fail_on_threshold: Mutex::new(false),
                threshold_write_mutates_before_error: Mutex::new(false),
                write_fail_on_false: Mutex::new(false),
                write_calls: Mutex::new(Vec::new()),
                charge_during_checkpoint: Mutex::new(None),
            }
        }

        fn write_calls(&self) -> Vec<bool> {
            self.write_calls.lock().unwrap().clone()
        }
    }

    impl PreferenceStore for MockPreferenceStore {
        fn write_critical_episode(&self, episode: CriticalEpisode) -> Result<(), String> {
            if matches!(episode, CriticalEpisode::Requesting(_))
                && let Some(power) = self.charge_during_checkpoint.lock().unwrap().take()
            {
                power.set_status(battery_reading(15, false));
            }
            Ok(())
        }

        fn read_threshold(&self) -> Result<u8, String> {
            Ok(*self.threshold.lock().unwrap())
        }

        fn write_threshold(&self, threshold_percent: u8) -> Result<(), String> {
            if *self.write_fail_on_threshold.lock().unwrap() {
                if *self.threshold_write_mutates_before_error.lock().unwrap() {
                    *self.threshold.lock().unwrap() = threshold_percent;
                    *self.armed.lock().unwrap() = Ok(false);
                }
                return Err("Simulated threshold persistence failure".to_string());
            }
            *self.threshold.lock().unwrap() = validate_threshold_percent(threshold_percent)?;
            *self.armed.lock().unwrap() = Ok(false);
            Ok(())
        }

        fn read_armed(&self) -> Result<bool, String> {
            self.armed.lock().unwrap().clone()
        }

        fn arm(&self) -> Result<Option<String>, String> {
            self.write_calls.lock().unwrap().push(true);
            *self.armed.lock().unwrap() = Ok(true);
            Ok(None)
        }

        fn disarm(&self) -> Result<(), String> {
            if *self.write_fail_on_false.lock().unwrap() {
                return Err("Simulated disk write failure for disarm".to_string());
            }
            self.write_calls.lock().unwrap().push(false);
            *self.armed.lock().unwrap() = Ok(false);
            Ok(())
        }
    }

    struct MockNotificationController {
        started: Mutex<bool>,
        stopped: Mutex<bool>,
        callback: Mutex<Option<Arc<dyn Fn() + Send + Sync + 'static>>>,
    }

    impl MockNotificationController {
        fn new() -> Self {
            Self {
                started: Mutex::new(false),
                stopped: Mutex::new(false),
                callback: Mutex::new(None),
            }
        }

        fn trigger_callback(&self) {
            let cb = self.callback.lock().unwrap().clone();
            if let Some(cb) = cb {
                cb();
            }
        }

        fn is_started(&self) -> bool {
            *self.started.lock().unwrap()
        }
    }

    impl NotificationController for MockNotificationController {
        fn start(&self, callback: Arc<dyn Fn() + Send + Sync + 'static>) -> Result<(), String> {
            *self.started.lock().unwrap() = true;
            *self.stopped.lock().unwrap() = false;
            *self.callback.lock().unwrap() = Some(callback);
            Ok(())
        }

        fn stop(&self) {
            *self.started.lock().unwrap() = false;
            *self.stopped.lock().unwrap() = true;
            *self.callback.lock().unwrap() = None;
        }
    }

    type TestEngine = (
        Arc<BatterySleepEngine>,
        Arc<MockPowerProvider>,
        Arc<MockSleepRequester>,
        Arc<MockPreferenceStore>,
        Arc<MockNotificationController>,
        Arc<Mutex<Vec<BatterySleepStatus>>>,
    );

    fn setup_test_engine(initial_power: BatteryStatus, initial_pref_armed: bool) -> TestEngine {
        let power_provider = Arc::new(MockPowerProvider::new(Ok(Some(initial_power))));
        let sleep_requester = Arc::new(MockSleepRequester::new(Ok(())));
        let pref_store = Arc::new(MockPreferenceStore::new(initial_pref_armed));
        let notif_ctrl = Arc::new(MockNotificationController::new());
        let emitted_events = Arc::new(Mutex::new(Vec::new()));

        let emitted_clone = emitted_events.clone();
        let emitter: Arc<dyn Fn(BatterySleepStatus) + Send + Sync + 'static> =
            Arc::new(move |status| {
                emitted_clone.lock().unwrap().push(status);
            });

        let engine = BatterySleepEngine::new(
            power_provider.clone(),
            sleep_requester.clone(),
            pref_store.clone(),
            notif_ctrl.clone(),
            emitter,
        );

        (
            engine,
            power_provider,
            sleep_requester,
            pref_store,
            notif_ctrl,
            emitted_events,
        )
    }

    #[test]
    fn critical_floor_sleeps_at_startup_with_optional_monitoring_off() {
        for (percentage, is_battery_powered, expected_requests) in [
            (16, true, 0),
            (15, true, 1),
            (14, true, 1),
            (0, true, 1),
            (15, false, 0),
            (14, false, 0),
        ] {
            let (engine, _, sleep, prefs, notifications, _) = setup_test_engine(
                BatteryStatus {
                    is_battery_powered,
                    percentage,
                },
                false,
            );

            assert!(notifications.is_started());
            assert_eq!(
                sleep.sleep_calls(),
                expected_requests,
                "charge={percentage}, battery={is_battery_powered}"
            );
            assert!(!engine.get_status().armed);
            assert!(prefs.write_calls().is_empty());
        }
    }

    fn battery_reading(
        percentage: u8,
        is_battery_powered: bool,
    ) -> Result<Option<BatteryStatus>, String> {
        Ok(Some(BatteryStatus {
            percentage,
            is_battery_powered,
        }))
    }

    #[test]
    fn direct_sleep_does_not_depend_on_the_kernel_sleep_timestamp() {
        let (engine, power, sleep, _, notifications, _) = setup_test_engine(
            BatteryStatus {
                percentage: 80,
                is_battery_powered: true,
            },
            false,
        );
        *sleep.sleep_epoch.lock().unwrap() = None;
        engine.set_threshold(16).unwrap();
        assert!(engine.set_armed(true).unwrap().armed);
        power.set_status(battery_reading(16, true));
        notifications.trigger_callback();
        assert_eq!(sleep.sleep_calls(), 0, "16% rule cannot fire at 16%");
        engine.set_armed(false).unwrap();
        engine.set_threshold(17).unwrap();
        engine.set_armed(true).unwrap();
        assert_eq!(sleep.sleep_calls(), 1, "17% rule fires on battery at 16%");
        assert!(!engine.get_status().armed);

        power.set_status(battery_reading(15, true));
        notifications.trigger_callback();
        assert_eq!(sleep.sleep_calls(), 2, "critical floor at 15%");
        assert!(sleep.retry.lock().unwrap().is_none());
        assert_eq!(engine.get_status().error, None);
    }

    #[test]
    fn optional_rule_stays_armed_if_the_charger_is_connected_before_disarm() {
        let (engine, power, sleep, prefs, notifications, _) = setup_test_engine(
            BatteryStatus {
                percentage: 18,
                is_battery_powered: true,
            },
            false,
        );
        engine.set_threshold(17).unwrap();
        assert!(engine.set_armed(true).unwrap().armed);

        power.set_status(battery_reading(16, false));
        power
            .next_readings
            .lock()
            .unwrap()
            .push_back(BatteryStatus {
                percentage: 16,
                is_battery_powered: true,
            });
        notifications.trigger_callback();
        assert_eq!(sleep.sleep_calls(), 0);
        assert!(engine.get_status().armed && prefs.read_armed().unwrap());
        assert_eq!(prefs.write_calls(), [true]);

        power.set_status(battery_reading(16, true));
        notifications.trigger_callback();
        notifications.trigger_callback();
        assert_eq!(sleep.sleep_calls(), 1);
        assert_eq!(prefs.write_calls(), [true, false]);
    }

    #[test]
    fn optional_only_sleep_rechecks_power_immediately_before_the_request() {
        let (engine, power, sleep, prefs, notifications, _) = setup_test_engine(
            BatteryStatus {
                percentage: 18,
                is_battery_powered: true,
            },
            false,
        );
        engine.set_threshold(17).unwrap();
        assert!(engine.set_armed(true).unwrap().armed);

        // The notification, pre-disarm check, status emission, and restoration
        // completion still see battery. The last check sees the charger.
        power.set_status(battery_reading(16, false));
        power
            .next_readings
            .lock()
            .unwrap()
            .extend(std::iter::repeat_n(
                BatteryStatus {
                    percentage: 16,
                    is_battery_powered: true,
                },
                4,
            ));
        notifications.trigger_callback();
        assert_eq!(sleep.sleep_calls(), 0);
        assert_eq!(prefs.write_calls(), [true, false]);
    }

    #[test]
    fn optional_sleep_that_reaches_the_floor_counts_across_wake_and_relaunch() {
        // Power can cross the floor at the notification, pre-disarm check,
        // status emission, restoration completion, or last qualifying read.
        for (above_floor_reads, level) in [(0, 15), (1, 14), (2, 15), (3, 14), (4, 15), (4, 14)] {
            let directory = tempfile::tempdir().unwrap();
            let power = Arc::new(MockPowerProvider::new(battery_reading(18, true)));
            let sleep = Arc::new(MockSleepRequester::new(Ok(())));
            let notifications = Arc::new(MockNotificationController::new());
            let reopen = || {
                BatterySleepEngine::new(
                    power.clone(),
                    sleep.clone(),
                    Arc::new(DiskPreferenceStore::new(directory.path())),
                    notifications.clone(),
                    Arc::new(|_| {}),
                )
            };
            let engine = reopen();
            engine.set_threshold(17).unwrap();
            assert!(engine.set_armed(true).unwrap().armed);

            power.set_status(battery_reading(level, true));
            power
                .next_readings
                .lock()
                .unwrap()
                .extend(std::iter::repeat_n(
                    BatteryStatus {
                        percentage: 16,
                        is_battery_powered: true,
                    },
                    above_floor_reads,
                ));
            notifications.trigger_callback();
            assert_eq!(
                sleep.sleep_calls(),
                1,
                "crossing after {above_floor_reads} readings at 16%"
            );
            assert!(!engine.get_status().armed);
            assert_eq!(
                DiskPreferenceStore::new(directory.path())
                    .read_critical_episode()
                    .unwrap(),
                CriticalEpisode::Handled,
                "crossing after {above_floor_reads} readings at 16% must persist the handled episode",
            );

            *sleep.sleep_epoch.lock().unwrap() = Some((1, 0));
            notifications.trigger_callback();
            assert_eq!(
                sleep.sleep_calls(),
                1,
                "wake at {level}% should not repeat sleep"
            );
            drop(engine);
            let relaunched = reopen();
            assert_eq!(
                sleep.sleep_calls(),
                1,
                "relaunch at {level}% should not repeat sleep"
            );
            assert!(!relaunched.get_status().armed);
        }
    }

    #[test]
    fn power_recheck_after_a_late_floor_crossing_applies_both_thresholds() {
        for (level, on_battery, expected_requests) in [(16, true, 1), (17, true, 0), (16, false, 0)]
        {
            let (engine, power, sleep, prefs, notifications, _) = setup_test_engine(
                BatteryStatus {
                    percentage: 18,
                    is_battery_powered: true,
                },
                false,
            );
            engine.set_threshold(17).unwrap();
            assert!(engine.set_armed(true).unwrap().armed);

            power.set_status(battery_reading(level, on_battery));
            power.next_readings.lock().unwrap().extend(
                std::iter::repeat_n(
                    BatteryStatus {
                        percentage: 16,
                        is_battery_powered: true,
                    },
                    4,
                )
                .chain([BatteryStatus {
                    percentage: 15,
                    is_battery_powered: true,
                }]),
            );
            notifications.trigger_callback();
            assert_eq!(
                sleep.sleep_calls(),
                expected_requests,
                "final reading was {level}%, battery={on_battery}"
            );
            assert_eq!(prefs.write_calls(), [true, false]);
            assert_eq!(engine.critical_episode_locked(), CriticalEpisode::Ready);

            power.set_status(battery_reading(15, true));
            notifications.trigger_callback();
            assert_eq!(
                sleep.sleep_calls(),
                expected_requests + 1,
                "the floor is still available"
            );
        }
    }

    #[test]
    fn charger_connected_while_checkpointing_critical_sleep_cancels_the_request() {
        let (engine, power, sleep, prefs, notifications, _) = setup_test_engine(
            BatteryStatus {
                percentage: 16,
                is_battery_powered: true,
            },
            false,
        );
        *prefs.charge_during_checkpoint.lock().unwrap() = Some(power.clone());
        power.set_status(battery_reading(15, true));
        notifications.trigger_callback();
        assert_eq!(sleep.sleep_calls(), 0);
        assert_eq!(engine.critical_episode_locked(), CriticalEpisode::Ready);

        power.set_status(battery_reading(15, true));
        notifications.trigger_callback();
        assert_eq!(sleep.sleep_calls(), 1);
    }

    #[test]
    fn interrupted_intent_retries_unless_a_later_sleep_is_observed() {
        struct InterruptAtRecheck(Arc<DiskPreferenceStore>);

        impl PowerSourceProvider for InterruptAtRecheck {
            fn query_power_status(&self) -> Result<Option<BatteryStatus>, String> {
                assert!(
                    !matches!(
                        self.0.read_critical_episode().unwrap(),
                        CriticalEpisode::Requesting(_)
                    ),
                    "process interrupted at the final power recheck"
                );
                battery_reading(15, true)
            }
        }

        for slept in [false, true] {
            let folder = tempfile::tempdir().unwrap();
            let interrupted_store = Arc::new(DiskPreferenceStore::new(folder.path()));
            let sleep = Arc::new(MockSleepRequester::new(Ok(())));
            *sleep.sleep_epoch.lock().unwrap() = Some((100, 0));
            let interrupted = std::panic::catch_unwind(|| {
                BatterySleepEngine::new(
                    Arc::new(InterruptAtRecheck(interrupted_store.clone())),
                    sleep.clone(),
                    interrupted_store.clone(),
                    Arc::new(MockNotificationController::new()),
                    Arc::new(|_| {}),
                )
            });
            assert!(interrupted.is_err());
            assert_eq!(sleep.sleep_calls(), 0);
            assert!(matches!(
                interrupted_store.read_critical_episode().unwrap(),
                CriticalEpisode::Requesting(_)
            ));

            if slept {
                *sleep.sleep_epoch.lock().unwrap() = Some((101, 0));
            }
            let store = Arc::new(DiskPreferenceStore::new(folder.path()));
            let _relaunched = BatterySleepEngine::new(
                Arc::new(MockPowerProvider::new(battery_reading(15, true))),
                sleep.clone(),
                store.clone(),
                Arc::new(MockNotificationController::new()),
                Arc::new(|_| {}),
            );
            assert_eq!(sleep.sleep_calls(), usize::from(!slept));
            assert_eq!(
                store.read_critical_episode().unwrap(),
                CriticalEpisode::Handled
            );
        }
    }

    #[test]
    fn recharge_during_restore_rebases_the_critical_sleep_evidence() {
        let (_engine, power, sleep, _, notifications, _) = setup_test_engine(
            BatteryStatus {
                percentage: 16,
                is_battery_powered: true,
            },
            false,
        );
        *sleep.override_active.lock().unwrap() = true;
        *sleep.restored.lock().unwrap() = false;
        power.set_status(battery_reading(15, true));
        notifications.trigger_callback();
        *sleep.sleep_epoch.lock().unwrap() = Some((1, 0));
        power.set_status(battery_reading(16, false));
        notifications.trigger_callback();
        power.set_status(battery_reading(15, true));
        notifications.trigger_callback();
        assert_eq!(sleep.sleep_calls(), 0);

        *sleep.restored.lock().unwrap() = true;
        sleep.run_retry();
        notifications.trigger_callback();
        assert_eq!(
            sleep.sleep_calls(),
            1,
            "the previous epoch cannot satisfy the new episode"
        );
    }

    #[test]
    fn restore_resumed_on_ac_rebases_sleep_evidence_before_an_unplug() {
        let directory = tempfile::tempdir().unwrap();
        let power = Arc::new(MockPowerProvider::new(battery_reading(15, true)));
        let sleep = Arc::new(MockSleepRequester::new(Ok(())));
        let notifications = Arc::new(MockNotificationController::new());
        let launch = || {
            BatterySleepEngine::new(
                power.clone(),
                sleep.clone(),
                Arc::new(DiskPreferenceStore::new(directory.path())),
                notifications.clone(),
                Arc::new(|_| {}),
            )
        };
        *sleep.sleep_epoch.lock().unwrap() = Some((100, 0));
        *sleep.override_active.lock().unwrap() = true;
        *sleep.restored.lock().unwrap() = false;
        drop(launch());
        sleep.run_retry(); // The previous process's callback has no engine to resume.

        power.set_status(battery_reading(16, false));
        let engine = launch();
        power.set_status(battery_reading(15, true));
        *sleep.sleep_epoch.lock().unwrap() = Some((101, 0));
        *sleep.restored.lock().unwrap() = true;
        *sleep.override_active.lock().unwrap() = false;
        if sleep.retry.lock().unwrap().is_some() {
            sleep.run_retry();
        }
        notifications.trigger_callback();
        assert_eq!(
            sleep.sleep_calls(),
            0,
            "restoration already put the Mac to sleep after unplugging"
        );
        assert_eq!(engine.critical_episode_locked(), CriticalEpisode::Handled);
    }

    #[test]
    fn restore_evidence_expires_on_ac_before_an_unrelated_sleep() {
        for charger_at_checkpoint in [false, true] {
            let (engine, power, sleep, prefs, notifications, _) = setup_test_engine(
                BatteryStatus {
                    percentage: 16,
                    is_battery_powered: true,
                },
                false,
            );
            *sleep.sleep_epoch.lock().unwrap() = Some((100, 0));
            *sleep.override_active.lock().unwrap() = true;
            *sleep.restored.lock().unwrap() = false;
            power.set_status(battery_reading(15, true));
            notifications.trigger_callback();
            if charger_at_checkpoint {
                *prefs.charge_during_checkpoint.lock().unwrap() = Some(power.clone());
            } else {
                power.set_status(battery_reading(15, false));
                *sleep.sleep_epoch.lock().unwrap() = None;
            }
            *sleep.restored.lock().unwrap() = true;
            sleep.run_retry();
            assert_eq!(sleep.sleep_calls(), 0);
            assert_eq!(engine.critical_episode_locked(), CriticalEpisode::Ready);

            *sleep.sleep_epoch.lock().unwrap() = Some((101, 0));
            power.set_status(battery_reading(15, true));
            notifications.trigger_callback();
            assert_eq!(
                sleep.sleep_calls(),
                1,
                "a later sleep on AC must not satisfy this unplug"
            );
            assert_eq!(engine.critical_episode_locked(), CriticalEpisode::Handled);
        }
    }

    #[test]
    fn interrupted_request_expires_once_ac_is_confirmed_without_sleep() {
        let directory = tempfile::tempdir().unwrap();
        let store = Arc::new(DiskPreferenceStore::new(directory.path()));
        let power = Arc::new(MockPowerProvider::new(battery_reading(15, false)));
        let sleep = Arc::new(MockSleepRequester::new(Ok(())));
        let notifications = Arc::new(MockNotificationController::new());
        *sleep.sleep_epoch.lock().unwrap() = Some((100, 0));
        store
            .write_critical_episode(CriticalEpisode::Requesting(SleepEvidence::capture(
                sleep.as_ref(),
            )))
            .unwrap();
        let engine = BatterySleepEngine::new(
            power.clone(),
            sleep.clone(),
            store.clone(),
            notifications.clone(),
            Arc::new(|_| {}),
        );
        assert_eq!(
            store.read_critical_episode().unwrap(),
            CriticalEpisode::Ready
        );
        assert_eq!(sleep.sleep_calls(), 0);

        *sleep.sleep_epoch.lock().unwrap() = Some((101, 0));
        power.set_status(battery_reading(15, true));
        notifications.trigger_callback();
        assert_eq!(sleep.sleep_calls(), 1);
        assert_eq!(engine.critical_episode_locked(), CriticalEpisode::Handled);
    }

    #[test]
    fn recharge_during_restore_rechecks_the_deferred_optional_rule_on_completion() {
        for (on_battery, slept_after_recovery, expected_requests) in
            [(true, false, 2), (true, true, 1), (false, false, 1)]
        {
            let (engine, power, sleep, prefs, notifications, _) = setup_test_engine(
                BatteryStatus {
                    percentage: 15,
                    is_battery_powered: true,
                },
                false,
            );
            engine.set_threshold(17).unwrap();
            assert!(engine.set_armed(true).unwrap().waiting_for_recharge);
            power.set_status(battery_reading(15, false));
            notifications.trigger_callback();
            *sleep.sleep_epoch.lock().unwrap() = Some((100, 0));
            *sleep.override_active.lock().unwrap() = true;
            *sleep.restored.lock().unwrap() = false;
            power.set_status(battery_reading(15, true));
            notifications.trigger_callback();

            *sleep.sleep_epoch.lock().unwrap() = Some((101, 0));
            power.set_status(battery_reading(16, false));
            notifications.trigger_callback();
            power.set_status(battery_reading(16, on_battery));
            notifications.trigger_callback();
            if slept_after_recovery {
                *sleep.sleep_epoch.lock().unwrap() = Some((102, 0));
            }
            *sleep.restored.lock().unwrap() = true;
            sleep.run_retry();
            assert_eq!(
                sleep.sleep_calls(),
                expected_requests,
                "no subsequent power callback is needed"
            );
            assert_eq!(engine.get_status().armed, !on_battery);
            assert_eq!(
                prefs.write_calls(),
                if on_battery {
                    vec![true, false]
                } else {
                    vec![true]
                }
            );
        }
    }

    #[test]
    fn sleep_after_recharge_counts_even_when_the_low_power_notification_arrives_after_wake() {
        let (engine, power, sleep, _, notifications, _) = setup_test_engine(
            BatteryStatus {
                percentage: 17,
                is_battery_powered: true,
            },
            false,
        );
        *sleep.override_active.lock().unwrap() = true;
        *sleep.restored.lock().unwrap() = false;
        power.set_status(battery_reading(15, true));
        notifications.trigger_callback();
        *sleep.sleep_epoch.lock().unwrap() = Some((100, 0));
        power.set_status(battery_reading(16, false));
        notifications.trigger_callback();

        power.set_status(battery_reading(15, true));
        *sleep.sleep_epoch.lock().unwrap() = Some((101, 0));
        *sleep.restored.lock().unwrap() = true;
        notifications.trigger_callback();
        sleep.run_retry();
        assert_eq!(sleep.sleep_calls(), 0);
        assert_eq!(engine.critical_episode_locked(), CriticalEpisode::Handled);
    }

    #[test]
    fn reset_timestamp_cannot_satisfy_a_persisted_restore() {
        let directory = tempfile::tempdir().unwrap();
        let store = Arc::new(DiskPreferenceStore::new(directory.path()));
        let sleep = Arc::new(MockSleepRequester::new(Ok(())));
        *sleep.sleep_epoch.lock().unwrap() = Some((100, 0));
        store
            .write_critical_episode(CriticalEpisode::Restoring(SleepEvidence::capture(
                sleep.as_ref(),
            )))
            .unwrap();

        *sleep.sleep_epoch.lock().unwrap() = Some((0, 0));
        let _relaunched = BatterySleepEngine::new(
            Arc::new(MockPowerProvider::new(battery_reading(15, true))),
            sleep.clone(),
            store.clone(),
            Arc::new(MockNotificationController::new()),
            Arc::new(|_| {}),
        );
        assert_eq!(sleep.sleep_calls(), 1);
        assert_eq!(
            store.read_critical_episode().unwrap(),
            CriticalEpisode::Handled
        );
    }

    #[test]
    fn restoration_checks_sleep_clocks_and_bounds_missing_evidence_retries() {
        for independent_sleep_observed in [false, true] {
            let (engine, power, sleep, _, notifications, _) = setup_test_engine(
                BatteryStatus {
                    percentage: 16,
                    is_battery_powered: true,
                },
                false,
            );
            *sleep.sleep_epoch.lock().unwrap() = None;
            if independent_sleep_observed {
                *sleep.sleep_clocks.lock().unwrap() = Some(SleepClocks {
                    boot: [1; 16],
                    continuous_ns: 1_000_000_000,
                    awake_ns: 1_000_000_000,
                });
            }
            *sleep.override_active.lock().unwrap() = true;
            *sleep.restored.lock().unwrap() = false;
            power.set_status(battery_reading(15, true));
            notifications.trigger_callback();
            *sleep.restored.lock().unwrap() = true;
            if independent_sleep_observed {
                *sleep.sleep_clocks.lock().unwrap() = Some(SleepClocks {
                    boot: [1; 16],
                    continuous_ns: 2_000_000_000,
                    awake_ns: 1_100_000_000,
                });
            }
            sleep.run_retry();
            assert_eq!(sleep.sleep_calls(), 0);
            if !independent_sleep_observed {
                for _ in 0..SLEEP_EVIDENCE_RETRIES {
                    sleep.run_retry();
                }
            }
            notifications.trigger_callback();
            assert_eq!(
                sleep.sleep_calls(),
                usize::from(!independent_sleep_observed)
            );
            assert!(sleep.retry.lock().unwrap().is_none());
            assert_eq!(engine.get_status().error, None);
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn native_sleep_clocks_have_a_comparable_boot_sample() {
        let before = MacSleepRequester
            .sleep_clocks()
            .expect("Darwin sleep clocks");
        let after = MacSleepRequester
            .sleep_clocks()
            .expect("Darwin sleep clocks");
        assert_eq!(before.boot, after.boot);
        assert!(after.suspended_since(before).is_some());
    }

    #[test]
    fn optional_arm_after_the_floor_reports_deferral_until_recharge() {
        let (engine, power, sleep, prefs, notifications, _) = setup_test_engine(
            BatteryStatus {
                percentage: 15,
                is_battery_powered: true,
            },
            false,
        );
        assert_eq!(sleep.sleep_calls(), 1);
        engine.set_threshold(17).unwrap();
        let armed = engine.set_armed(true).unwrap();
        assert!(armed.armed && armed.waiting_for_recharge && armed.error.is_none());
        assert!(prefs.read_armed().unwrap());
        assert_eq!(sleep.sleep_calls(), 1);

        power.set_status(battery_reading(16, false));
        notifications.trigger_callback();
        let charging = engine.get_status();
        assert!(charging.armed && !charging.waiting_for_recharge);
        power.set_status(battery_reading(16, true));
        notifications.trigger_callback();
        assert_eq!(sleep.sleep_calls(), 2);
        assert!(!engine.get_status().armed);
    }

    #[test]
    fn new_charge_episode_after_confirmed_restoration_can_sleep_without_an_epoch() {
        let (_engine, power, sleep, _, notifications, _) = setup_test_engine(
            BatteryStatus {
                percentage: 16,
                is_battery_powered: true,
            },
            false,
        );
        *sleep.override_active.lock().unwrap() = true;
        *sleep.restored.lock().unwrap() = false;
        power.set_status(battery_reading(15, true));
        notifications.trigger_callback();

        *sleep.sleep_epoch.lock().unwrap() = None;
        *sleep.restored.lock().unwrap() = true;
        sleep.run_retry();
        assert_eq!(sleep.sleep_calls(), 0);
        power.set_status(battery_reading(16, false));
        notifications.trigger_callback();
        power.set_status(battery_reading(15, true));
        notifications.trigger_callback();
        sleep.run_retry();
        assert_eq!(sleep.sleep_calls(), 1);
        assert!(sleep.retry.lock().unwrap().is_none());
    }

    #[test]
    fn restoration_retries_missing_sleep_evidence_and_skips_sleep_if_the_mac_already_slept() {
        for (baseline_missing, slept_during_restore) in
            [(false, false), (false, true), (true, false), (true, true)]
        {
            let (engine, power, sleep, _, notifications, _) = setup_test_engine(
                BatteryStatus {
                    percentage: 16,
                    is_battery_powered: true,
                },
                false,
            );
            *sleep.restored.lock().unwrap() = false;
            *sleep.override_active.lock().unwrap() = true;
            if baseline_missing {
                *sleep.sleep_epoch.lock().unwrap() = None;
            }
            power.set_status(battery_reading(15, true));
            notifications.trigger_callback();
            *sleep.sleep_epoch.lock().unwrap() = None;
            *sleep.restored.lock().unwrap() = true;
            sleep.run_retry();
            assert_eq!(sleep.sleep_calls(), 0);
            assert_eq!(
                engine.get_status().error.as_deref(),
                Some("Waiting to verify the last system sleep time")
            );
            sleep.run_retry();
            assert_eq!(sleep.sleep_calls(), 0);

            let observed = match engine.critical_episode_locked() {
                CriticalEpisode::Restoring(evidence) => evidence.observed_at.unwrap(),
                other => panic!("expected persisted restoration evidence, got {other:?}"),
            };
            *sleep.sleep_epoch.lock().unwrap() = Some(if slept_during_restore {
                (observed.0 + 1, 0)
            } else {
                (0, 0)
            });
            sleep.run_retry();
            notifications.trigger_callback();
            assert_eq!(sleep.sleep_calls(), usize::from(!slept_during_restore));
            assert!(sleep.retry.lock().unwrap().is_none());
            assert_eq!(engine.get_status().error, None);
        }
    }

    #[test]
    fn handled_critical_sleep_survives_relaunch_and_rearms_from_an_observed_recharge() {
        let folder = tempfile::tempdir().unwrap();
        let store = || Arc::new(DiskPreferenceStore::new(folder.path()));
        let power = Arc::new(MockPowerProvider::new(battery_reading(15, true)));
        let sleep = Arc::new(MockSleepRequester::new(Ok(())));
        let launch = || {
            BatterySleepEngine::new(
                power.clone(),
                sleep.clone(),
                store(),
                Arc::new(MockNotificationController::new()),
                Arc::new(|_| {}),
            )
        };
        drop(launch());
        assert_eq!(sleep.sleep_calls(), 1, "first launch at 15%");
        assert_eq!(
            store().read_critical_episode().unwrap(),
            CriticalEpisode::Handled
        );
        assert!(
            !store().path.exists(),
            "the optional preference remains separate"
        );

        *sleep.sleep_epoch.lock().unwrap() = Some((1, 0));
        drop(launch());
        assert_eq!(
            sleep.sleep_calls(),
            1,
            "relaunch after wake at the same level"
        );
        power.set_status(Ok(None));
        drop(launch());
        assert_eq!(
            store().read_critical_episode().unwrap(),
            CriticalEpisode::Handled
        );
        power.set_status(battery_reading(16, false));
        drop(launch());
        assert_eq!(
            store().read_critical_episode().unwrap(),
            CriticalEpisode::Ready
        );
        power.set_status(battery_reading(15, true));
        drop(launch());
        assert_eq!(
            sleep.sleep_calls(),
            2,
            "a new episode after the observed recharge"
        );
    }

    #[test]
    fn relaunch_after_lid_restore_caused_sleep_uses_the_saved_evidence() {
        let folder = tempfile::tempdir().unwrap();
        let store = || Arc::new(DiskPreferenceStore::new(folder.path()));
        let power = Arc::new(MockPowerProvider::new(battery_reading(15, true)));
        let sleep = Arc::new(MockSleepRequester::new(Ok(())));
        let launch = || {
            BatterySleepEngine::new(
                power.clone(),
                sleep.clone(),
                store(),
                Arc::new(MockNotificationController::new()),
                Arc::new(|_| {}),
            )
        };
        *sleep.override_active.lock().unwrap() = true;
        *sleep.restored.lock().unwrap() = false;
        drop(launch());
        assert_eq!(sleep.sleep_calls(), 0);
        assert!(matches!(
            store().read_critical_episode().unwrap(),
            CriticalEpisode::Restoring(_)
        ));
        sleep.run_retry(); // The previous engine was dropped. Its callback owns only a weak reference.

        *sleep.sleep_epoch.lock().unwrap() = Some((1, 0));
        *sleep.override_active.lock().unwrap() = false;
        *sleep.restored.lock().unwrap() = true;
        let relaunched = launch();
        assert_eq!(sleep.sleep_calls(), 0);
        assert_eq!(
            store().read_critical_episode().unwrap(),
            CriticalEpisode::Handled
        );
        assert_eq!(relaunched.get_status().error, None);
    }

    #[test]
    fn critical_floor_runs_with_every_idle_awake_mode() {
        use crate::{KeepAwakeMode::*, PowerController, keep_awake::tests::mock_idle_assertions};

        for (mode, working, active) in [
            (Off, true, false),
            (Agent, false, false),
            (Agent, true, true),
            (On, false, true),
        ] {
            let (engine, power, sleep, _, notifications, _) = setup_test_engine(
                BatteryStatus {
                    is_battery_powered: true,
                    percentage: 20,
                },
                false,
            );
            let controller = PowerController {
                idle: mock_idle_assertions(),
                battery: Some(engine),
                battery_unavailable: None,
                #[cfg(target_os = "macos")]
                power_owner: None,
                closed: false,
                _main_thread: std::marker::PhantomData,
            };
            assert_eq!(controller.set_display_awake(mode, working), Ok(active));
            assert_eq!(controller.set_system_awake(mode, working), Ok(active));
            power.set_status(Ok(Some(BatteryStatus {
                is_battery_powered: true,
                percentage: 15,
            })));
            notifications.trigger_callback();
            assert_eq!(sleep.sleep_calls(), 1, "{mode:?}, working={working}");
            assert!(!controller.battery_sleep_status().armed);
        }
    }

    #[test]
    fn critical_floor_stays_independent_of_unknown_startup_and_unreadable_preferences() {
        let power = Arc::new(MockPowerProvider::new(Err("power source missing".into())));
        let sleep = Arc::new(MockSleepRequester::new(Ok(())));
        let prefs = Arc::new(MockPreferenceStore::new(false));
        *prefs.armed.lock().unwrap() = Err("saved optional arm unreadable".into());
        let notifications = Arc::new(MockNotificationController::new());
        let engine = BatterySleepEngine::new(
            power.clone(),
            sleep.clone(),
            prefs.clone(),
            notifications.clone(),
            Arc::new(|_| {}),
        );
        assert!(notifications.is_started());
        assert!(!engine.get_status().supported);
        assert_eq!(sleep.sleep_calls(), 0);

        for reading in [
            Ok(None),
            Ok(Some(BatteryStatus {
                is_battery_powered: false,
                percentage: 5,
            })),
            Ok(Some(BatteryStatus {
                is_battery_powered: true,
                percentage: 16,
            })),
        ] {
            power.set_status(reading);
            notifications.trigger_callback();
            assert_eq!(sleep.sleep_calls(), 0);
        }
        power.set_status(Ok(Some(BatteryStatus {
            is_battery_powered: true,
            percentage: 4,
        })));
        notifications.trigger_callback();
        assert_eq!(sleep.sleep_calls(), 1);
        assert_eq!(
            engine.get_status().error.as_deref(),
            Some("saved optional arm unreadable")
        );
        assert!(prefs.write_calls().is_empty());
    }

    #[test]
    fn low_episode_rearms_only_after_a_confirmed_reading_above_the_floor() {
        let (_engine, power, sleep, _, notifications, _) = setup_test_engine(
            BatteryStatus {
                is_battery_powered: true,
                percentage: 16,
            },
            false,
        );
        for (reading, expected_calls) in [
            (
                Ok(Some(BatteryStatus {
                    is_battery_powered: true,
                    percentage: 15,
                })),
                1,
            ),
            (
                Ok(Some(BatteryStatus {
                    is_battery_powered: false,
                    percentage: 15,
                })),
                1,
            ),
            (Ok(None), 1),
            (
                Ok(Some(BatteryStatus {
                    is_battery_powered: true,
                    percentage: 8,
                })),
                1,
            ),
            (
                Ok(Some(BatteryStatus {
                    is_battery_powered: false,
                    percentage: 16,
                })),
                1,
            ),
            (
                Ok(Some(BatteryStatus {
                    is_battery_powered: true,
                    percentage: 9,
                })),
                2,
            ),
        ] {
            // Each confirmed sample is delivered by the same notification callback.
            power.set_status(reading);
            notifications.trigger_callback();
            assert_eq!(sleep.sleep_calls(), expected_calls);
        }
    }

    #[test]
    fn earlier_optional_sleep_consumes_once_and_keeps_the_critical_floor_live() {
        let (engine, power, sleep, prefs, notifications, _) = setup_test_engine(
            BatteryStatus {
                is_battery_powered: true,
                percentage: 80,
            },
            false,
        );
        engine.set_threshold(25).unwrap();
        assert!(engine.set_armed(true).unwrap().armed);
        for (percentage, expected_calls) in [(25, 0), (24, 1), (16, 1), (15, 2), (14, 2)] {
            power.set_status(Ok(Some(BatteryStatus {
                is_battery_powered: true,
                percentage,
            })));
            notifications.trigger_callback();
            assert_eq!(sleep.sleep_calls(), expected_calls);
        }
        assert!(!engine.get_status().armed);
        assert_eq!(prefs.write_calls(), [true, false]);
    }

    #[test]
    fn critical_floor_runs_even_if_the_optional_rule_cannot_be_disarmed() {
        let (engine, power, sleep, prefs, notifications, _) = setup_test_engine(
            BatteryStatus {
                is_battery_powered: true,
                percentage: 80,
            },
            true,
        );
        *prefs.write_fail_on_false.lock().unwrap() = true;
        power.set_status(Ok(Some(BatteryStatus {
            is_battery_powered: true,
            percentage: 5,
        })));
        notifications.trigger_callback();
        notifications.trigger_callback();
        assert_eq!(sleep.sleep_calls(), 1);
        assert!(engine.get_status().armed);
        assert!(
            engine
                .get_status()
                .error
                .unwrap()
                .contains("Persistence failure disarming sleep")
        );
    }

    #[test]
    fn switching_the_optional_rule_off_during_restore_does_not_cancel_the_floor() {
        let (engine, power, sleep, _, notifications, _) = setup_test_engine(
            BatteryStatus {
                is_battery_powered: true,
                percentage: 20,
            },
            true,
        );
        *sleep.restored.lock().unwrap() = false;
        power.set_status(Ok(Some(BatteryStatus {
            is_battery_powered: true,
            percentage: 15,
        })));
        notifications.trigger_callback();
        engine.set_armed(false).unwrap();
        notifications.trigger_callback();
        assert_eq!(sleep.sleep_calls(), 0);
        *sleep.restored.lock().unwrap() = true;
        sleep.run_retry();
        notifications.trigger_callback();
        assert_eq!(sleep.sleep_calls(), 1);
    }

    #[test]
    fn critical_restore_rechecks_unknown_power_and_remembers_sleep_during_restore() {
        for mac_slept in [false, true] {
            let (_engine, power, sleep, prefs, notifications, _) = setup_test_engine(
                BatteryStatus {
                    is_battery_powered: true,
                    percentage: 20,
                },
                false,
            );
            *sleep.restored.lock().unwrap() = false;
            let low = Ok(Some(BatteryStatus {
                is_battery_powered: true,
                percentage: 9,
            }));
            power.set_status(low.clone());
            notifications.trigger_callback();
            assert_eq!(sleep.sleep_calls(), 0);
            power.set_status(Ok(None));
            *sleep.restored.lock().unwrap() = true;
            if mac_slept {
                *sleep.sleep_epoch.lock().unwrap() = Some((1, 0));
            }
            sleep.run_retry();
            assert_eq!(sleep.sleep_calls(), 0);

            power.set_status(low);
            notifications.trigger_callback();
            assert_eq!(sleep.sleep_calls(), usize::from(!mac_slept));
            assert!(prefs.write_calls().is_empty());
        }
    }

    #[test]
    fn closed_lid_override_enabled_on_ac_yields_on_unplug_without_repeating_sleep() {
        let (_engine, power, sleep, _, notifications, _) = setup_test_engine(
            BatteryStatus {
                is_battery_powered: true,
                percentage: 9,
            },
            false,
        );
        assert_eq!(sleep.sleep_calls(), 1);
        power.set_status(Ok(Some(BatteryStatus {
            is_battery_powered: false,
            percentage: 9,
        })));
        *sleep.restored.lock().unwrap() = false;
        *sleep.override_active.lock().unwrap() = true;
        notifications.trigger_callback();
        assert!(sleep.retry.lock().unwrap().is_none());
        assert!(*sleep.override_active.lock().unwrap());

        power.set_status(Ok(Some(BatteryStatus {
            is_battery_powered: true,
            percentage: 9,
        })));
        notifications.trigger_callback();
        assert!(sleep.retry.lock().unwrap().is_some());
        *sleep.restored.lock().unwrap() = true;
        sleep.run_retry();
        assert!(!sleep.has_sleep_override());
        assert_eq!(sleep.sleep_calls(), 1);
    }

    #[test]
    fn test_ac_power_does_not_sleep() {
        let (engine, power_provider, sleep_req, _, notif_ctrl, _) = setup_test_engine(
            BatteryStatus {
                is_battery_powered: false, // On AC power
                percentage: 5,             // below 10%
            },
            false,
        );

        let status = engine.set_armed(true).expect("arm should succeed");
        assert!(status.armed);
        assert_eq!(sleep_req.sleep_calls(), 0);

        power_provider.set_status(Ok(Some(BatteryStatus {
            is_battery_powered: false,
            percentage: 4,
        })));
        notif_ctrl.trigger_callback();

        assert_eq!(sleep_req.sleep_calls(), 0);
        assert!(engine.get_status().armed);
    }

    #[test]
    fn low_battery_waits_for_restoration_and_rechecks_power_before_sleep() {
        for (connect_charger, asleep_since_release) in
            [(false, false), (true, false), (false, true)]
        {
            let (engine, power, sleep, prefs, notifications, _) = setup_test_engine(
                BatteryStatus {
                    is_battery_powered: true,
                    percentage: 70,
                },
                false,
            );
            *sleep.restored.lock().unwrap() = false;
            assert!(engine.set_armed(true).unwrap().armed);
            assert!(sleep.retry.lock().unwrap().is_none());

            power.set_status(Ok(Some(BatteryStatus {
                is_battery_powered: true,
                percentage: 9,
            })));
            notifications.trigger_callback();
            assert!(!prefs.read_armed().unwrap());
            assert_eq!(sleep.sleep_calls(), 0);
            assert_eq!(
                engine.get_status().error.as_deref(),
                Some("Waiting for normal sleep to be restored")
            );
            assert!(engine.set_armed(true).is_err());
            assert!(engine.set_threshold(20).is_err());
            sleep.run_retry();
            assert_eq!(sleep.sleep_calls(), 0);

            if connect_charger {
                power.set_status(Ok(Some(BatteryStatus {
                    is_battery_powered: false,
                    percentage: 9,
                })));
            }
            if asleep_since_release {
                *sleep.sleep_epoch.lock().unwrap() = Some((1, 0));
            }
            *sleep.restored.lock().unwrap() = true;
            sleep.run_retry();
            assert_eq!(
                sleep.sleep_calls(),
                usize::from(!connect_charger && !asleep_since_release)
            );
            assert_eq!(engine.get_status().error, None);
            assert!(notifications.is_started());
            assert!(sleep.retry.lock().unwrap().is_none());
        }
    }

    #[test]
    fn an_armed_low_charge_only_preempts_keep_awake_after_unplugging() {
        let (engine, power, sleep, prefs, notifications, _) = setup_test_engine(
            BatteryStatus {
                is_battery_powered: false,
                percentage: 9,
            },
            false,
        );
        *sleep.restored.lock().unwrap() = false;
        assert!(engine.set_armed(true).unwrap().armed);
        assert!(prefs.read_armed().unwrap());
        assert!(sleep.retry.lock().unwrap().is_none());

        power.set_status(Ok(Some(BatteryStatus {
            is_battery_powered: true,
            percentage: 9,
        })));
        notifications.trigger_callback();
        assert!(!prefs.read_armed().unwrap());
        assert_eq!(sleep.sleep_calls(), 0);
        *sleep.restored.lock().unwrap() = true;
        sleep.run_retry();
        assert_eq!(sleep.sleep_calls(), 1);
    }

    #[test]
    fn critical_floor_leaves_saved_strict_optional_thresholds_armed() {
        for threshold in [12, 15] {
            let directory = tempfile::tempdir().unwrap();
            let prefs = Arc::new(DiskPreferenceStore::new(directory.path()));
            prefs.write_threshold(threshold).unwrap();
            prefs.arm().unwrap();

            let sleep = Arc::new(MockSleepRequester::new(Ok(())));
            let engine = BatterySleepEngine::new(
                Arc::new(MockPowerProvider::new(battery_reading(15, true))),
                sleep.clone(),
                prefs.clone(),
                Arc::new(MockNotificationController::new()),
                Arc::new(|_| {}),
            );

            assert_eq!(sleep.sleep_calls(), 1);
            assert!(engine.get_status().armed);
            assert!(prefs.read_armed().unwrap());
            assert_eq!(prefs.read_threshold().unwrap(), threshold);
        }
    }

    #[test]
    fn test_below_10_percent_sleeps_and_disarms() {
        let (engine, power_provider, sleep_req, pref_store, notif_ctrl, emitted) =
            setup_test_engine(
                BatteryStatus {
                    is_battery_powered: true,
                    percentage: 50,
                },
                false,
            );

        engine.set_armed(true).expect("arm should succeed");
        assert_eq!(sleep_req.sleep_calls(), 0);
        assert!(notif_ctrl.is_started());

        power_provider.set_status(Ok(Some(BatteryStatus {
            is_battery_powered: true,
            percentage: 9,
        })));
        notif_ctrl.trigger_callback();

        assert_eq!(sleep_req.sleep_calls(), 1);
        assert!(!engine.get_status().armed);
        assert!(notif_ctrl.is_started());

        let writes = pref_store.write_calls();
        assert_eq!(writes, vec![true, false]);

        let events = emitted.lock().unwrap();
        let last_event = events.last().expect("must have emitted event");
        assert!(!last_event.armed);
        assert_eq!(last_event.battery_level, Some(9));
    }

    #[test]
    fn durable_disarm_and_status_precede_closed_lid_restore() {
        struct ObserveRestore {
            prefs: Arc<DiskPreferenceStore>,
            statuses: Arc<Mutex<Vec<BatterySleepStatus>>>,
            notifications: Arc<MockNotificationController>,
            sleeps: Mutex<usize>,
        }

        impl SleepRequester for ObserveRestore {
            fn prepare_sleep(&self) -> bool {
                assert!(!self.prefs.read_armed().unwrap());
                assert!(!self.statuses.lock().unwrap().last().unwrap().armed);
                assert!(self.notifications.is_started());
                true
            }

            fn request_sleep(&self) -> Result<(), String> {
                *self.sleeps.lock().unwrap() += 1;
                Ok(())
            }
        }

        let directory = tempfile::tempdir().unwrap();
        let prefs = Arc::new(DiskPreferenceStore::new(directory.path()));
        prefs.write_threshold(25).unwrap();
        let notifications = Arc::new(MockNotificationController::new());
        let statuses = Arc::new(Mutex::new(Vec::new()));
        let sleep = Arc::new(ObserveRestore {
            prefs: prefs.clone(),
            statuses: statuses.clone(),
            notifications: notifications.clone(),
            sleeps: Mutex::new(0),
        });
        let engine = BatterySleepEngine::new(
            Arc::new(MockPowerProvider::new(Ok(Some(BatteryStatus {
                is_battery_powered: true,
                percentage: 24,
            })))),
            sleep.clone(),
            prefs,
            notifications,
            Arc::new(move |status| statuses.lock().unwrap().push(status)),
        );
        assert!(!engine.set_armed(true).unwrap().armed);
        assert_eq!(*sleep.sleeps.lock().unwrap(), 1);
    }

    #[test]
    fn engine_drop_stops_monitoring_and_keeps_the_saved_arm() {
        let (engine, _, sleep, prefs, notifications, _) = setup_test_engine(
            BatteryStatus {
                is_battery_powered: true,
                percentage: 50,
            },
            true,
        );
        assert!(notifications.is_started());
        drop(engine);
        assert!(!notifications.is_started());
        assert!(prefs.read_armed().unwrap());
        assert_eq!(sleep.sleep_calls(), 0);
    }

    #[test]
    fn test_repeated_callbacks_only_sleeps_once() {
        let (engine, power_provider, sleep_req, _, notif_ctrl, _) = setup_test_engine(
            BatteryStatus {
                is_battery_powered: true,
                percentage: 50,
            },
            false,
        );

        engine.set_armed(true).expect("arm should succeed");

        power_provider.set_status(Ok(Some(BatteryStatus {
            is_battery_powered: true,
            percentage: 8,
        })));

        notif_ctrl.trigger_callback();
        notif_ctrl.trigger_callback();
        notif_ctrl.trigger_callback();

        assert_eq!(sleep_req.sleep_calls(), 1);
    }

    #[test]
    fn test_disabled_then_rearm() {
        let (engine, _, _, pref_store, notif_ctrl, _) = setup_test_engine(
            BatteryStatus {
                is_battery_powered: true,
                percentage: 80,
            },
            false,
        );

        engine.set_armed(true).expect("arm should succeed");
        assert!(engine.get_status().armed);
        assert!(notif_ctrl.is_started());

        engine.set_armed(false).expect("disarm should succeed");
        assert!(!engine.get_status().armed);
        assert!(notif_ctrl.is_started());

        engine.set_armed(true).expect("re-arm should succeed");
        assert!(engine.get_status().armed);
        assert!(notif_ctrl.is_started());

        let writes = pref_store.write_calls();
        assert_eq!(writes, vec![true, false, true]);
    }

    #[test]
    fn persistence_failure_prevents_optional_sleep_above_the_floor() {
        let (engine, power_provider, sleep_req, pref_store, notif_ctrl, _) = setup_test_engine(
            BatteryStatus {
                is_battery_powered: true,
                percentage: 50,
            },
            false,
        );

        engine.set_threshold(30).unwrap();
        engine.set_armed(true).expect("arm should succeed");
        *pref_store.write_fail_on_false.lock().unwrap() = true;

        power_provider.set_status(Ok(Some(BatteryStatus {
            is_battery_powered: true,
            percentage: 20,
        })));
        notif_ctrl.trigger_callback();

        assert_eq!(sleep_req.sleep_calls(), 0);
        let status = engine.get_status();
        assert!(status.error.is_some());
        assert!(
            status
                .error
                .unwrap()
                .contains("Persistence failure disarming sleep")
        );
    }

    #[test]
    fn test_sleep_failure_disarms_with_error() {
        let (engine, power_provider, sleep_req, _, notif_ctrl, _) = setup_test_engine(
            BatteryStatus {
                is_battery_powered: true,
                percentage: 50,
            },
            false,
        );

        *sleep_req.result.lock().unwrap() = Err("IOPMSleepSystem permission denied".to_string());
        engine.set_armed(true).expect("arm should succeed");

        power_provider.set_status(Ok(Some(BatteryStatus {
            is_battery_powered: true,
            percentage: 7,
        })));
        notif_ctrl.trigger_callback();

        assert_eq!(sleep_req.sleep_calls(), 1);
        let status = engine.get_status();
        assert!(!status.armed);
        assert!(status.error.is_some());
        assert!(
            status
                .error
                .unwrap()
                .contains("IOPMSleepSystem permission denied")
        );
        notif_ctrl.trigger_callback();
        assert_eq!(sleep_req.sleep_calls(), 1);
        power_provider.set_status(Ok(Some(BatteryStatus {
            is_battery_powered: false,
            percentage: 16,
        })));
        notif_ctrl.trigger_callback();
        assert_eq!(engine.get_status().error, None);
        power_provider.set_status(Ok(Some(BatteryStatus {
            is_battery_powered: true,
            percentage: 15,
        })));
        notif_ctrl.trigger_callback();
        assert_eq!(sleep_req.sleep_calls(), 2);
    }

    #[test]
    fn test_already_low_on_arm_sleeps_immediately() {
        let (engine, _, sleep_req, _, _, _) = setup_test_engine(
            BatteryStatus {
                is_battery_powered: true,
                percentage: 24,
            },
            false,
        );

        engine.set_threshold(25).unwrap();
        let status = engine.set_armed(true).expect("arm should succeed");
        assert_eq!(sleep_req.sleep_calls(), 1);
        assert!(!status.armed);
    }

    #[test]
    fn test_off_works_when_power_query_fails() {
        let (engine, power_provider, _, pref_store, notif_ctrl, _) = setup_test_engine(
            BatteryStatus {
                is_battery_powered: true,
                percentage: 80,
            },
            false,
        );

        engine.set_armed(true).expect("arm should succeed");
        assert!(engine.get_status().armed);

        // Power query fails completely
        power_provider.set_status(Err("Hardware failure reading SMC".to_string()));

        // Turning OFF must still succeed! (Blocker 5)
        let status = engine.set_armed(false).expect("disarm must succeed");
        assert!(!status.armed);
        assert!(notif_ctrl.is_started());
        assert!(!pref_store.read_armed().unwrap());
    }

    #[test]
    fn test_handle_power_change_query_error_does_not_deadlock() {
        let (engine, power_provider, sleep_req, _, notif_ctrl, _) = setup_test_engine(
            BatteryStatus {
                is_battery_powered: true,
                percentage: 80,
            },
            false,
        );

        engine.set_armed(true).expect("arm should succeed");

        // Simulate power query error during callback
        power_provider.set_status(Err("I/O error querying power sources".to_string()));

        // This must not deadlock! (Blocker 1)
        notif_ctrl.trigger_callback();

        assert_eq!(sleep_req.sleep_calls(), 0);
        let status = engine.get_status();
        assert!(status.error.is_some());
        assert!(
            status
                .error
                .unwrap()
                .contains("Failed to query power status")
        );
    }

    #[test]
    fn concurrent_callbacks_and_optional_off_request_critical_sleep_once() {
        use std::thread;

        let (engine, power_provider, sleep_req, _, _notif_ctrl, _) = setup_test_engine(
            BatteryStatus {
                is_battery_powered: true,
                percentage: 50,
            },
            false,
        );

        engine.set_armed(true).expect("arm should succeed");

        power_provider.set_status(Ok(Some(BatteryStatus {
            is_battery_powered: true,
            percentage: 5,
        })));

        let mut handles = Vec::new();

        // Spawn multiple concurrent threads triggering power change
        for _ in 0..5 {
            let engine_clone = engine.clone();
            handles.push(thread::spawn(move || {
                engine_clone.handle_power_change();
            }));
        }

        // Spawn a thread attempting to turn OFF concurrently
        let engine_clone2 = engine.clone();
        handles.push(thread::spawn(move || {
            let _ = engine_clone2.set_armed(false);
        }));

        for h in handles {
            h.join().unwrap();
        }

        assert_eq!(sleep_req.sleep_calls(), 1);
        assert!(!engine.get_status().armed);
    }
}
