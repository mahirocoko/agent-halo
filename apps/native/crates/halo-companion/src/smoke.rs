//! Synthetic main-thread AppKit smoke. Only built with the smoke feature.

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use halo_focus::{
    FocusAction, NativeNotifications, NotificationEffect, NotificationOperation,
    NotificationOutcome, PET_FALLBACK_DELAY_MS, PET_HANDOFF_WINDOW_MS, PomodoroPhase, TimerStatus,
};
use halo_movement::{CameraError, CameraStatus, TrackerEvent, TrackerUpdate};
use halo_pet::{Exercise, Intent, IntentRequest, Purpose, Settings, Surface};
use halo_store::{LegacyImport, LegacyNativeFiles, SettingKey, Store};
use objc2::{
    MainThreadMarker,
    rc::{Retained, autoreleasepool},
};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSButton, NSView, NSWindow, NSWindowStyleMask,
};
use objc2_foundation::{NSPoint, NSRect, NSSize};
use objc2_quartz_core::CALayer;
use serde_json::json;

use crate::camera::{Camera, CameraFrame};
use crate::panel::{MovementCommand, PanelEvent};
use crate::{CompanionCoordinator, CompanionDisplay, CompanionError};

#[derive(Default)]
struct CameraScript {
    starts: RefCell<Vec<Exercise>>,
    active: Cell<bool>,
    next: Cell<Option<CameraStatus>>,
    completed: Cell<bool>,
}

struct FakeCamera {
    script: Rc<CameraScript>,
    status: Option<CameraStatus>,
    preview: Retained<CALayer>,
}

impl Camera for FakeCamera {
    fn start(&mut self, exercise: Exercise) {
        self.script.starts.borrow_mut().push(exercise);
        self.script.active.set(true);
        self.status = Some(CameraStatus::Tracking);
    }

    fn poll(&mut self) {
        if self.script.active.get()
            && let Some(status) = self.script.next.take()
        {
            self.status = Some(status);
            if status == CameraStatus::Completed {
                self.script.completed.set(true);
            }
            if matches!(status, CameraStatus::Completed | CameraStatus::Failed(_)) {
                self.script.active.set(false);
            }
        }
    }

    fn frame(&self) -> Option<CameraFrame> {
        let status = self.status?;
        let completed = status == CameraStatus::Completed;
        Some(CameraFrame {
            status,
            tracking: TrackerUpdate {
                event: if completed {
                    TrackerEvent::Completed
                } else {
                    TrackerEvent::None
                },
                rep_count: if completed { 10 } else { 3 },
                target_reps: 10,
                guidance: "Keep both shoulders in frame",
                tracking_line_y: Some(0.4),
                target_line_y: Some(0.86),
                progress: 0.42,
            },
        })
    }

    fn take_completed(&mut self) -> bool {
        self.script.completed.replace(false)
    }

    fn preview_layer(&self) -> Option<&CALayer> {
        self.script.active.get().then_some(&self.preview)
    }

    fn preview_rect(&self) -> Option<NSRect> {
        self.script.active.get().then_some(NSRect::new(
            NSPoint::new(0.0, 0.0),
            NSSize::new(440.0, 330.0),
        ))
    }

    fn stop(&mut self) {
        self.script.active.set(false);
        self.script.completed.set(false);
        self.status = None;
    }

    fn released(&self) -> bool {
        !self.script.active.get()
    }
}

#[derive(Default)]
struct NotificationScript {
    deadline_clock: Mutex<Option<u64>>,
    hold: Mutex<Option<(Hold, mpsc::Receiver<()>)>>,
    operations: Mutex<Vec<NotificationEffect>>,
    scheduling_error: Mutex<Option<String>>,
}

#[derive(Clone, Copy)]
enum Hold {
    ExplicitSchedule,
    RecoverySchedule,
    CompletionCancel,
}

impl Hold {
    fn matches(self, operation: &NotificationOperation) -> bool {
        match self {
            Self::ExplicitSchedule => matches!(
                operation,
                NotificationOperation::Schedule {
                    request_permission: true,
                    ..
                }
            ),
            Self::RecoverySchedule => matches!(
                operation,
                NotificationOperation::Schedule {
                    request_permission: false,
                    ..
                }
            ),
            Self::CompletionCancel => matches!(
                operation,
                NotificationOperation::Cancel {
                    handoff_deadline_ms: Some(_)
                }
            ),
        }
    }
}

impl NotificationScript {
    fn execute(&self, effect: &NotificationEffect) -> NotificationOutcome {
        let mut gate = self.hold.lock().unwrap();
        let hold = if gate
            .as_ref()
            .is_some_and(|(kind, _)| kind.matches(&effect.operation))
        {
            gate.take()
        } else {
            None
        };
        drop(gate);
        self.operations.lock().unwrap().push(effect.clone());
        if let Some((_, release)) = hold {
            release
                .recv_timeout(Duration::from_secs(3))
                .expect("smoke did not release held worker");
        }
        if let Some(now) = *self.deadline_clock.lock().unwrap()
            && !effect.may_submit_at(now)
        {
            return NotificationOutcome::Skipped;
        }
        match effect.operation {
            NotificationOperation::Cancel { .. } => NotificationOutcome::Cancelled,
            NotificationOperation::Schedule { .. } => self
                .scheduling_error
                .lock()
                .unwrap()
                .clone()
                .map_or(NotificationOutcome::Scheduled, NotificationOutcome::Failed),
        }
    }

    fn hold_next(&self, command: Hold) -> mpsc::Sender<()> {
        let (send, receive) = mpsc::channel();
        assert!(
            self.hold
                .lock()
                .unwrap()
                .replace((command, receive))
                .is_none()
        );
        send
    }

    fn effects(&self) -> Vec<NotificationEffect> {
        self.operations.lock().unwrap().clone()
    }
}

pub fn run() {
    let mtm = MainThreadMarker::new().expect("AppKit smoke must run on the main thread");
    autoreleasepool(|_| {
        let app = NSApplication::sharedApplication(mtm);
        assert!(app.setActivationPolicy(NSApplicationActivationPolicy::Accessory));
        let now = NativeNotifications::now_ms().unwrap();
        exercise_appkit(mtm, now);
        recover_and_fallback(mtm, now);
        stale_replies_and_failed_movement(mtm, now);
        persistence_failure_withholds_effects(mtm, now);
        shell_hide_and_preview_visibility(mtm, now);
        hide_restores_unsubmitted_alert(mtm, now);
        running_reply_order_during_expiry(mtm, now);
        live_migration_and_rollback(mtm, now);
    });
}

fn make_coordinator(
    mtm: MainThreadMarker,
    storage: &Path,
    camera: &Rc<CameraScript>,
    preview: &Retained<CALayer>,
    notifications: &Arc<NotificationScript>,
    now: u64,
) -> Result<CompanionCoordinator, CompanionError> {
    let notifications = notifications.clone();
    CompanionCoordinator::with_backends(
        mtm,
        storage,
        Box::new(FakeCamera {
            script: camera.clone(),
            status: None,
            preview: preview.clone(),
        }),
        Arc::new(move |effect| notifications.execute(effect)),
        now,
    )
}

fn exercise_appkit(mtm: MainThreadMarker, now: u64) {
    let dir = tempfile::tempdir().unwrap();
    let storage = dir.path().join("settings");
    let camera = Rc::new(CameraScript::default());
    let preview = CALayer::layer();
    let notifications = Arc::new(NotificationScript::default());
    let mut owner =
        make_coordinator(mtm, &storage, &camera, &preview, &notifications, now).unwrap();
    assert!(matches!(
        make_coordinator(mtm, &storage, &camera, &preview, &notifications, now),
        Err(CompanionError::AlreadyRunning),
    ));
    wait_until(&mut owner, now, |_| notifications.effects().len() == 1);
    let baseline = notifications.effects();

    owner.show_preview().unwrap();
    assert_passive(window(&owner));
    click(&owner, "");
    owner.tick_at(now).unwrap();
    assert!(matches!(
        owner.smoke_snapshot().unwrap().summon.purpose,
        Purpose::SetupPreview
    ));
    assert_eq!(owner.smoke_snapshot().unwrap().surface, Surface::Controls);
    assert!(find_button(&window(&owner).contentView().unwrap(), "Choose\nmove").is_none());
    click(&owner, "Close");
    owner.tick_at(now).unwrap();
    assert!(!window(&owner).isVisible());
    assert!(window(&owner).ignoresMouseEvents());

    owner.show_companion().unwrap();
    assert_passive(window(&owner));
    click(&owner, "");
    owner.tick_at(now).unwrap();
    click(&owner, "Focus");
    owner.tick_at(now).unwrap();
    assert!(owner.take_open_focus());
    assert!(!owner.take_open_focus());
    click(&owner, "");
    owner.tick_at(now).unwrap();
    click(&owner, "Choose\nmove");
    owner.tick_at(now).unwrap();
    assert_eq!(
        owner.smoke_snapshot().unwrap().surface,
        Surface::ExercisePicker
    );
    assert!(camera.starts.borrow().is_empty());
    click(&owner, "10\nSquats");
    owner.tick_at(now).unwrap();
    assert_eq!(*camera.starts.borrow(), [Exercise::Squat]);
    assert!(preview.superlayer().is_some());
    assert_eq!(window(&owner).frame().size, NSSize::new(600.0, 420.0));
    window(&owner).contentView().unwrap().displayIfNeeded();

    let Surface::Movement(stale) = owner.smoke_snapshot().unwrap().surface else {
        panic!("Squat has no attempt");
    };
    camera
        .next
        .set(Some(CameraStatus::Failed(CameraError::Denied)));
    owner.tick_at(now).unwrap();
    assert!(preview.superlayer().is_none());
    assert!(owner.capture_released());
    assert!(find_button(&window(&owner).contentView().unwrap(), "Back to Pet").is_some());
    click(&owner, "Try again");
    owner.tick_at(now).unwrap();
    let Surface::Movement(retry) = owner.smoke_snapshot().unwrap().surface else {
        panic!("Retry did not select Squat");
    };
    assert_ne!(stale, retry);
    assert!(camera.active.get());
    click(&owner, "Close");
    owner.tick_at(now).unwrap();
    assert_eq!(owner.smoke_snapshot().unwrap().surface, Surface::Collapsed);

    owner.show_exercise(Exercise::OverheadReach).unwrap();
    owner
        .smoke_events()
        .borrow_mut()
        .push_back(PanelEvent::Movement(stale, MovementCommand::Return));
    owner.tick_at(now).unwrap();
    assert!(camera.active.get());
    assert_eq!(
        *camera.starts.borrow(),
        [Exercise::Squat, Exercise::Squat, Exercise::OverheadReach]
    );
    camera.next.set(Some(CameraStatus::Completed));
    owner.tick_at(now).unwrap();
    assert_eq!(owner.smoke_snapshot().unwrap().surface, Surface::Collapsed);
    assert!(owner.capture_released());
    assert_eq!(owner.focus().pomodoro().status, TimerStatus::Idle);
    assert_eq!(notifications.effects(), baseline);

    let token = owner.smoke_snapshot().unwrap().token;
    let before = window(&owner).frame();
    owner
        .smoke_events()
        .borrow_mut()
        .push_back(PanelEvent::Nudge(token, NSPoint::new(-48.0, 48.0)));
    owner.tick_at(now).unwrap();
    let moved = window(&owner).frame();
    assert!((moved.origin.x - before.origin.x + 48.0).abs() < 0.01);
    assert!((moved.origin.y - before.origin.y - 48.0).abs() < 0.01);
    assert!(
        Store::open(&storage)
            .unwrap()
            .snapshot()
            .unwrap()
            .values
            .contains_key(&SettingKey::PetPosition)
    );

    send_intent(&owner, Intent::Dismiss);
    owner.tick_at(now).unwrap();
    assert!(owner.smoke_snapshot().is_none());
    owner.show_companion().unwrap();
    assert_eq!(window(&owner).frame(), moved);
    owner.show_exercise(Exercise::Squat).unwrap();
    owner.update_display(Some(CompanionDisplay {
        id: "macos:42".into(),
        fingerprint: "synthetic disconnected display".into(),
        visible_frame: NSRect::ZERO,
    }));
    assert!(owner.capture_released());
    assert!(preview.superlayer().is_none());
    assert!(!window(&owner).isVisible());
    owner.update_display(None);
    assert_eq!(window(&owner).frame(), moved);

    owner.show_exercise(Exercise::Squat).unwrap();
    owner.dispatch(FocusAction::ResetPomodoro).unwrap();
    assert!(owner.capture_released());
    assert_eq!(owner.smoke_snapshot().unwrap().surface, Surface::Collapsed);
    owner.show_exercise(Exercise::Squat).unwrap();
    owner.shutdown().unwrap();
    assert!(owner.capture_released());
    assert!(preview.superlayer().is_none());
    assert!(owner.smoke_panel().is_none());
    assert!(matches!(
        owner.show_preview(),
        Err(CompanionError::ShutDown)
    ));
    drop(owner);
    let mut restored =
        make_coordinator(mtm, &storage, &camera, &preview, &notifications, now).unwrap();
    restored.show_companion().unwrap();
    assert_eq!(window(&restored).frame(), moved);
    restored.shutdown().unwrap();
    println!(
        "PASS AppKit Pet preview, manual controls, camera-free chooser, preview layer, denial, stale token, both choices, movement isolation, drag anchor, display loss, reset and teardown"
    );
}

fn recover_and_fallback(mtm: MainThreadMarker, now: u64) {
    let dir = tempfile::tempdir().unwrap();
    let storage = dir.path().join("settings");
    let store = Store::open(&storage).unwrap();
    store
        .apply(
            0,
            [
                (
                    SettingKey::PomodoroSettings,
                    Some(json!({
                        "schemaVersion": 1, "focusMinutes": 1, "shortBreakMinutes": 1,
                        "longBreakMinutes": 1, "longBreakEvery": 2,
                    })),
                ),
                (SettingKey::MovementBreakEnabled, Some(json!(true))),
            ]
            .into(),
        )
        .unwrap();
    let camera = Rc::new(CameraScript::default());
    let preview = CALayer::layer();
    let notifications = Arc::new(NotificationScript::default());
    let make =
        |now| make_coordinator(mtm, &storage, &camera, &preview, &notifications, now).unwrap();

    let mut owner = make(now);
    wait_until(&mut owner, now, |_| notifications.effects().len() == 1);
    assert_eq!(owner.focus().pomodoro_settings().focus_minutes, 1);
    assert!(owner.focus().completion_pet_preferences().offer_movement);
    owner
        .smoke_dispatch(FocusAction::StartPomodoro, now)
        .unwrap();
    owner
        .smoke_dispatch(FocusAction::StartStopwatch, now)
        .unwrap();
    wait_until(&mut owner, now, |owner| {
        owner.focus().pomodoro().notification_scheduled
    });
    let end = owner.focus().pomodoro().ends_at.unwrap();
    owner.shutdown().unwrap();
    drop(owner);

    let mut owner = make(now + 100);
    assert_eq!(owner.focus().pomodoro().ends_at, Some(end));
    assert_eq!(owner.focus().stopwatch().status, TimerStatus::Running);
    wait_until(&mut owner, now + 100, |_| {
        notifications.effects().len() == 3
    });
    owner.tick_at(end).unwrap();
    wait_until(&mut owner, end, |owner| owner.smoke_snapshot().is_some());
    assert_passive(window(&owner));
    assert_eq!(owner.focus().pomodoro().phase, PomodoroPhase::ShortBreak);
    assert_eq!(owner.focus().pomodoro().status, TimerStatus::Idle);
    assert!(matches!(
        notifications.effects().last().unwrap().operation,
        NotificationOperation::Cancel {
            handoff_deadline_ms: Some(_)
        }
    ));
    assert!(camera.starts.borrow().is_empty());

    send_intent(&owner, Intent::ToggleControls);
    send_intent(&owner, Intent::ChooseMovement);
    owner.tick_at(end).unwrap();
    assert!(camera.starts.borrow().is_empty());
    send_intent(&owner, Intent::StartExercise(Exercise::Squat));
    owner.tick_at(end).unwrap();
    camera.next.set(Some(CameraStatus::Completed));
    owner.tick_at(end + 1).unwrap();
    assert_eq!(owner.focus().pomodoro().phase, PomodoroPhase::ShortBreak);
    assert_eq!(owner.focus().pomodoro().status, TimerStatus::Running);
    assert!(owner.smoke_snapshot().is_none());
    assert!(owner.capture_released());
    owner
        .smoke_dispatch(FocusAction::FinishStopwatch, end + 1)
        .unwrap();
    assert_eq!(owner.focus().stopwatch_history().len(), 1);
    wait_until(&mut owner, end + 1, |owner| {
        owner.focus().pomodoro().notification_scheduled
    });

    // The next completion claims cancellation successfully, then the selected
    // display disappears. The owner must restore a notification without asking.
    let end = owner.focus().pomodoro().ends_at.unwrap();
    owner.update_display(Some(CompanionDisplay {
        id: "macos:42".into(),
        fingerprint: "synthetic disconnected display".into(),
        visible_frame: NSRect::ZERO,
    }));
    owner.tick_at(end).unwrap();
    wait_until(&mut owner, end, |owner| {
        owner
            .focus()
            .pomodoro()
            .last_completion
            .as_ref()
            .is_some_and(|completion| completion.notification_scheduled)
            && matches!(
                notifications.effects().last().unwrap().operation,
                NotificationOperation::Schedule {
                    request_permission: false,
                    clear_previous: false,
                    ..
                }
            )
    });
    assert!(owner.smoke_snapshot().is_none());
    assert_eq!(owner.focus().pomodoro().phase, PomodoroPhase::Focus);
    assert_eq!(owner.focus().stopwatch_history().len(), 1);
    owner.shutdown().unwrap();
    drop(owner);

    let mut owner = make(end + 100);
    assert_eq!(owner.focus().stopwatch_history().len(), 1);
    assert_eq!(owner.focus().pomodoro().status, TimerStatus::Idle);
    assert!(owner.smoke_snapshot().is_none());
    owner.update_display(None);
    owner
        .update_settings(Settings {
            completion_enabled: false,
            ..Settings::default()
        })
        .unwrap();
    notifications
        .scheduling_error
        .lock()
        .unwrap()
        .replace("synthetic notification denial".into());
    owner
        .smoke_dispatch(FocusAction::StartPomodoro, end + 100)
        .unwrap();
    wait_until(&mut owner, end + 101, |owner| {
        owner.focus().notification_error().is_some()
    });
    assert_eq!(owner.focus().pomodoro().status, TimerStatus::Running);
    assert_eq!(
        owner.focus().notification_error(),
        Some("synthetic notification denial")
    );
    owner.shutdown().unwrap();
    println!(
        "PASS atomic timer and history reopen, one completion handoff, ten-rep prepared break start, display failure fallback and notification denial"
    );
}

fn stale_replies_and_failed_movement(mtm: MainThreadMarker, now: u64) {
    let dir = tempfile::tempdir().unwrap();
    let storage = dir.path().join("settings");
    let camera = Rc::new(CameraScript::default());
    let preview = CALayer::layer();
    let notifications = Arc::new(NotificationScript::default());
    let mut owner =
        make_coordinator(mtm, &storage, &camera, &preview, &notifications, now).unwrap();
    owner.smoke_receive(now);
    owner
        .update_settings(Settings {
            offer_movement_after_focus: true,
            ..Settings::default()
        })
        .unwrap();

    let release = notifications.hold_next(Hold::ExplicitSchedule);
    owner
        .smoke_dispatch(FocusAction::StartPomodoro, now)
        .unwrap();
    wait_until(&mut owner, now, |_| notifications.effects().len() == 2);
    let delayed_start = notifications.effects()[1].token;
    owner
        .smoke_dispatch(FocusAction::ResetPomodoro, now + 1)
        .unwrap();
    assert_eq!(
        owner.smoke_receive(now + 1).1,
        NotificationOutcome::Cancelled
    );
    release.send(()).unwrap();
    assert_eq!(
        owner.smoke_receive(now + 2),
        (delayed_start, NotificationOutcome::Scheduled)
    );
    assert_eq!(owner.focus().pomodoro().status, TimerStatus::Idle);
    assert!(!owner.focus().pomodoro().notification_scheduled);

    owner
        .smoke_dispatch(FocusAction::StartPomodoro, now + 3)
        .unwrap();
    assert_eq!(
        owner.smoke_receive(now + 3).1,
        NotificationOutcome::Scheduled
    );
    let end = owner.focus().pomodoro().ends_at.unwrap();
    let release = notifications.hold_next(Hold::CompletionCancel);
    owner.tick_at(end).unwrap();
    wait_until(&mut owner, end, |_| notifications.effects().len() == 5);
    let delayed_claim = notifications.effects()[4].token;
    owner
        .smoke_dispatch(FocusAction::ResetPomodoro, end + 1)
        .unwrap();
    assert_eq!(
        owner.smoke_receive(end + 1).1,
        NotificationOutcome::Cancelled
    );
    owner
        .smoke_dispatch(FocusAction::StartPomodoro, end + 2)
        .unwrap();
    assert_eq!(
        owner.smoke_receive(end + 2).1,
        NotificationOutcome::Scheduled
    );
    release.send(()).unwrap();
    assert_eq!(
        owner.smoke_receive(end + 3),
        (delayed_claim, NotificationOutcome::Cancelled)
    );
    assert_eq!(notifications.effects().len(), 7);
    assert_eq!(owner.focus().pomodoro().status, TimerStatus::Running);
    assert!(owner.smoke_snapshot().is_none());

    let end = owner.focus().pomodoro().ends_at.unwrap();
    owner.tick_at(end).unwrap();
    assert_eq!(owner.smoke_receive(end).1, NotificationOutcome::Cancelled);
    assert_passive(window(&owner));
    send_intent(&owner, Intent::ToggleControls);
    send_intent(&owner, Intent::ChooseMovement);
    owner.tick_at(end).unwrap();
    send_intent(&owner, Intent::StartExercise(Exercise::OverheadReach));
    owner.tick_at(end).unwrap();
    camera
        .next
        .set(Some(CameraStatus::Failed(CameraError::Denied)));
    owner.tick_at(end + 1).unwrap();
    assert!(preview.superlayer().is_none());

    click(&owner, "Start break");
    click(&owner, "Start break");
    owner.tick_at(end + 2).unwrap();
    assert_eq!(
        owner.smoke_receive(end + 2).1,
        NotificationOutcome::Scheduled
    );
    assert_eq!(owner.focus().pomodoro().phase, PomodoroPhase::ShortBreak);
    assert_eq!(owner.focus().pomodoro().status, TimerStatus::Running);
    assert!(owner.smoke_snapshot().is_none());
    assert!(owner.capture_released());
    assert_eq!(notifications.effects().len(), 9);

    let end = owner.focus().pomodoro().ends_at.unwrap();
    owner.tick_at(end).unwrap();
    assert_eq!(owner.smoke_receive(end).1, NotificationOutcome::Cancelled);
    assert_eq!(
        owner.smoke_snapshot().unwrap().summon.purpose,
        Purpose::BreakCompletion
    );
    assert_passive(window(&owner));
    click(&owner, "");
    owner.tick_at(end).unwrap();
    assert!(find_button(&window(&owner).contentView().unwrap(), "Choose\nmove").is_none());
    click(&owner, "Start\nFocus");
    owner.tick_at(end + 1).unwrap();
    assert_eq!(
        owner.smoke_receive(end + 1).1,
        NotificationOutcome::Scheduled
    );
    assert_eq!(owner.focus().pomodoro().phase, PomodoroPhase::Focus);
    assert_eq!(owner.focus().pomodoro().status, TimerStatus::Running);
    assert_eq!(notifications.effects().len(), 11);

    owner.shutdown().unwrap();
    println!(
        "PASS late schedule and handoff acknowledgements after Reset, explicit retry generation, direct Start break after camera failure, and the break-completion Start Focus action"
    );
}

fn persistence_failure_withholds_effects(mtm: MainThreadMarker, now: u64) {
    let dir = tempfile::tempdir().unwrap();
    let storage = dir.path().join("settings");
    let camera = Rc::new(CameraScript::default());
    let preview = CALayer::layer();
    let notifications = Arc::new(NotificationScript::default());
    let mut owner =
        make_coordinator(mtm, &storage, &camera, &preview, &notifications, now).unwrap();
    owner.smoke_receive(now);
    let snapshot = storage.join("focus-state.json");
    let original = storage.join("original-state.json");
    std::fs::rename(&snapshot, &original).unwrap();
    std::fs::create_dir(&snapshot).unwrap();
    let start = owner.smoke_dispatch(FocusAction::StartPomodoro, now);
    assert!(matches!(start, Err(CompanionError::Storage(_))));
    assert_eq!(notifications.effects().len(), 1);
    std::fs::remove_dir(&snapshot).unwrap();
    std::fs::rename(&original, &snapshot).unwrap();

    owner.tick_at(now).unwrap();
    assert_eq!(owner.smoke_receive(now).1, NotificationOutcome::Scheduled);
    assert_eq!(notifications.effects().len(), 2);
    assert_eq!(owner.focus().pomodoro().status, TimerStatus::Running);
    owner.shutdown().unwrap();
    drop(owner);

    let mut restored =
        make_coordinator(mtm, &storage, &camera, &preview, &notifications, now).unwrap();
    assert_eq!(restored.focus().pomodoro().status, TimerStatus::Running);
    restored.shutdown().unwrap();
    println!(
        "PASS durable-write failure withheld the notification and retry persisted the run once"
    );
}

fn shell_hide_and_preview_visibility(mtm: MainThreadMarker, now: u64) {
    let dir = tempfile::tempdir().unwrap();
    let storage = dir.path().join("settings");
    let camera = Rc::new(CameraScript::default());
    let preview = CALayer::layer();
    let notifications = Arc::new(NotificationScript::default());
    let mut owner =
        make_coordinator(mtm, &storage, &camera, &preview, &notifications, now).unwrap();
    owner.smoke_receive(now);
    assert!(!owner.preview_visible());
    owner.hide_pet().unwrap();

    owner.show_preview().unwrap();
    assert!(owner.preview_visible());
    owner.update_display(Some(CompanionDisplay {
        id: "macos:42".into(),
        fingerprint: "synthetic disconnected display".into(),
        visible_frame: NSRect::ZERO,
    }));
    assert!(!owner.preview_visible());
    owner.update_display(None);
    assert!(owner.preview_visible());
    owner.hide_pet().unwrap();
    owner.hide_pet().unwrap();
    assert!(!owner.preview_visible());
    assert!(!window(&owner).isVisible());
    assert!(window(&owner).ignoresMouseEvents());

    owner.show_companion().unwrap();
    owner.show_preview().unwrap();
    assert!(!owner.preview_visible());
    send_intent(&owner, Intent::ToggleControls);
    send_intent(&owner, Intent::OpenFocus);
    owner.tick_at(now).unwrap();
    owner.hide_pet().unwrap();
    assert!(!owner.take_open_focus());
    owner.show_exercise(Exercise::Squat).unwrap();
    assert!(preview.superlayer().is_some());
    camera.next.set(Some(CameraStatus::Completed));
    owner.hide_pet().unwrap();
    assert!(owner.capture_released());
    assert!(preview.superlayer().is_none());
    assert!(owner.smoke_snapshot().is_none());
    assert_eq!(owner.focus().pomodoro().status, TimerStatus::Idle);
    assert_eq!(notifications.effects().len(), 1);

    // An already submitted cancellation can acknowledge after Hide. Focus
    // must restore the alert without presenting that completion Pet.
    owner
        .smoke_dispatch(FocusAction::StartPomodoro, now)
        .unwrap();
    assert_eq!(owner.smoke_receive(now).1, NotificationOutcome::Scheduled);
    let end = owner.focus().pomodoro().ends_at.unwrap();
    let release = notifications.hold_next(Hold::CompletionCancel);
    owner.tick_at(end).unwrap();
    wait_until(&mut owner, end, |_| notifications.effects().len() == 3);
    owner.hide_pet().unwrap();
    release.send(()).unwrap();
    assert_eq!(owner.smoke_receive(end).1, NotificationOutcome::Cancelled);
    assert_eq!(owner.smoke_receive(end).1, NotificationOutcome::Scheduled);
    assert!(owner.smoke_snapshot().is_none());
    assert!(matches!(
        notifications.effects()[3].operation,
        NotificationOperation::Schedule {
            request_permission: false,
            clear_previous: false,
            ..
        }
    ));

    // Hide stopped the previous summon and allows later completions.
    owner
        .smoke_dispatch(FocusAction::StartPomodoro, end + 1)
        .unwrap();
    owner.smoke_receive(end + 1);
    let end = owner.focus().pomodoro().ends_at.unwrap();
    owner.tick_at(end).unwrap();
    owner.smoke_receive(end);
    assert_eq!(
        owner.smoke_snapshot().unwrap().summon.purpose,
        Purpose::BreakCompletion
    );
    send_intent(&owner, Intent::ToggleControls);
    owner.tick_at(end).unwrap();
    send_intent(&owner, Intent::StartFocus);
    owner.hide_pet().unwrap();
    owner.tick_at(end).unwrap();
    assert!(owner.smoke_snapshot().is_none());
    assert_eq!(owner.focus().pomodoro().status, TimerStatus::Idle);
    assert_eq!(notifications.effects().len(), 6);

    // If storage blocked the claim before submission, Hide should remove the
    // queued cancellation and let the already scheduled request stand.
    owner
        .smoke_dispatch(FocusAction::StartPomodoro, end + 1)
        .unwrap();
    owner.smoke_receive(end + 1);
    let snapshot = storage.join("focus-state.json");
    let original = storage.join("original-state.json");
    std::fs::rename(&snapshot, &original).unwrap();
    std::fs::create_dir(&snapshot).unwrap();
    let end = owner.focus().pomodoro().ends_at.unwrap();
    assert!(matches!(
        owner.tick_at(end),
        Err(CompanionError::Storage(_))
    ));
    std::fs::remove_dir(&snapshot).unwrap();
    std::fs::rename(&original, &snapshot).unwrap();
    owner.hide_pet().unwrap();
    owner.tick_at(end).unwrap();
    assert_eq!(notifications.effects().len(), 7);
    assert!(
        owner
            .focus()
            .pomodoro()
            .last_completion
            .as_ref()
            .unwrap()
            .notification_scheduled
    );
    assert!(owner.smoke_snapshot().is_none());

    owner.shutdown().unwrap();
    owner.hide_pet().unwrap();
    assert!(!owner.preview_visible());
    println!(
        "PASS shell Hide and truthful preview status, movement teardown, invalidated actions, and submitted and unsent notification handoffs"
    );
}

fn hide_restores_unsubmitted_alert(mtm: MainThreadMarker, now: u64) {
    for delay in [
        2_500,
        PET_FALLBACK_DELAY_MS - 1,
        PET_FALLBACK_DELAY_MS,
        PET_FALLBACK_DELAY_MS + 1,
    ] {
        let dir = tempfile::tempdir().unwrap();
        let storage = dir.path().join("settings");
        let camera = Rc::new(CameraScript::default());
        let preview = CALayer::layer();
        let notifications = Arc::new(NotificationScript::default());
        let make = |stamp| {
            make_coordinator(mtm, &storage, &camera, &preview, &notifications, stamp).unwrap()
        };
        let mut owner = make(now);
        owner.smoke_receive(now);

        let snapshot = storage.join("focus-state.json");
        let original = storage.join("original-state.json");
        std::fs::rename(&snapshot, &original).unwrap();
        std::fs::create_dir(&snapshot).unwrap();
        assert!(matches!(
            owner.smoke_dispatch(FocusAction::StartPomodoro, now),
            Err(CompanionError::Storage(_))
        ));
        let end = owner.focus().pomodoro().ends_at.unwrap();
        assert!(matches!(
            owner.tick_at(end),
            Err(CompanionError::Storage(_))
        ));
        assert!(matches!(
            owner.hide_pet_at(end + 1),
            Err(CompanionError::Storage(_))
        ));
        assert_eq!(notifications.effects().len(), 1);
        std::fs::remove_dir(&snapshot).unwrap();
        std::fs::rename(&original, &snapshot).unwrap();

        let deadline = end + PET_FALLBACK_DELAY_MS;
        let restored_at = end + delay;
        *notifications.deadline_clock.lock().unwrap() = Some(restored_at);
        let release = (delay == 2_500).then(|| notifications.hold_next(Hold::RecoverySchedule));
        owner.tick_at(restored_at).unwrap();
        assert!(owner.smoke_snapshot().is_none());
        assert_eq!(owner.focus().pomodoro().phase, PomodoroPhase::ShortBreak);
        let expected_attempts = if let Some(release) = release {
            // Reopen after the retry was durably queued and before its worker
            // has replied. Recovery must reuse the exact same request.
            wait_until(&mut owner, restored_at, |_| {
                notifications.effects().len() == 2
            });
            let request = notifications.effects()[1].operation.clone();
            drop(owner);
            let mut reopened = make(restored_at);
            assert_eq!(
                reopened.smoke_receive(restored_at).1,
                NotificationOutcome::Scheduled
            );
            assert_eq!(notifications.effects()[2].operation, request);
            release.send(()).unwrap();
            reopened.shutdown().unwrap();
            3
        } else {
            let expected = if restored_at < deadline {
                NotificationOutcome::Scheduled
            } else {
                NotificationOutcome::Skipped
            };
            assert_eq!(owner.smoke_receive(restored_at).1, expected);
            owner.shutdown().unwrap();
            drop(owner);
            2
        };
        assert!(matches!(
            &notifications.effects()[1].operation,
            NotificationOperation::Schedule {
                request, request_permission: false, clear_previous: false,
            } if request.deadline_ms == deadline
        ));
        let reopen_at = restored_at.max(deadline);
        let mut reopened = make(reopen_at);
        reopened.tick_at(reopen_at).unwrap();
        reopened.shutdown().unwrap();
        assert!(reopened.smoke_snapshot().is_none());
        assert_eq!(notifications.effects().len(), expected_attempts);
    }
    println!(
        "PASS Hide during failed writes keeps the original deadline ahead of the cutoff and stays silent at or after it"
    );
}

fn running_reply_order_during_expiry(mtm: MainThreadMarker, now: u64) {
    for reply_first in [true, false] {
        for submitted in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let storage = dir.path().join("settings");
            let camera = Rc::new(CameraScript::default());
            let preview = CALayer::layer();
            let notifications = Arc::new(NotificationScript::default());
            let make = |stamp| {
                make_coordinator(mtm, &storage, &camera, &preview, &notifications, stamp).unwrap()
            };
            let mut owner = make(now);
            owner.smoke_receive(now);
            let release = notifications.hold_next(Hold::ExplicitSchedule);
            owner
                .smoke_dispatch(FocusAction::StartPomodoro, now)
                .unwrap();
            wait_until(&mut owner, now, |_| notifications.effects().len() == 2);
            let due = owner.focus().pomodoro().ends_at.unwrap();
            let deadline = due + PET_FALLBACK_DELAY_MS;
            let late = due + PET_HANDOFF_WINDOW_MS + 1;

            *notifications.deadline_clock.lock().unwrap() =
                Some(if submitted { now } else { late });
            if !reply_first {
                owner.tick_at(late).unwrap();
            }
            release.send(()).unwrap();
            let expected = if submitted {
                NotificationOutcome::Scheduled
            } else {
                NotificationOutcome::Skipped
            };
            assert_eq!(owner.smoke_receive(late).1, expected);
            if reply_first {
                owner.tick_at(late).unwrap();
            }
            if !submitted {
                assert_eq!(owner.smoke_receive(late).1, NotificationOutcome::Scheduled);
                assert!(matches!(
                    &notifications.effects()[2].operation,
                    NotificationOperation::Schedule {
                        request, request_permission: false, clear_previous: false,
                    } if request.deadline_ms == deadline
                ));
            }

            assert_eq!(owner.focus().pomodoro().completed_focus_sessions, 1);
            assert_eq!(owner.focus().pomodoro().phase, PomodoroPhase::ShortBreak);
            assert!(owner.smoke_snapshot().is_none());
            let count = if submitted { 2 } else { 3 };
            assert_eq!(notifications.effects().len(), count);
            owner.shutdown().unwrap();
            drop(owner);

            let mut reopened = make(deadline);
            reopened.tick_at(deadline).unwrap();
            reopened.shutdown().unwrap();
            assert_eq!(notifications.effects().len(), count);
        }
    }
    println!(
        "PASS delayed worker replies and phase expiry preserve the same alert in either order"
    );
}

fn live_migration_and_rollback(mtm: MainThreadMarker, now: u64) {
    let dir = tempfile::tempdir().unwrap();
    let storage = dir.path().join("settings");
    let store = Store::open(&storage).unwrap();
    let camera = Rc::new(CameraScript::default());
    let preview = CALayer::layer();
    let notifications = Arc::new(NotificationScript::default());
    let make =
        |stamp| make_coordinator(mtm, &storage, &camera, &preview, &notifications, stamp).unwrap();
    let mut owner = make(now);
    owner.smoke_receive(now);

    // A local stopwatch edit exists only in the separate Focus snapshot.
    // The store may import the Stopwatch key, but the owner still keeps that edit.
    owner
        .smoke_dispatch(FocusAction::StartStopwatch, now)
        .unwrap();
    owner
        .smoke_dispatch(FocusAction::PauseStopwatch, now + 500)
        .unwrap();
    assert_eq!(owner.focus().stopwatch().accumulated_ms, 500);
    let display = CompanionDisplay {
        id: "macos:42".into(),
        fingerprint: "Synthetic|1440x900|1.000".into(),
        visible_frame: NSRect::new(NSPoint::new(48.0, 56.0), NSSize::new(1000.0, 700.0)),
    };
    owner.update_display(Some(display.clone()));
    owner.show_preview().unwrap();
    let default_frame = window(&owner).frame();
    let end = now + 120_000;
    let renderer = serde_json::to_vec(&json!({
        "schemaVersion": 1,
        "values": {
            SettingKey::Pomodoro.as_str(): {
                "schemaVersion": 2, "phase": "focus", "status": "running",
                "phaseDurationMs": 420_000, "remainingMs": 120_000,
                "completedFocusSessions": 0, "runId": "legacy-run", "endsAt": end,
                "notificationScheduled": true, "lastCompletion": null,
            },
            SettingKey::PomodoroSettings.as_str(): {
                "schemaVersion": 1, "focusMinutes": 7, "shortBreakMinutes": 2,
                "longBreakMinutes": 10, "longBreakEvery": 3,
            },
            SettingKey::Stopwatch.as_str(): {
                "schemaVersion": 1, "status": "paused", "accumulatedMs": 2_000,
                "runningSince": null, "sessionStartedAt": now - 10_000,
            },
            SettingKey::StopwatchHistory.as_str(): {
                "schemaVersion": 1,
                "entries": [{"id": "legacy-history", "startedAt": now - 20_000, "endedAt": now - 10_000, "durationMs": 10_000}],
            },
        },
    })).unwrap();
    let legacy = LegacyImport::decode(&renderer, LegacyNativeFiles {
        pet_position: Some(br#"{"schemaVersion":2,"displayId":"macos:42","displayFingerprint":"Synthetic|1440x900|1.000","xRatio":0.4,"yRatio":0.5}"#),
        ..LegacyNativeFiles::default()
    }).unwrap();
    assert_eq!(store.import_legacy(0, &legacy).unwrap().imported.len(), 5);

    owner.reload_settings().unwrap();
    let imported_frame = window(&owner).frame();
    let x = display.visible_frame.origin.x + (display.visible_frame.size.width - 116.0) * 0.4;
    let y = display.visible_frame.origin.y + (display.visible_frame.size.height - 88.0) * 0.5;
    assert!((imported_frame.origin.x - x).abs() < 1.0);
    assert!((imported_frame.origin.y - y).abs() < 1.0);
    assert_ne!(imported_frame, default_frame);
    assert!(owner.preview_visible());
    assert_eq!(owner.focus().pomodoro().ends_at, Some(end));
    assert_eq!(owner.focus().pomodoro_settings().focus_minutes, 7);
    assert_eq!(owner.focus().stopwatch().accumulated_ms, 500);
    assert_eq!(owner.focus().stopwatch_history()[0].id, "legacy-history");
    assert_eq!(
        owner.smoke_receive(now + 500).1,
        NotificationOutcome::Cancelled
    );
    assert_eq!(
        owner.smoke_receive(now + 500).1,
        NotificationOutcome::Scheduled
    );
    assert!(matches!(
        notifications.effects()[2].operation,
        NotificationOperation::Schedule {
            request_permission: false,
            ..
        }
    ));
    owner.shutdown().unwrap();
    drop(owner);

    let release = notifications.hold_next(Hold::RecoverySchedule);
    let mut owner = make(now + 1_000);
    wait_until(&mut owner, now + 1_000, |_| {
        notifications.effects().len() == 4
    });
    let stale_schedule = notifications.effects()[3].token;
    owner.update_display(Some(display.clone()));
    owner.show_preview().unwrap();
    assert_eq!(window(&owner).frame(), imported_frame);
    assert_eq!(owner.focus().pomodoro().ends_at, Some(end));
    assert_eq!(owner.focus().stopwatch().accumulated_ms, 500);
    assert_eq!(owner.focus().stopwatch_history().len(), 1);

    store.restore_migration_backup(1).unwrap();
    owner.reload_settings().unwrap();
    assert_eq!(window(&owner).frame(), default_frame);
    assert_eq!(owner.focus().pomodoro().status, TimerStatus::Idle);
    assert_eq!(owner.focus().pomodoro_settings().focus_minutes, 25);
    assert_eq!(owner.focus().stopwatch().accumulated_ms, 500);
    assert!(owner.focus().stopwatch_history().is_empty());
    assert_eq!(
        owner.smoke_receive(now + 1_000).1,
        NotificationOutcome::Cancelled
    );
    release.send(()).unwrap();
    assert_eq!(
        owner.smoke_receive(now + 1_000),
        (stale_schedule, NotificationOutcome::Scheduled)
    );
    assert!(!owner.focus().pomodoro().notification_scheduled);
    owner.shutdown().unwrap();
    drop(owner);

    // Mimic a snapshot from before the coordinator tracked which fields came
    // from the settings store, then commit import while the owner is closed.
    let snapshot = storage.join("focus-state.json");
    let mut untracked: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&snapshot).unwrap()).unwrap();
    untracked
        .as_object_mut()
        .unwrap()
        .remove("companionMigration");
    std::fs::write(&snapshot, serde_json::to_vec(&untracked).unwrap()).unwrap();
    store.import_legacy(2, &legacy).unwrap();
    let mut owner = make(now + 2_000);
    owner.smoke_receive(now + 2_000);
    owner.smoke_receive(now + 2_000);
    assert_eq!(owner.focus().pomodoro().ends_at, Some(end));
    owner.update_display(Some(display.clone()));
    owner.show_preview().unwrap();
    assert_eq!(window(&owner).frame(), imported_frame);
    owner.shutdown().unwrap();
    drop(owner);

    store.restore_migration_backup(3).unwrap();
    let mut owner = make(now + 3_000);
    assert_eq!(
        owner.smoke_receive(now + 3_000).1,
        NotificationOutcome::Cancelled
    );
    assert_eq!(owner.focus().pomodoro().status, TimerStatus::Idle);
    assert_eq!(owner.focus().stopwatch().accumulated_ms, 500);
    assert!(owner.focus().stopwatch_history().is_empty());
    owner.update_display(Some(display));
    owner.show_preview().unwrap();
    assert_eq!(window(&owner).frame(), default_frame);
    owner.shutdown().unwrap();
    println!(
        "PASS fresh app, live import, restart, live rollback, and upgrading an untracked snapshot with native timer edits preserved"
    );
}

fn wait_until(
    owner: &mut CompanionCoordinator,
    now: u64,
    check: impl Fn(&CompanionCoordinator) -> bool,
) {
    let stop = Instant::now() + Duration::from_secs(3);
    loop {
        owner.tick_at(now).unwrap();
        if check(owner) {
            break;
        }
        assert!(Instant::now() < stop, "notification result did not settle");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn window(owner: &CompanionCoordinator) -> &NSWindow {
    owner.smoke_panel().unwrap().smoke_window()
}

fn assert_passive(window: &NSWindow) {
    assert!(
        window
            .styleMask()
            .contains(NSWindowStyleMask::NonactivatingPanel)
    );
    assert!(window.isVisible());
    assert!(!window.isKeyWindow());
    assert!(!window.isMainWindow());
}

fn click(owner: &CompanionCoordinator, title: &str) {
    let content = window(owner).contentView().unwrap();
    let button =
        find_button(&content, title).unwrap_or_else(|| panic!("missing AppKit button {title:?}"));
    // SAFETY: This is a live AppKit control with its installed synthetic-smoke target.
    unsafe { button.performClick(None) };
}

fn find_button(root: &NSView, title: &str) -> Option<Retained<NSButton>> {
    if root.isHidden() {
        return None;
    }
    for child in root.subviews().iter() {
        if let Ok(button) = child.clone().downcast::<NSButton>()
            && button.title().to_string() == title
        {
            return Some(button);
        }
        if let Some(button) = find_button(&child, title) {
            return Some(button);
        }
    }
    None
}

fn send_intent(owner: &CompanionCoordinator, intent: Intent) {
    let summon = owner.smoke_snapshot().unwrap().token;
    owner
        .smoke_events()
        .borrow_mut()
        .push_back(PanelEvent::Intent(IntentRequest { summon, intent }));
}
