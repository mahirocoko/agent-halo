use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeSet;

macro_rules! setting_keys {
    ($($variant:ident => $wire:literal),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
        pub enum SettingKey {
            $(#[serde(rename = $wire)] $variant),+
        }

        impl SettingKey {
            pub const fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $wire),+ }
            }

            pub(crate) const fn is_native_file(self) -> bool {
                matches!(self, Self::DisplayPreference | Self::PetPosition | Self::BatterySleep)
            }
        }
    };
}

setting_keys! {
    SessionDetailLayout => "agent-halo.session-detail-layout.v1",
    FocusLayout => "agent-halo.focus-layout.v1",
    RuntimeLayout => "agent-halo.runtime-layout.v1",
    ServicesLayout => "agent-halo.services-layout.v1",
    SetupLayout => "agent-halo.setup-layout.v1",
    UsageLayout => "agent-halo.usage-layout.v1",
    UsageVisibility => "agent-halo.usage-visibility.v1",
    UsageSettings => "agent-halo.usage-settings",
    Pet => "agent-halo.pet",
    HaloBotLoadout => "agent-halo.halo-bot-loadout",
    PetMotionMap => "agent-halo.pet-motion-map",
    CompletionPetEnabled => "agent-halo.completion-pet-enabled",
    CompletionPetSize => "agent-halo.completion-pet-size",
    MovementBreakEnabled => "agent-halo.movement-break-enabled",
    KeepAwakeMode => "agent-halo.keep-awake-mode",
    SystemKeepAwakeMode => "agent-halo.system-keep-awake-mode",
    PomodoroSettings => "agent-halo.pomodoro-settings",
    Pomodoro => "agent-halo.pomodoro",
    Stopwatch => "agent-halo.stopwatch",
    StopwatchHistory => "agent-halo.stopwatch-history",
    DismissedSessions => "agent-halo.dismissed-sessions",
    DeletedSessions => "agent-halo.deleted-sessions",
    RuntimeEndedIdentities => "agent-halo.runtime-ended-identities",
    DisplayPreference => "display-preference.json",
    PetPosition => "pet-window-state.json",
    BatterySleep => "battery-sleep-preference.json",
    ShellFinish => "agent-halo.shell-finish",
    FileTrayEnabled => "agent-halo.file-tray-enabled",
}

const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;
const YEAR_MS: u64 = 365 * 24 * 60 * 60 * 1_000;
const PHASES: &[&str] = &["focus", "short-break", "long-break"];
const MOTIONS: &[&str] = &["idle", "working", "attention", "done", "error"];
const STATUSES: &[&str] = &["idle", "running", "paused"];

fn fields<'a>(value: &'a Value, names: &[&str]) -> Option<&'a Map<String, Value>> {
    value.as_object().filter(|object| {
        object.len() == names.len() && names.iter().all(|key| object.contains_key(*key))
    })
}

fn one_of(value: &Value, choices: &[&str]) -> bool {
    value.as_str().is_some_and(|s| choices.contains(&s))
}

fn integer(value: &Value, min: u64, max: u64) -> bool {
    // JSON can spell an integer with an exponent or decimal, as JavaScript accepts.
    value
        .as_f64()
        .is_some_and(|n| n.fract() == 0.0 && (min as f64..=max as f64).contains(&n))
}

fn timestamp(value: &Value) -> bool {
    integer(value, 0, MAX_SAFE_INTEGER)
}

fn number(value: &Value, min: f64, max: f64) -> bool {
    value.as_f64().is_some_and(|n| (min..=max).contains(&n))
}

fn bounded_text(value: &str, min: usize, max: usize) -> bool {
    (min..=max).contains(&value.len()) && !value.chars().any(char::is_control)
}

fn identifier(value: &Value, max: usize) -> bool {
    value.as_str().is_some_and(|id| {
        bounded_text(id, 1, max)
            && id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-_:.".contains(&byte))
    })
}

fn session_identity(id: &str, max: usize) -> bool {
    // JavaScript String.length counts UTF-16 code units, including in workspace IDs.
    !id.is_empty()
        && id.encode_utf16().count() <= max
        && !id.chars().any(char::is_control)
        && !matches!(id, "__proto__" | "constructor" | "prototype")
}

fn optional(value: &Value, validate: impl FnOnce(&Value) -> bool) -> bool {
    value.is_null() || validate(value)
}

fn layout(value: &Value, minimum_cards: usize, maximum_cards: usize) -> bool {
    value.as_array().is_some_and(|ratios| {
        (minimum_cards..=maximum_cards).contains(&ratios.len())
            && ratios
                .iter()
                .all(|ratio| ratio.as_f64().is_some_and(|n| n > 0.04 && n <= 1.1))
            && (ratios.iter().filter_map(Value::as_f64).sum::<f64>() - 1.0).abs() <= 0.1
    })
}

fn pomodoro_completion(value: &Value) -> bool {
    fields(
        value,
        &[
            "id",
            "completedAt",
            "observedAt",
            "completedPhase",
            "nextPhase",
            "notificationScheduled",
        ],
    )
    .is_some_and(|item| {
        identifier(&item["id"], 200)
            && timestamp(&item["completedAt"])
            && timestamp(&item["observedAt"])
            && one_of(&item["completedPhase"], PHASES)
            && one_of(&item["nextPhase"], PHASES)
            && item["notificationScheduled"].is_boolean()
    })
}

fn pomodoro(value: &Value) -> bool {
    let mut names = vec![
        "schemaVersion",
        "phase",
        "status",
        "completedFocusSessions",
        "remainingMs",
        "endsAt",
        "runId",
        "notificationScheduled",
        "lastCompletion",
    ];
    let version = value.get("schemaVersion").and_then(Value::as_f64);
    match version {
        Some(1.0) => {}
        Some(2.0) => names.push("phaseDurationMs"),
        _ => return false,
    }

    fields(value, &names).is_some_and(|state| {
        let running = state["status"] == "running";
        let max_remaining = state
            .get("phaseDurationMs")
            .and_then(Value::as_f64)
            .unwrap_or(7_200_000.0);
        one_of(&state["phase"], PHASES)
            && one_of(&state["status"], STATUSES)
            && integer(&state["completedFocusSessions"], 0, MAX_SAFE_INTEGER)
            && (version == Some(1.0) || number(&state["phaseDurationMs"], 60_000.0, 7_200_000.0))
            && number(&state["remainingMs"], 0.0, max_remaining)
            && if running {
                timestamp(&state["endsAt"]) && identifier(&state["runId"], 200)
            } else {
                state["endsAt"].is_null() && optional(&state["runId"], |id| identifier(id, 200))
            }
            && state["notificationScheduled"].is_boolean()
            && optional(&state["lastCompletion"], pomodoro_completion)
    })
}

fn stopwatch(value: &Value) -> bool {
    fields(
        value,
        &[
            "schemaVersion",
            "status",
            "accumulatedMs",
            "runningSince",
            "sessionStartedAt",
        ],
    )
    .is_some_and(|state| {
        integer(&state["schemaVersion"], 1, 1)
            && one_of(&state["status"], STATUSES)
            && integer(&state["accumulatedMs"], 0, YEAR_MS)
            && match state["status"].as_str() {
                Some("idle") => {
                    state["runningSince"].is_null() && state["sessionStartedAt"].is_null()
                }
                Some("paused") => {
                    state["runningSince"].is_null() && timestamp(&state["sessionStartedAt"])
                }
                Some("running") => {
                    timestamp(&state["runningSince"])
                        && timestamp(&state["sessionStartedAt"])
                        && state["runningSince"].as_f64() >= state["sessionStartedAt"].as_f64()
                }
                _ => false,
            }
    })
}

fn entries(
    value: &Value,
    max: usize,
    identity_field: &str,
    validate: impl Fn(&Value) -> bool,
) -> bool {
    fields(value, &["schemaVersion", "entries"]).is_some_and(|object| {
        integer(&object["schemaVersion"], 1, 1)
            && object["entries"].as_array().is_some_and(|items| {
                let mut seen = BTreeSet::new();
                items.len() <= max
                    && items.iter().all(|item| {
                        validate(item)
                            && item[identity_field]
                                .as_str()
                                .is_some_and(|id| seen.insert(id))
                    })
            })
    })
}

fn runtime_identity(value: &Value) -> bool {
    let Some(key) = value.as_str().filter(|key| session_identity(key, 512)) else {
        return false;
    };
    let mut parts = key.splitn(3, ':');
    matches!(
        (parts.next(), parts.next(), parts.next()),
        (Some(pid), Some(start), Some(id))
            if pid.bytes().all(|byte| byte.is_ascii_digit())
                && start.bytes().all(|byte| byte.is_ascii_digit())
                && pid.parse::<u32>().is_ok_and(|pid| pid > 0)
                && start.parse::<u64>().is_ok_and(|start| start <= MAX_SAFE_INTEGER)
                && session_identity(id, 512)
    )
}

fn display_id(value: &Value) -> bool {
    value.as_str().is_some_and(|id| {
        if let Some(number) = id.strip_prefix("macos:") {
            return !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit());
        }
        id.starts_with("monitor:") && bounded_text(id, 9, 2048)
    })
}

fn display_text(value: &Value, minimum: usize) -> bool {
    value
        .as_str()
        .is_some_and(|text| bounded_text(text, minimum, 1024))
}

pub(crate) fn same_value(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Number(left), Value::Number(right)) => left.as_f64() == right.as_f64(),
        (Value::Array(left), Value::Array(right)) => {
            left.len() == right.len() && left.iter().zip(right).all(|(l, r)| same_value(l, r))
        }
        (Value::Object(left), Value::Object(right)) => {
            left.len() == right.len()
                && left.iter().all(|(key, value)| {
                    right.get(key).is_some_and(|other| same_value(value, other))
                })
        }
        _ => left == right,
    }
}

pub(crate) fn valid(key: SettingKey, value: &Value) -> bool {
    use SettingKey::*;

    match key {
        SessionDetailLayout | RuntimeLayout | ServicesLayout | SetupLayout => layout(value, 2, 2),
        FocusLayout => layout(value, 3, 3),
        UsageLayout => layout(value, 1, 4),
        UsageVisibility => value.as_array().is_some_and(|ids| {
            let mut seen = BTreeSet::new();
            (1..=4).contains(&ids.len())
                && ids.iter().all(|id| {
                    one_of(id, &["codex", "agy", "claude", "cursor"]) && seen.insert(id.as_str())
                })
        }),
        UsageSettings => fields(
            value,
            &["refreshMs", "usageMode", "resetMode", "timeFormat"],
        )
        .is_some_and(|settings| {
            matches!(
                settings["refreshMs"].as_f64(),
                Some(300_000.0 | 900_000.0 | 1_800_000.0 | 3_600_000.0)
            ) && one_of(&settings["usageMode"], &["left", "used"])
                && one_of(&settings["resetMode"], &["relative", "absolute"])
                && one_of(&settings["timeFormat"], &["auto", "12h", "24h"])
        }),
        Pet => one_of(value, &["halo-bot", "haloform"]),
        HaloBotLoadout => value.as_str().is_some_and(|loadout| {
            loadout.len() == 4
                && loadout.chars().zip([16, 8, 7, 12]).all(|(part, limit)| {
                    part.to_digit(36).is_some_and(|index| index < limit)
                        && !part.is_ascii_uppercase()
                })
        }),
        PetMotionMap => fields(value, &["schemaVersion", "mapping"]).is_some_and(|config| {
            integer(&config["schemaVersion"], 1, 1)
                && fields(&config["mapping"], MOTIONS)
                    .is_some_and(|mapping| mapping.values().all(|motion| one_of(motion, MOTIONS)))
        }),
        CompletionPetEnabled | MovementBreakEnabled | FileTrayEnabled => value.is_boolean(),
        CompletionPetSize => one_of(value, &["small", "medium", "large"]),
        KeepAwakeMode | SystemKeepAwakeMode => one_of(value, &["on", "agent", "off"]),
        PomodoroSettings => fields(
            value,
            &[
                "schemaVersion",
                "focusMinutes",
                "shortBreakMinutes",
                "longBreakMinutes",
                "longBreakEvery",
            ],
        )
        .is_some_and(|settings| {
            integer(&settings["schemaVersion"], 1, 1)
                && integer(&settings["focusMinutes"], 1, 120)
                && integer(&settings["shortBreakMinutes"], 1, 60)
                && integer(&settings["longBreakMinutes"], 1, 120)
                && integer(&settings["longBreakEvery"], 2, 12)
        }),
        Pomodoro => pomodoro(value),
        Stopwatch => stopwatch(value),
        StopwatchHistory => entries(value, 500, "id", |item| {
            fields(item, &["id", "startedAt", "endedAt", "durationMs"]).is_some_and(|entry| {
                identifier(&entry["id"], 200)
                    && timestamp(&entry["startedAt"])
                    && timestamp(&entry["endedAt"])
                    && entry["endedAt"].as_f64() >= entry["startedAt"].as_f64()
                    && integer(&entry["durationMs"], 0, YEAR_MS)
            })
        }),
        DismissedSessions | DeletedSessions => value.as_object().is_some_and(|tombstones| {
            tombstones
                .iter()
                .all(|(id, time)| session_identity(id, 2048) && timestamp(time))
        }),
        RuntimeEndedIdentities => entries(value, 512, "key", |item| {
            fields(item, &["key", "endedAt"]).is_some_and(|entry| {
                runtime_identity(&entry["key"]) && timestamp(&entry["endedAt"])
            })
        }),
        DisplayPreference => fields(value, &["id", "fingerprint", "name"]).is_some_and(|item| {
            display_id(&item["id"])
                && display_text(&item["fingerprint"], 1)
                && display_text(&item["name"], 0)
        }),
        PetPosition => fields(
            value,
            &[
                "schemaVersion",
                "displayId",
                "displayFingerprint",
                "xRatio",
                "yRatio",
            ],
        )
        .is_some_and(|item| {
            item["schemaVersion"].as_u64() == Some(2)
                && display_id(&item["displayId"])
                && display_text(&item["displayFingerprint"], 1)
                && number(&item["xRatio"], 0.0, 1.0)
                && number(&item["yRatio"], 0.0, 1.0)
        }),
        BatterySleep => fields(value, &["armed", "thresholdPercent"]).is_some_and(|item| {
            item["armed"].is_boolean()
                && item["thresholdPercent"]
                    .as_u64()
                    .is_some_and(|percent| (1..=100).contains(&percent))
        }),
        ShellFinish => one_of(value, &["dynamic-glass", "oled-black"]),
    }
}
