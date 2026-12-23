use std::fmt;
use std::time::{Duration, Instant};

use crate::{
    Activity, Loadout, MotionMap, PetIdentity, PetSize, Presence, SessionStatus, SpriteFrame,
    SpriteSurface,
};

const DONE_PRESENTATION: Duration = Duration::from_millis(1700);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    pub identity: PetIdentity,
    pub loadout: Loadout,
    pub size: PetSize,
    pub motion_map: MotionMap,
    pub completion_enabled: bool,
    pub offer_movement_after_focus: bool,
    pub reduce_motion: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            identity: PetIdentity::default(),
            loadout: Loadout::default(),
            size: PetSize::default(),
            motion_map: MotionMap::default(),
            completion_enabled: true,
            offer_movement_after_focus: false,
            reduce_motion: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exercise {
    Squat,
    OverheadReach,
}

impl Exercise {
    pub const REPETITIONS: u8 = 10;

    pub const fn id(self) -> &'static str {
        match self {
            Self::Squat => "squat",
            Self::OverheadReach => "overhead-reach",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Squat => "10 Squats",
            Self::OverheadReach => "10 Overhead Reaches",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BreakPhase {
    Short,
    Long,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purpose {
    FocusCompletion {
        next: BreakPhase,
    },
    BreakCompletion,
    ManualCompanion {
        requested_exercise: Option<Exercise>,
    },
    SetupPreview,
}

impl Purpose {
    pub const fn is_completion(self) -> bool {
        matches!(self, Self::FocusCompletion { .. } | Self::BreakCompletion)
    }

    pub const fn context(self) -> &'static str {
        match self {
            Self::FocusCompletion {
                next: BreakPhase::Short,
            } => "Focus complete · Short break ready",
            Self::FocusCompletion {
                next: BreakPhase::Long,
            } => "Focus complete · Long break ready",
            Self::BreakCompletion => "Break complete · Focus ready",
            Self::ManualCompanion { .. } => "Manual companion",
            Self::SetupPreview => "Pet setup preview",
        }
    }
}

/// Typed summon projection. The owner supplies a unique ID, using the natural
/// completion ID for completion purposes so it can revalidate queued actions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Summon {
    pub id: String,
    pub purpose: Purpose,
}

impl Summon {
    pub const SCHEMA_VERSION: u8 = 2;

    pub fn new(id: impl Into<String>, purpose: Purpose) -> Self {
        Self {
            id: id.into(),
            purpose,
        }
    }
}

/// Surface generation. The shell must use the generation supplied with view
/// events and callbacks rather than looking up the current owner's token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SummonToken(u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MovementAttempt {
    pub summon: SummonToken,
    pub exercise: Exercise,
    sequence: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Surface {
    Collapsed,
    Controls,
    ExercisePicker,
    Movement(MovementAttempt),
}

impl Surface {
    pub const fn size(self) -> (u16, u16) {
        match self {
            Self::Collapsed => (116, 88),
            Self::Controls | Self::ExercisePicker => (260, 230),
            Self::Movement(_) => (600, 420),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub summon: Summon,
    pub token: SummonToken,
    pub surface: Surface,
    pub presence: Presence,
    pub sprite: SpriteFrame,
    pub movement_available: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Intent {
    ToggleControls,
    Back,
    ChooseMovement,
    StartExercise(Exercise),
    /// For the Focus Move tab's original exact exercise click. The requested
    /// exercise must match the manual summon and may only be consumed once.
    StartRequestedExercise(Exercise),
    /// Starts the prepared Focus-completion break, including from the shell's
    /// camera-failure controls while the matching movement attempt is active.
    StartBreak,
    StartFocus,
    OpenFocus,
    Dismiss,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IntentRequest {
    pub summon: SummonToken,
    pub intent: Intent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    StartBreak(BreakPhase),
    StartFocus,
    MovementComplete(BreakPhase),
    OpenFocus,
    Dismiss,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionRequest {
    pub summon_id: String,
    pub summon: SummonToken,
    pub action: Action,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MovementOutcome {
    Completed { repetitions: u8 },
    Cancelled,
    Failed,
}

/// The shell starts or stops its sole capture lifetime using this exact token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MovementChange {
    Start(MovementAttempt),
    Stop(MovementAttempt),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shown {
    pub token: SummonToken,
    pub replaced: Option<SummonToken>,
    pub movement: Option<MovementChange>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompanionError {
    InvalidId,
    AlreadyShown,
    CompletionDisabled,
    ManualPinned,
    ActionPending,
    StaleSummon,
    InvalidIntent,
    StaleAttempt,
    IncompleteMovement,
}

impl fmt::Display for CompanionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidId => "Pet summon ID is empty",
            Self::AlreadyShown => "Pet summon was already shown",
            Self::CompletionDisabled => "Automatic Completion Pet is disabled",
            Self::ManualPinned => "The manual companion is pinned",
            Self::ActionPending => "A Pet action is already pending",
            Self::StaleSummon => "The Pet summon is no longer current",
            Self::InvalidIntent => "That action is unavailable on the current Pet surface",
            Self::StaleAttempt => "The movement attempt is no longer current",
            Self::IncompleteMovement => "Movement completion requires all ten repetitions",
        })
    }
}

impl std::error::Error for CompanionError {}

#[derive(Debug)]
struct Active {
    summon: Summon,
    token: SummonToken,
    presence: Presence,
    presence_since: Instant,
    done_since: Option<Instant>,
    surface: Surface,
    movement_available: bool,
    requested_exercise: Option<Exercise>,
}

impl Active {
    fn movement(&self) -> Option<MovementAttempt> {
        match self.surface {
            Surface::Movement(attempt) => Some(attempt),
            _ => None,
        }
    }

    fn snapshot(&self, now: Instant, settings: Settings) -> Snapshot {
        let (visual_presence, since) = match self.done_since {
            Some(start) if now.saturating_duration_since(start) < DONE_PRESENTATION => (
                Presence {
                    status: SessionStatus::Done,
                    activity: Activity::Done,
                    replay_id: self.presence.replay_id,
                },
                start,
            ),
            Some(start) => (
                self.presence,
                self.presence_since.max(start + DONE_PRESENTATION),
            ),
            None => (self.presence, self.presence_since),
        };
        let sprite = SpriteFrame::sample(
            settings.identity,
            settings.loadout,
            SpriteSurface::Completion(settings.size),
            visual_presence,
            settings.motion_map,
            now.saturating_duration_since(since),
            settings.reduce_motion,
        );
        Snapshot {
            summon: self.summon.clone(),
            token: self.token,
            surface: self.surface,
            presence: self.presence,
            sprite,
            movement_available: self.movement_available,
        }
    }
}

/// Main-thread shell state. The caller provides monotonic time and owns all
/// notification delivery, settings persistence, panel lifecycle, and capture.
#[derive(Debug, Default)]
pub struct Companion {
    settings: Settings,
    sequence: u64,
    active: Option<Active>,
    last_completion_id: Option<String>,
    pending: Option<ActionRequest>,
}

impl Companion {
    pub fn new(settings: Settings) -> Self {
        Self {
            settings,
            ..Self::default()
        }
    }

    pub const fn settings(&self) -> Settings {
        self.settings
    }

    /// Changes the live presentation. The movement offer is frozen per summon.
    /// Disabling automatic completion closes its surface and returns any capture to stop.
    pub fn set_settings(&mut self, settings: Settings) -> Option<MovementChange> {
        self.settings = settings;
        if !settings.completion_enabled
            && self
                .active
                .as_ref()
                .is_some_and(|active| active.summon.purpose.is_completion())
        {
            return self.remove_active();
        }
        None
    }

    /// Checks whether the shell can claim a completion notification handoff.
    /// Call show after claiming it. Show rechecks the current owner and settings.
    pub fn can_show(&self, summon: &Summon) -> Result<(), CompanionError> {
        if summon.id.trim().is_empty() {
            return Err(CompanionError::InvalidId);
        }
        if self
            .active
            .as_ref()
            .is_some_and(|active| active.summon.id == summon.id)
            || (summon.purpose.is_completion()
                && self.last_completion_id.as_ref() == Some(&summon.id))
        {
            return Err(CompanionError::AlreadyShown);
        }
        if summon.purpose.is_completion() && !self.settings.completion_enabled {
            return Err(CompanionError::CompletionDisabled);
        }
        if self.active.as_ref().is_some_and(|active| {
            matches!(active.summon.purpose, Purpose::ManualCompanion { .. })
                && !matches!(summon.purpose, Purpose::ManualCompanion { .. })
        }) {
            return Err(CompanionError::ManualPinned);
        }
        if self.pending.is_some() {
            return Err(CompanionError::ActionPending);
        }
        Ok(())
    }

    pub fn show(
        &mut self,
        summon: Summon,
        presence: Presence,
        now: Instant,
    ) -> Result<Shown, CompanionError> {
        self.can_show(&summon)?;
        let replaced = self.active.as_ref().map(|active| active.token);
        let movement = self.remove_active();
        let token = SummonToken(self.next_sequence());
        let purpose = summon.purpose;
        let requested_exercise = match purpose {
            Purpose::ManualCompanion { requested_exercise } => requested_exercise,
            _ => None,
        };
        let movement_available = matches!(purpose, Purpose::ManualCompanion { .. })
            || (matches!(purpose, Purpose::FocusCompletion { .. })
                && self.settings.offer_movement_after_focus);
        if purpose.is_completion() {
            self.last_completion_id = Some(summon.id.clone());
        }
        self.active = Some(Active {
            summon,
            token,
            presence,
            presence_since: now,
            done_since: purpose.is_completion().then_some(now),
            surface: Surface::Collapsed,
            movement_available,
            requested_exercise,
        });
        Ok(Shown {
            token,
            replaced,
            movement,
        })
    }

    pub fn update_presence(
        &mut self,
        summon: SummonToken,
        presence: Presence,
        now: Instant,
    ) -> Result<(), CompanionError> {
        let active = self.active_mut(summon)?;
        if active.presence != presence {
            active.presence = presence;
            active.presence_since = now;
        }
        Ok(())
    }

    pub fn snapshot(&self, now: Instant) -> Option<Snapshot> {
        self.active
            .as_ref()
            .map(|active| active.snapshot(now, self.settings))
    }

    pub fn dispatch(
        &mut self,
        request: IntentRequest,
    ) -> Result<Option<MovementChange>, CompanionError> {
        let active = self.active_mut(request.summon)?;
        let purpose = active.summon.purpose;
        let surface = active.surface;
        let movement = active.movement();
        match request.intent {
            Intent::ToggleControls if movement.is_none() => {
                active.surface = if surface == Surface::Collapsed {
                    Surface::Controls
                } else {
                    Surface::Collapsed
                };
            }
            Intent::Back if surface == Surface::ExercisePicker => {
                active.surface = Surface::Controls
            }
            Intent::Back if surface == Surface::Controls => active.surface = Surface::Collapsed,
            Intent::ChooseMovement if surface == Surface::Controls && active.movement_available => {
                active.surface = Surface::ExercisePicker;
            }
            Intent::StartExercise(exercise) if surface == Surface::ExercisePicker => {
                return self.start_movement(request.summon, exercise).map(Some);
            }
            Intent::StartRequestedExercise(exercise)
                if surface == Surface::Collapsed && active.requested_exercise == Some(exercise) =>
            {
                return self.start_movement(request.summon, exercise).map(Some);
            }
            Intent::StartBreak if surface == Surface::Controls || movement.is_some() => {
                let Purpose::FocusCompletion { next } = purpose else {
                    return Err(CompanionError::InvalidIntent);
                };
                self.queue(Action::StartBreak(next))?;
                return Ok(self.remove_active());
            }
            Intent::StartFocus
                if surface == Surface::Controls && purpose == Purpose::BreakCompletion =>
            {
                self.queue(Action::StartFocus)?;
                return Ok(self.remove_active());
            }
            Intent::OpenFocus
                if surface == Surface::Controls
                    && matches!(purpose, Purpose::ManualCompanion { .. }) =>
            {
                self.queue(Action::OpenFocus)?;
                self.active_mut(request.summon)?.surface = Surface::Collapsed;
            }
            Intent::Dismiss => {
                // A deliberate Hide supersedes this companion's pending Open Focus.
                if let Some(pending) = self.pending.as_ref()
                    && pending.summon == request.summon
                    && pending.action == Action::OpenFocus
                {
                    self.pending = None;
                }
                self.queue(Action::Dismiss)?;
                return Ok(self.remove_active());
            }
            _ => return Err(CompanionError::InvalidIntent),
        }
        Ok(None)
    }

    /// Completes or leaves the exact attempt launched by a deliberate exercise
    /// action. Manual completion returns to the companion with a Done reaction.
    pub fn finish_movement(
        &mut self,
        attempt: MovementAttempt,
        outcome: MovementOutcome,
        now: Instant,
    ) -> Result<MovementChange, CompanionError> {
        let active = self
            .active
            .as_mut()
            .filter(|active| active.movement() == Some(attempt))
            .ok_or(CompanionError::StaleAttempt)?;
        match outcome {
            MovementOutcome::Completed { repetitions } if repetitions != Exercise::REPETITIONS => {
                return Err(CompanionError::IncompleteMovement);
            }
            MovementOutcome::Completed { .. } => match active.summon.purpose {
                Purpose::FocusCompletion { next } => {
                    self.queue(Action::MovementComplete(next))?;
                    self.remove_active();
                }
                Purpose::ManualCompanion { .. } => {
                    active.surface = Surface::Collapsed;
                    active.done_since = Some(now);
                }
                _ => unreachable!("only movement-eligible summons can start an attempt"),
            },
            MovementOutcome::Cancelled | MovementOutcome::Failed => {
                active.surface = if matches!(active.summon.purpose, Purpose::FocusCompletion { .. })
                {
                    Surface::ExercisePicker
                } else {
                    Surface::Collapsed
                };
            }
        }
        Ok(MovementChange::Stop(attempt))
    }

    /// The shell uses this for show failure, stale delivery, reset, and shutdown.
    /// It also invalidates an unconsumed action from the withdrawn owner.
    pub fn withdraw(
        &mut self,
        summon: SummonToken,
    ) -> Result<Option<MovementChange>, CompanionError> {
        let owns_pending = self
            .pending
            .as_ref()
            .is_some_and(|pending| pending.summon == summon);
        if owns_pending {
            self.pending = None;
        }
        if self
            .active
            .as_ref()
            .is_some_and(|active| active.token == summon)
        {
            return Ok(self.remove_active());
        }
        if owns_pending {
            return Ok(None);
        }
        Err(CompanionError::StaleSummon)
    }

    /// Consumed once by the shell. Pomodoro actions still require the owner to
    /// check the current completion ID, prepared phase, and idle status.
    pub fn take_action(&mut self) -> Option<ActionRequest> {
        self.pending.take()
    }

    fn next_sequence(&mut self) -> u64 {
        self.sequence += 1;
        self.sequence
    }

    fn active_mut(&mut self, token: SummonToken) -> Result<&mut Active, CompanionError> {
        self.active
            .as_mut()
            .filter(|active| active.token == token)
            .ok_or(CompanionError::StaleSummon)
    }

    fn start_movement(
        &mut self,
        summon: SummonToken,
        exercise: Exercise,
    ) -> Result<MovementChange, CompanionError> {
        if self.pending.is_some() {
            return Err(CompanionError::ActionPending);
        }
        let attempt = MovementAttempt {
            summon,
            exercise,
            sequence: self.next_sequence(),
        };
        let active = self.active_mut(summon)?;
        active.surface = Surface::Movement(attempt);
        active.requested_exercise = None;
        Ok(MovementChange::Start(attempt))
    }

    fn queue(&mut self, action: Action) -> Result<(), CompanionError> {
        if self.pending.is_some() {
            return Err(CompanionError::ActionPending);
        }
        let active = self.active.as_ref().ok_or(CompanionError::StaleSummon)?;
        self.pending = Some(ActionRequest {
            summon_id: active.summon.id.clone(),
            summon: active.token,
            action,
        });
        Ok(())
    }

    fn remove_active(&mut self) -> Option<MovementChange> {
        self.active
            .take()
            .and_then(|active| active.movement())
            .map(MovementChange::Stop)
    }
}
