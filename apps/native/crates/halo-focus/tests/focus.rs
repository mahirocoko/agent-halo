use chrono::{FixedOffset, NaiveDate};
use halo_focus::*;
use serde_json::json;

const NOW: u64 = 1_770_000_000_000;
const MINUTE: u64 = 60_000;

fn only_notification(effects: Vec<FocusEffect>) -> NotificationEffect {
    match effects.as_slice() {
        [FocusEffect::Notification(effect)] => effect.clone(),
        other => panic!("expected one notification effect, got {other:?}"),
    }
}

fn only_summon(effects: Vec<FocusEffect>) -> PetSummon {
    match effects.as_slice() {
        [FocusEffect::ShowPet(summon)] => summon.clone(),
        other => panic!("expected one Pet summon, got {other:?}"),
    }
}

fn acknowledge(
    focus: &mut FocusController,
    effect: &NotificationEffect,
    outcome: NotificationOutcome,
    now: u64,
) -> Vec<FocusEffect> {
    focus.dispatch(
        FocusAction::NotificationFinished {
            token: effect.token,
            outcome,
        },
        now,
    )
}

fn settings(focus: &mut FocusController, now: u64) {
    focus.dispatch(
        FocusAction::SetPomodoroSettings(PomodoroSettings {
            focus_minutes: 1,
            short_break_minutes: 2,
            long_break_minutes: 3,
            long_break_every: 2,
        }),
        now,
    );
}

#[test]
fn pomodoro_cycle_advances_once_per_deadline_and_never_auto_starts() {
    let mut focus = FocusController::default();
    settings(&mut focus, NOW);
    let mut now = NOW;
    for (completed, next, elapsed) in [
        (PomodoroPhase::Focus, PomodoroPhase::ShortBreak, MINUTE),
        (PomodoroPhase::ShortBreak, PomodoroPhase::Focus, MINUTE * 2),
        (PomodoroPhase::Focus, PomodoroPhase::LongBreak, MINUTE),
        (PomodoroPhase::LongBreak, PomodoroPhase::Focus, MINUTE * 3),
    ] {
        assert_eq!(focus.pomodoro().phase, completed);
        focus.dispatch(FocusAction::StartPomodoro, now);
        assert_eq!(focus.pomodoro().ends_at, Some(now + elapsed));
        assert!(
            focus
                .dispatch(FocusAction::Tick, now + elapsed - 1)
                .is_empty()
        );
        now += elapsed + 45_000;
        assert!(focus.dispatch(FocusAction::Tick, now).is_empty());
        let timer = focus.pomodoro();
        let completion = timer.last_completion.as_ref().unwrap().clone();
        assert_eq!((timer.phase, timer.status), (next, TimerStatus::Idle));
        assert_eq!(completion.completed_at, now - 45_000);
        assert_eq!(completion.observed_at, now);
        assert!(timer.completion_visible_at(now + COMPLETION_SIGNAL_MS));
        assert!(!timer.completion_visible_at(now + COMPLETION_SIGNAL_MS + 1));
        if next == PomodoroPhase::LongBreak {
            assert_eq!(timer.cycle_position(focus.pomodoro_settings()), 2);
        }
        assert!(focus.dispatch(FocusAction::Tick, now + 10).is_empty());
        assert_eq!(focus.pomodoro().last_completion, Some(completion));
    }
    assert_eq!(focus.pomodoro().completed_focus_sessions, 2);
    println!(
        "Recovered four natural phases, counted two Focus sessions, and observed no auto-start"
    );
}

#[test]
fn duration_snapshots_survive_settings_edits_and_pause_and_reset_preserves_preferences() {
    let mut focus = FocusController::default();
    settings(&mut focus, NOW);
    let start = only_notification(focus.dispatch(FocusAction::StartPomodoro, NOW));
    let run_id = focus.pomodoro().run_id.clone();
    let updated = PomodoroSettings {
        focus_minutes: 3,
        ..focus.pomodoro_settings()
    };
    let refresh =
        only_notification(focus.dispatch(FocusAction::SetPomodoroSettings(updated), NOW + 1_500));
    assert!(matches!(
        refresh.operation,
        NotificationOperation::Schedule {
            request_permission: true,
            clear_previous: true,
            ..
        }
    ));
    assert_eq!(focus.pomodoro().phase_duration_ms, MINUTE);
    let pause = only_notification(focus.dispatch(FocusAction::PausePomodoro, NOW + 2_500));
    assert_eq!(focus.pomodoro().remaining_ms, MINUTE - 2_500);
    assert_eq!(
        pause.operation,
        NotificationOperation::Cancel {
            handoff_deadline_ms: None
        }
    );
    assert!(
        acknowledge(
            &mut focus,
            &start,
            NotificationOutcome::Scheduled,
            NOW + 3_000
        )
        .is_empty()
    );
    assert!(!focus.pomodoro().notification_scheduled);

    let resumed = only_notification(focus.dispatch(FocusAction::StartPomodoro, NOW + MINUTE));
    assert!(resumed.token > pause.token);
    assert_eq!(focus.pomodoro().run_id, run_id);
    assert_eq!(focus.pomodoro().ends_at, Some(NOW + 2 * MINUTE - 2_500));
    focus.dispatch(FocusAction::RestartPhase, NOW + MINUTE + 1);
    assert_eq!(focus.pomodoro().phase_duration_ms, 3 * MINUTE);
    assert_eq!(focus.pomodoro().status, TimerStatus::Idle);
    focus.dispatch(FocusAction::SkipPhase, NOW + MINUTE + 1);
    assert_eq!(focus.pomodoro().phase, PomodoroPhase::ShortBreak);
    assert_eq!(focus.pomodoro().completed_focus_sessions, 0);
    focus.dispatch(FocusAction::ResetPomodoro, NOW + MINUTE + 1);
    assert_eq!(focus.pomodoro_settings(), updated);
    assert_eq!(focus.pomodoro().phase, PomodoroPhase::Focus);
    assert!(focus.pomodoro().last_completion.is_none());
}

#[test]
fn timer_and_stopwatch_restore_together_then_finish_and_clear_independently() {
    let mut focus = FocusController::default();
    settings(&mut focus, NOW);
    focus.dispatch(FocusAction::StartPomodoro, NOW);
    assert!(focus.dispatch(FocusAction::StartStopwatch, NOW).is_empty());
    focus.dispatch(FocusAction::PauseStopwatch, NOW + MINUTE / 2);
    focus.dispatch(FocusAction::StartStopwatch, NOW + MINUTE * 2);
    let snapshot = focus.to_snapshot_json();
    let wake = NOW + MINUTE * 3;
    let mut restored = FocusController::from_snapshot_json(&snapshot, wake).unwrap();
    assert!(restored.recover(wake).is_empty());
    assert!(restored.recover(wake + 1).is_empty());
    assert_eq!(restored.pomodoro().completed_focus_sessions, 1);
    assert_eq!(restored.stopwatch().elapsed_at(wake), MINUTE + MINUTE / 2);

    assert!(
        restored
            .dispatch(FocusAction::FinishStopwatch, wake)
            .is_empty()
    );
    let entry = &restored.stopwatch_history()[0];
    assert_eq!(
        (entry.started_at, entry.ended_at, entry.duration_ms),
        (NOW, wake, 90_000)
    );
    restored.dispatch(FocusAction::FinishStopwatch, wake + 1);
    assert_eq!(restored.stopwatch_history().len(), 1);
    restored.dispatch(FocusAction::StartStopwatch, wake + 2);
    restored.dispatch(FocusAction::ClearStopwatchHistory, wake + 3);
    assert!(restored.stopwatch_history().is_empty());
    assert_eq!(restored.stopwatch().status, TimerStatus::Running);
    assert_eq!(restored.pomodoro().phase, PomodoroPhase::ShortBreak);
    restored.dispatch(FocusAction::DiscardStopwatch, wake + 4);
    assert_eq!(restored.stopwatch().status, TimerStatus::Idle);
    assert!(restored.stopwatch_history().is_empty());
    println!(
        "Restart reconciled Pomodoro once and saved Stopwatch history with 90000 ms active time"
    );
}

#[test]
fn legacy_versions_import_independently_and_export_under_the_exact_keys() {
    let legacy = LegacyStorage::from([
        (POMODORO_SETTINGS_STORAGE_KEY.to_string(), json!({
            "schemaVersion": 1, "focusMinutes": 2.5, "shortBreakMinutes": 999, "longBreakMinutes": 0, "longBreakEvery": -5
        }).to_string()),
        (POMODORO_STORAGE_KEY.to_string(), json!({
            "schemaVersion": 1, "phase": "long-break", "status": "paused", "remainingMs": 1234,
            "completedFocusSessions": 2, "runId": "old-break"
        }).to_string()),
        (STOPWATCH_STORAGE_KEY.to_string(), "{broken".to_string()),
        (STOPWATCH_HISTORY_STORAGE_KEY.to_string(), json!({
            "schemaVersion": 1, "entries": [{ "id": "old", "startedAt": NOW-300, "endedAt": NOW-200, "durationMs": 55.7 }]
        }).to_string()),
        (COMPLETION_PET_ENABLED_STORAGE_KEY.to_string(), "false".to_string()),
        (MOVEMENT_BREAK_ENABLED_STORAGE_KEY.to_string(), "true".to_string()),
        ("unrelated".to_string(), "1234".to_string()),
    ]);
    let focus = FocusController::from_legacy(&legacy, NOW);
    assert_eq!(
        focus.pomodoro_settings(),
        PomodoroSettings {
            focus_minutes: 3,
            short_break_minutes: 60,
            long_break_minutes: 1,
            long_break_every: 2,
        }
    );
    assert_eq!(focus.pomodoro().phase, PomodoroPhase::LongBreak);
    assert_eq!(focus.pomodoro().phase_duration_ms, MINUTE);
    assert_eq!(focus.pomodoro().remaining_ms, 1_234);
    assert_eq!(focus.stopwatch_history()[0].duration_ms, 56);
    assert_eq!(focus.stopwatch().status, TimerStatus::Idle);
    assert_eq!(
        focus.completion_pet_preferences(),
        CompletionPetPreferences {
            enabled: false,
            offer_movement: true
        }
    );
    let export = focus.to_legacy();
    assert_eq!(export.len(), 6);
    assert_eq!(export[COMPLETION_PET_ENABLED_STORAGE_KEY], "false");
    assert!(export[POMODORO_STORAGE_KEY].contains("\"schemaVersion\":2"));
    let round_trip = FocusController::from_legacy(&export, NOW);
    assert_eq!(round_trip.pomodoro(), focus.pomodoro());
    assert_eq!(round_trip.stopwatch_history(), focus.stopwatch_history());
    assert!(matches!(
        FocusController::from_snapshot_json(r#"{"schemaVersion":9,"storage":{}}"#, NOW),
        Err(SnapshotError::UnsupportedVersion(9))
    ));
}

#[test]
fn legacy_recovery_accepts_valid_running_anchors_and_rejects_implausible_ones() {
    let mut legacy = LegacyStorage::from([
        (POMODORO_STORAGE_KEY.to_string(), json!({
            "schemaVersion": 2, "phase": "short-break", "status": "running", "phaseDurationMs": MINUTE,
            "remainingMs": MINUTE, "runId": "bad", "endsAt": NOW+999*MINUTE, "notificationScheduled": true,
            "lastCompletion": {
                "id": "future", "completedAt": NOW, "observedAt": NOW+999*MINUTE,
                "completedPhase": "focus", "nextPhase": "short-break", "notificationScheduled": true
            }
        }).to_string()),
        (STOPWATCH_STORAGE_KEY.to_string(), json!({
            "schemaVersion": 1, "status": "running", "sessionStartedAt": NOW-300,
            "runningSince": NOW+1, "accumulatedMs": 500
        }).to_string()),
    ]);
    let invalid = FocusController::from_legacy(&legacy, NOW);
    assert_eq!(invalid.pomodoro().status, TimerStatus::Idle);
    assert!(invalid.pomodoro().last_completion.is_none());
    assert_eq!(invalid.stopwatch().status, TimerStatus::Paused);
    assert_eq!(invalid.stopwatch().elapsed_at(NOW), 500);

    legacy.insert(POMODORO_STORAGE_KEY.to_string(), json!({
        "schemaVersion": 2, "phase": "focus", "status": "running", "phaseDurationMs": MINUTE,
        "remainingMs": MINUTE, "runId": "sleep", "endsAt": NOW - 1, "notificationScheduled": true
    }).to_string());
    let mut overdue = FocusController::from_legacy(&legacy, NOW);
    assert_eq!(
        overdue.pomodoro().last_completion.as_ref().unwrap().id,
        "sleep"
    );
    assert!(overdue.recover(NOW).is_empty());
    assert!(overdue.dispatch(FocusAction::Tick, NOW + 1).is_empty());
    assert_eq!(overdue.pomodoro().completed_focus_sessions, 1);
}

#[test]
fn history_rejects_malformed_rows_orders_deduplicates_bounds_and_groups_by_local_finish_date() {
    let epoch = 1_704_066_000_000_u64;
    let mut entries: Vec<_> = (0..502)
        .map(|index| {
            json!({ "id": format!("id-{index}"), "startedAt": epoch-1000, "endedAt": epoch+index, "durationMs": 10 })
        })
        .collect();
    entries.push(
        json!({ "id": "id-501", "startedAt": epoch, "endedAt": epoch+1_000, "durationMs": 25 }),
    );
    entries.push(
        json!({ "id": "bad-time", "startedAt": epoch, "endedAt": epoch-1, "durationMs": 99 }),
    );
    entries.push(
        json!({ "id": "bad-future", "startedAt": epoch, "endedAt": NOW+600_000, "durationMs": 99 }),
    );
    let legacy = LegacyStorage::from([(
        STOPWATCH_HISTORY_STORAGE_KEY.to_string(),
        json!({
            "schemaVersion": 1, "entries": entries,
        })
        .to_string(),
    )]);
    let focus = FocusController::from_legacy(&legacy, NOW);
    let history = focus.stopwatch_history();
    assert_eq!(history.len(), 500);
    assert_eq!(history[0].id, "id-501");
    assert_eq!(history[0].duration_ms, 25);
    assert_eq!(history[499].id, "id-2");

    let boundary = [
        StopwatchHistoryEntry {
            id: "new".into(),
            started_at: 3_599_000,
            ended_at: 3_601_000,
            duration_ms: 2_000,
        },
        StopwatchHistoryEntry {
            id: "prev".into(),
            started_at: 3_598_000,
            ended_at: 3_599_999,
            duration_ms: 1_500,
        },
    ];
    let days = group_stopwatch_history_in(&boundary, &FixedOffset::west_opt(3_600).unwrap());
    assert_eq!(days.len(), 2);
    assert_eq!(days[0].date, NaiveDate::from_ymd_opt(1970, 1, 1));
    assert_eq!(days[1].date, NaiveDate::from_ymd_opt(1969, 12, 31));
    assert_eq!((days[0].total_ms, days[1].total_ms), (2_000, 1_500));
}

#[test]
fn native_snapshot_preserves_a_stopwatch_active_interval_beyond_the_legacy_cap() {
    let later = NOW + 400 * 24 * 60 * MINUTE;
    let mut focus = FocusController::default();
    focus.dispatch(FocusAction::StartStopwatch, NOW);
    focus.dispatch(FocusAction::PauseStopwatch, later);
    let restored = FocusController::from_snapshot_json(&focus.to_snapshot_json(), later).unwrap();
    assert_eq!(restored.stopwatch().elapsed_at(later + 1), later - NOW);
    assert_eq!(restored.stopwatch().elapsed_at(later - 10), later - NOW);
    assert_eq!(restored.stopwatch().compact_elapsed_at(later), "9600h");
}

#[derive(Default)]
struct FakeNotifications {
    pending: Option<NotificationRequest>,
    delivered: Vec<NotificationRequest>,
}

impl FakeNotifications {
    fn execute(&mut self, effect: &NotificationEffect, now: u64) -> NotificationOutcome {
        match &effect.operation {
            NotificationOperation::Schedule { request, .. }
                if effect.may_submit_at(now) && now < request.deadline_ms =>
            {
                self.pending = Some(request.clone());
                NotificationOutcome::Scheduled
            }
            NotificationOperation::Cancel {
                handoff_deadline_ms,
            } if handoff_deadline_ms.is_none_or(|deadline| now < deadline) => {
                self.pending = None;
                NotificationOutcome::Cancelled
            }
            _ => NotificationOutcome::Skipped,
        }
    }

    fn pass_time(&mut self, now: u64) {
        if self
            .pending
            .as_ref()
            .is_some_and(|request| request.deadline_ms <= now)
        {
            self.delivered.push(self.pending.take().unwrap());
        }
    }
}

fn start_with_notification(
    focus: &mut FocusController,
    os: &mut FakeNotifications,
    now: u64,
) -> u64 {
    let start = only_notification(focus.dispatch(FocusAction::StartPomodoro, now));
    assert!(matches!(
        start.operation,
        NotificationOperation::Schedule {
            request_permission: true,
            clear_previous: true,
            ..
        }
    ));
    assert!(acknowledge(focus, &start, os.execute(&start, now), now).is_empty());
    focus.pomodoro().ends_at.unwrap()
}

#[test]
fn natural_focus_and_break_use_one_guarded_pet_handoff_each() {
    let mut focus = FocusController::default();
    let mut os = FakeNotifications::default();
    settings(&mut focus, NOW);
    focus.dispatch(
        FocusAction::SetCompletionPetPreferences(CompletionPetPreferences {
            enabled: true,
            offer_movement: true,
        }),
        NOW,
    );
    let mut deadline = start_with_notification(&mut focus, &mut os, NOW);

    for (purpose, next_phase, pet_action) in [
        (
            CompletionPetPurpose::FocusCompletion,
            PomodoroPhase::ShortBreak,
            PetAction::MovementComplete,
        ),
        (
            CompletionPetPurpose::BreakCompletion,
            PomodoroPhase::Focus,
            PetAction::StartFocus,
        ),
    ] {
        assert_eq!(
            os.pending.as_ref().unwrap().deadline_ms,
            deadline + PET_FALLBACK_DELAY_MS
        );
        let claim = only_notification(focus.dispatch(FocusAction::Tick, deadline));
        assert_eq!(
            claim.operation,
            NotificationOperation::Cancel {
                handoff_deadline_ms: Some(deadline + PET_HANDOFF_WINDOW_MS),
            }
        );
        assert!(focus.dispatch(FocusAction::Tick, deadline + 100).is_empty());
        let summon = only_summon(acknowledge(
            &mut focus,
            &claim,
            os.execute(&claim, deadline + 200),
            deadline + 200,
        ));
        assert_eq!(summon.purpose, purpose);
        assert_eq!(summon.next_phase, next_phase);
        assert_eq!(
            summon.offer_movement,
            purpose == CompletionPetPurpose::FocusCompletion
        );
        assert!(focus.may_show_pet(&summon, deadline + 250));
        assert!(
            acknowledge(
                &mut focus,
                &claim,
                NotificationOutcome::Cancelled,
                deadline + 300
            )
            .is_empty()
        );
        assert!(
            focus
                .dispatch(
                    FocusAction::PetShown {
                        summon: summon.clone(),
                        shown: true
                    },
                    deadline + 400
                )
                .is_empty()
        );
        assert!(
            focus
                .dispatch(
                    FocusAction::PetShown {
                        summon: summon.clone(),
                        shown: true
                    },
                    deadline + 500
                )
                .is_empty()
        );
        os.pass_time(deadline + PET_FALLBACK_DELAY_MS);
        assert!(os.delivered.is_empty());

        let stale_action = FocusAction::PetAction {
            token: summon.token,
            completion_id: "stale".into(),
            next_phase: Some(next_phase),
            action: pet_action,
        };
        assert!(focus.dispatch(stale_action, deadline + 6_000).is_empty());
        let command = FocusAction::PetAction {
            token: summon.token,
            completion_id: summon.completion_id.clone(),
            next_phase: Some(next_phase),
            action: pet_action,
        };
        let hand_back = focus.dispatch(command.clone(), deadline + 6_000);
        let [
            FocusEffect::HidePet(hidden),
            FocusEffect::Notification(start_next),
        ] = hand_back.as_slice()
        else {
            panic!("expected Hide and start notification, got {hand_back:?}");
        };
        assert_eq!(hidden, &summon);
        let result = os.execute(start_next, deadline + 6_000);
        acknowledge(&mut focus, start_next, result, deadline + 6_000);
        assert!(focus.dispatch(command, deadline + 6_001).is_empty());
        assert_eq!(focus.pomodoro().status, TimerStatus::Running);
        deadline = focus.pomodoro().ends_at.unwrap();
    }
    println!(
        "Claimed two delayed alerts and delivered one Pet per natural completion, with zero fallback deliveries"
    );
}

#[test]
fn failed_pet_reinstates_one_alert_and_cannot_be_resurrected() {
    let mut focus = FocusController::default();
    let mut os = FakeNotifications::default();
    settings(&mut focus, NOW);
    let deadline = start_with_notification(&mut focus, &mut os, NOW);
    let claim = only_notification(focus.dispatch(FocusAction::Tick, deadline));
    let summon = only_summon(acknowledge(
        &mut focus,
        &claim,
        os.execute(&claim, deadline),
        deadline,
    ));
    let late = deadline + PET_HANDOFF_WINDOW_MS;
    assert!(focus.begin_pet_presentation(&summon, late - 1));
    assert!(!focus.may_show_pet(&summon, late));

    let output = focus.dispatch(
        FocusAction::PetShown {
            summon: summon.clone(),
            shown: false,
        },
        late,
    );
    let [
        FocusEffect::HidePet(hidden),
        FocusEffect::Notification(fallback),
    ] = output.as_slice()
    else {
        panic!("expected late Hide and one restored notification, got {output:?}");
    };
    assert_eq!(hidden, &summon);
    match &fallback.operation {
        NotificationOperation::Schedule {
            request,
            request_permission,
            clear_previous,
        } => {
            assert_eq!(request.deadline_ms, late + 2_000);
            assert!(!request_permission);
            assert!(!clear_previous);
        }
        other => panic!("unexpected effect {other:?}"),
    }
    acknowledge(&mut focus, fallback, os.execute(fallback, late), late);
    assert!(
        focus
            .dispatch(
                FocusAction::PetShown {
                    summon: summon.clone(),
                    shown: false
                },
                late + 1
            )
            .is_empty()
    );
    assert_eq!(
        focus
            .dispatch(
                FocusAction::PetShown {
                    summon,
                    shown: true
                },
                late + 2
            )
            .len(),
        1,
    );
    os.pass_time(late + 2_000);
    os.pass_time(late + 2_001);
    assert_eq!(os.delivered.len(), 1);
    let mut restored =
        FocusController::from_snapshot_json(&focus.to_snapshot_json(), late + 2_001).unwrap();
    assert!(restored.recover(late + 2_001).is_empty());
}

#[test]
fn manual_pet_and_late_wake_preserve_the_original_delayed_alert() {
    for pinned in [true, false] {
        let mut focus = FocusController::default();
        let mut os = FakeNotifications::default();
        settings(&mut focus, NOW);
        let deadline = start_with_notification(&mut focus, &mut os, NOW);
        focus.dispatch(FocusAction::SetManualCompanionVisible(pinned), NOW + 1);
        let wake = if pinned {
            deadline
        } else {
            deadline + PET_FALLBACK_DELAY_MS + 1
        };
        os.pass_time(wake);
        assert!(focus.dispatch(FocusAction::Tick, wake).is_empty());
        assert_eq!(
            focus
                .pomodoro()
                .last_completion
                .as_ref()
                .unwrap()
                .observed_at,
            wake
        );
        os.pass_time(wake.saturating_add(PET_FALLBACK_DELAY_MS));
        assert_eq!(os.delivered.len(), 1);
    }
}

#[test]
fn disabled_pet_uses_exact_deadline_and_denied_permission_leaves_timer_working() {
    let mut focus = FocusController::default();
    let mut os = FakeNotifications::default();
    settings(&mut focus, NOW);
    focus.dispatch(
        FocusAction::SetCompletionPetPreferences(CompletionPetPreferences {
            enabled: false,
            offer_movement: false,
        }),
        NOW,
    );
    let deadline = start_with_notification(&mut focus, &mut os, NOW);
    assert_eq!(os.pending.as_ref().unwrap().deadline_ms, deadline);
    os.pass_time(deadline);
    let pause = only_notification(focus.dispatch(FocusAction::PausePomodoro, deadline));
    assert_eq!(
        pause.operation,
        NotificationOperation::Cancel {
            handoff_deadline_ms: None
        }
    );
    acknowledge(&mut focus, &pause, os.execute(&pause, deadline), deadline);
    assert_eq!(focus.pomodoro().status, TimerStatus::Idle);
    assert_eq!(focus.pomodoro().completed_focus_sessions, 1);
    assert_eq!(os.delivered.len(), 1);
    let next = only_notification(focus.dispatch(FocusAction::StartPomodoro, deadline + 2));
    acknowledge(
        &mut focus,
        &next,
        NotificationOutcome::Failed("permission denied".into()),
        deadline + 3,
    );
    assert_eq!(focus.notification_error(), Some("permission denied"));
    assert_eq!(focus.pomodoro().status, TimerStatus::Running);
    assert_eq!(focus.pomodoro().remaining_at(deadline + MINUTE), MINUTE + 2,);
}

#[test]
fn delayed_fallback_survives_completed_and_running_snapshots_on_restart() {
    let mut focus = FocusController::default();
    let mut os = FakeNotifications::default();
    settings(&mut focus, NOW);
    let deadline = start_with_notification(&mut focus, &mut os, NOW);
    let snapshot = focus.to_snapshot_json();

    let mut live = FocusController::from_snapshot_json(&snapshot, NOW + 500).unwrap();
    let recovered = only_notification(live.recover(NOW + 500));
    assert!(matches!(
        recovered.operation,
        NotificationOperation::Schedule {
            request_permission: false,
            clear_previous: false,
            ..
        }
    ));
    assert!(live.recover(NOW + 501).is_empty());
    acknowledge(
        &mut live,
        &recovered,
        os.execute(&recovered, NOW + 500),
        NOW + 500,
    );

    let mut overdue = FocusController::from_snapshot_json(&snapshot, deadline + 10).unwrap();
    assert_eq!(
        overdue
            .pomodoro()
            .last_completion
            .as_ref()
            .unwrap()
            .observed_at,
        deadline + 10
    );
    assert!(overdue.recover(deadline + 10).is_empty());
    let mut completed =
        FocusController::from_snapshot_json(&overdue.to_snapshot_json(), deadline + 150).unwrap();
    assert!(completed.recover(deadline + 150).is_empty());
    assert!(
        completed
            .dispatch(FocusAction::Tick, deadline + 200)
            .is_empty()
    );
    os.pass_time(deadline + PET_FALLBACK_DELAY_MS);
    assert_eq!(os.delivered.len(), 1);
    assert_eq!(completed.pomodoro().completed_focus_sessions, 1);
}

#[test]
fn rejected_claim_keeps_fallback_and_disabling_pet_during_claim_restores_after_success() {
    for cancel_works in [false, true] {
        let mut focus = FocusController::default();
        let mut os = FakeNotifications::default();
        settings(&mut focus, NOW);
        let deadline = start_with_notification(&mut focus, &mut os, NOW);
        let claim = only_notification(focus.dispatch(FocusAction::Tick, deadline));
        let off = FocusAction::SetCompletionPetPreferences(CompletionPetPreferences {
            enabled: false,
            offer_movement: false,
        });
        assert!(focus.dispatch(off, deadline + 1).is_empty());
        let actual_outcome = if cancel_works {
            os.execute(&claim, deadline + 2)
        } else {
            NotificationOutcome::Failed("cancel failed".into())
        };
        let reply = acknowledge(&mut focus, &claim, actual_outcome, deadline + 2);
        if cancel_works {
            let restore = only_notification(reply);
            acknowledge(
                &mut focus,
                &restore,
                os.execute(&restore, deadline + 10),
                deadline + 10,
            );
        } else {
            assert!(reply.is_empty());
            assert_eq!(focus.notification_error(), Some("cancel failed"));
        }
        assert!(
            focus
                .dispatch(FocusAction::Tick, deadline + 6_000)
                .is_empty()
        );
        os.pass_time(deadline + 6_000);
        assert_eq!(os.delivered.len(), 1);
    }
}

#[test]
fn pet_can_complete_when_native_scheduling_was_denied() {
    let mut focus = FocusController::default();
    settings(&mut focus, NOW);
    let start = only_notification(focus.dispatch(FocusAction::StartPomodoro, NOW));
    acknowledge(
        &mut focus,
        &start,
        NotificationOutcome::Failed("denied".into()),
        NOW,
    );
    let deadline = NOW + MINUTE;
    let summon = only_summon(focus.dispatch(FocusAction::Tick, deadline));
    assert!(focus.may_show_pet(&summon, deadline));
    let dismissal = focus.dispatch(
        FocusAction::PetShown {
            summon: summon.clone(),
            shown: false,
        },
        deadline + 5,
    );
    assert_eq!(dismissal, vec![FocusEffect::HidePet(summon)]);
    assert!(focus.dispatch(FocusAction::Tick, deadline + 6).is_empty());
}

#[test]
fn moving_from_exact_to_delayed_does_not_summon_pet_if_exact_alert_might_have_fired() {
    let mut focus = FocusController::default();
    let mut os = FakeNotifications::default();
    settings(&mut focus, NOW);
    focus.dispatch(
        FocusAction::SetCompletionPetPreferences(CompletionPetPreferences {
            enabled: false,
            offer_movement: false,
        }),
        NOW,
    );
    let deadline = start_with_notification(&mut focus, &mut os, NOW);
    let update = only_notification(focus.dispatch(
        FocusAction::SetCompletionPetPreferences(CompletionPetPreferences::default()),
        deadline - 1,
    ));
    assert!(matches!(
        update.operation,
        NotificationOperation::Schedule {
            request_permission: false,
            clear_previous: false,
            ..
        }
    ));
    os.pass_time(deadline);
    assert!(focus.dispatch(FocusAction::Tick, deadline).is_empty());
    assert_eq!(os.delivered.len(), 1);
}

#[test]
fn crash_during_fallback_claim_reinstates_only_a_still_future_alert() {
    let mut focus = FocusController::default();
    let mut os = FakeNotifications::default();
    settings(&mut focus, NOW);
    let deadline = start_with_notification(&mut focus, &mut os, NOW);
    let claim = only_notification(focus.dispatch(FocusAction::Tick, deadline));
    let snapshot_before_claim = focus.to_snapshot_json();
    assert_eq!(
        os.execute(&claim, deadline + 1),
        NotificationOutcome::Cancelled
    );
    assert!(os.pending.is_none());

    let mut restored =
        FocusController::from_snapshot_json(&snapshot_before_claim, deadline + 2).unwrap();
    let repaired = only_notification(restored.recover(deadline + 2));
    let NotificationOperation::Schedule {
        request,
        request_permission: false,
        clear_previous: false,
    } = &repaired.operation
    else {
        panic!("expected recovery schedule, got {repaired:?}")
    };
    assert_eq!(request.deadline_ms, deadline + PET_FALLBACK_DELAY_MS);
    acknowledge(
        &mut restored,
        &repaired,
        os.execute(&repaired, deadline + 3),
        deadline + 3,
    );
    assert!(
        restored
            .dispatch(FocusAction::Tick, deadline + 4)
            .is_empty()
    );
    assert!(restored.recover(deadline + 5).is_empty());

    let after_fallback = deadline + PET_FALLBACK_DELAY_MS;
    os.pass_time(after_fallback);
    assert_eq!(os.delivered.len(), 1);
    let mut late =
        FocusController::from_snapshot_json(&snapshot_before_claim, after_fallback).unwrap();
    assert!(late.recover(after_fallback).is_empty());
    assert_eq!(late.pomodoro().completed_focus_sessions, 1);
}

#[test]
fn a_duplicate_dispatch_reply_cannot_erase_the_result_of_the_original_native_operation() {
    let mut focus = FocusController::default();
    let mut os = FakeNotifications::default();
    settings(&mut focus, NOW);
    let initial = only_notification(focus.dispatch(FocusAction::StartPomodoro, NOW));
    assert!(
        acknowledge(
            &mut focus,
            &initial,
            NotificationOutcome::AlreadySubmitted,
            NOW + 1
        )
        .is_empty()
    );
    acknowledge(&mut focus, &initial, os.execute(&initial, NOW + 2), NOW + 2);
    assert!(focus.pomodoro().notification_scheduled);
    let due = NOW + MINUTE;
    let claim = only_notification(focus.dispatch(FocusAction::Tick, due));
    assert!(
        acknowledge(
            &mut focus,
            &claim,
            NotificationOutcome::AlreadySubmitted,
            due
        )
        .is_empty()
    );
    let summon = only_summon(acknowledge(
        &mut focus,
        &claim,
        os.execute(&claim, due + 1),
        due + 1,
    ));
    assert!(focus.may_show_pet(&summon, due + 2));
    assert!(os.pending.is_none());
}

#[test]
fn turning_off_completion_pet_during_show_restores_fallback_but_after_visible_only_hides() {
    for visible in [false, true] {
        let mut focus = FocusController::default();
        let mut os = FakeNotifications::default();
        settings(&mut focus, NOW);
        let deadline = start_with_notification(&mut focus, &mut os, NOW);
        let claim = only_notification(focus.dispatch(FocusAction::Tick, deadline));
        let summon = only_summon(acknowledge(
            &mut focus,
            &claim,
            os.execute(&claim, deadline),
            deadline,
        ));
        if visible {
            let show = FocusAction::PetShown {
                summon: summon.clone(),
                shown: true,
            };
            assert!(focus.dispatch(show, deadline + 100).is_empty());
        }

        let off = FocusAction::SetCompletionPetPreferences(CompletionPetPreferences {
            enabled: false,
            offer_movement: false,
        });
        let effects = focus.dispatch(off, deadline + 500);
        assert!(!focus.may_show_pet(&summon, deadline + 501));
        assert_eq!(effects[0], FocusEffect::HidePet(summon.clone()));
        if visible {
            assert_eq!(effects.len(), 1);
        } else {
            let fallback = only_notification(effects[1..].to_vec());
            acknowledge(
                &mut focus,
                &fallback,
                os.execute(&fallback, deadline + 600),
                deadline + 600,
            );
            assert_eq!(
                focus.dispatch(
                    FocusAction::PetShown {
                        summon: summon.clone(),
                        shown: true
                    },
                    deadline + 601
                ),
                vec![FocusEffect::HidePet(summon)],
            );
        }
        os.pass_time(deadline + PET_FALLBACK_DELAY_MS);
        assert_eq!(os.delivered.len(), usize::from(!visible));
    }
}

#[test]
fn superseded_unacknowledged_exact_alert_prevents_pet_and_late_delayed_replacement() {
    for restart_before_completion in [false, true] {
        let mut focus = FocusController::default();
        let mut os = FakeNotifications::default();
        settings(&mut focus, NOW);
        focus.dispatch(
            FocusAction::SetCompletionPetPreferences(CompletionPetPreferences {
                enabled: false,
                offer_movement: false,
            }),
            NOW,
        );
        let exact = only_notification(focus.dispatch(FocusAction::StartPomodoro, NOW));
        let accepted = os.execute(&exact, NOW + 1);
        assert_eq!(accepted, NotificationOutcome::Scheduled);
        let deadline = focus.pomodoro().ends_at.unwrap();
        let mut replacement = only_notification(focus.dispatch(
            FocusAction::SetCompletionPetPreferences(CompletionPetPreferences::default()),
            deadline - 10,
        ));
        if restart_before_completion {
            focus = FocusController::from_snapshot_json(&focus.to_snapshot_json(), deadline - 5)
                .unwrap();
            replacement = only_notification(focus.recover(deadline - 5));
        }
        assert!(acknowledge(&mut focus, &exact, accepted, deadline - 2).is_empty());

        os.pass_time(deadline);
        assert_eq!(os.delivered.len(), 1);
        let missed = os.execute(&replacement, deadline + 1);
        assert_eq!(missed, NotificationOutcome::Skipped);
        acknowledge(&mut focus, &replacement, missed, deadline + 1);
        assert!(focus.dispatch(FocusAction::Tick, deadline + 2).is_empty());
        os.pass_time(deadline + PET_FALLBACK_DELAY_MS);
        assert_eq!(os.delivered.len(), 1);
        assert_eq!(focus.pomodoro().completed_focus_sessions, 1);
    }
    println!(
        "Superseded exact alert delivered once with no later alert or Pet, with and without restart"
    );
}

#[test]
fn an_acknowledged_delayed_replacement_before_expiry_releases_exact_alert_uncertainty() {
    let mut focus = FocusController::default();
    let mut os = FakeNotifications::default();
    settings(&mut focus, NOW);
    focus.dispatch(
        FocusAction::SetCompletionPetPreferences(CompletionPetPreferences {
            enabled: false,
            offer_movement: false,
        }),
        NOW,
    );
    let first = only_notification(focus.dispatch(FocusAction::StartPomodoro, NOW));
    let first_reply = os.execute(&first, NOW + 1);
    let replacement = only_notification(focus.dispatch(
        FocusAction::SetCompletionPetPreferences(CompletionPetPreferences::default()),
        NOW + 2,
    ));
    let replacement_reply = os.execute(&replacement, NOW + 3);
    acknowledge(&mut focus, &replacement, replacement_reply, NOW + 4);
    acknowledge(&mut focus, &first, first_reply, NOW + 5);
    let deadline = NOW + MINUTE;
    os.pass_time(deadline);
    let claim = only_notification(focus.dispatch(FocusAction::Tick, deadline));
    let cancelled = os.execute(&claim, deadline + 1);
    only_summon(acknowledge(&mut focus, &claim, cancelled, deadline + 2));
    assert!(os.delivered.is_empty());
}

#[test]
fn recovery_keeps_the_replacement_deadline_and_never_reschedules_it_after_delivery() {
    let mut focus = FocusController::default();
    let mut os = FakeNotifications::default();
    settings(&mut focus, NOW);
    let due = start_with_notification(&mut focus, &mut os, NOW);
    let claim = only_notification(focus.dispatch(FocusAction::Tick, due));
    let summon = only_summon(acknowledge(
        &mut focus,
        &claim,
        os.execute(&claim, due + 1),
        due + 2,
    ));
    assert!(focus.begin_pet_presentation(&summon, due + 10));
    let fallback_at = due + 2_100;
    let effects = focus.dispatch(
        FocusAction::PetShown {
            summon,
            shown: false,
        },
        due + 100,
    );
    let fallback = only_notification(
        effects
            .into_iter()
            .filter(|effect| matches!(effect, FocusEffect::Notification(_)))
            .collect(),
    );
    let snapshot_before_ack = focus.to_snapshot_json();

    let early = due + 150;
    let mut recovered_early =
        FocusController::from_snapshot_json(&snapshot_before_ack, early).unwrap();
    let recovered = only_notification(recovered_early.recover(early));
    assert_eq!(recovered.operation, fallback.operation);
    assert!(!recovered.may_submit_at(fallback_at));
    assert_eq!(
        os.execute(&recovered, early),
        NotificationOutcome::Scheduled
    );
    os.pass_time(fallback_at);
    assert_eq!(os.delivered.len(), 1);

    let late = fallback_at + 1;
    let mut recovered_late =
        FocusController::from_snapshot_json(&snapshot_before_ack, late).unwrap();
    assert!(recovered_late.recover(late).is_empty());
    assert!(
        recovered_late
            .dispatch(FocusAction::Tick, late + 1)
            .is_empty()
    );
    os.pass_time(due + PET_FALLBACK_DELAY_MS);
    assert_eq!(os.delivered.len(), 1);
    println!(
        "Fallback recovered at its original end+2100 ms deadline and was not replayed after delivery"
    );
}

#[test]
fn an_unsubmitted_pet_claim_keeps_the_original_alert_deadline_across_recovery() {
    let mut focus = FocusController::default();
    let mut os = FakeNotifications::default();
    settings(&mut focus, NOW);
    let unsubmitted = only_notification(focus.dispatch(FocusAction::StartPomodoro, NOW));
    let due = focus.pomodoro().ends_at.unwrap();
    let original_alert = due + PET_FALLBACK_DELAY_MS;
    let claim = only_notification(focus.dispatch(FocusAction::Tick, due));
    focus.dispatch(FocusAction::SetManualCompanionVisible(true), due + 1);
    focus.dispatch(FocusAction::SetManualCompanionVisible(false), due + 1);
    let fallback = only_notification(acknowledge(
        &mut focus,
        &claim,
        NotificationOutcome::OriginalNotSubmitted,
        due + 1,
    ));
    assert_eq!(
        os.execute(&unsubmitted, due + 1),
        NotificationOutcome::Skipped
    );
    assert!(
        acknowledge(
            &mut focus,
            &unsubmitted,
            NotificationOutcome::Skipped,
            due + 2
        )
        .is_empty()
    );
    assert!(matches!(
        &fallback.operation,
        NotificationOperation::Schedule { request, request_permission: false, clear_previous: false }
            if request.deadline_ms == original_alert
    ));

    let snapshot = focus.to_snapshot_json();
    let before = original_alert - 1;
    assert_eq!(
        os.execute(&fallback, before),
        NotificationOutcome::Scheduled
    );
    let mut reopened = FocusController::from_snapshot_json(&snapshot, before).unwrap();
    let retry = only_notification(reopened.recover(before));
    assert_eq!(retry.operation, fallback.operation);
    assert_eq!(os.execute(&retry, before), NotificationOutcome::Scheduled);
    os.pass_time(original_alert);
    assert_eq!(os.delivered.len(), 1);
    for cutoff in [original_alert, original_alert + 1] {
        assert!(!fallback.may_submit_at(cutoff));
        let mut reopened = FocusController::from_snapshot_json(&snapshot, cutoff).unwrap();
        assert!(reopened.recover(cutoff).is_empty());
    }
}

#[test]
fn resolving_an_unsubmitted_claim_after_the_original_deadline_is_silent() {
    let mut focus = FocusController::default();
    settings(&mut focus, NOW);
    focus.dispatch(FocusAction::StartPomodoro, NOW);
    let due = focus.pomodoro().ends_at.unwrap();
    let claim = only_notification(focus.dispatch(FocusAction::Tick, due));
    let deadline = due + PET_FALLBACK_DELAY_MS;
    assert!(
        acknowledge(
            &mut focus,
            &claim,
            NotificationOutcome::OriginalNotSubmitted,
            deadline,
        )
        .is_empty()
    );
    let mut reopened =
        FocusController::from_snapshot_json(&focus.to_snapshot_json(), deadline).unwrap();
    assert!(reopened.recover(deadline).is_empty());
}

#[test]
fn running_reply_and_expiry_orders_preserve_one_original_alert_until_exact_cutoff() {
    for expiry_first in [false, true] {
        for submitted in [false, true] {
            for delay in [
                PET_HANDOFF_WINDOW_MS,
                PET_HANDOFF_WINDOW_MS + 1,
                PET_FALLBACK_DELAY_MS - 1,
                PET_FALLBACK_DELAY_MS,
                PET_FALLBACK_DELAY_MS + 1,
            ] {
                let mut focus = FocusController::default();
                let mut os = FakeNotifications::default();
                settings(&mut focus, NOW);
                let running = only_notification(focus.dispatch(FocusAction::StartPomodoro, NOW));
                let due = focus.pomodoro().ends_at.unwrap();
                let deadline = due + PET_FALLBACK_DELAY_MS;
                let late = due + delay;
                let outcome = os.execute(&running, if submitted { NOW + 1 } else { late });
                let mut effects = Vec::new();
                if expiry_first {
                    effects.extend(focus.dispatch(FocusAction::Tick, late));
                }
                effects.extend(acknowledge(&mut focus, &running, outcome, late));
                if !expiry_first {
                    effects.extend(focus.dispatch(FocusAction::Tick, late));
                }
                assert_eq!(focus.pomodoro().completed_focus_sessions, 1);
                assert_eq!(focus.pomodoro().phase, PomodoroPhase::ShortBreak);
                let expected_recovery = !submitted && late < deadline;
                assert_eq!(
                    effects.len(),
                    usize::from(expected_recovery),
                    "expiry_first={expiry_first}, submitted={submitted}, delay={delay}, effects={effects:?}",
                );
                if expected_recovery {
                    let fallback = only_notification(effects);
                    let checkpoint = focus.to_snapshot_json();
                    assert!(matches!(
                        &fallback.operation, NotificationOperation::Schedule { request, .. }
                            if request.deadline_ms == deadline
                    ));
                    assert_eq!(os.execute(&fallback, late), NotificationOutcome::Scheduled);
                    let mut reopened =
                        FocusController::from_snapshot_json(&checkpoint, late).unwrap();
                    let recovered = only_notification(reopened.recover(late));
                    assert_eq!(recovered.operation, fallback.operation);
                    assert_eq!(os.execute(&recovered, late), NotificationOutcome::Scheduled);
                    assert!(
                        acknowledge(
                            &mut reopened,
                            &recovered,
                            NotificationOutcome::Scheduled,
                            late
                        )
                        .is_empty()
                    );
                    let mut settled =
                        FocusController::from_snapshot_json(&reopened.to_snapshot_json(), deadline)
                            .unwrap();
                    assert!(settled.recover(deadline).is_empty());
                }
                assert!(focus.dispatch(FocusAction::Tick, late + 1).is_empty());
                os.pass_time(late.max(deadline));
                assert_eq!(
                    os.delivered.len(),
                    usize::from(submitted || expected_recovery)
                );
            }
        }
    }
}

#[test]
fn cancellation_and_stale_running_replies_keep_the_same_handoff_in_both_orders() {
    for expiry_first in [false, true] {
        for late_cancellation_receipt in [false, true] {
            let mut focus = FocusController::default();
            let mut os = FakeNotifications::default();
            settings(&mut focus, NOW);
            let running = only_notification(focus.dispatch(FocusAction::StartPomodoro, NOW));
            let outcome = os.execute(&running, NOW + 1);
            assert_eq!(outcome, NotificationOutcome::Scheduled);
            let due = focus.pomodoro().ends_at.unwrap();
            let mut effects = Vec::new();
            if expiry_first {
                effects.extend(focus.dispatch(FocusAction::Tick, due));
            }
            effects.extend(acknowledge(&mut focus, &running, outcome, due));
            if !expiry_first {
                effects.extend(focus.dispatch(FocusAction::Tick, due));
            }
            let claim = only_notification(effects);
            assert!(matches!(
                claim.operation,
                NotificationOperation::Cancel {
                    handoff_deadline_ms: Some(_)
                }
            ));
            let cancelled = os.execute(&claim, due + 1);
            assert_eq!(cancelled, NotificationOutcome::Cancelled);
            assert!(
                acknowledge(&mut focus, &running, NotificationOutcome::Skipped, due + 1).is_empty()
            );
            let receipt_at = if late_cancellation_receipt {
                due + PET_HANDOFF_WINDOW_MS + 1
            } else {
                due + 2
            };
            let effects = acknowledge(&mut focus, &claim, cancelled, receipt_at);
            if late_cancellation_receipt {
                let fallback = only_notification(effects);
                assert_eq!(
                    os.execute(&fallback, receipt_at),
                    NotificationOutcome::Scheduled
                );
                acknowledge(
                    &mut focus,
                    &fallback,
                    NotificationOutcome::Scheduled,
                    receipt_at,
                );
            } else {
                let summon = only_summon(effects);
                assert!(focus.begin_pet_presentation(&summon, receipt_at));
                assert!(
                    focus
                        .dispatch(
                            FocusAction::PetShown {
                                summon,
                                shown: true
                            },
                            receipt_at
                        )
                        .is_empty()
                );
            }
            assert!(
                acknowledge(
                    &mut focus,
                    &running,
                    NotificationOutcome::Scheduled,
                    receipt_at
                )
                .is_empty()
            );
            assert_eq!(focus.pomodoro().completed_focus_sessions, 1);
            os.pass_time(due + 30_000);
            assert_eq!(os.delivered.len(), usize::from(late_cancellation_receipt));
        }
    }
}

#[test]
fn a_stale_running_reply_cannot_expire_the_replacement_run() {
    let mut focus = FocusController::default();
    settings(&mut focus, NOW);
    let stale = only_notification(focus.dispatch(FocusAction::StartPomodoro, NOW));
    focus.dispatch(FocusAction::ResetPomodoro, NOW + 1);
    let active = only_notification(focus.dispatch(FocusAction::StartPomodoro, NOW + 2));
    let due = focus.pomodoro().ends_at.unwrap();
    let late = due + PET_HANDOFF_WINDOW_MS + 1;
    assert!(acknowledge(&mut focus, &stale, NotificationOutcome::Skipped, late).is_empty());
    assert_eq!(focus.pomodoro().status, TimerStatus::Running);
    let fallback = only_notification(acknowledge(
        &mut focus,
        &active,
        NotificationOutcome::Skipped,
        late,
    ));
    assert!(matches!(
        fallback.operation,
        NotificationOperation::Schedule { .. }
    ));
    assert_eq!(focus.pomodoro().completed_focus_sessions, 1);
}

#[test]
fn expired_phase_or_pet_worker_can_recover_the_unconfirmed_original_until_its_deadline() {
    for claim_was_queued in [false, true] {
        let mut focus = FocusController::default();
        let mut os = FakeNotifications::default();
        settings(&mut focus, NOW);
        let running = only_notification(focus.dispatch(FocusAction::StartPomodoro, NOW));
        let due = focus.pomodoro().ends_at.unwrap();
        let after_handoff = due + PET_HANDOFF_WINDOW_MS;
        let original_alert = due + PET_FALLBACK_DELAY_MS;
        let expired_effect = if claim_was_queued {
            only_notification(focus.dispatch(FocusAction::Tick, due))
        } else {
            assert!(focus.dispatch(FocusAction::Tick, after_handoff).is_empty());
            running
        };
        let result = os.execute(&expired_effect, after_handoff);
        assert_eq!(result, NotificationOutcome::Skipped);
        let recovered = only_notification(acknowledge(
            &mut focus,
            &expired_effect,
            result,
            after_handoff,
        ));
        assert!(matches!(
            &recovered.operation,
            NotificationOperation::Schedule { request, request_permission: false, clear_previous: false }
                if request.deadline_ms == original_alert
        ));
        assert_eq!(
            os.execute(&recovered, after_handoff),
            NotificationOutcome::Scheduled
        );
        assert!(
            focus
                .dispatch(FocusAction::Tick, after_handoff + 1)
                .is_empty()
        );
        os.pass_time(original_alert);
        assert_eq!(os.delivered.len(), 1);
    }
}

#[test]
fn confirmed_cancellation_recovers_after_original_deadline_until_pet_presentation_begins() {
    let mut focus = FocusController::default();
    let mut os = FakeNotifications::default();
    settings(&mut focus, NOW);
    let due = start_with_notification(&mut focus, &mut os, NOW);
    let claim = only_notification(focus.dispatch(FocusAction::Tick, due));
    let summon = only_summon(acknowledge(
        &mut focus,
        &claim,
        os.execute(&claim, due + 1),
        due + 2,
    ));
    assert!(os.pending.is_none());
    let prepared = focus.to_snapshot_json();
    assert!(focus.begin_pet_presentation(&summon, due + 10));
    assert!(!focus.begin_pet_presentation(&summon, due + 11));
    let presentation_started = focus.to_snapshot_json();

    let late = due + 30_000;
    let mut recovered = FocusController::from_snapshot_json(&prepared, late).unwrap();
    let fallback = only_notification(recovered.recover(late));
    assert_eq!(os.execute(&fallback, late), NotificationOutcome::Scheduled);
    os.pass_time(late + 2_000);
    assert_eq!(os.delivered.len(), 1);
    let mut uncertain = FocusController::from_snapshot_json(&presentation_started, late).unwrap();
    assert!(uncertain.recover(late).is_empty());
    assert!(uncertain.dispatch(FocusAction::Tick, late + 1).is_empty());
    println!(
        "Recovered a confirmed cancellation on a restart 30 seconds later, ahead of presentation"
    );
}

#[test]
fn pause_first_after_expiry_cancels_delayed_alert_and_preserves_the_single_natural_completion() {
    let mut focus = FocusController::default();
    let mut os = FakeNotifications::default();
    settings(&mut focus, NOW);
    let due = start_with_notification(&mut focus, &mut os, NOW);
    let pause = only_notification(focus.dispatch(FocusAction::PausePomodoro, due + 2));
    assert_eq!(
        pause.operation,
        NotificationOperation::Cancel {
            handoff_deadline_ms: None
        }
    );
    acknowledge(&mut focus, &pause, os.execute(&pause, due + 2), due + 2);
    let completion = focus.pomodoro().last_completion.as_ref().unwrap();
    assert_eq!(completion.completed_at, due);
    assert_eq!(completion.observed_at, due + 2);
    assert!(!completion.notification_scheduled);
    assert_eq!(focus.pomodoro().status, TimerStatus::Idle);
    assert_eq!(focus.pomodoro().phase, PomodoroPhase::ShortBreak);
    assert_eq!(focus.pomodoro().completed_focus_sessions, 1);
    assert!(focus.dispatch(FocusAction::Tick, due + 3).is_empty());
    let mut restarted =
        FocusController::from_snapshot_json(&focus.to_snapshot_json(), due + 4).unwrap();
    assert!(restarted.recover(due + 4).is_empty());
    os.pass_time(due + PET_FALLBACK_DELAY_MS);
    assert!(os.delivered.is_empty());
}

#[test]
fn restart_retries_pause_cancellation_when_it_was_saved_before_native_ack() {
    let mut focus = FocusController::default();
    let mut os = FakeNotifications::default();
    settings(&mut focus, NOW);
    let due = start_with_notification(&mut focus, &mut os, NOW);
    let pause = only_notification(focus.dispatch(FocusAction::PausePomodoro, due + 1));
    assert!(os.pending.is_some());
    let mut restored =
        FocusController::from_snapshot_json(&focus.to_snapshot_json(), due + 2).unwrap();
    let retry = only_notification(restored.recover(due + 2));
    assert_eq!(retry.operation, pause.operation);
    acknowledge(&mut restored, &retry, os.execute(&retry, due + 2), due + 2);

    let mut restarted =
        FocusController::from_snapshot_json(&restored.to_snapshot_json(), due + 3).unwrap();
    assert!(restarted.recover(due + 3).is_empty());
    os.pass_time(due + PET_FALLBACK_DELAY_MS);
    assert!(os.delivered.is_empty());
    assert_eq!(restarted.pomodoro().completed_focus_sessions, 1);
}

#[test]
fn legacy_recovery_marker_without_a_known_original_alert_is_conservatively_ignored() {
    let mut focus = FocusController::default();
    let mut os = FakeNotifications::default();
    settings(&mut focus, NOW);
    let due = start_with_notification(&mut focus, &mut os, NOW);
    let claim = only_notification(focus.dispatch(FocusAction::Tick, due));
    let summon = only_summon(acknowledge(
        &mut focus,
        &claim,
        os.execute(&claim, due + 1),
        due + 2,
    ));

    let mut older: serde_json::Value = serde_json::from_str(&focus.to_snapshot_json()).unwrap();
    older.as_object_mut().unwrap().remove("fallbackRecovery");
    older["fallbackRecoveryCompletionId"] = json!(summon.completion_id);
    let mut restored =
        FocusController::from_snapshot_json(&older.to_string(), due + 2_200).unwrap();
    assert!(restored.recover(due + 2_200).is_empty());
}

#[test]
fn pet_display_confirmed_at_cutoff_does_not_restore_an_alert() {
    for tick_before_reply in [false, true] {
        let mut focus = FocusController::default();
        let mut os = FakeNotifications::default();
        settings(&mut focus, NOW);
        let due = start_with_notification(&mut focus, &mut os, NOW);
        let claim = only_notification(focus.dispatch(FocusAction::Tick, due));
        let summon = only_summon(acknowledge(
            &mut focus,
            &claim,
            os.execute(&claim, due + 1),
            due + 2,
        ));
        let cutoff = summon.handoff_deadline_ms;
        assert!(focus.begin_pet_presentation(&summon, cutoff - 1));
        if tick_before_reply {
            assert_eq!(
                focus.dispatch(FocusAction::Tick, cutoff),
                vec![FocusEffect::HidePet(summon.clone())],
            );
        }
        assert_eq!(
            focus.dispatch(
                FocusAction::PetShown {
                    summon: summon.clone(),
                    shown: true,
                },
                cutoff,
            ),
            vec![FocusEffect::HidePet(summon)],
        );
        let later = due + PET_FALLBACK_DELAY_MS + 1;
        os.pass_time(later);
        assert!(os.delivered.is_empty());
        let mut recovered =
            FocusController::from_snapshot_json(&focus.to_snapshot_json(), later).unwrap();
        assert!(recovered.recover(later).is_empty());
    }
    println!("Pet display acknowledged at the cutoff closed without scheduling a duplicate alert");
}

#[test]
fn expiration_during_presenting_waits_for_failure_before_restoring_the_alert() {
    let mut focus = FocusController::default();
    let mut os = FakeNotifications::default();
    settings(&mut focus, NOW);
    let due = start_with_notification(&mut focus, &mut os, NOW);
    let claim = only_notification(focus.dispatch(FocusAction::Tick, due));
    let summon = only_summon(acknowledge(
        &mut focus,
        &claim,
        os.execute(&claim, due + 1),
        due + 2,
    ));
    let cutoff = summon.handoff_deadline_ms;
    assert!(focus.begin_pet_presentation(&summon, cutoff - 1));
    assert_eq!(
        focus.dispatch(FocusAction::Tick, cutoff),
        vec![FocusEffect::HidePet(summon.clone())],
    );
    assert!(focus.dispatch(FocusAction::Tick, cutoff + 1).is_empty());
    let failure = focus.dispatch(
        FocusAction::PetShown {
            summon,
            shown: false,
        },
        cutoff + 2,
    );
    let [
        FocusEffect::HidePet(_),
        FocusEffect::Notification(replacement),
    ] = failure.as_slice()
    else {
        panic!("expected one replacement after the presentation failed, got {failure:?}");
    };
    assert_eq!(
        os.execute(replacement, cutoff + 2),
        NotificationOutcome::Scheduled
    );
    os.pass_time(cutoff + 2_002);
    assert_eq!(os.delivered.len(), 1);
}

#[test]
fn pending_delayed_schedule_recovers_between_phase_expiry_and_the_original_alert_deadline() {
    for originally_submitted in [false, true] {
        let mut focus = FocusController::default();
        let mut os = FakeNotifications::default();
        settings(&mut focus, NOW);
        let start = only_notification(focus.dispatch(FocusAction::StartPomodoro, NOW));
        let due = focus.pomodoro().ends_at.unwrap();
        let original_alert = due + PET_FALLBACK_DELAY_MS;
        if originally_submitted {
            // The OS may have accepted the stable request before the process
            // died, even when the application never received the reply.
            assert_eq!(os.execute(&start, NOW + 1), NotificationOutcome::Scheduled);
        }
        let snapshot = focus.to_snapshot_json();
        let mut running = FocusController::from_snapshot_json(&snapshot, due - 1).unwrap();
        assert_eq!(running.to_snapshot_json(), snapshot);
        only_notification(running.recover(due - 1));
        let mut recovered = FocusController::from_snapshot_json(&snapshot, due + 1).unwrap();
        let replacement = only_notification(recovered.recover(due + 1));
        let NotificationOperation::Schedule {
            request,
            request_permission: false,
            clear_previous: false,
        } = &replacement.operation
        else {
            panic!("expected silent fallback recovery with existing authorization");
        };
        assert_eq!(request.deadline_ms, original_alert);
        assert_eq!(recovered.pomodoro().completed_focus_sessions, 1);
        assert!(recovered.dispatch(FocusAction::Tick, due + 2).is_empty());
        acknowledge(
            &mut recovered,
            &replacement,
            os.execute(&replacement, due + 2),
            due + 2,
        );
        os.pass_time(original_alert);
        assert_eq!(os.delivered.len(), 1);
        let mut after_alert =
            FocusController::from_snapshot_json(&snapshot, original_alert).unwrap();
        assert!(after_alert.recover(original_alert).is_empty());
        assert_eq!(after_alert.pomodoro().completed_focus_sessions, 1);
    }
    println!("Restart at expiry+1 ms restored one alert at expiry+5000 ms with no Pet replay");
}

#[test]
fn pending_delayed_schedule_is_not_recovered_if_a_superseded_exact_alert_could_have_fired() {
    let mut focus = FocusController::default();
    let mut os = FakeNotifications::default();
    settings(&mut focus, NOW);
    focus.dispatch(
        FocusAction::SetCompletionPetPreferences(CompletionPetPreferences {
            enabled: false,
            offer_movement: false,
        }),
        NOW,
    );
    let exact = only_notification(focus.dispatch(FocusAction::StartPomodoro, NOW));
    assert_eq!(os.execute(&exact, NOW + 1), NotificationOutcome::Scheduled);
    let due = focus.pomodoro().ends_at.unwrap();
    only_notification(focus.dispatch(
        FocusAction::SetCompletionPetPreferences(CompletionPetPreferences::default()),
        due - 1,
    ));
    os.pass_time(due);
    let mut restarted =
        FocusController::from_snapshot_json(&focus.to_snapshot_json(), due + 1).unwrap();
    assert!(restarted.recover(due + 1).is_empty());
    os.pass_time(due + PET_FALLBACK_DELAY_MS);
    assert_eq!(os.delivered.len(), 1);
}
