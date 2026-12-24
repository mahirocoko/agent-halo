/// Shell visual finish for the expanded notch and floating bottom dock.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ShellFinish {
    DynamicGlass,
    #[default]
    OledBlack,
}

/// The shell's routes. Product workers can project data into a board without owning windows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Surface {
    #[default]
    Usage,
    Focus,
    Runtime,
    Services,
    Setup,
    Tray,
}

impl Surface {
    pub const TABS: [Self; 4] = [Self::Usage, Self::Focus, Self::Runtime, Self::Services];

    pub const ALL: [Self; 6] = [
        Self::Usage,
        Self::Focus,
        Self::Runtime,
        Self::Services,
        Self::Setup,
        Self::Tray,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Self::Usage => "Usage",
            Self::Focus => "Focus",
            Self::Runtime => "Runtime",
            Self::Services => "Services",
            Self::Setup => "Setup",
            Self::Tray => "Tray",
        }
    }

    pub const WIDTH: f64 = 780.0;

    /// Total window height = concave notch body + 42pt floating bottom dock band.
    pub fn height(self) -> f64 {
        match self {
            Self::Usage => 292.0,
            Self::Focus => 332.0,
            Self::Runtime => 368.0,
            Self::Services => 374.0,
            Self::Setup => 456.0,
            Self::Tray => 240.0,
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
            Self::Usage => "chart.bar.fill",
            Self::Focus => "timer",
            Self::Runtime => "cpu",
            Self::Services => "server.rack",
            Self::Setup => "gearshape.fill",
            Self::Tray => "tray.and.arrow.down",
        }
    }

    pub(crate) fn palette(self) -> (u32, u32, u32) {
        use halo_design::tokens;
        let signal = match self {
            Self::Focus => tokens::ACCENT_POMODORO,
            Self::Usage => tokens::ACCENT_CODEX,
            Self::Runtime => tokens::ACCENT_RUNTIME,
            Self::Services => tokens::ACCENT_SERVICES,
            Self::Setup => tokens::INK_PRIMARY,
            Self::Tray => tokens::ACCENT_CODEX,
        };
        (tokens::CARD_BG, tokens::INK_PRIMARY, signal)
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
        use halo_design::tokens;
        match self {
            Self::Neutral => tokens::STATUS_NEUTRAL,
            Self::Working => tokens::STATUS_HEALTHY,
            Self::Attention => tokens::STATUS_WARNING,
            Self::Done => tokens::ACCENT_ANTIGRAVITY,
            Self::Error => tokens::STATUS_DANGER,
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
