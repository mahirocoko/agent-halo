use serde::{Deserialize, Serialize};

use crate::TimerStatus;

pub const COMPLETION_SIGNAL_MS: u64 = 10_000;
pub const PET_HANDOFF_WINDOW_MS: u64 = 3_000;
pub const PET_FALLBACK_DELAY_MS: u64 = 5_000;
pub(crate) const MAX_CLOCK_SKEW_MS: u64 = 300_000;

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum PomodoroPhase {
    #[default]
    Focus,
    ShortBreak,
    LongBreak,
}

impl PomodoroPhase {
    pub fn label(self) -> &'static str {
        match self {
            Self::Focus => "Focus",
            Self::ShortBreak => "Short break",
            Self::LongBreak => "Long break",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PomodoroSettings {
    pub focus_minutes: u16,
    pub short_break_minutes: u16,
    pub long_break_minutes: u16,
    pub long_break_every: u16,
}

impl Default for PomodoroSettings {
    fn default() -> Self {
        Self {
            focus_minutes: 25,
            short_break_minutes: 5,
            long_break_minutes: 15,
            long_break_every: 4,
        }
    }
}

impl PomodoroSettings {
    pub fn duration_ms(self, phase: PomodoroPhase) -> u64 {
        let minutes = match phase {
            PomodoroPhase::Focus => self.focus_minutes.clamp(1, 120),
            PomodoroPhase::ShortBreak => self.short_break_minutes.clamp(1, 60),
            PomodoroPhase::LongBreak => self.long_break_minutes.clamp(1, 120),
        };
        u64::from(minutes) * 60_000
    }

    pub(crate) fn normalized(self) -> Self {
        Self {
            focus_minutes: self.focus_minutes.clamp(1, 120),
            short_break_minutes: self.short_break_minutes.clamp(1, 60),
            long_break_minutes: self.long_break_minutes.clamp(1, 120),
            long_break_every: self.long_break_every.clamp(2, 12),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PomodoroCompletion {
    pub id: String,
    pub completed_at: u64,
    pub observed_at: u64,
    pub completed_phase: PomodoroPhase,
    pub next_phase: PomodoroPhase,
    pub notification_scheduled: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Pomodoro {
    pub phase: PomodoroPhase,
    pub status: TimerStatus,
    pub completed_focus_sessions: u64,
    pub phase_duration_ms: u64,
    pub remaining_ms: u64,
    pub ends_at: Option<u64>,
    pub run_id: Option<String>,
    pub notification_scheduled: bool,
    pub last_completion: Option<PomodoroCompletion>,
}

impl Pomodoro {
    pub(crate) fn new(settings: PomodoroSettings) -> Self {
        let duration = settings.duration_ms(PomodoroPhase::Focus);
        Self {
            phase: PomodoroPhase::Focus,
            status: TimerStatus::Idle,
            completed_focus_sessions: 0,
            phase_duration_ms: duration,
            remaining_ms: duration,
            ends_at: None,
            run_id: None,
            notification_scheduled: false,
            last_completion: None,
        }
    }

    pub fn remaining_at(&self, now: u64) -> u64 {
        self.ends_at
            .map_or(self.remaining_ms, |end| end.saturating_sub(now))
    }

    pub fn countdown_at(&self, now: u64) -> String {
        let seconds = self.remaining_at(now).div_ceil(1_000);
        format!("{}:{:02}", seconds / 60, seconds % 60)
    }

    pub fn progress_at(&self, now: u64) -> f64 {
        (1.0 - self.remaining_at(now) as f64 / self.phase_duration_ms as f64).clamp(0.0, 1.0)
    }

    pub fn completion_visible_at(&self, now: u64) -> bool {
        self.last_completion
            .as_ref()
            .and_then(|completion| now.checked_sub(completion.observed_at))
            .is_some_and(|age| age <= COMPLETION_SIGNAL_MS)
    }

    pub fn cycle_position(&self, settings: PomodoroSettings) -> u64 {
        let cadence = u64::from(settings.normalized().long_break_every);
        if self.phase == PomodoroPhase::LongBreak {
            cadence
        } else {
            self.completed_focus_sessions % cadence
        }
    }

    pub fn next_phase(&self, settings: PomodoroSettings) -> PomodoroPhase {
        if self.phase != PomodoroPhase::Focus {
            return PomodoroPhase::Focus;
        }
        let count = self.completed_focus_sessions.saturating_add(1);
        if count.is_multiple_of(u64::from(settings.normalized().long_break_every)) {
            PomodoroPhase::LongBreak
        } else {
            PomodoroPhase::ShortBreak
        }
    }

    pub(crate) fn start(&mut self, now: u64) {
        if self.remaining_ms == 0 {
            self.remaining_ms = self.phase_duration_ms;
        }
        self.ends_at = Some(now.saturating_add(self.remaining_ms));
        self.run_id.get_or_insert_with(crate::new_id);
        self.status = TimerStatus::Running;
        self.last_completion = None;
    }

    pub(crate) fn pause(&mut self, now: u64) {
        self.remaining_ms = self.remaining_at(now);
        self.status = TimerStatus::Paused;
        self.ends_at = None;
        self.notification_scheduled = false;
    }

    pub(crate) fn prepare(&mut self, phase: PomodoroPhase, settings: PomodoroSettings) {
        self.phase = phase;
        self.status = TimerStatus::Idle;
        self.apply_settings(settings);
        self.ends_at = None;
        self.run_id = None;
        self.notification_scheduled = false;
        self.last_completion = None;
    }

    pub(crate) fn apply_settings(&mut self, settings: PomodoroSettings) {
        if self.status == TimerStatus::Idle {
            self.phase_duration_ms = settings.duration_ms(self.phase);
            self.remaining_ms = self.phase_duration_ms;
        }
    }

    pub(crate) fn complete_due(&mut self, now: u64, settings: PomodoroSettings) -> bool {
        let Some(end) = self.ends_at.filter(|end| *end <= now) else {
            return false;
        };
        let completion = PomodoroCompletion {
            id: self
                .run_id
                .take()
                .unwrap_or_else(|| format!("completed-{end}")),
            completed_at: end,
            observed_at: now,
            completed_phase: self.phase,
            next_phase: self.next_phase(settings),
            notification_scheduled: self.notification_scheduled,
        };
        if self.phase == PomodoroPhase::Focus {
            self.completed_focus_sessions = self.completed_focus_sessions.saturating_add(1);
        }
        self.prepare(completion.next_phase, settings);
        self.last_completion = Some(completion);
        true
    }
}
