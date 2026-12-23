use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

pub const BATTERY_SLEEP_PREFERENCE_FILE: &str = "battery-sleep-preference.json";
pub const DEFAULT_BATTERY_SLEEP_THRESHOLD_PERCENT: u8 = 10;
const ARM_GUARD_FILE: &str = "battery-sleep-arm-in-progress";
const ARM_INTERRUPTED: &str = "A battery sleep arm was interrupted. Save Off before arming again";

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
    fn prepare_sleep(&self) -> bool {
        true
    }

    fn sleep_epoch(&self) -> Option<(i64, i32)> {
        Some((0, 0))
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
}

pub trait NotificationController: Send + Sync {
    fn start(&self, callback: Arc<dyn Fn() + Send + Sync + 'static>) -> Result<(), String>;
    fn stop(&self);
}

pub struct DiskPreferenceStore {
    path: PathBuf,
    arm_guard: PathBuf,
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
    sleep_pending: bool,
    sleep_epoch: Option<(i64, i32)>,
    retry_scheduled: bool,
    error: Option<String>,
}

impl Default for BatterySleepEngineInner {
    fn default() -> Self {
        Self {
            armed: false,
            threshold_percent: default_threshold_percent(),
            threshold_save_uncertain: false,
            sleep_pending: false,
            sleep_epoch: None,
            retry_scheduled: false,
            error: None,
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
        match self
            .preference_store
            .read_threshold()
            .and_then(validate_threshold_percent)
        {
            Ok(threshold) => {
                self.inner
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .threshold_percent = threshold
            }
            Err(error) => {
                self.inner.lock().unwrap_or_else(|e| e.into_inner()).error = Some(error);
                return; // Invalid persisted threshold must never silently resume an arm.
            }
        }
        let armed_pref = match self.preference_store.read_armed() {
            Ok(armed) => armed,
            Err(error) => {
                self.inner.lock().unwrap_or_else(|e| e.into_inner()).error = Some(error);
                return;
            }
        };
        let power_res = self.power_provider.query_power_status();
        let is_supported = matches!(power_res, Ok(Some(_)));

        if !is_supported {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.armed = false;
            return;
        }

        if armed_pref {
            {
                let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                inner.armed = true;
            }

            let weak = Arc::downgrade(self);
            if let Err(e) = self.notification_controller.start(Arc::new(move || {
                if let Some(eng) = weak.upgrade() {
                    eng.handle_power_change();
                }
            })) {
                self.report_monitor_start_failure(e, true);
                return;
            }

            if self.is_below_threshold_on_battery() {
                self.consume_and_sleep_locked();
            }
        }
    }

    fn get_status_locked(&self) -> BatterySleepStatus {
        let (armed, threshold_percent, error) = {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            (inner.armed, inner.threshold_percent, inner.error.clone())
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
        }
    }

    pub fn get_status(&self) -> BatterySleepStatus {
        let _op = self.op_mutex.lock().unwrap_or_else(|e| e.into_inner());
        self.get_status_locked()
    }

    fn threshold_percent_locked(&self) -> u8 {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .threshold_percent
    }

    pub fn set_threshold(&self, threshold_percent: u8) -> Result<BatterySleepStatus, String> {
        let _op = self.op_mutex.lock().unwrap_or_else(|e| e.into_inner());
        let threshold_percent = validate_threshold_percent(threshold_percent)?;
        {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if inner.sleep_pending {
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
            // (5) OFF must work even when battery query fails; do OFF before query!
            self.preference_store.disarm()?;
            self.notification_controller.stop();
            {
                let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                inner.armed = false;
                inner.sleep_pending = false;
                inner.error = None;
            }
            let power_opt = self.power_provider.query_power_status().ok().flatten();
            let status = BatterySleepStatus {
                supported: power_opt.is_some(),
                armed: false,
                threshold_percent: self.threshold_percent_locked(),
                error: None,
                battery_level: power_opt.as_ref().map(|p| p.percentage),
                is_battery_powered: power_opt.as_ref().map(|p| p.is_battery_powered),
            };
            (self.emitter)(status.clone());
            return Ok(status);
        }

        // Do not allow an ambiguous failed threshold save to be followed by ON.
        {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if inner.sleep_pending {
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

        // Turning ON requires valid power source support
        let power_res = self.power_provider.query_power_status()?;
        let Some(power) = power_res else {
            return Err(
                "Battery sleep is only supported on battery-equipped macOS devices".to_string(),
            );
        };

        let already_monitoring = self.inner.lock().unwrap_or_else(|e| e.into_inner()).armed;
        if already_monitoring {
            if power.is_battery_powered && power.percentage < self.threshold_percent_locked() {
                self.consume_and_sleep_locked();
            }
            return Ok(self.get_status_locked());
        }

        let was_saved_armed = match self.preference_store.read_armed() {
            Ok(armed) => armed,
            Err(error) => return Err(self.report_arm_failure(error)),
        };
        // Resolve notification failures before publishing a new saved arm.
        let weak = Arc::downgrade(self);
        if let Err(e) = self.notification_controller.start(Arc::new(move || {
            if let Some(eng) = weak.upgrade() {
                eng.handle_power_change();
            }
        })) {
            return Err(self.report_monitor_start_failure(e, was_saved_armed));
        }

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
        }
        let status = self.get_status_locked();
        (self.emitter)(status.clone());

        // Handle already-low on arm
        if self.is_below_threshold_on_battery() {
            self.consume_and_sleep_locked();
            return Ok(self.get_status_locked());
        }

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
        self.notification_controller.stop();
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

        {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if !inner.armed {
                return;
            }
        }

        let power = match self.power_provider.query_power_status() {
            Ok(Some(status)) => status,
            Ok(None) => return,
            Err(e) => {
                // (1) Update error and drop inner lock BEFORE get_status => no deadlock!
                {
                    let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                    inner.error = Some(format!("Failed to query power status: {e}"));
                }
                let status = self.get_status_locked();
                (self.emitter)(status);
                return;
            }
        };

        if power.is_battery_powered && power.percentage < self.threshold_percent_locked() {
            self.consume_and_sleep_locked();
        }
    }

    fn consume_and_sleep_locked(self: &Arc<Self>) {
        // (2) Atomically check armed inside consume
        {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if !inner.armed {
                return;
            }
        }

        // Re-query live power under op_mutex
        if !self.is_below_threshold_on_battery() {
            return;
        }

        // Restoring the override may itself put a closed Mac to sleep. Persist
        // Off before releasing anything so waking cannot replay the one-shot.
        if let Err(persist_err) = self.preference_store.disarm() {
            // Persistence failure => NO SLEEP!
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.error = Some(format!(
                "Persistence failure disarming sleep: {persist_err}"
            ));
            drop(inner);
            let status = self.get_status_locked();
            (self.emitter)(status);
            return;
        }

        {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.armed = false;
            inner.sleep_pending = true;
            inner.sleep_epoch = self.sleep_requester.sleep_epoch();
            inner.error = None;
        }
        self.notification_controller.stop();
        (self.emitter)(self.get_status_locked());
        self.finish_pending_sleep_locked();
    }

    fn is_below_threshold_on_battery(&self) -> bool {
        matches!(self.power_provider.query_power_status(), Ok(Some(power))
            if power.is_battery_powered && power.percentage < self.threshold_percent_locked())
    }

    fn finish_pending_sleep_locked(self: &Arc<Self>) {
        if !self.sleep_requester.prepare_sleep() {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if inner.retry_scheduled {
                return;
            }
            inner.retry_scheduled = true;
            inner.error = Some("Waiting for normal sleep to be restored".to_string());
            drop(inner);
            (self.emitter)(self.get_status_locked());
            let weak = Arc::downgrade(self);
            self.sleep_requester.schedule_retry(Box::new(move || {
                if let Some(engine) = weak.upgrade() {
                    let _op = engine.op_mutex.lock().unwrap_or_else(|e| e.into_inner());
                    let mut inner = engine.inner.lock().unwrap_or_else(|e| e.into_inner());
                    inner.retry_scheduled = false;
                    if inner.sleep_pending {
                        drop(inner);
                        engine.finish_pending_sleep_locked();
                    }
                }
            }));
            return;
        }
        let (epoch_before_restore, was_restoring) = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.sleep_pending = false;
            (inner.sleep_epoch.take(), inner.error.take().is_some())
        };
        if was_restoring {
            (self.emitter)(self.get_status_locked());
        }
        // Normal sleep can happen before the retry runs. In particular, waking
        // by opening the lid must not cause a second sleep from this same arm.
        if self.is_below_threshold_on_battery()
            && epoch_before_restore.is_some()
            && epoch_before_restore == self.sleep_requester.sleep_epoch()
            && let Err(error) = self.sleep_requester.request_sleep()
        {
            self.inner.lock().unwrap_or_else(|e| e.into_inner()).error =
                Some(format!("System sleep failed: {error}"));
            (self.emitter)(self.get_status_locked());
        }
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
                if !type_val.is_null() && !CFEqual(type_val, val_battery_type.as_CFTypeRef()) {
                    continue;
                }

                let state_val = CFDictionaryGetValue(desc, key_ps_state.as_CFTypeRef());
                let is_battery_powered = if !state_val.is_null() {
                    CFEqual(state_val, val_battery_state.as_CFTypeRef())
                } else {
                    false
                };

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
struct NativeActiveSource {
    source: core_foundation::base::CFTypeRef,
    holder: *mut CallbackHolder,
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
impl NotificationController for MacNotificationController {
    fn start(&self, callback: Arc<dyn Fn() + Send + Sync + 'static>) -> Result<(), String> {
        self.stop();

        let holder = Box::into_raw(Box::new(CallbackHolder { callback }));
        let source = unsafe {
            platform::IOPSNotificationCreateRunLoopSource(
                power_source_run_loop_callback,
                holder as *mut std::os::raw::c_void,
            )
        };

        if source.is_null() {
            unsafe {
                let _ = Box::from_raw(holder);
            }
            return Err("IOPSNotificationCreateRunLoopSource returned null".to_string());
        }

        unsafe {
            let main_rl = platform::CFRunLoopGetMain();
            platform::CFRunLoopAddSource(main_rl, source, platform::kCFRunLoopCommonModes);
        }

        let mut active = self.active.lock().unwrap_or_else(|e| e.into_inner());
        *active = Some(NativeActiveSource { source, holder });
        Ok(())
    }

    fn stop(&self) {
        let mut active = self.active.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(active_src) = active.take() {
            unsafe {
                let main_rl = platform::CFRunLoopGetMain();
                platform::CFRunLoopRemoveSource(
                    main_rl,
                    active_src.source,
                    platform::kCFRunLoopCommonModes,
                );
                platform::CFRelease(active_src.source);
                let _ = Box::from_raw(active_src.holder);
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
                percentage: 5,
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
            assert!(!notifications.is_started());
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
            assert!(!notifications.is_started());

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
        assert!(!notifications.is_started());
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
    }

    impl MockPowerProvider {
        fn new(status: Result<Option<BatteryStatus>, String>) -> Self {
            Self {
                status: Mutex::new(status),
            }
        }

        fn set_status(&self, status: Result<Option<BatteryStatus>, String>) {
            *self.status.lock().unwrap() = status;
        }
    }

    impl PowerSourceProvider for MockPowerProvider {
        fn query_power_status(&self) -> Result<Option<BatteryStatus>, String> {
            self.status.lock().unwrap().clone()
        }
    }

    struct MockSleepRequester {
        sleep_calls: Mutex<usize>,
        result: Mutex<Result<(), String>>,
        restored: Mutex<bool>,
        sleep_epoch: Mutex<Option<(i64, i32)>>,
        retry: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    }

    impl MockSleepRequester {
        fn new(result: Result<(), String>) -> Self {
            Self {
                sleep_calls: Mutex::new(0),
                result: Mutex::new(result),
                restored: Mutex::new(true),
                sleep_epoch: Mutex::new(Some((0, 0))),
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
        fn prepare_sleep(&self) -> bool {
            *self.restored.lock().unwrap()
        }

        fn sleep_epoch(&self) -> Option<(i64, i32)> {
            *self.sleep_epoch.lock().unwrap()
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
            }
        }

        fn write_calls(&self) -> Vec<bool> {
            self.write_calls.lock().unwrap().clone()
        }
    }

    impl PreferenceStore for MockPreferenceStore {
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
            assert!(!notifications.is_started());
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
    fn test_exactly_10_percent_does_not_sleep() {
        let (engine, power_provider, sleep_req, _, notif_ctrl, _) = setup_test_engine(
            BatteryStatus {
                is_battery_powered: true,
                percentage: 50,
            },
            false,
        );

        engine.set_armed(true).expect("arm should succeed");
        assert_eq!(sleep_req.sleep_calls(), 0);

        power_provider.set_status(Ok(Some(BatteryStatus {
            is_battery_powered: true,
            percentage: 10,
        })));
        notif_ctrl.trigger_callback();

        assert_eq!(sleep_req.sleep_calls(), 0);
        assert!(engine.get_status().armed);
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
        assert!(!notif_ctrl.is_started());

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
                assert!(!self.notifications.is_started());
                true
            }

            fn request_sleep(&self) -> Result<(), String> {
                *self.sleeps.lock().unwrap() += 1;
                Ok(())
            }
        }

        let directory = tempfile::tempdir().unwrap();
        let prefs = Arc::new(DiskPreferenceStore::new(directory.path()));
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
                percentage: 9,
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
        assert!(!notif_ctrl.is_started());

        engine.set_armed(true).expect("re-arm should succeed");
        assert!(engine.get_status().armed);
        assert!(notif_ctrl.is_started());

        let writes = pref_store.write_calls();
        assert_eq!(writes, vec![true, false, true]);
    }

    #[test]
    fn test_persistence_failure_prevents_sleep() {
        let (engine, power_provider, sleep_req, pref_store, notif_ctrl, _) = setup_test_engine(
            BatteryStatus {
                is_battery_powered: true,
                percentage: 50,
            },
            false,
        );

        engine.set_armed(true).expect("arm should succeed");
        *pref_store.write_fail_on_false.lock().unwrap() = true;

        power_provider.set_status(Ok(Some(BatteryStatus {
            is_battery_powered: true,
            percentage: 5,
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
    }

    #[test]
    fn test_already_low_on_arm_sleeps_immediately() {
        let (engine, _, sleep_req, _, _, _) = setup_test_engine(
            BatteryStatus {
                is_battery_powered: true,
                percentage: 8,
            },
            false,
        );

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
        assert!(!notif_ctrl.is_started());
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
    fn test_concurrent_callbacks_and_off_race_only_sleeps_at_most_once() {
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

        // Sleep must be called at most once (0 or 1), never more! (Blocker 2)
        assert!(sleep_req.sleep_calls() <= 1);
        assert!(!engine.get_status().armed);
    }
}
