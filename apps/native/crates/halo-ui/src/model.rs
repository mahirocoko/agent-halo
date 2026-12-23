/// The shell's routes. Product workers can project data into a board without owning windows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Surface {
    #[default]
    Focus,
    Usage,
    Runtime,
    Services,
    Setup,
}

impl Surface {
    pub const TABS: [Self; 4] = [Self::Focus, Self::Usage, Self::Runtime, Self::Services];

    pub const ALL: [Self; 5] = [
        Self::Focus,
        Self::Usage,
        Self::Runtime,
        Self::Services,
        Self::Setup,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Self::Focus => "Focus",
            Self::Usage => "Usage",
            Self::Runtime => "Runtime",
            Self::Services => "Services",
            Self::Setup => "Setup",
        }
    }

    pub const WIDTH: f64 = 1040.0;

    pub fn height(self) -> f64 {
        match self {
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
            Self::Focus => "timer",
            Self::Usage => "chart.bar.fill",
            Self::Runtime => "cpu",
            Self::Services => "server.rack",
            Self::Setup => "gearshape.fill",
        }
    }

    pub(crate) fn palette(self) -> (u32, u32, u32) {
        match self {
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
