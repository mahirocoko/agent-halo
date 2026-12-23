/// The shell's routes. Product workers can project data into a board without owning windows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Surface {
    #[default]
    Sessions,
    Focus,
    Usage,
    Runtime,
    Services,
    Setup,
}

impl Surface {
    pub const TABS: [Self; 5] = [
        Self::Sessions,
        Self::Focus,
        Self::Usage,
        Self::Runtime,
        Self::Services,
    ];

    pub const ALL: [Self; 6] = [
        Self::Sessions,
        Self::Focus,
        Self::Usage,
        Self::Runtime,
        Self::Services,
        Self::Setup,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Self::Sessions => "Sessions",
            Self::Focus => "Focus",
            Self::Usage => "Usage",
            Self::Runtime => "Runtime",
            Self::Services => "Services",
            Self::Setup => "Setup",
        }
    }

    pub const WIDTH: f64 = 1040.0;

    pub fn height(self, session_rows: usize, session_detail: bool) -> f64 {
        match self {
            Self::Sessions if session_detail => 500.0,
            Self::Sessions if session_rows == 0 => 218.0,
            Self::Sessions => (226.0 + 31.0 * session_rows.saturating_sub(3) as f64).min(440.0),
            Self::Usage => 440.0,
            _ => 500.0,
        }
    }

    pub(crate) fn index(self) -> usize {
        Self::ALL
            .iter()
            .position(|&surface| surface == self)
            .unwrap()
    }

    pub(crate) fn symbol(self) -> &'static str {
        match self {
            Self::Sessions => "rectangle.stack",
            Self::Focus => "timer",
            Self::Usage => "chart.bar",
            Self::Runtime => "waveform.path",
            Self::Services => "network",
            Self::Setup => "gearshape",
        }
    }

    pub(crate) fn palette(self) -> (u32, u32, u32) {
        match self {
            Self::Sessions => (0x7fba8f, 0x102419, 0x97c4a3),
            Self::Focus => (0xb59ae0, 0x211730, 0xc3abe4),
            Self::Usage => (0xe1d49f, 0x282211, 0xe0cf85),
            Self::Runtime => (0x1a3350, 0xf2f6fc, 0x8daecf),
            Self::Services => (0x154038, 0xf0faf7, 0x8ac8b7),
            Self::Setup => (0xf0d49a, 0x2b1f11, 0xe9c37d),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Neutral,
    Working,
    Attention,
    Done,
    Error,
}

impl Tone {
    pub(crate) fn light_signal(self) -> u32 {
        match self {
            Self::Neutral => 0xb5b7bd,
            Self::Working => 0x9bcfa8,
            Self::Attention => 0xffc17b,
            Self::Done => 0xb8a2e8,
            Self::Error => 0xffa2a2,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ambient {
    /// Compact activity or timer text.
    pub primary: String,
    pub secondary: String,
    pub tone: Tone,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub title: String,
    pub detail: String,
    pub status: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Section {
    pub title: String,
    pub rows: Vec<Row>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Board {
    pub summary: String,
    pub sections: Vec<Section>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PetPurpose {
    Preview,
    Companion,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Open,
    Select(Surface),
    Back,
    Close,
    ShowPet(PetPurpose),
    HidePet,
    TogglePet,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pointer {
    Entered,
    Exited,
}
