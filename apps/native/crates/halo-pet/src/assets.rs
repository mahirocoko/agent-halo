//! Embedded artwork comes directly from the tracked desktop roster.
macro_rules! sprite_sheet {
    ($path:literal) => {
        include_bytes!(concat!(
            "../../../../desktop/public/mascots/agent-halo-roster/",
            $path,
            ".png"
        )) as &'static [u8]
    };
}

macro_rules! parts {
    ($category:literal; $($name:literal),+ $(,)?) => {
        [$((
            $name,
            include_bytes!(concat!(
                "../../../../desktop/public/mascots/agent-halo-roster/body/halo-bot/parts/",
                $category, "/", $name, ".png"
            )) as &'static [u8],
        )),+]
    };
}

pub(super) type PartSheet = (&'static str, &'static [u8]);

pub(super) const EYES: [PartSheet; 16] = parts!("eyes";
    "big-face", "cheeky-terminal", "glasses", "human", "human-2", "monitor", "monitor-round", "mustache", "terminal", "terminal-green", "terminal-light", "terminal-round", "tight-visor", "visor", "wayfarer", "wayfarer-face",
);

pub(super) const HEADS: [PartSheet; 8] = parts!("heads";
    "ac", "blob", "blob-blue", "bowl", "box", "commodore", "frame", "punch-bowl",
);

pub(super) const BODY: [PartSheet; 7] = parts!("body";
    "backpack", "claws", "heart", "swag", "tank", "wings", "fire",
);

pub(super) const TOP: [PartSheet; 12] = parts!("top";
    "antenna", "bulb", "bunny-ears", "disco", "leaf", "lollypop", "mohawk", "plant", "radar", "bun", "horns", "spikes",
);

macro_rules! haloform {
    ($surface:literal) => {
        [
            haloform!($surface, "idle"),
            haloform!($surface, "working"),
            haloform!($surface, "attention"),
            haloform!($surface, "done"),
            haloform!($surface, "error"),
        ]
    };
    ($surface:literal, $motion:literal) => {
        include_bytes!(concat!(
            "../../../../desktop/public/mascots/agent-halo-roster/body/haloform/",
            $surface,
            "/",
            $motion,
            ".png"
        )) as &'static [u8]
    };
}

pub(super) const HALOFORM: [[&[u8]; 5]; 3] = [
    haloform!("ambient"),
    haloform!("session"),
    haloform!("completion"),
];

// Same order as Signal, excluding None.
pub(super) const SIGNALS: [&[u8]; 10] = [
    sprite_sheet!("signals/thinking-model"),
    sprite_sheet!("signals/shell-tool-skill"),
    sprite_sheet!("signals/editing"),
    sprite_sheet!("signals/planning-goal"),
    sprite_sheet!("signals/delegating"),
    sprite_sheet!("signals/visual"),
    sprite_sheet!("signals/memory"),
    sprite_sheet!("signals/attention-asking"),
    sprite_sheet!("signals/done"),
    sprite_sheet!("signals/error"),
];
