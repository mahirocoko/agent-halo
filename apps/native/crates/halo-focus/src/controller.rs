use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use crate::{
    MAX_STOPWATCH_HISTORY_ENTRIES, PET_FALLBACK_DELAY_MS, PET_HANDOFF_WINDOW_MS, Pomodoro,
    PomodoroPhase, PomodoroSettings, Stopwatch, StopwatchHistoryEntry, TimerStatus,
};

pub const POMODORO_NOTIFICATION_ID: &str = "agent-halo.pomodoro";
const RESTORED_FALLBACK_DELAY_MS: u64 = 2_000;

static EFFECT_SEQUENCE: AtomicU64 = AtomicU64::new(1);

fn next_effect_token() -> u64 {
    EFFECT_SEQUENCE.fetch_add(1, Ordering::Relaxed)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CompletionPetPreferences {
    pub enabled: bool,
    pub offer_movement: bool,
}

impl Default for CompletionPetPreferences {
    fn default() -> Self {
        Self {
            enabled: true,
            offer_movement: false,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CompletionPetPurpose {
    FocusCompletion,
    BreakCompletion,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PetSummon {
    pub token: u64,
    pub completion_id: String,
    pub purpose: CompletionPetPurpose,
    pub next_phase: PomodoroPhase,
    pub offer_movement: bool,
    pub handoff_deadline_ms: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PetAction {
    Dismiss,
    StartFocus,
    StartBreak,
    MovementComplete,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NotificationRequest {
    pub deadline_ms: u64,
    pub title: &'static str,
    pub body: &'static str,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum NotificationOperation {
    Schedule {
        request: NotificationRequest,
        request_permission: bool,
        clear_previous: bool,
    },
    Cancel {
        handoff_deadline_ms: Option<u64>,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NotificationEffect {
    pub token: u64,
    pub operation: NotificationOperation,
    pub(crate) schedule_before_ms: Option<u64>,
}

impl NotificationEffect {
    /// Running-phase schedules expire at the phase deadline and Pet claims at
    /// the handoff deadline.
    pub fn may_submit_at(&self, now: u64) -> bool {
        let deadline = match self.operation {
            NotificationOperation::Schedule { .. } => self.schedule_before_ms,
            NotificationOperation::Cancel {
                handoff_deadline_ms,
            } => handoff_deadline_ms,
        };
        deadline.is_none_or(|deadline| now < deadline)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum NotificationOutcome {
    Scheduled,
    Cancelled,
    /// The shell withdrew a Pet claim before either it or the original alert
    /// reached the notification worker.
    OriginalNotSubmitted,
    Skipped,
    AlreadySubmitted,
    Failed(String),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FocusEffect {
    Notification(NotificationEffect),
    ShowPet(PetSummon),
    /// The shell must hide only the matching summon, even if a manual Pet is visible.
    HidePet(PetSummon),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FocusAction {
    Tick,
    StartPomodoro,
    PausePomodoro,
    RestartPhase,
    ResetPomodoro,
    SkipPhase,
    SetPomodoroSettings(PomodoroSettings),
    SetCompletionPetPreferences(CompletionPetPreferences),
    SetManualCompanionVisible(bool),
    NotificationFinished {
        token: u64,
        outcome: NotificationOutcome,
    },
    PetShown {
        summon: PetSummon,
        shown: bool,
    },
    PetAction {
        token: u64,
        completion_id: String,
        next_phase: Option<PomodoroPhase>,
        action: PetAction,
    },
    StartStopwatch,
    PauseStopwatch,
    FinishStopwatch,
    /// Dispatch after the confirmation UI has accepted the action.
    DiscardStopwatch,
    /// Dispatch after the confirmation UI has accepted the action.
    ClearStopwatchHistory,
}

#[derive(Debug)]
enum PendingNotification {
    Running { deadline: u64, explicit_start: bool },
    Fallback { deadline: u64 },
    Cancel,
    Claim(PetSummon),
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(
    tag = "state",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub(crate) enum FallbackRecovery {
    BeforeDeadline {
        completion_id: String,
        deadline_ms: u64,
    },
    BeforePresentation {
        completion_id: String,
    },
}

impl FallbackRecovery {
    pub(crate) fn completion_id(&self) -> &str {
        match self {
            Self::BeforeDeadline { completion_id, .. }
            | Self::BeforePresentation { completion_id } => completion_id,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PetStage {
    Claiming,
    Showing {
        fallback_cancelled: bool,
    },
    Presenting {
        fallback_cancelled: bool,
        withdrawn: bool,
    },
    Visible,
}

/// Single state owner for both timer tools. Use Unix milliseconds for every
/// action, including effect replies. Save the snapshot before dispatching effects.
#[derive(Debug)]
pub struct FocusController {
    pub(crate) pomodoro: Pomodoro,
    pub(crate) settings: PomodoroSettings,
    pub(crate) stopwatch: Stopwatch,
    pub(crate) history: Vec<StopwatchHistoryEntry>,
    pub(crate) pet_preferences: CompletionPetPreferences,
    pub(crate) scheduled_deadline: Option<u64>,
    pub(crate) exact_notification_possible: bool,
    pub(crate) fallback_recovery: Option<FallbackRecovery>,
    pub(crate) retry_notification_cancel: bool,
    manual_companion_visible: bool,
    recovered: bool,
    pending_notification: Option<(u64, PendingNotification)>,
    notification_error: Option<String>,
    pet: Option<(PetStage, PetSummon)>,
}

impl Default for FocusController {
    fn default() -> Self {
        let settings = PomodoroSettings::default();
        Self {
            pomodoro: Pomodoro::new(settings),
            settings,
            stopwatch: Stopwatch::default(),
            history: Vec::new(),
            pet_preferences: CompletionPetPreferences::default(),
            scheduled_deadline: None,
            exact_notification_possible: false,
            fallback_recovery: None,
            retry_notification_cancel: false,
            manual_companion_visible: false,
            recovered: false,
            pending_notification: None,
            notification_error: None,
            pet: None,
        }
    }
}

impl FocusController {
    pub fn pomodoro(&self) -> &Pomodoro {
        &self.pomodoro
    }

    pub fn pomodoro_settings(&self) -> PomodoroSettings {
        self.settings
    }

    pub fn stopwatch(&self) -> &Stopwatch {
        &self.stopwatch
    }

    pub fn stopwatch_history(&self) -> &[StopwatchHistoryEntry] {
        &self.history
    }

    pub fn completion_pet_preferences(&self) -> CompletionPetPreferences {
        self.pet_preferences
    }

    pub fn notification_error(&self) -> Option<&str> {
        self.notification_error.as_deref()
    }

    /// Restore before the first action. Reconcile overdue state without
    /// replaying Pet or past local notifications. Refresh a future request
    /// with the stable identifier and with existing authorization only.
    pub fn recover(&mut self, now: u64) -> Vec<FocusEffect> {
        if self.recovered {
            return Vec::new();
        }
        self.recovered = true;
        let mut effects = Vec::new();
        self.observe(now, false, &mut effects);
        if self.pomodoro.status == TimerStatus::Running {
            self.schedule_running(false, &mut effects);
        } else if self.retry_notification_cancel || self.pomodoro.last_completion.is_none() {
            self.cancel_notification(None, PendingNotification::Cancel, &mut effects);
        } else {
            match self.fallback_recovery.take() {
                Some(FallbackRecovery::BeforeDeadline { deadline_ms, .. }) if now < deadline_ms => {
                    self.schedule_fallback_at(deadline_ms, &mut effects);
                }
                Some(FallbackRecovery::BeforePresentation { .. }) => {
                    self.schedule_fallback(now, &mut effects);
                }
                _ => {}
            }
        }
        effects
    }

    /// Revalidate before actually presenting an asynchronous Pet show effect.
    pub fn may_show_pet(&self, summon: &PetSummon, now: u64) -> bool {
        self.pet.as_ref().is_some_and(|(stage, active)| {
            matches!(stage, PetStage::Showing { .. })
                && active == summon
                && self.pet_eligible(summon, now)
        })
    }

    /// Call after preflight, then persist the new snapshot before presenting.
    /// Recovery can replace an alert while presentation is still prepared.
    /// After this checkpoint, a crash may have already shown the Pet.
    pub fn begin_pet_presentation(&mut self, summon: &PetSummon, now: u64) -> bool {
        if !self.may_show_pet(summon, now) {
            return false;
        }
        let Some((stage, _)) = self.pet.as_mut() else {
            return false;
        };
        let PetStage::Showing { fallback_cancelled } = *stage else {
            return false;
        };
        *stage = PetStage::Presenting {
            fallback_cancelled,
            withdrawn: false,
        };
        self.fallback_recovery = None;
        true
    }

    pub fn dispatch(&mut self, action: FocusAction, now: u64) -> Vec<FocusEffect> {
        self.recovered = true;
        let mut effects = Vec::new();
        match action {
            FocusAction::Tick => self.observe(now, true, &mut effects),
            FocusAction::StartPomodoro => {
                if self.pomodoro.status == TimerStatus::Running {
                    self.observe(now, true, &mut effects);
                } else {
                    self.start_pomodoro(now, &mut effects);
                }
            }
            FocusAction::PausePomodoro => {
                if self.pomodoro.status == TimerStatus::Running {
                    if !self.pomodoro.complete_due(now, self.settings) {
                        self.pomodoro.pause(now);
                    }
                    self.scheduled_deadline = None;
                    self.exact_notification_possible = false;
                    self.cancel_notification(None, PendingNotification::Cancel, &mut effects);
                }
            }
            FocusAction::RestartPhase | FocusAction::ResetPomodoro | FocusAction::SkipPhase => {
                self.pomodoro.complete_due(now, self.settings);
                self.forget_pet(&mut effects);
                match action {
                    FocusAction::RestartPhase => {
                        self.pomodoro.prepare(self.pomodoro.phase, self.settings)
                    }
                    FocusAction::ResetPomodoro => {
                        self.pomodoro = Pomodoro::new(self.settings);
                        self.notification_error = None;
                    }
                    FocusAction::SkipPhase => {
                        let phase = match self.pomodoro.phase {
                            PomodoroPhase::Focus => PomodoroPhase::ShortBreak,
                            _ => PomodoroPhase::Focus,
                        };
                        self.pomodoro.prepare(phase, self.settings);
                    }
                    _ => unreachable!(),
                }
                self.scheduled_deadline = None;
                self.exact_notification_possible = false;
                self.cancel_notification(None, PendingNotification::Cancel, &mut effects);
            }
            FocusAction::SetPomodoroSettings(settings) => {
                self.observe(now, true, &mut effects);
                let settings = settings.normalized();
                if settings != self.settings {
                    self.settings = settings;
                    self.pomodoro.apply_settings(settings);
                    if self.pomodoro.status == TimerStatus::Running {
                        self.schedule_running(false, &mut effects);
                    }
                }
            }
            FocusAction::SetCompletionPetPreferences(preferences) => {
                let changed = self.pet_preferences.enabled != preferences.enabled;
                self.pet_preferences = preferences;
                if !preferences.enabled {
                    self.dismiss_pet(now, &mut effects);
                }
                self.observe(now, true, &mut effects);
                if changed && self.pomodoro.status == TimerStatus::Running {
                    self.schedule_running(false, &mut effects);
                }
            }
            FocusAction::SetManualCompanionVisible(visible) => {
                self.manual_companion_visible = visible;
                if visible {
                    self.dismiss_pet(now, &mut effects);
                }
            }
            FocusAction::NotificationFinished { token, outcome } => {
                self.notification_finished(token, outcome, now, &mut effects);
            }
            FocusAction::PetShown { summon, shown } => {
                self.pet_shown(summon, shown, now, &mut effects);
            }
            FocusAction::PetAction {
                token,
                completion_id,
                next_phase,
                action,
            } => {
                self.pet_action(token, &completion_id, next_phase, action, now, &mut effects);
            }
            FocusAction::StartStopwatch => self.stopwatch.start(now),
            FocusAction::PauseStopwatch => self.stopwatch.pause(now),
            FocusAction::FinishStopwatch => {
                if let Some(entry) = self.stopwatch.finish(now) {
                    let index = self
                        .history
                        .partition_point(|item| item.ended_at > entry.ended_at);
                    self.history.insert(index, entry);
                    self.history.truncate(MAX_STOPWATCH_HISTORY_ENTRIES);
                }
            }
            FocusAction::DiscardStopwatch => self.stopwatch = Stopwatch::default(),
            FocusAction::ClearStopwatchHistory => self.history.clear(),
        }
        effects
    }

    fn observe(&mut self, now: u64, allow_pet: bool, effects: &mut Vec<FocusEffect>) {
        if self.pet.as_ref().is_some_and(|(stage, summon)| {
            *stage != PetStage::Visible && now >= summon.handoff_deadline_ms
        }) {
            self.dismiss_pet(now, effects);
        }
        if !self.pomodoro.complete_due(now, self.settings) {
            return;
        }
        let completion = self
            .pomodoro
            .last_completion
            .as_ref()
            .expect("completed timer");
        let scheduled_deadline = self.scheduled_deadline.take();
        let exact_notification_possible = std::mem::take(&mut self.exact_notification_possible);
        let pending_deadline = match self.pending_notification.as_ref() {
            Some((_, PendingNotification::Running { deadline, .. })) => Some(*deadline),
            _ => None,
        };
        let handoff_deadline = completion
            .completed_at
            .saturating_add(PET_HANDOFF_WINDOW_MS);
        if !allow_pet
            || !self.pet_preferences.enabled
            || self.manual_companion_visible
            || now >= handoff_deadline
        {
            return;
        }
        // A previously scheduled exact or unknown deadline may already have
        // delivered. A pending exact-deadline operation can also have fired.
        if exact_notification_possible
            || (completion.notification_scheduled
                && scheduled_deadline.is_none_or(|deadline| deadline <= handoff_deadline))
            || pending_deadline.is_some_and(|deadline| deadline <= handoff_deadline)
        {
            return;
        }
        let focus = completion.completed_phase == PomodoroPhase::Focus;
        let summon = PetSummon {
            token: next_effect_token(),
            completion_id: completion.id.clone(),
            purpose: if focus {
                CompletionPetPurpose::FocusCompletion
            } else {
                CompletionPetPurpose::BreakCompletion
            },
            next_phase: completion.next_phase,
            offer_movement: focus && self.pet_preferences.offer_movement,
            handoff_deadline_ms: handoff_deadline,
        };
        if completion.notification_scheduled || pending_deadline.is_some() {
            self.pet = Some((PetStage::Claiming, summon.clone()));
            self.cancel_notification(
                Some(handoff_deadline),
                PendingNotification::Claim(summon),
                effects,
            );
        } else {
            self.show_pet(summon, false, effects);
        }
    }

    fn start_pomodoro(&mut self, now: u64, effects: &mut Vec<FocusEffect>) {
        self.forget_pet(effects);
        self.scheduled_deadline = None;
        self.exact_notification_possible = false;
        self.notification_error = None;
        self.pomodoro.start(now);
        self.schedule_running(true, effects);
    }

    fn schedule_running(&mut self, explicit_start: bool, effects: &mut Vec<FocusEffect>) {
        let Some(end) = self.pomodoro.ends_at else {
            return;
        };
        let explicit_start = explicit_start
            || matches!(
                self.pending_notification,
                Some((
                    _,
                    PendingNotification::Running {
                        explicit_start: true,
                        ..
                    }
                ))
            );
        let deadline = if self.pet_preferences.enabled {
            end.saturating_add(PET_FALLBACK_DELAY_MS)
        } else {
            // A superseded request may already be with macOS even when its
            // acknowledgement never reaches the controller.
            self.exact_notification_possible = true;
            end
        };
        let phase = self.pomodoro.phase;
        let next = self.pomodoro.next_phase(self.settings);
        self.notification(
            NotificationOperation::Schedule {
                request: notification_request(deadline, phase, next, false),
                request_permission: explicit_start,
                clear_previous: explicit_start,
            },
            PendingNotification::Running {
                deadline,
                explicit_start,
            },
            effects,
        );
    }

    fn schedule_fallback(&mut self, now: u64, effects: &mut Vec<FocusEffect>) {
        self.schedule_fallback_at(now.saturating_add(RESTORED_FALLBACK_DELAY_MS), effects);
    }

    fn schedule_fallback_at(&mut self, deadline: u64, effects: &mut Vec<FocusEffect>) {
        let Some(completion) = self.pomodoro.last_completion.as_ref() else {
            return;
        };
        let request = notification_request(
            deadline,
            completion.completed_phase,
            completion.next_phase,
            true,
        );
        self.notification(
            NotificationOperation::Schedule {
                request,
                request_permission: false,
                clear_previous: false,
            },
            PendingNotification::Fallback { deadline },
            effects,
        );
    }

    fn cancel_notification(
        &mut self,
        handoff_deadline_ms: Option<u64>,
        pending: PendingNotification,
        effects: &mut Vec<FocusEffect>,
    ) {
        self.notification(
            NotificationOperation::Cancel {
                handoff_deadline_ms,
            },
            pending,
            effects,
        );
    }

    fn notification(
        &mut self,
        operation: NotificationOperation,
        pending: PendingNotification,
        effects: &mut Vec<FocusEffect>,
    ) {
        let token = next_effect_token();
        self.retry_notification_cancel = matches!(pending, PendingNotification::Cancel);
        let completion = self.pomodoro.last_completion.as_ref();
        self.fallback_recovery = match &pending {
            PendingNotification::Claim(_) => {
                completion.map(|completion| FallbackRecovery::BeforeDeadline {
                    completion_id: completion.id.clone(),
                    deadline_ms: completion
                        .completed_at
                        .saturating_add(PET_FALLBACK_DELAY_MS),
                })
            }
            PendingNotification::Fallback { deadline } => {
                completion.map(|completion| FallbackRecovery::BeforeDeadline {
                    completion_id: completion.id.clone(),
                    deadline_ms: *deadline,
                })
            }
            PendingNotification::Running { deadline, .. } => {
                self.pending_running_fallback(*deadline)
            }
            PendingNotification::Cancel => None,
        };
        let schedule_before_ms = match &pending {
            PendingNotification::Running { .. } => self.pomodoro.ends_at,
            PendingNotification::Fallback { deadline } => Some(*deadline),
            _ => None,
        };
        self.pending_notification = Some((token, pending));
        effects.push(FocusEffect::Notification(NotificationEffect {
            token,
            operation,
            schedule_before_ms,
        }));
    }

    fn pending_running_fallback(&self, deadline: u64) -> Option<FallbackRecovery> {
        let end = self.pomodoro.ends_at?;
        // If an exact or untracked request could have delivered first, the
        // delayed replacement cannot safely be recovered after phase expiry.
        if deadline <= end
            || self.exact_notification_possible
            || (self.pomodoro.notification_scheduled && self.scheduled_deadline != Some(deadline))
        {
            return None;
        }
        Some(FallbackRecovery::BeforeDeadline {
            completion_id: self.pomodoro.run_id.clone()?,
            deadline_ms: deadline,
        })
    }

    fn notification_finished(
        &mut self,
        token: u64,
        outcome: NotificationOutcome,
        now: u64,
        effects: &mut Vec<FocusEffect>,
    ) {
        let Some((pending_token, pending)) = self.pending_notification.as_ref() else {
            return;
        };
        if *pending_token != token || outcome == NotificationOutcome::AlreadySubmitted {
            return;
        }
        if matches!(pending, PendingNotification::Running { .. })
            && self.pomodoro.ends_at.is_some_and(|end| now >= end)
        {
            // Expiry needs the running request to decide whether the Pet must
            // claim an alert. A claim supersedes this reply just as it would
            // if the periodic tick had observed the deadline first.
            self.observe(now, true, effects);
            if !self
                .pending_notification
                .as_ref()
                .is_some_and(|(current, _)| *current == token)
            {
                return;
            }
        }
        let (_, pending) = self
            .pending_notification
            .take()
            .expect("matching notification");
        let fallback_recovery = self.fallback_recovery.take();
        self.notification_error = match &outcome {
            NotificationOutcome::Failed(error) => Some(error.clone()),
            NotificationOutcome::Skipped | NotificationOutcome::OriginalNotSubmitted => {
                self.notification_error.take()
            }
            _ => None,
        };
        match (pending, outcome) {
            (PendingNotification::Running { deadline, .. }, NotificationOutcome::Scheduled) => {
                if self.pomodoro.status == TimerStatus::Running {
                    self.pomodoro.notification_scheduled = true;
                    self.scheduled_deadline = Some(deadline);
                    if let Some(end) = self.pomodoro.ends_at
                        && now < end
                        && deadline > end
                    {
                        self.exact_notification_possible = false;
                    }
                } else if let Some(completion) = self.pomodoro.last_completion.as_mut() {
                    completion.notification_scheduled = true;
                }
            }
            (PendingNotification::Fallback { .. }, NotificationOutcome::Scheduled) => {
                if let Some(completion) = self.pomodoro.last_completion.as_mut() {
                    completion.notification_scheduled = true;
                }
            }
            (PendingNotification::Cancel, NotificationOutcome::Cancelled) => {
                self.retry_notification_cancel = false;
                if let Some(completion) = self.pomodoro.last_completion.as_mut() {
                    completion.notification_scheduled = false;
                }
            }
            (PendingNotification::Running { .. }, NotificationOutcome::Skipped) => {
                self.restore_unconfirmed_original(fallback_recovery, now, effects);
            }
            (
                PendingNotification::Claim(_),
                NotificationOutcome::OriginalNotSubmitted | NotificationOutcome::Skipped,
            ) => {
                self.forget_pet(effects);
                self.restore_unconfirmed_original(fallback_recovery, now, effects);
            }
            (PendingNotification::Claim(summon), result) => {
                let active = self
                    .pet
                    .take()
                    .is_some_and(|(_, current)| current == summon);
                if result == NotificationOutcome::Cancelled && self.matches_completion(&summon) {
                    if let Some(completion) = self.pomodoro.last_completion.as_mut() {
                        completion.notification_scheduled = false;
                    }
                    if active && self.pet_eligible(&summon, now) {
                        self.show_pet(summon, true, effects);
                    } else {
                        self.schedule_fallback(now, effects);
                    }
                }
            }
            _ => {}
        }
    }

    fn restore_unconfirmed_original(
        &mut self,
        recovery: Option<FallbackRecovery>,
        now: u64,
        effects: &mut Vec<FocusEffect>,
    ) {
        // A deferred worker can miss the phase or Pet cutoff while the
        // original alert is still in the future. Reuse its stable request ID
        // and deadline so an unacknowledged pending alert is replaced.
        if let Some(FallbackRecovery::BeforeDeadline {
            completion_id,
            deadline_ms,
        }) = recovery
            && now < deadline_ms
            && self
                .pomodoro
                .last_completion
                .as_ref()
                .is_some_and(|completion| {
                    completion.id == completion_id && !completion.notification_scheduled
                })
        {
            self.schedule_fallback_at(deadline_ms, effects);
        }
    }

    fn matches_completion(&self, summon: &PetSummon) -> bool {
        self.pomodoro.status == TimerStatus::Idle
            && self.pomodoro.phase == summon.next_phase
            && self
                .pomodoro
                .last_completion
                .as_ref()
                .is_some_and(|c| c.id == summon.completion_id)
    }

    fn pet_eligible(&self, summon: &PetSummon, now: u64) -> bool {
        self.pet_preferences.enabled
            && !self.manual_companion_visible
            && now < summon.handoff_deadline_ms
            && self
                .pomodoro
                .last_completion
                .as_ref()
                .is_some_and(|completion| completion.completed_at <= now)
            && self.matches_completion(summon)
    }

    fn show_pet(
        &mut self,
        summon: PetSummon,
        fallback_cancelled: bool,
        effects: &mut Vec<FocusEffect>,
    ) {
        if fallback_cancelled {
            self.fallback_recovery = Some(FallbackRecovery::BeforePresentation {
                completion_id: summon.completion_id.clone(),
            });
        } else {
            self.fallback_recovery = None;
        }
        self.pet = Some((PetStage::Showing { fallback_cancelled }, summon.clone()));
        effects.push(FocusEffect::ShowPet(summon));
    }

    fn pet_shown(
        &mut self,
        summon: PetSummon,
        shown: bool,
        now: u64,
        effects: &mut Vec<FocusEffect>,
    ) {
        let (fallback_cancelled, withdrawn) = match self.pet.as_ref() {
            Some((PetStage::Visible, active)) if active == &summon => return,
            Some((PetStage::Showing { fallback_cancelled }, active)) if active == &summon => {
                (*fallback_cancelled, false)
            }
            Some((
                PetStage::Presenting {
                    fallback_cancelled,
                    withdrawn,
                },
                active,
            )) if active == &summon => (*fallback_cancelled, *withdrawn),
            _ => {
                if shown {
                    effects.push(FocusEffect::HidePet(summon));
                }
                return;
            }
        };
        self.fallback_recovery = None;
        if shown && !withdrawn && self.pet_eligible(&summon, now) {
            self.pet = Some((PetStage::Visible, summon));
        } else {
            // A report of actual presentation owns delivery even if the
            // window must immediately close for crossing the cutoff.
            self.forget_pet(effects);
            if !shown && fallback_cancelled {
                self.schedule_fallback(now, effects);
            }
        }
    }

    fn pet_action(
        &mut self,
        token: u64,
        completion_id: &str,
        next_phase: Option<PomodoroPhase>,
        action: PetAction,
        now: u64,
        effects: &mut Vec<FocusEffect>,
    ) {
        let Some((PetStage::Visible, summon)) = self.pet.as_ref() else {
            return;
        };
        if summon.token != token || summon.completion_id != completion_id {
            return;
        }
        if action == PetAction::Dismiss {
            self.forget_pet(effects);
            return;
        }
        if next_phase != Some(summon.next_phase) || !self.matches_completion(summon) {
            return;
        }
        let permitted = match (summon.purpose, action) {
            (CompletionPetPurpose::BreakCompletion, PetAction::StartFocus)
            | (CompletionPetPurpose::FocusCompletion, PetAction::StartBreak) => true,
            (CompletionPetPurpose::FocusCompletion, PetAction::MovementComplete) => {
                summon.offer_movement
            }
            _ => false,
        };
        if permitted {
            self.start_pomodoro(now, effects);
        }
    }

    fn forget_pet(&mut self, effects: &mut Vec<FocusEffect>) {
        if let Some((stage, summon)) = self.pet.take()
            && stage != PetStage::Claiming
        {
            effects.push(FocusEffect::HidePet(summon));
        }
    }

    fn dismiss_pet(&mut self, now: u64, effects: &mut Vec<FocusEffect>) {
        if let Some((PetStage::Presenting { withdrawn, .. }, summon)) = self.pet.as_mut() {
            if !*withdrawn {
                *withdrawn = true;
                effects.push(FocusEffect::HidePet(summon.clone()));
            }
            // Presentation has started. Only its result can establish
            // whether a replacement alert would double-deliver.
            return;
        }
        let restore = matches!(
            self.pet,
            Some((
                PetStage::Showing {
                    fallback_cancelled: true,
                },
                _
            ))
        );
        self.forget_pet(effects);
        if restore {
            self.schedule_fallback(now, effects);
        }
    }
}

fn notification_request(
    deadline_ms: u64,
    phase: PomodoroPhase,
    next: PomodoroPhase,
    restored: bool,
) -> NotificationRequest {
    let title = match phase {
        PomodoroPhase::Focus => "Focus complete",
        _ => "Break complete",
    };
    let body = match next {
        PomodoroPhase::ShortBreak => "Short break ready",
        PomodoroPhase::LongBreak => "Long break ready",
        PomodoroPhase::Focus if restored => "Focus ready",
        PomodoroPhase::Focus => "Ready for the next focus session",
    };
    NotificationRequest {
        deadline_ms,
        title,
        body,
    }
}
