//! Agent Halo's AppKit power backend. Keep a single controller on the main
//! thread for the app lifetime. Setup reads from that controller across panel
//! remounts. The app owns selected idle modes and supplies live working activity.

mod battery_sleep;
mod closed_lid;
mod keep_awake;
#[cfg(target_os = "macos")]
mod main_queue;

pub use battery_sleep::{
    BATTERY_SLEEP_PREFERENCE_FILE, BatterySleepStatus, DEFAULT_BATTERY_SLEEP_THRESHOLD_PERCENT,
};
pub use closed_lid::ClosedLidTestPhase;
pub use keep_awake::{IdleAwakeStatus, KEEP_AWAKE_RETRY_DELAYS, KeepAwakeMode};

use battery_sleep::BatterySleepEngine;
#[cfg(target_os = "macos")]
use battery_sleep::{
    DiskPreferenceStore, MacNotificationController, MacPowerSourceProvider, MacSleepRequester,
};
use keep_awake::KeepAwakeState;
use std::{marker::PhantomData, path::Path, rc::Rc, sync::Arc};

const UNAVAILABLE: &str = "Battery power controls are unavailable";
const SHUT_DOWN: &str = "Power controller has shut down";

/// Owns the display and system assertions and the battery and lid sleep lease.
/// Create once for the app, even when Setup has no visible window.
pub struct PowerController {
    idle: KeepAwakeState,
    battery: Option<Arc<BatterySleepEngine>>,
    battery_unavailable: Option<String>,
    #[cfg(target_os = "macos")]
    power_owner: Option<Arc<std::fs::File>>,
    closed: bool,
    _main_thread: PhantomData<Rc<()>>,
}

impl PowerController {
    /// Start on the AppKit main thread using the existing app config directory
    /// when replacing the legacy app. Starting checks the critical battery floor
    /// and resumes any saved optional battery rule.
    ///
    /// The callback runs synchronously on the main thread during status changes,
    /// including startup. It must use the supplied snapshot and defer any calls
    /// back into the controller until the current operation returns.
    pub fn new(
        config_dir: &Path,
        on_battery_status: impl Fn(BatterySleepStatus) + Send + Sync + 'static,
    ) -> Result<Self, String> {
        #[cfg(target_os = "macos")]
        let (battery, battery_unavailable, power_owner) = {
            if unsafe { libc::pthread_main_np() } != 1 {
                return Err("Power controller requires the AppKit main thread".to_owned());
            }
            match closed_lid::acquire_battery_owner(config_dir) {
                Ok(owner) => (
                    Some(BatterySleepEngine::new(
                        Arc::new(MacPowerSourceProvider),
                        Arc::new(MacSleepRequester),
                        Arc::new(DiskPreferenceStore::new(config_dir)),
                        Arc::new(MacNotificationController::default()),
                        Arc::new(move |status| {
                            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                on_battery_status(status);
                            }))
                            .is_err()
                            {
                                eprintln!("Agent Halo battery status observer panicked");
                            }
                        }),
                    )),
                    None,
                    Some(Arc::new(owner)),
                ),
                Err(error) => (
                    None,
                    Some(format!(
                        "{UNAVAILABLE}: could not acquire the battery owner ({error})"
                    )),
                    None,
                ),
            }
        };
        #[cfg(not(target_os = "macos"))]
        let (battery, battery_unavailable) = {
            let _ = (config_dir, on_battery_status);
            (None, None)
        };

        Ok(Self {
            idle: KeepAwakeState::default(),
            battery,
            battery_unavailable,
            #[cfg(target_os = "macos")]
            power_owner,
            closed: false,
            _main_thread: PhantomData,
        })
    }

    /// Apply a display mode and return the last confirmed assertion state on success.
    pub fn set_display_awake(
        &self,
        mode: KeepAwakeMode,
        has_working_activity: bool,
    ) -> Result<bool, String> {
        self.check_open()?;
        self.idle
            .set_display_active(mode.should_assert(has_working_activity))
    }

    /// Apply a system mode independently of the display assertion.
    pub fn set_system_awake(
        &self,
        mode: KeepAwakeMode,
        has_working_activity: bool,
    ) -> Result<bool, String> {
        self.check_open()?;
        self.idle
            .set_system_active(mode.should_assert(has_working_activity))
    }

    pub fn idle_awake_status(&self) -> IdleAwakeStatus {
        self.idle.status()
    }

    /// Release both independent assertions when the native main window is destroyed.
    pub fn release_idle_assertions(&self) -> Result<(), String> {
        self.idle.release_all()
    }

    pub fn battery_sleep_status(&self) -> BatterySleepStatus {
        self.battery.as_ref().map_or_else(
            || BatterySleepStatus {
                supported: false,
                armed: false,
                threshold_percent: DEFAULT_BATTERY_SLEEP_THRESHOLD_PERCENT,
                error: self.battery_unavailable.clone(),
                battery_level: None,
                is_battery_powered: None,
                waiting_for_recharge: false,
            },
            |battery| battery.get_status(),
        )
    }

    pub fn set_battery_sleep_armed(&self, armed: bool) -> Result<BatterySleepStatus, String> {
        self.battery()?.set_armed(armed)
    }

    pub fn set_battery_sleep_threshold(&self, percent: u8) -> Result<BatterySleepStatus, String> {
        self.battery()?.set_threshold(percent)
    }

    pub fn closed_lid_phase(&self) -> ClosedLidTestPhase {
        closed_lid::phase()
    }

    /// Reserve a deliberate activation request and sample the battery policy.
    /// Call only from an explicit Setup action. Run the returned ticket off the
    /// main thread, where it waits for macOS confirmation and administrator approval.
    pub fn begin_closed_lid(&self) -> Result<ClosedLidActivation, String> {
        self.check_open()?;
        #[cfg(target_os = "macos")]
        {
            let owner = self
                .power_owner
                .as_ref()
                .ok_or_else(|| self.battery_error())?;
            let request = closed_lid::begin()?;
            let battery_floor = closed_lid::activation_battery_floor(&self.battery_sleep_status())?;
            Ok(ClosedLidActivation {
                request,
                owner: Arc::clone(owner),
                battery_floor,
            })
        }
        #[cfg(not(target_os = "macos"))]
        Err("Closed-lid keep-awake is only available on macOS laptops".to_owned())
    }

    pub fn stop_closed_lid(&self) -> Result<ClosedLidTestPhase, String> {
        self.check_open()?;
        #[cfg(target_os = "macos")]
        return closed_lid::stop();
        #[cfg(not(target_os = "macos"))]
        Ok(ClosedLidTestPhase::Unavailable)
    }

    /// Release runtime resources at app exit. Saved battery monitoring remains
    /// available for the next launch. Drop performs this cleanup as well.
    pub fn shutdown(&mut self) -> Result<(), String> {
        self.closed = true;
        self.battery.take();
        #[cfg(target_os = "macos")]
        if self.power_owner.is_some() {
            closed_lid::revoke();
            self.power_owner.take();
        }
        self.release_idle_assertions()
    }

    fn check_open(&self) -> Result<(), String> {
        if self.closed {
            return Err(SHUT_DOWN.to_owned());
        }
        Ok(())
    }

    fn battery_error(&self) -> String {
        self.battery_unavailable
            .clone()
            .unwrap_or_else(|| UNAVAILABLE.to_owned())
    }

    fn battery(&self) -> Result<&Arc<BatterySleepEngine>, String> {
        self.check_open()?;
        self.battery.as_ref().ok_or_else(|| self.battery_error())
    }
}

impl Drop for PowerController {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

/// A one-use, revocable authorization request. Dropping an unused ticket
/// cancels its reservation. The app may stay responsive while `run` blocks.
pub struct ClosedLidActivation {
    #[cfg(target_os = "macos")]
    request: closed_lid::StartRequest,
    #[cfg(target_os = "macos")]
    owner: Arc<std::fs::File>,
    #[cfg(target_os = "macos")]
    battery_floor: u8,
    #[cfg(not(target_os = "macos"))]
    _unavailable: std::convert::Infallible,
}

impl ClosedLidActivation {
    pub fn run(self) -> Result<ClosedLidTestPhase, String> {
        #[cfg(target_os = "macos")]
        {
            if unsafe { libc::pthread_main_np() } == 1 {
                return Err("Run closed-lid authorization off the AppKit main thread".to_owned());
            }
            self.request.run(self.owner, self.battery_floor)
        }
        #[cfg(not(target_os = "macos"))]
        match self._unavailable {}
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn native_entrypoint_rejects_background_threads_before_opening_preferences() {
        let directory = tempfile::tempdir().unwrap();
        let config = directory.path().join("config");
        std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    let result = PowerController::new(&config, |_| {});
                    assert_eq!(
                        result.err().as_deref(),
                        Some("Power controller requires the AppKit main thread")
                    );
                })
                .join()
                .unwrap();
        });
        assert!(!config.exists());
    }
}
