use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::Instant;

use halo_focus::{
    CompletionPetPreferences, CompletionPetPurpose, FocusAction, FocusController, FocusEffect,
    NativeNotifications, NotificationEffect, NotificationOperation, NotificationOutcome, PetAction,
    PetSummon, PomodoroPhase, TimerStatus,
};
use halo_movement::CameraStatus;
use halo_pet::{
    Action, Activity, BreakPhase, Companion, Exercise, Intent, IntentRequest, MovementAttempt,
    MovementChange, MovementOutcome, Presence, Purpose, SessionStatus, Settings, Snapshot, Summon,
    SummonToken, Surface,
};
use halo_store::SettingKey;
use objc2::{MainThreadMarker, rc::autoreleasepool};
use objc2_foundation::NSPoint;
use thiserror::Error;

use crate::camera::{Camera, NativeCamera};
use crate::panel::{CompanionDisplay, EventQueue, MovementCommand, Panel, PanelEvent};
use crate::storage::{Position, Storage};

#[derive(Debug, Error)]
pub enum CompanionError {
    #[error("Focus storage is already owned by another coordinator")]
    AlreadyRunning,
    #[error("The companion is shut down")]
    ShutDown,
    #[error("No display is available for the companion panel")]
    NoDisplay,
    #[error("AppKit could not show the companion panel")]
    PanelUnavailable,
    #[error("{0}")]
    Clock(String),
    #[error(transparent)]
    Storage(#[from] std::io::Error),
    #[error(transparent)]
    Settings(#[from] halo_store::Error),
    #[error(transparent)]
    Snapshot(#[from] halo_focus::SnapshotError),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Pet(#[from] halo_pet::CompanionError),
    #[error(transparent)]
    Art(#[from] halo_pet::AssetError),
}

type NotificationExecutor = Arc<dyn Fn(&NotificationEffect) -> NotificationOutcome + Send + Sync>;
type NotificationReply = (u64, NotificationOutcome);

struct CompletionLink {
    focus: PetSummon,
    pet: SummonToken,
}

/// Sole owner of a Focus controller and its companion. Construct after AppKit
/// initialization and drive `tick` on the main run loop even when Focus is closed.
/// AppKit handlers enqueue intents and never call back into the shell.
pub struct CompanionCoordinator {
    mtm: MainThreadMarker,
    focus: FocusController,
    storage: Storage,
    focus_dirty: bool,
    effects: VecDeque<FocusEffect>,
    notification_executor: NotificationExecutor,
    notification_cleanup: Option<NotificationEffect>,
    cleanup_waiting: Option<u64>,
    submitted_run: Option<(u64, String)>,
    replies: mpsc::Receiver<NotificationReply>,
    send_reply: mpsc::Sender<NotificationReply>,
    companion: Companion,
    completion: Option<CompletionLink>,
    camera: Box<dyn Camera>,
    movement: Option<MovementAttempt>,
    display: Option<CompanionDisplay>,
    position: Option<Position>,
    position_dirty: bool,
    panel: Option<Panel>,
    events: EventQueue,
    presence: Presence,
    next_summon: u64,
    open_focus: bool,
    shutting_down: bool,
}

impl CompanionCoordinator {
    /// Read an existing atomic Focus snapshot or seed it from halo-store's
    /// imported timer settings. Recovery runs before effects are submitted.
    pub fn new(
        mtm: MainThreadMarker,
        storage_dir: impl AsRef<Path>,
    ) -> Result<Self, CompanionError> {
        let notifications = NativeNotifications::default();
        let initialization_error = NativeNotifications::initialize_foreground().err();
        let execute = Arc::new(move |effect: &NotificationEffect| {
            if let Some(error) = &initialization_error {
                return NotificationOutcome::Failed(error.clone());
            }
            notifications.execute(effect)
        });
        Self::with_backends(
            mtm,
            storage_dir.as_ref(),
            Box::new(NativeCamera::new(mtm)),
            execute,
            now_ms()?,
        )
    }

    pub(crate) fn with_backends(
        mtm: MainThreadMarker,
        storage_dir: &Path,
        camera: Box<dyn Camera>,
        notification_executor: NotificationExecutor,
        now: u64,
    ) -> Result<Self, CompanionError> {
        let (storage, focus, position) = Storage::open(storage_dir, now)?;
        let preferences = focus.completion_pet_preferences();
        let (send_reply, replies) = mpsc::channel();
        let mut coordinator = Self {
            mtm,
            effects: VecDeque::new(),
            notification_cleanup: None,
            cleanup_waiting: None,
            submitted_run: None,
            focus,
            storage,
            focus_dirty: true,
            notification_executor,
            replies,
            send_reply,
            companion: Companion::new(Settings {
                completion_enabled: preferences.enabled,
                offer_movement_after_focus: preferences.offer_movement,
                ..Settings::default()
            }),
            completion: None,
            camera,
            movement: None,
            display: None,
            position,
            position_dirty: false,
            panel: None,
            events: EventQueue::default(),
            presence: Presence::default(),
            next_summon: 0,
            open_focus: false,
            shutting_down: false,
        };
        coordinator.recover_focus(now);
        coordinator.flush_focus(now)?;
        Ok(coordinator)
    }

    /// Project into the shell's Focus controls or collapsed timer status.
    pub fn focus(&self) -> &FocusController {
        &self.focus
    }

    pub fn dispatch(&mut self, action: FocusAction) -> Result<(), CompanionError> {
        self.running()?;
        let now = now_ms()?;
        if action == FocusAction::ResetPomodoro
            && let Some(attempt) = self.movement
        {
            self.finish_movement(attempt, MovementOutcome::Cancelled, now);
        }
        if let FocusAction::SetCompletionPetPreferences(preferences) = action {
            let mut settings = self.companion.settings();
            settings.completion_enabled = preferences.enabled;
            settings.offer_movement_after_focus = preferences.offer_movement;
            self.set_pet_settings(settings);
        }
        self.reduce(action, now);
        let result = self.flush_focus(now);
        self.refresh_panel();
        result
    }

    /// Show the persistent manual companion. Repeat invocations preserve its
    /// current controls and any active exercise.
    pub fn show_companion(&mut self) -> Result<(), CompanionError> {
        self.running()?;
        if self.current().is_some_and(|snapshot| {
            matches!(snapshot.summon.purpose, Purpose::ManualCompanion { .. })
        }) {
            return Ok(());
        }
        self.show_manual(None, now_ms()?)
    }

    pub fn show_preview(&mut self) -> Result<(), CompanionError> {
        self.running()?;
        if self.current().is_some_and(|snapshot| {
            matches!(
                snapshot.summon.purpose,
                Purpose::ManualCompanion { .. } | Purpose::SetupPreview
            )
        }) {
            return Ok(());
        }
        let now = now_ms()?;
        let display = self.prepare_panel()?;
        self.dismiss_completion(now);
        let summon = self.local_summon("preview", Purpose::SetupPreview);
        self.show_pet(summon, &display)?;
        self.flush_focus(now)
    }

    /// Whether Setup's preview currently owns a visible AppKit panel.
    pub fn preview_visible(&self) -> bool {
        self.panel.as_ref().is_some_and(Panel::is_visible)
            && self
                .current()
                .is_some_and(|snapshot| snapshot.summon.purpose == Purpose::SetupPreview)
    }

    /// Dismiss the current Pet, stop its movement attempt, and revoke any
    /// completion presentation already underway. Future completions can still
    /// summon a Pet and the timer keeps its notification fallback.
    pub fn hide_pet(&mut self) -> Result<(), CompanionError> {
        self.hide_pet_at(now_ms()?)
    }

    pub(crate) fn hide_pet_at(&mut self, now: u64) -> Result<(), CompanionError> {
        if self.shutting_down {
            return Ok(());
        }
        self.events.borrow_mut().clear();
        self.open_focus = false;
        self.dismiss_completion(now);
        if let Some(snapshot) = self.current() {
            self.withdraw(snapshot.token);
        }
        // Reuse the Focus guard that gives a manual companion priority over a
        // pending completion. Release the suppression before the next run.
        self.reduce(FocusAction::SetManualCompanionVisible(true), now);
        self.reduce(FocusAction::SetManualCompanionVisible(false), now);
        self.drop_pending_pet_show(now);
        self.refresh_panel();
        self.flush_focus(now)
    }

    /// Call only from the exact exercise button in Focus Move. The Pet chooser
    /// submits its own guarded explicit-selection intent.
    pub fn show_exercise(&mut self, exercise: Exercise) -> Result<(), CompanionError> {
        self.running()?;
        self.show_manual(Some(exercise), now_ms()?)
    }

    /// Reconcile the settings store after an explicit Setup import or rollback.
    /// The store owns Pet placement and native timer edits retain precedence.
    pub fn reload_settings(&mut self) -> Result<(), CompanionError> {
        self.running()?;
        let now = now_ms()?;
        let (replacement, position) = self.storage.reload(&self.focus, now)?;
        self.focus_dirty = true;
        self.position = position;
        self.position_dirty = false;
        if let Some(panel) = &mut self.panel {
            panel.invalidate_layout();
        }
        if let Some(focus) = replacement {
            if let Some(link) = self.completion.take() {
                self.withdraw(link.pet);
            }
            self.focus = focus;
            self.recover_focus(now);
            let preferences = self.focus.completion_pet_preferences();
            self.set_pet_settings(Settings {
                completion_enabled: preferences.enabled,
                offer_movement_after_focus: preferences.offer_movement,
                ..self.companion.settings()
            });
            if self.current().is_some_and(|snapshot| {
                matches!(snapshot.summon.purpose, Purpose::ManualCompanion { .. })
            }) {
                self.reduce(FocusAction::SetManualCompanionVisible(true), now);
            }
        }
        self.refresh_panel();
        self.flush_focus(now)
    }

    /// Call after Setup has committed its preferences. The Focus snapshot's Pet
    /// preferences record how its timer and notification state was configured.
    pub fn update_settings(&mut self, settings: Settings) -> Result<(), CompanionError> {
        self.running()?;
        let now = now_ms()?;
        self.set_pet_settings(settings);
        let preferences = CompletionPetPreferences {
            enabled: settings.completion_enabled,
            offer_movement: settings.offer_movement_after_focus,
        };
        if preferences != self.focus.completion_pet_preferences() {
            self.reduce(FocusAction::SetCompletionPetPreferences(preferences), now);
        }
        let result = self.flush_focus(now);
        self.refresh_panel();
        result
    }

    /// Pass the selected display resolved by the shell, including its Primary
    /// fallback when disconnected. None uses the saved Pet display or Primary.
    pub fn update_display(&mut self, display: Option<CompanionDisplay>) {
        if self.display != display {
            self.display = display;
            self.refresh_panel();
        }
    }

    pub fn update_working(&mut self, working: bool) {
        self.update_presence(Presence {
            status: if working {
                SessionStatus::Working
            } else {
                SessionStatus::Idle
            },
            activity: if working {
                Activity::Thinking
            } else {
                Activity::Session
            },
            replay_id: 0,
        });
    }

    /// Preserve activity-specific Pet reactions if the shell has that signal.
    pub fn update_presence(&mut self, presence: Presence) {
        if presence == self.presence {
            return;
        }
        self.presence = presence;
        if let Some(snapshot) = self.current() {
            let _ = self
                .companion
                .update_presence(snapshot.token, presence, Instant::now());
        }
    }

    /// Take the manual companion's Focus navigation request after shell
    /// custody of the coordinator has been released.
    pub fn take_open_focus(&mut self) -> bool {
        std::mem::take(&mut self.open_focus)
    }

    pub fn tick(&mut self) -> Result<(), CompanionError> {
        self.tick_at(now_ms()?)
    }

    pub(crate) fn tick_at(&mut self, now: u64) -> Result<(), CompanionError> {
        if !self.shutting_down {
            self.process_panel_events(now);
            self.reduce(FocusAction::Tick, now);
        }
        self.process_notification_replies(now);
        self.camera.poll();
        if let Some(attempt) = self.movement
            && self.camera.take_completed()
            && let Some(frame) = self.camera.frame()
            && frame.status == CameraStatus::Completed
            && frame.tracking.rep_count == Exercise::REPETITIONS
        {
            self.finish_movement(
                attempt,
                MovementOutcome::Completed {
                    repetitions: frame.tracking.rep_count,
                },
                now,
            );
        }
        let focus_result = self.flush_focus(now);
        self.refresh_panel();
        let position_result = self.flush_position();
        focus_result.and(position_result)
    }

    /// Hides the panel, invalidates all Pet input, and signals camera teardown.
    /// A running timer's native request remains scheduled across normal exit.
    /// A host with a deferred termination phase may keep ticking and check
    /// `capture_released` while background capture finishes stopping.
    pub fn shutdown(&mut self) -> Result<(), CompanionError> {
        self.shutting_down = true;
        self.open_focus = false;
        self.events.borrow_mut().clear();
        self.camera.stop();
        self.movement = None;
        if let Some(snapshot) = self.current() {
            let _ = self.companion.withdraw(snapshot.token);
        }
        if let Some(panel) = self.panel.take() {
            panel.close();
        }
        let now = now_ms()?;
        self.reduce(FocusAction::SetManualCompanionVisible(true), now);
        self.process_notification_replies(now);
        let focus_result = self.flush_focus(now);
        let position_result = self.flush_position();
        focus_result.and(position_result)
    }

    pub fn capture_released(&self) -> bool {
        self.camera.released()
    }

    fn running(&self) -> Result<(), CompanionError> {
        if self.shutting_down {
            Err(CompanionError::ShutDown)
        } else {
            Ok(())
        }
    }

    fn current(&self) -> Option<Snapshot> {
        self.companion.snapshot(Instant::now())
    }

    fn local_summon(&mut self, kind: &str, purpose: Purpose) -> Summon {
        self.next_summon += 1;
        Summon::new(format!("native-{kind}-{}", self.next_summon), purpose)
    }

    fn show_manual(
        &mut self,
        requested_exercise: Option<Exercise>,
        now: u64,
    ) -> Result<(), CompanionError> {
        let display = self.prepare_panel()?;
        let summon = self.local_summon("manual", Purpose::ManualCompanion { requested_exercise });
        let token = match self.show_pet(summon, &display) {
            Ok(token) => token,
            Err(error) => {
                self.dismiss_completion(now);
                self.reduce(FocusAction::SetManualCompanionVisible(false), now);
                self.flush_focus(now)?;
                return Err(error);
            }
        };
        self.reduce(FocusAction::SetManualCompanionVisible(true), now);
        self.flush_focus(now)?;
        if let Some(exercise) = requested_exercise {
            self.pet_intent(
                IntentRequest {
                    summon: token,
                    intent: Intent::StartRequestedExercise(exercise),
                },
                now,
            );
        }
        Ok(())
    }

    fn set_pet_settings(&mut self, settings: Settings) {
        if let Some(change) = self.companion.set_settings(settings) {
            self.change_movement(change);
        }
    }

    fn prepare_panel(&mut self) -> Result<CompanionDisplay, CompanionError> {
        let display = self
            .display
            .clone()
            .or_else(|| CompanionDisplay::resolve(self.mtm, self.position.as_ref()))
            .filter(|display| !display.visible_frame.is_empty())
            .ok_or(CompanionError::NoDisplay)?;
        if self.panel.is_none() {
            self.panel = Some(Panel::new(self.mtm, self.events.clone())?);
        }
        Ok(display)
    }

    fn show_pet(
        &mut self,
        summon: Summon,
        display: &CompanionDisplay,
    ) -> Result<SummonToken, CompanionError> {
        let shown = self.companion.show(summon, self.presence, Instant::now())?;
        if let Some(change) = shown.movement {
            self.change_movement(change);
        }
        let snapshot = self.current().expect("shown companion");
        let panel = self.panel.as_mut().expect("prepared panel");
        panel.end_navigation();
        if panel.present(
            &snapshot,
            display,
            self.position.as_ref(),
            self.camera.as_ref(),
        ) {
            return Ok(shown.token);
        }
        self.withdraw(shown.token);
        Err(CompanionError::PanelUnavailable)
    }

    fn refresh_panel(&mut self) {
        let snapshot = self.current();
        let Some(panel) = &mut self.panel else { return };
        let display = snapshot
            .as_ref()
            .and_then(|_| {
                self.display
                    .clone()
                    .or_else(|| CompanionDisplay::resolve(self.mtm, self.position.as_ref()))
            })
            .filter(|display| !display.visible_frame.is_empty());
        if let (Some(snapshot), Some(display)) = (snapshot, display)
            && panel.present(
                &snapshot,
                &display,
                self.position.as_ref(),
                self.camera.as_ref(),
            )
        {
            return;
        }
        panel.hide();
        if let Some(attempt) = self.movement.take() {
            let _ =
                self.companion
                    .finish_movement(attempt, MovementOutcome::Cancelled, Instant::now());
            self.camera.stop();
        }
    }

    fn recover_focus(&mut self, now: u64) {
        self.notification_cleanup = if self.storage.needs_notification_cleanup() {
            // Allocate this token before the new run's recovery effects so the
            // native notification gate can order cleanup and replacement.
            FocusController::default()
                .recover(now)
                .into_iter()
                .find_map(|effect| {
                    if let FocusEffect::Notification(effect) = effect {
                        Some(effect)
                    } else {
                        None
                    }
                })
        } else {
            None
        };
        self.cleanup_waiting = None;
        self.effects = self.focus.recover(now).into();
        if let Some(cleanup) = &self.notification_cleanup
            && !self
                .effects
                .iter()
                .any(|effect| matches!(effect, FocusEffect::Notification(_)))
        {
            self.effects
                .push_back(FocusEffect::Notification(cleanup.clone()));
        }
    }

    fn reduce(&mut self, action: FocusAction, now: u64) {
        let may_change_snapshot = action != FocusAction::Tick
            || self
                .focus
                .pomodoro()
                .ends_at
                .is_some_and(|deadline| now >= deadline);
        let pet_may_start = matches!(
            &action,
            FocusAction::PetAction {
                action: PetAction::StartFocus | PetAction::StartBreak | PetAction::MovementComplete,
                ..
            }
        );
        let previous_run = if pet_may_start {
            self.focus.pomodoro().run_id.clone()
        } else {
            None
        };
        match &action {
            FocusAction::StartPomodoro
            | FocusAction::PausePomodoro
            | FocusAction::RestartPhase
            | FocusAction::ResetPomodoro
            | FocusAction::SkipPhase => self.storage.mark_native(SettingKey::Pomodoro),
            FocusAction::SetPomodoroSettings(_) => {
                self.storage.mark_native(SettingKey::PomodoroSettings)
            }
            FocusAction::StartStopwatch
            | FocusAction::PauseStopwatch
            | FocusAction::DiscardStopwatch => {
                self.storage.mark_native(SettingKey::Stopwatch);
            }
            FocusAction::FinishStopwatch if self.focus.stopwatch().status != TimerStatus::Idle => {
                self.storage.mark_native(SettingKey::Stopwatch);
                self.storage.mark_native(SettingKey::StopwatchHistory);
            }
            FocusAction::ClearStopwatchHistory => {
                self.storage.mark_native(SettingKey::StopwatchHistory)
            }
            _ => {}
        }
        let effects = self.focus.dispatch(action, now);
        if pet_may_start
            && self.focus.pomodoro().status == TimerStatus::Running
            && self.focus.pomodoro().run_id != previous_run
        {
            self.storage.mark_native(SettingKey::Pomodoro);
        }
        self.focus_dirty |= may_change_snapshot || !effects.is_empty();
        for effect in effects {
            if matches!(effect, FocusEffect::Notification(_)) {
                // Effects withheld by a storage failure can become obsolete before
                // retry. Only queue the current notification operation.
                self.effects
                    .retain(|queued| !matches!(queued, FocusEffect::Notification(_)));
            }
            self.effects.push_back(effect);
        }
    }

    fn persist_focus(&mut self) -> Result<(), CompanionError> {
        if self.focus_dirty {
            self.storage.save_focus(self.focus.to_snapshot_json())?;
            self.focus_dirty = false;
        }
        Ok(())
    }

    fn flush_focus(&mut self, now: u64) -> Result<(), CompanionError> {
        let started = Instant::now();
        loop {
            self.persist_focus()?;
            let Some(effect) = self.effects.pop_front() else {
                return Ok(());
            };
            let current = wall_after(now, started);
            match effect {
                FocusEffect::Notification(effect) => self.submit_notification(effect, current),
                FocusEffect::ShowPet(summon) => self.show_completion(summon, current)?,
                FocusEffect::HidePet(summon) => {
                    if self
                        .completion
                        .as_ref()
                        .is_some_and(|link| link.focus == summon)
                    {
                        let link = self.completion.take().expect("matching completion");
                        self.withdraw(link.pet);
                    }
                }
            }
        }
    }

    fn show_completion(&mut self, summon: PetSummon, now: u64) -> Result<(), CompanionError> {
        let started = Instant::now();
        let result = self.present_completion(&summon, now, started);
        let shown = matches!(result, Ok(true));
        self.reduce(
            FocusAction::PetShown { summon, shown },
            wall_after(now, started),
        );
        result.map(|_| ())
    }

    fn present_completion(
        &mut self,
        summon: &PetSummon,
        now: u64,
        started: Instant,
    ) -> Result<bool, CompanionError> {
        if self.shutting_down || !self.focus.may_show_pet(summon, now) {
            return Ok(false);
        }
        let Some(purpose) = completion_purpose(summon) else {
            return Ok(false);
        };
        let projection = Summon::new(&summon.completion_id, purpose);
        let Ok(display) = self.prepare_panel() else {
            return Ok(false);
        };
        if self.companion.can_show(&projection).is_err()
            || !self
                .focus
                .begin_pet_presentation(summon, wall_after(now, started))
        {
            return Ok(false);
        }

        // Persist the exact presentation checkpoint before showing anything.
        // Once it is durable, recovery cannot safely distinguish a crash
        // immediately before AppKit presentation from a crash after it.
        self.focus_dirty = true;
        self.persist_focus()?;
        if wall_after(now, started) >= summon.handoff_deadline_ms {
            return Ok(false);
        }

        let settings = self.companion.settings();
        self.set_pet_settings(Settings {
            offer_movement_after_focus: summon.offer_movement,
            ..settings
        });
        let shown = self.show_pet(projection, &display);
        self.set_pet_settings(settings);
        if let Ok(pet) = shown {
            self.completion = Some(CompletionLink {
                focus: summon.clone(),
                pet,
            });
            return Ok(true);
        }
        Ok(false)
    }

    fn submit_notification(&mut self, effect: NotificationEffect, now: u64) {
        let executor = self.notification_executor.clone();
        let sender = self.send_reply.clone();
        let token = effect.token;
        let cleanup = self.notification_cleanup.take().and_then(|cleanup| {
            if cleanup.token == token
                || matches!(
                    effect.operation,
                    NotificationOperation::Cancel {
                        handoff_deadline_ms: None
                    }
                )
            {
                self.cleanup_waiting = Some(token);
                None
            } else {
                self.cleanup_waiting = Some(cleanup.token);
                Some(cleanup)
            }
        });
        let running_alert = if matches!(&effect.operation, NotificationOperation::Schedule { .. })
            && self.focus.pomodoro().status == TimerStatus::Running
        {
            self.focus.pomodoro().run_id.clone()
        } else {
            None
        };
        // Newer cancellation can execute while an old permission request is
        // awaiting input. NativeNotifications orders operations by token.
        let result = thread::Builder::new()
            .name("halo-focus-notification".into())
            .spawn(move || {
                autoreleasepool(|_| {
                    if let Some(cleanup) = cleanup {
                        let outcome = executor(&cleanup);
                        let _ = sender.send((cleanup.token, outcome));
                    }
                    let outcome = executor(&effect);
                    let _ = sender.send((token, outcome));
                });
            });
        match result {
            Ok(_) => {
                if let Some(run) = running_alert {
                    self.submitted_run = Some((token, run));
                }
            }
            Err(error) => {
                self.accept_notification(token, NotificationOutcome::Failed(error.to_string()), now)
            }
        }
    }

    fn process_notification_replies(&mut self, now: u64) {
        while let Ok((token, outcome)) = self.replies.try_recv() {
            self.accept_notification(token, outcome, now);
        }
    }

    fn accept_notification(&mut self, token: u64, outcome: NotificationOutcome, now: u64) {
        if self.cleanup_waiting == Some(token) {
            self.cleanup_waiting = None;
            if outcome == NotificationOutcome::Cancelled {
                self.storage.complete_notification_cleanup();
                self.focus_dirty = true;
            }
        }
        if self
            .submitted_run
            .as_ref()
            .is_some_and(|(submitted, _)| *submitted == token)
            && matches!(
                outcome,
                NotificationOutcome::Failed(_) | NotificationOutcome::Skipped
            )
        {
            self.submitted_run = None;
        }
        self.reduce(FocusAction::NotificationFinished { token, outcome }, now);
    }

    fn drop_pending_pet_show(&mut self, now: u64) {
        let completion = self.focus.pomodoro().last_completion.as_ref();
        let original_is_scheduled =
            completion.is_some_and(|completion| completion.notification_scheduled);
        let original_is_in_flight = !original_is_scheduled
            && completion.is_some_and(|completion| {
                self.submitted_run
                    .as_ref()
                    .is_some_and(|(_, run)| *run == completion.id)
            });
        let mut unsubmitted_claim = None;
        self.effects.retain(|effect| match effect {
            FocusEffect::ShowPet(_) => false,
            FocusEffect::Notification(effect)
                if !original_is_in_flight
                    && matches!(
                        effect.operation,
                        NotificationOperation::Cancel {
                            handoff_deadline_ms: Some(_)
                        }
                    ) =>
            {
                unsubmitted_claim = Some(effect.token);
                false
            }
            _ => true,
        });
        if let Some(token) = unsubmitted_claim {
            // Leave an acknowledged request alone. When no request reached a
            // worker, tell Focus that there is nothing to cancel so it can
            // restore the fallback. In-flight requests retain the real claim.
            let outcome = if original_is_scheduled {
                NotificationOutcome::Skipped
            } else {
                NotificationOutcome::OriginalNotSubmitted
            };
            self.reduce(FocusAction::NotificationFinished { token, outcome }, now);
        }
    }

    fn dismiss_completion(&mut self, now: u64) {
        let Some(link) = self.completion.take() else {
            return;
        };
        self.withdraw(link.pet);
        self.reduce(
            FocusAction::PetAction {
                token: link.focus.token,
                completion_id: link.focus.completion_id,
                next_phase: None,
                action: PetAction::Dismiss,
            },
            now,
        );
    }

    fn withdraw(&mut self, token: SummonToken) {
        if let Ok(Some(change)) = self.companion.withdraw(token) {
            self.change_movement(change);
        }
    }

    fn change_movement(&mut self, change: MovementChange) {
        match change {
            MovementChange::Start(attempt) => {
                self.camera.start(attempt.exercise);
                self.movement = Some(attempt);
            }
            MovementChange::Stop(attempt) if self.movement == Some(attempt) => {
                self.camera.stop();
                self.movement = None;
            }
            MovementChange::Stop(_) => {}
        }
    }

    fn finish_movement(&mut self, attempt: MovementAttempt, outcome: MovementOutcome, now: u64) {
        if let Ok(change) = self
            .companion
            .finish_movement(attempt, outcome, Instant::now())
        {
            self.change_movement(change);
            self.consume_pet_action(now);
        }
    }

    fn process_panel_events(&mut self, now: u64) {
        // Drop the RefCell borrow before presenting anything in AppKit.
        let events = self.events.take();
        for event in events {
            match event {
                PanelEvent::Intent(request) => self.pet_intent(request, now),
                PanelEvent::Movement(attempt, command) => {
                    self.movement_command(attempt, command, now);
                }
                PanelEvent::Dragged(token) => self.move_panel(token, NSPoint::new(0.0, 0.0)),
                PanelEvent::Nudge(token, delta) => self.move_panel(token, delta),
            }
        }
    }

    fn movement_command(&mut self, attempt: MovementAttempt, command: MovementCommand, now: u64) {
        if self.movement != Some(attempt) {
            return;
        }
        let failed = self
            .camera
            .frame()
            .is_some_and(|frame| matches!(frame.status, CameraStatus::Failed(_)));
        let intent = |intent| IntentRequest {
            summon: attempt.summon,
            intent,
        };
        match command {
            MovementCommand::Return => {
                let outcome = if failed {
                    MovementOutcome::Failed
                } else {
                    MovementOutcome::Cancelled
                };
                self.finish_movement(attempt, outcome, now);
                self.refresh_panel();
                self.focus_current_controls();
            }
            MovementCommand::Retry if failed => {
                self.finish_movement(attempt, MovementOutcome::Failed, now);
                if self
                    .current()
                    .is_some_and(|snapshot| snapshot.surface == Surface::Collapsed)
                {
                    let _ = self.companion.dispatch(intent(Intent::ToggleControls));
                    let _ = self.companion.dispatch(intent(Intent::ChooseMovement));
                }
                self.pet_intent(intent(Intent::StartExercise(attempt.exercise)), now);
            }
            MovementCommand::StartBreak if failed => {
                self.pet_intent(intent(Intent::StartBreak), now);
            }
            _ => {}
        }
    }

    fn pet_intent(&mut self, request: IntentRequest, now: u64) {
        let before = self.current();
        let Ok(change) = self.companion.dispatch(request) else {
            return;
        };
        if let Some(change) = change {
            self.change_movement(change);
        }
        if request.intent == Intent::Dismiss
            && before.is_some_and(|snapshot| {
                matches!(snapshot.summon.purpose, Purpose::ManualCompanion { .. })
            })
        {
            self.reduce(FocusAction::SetManualCompanionVisible(false), now);
            self.open_focus = false;
        }
        self.consume_pet_action(now);
        self.refresh_panel();
        if matches!(
            request.intent,
            Intent::ToggleControls
                | Intent::Back
                | Intent::ChooseMovement
                | Intent::StartExercise(_)
                | Intent::StartRequestedExercise(_)
        ) {
            self.focus_current_controls();
        } else if request.intent == Intent::OpenFocus
            && let Some(panel) = &self.panel
        {
            panel.end_navigation();
        }
    }

    fn focus_current_controls(&self) {
        if let (Some(panel), Some(snapshot)) = (&self.panel, self.current()) {
            panel.focus_controls(snapshot.surface);
        }
    }

    fn consume_pet_action(&mut self, now: u64) {
        let Some(request) = self.companion.take_action() else {
            return;
        };
        if request.action == Action::OpenFocus {
            self.open_focus = true;
            return;
        }
        let Some(link) = self.completion.as_ref().filter(|link| {
            link.pet == request.summon && link.focus.completion_id == request.summon_id
        }) else {
            return;
        };
        let (action, next_phase) = match request.action {
            Action::StartBreak(phase) => (PetAction::StartBreak, Some(focus_phase(phase))),
            Action::StartFocus => (PetAction::StartFocus, Some(PomodoroPhase::Focus)),
            Action::MovementComplete(phase) => {
                (PetAction::MovementComplete, Some(focus_phase(phase)))
            }
            Action::Dismiss => (PetAction::Dismiss, None),
            Action::OpenFocus => unreachable!("handled above"),
        };
        let token = link.focus.token;
        self.reduce(
            FocusAction::PetAction {
                token,
                completion_id: request.summon_id,
                next_phase,
                action,
            },
            now,
        );
    }

    fn move_panel(&mut self, token: SummonToken, delta: NSPoint) {
        if self
            .current()
            .is_some_and(|snapshot| snapshot.token == token)
            && let Some(position) = self
                .panel
                .as_ref()
                .and_then(|panel| panel.capture_position(delta))
        {
            self.position = Some(position);
            self.position_dirty = true;
        }
    }

    fn flush_position(&mut self) -> Result<(), CompanionError> {
        if self.position_dirty
            && let Some(position) = &self.position
        {
            self.storage.save_position(position)?;
            self.position_dirty = false;
        }
        Ok(())
    }

    #[cfg(feature = "smoke")]
    pub(crate) fn smoke_receive(&mut self, now: u64) -> NotificationReply {
        let (token, outcome) = self
            .replies
            .recv_timeout(std::time::Duration::from_secs(3))
            .expect("synthetic worker did not reply");
        self.accept_notification(token, outcome.clone(), now);
        self.flush_focus(now).unwrap();
        self.refresh_panel();
        (token, outcome)
    }

    #[cfg(feature = "smoke")]
    pub(crate) fn smoke_panel(&self) -> Option<&Panel> {
        self.panel.as_ref()
    }

    #[cfg(feature = "smoke")]
    pub(crate) fn smoke_events(&self) -> &EventQueue {
        &self.events
    }

    #[cfg(feature = "smoke")]
    pub(crate) fn smoke_snapshot(&self) -> Option<Snapshot> {
        self.current()
    }

    #[cfg(feature = "smoke")]
    pub(crate) fn smoke_dispatch(
        &mut self,
        action: FocusAction,
        now: u64,
    ) -> Result<(), CompanionError> {
        self.reduce(action, now);
        self.flush_focus(now)
    }
}

impl Drop for CompanionCoordinator {
    fn drop(&mut self) {
        self.camera.stop();
        if let Some(panel) = self.panel.take() {
            panel.close();
        }
    }
}

fn completion_purpose(summon: &PetSummon) -> Option<Purpose> {
    match (summon.purpose, summon.next_phase) {
        (CompletionPetPurpose::FocusCompletion, PomodoroPhase::ShortBreak) => {
            Some(Purpose::FocusCompletion {
                next: BreakPhase::Short,
            })
        }
        (CompletionPetPurpose::FocusCompletion, PomodoroPhase::LongBreak) => {
            Some(Purpose::FocusCompletion {
                next: BreakPhase::Long,
            })
        }
        (CompletionPetPurpose::BreakCompletion, PomodoroPhase::Focus) => {
            Some(Purpose::BreakCompletion)
        }
        _ => None,
    }
}

fn focus_phase(phase: BreakPhase) -> PomodoroPhase {
    match phase {
        BreakPhase::Short => PomodoroPhase::ShortBreak,
        BreakPhase::Long => PomodoroPhase::LongBreak,
    }
}

fn wall_after(now: u64, started: Instant) -> u64 {
    now.saturating_add(started.elapsed().as_millis() as u64)
}

fn now_ms() -> Result<u64, CompanionError> {
    NativeNotifications::now_ms().map_err(CompanionError::Clock)
}
