use halo_store::{Error, SettingKey, Snapshot, Store};
use serde_json::{Map, Value, json};

use crate::{BodyState, Loadout, Motion, MotionMap, PartCategory, PetIdentity, PetSize};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AwakeMode {
    On,
    Agent,
    Off,
}

impl AwakeMode {
    pub const ALL: [Self; 3] = [Self::On, Self::Agent, Self::Off];

    pub const fn preference(self) -> &'static str {
        match self {
            Self::On => "on",
            Self::Agent => "agent",
            Self::Off => "off",
        }
    }

    fn decode(value: Option<&Value>, default: Self) -> Self {
        match value.and_then(Value::as_str) {
            Some("on") => Self::On,
            Some("agent") => Self::Agent,
            None if value.is_none() => default,
            _ => Self::Off,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AwakeTarget {
    Display,
    System,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisplayPreference {
    pub id: String,
    pub fingerprint: String,
    pub name: String,
}

impl DisplayPreference {
    pub fn macos_id(&self) -> Option<u32> {
        self.id.strip_prefix("macos:")?.parse().ok()
    }

    fn decode(value: &Value) -> Option<Self> {
        Some(Self {
            id: value.get("id")?.as_str()?.into(),
            fingerprint: value.get("fingerprint")?.as_str()?.into(),
            name: value.get("name")?.as_str()?.into(),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BatteryPreference {
    pub armed: bool,
    pub threshold_percent: u8,
}

impl Default for BatteryPreference {
    fn default() -> Self {
        Self {
            armed: false,
            threshold_percent: 10,
        }
    }
}

impl BatteryPreference {
    fn decode(value: &Value) -> Option<Self> {
        let threshold = value.get("thresholdPercent")?.as_u64()?;
        if !(1..=100).contains(&threshold) {
            return None;
        }
        Some(Self {
            armed: value.get("armed")?.as_bool()?,
            threshold_percent: threshold as u8,
        })
    }

    /// For the authoritative battery owner to call inside its state transaction,
    /// including before one-shot sleep. The Setup view only emits user intents.
    pub fn save(self, store: &Store, expected_revision: u64) -> Result<Snapshot, Error> {
        store.apply(
            expected_revision,
            [(
                SettingKey::BatterySleep,
                Some(json!({
                    "armed": self.armed, "thresholdPercent": self.threshold_percent,
                })),
            )]
            .into(),
        )
    }
}

pub(crate) const MOTION_STATES: [BodyState; 5] = [
    BodyState::Idle,
    BodyState::Working,
    BodyState::Attention,
    BodyState::Done,
    BodyState::Error,
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ShellFinish {
    DynamicGlass,
    #[default]
    OledBlack,
}

impl ShellFinish {
    pub const ALL: [Self; 2] = [Self::DynamicGlass, Self::OledBlack];

    pub const fn preference(self) -> &'static str {
        match self {
            Self::DynamicGlass => "dynamic-glass",
            Self::OledBlack => "oled-black",
        }
    }

    fn decode(value: Option<&Value>) -> Self {
        match value.and_then(Value::as_str) {
            Some("dynamic-glass") => Self::DynamicGlass,
            _ => Self::OledBlack,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SetupSettings {
    pub revision: u64,
    pub display: Option<DisplayPreference>,
    pub display_awake: AwakeMode,
    pub system_awake: AwakeMode,
    pub battery: BatteryPreference,
    pub shell_finish: ShellFinish,
    pub pet: PetIdentity,
    pub loadout: Loadout,
    pub motion: MotionMap,
    pub completion_pet: bool,
    pub pet_size: PetSize,
    pub movement_offer: bool,
    pub file_tray_enabled: bool,
    pub navigation_ratio: f64,
}

impl SetupSettings {
    pub fn read(store: &Store) -> Result<Self, Error> {
        store
            .snapshot()
            .map(|snapshot| Self::from_snapshot(&snapshot))
    }

    pub fn from_snapshot(snapshot: &Snapshot) -> Self {
        use SettingKey::*;

        let get = |key| snapshot.values.get(&key);
        let string = |key| get(key).and_then(Value::as_str);
        let flag = |key, default| get(key).and_then(Value::as_bool).unwrap_or(default);
        let mut motion = MotionMap::default();
        if let Some(mapping) = get(PetMotionMap).and_then(|value| value.get("mapping")) {
            for (state, default) in MOTION_STATES.into_iter().zip(Motion::ALL) {
                if let Some(value) = mapping
                    .get(default.preference())
                    .and_then(Value::as_str)
                    .and_then(Motion::from_preference)
                {
                    motion.set(state, value);
                }
            }
        }
        Self {
            revision: snapshot.revision,
            display: get(DisplayPreference).and_then(crate::DisplayPreference::decode),
            display_awake: AwakeMode::decode(get(KeepAwakeMode), AwakeMode::Off),
            system_awake: AwakeMode::decode(get(SystemKeepAwakeMode), AwakeMode::Agent),
            battery: get(BatterySleep)
                .and_then(BatteryPreference::decode)
                .unwrap_or_default(),
            shell_finish: crate::ShellFinish::decode(get(ShellFinish)),
            pet: PetIdentity::from_preference(string(Pet)),
            loadout: Loadout::from_preference(string(HaloBotLoadout)),
            motion,
            completion_pet: flag(CompletionPetEnabled, true),
            pet_size: PetSize::from_preference(string(CompletionPetSize)),
            movement_offer: flag(MovementBreakEnabled, false),
            file_tray_enabled: flag(FileTrayEnabled, false),
            navigation_ratio: get(SetupLayout)
                .and_then(|value| value.get(0))
                .and_then(Value::as_f64)
                .unwrap_or(0.27),
        }
    }

    /// Save against the displayed revision. Concurrent changes require a reload,
    /// so a stale compound edit cannot overwrite a different field in the same value.
    pub fn save(&self, store: &Store, edit: &PreferenceEdit) -> Result<Self, Error> {
        let (key, value) = edit.change(self)?;
        store
            .apply(self.revision, [(key, value)].into())
            .map(|snapshot| Self::from_snapshot(&snapshot))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum PreferenceEdit {
    Display(Option<DisplayPreference>),
    Awake(AwakeTarget, AwakeMode),
    ShellFinish(ShellFinish),
    Pet(PetIdentity),
    PetPart(PartCategory, usize),
    PetMotion(BodyState, Motion),
    ResetPetMotion,
    CompletionPet(bool),
    PetSize(PetSize),
    MovementOffer(bool),
    FileTrayEnabled(bool),
    NavigationRatio(f64),
}

impl PreferenceEdit {
    fn change(&self, settings: &SetupSettings) -> Result<(SettingKey, Option<Value>), Error> {
        use SettingKey::*;

        let (key, value) = match self {
            Self::Display(None) => return Ok((DisplayPreference, None)),
            Self::Display(Some(display)) => (
                DisplayPreference,
                json!({
                    "id": display.id, "fingerprint": display.fingerprint, "name": display.name,
                }),
            ),
            Self::Awake(target, mode) => (
                match target {
                    AwakeTarget::Display => KeepAwakeMode,
                    AwakeTarget::System => SystemKeepAwakeMode,
                },
                json!(mode.preference()),
            ),
            Self::ShellFinish(finish) => (ShellFinish, json!(finish.preference())),
            Self::Pet(pet) => (Pet, json!(pet.preference())),
            Self::PetPart(category, index) => {
                let loadout = settings
                    .loadout
                    .with_part(*category, *index)
                    .ok_or(Error::InvalidSetting(HaloBotLoadout))?;
                (HaloBotLoadout, json!(loadout.to_string()))
            }
            Self::PetMotion(state, motion) => {
                let mut mapping = settings.motion;
                mapping.set(*state, *motion);
                (PetMotionMap, motion_value(mapping))
            }
            Self::ResetPetMotion => (PetMotionMap, motion_value(MotionMap::default())),
            Self::CompletionPet(enabled) => (CompletionPetEnabled, json!(enabled)),
            Self::PetSize(size) => (CompletionPetSize, json!(size.preference())),
            Self::MovementOffer(enabled) => (MovementBreakEnabled, json!(enabled)),
            Self::FileTrayEnabled(enabled) => (FileTrayEnabled, json!(enabled)),
            Self::NavigationRatio(ratio) => (SetupLayout, json!([ratio, 1.0 - ratio])),
        };
        Ok((key, Some(value)))
    }
}

fn motion_value(mapping: MotionMap) -> Value {
    let mapping: Map<String, Value> = MOTION_STATES
        .into_iter()
        .zip(Motion::ALL)
        .map(|(state, motion)| {
            (
                motion.preference().into(),
                json!(mapping.get(state).preference()),
            )
        })
        .collect();
    json!({"schemaVersion": 1, "mapping": mapping})
}
