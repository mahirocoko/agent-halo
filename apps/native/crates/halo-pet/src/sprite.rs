use std::fmt;
use std::time::Duration;

const HALO_BOT_FINAL_DONE_MS: u64 = 1450;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PetIdentity {
    #[default]
    HaloBot,
    Haloform,
}

impl PetIdentity {
    pub fn from_preference(value: Option<&str>) -> Self {
        match value {
            Some("haloform") => Self::Haloform,
            _ => Self::HaloBot,
        }
    }

    pub const fn preference(self) -> &'static str {
        match self {
            Self::HaloBot => "halo-bot",
            Self::Haloform => "haloform",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PartCategory {
    Eyes,
    Head,
    Body,
    Top,
}

impl PartCategory {
    pub const ALL: [Self; 4] = [Self::Eyes, Self::Head, Self::Body, Self::Top];

    pub const fn names(self) -> &'static [&'static str] {
        match self {
            Self::Eyes => &[
                "big-face",
                "cheeky-terminal",
                "glasses",
                "human",
                "human-2",
                "monitor",
                "monitor-round",
                "mustache",
                "terminal",
                "terminal-green",
                "terminal-light",
                "terminal-round",
                "tight-visor",
                "visor",
                "wayfarer",
                "wayfarer-face",
            ],
            Self::Head => &[
                "ac",
                "blob",
                "blob-blue",
                "bowl",
                "box",
                "commodore",
                "frame",
                "punch-bowl",
            ],
            Self::Body => &[
                "backpack", "claws", "heart", "swag", "tank", "wings", "fire",
            ],
            Self::Top => &[
                "antenna",
                "bulb",
                "bunny-ears",
                "disco",
                "leaf",
                "lollypop",
                "mohawk",
                "plant",
                "radar",
                "bun",
                "horns",
                "spikes",
            ],
        }
    }
}

/// Stable catalog indices in eyes / head / body / top order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Loadout([u8; 4]);

impl Loadout {
    pub const COMBINATION_COUNT: usize = 16 * 8 * 7 * 12;

    pub fn parse(value: &str) -> Option<Self> {
        let mut indices = [0; 4];
        if value.len() != indices.len() || !value.is_ascii() {
            return None;
        }
        for ((part, index), digit) in PartCategory::ALL
            .into_iter()
            .zip(&mut indices)
            .zip(value.chars())
        {
            let value = digit.to_digit(36)?;
            if value as usize >= part.names().len() {
                return None;
            }
            *index = value as u8;
        }
        Some(Self(indices))
    }

    pub fn from_preference(value: Option<&str>) -> Self {
        value.and_then(Self::parse).unwrap_or_default()
    }

    pub const fn part(self, category: PartCategory) -> usize {
        self.0[category as usize] as usize
    }

    pub fn with_part(mut self, category: PartCategory, index: usize) -> Option<Self> {
        if index >= category.names().len() {
            return None;
        }
        self.0[category as usize] = index as u8;
        Some(self)
    }
}

impl Default for Loadout {
    fn default() -> Self {
        Self([3, 0, 5, 1])
    }
}

impl fmt::Display for Loadout {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        for index in self.0 {
            write!(formatter, "{index:x}")?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PetSize {
    Small,
    Medium,
    #[default]
    Large,
}

impl PetSize {
    pub const fn points(self) -> u16 {
        match self {
            Self::Small => 39,
            Self::Medium => 59,
            Self::Large => 78,
        }
    }

    pub fn from_preference(value: Option<&str>) -> Self {
        match value {
            Some("small") => Self::Small,
            Some("medium") => Self::Medium,
            _ => Self::Large,
        }
    }

    pub const fn preference(self) -> &'static str {
        match self {
            Self::Small => "small",
            Self::Medium => "medium",
            Self::Large => "large",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BodyState {
    #[default]
    Idle,
    Working,
    Attention,
    Done,
    Error,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Motion {
    #[default]
    Idle,
    Working,
    Attention,
    Done,
    Error,
}

impl Motion {
    pub const ALL: [Self; 5] = [
        Self::Idle,
        Self::Working,
        Self::Attention,
        Self::Done,
        Self::Error,
    ];

    pub fn from_preference(value: &str) -> Option<Self> {
        Some(match value {
            "idle" => Self::Idle,
            "working" => Self::Working,
            "attention" => Self::Attention,
            "done" => Self::Done,
            "error" => Self::Error,
            _ => return None,
        })
    }

    pub const fn preference(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Working => "working",
            Self::Attention => "attention",
            Self::Done => "done",
            Self::Error => "error",
        }
    }

    pub const fn frames(self) -> usize {
        match self {
            Self::Done => 4,
            _ => 3,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MotionMap([Motion; 5]);

impl MotionMap {
    pub const fn get(self, state: BodyState) -> Motion {
        self.0[state as usize]
    }

    pub fn set(&mut self, state: BodyState, motion: Motion) {
        self.0[state as usize] = motion;
    }
}

impl Default for MotionMap {
    fn default() -> Self {
        Self(Motion::ALL)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SessionStatus {
    #[default]
    Idle,
    Working,
    Attention,
    Inactive,
    Done,
    Error,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Activity {
    #[default]
    Session,
    Thinking,
    Planning,
    Tool,
    Shell,
    Editing,
    Delegating,
    Visual,
    Memory,
    Asking,
    Skill,
    Goal,
    Compact,
    Model,
    Attention,
    Done,
    Error,
    Bridge,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Signal {
    #[default]
    None,
    ThinkingModel,
    ShellToolSkill,
    Editing,
    PlanningGoal,
    Delegating,
    Visual,
    Memory,
    AttentionAsking,
    Done,
    Error,
}

impl Signal {
    pub const fn frames(self) -> usize {
        match self {
            Self::None => 0,
            Self::ThinkingModel | Self::AttentionAsking | Self::Done => 4,
            _ => 3,
        }
    }
}

/// Main-projected session status and activity. A new replay ID retriggers artwork.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Presence {
    pub status: SessionStatus,
    pub activity: Activity,
    pub replay_id: u64,
}

impl Presence {
    pub const fn body_state(self) -> BodyState {
        match (self.status, self.activity) {
            (SessionStatus::Error, _) | (_, Activity::Error) => BodyState::Error,
            (SessionStatus::Attention, _) | (_, Activity::Attention | Activity::Asking) => {
                BodyState::Attention
            }
            (SessionStatus::Done, _) | (_, Activity::Done) => BodyState::Done,
            (SessionStatus::Working, _) => BodyState::Working,
            _ => BodyState::Idle,
        }
    }

    pub const fn signal(self) -> Signal {
        match self.status {
            SessionStatus::Error => Signal::Error,
            SessionStatus::Attention => Signal::AttentionAsking,
            SessionStatus::Done => Signal::Done,
            SessionStatus::Idle | SessionStatus::Inactive => Signal::None,
            SessionStatus::Working => match self.activity {
                Activity::Session | Activity::Bridge => Signal::None,
                Activity::Thinking | Activity::Model => Signal::ThinkingModel,
                Activity::Tool | Activity::Shell | Activity::Skill => Signal::ShellToolSkill,
                Activity::Editing => Signal::Editing,
                Activity::Planning | Activity::Goal => Signal::PlanningGoal,
                Activity::Delegating => Signal::Delegating,
                Activity::Visual => Signal::Visual,
                Activity::Memory | Activity::Compact => Signal::Memory,
                Activity::Attention | Activity::Asking => Signal::AttentionAsking,
                Activity::Done => Signal::Done,
                Activity::Error => Signal::Error,
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpriteSurface {
    Ambient,
    Session,
    Completion(PetSize),
}

impl SpriteSurface {
    pub const fn points(self) -> u16 {
        match self {
            Self::Ambient => 30,
            Self::Session => 36,
            Self::Completion(size) => size.points(),
        }
    }

    pub(crate) const fn native_haloform_cell(self) -> usize {
        match self {
            Self::Ambient => 30,
            Self::Session => 36,
            Self::Completion(_) => 96,
        }
    }
}

/// An immutable sample of artwork and timing, safe to compare for redraws.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpriteFrame {
    pub(crate) identity: PetIdentity,
    pub(crate) loadout: Loadout,
    pub(crate) surface: SpriteSurface,
    pub(crate) body_state: BodyState,
    pub(crate) motion: Motion,
    pub(crate) signal: Signal,
    pub(crate) pose: Pose,
    pub(crate) eyes: usize,
    pub(crate) signal_frame: usize,
    pub(crate) inactive: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Pose {
    Haloform(usize),
    /// Offsets in source pixels, in draw order (top / body / head / eyes).
    HaloBot([(i8, i8); 4]),
}

impl SpriteFrame {
    pub const fn identity(self) -> PetIdentity {
        self.identity
    }

    pub const fn loadout(self) -> Loadout {
        self.loadout
    }

    pub const fn surface(self) -> SpriteSurface {
        self.surface
    }

    pub const fn body_state(self) -> BodyState {
        self.body_state
    }

    pub const fn motion(self) -> Motion {
        self.motion
    }

    pub const fn signal(self) -> Signal {
        self.signal
    }

    pub fn sample(
        identity: PetIdentity,
        loadout: Loadout,
        surface: SpriteSurface,
        presence: Presence,
        motion_map: MotionMap,
        elapsed: Duration,
        reduce_motion: bool,
    ) -> Self {
        let body_state = presence.body_state();
        let motion = motion_map.get(body_state);
        let signal = presence.signal();
        let inactive = presence.status == SessionStatus::Inactive;
        let still = reduce_motion || inactive;
        let ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
        let pose = match identity {
            PetIdentity::Haloform => Pose::Haloform(haloform_frame(motion, ms, still)),
            PetIdentity::HaloBot => Pose::HaloBot(halobot_pose(motion, ms, still)),
        };
        let eyes = if identity == PetIdentity::HaloBot
            && !still
            && (motion != Motion::Done || ms < HALO_BOT_FINAL_DONE_MS)
        {
            eye_frame(loadout.part(PartCategory::Eyes), ms)
        } else {
            0
        };
        let signal_frame = match signal {
            Signal::None => 0,
            Signal::Done if still => 3,
            Signal::Done => (ms / 200).min(3) as usize,
            _ if still => 0,
            _ => ((ms / 200) % signal.frames() as u64) as usize,
        };
        Self {
            identity,
            loadout,
            surface,
            body_state,
            motion,
            signal,
            pose,
            eyes,
            signal_frame,
            inactive,
        }
    }
}

fn haloform_frame(motion: Motion, ms: u64, still: bool) -> usize {
    if still {
        return if motion == Motion::Done { 3 } else { 0 };
    }
    // Authored frame boundaries from the tracked delivery styles.
    let (period, cuts): (u64, &[u64]) = match motion {
        Motion::Idle => (1180, &[520, 760]),
        Motion::Working => (500, &[180, 320]),
        Motion::Attention => (780, &[280, 460]),
        Motion::Done => (0, &[260, 480, 740]),
        Motion::Error => (480, &[140, 260]),
    };
    let time = if period == 0 { ms } else { ms % period };
    cuts.partition_point(|cut| time >= *cut)
}

pub(crate) const fn eye_sheet_frames(index: usize) -> usize {
    match index {
        1 => 16,
        2 | 3 | 4 | 8 | 9 | 11 => 2,
        12 | 13 | 15 => 8,
        14 => 4,
        _ => 1,
    }
}

fn eye_frame(index: usize, ms: u64) -> usize {
    let count = eye_sheet_frames(index);
    let frame = ms / 72;
    if count == 2 {
        return usize::from(matches!(frame % 16, 1 | 3));
    }
    (frame % count as u64) as usize
}

fn halobot_pose(motion: Motion, ms: u64, still: bool) -> [(i8, i8); 4] {
    let neutral = [(0, 0); 4];
    if still {
        return neutral;
    }
    match motion {
        Motion::Idle => match ms % 576 {
            144..288 => [(0, 1), (0, 0), (0, 1), (0, 1)],
            288..468 => [(0, 2), (0, 1), (0, 2), (0, 2)],
            _ => neutral,
        },
        Motion::Working => match ms % 450 / 150 {
            0 => [(-1, 0), (-1, 0), (-2, 2), (-2, 2)],
            1 => [(2, 0), (1, 0), (2, 0), (2, 0)],
            _ => [(0, 1), (1, 0), (0, 2), (0, 2)],
        },
        Motion::Attention => match ms % 700 {
            238..468 => [(0, -2); 4],
            468..600 => [(0, -1); 4],
            _ => [(0, 1); 4],
        },
        Motion::Done => match ms {
            0..476 => [(0, 1); 4],
            476..986 => [(0, -2); 4],
            986..HALO_BOT_FINAL_DONE_MS => [(0, 1), (0, 2), (0, 1), (0, 1)],
            _ => neutral,
        },
        Motion::Error => match ms % 630 {
            0..210 => [(-1, 0); 4],
            210..420 => [(1, 0); 4],
            _ => neutral,
        },
    }
}
