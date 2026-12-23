use std::cmp::Reverse;
use std::collections::{BTreeMap, HashSet};

use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::controller::FallbackRecovery;
use crate::pomodoro::MAX_CLOCK_SKEW_MS;
use crate::{
    CompletionPetPreferences, FocusController, MAX_STOPWATCH_HISTORY_ENTRIES,
    PET_FALLBACK_DELAY_MS, Pomodoro, PomodoroCompletion, PomodoroPhase, PomodoroSettings,
    Stopwatch, StopwatchHistoryEntry, TimerStatus,
};

pub const POMODORO_STORAGE_KEY: &str = "agent-halo.pomodoro";
pub const POMODORO_SETTINGS_STORAGE_KEY: &str = "agent-halo.pomodoro-settings";
pub const STOPWATCH_STORAGE_KEY: &str = "agent-halo.stopwatch";
pub const STOPWATCH_HISTORY_STORAGE_KEY: &str = "agent-halo.stopwatch-history";
pub const COMPLETION_PET_ENABLED_STORAGE_KEY: &str = "agent-halo.completion-pet-enabled";
pub const MOVEMENT_BREAK_ENABLED_STORAGE_KEY: &str = "agent-halo.movement-break-enabled";
pub const SNAPSHOT_SCHEMA_VERSION: u64 = 1;
const MAX_JS_SAFE_INTEGER: u64 = 9_007_199_254_740_991;
const LEGACY_MAX_STOPWATCH_DURATION_MS: u64 = 365 * 24 * 60 * 60 * 1_000;

pub type LegacyStorage = BTreeMap<String, String>;

#[derive(Debug)]
pub enum SnapshotError {
    Malformed(serde_json::Error),
    InvalidEnvelope,
    UnsupportedVersion(u64),
}

impl std::fmt::Display for SnapshotError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Malformed(error) => write!(f, "Invalid Focus JSON: {error}"),
            Self::InvalidEnvelope => write!(f, "Missing Focus snapshot version or storage object"),
            Self::UnsupportedVersion(version) => {
                write!(f, "Unsupported Focus snapshot version {version}")
            }
        }
    }
}

impl std::error::Error for SnapshotError {}

impl FocusController {
    /// Import exact localStorage strings. Invalid legacy records are normalized
    /// independently, and existing overdue phases complete silently on import.
    pub fn from_legacy(storage: &LegacyStorage, now: u64) -> Self {
        let mut records = serde_json::Map::new();
        for key in [
            POMODORO_STORAGE_KEY,
            POMODORO_SETTINGS_STORAGE_KEY,
            STOPWATCH_STORAGE_KEY,
            STOPWATCH_HISTORY_STORAGE_KEY,
        ] {
            if let Some(value) = storage
                .get(key)
                .and_then(|raw| serde_json::from_str(raw).ok())
            {
                records.insert(key.to_string(), value);
            }
        }
        let mut controller = Self::from_records(&Value::Object(records), now, false, None);
        controller.pet_preferences = CompletionPetPreferences {
            enabled: storage
                .get(COMPLETION_PET_ENABLED_STORAGE_KEY)
                .map(String::as_str)
                != Some("false"),
            offer_movement: storage
                .get(MOVEMENT_BREAK_ENABLED_STORAGE_KEY)
                .map(String::as_str)
                == Some("true"),
        };
        controller
    }

    /// Export the timer keys and the two Pet preferences owned by Focus.
    pub fn to_legacy(&self) -> LegacyStorage {
        self.records()
            .as_object()
            .expect("Focus records object")
            .iter()
            .map(|(key, value)| (key.clone(), value.to_string()))
            .collect()
    }

    /// Save both timers and history together so finishing a stopwatch session
    /// can be persisted as one atomic replacement by the shell.
    pub fn to_snapshot_json(&self) -> String {
        json!({
            "schemaVersion": SNAPSHOT_SCHEMA_VERSION,
            "storage": self.records(),
            "scheduledNotificationDeadlineMs": self.scheduled_deadline,
            "exactNotificationPossible": self.exact_notification_possible,
            "retryNotificationCancel": self.retry_notification_cancel,
            "fallbackRecovery": self.fallback_recovery,
        })
        .to_string()
    }

    pub fn from_snapshot_json(raw: &str, now: u64) -> Result<Self, SnapshotError> {
        let envelope: Value = serde_json::from_str(raw).map_err(SnapshotError::Malformed)?;
        let version = envelope["schemaVersion"]
            .as_u64()
            .ok_or(SnapshotError::InvalidEnvelope)?;
        if version != SNAPSHOT_SCHEMA_VERSION {
            return Err(SnapshotError::UnsupportedVersion(version));
        }
        let records = &envelope["storage"];
        if !records.is_object() {
            return Err(SnapshotError::InvalidEnvelope);
        }
        let deadline = envelope["scheduledNotificationDeadlineMs"].as_u64();
        let mut controller = Self::from_records(records, now, true, deadline);
        controller.exact_notification_possible = controller.pomodoro.status == TimerStatus::Running
            && envelope["exactNotificationPossible"].as_bool() == Some(true);
        controller.retry_notification_cancel = controller.pomodoro.status != TimerStatus::Running
            && envelope["retryNotificationCancel"].as_bool() == Some(true);
        if controller.pomodoro.status == TimerStatus::Running {
            controller.fallback_recovery = read_running_fallback_recovery(&envelope, &controller);
        } else if controller.pomodoro.status == TimerStatus::Idle
            && let Some(completion) = controller.pomodoro.last_completion.as_ref()
        {
            controller.fallback_recovery = read_fallback_recovery(&envelope, completion, now);
        }
        Ok(controller)
    }

    fn from_records(records: &Value, now: u64, native: bool, deadline: Option<u64>) -> Self {
        let mut controller = Self::default();
        controller.settings = read_settings(&records[POMODORO_SETTINGS_STORAGE_KEY]);
        controller.pomodoro = read_pomodoro(
            &records[POMODORO_STORAGE_KEY],
            controller.settings,
            now,
            native,
        );
        controller.stopwatch = read_stopwatch(&records[STOPWATCH_STORAGE_KEY], now, native);
        controller.history = read_history(&records[STOPWATCH_HISTORY_STORAGE_KEY], now, native);
        controller.pet_preferences = CompletionPetPreferences {
            enabled: records[COMPLETION_PET_ENABLED_STORAGE_KEY].as_bool() != Some(false),
            offer_movement: records[MOVEMENT_BREAK_ENABLED_STORAGE_KEY].as_bool() == Some(true),
        };
        controller.scheduled_deadline = deadline.filter(|deadline| {
            controller.pomodoro.notification_scheduled
                && controller.pomodoro.ends_at.is_some_and(|end| {
                    *deadline == end
                        || *deadline == end.saturating_add(crate::PET_FALLBACK_DELAY_MS)
                })
        });
        controller
    }

    fn records(&self) -> Value {
        json!({
            POMODORO_SETTINGS_STORAGE_KEY: {
                "schemaVersion": 1,
                "focusMinutes": self.settings.focus_minutes,
                "shortBreakMinutes": self.settings.short_break_minutes,
                "longBreakMinutes": self.settings.long_break_minutes,
                "longBreakEvery": self.settings.long_break_every,
            },
            POMODORO_STORAGE_KEY: {
                "schemaVersion": 2,
                "phase": self.pomodoro.phase,
                "status": self.pomodoro.status,
                "completedFocusSessions": self.pomodoro.completed_focus_sessions,
                "phaseDurationMs": self.pomodoro.phase_duration_ms,
                "remainingMs": self.pomodoro.remaining_ms,
                "endsAt": self.pomodoro.ends_at,
                "runId": self.pomodoro.run_id,
                "notificationScheduled": self.pomodoro.notification_scheduled,
                "lastCompletion": self.pomodoro.last_completion,
            },
            STOPWATCH_STORAGE_KEY: {
                "schemaVersion": 1,
                "status": self.stopwatch.status,
                "accumulatedMs": self.stopwatch.accumulated_ms,
                "runningSince": self.stopwatch.running_since,
                "sessionStartedAt": self.stopwatch.session_started_at,
            },
            STOPWATCH_HISTORY_STORAGE_KEY: {
                "schemaVersion": 1,
                "entries": self.history,
            },
            COMPLETION_PET_ENABLED_STORAGE_KEY: self.pet_preferences.enabled,
            MOVEMENT_BREAK_ENABLED_STORAGE_KEY: self.pet_preferences.offer_movement,
        })
    }
}

fn read_running_fallback_recovery(
    envelope: &Value,
    controller: &FocusController,
) -> Option<FallbackRecovery> {
    let deadline = controller
        .pomodoro
        .ends_at?
        .saturating_add(PET_FALLBACK_DELAY_MS);
    let recovery = serde_json::from_value(envelope["fallbackRecovery"].clone()).ok()?;
    match &recovery {
        FallbackRecovery::BeforeDeadline {
            completion_id,
            deadline_ms,
        } if !controller.exact_notification_possible
            && controller.pomodoro.run_id.as_ref() == Some(completion_id)
            && deadline == *deadline_ms =>
        {
            Some(recovery)
        }
        _ => None,
    }
}

fn read_fallback_recovery(
    envelope: &Value,
    completion: &PomodoroCompletion,
    now: u64,
) -> Option<FallbackRecovery> {
    if let Some(raw) = envelope.get("fallbackRecovery") {
        let recovery: FallbackRecovery = serde_json::from_value(raw.clone()).ok()?;
        if recovery.completion_id() != completion.id {
            return None;
        }
        if let FallbackRecovery::BeforeDeadline { deadline_ms, .. } = &recovery
            && (*deadline_ms <= completion.completed_at
                || *deadline_ms > now.saturating_add(MAX_CLOCK_SKEW_MS))
        {
            return None;
        }
        return Some(recovery);
    }

    // The old marker did not distinguish a pending claim from an early
    // replacement or potential Pet show. Only recover a known original alert.
    if completion.notification_scheduled
        && envelope["fallbackRecoveryCompletionId"].as_str() == Some(&completion.id)
    {
        return Some(FallbackRecovery::BeforeDeadline {
            completion_id: completion.id.clone(),
            deadline_ms: completion
                .completed_at
                .saturating_add(PET_FALLBACK_DELAY_MS),
        });
    }
    None
}

fn read_settings(raw: &Value) -> PomodoroSettings {
    let default = PomodoroSettings::default();
    PomodoroSettings {
        focus_minutes: bounded(
            &raw["focusMinutes"],
            1,
            120,
            u64::from(default.focus_minutes),
        ) as u16,
        short_break_minutes: bounded(
            &raw["shortBreakMinutes"],
            1,
            60,
            u64::from(default.short_break_minutes),
        ) as u16,
        long_break_minutes: bounded(
            &raw["longBreakMinutes"],
            1,
            120,
            u64::from(default.long_break_minutes),
        ) as u16,
        long_break_every: bounded(
            &raw["longBreakEvery"],
            2,
            12,
            u64::from(default.long_break_every),
        ) as u16,
    }
}

fn read_pomodoro(raw: &Value, settings: PomodoroSettings, now: u64, native: bool) -> Pomodoro {
    let mut state = Pomodoro::new(settings);
    let Some(version @ (1 | 2)) = raw["schemaVersion"].as_u64() else {
        return state;
    };
    state.phase = parse_enum(&raw["phase"]);
    state.status = parse_enum(&raw["status"]);
    let configured_duration = settings.duration_ms(state.phase);
    state.phase_duration_ms = if version == 2 {
        bounded(
            &raw["phaseDurationMs"],
            60_000,
            7_200_000,
            configured_duration,
        )
    } else {
        configured_duration
    };
    state.remaining_ms = bounded(
        &raw["remainingMs"],
        0,
        state.phase_duration_ms,
        state.phase_duration_ms,
    );
    state.completed_focus_sessions = integer(&raw["completedFocusSessions"], native)
        .unwrap_or(0)
        .min(if native { u64::MAX } else { 1_000_000 });
    state.last_completion = read_completion(&raw["lastCompletion"], now, native);
    state.run_id = nonempty(&raw["runId"]).map(str::to_owned);
    if state.status == TimerStatus::Running {
        state.ends_at = integer(&raw["endsAt"], native);
        if state.run_id.is_none()
            || state.ends_at.is_none_or(|end| {
                end > now
                    .saturating_add(state.phase_duration_ms)
                    .saturating_add(MAX_CLOCK_SKEW_MS)
            })
        {
            let saved_completion = state.last_completion.take();
            state.prepare(state.phase, settings);
            state.last_completion = saved_completion;
        } else {
            state.notification_scheduled = raw["notificationScheduled"].as_bool() == Some(true);
            state.complete_due(now, settings);
        }
    }
    state
}

fn read_completion(raw: &Value, now: u64, native: bool) -> Option<PomodoroCompletion> {
    let observed_at = integer(&raw["observedAt"], native)?;
    let completed_at = integer(&raw["completedAt"], native)?;
    let completed_phase: PomodoroPhase =
        serde_json::from_value(raw["completedPhase"].clone()).ok()?;
    let next_phase: PomodoroPhase = serde_json::from_value(raw["nextPhase"].clone()).ok()?;
    let prepared_valid =
        (completed_phase == PomodoroPhase::Focus) != (next_phase == PomodoroPhase::Focus);
    if !prepared_valid
        || completed_at > observed_at
        || observed_at > now.saturating_add(MAX_CLOCK_SKEW_MS)
    {
        return None;
    }
    Some(PomodoroCompletion {
        id: nonempty(&raw["id"])?.to_owned(),
        completed_at,
        observed_at,
        completed_phase,
        next_phase,
        notification_scheduled: raw["notificationScheduled"].as_bool() == Some(true),
    })
}

fn read_stopwatch(raw: &Value, now: u64, native: bool) -> Stopwatch {
    let started_at = integer(&raw["sessionStartedAt"], native).filter(|start| *start <= now);
    let status: TimerStatus = parse_enum(&raw["status"]);
    let Some(started_at) = started_at
        .filter(|_| raw["schemaVersion"].as_u64() == Some(1) && status != TimerStatus::Idle)
    else {
        return Stopwatch::default();
    };
    let running_since = integer(&raw["runningSince"], native)
        .filter(|since| status == TimerStatus::Running && *since >= started_at && *since <= now);
    Stopwatch {
        status: if running_since.is_some() {
            TimerStatus::Running
        } else {
            TimerStatus::Paused
        },
        accumulated_ms: stopwatch_duration(&raw["accumulatedMs"], native),
        running_since,
        session_started_at: Some(started_at),
    }
}

fn read_history(raw: &Value, now: u64, native: bool) -> Vec<StopwatchHistoryEntry> {
    if raw["schemaVersion"].as_u64() != Some(1) {
        return Vec::new();
    }
    let Some(raw_entries) = raw["entries"].as_array() else {
        return Vec::new();
    };
    let mut entries: Vec<_> = raw_entries
        .iter()
        .filter_map(|entry| {
            let id = nonempty(&entry["id"]).filter(|id| id.encode_utf16().count() <= 200)?;
            let started_at = integer(&entry["startedAt"], native)?;
            let ended_at = integer(&entry["endedAt"], native)?;
            if ended_at < started_at || ended_at > now.saturating_add(MAX_CLOCK_SKEW_MS) {
                return None;
            }
            Some(StopwatchHistoryEntry {
                id: id.to_owned(),
                started_at,
                ended_at,
                duration_ms: stopwatch_duration(&entry["durationMs"], native),
            })
        })
        .collect();
    entries.sort_by_key(|entry| Reverse(entry.ended_at));
    let mut seen = HashSet::new();
    entries.retain(|entry| seen.insert(entry.id.clone()));
    entries.truncate(MAX_STOPWATCH_HISTORY_ENTRIES);
    entries
}

fn stopwatch_duration(raw: &Value, native: bool) -> u64 {
    if native {
        raw.as_u64().unwrap_or_default()
    } else {
        bounded(raw, 0, LEGACY_MAX_STOPWATCH_DURATION_MS, 0)
    }
}

fn nonempty(raw: &Value) -> Option<&str> {
    raw.as_str().filter(|value| !value.is_empty())
}

fn parse_enum<T: Default + DeserializeOwned>(raw: &Value) -> T {
    serde_json::from_value(raw.clone()).unwrap_or_default()
}

fn bounded(raw: &Value, minimum: u64, maximum: u64, default: u64) -> u64 {
    raw.as_f64().map_or(default, |value| {
        value.round().clamp(minimum as f64, maximum as f64) as u64
    })
}

fn integer(raw: &Value, native: bool) -> Option<u64> {
    if native {
        return raw.as_u64();
    }
    let number = raw.as_f64()?;
    (number >= 0.0 && number <= MAX_JS_SAFE_INTEGER as f64 && number.fract() == 0.0)
        .then_some(number as u64)
}
