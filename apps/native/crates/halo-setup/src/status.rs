use crate::{BatteryPreference, DisplayPreference, PreferenceEdit, SetupSettings};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SetupSection {
    #[default]
    Permissions,
    Pet,
    Display,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Permission {
    Camera,
    Notifications,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum PermissionStatus {
    #[default]
    Unavailable,
    NotDetermined,
    Allowed,
    Denied,
    Restricted,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisplayOption {
    pub preference: DisplayPreference,
    /// App-provided resolution/scale text, in the host's display units.
    pub resolution: String,
    pub primary: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum DisplayStatus {
    #[default]
    Unavailable,
    Loading,
    Ready {
        displays: Vec<DisplayOption>,
        active_id: Option<String>,
        fallback: bool,
    },
    Failed(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum AssertionStatus {
    #[default]
    Unavailable,
    Standby,
    Active,
    Applying,
    Failed(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BatteryStatus {
    /// The runtime's confirmed value after reconciliation with the store.
    pub preference: Option<BatteryPreference>,
    pub supported: bool,
    pub pending: bool,
    pub error: Option<String>,
    /// A failed threshold write can be retried while Off. Arming stays gated
    /// until the runtime confirms that a subsequent write completed.
    pub can_edit_threshold: bool,
    pub can_arm: bool,
    pub waiting_for_recharge: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ClosedLidStatus {
    #[default]
    Unavailable,
    Off,
    Authorizing,
    Active,
    Restoring,
    StartFailed(String),
    RestoreFailed(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum PetPreviewStatus {
    #[default]
    Unavailable,
    Ready,
    Showing,
    Stale,
    Failed(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SetupStatus {
    pub camera: PermissionStatus,
    pub notifications: PermissionStatus,
    pub display: DisplayStatus,
    pub display_awake: AssertionStatus,
    pub system_awake: AssertionStatus,
    pub battery: BatteryStatus,
    pub closed_lid: ClosedLidStatus,
    pub pet_preview: PetPreviewStatus,
    pub timed_awake_remaining_secs: Option<u64>,
}

#[derive(Debug, PartialEq)]
pub enum SetupAction {
    RefreshDisplays,
    PreviewPet,
    OpenPermissionSettings(Permission),
    SetBatterySleepThreshold(u8),
    SetBatterySleepArmed(bool),
    StartTimedAwake(u64),
    CancelTimedAwake,
    StartClosedLid,
    StopClosedLid,
    /// Emitted only after halo-store confirms the visible edit.
    PreferenceSaved {
        edit: PreferenceEdit,
        settings: SetupSettings,
    },
}
