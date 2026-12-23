use crate::{BatteryPreference, DisplayPreference, ImportReport, PreferenceEdit, SetupSettings};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SetupSection {
    #[default]
    Connection,
    Pet,
    Display,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Integration {
    Letta,
    Antigravity,
    Cursor,
    Codex,
}

impl Integration {
    pub const ALL: [Self; 4] = [Self::Letta, Self::Antigravity, Self::Cursor, Self::Codex];

    pub const fn title(self) -> &'static str {
        match self {
            Self::Letta => "Letta mod",
            Self::Antigravity => "AGY hooks",
            Self::Cursor => "Cursor hooks",
            Self::Codex => "Codex hooks",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum BridgeStatus {
    #[default]
    Unavailable,
    Checking,
    Online(String),
    Offline(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum IntegrationStatus {
    #[default]
    Unavailable,
    Checking,
    Installed(String),
    Missing(String),
    Installing,
    Failed(String),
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
    pub bridge: BridgeStatus,
    /// Indexed in `Integration::ALL` order.
    pub integrations: [IntegrationStatus; 4],
    pub session_controls: Option<String>,
    pub guidance: Option<(String, String)>,
    pub connection_notice: Option<String>,
    pub camera: PermissionStatus,
    pub notifications: PermissionStatus,
    pub display: DisplayStatus,
    pub display_awake: AssertionStatus,
    pub system_awake: AssertionStatus,
    pub battery: BatteryStatus,
    pub closed_lid: ClosedLidStatus,
    pub pet_preview: PetPreviewStatus,
    pub migration: MigrationCapability,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum MigrationCapability {
    #[default]
    Unavailable,
    Ready,
    Reading,
    Failed(String),
}

#[derive(Debug, PartialEq, Eq)]
pub enum SettingsChange {
    Import(ImportReport),
    Rollback,
}

#[derive(Debug, PartialEq)]
pub enum SetupAction {
    CheckBridge,
    Install(Integration),
    RefreshDisplays,
    PreviewPet,
    OpenPermissionSettings(Permission),
    SetBatterySleepThreshold(u8),
    SetBatterySleepArmed(bool),
    StartClosedLid,
    StopClosedLid,
    ChooseLegacyImport,
    /// Emitted only after halo-store confirms the visible edit.
    PreferenceSaved {
        edit: PreferenceEdit,
        settings: SetupSettings,
    },
    /// The app must reconcile all affected owners. Import/rollback itself does
    /// not authorize starting a closed-lid override or acquiring the camera.
    SettingsReplaced {
        change: SettingsChange,
        settings: SetupSettings,
    },
}
