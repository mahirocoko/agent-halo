use std::time::{Duration, Instant};

use halo_pet::*;

fn summon(companion: &mut Companion, purpose: Purpose, id: &str, start: Instant) -> SummonToken {
    companion
        .show(Summon::new(id, purpose), Presence::default(), start)
        .unwrap()
        .token
}

fn send(
    companion: &mut Companion,
    summon: SummonToken,
    intent: Intent,
) -> Result<Option<MovementChange>, CompanionError> {
    companion.dispatch(IntentRequest { summon, intent })
}

fn start_picker(
    companion: &mut Companion,
    summon: SummonToken,
    exercise: Exercise,
) -> MovementAttempt {
    send(companion, summon, Intent::ToggleControls).unwrap();
    assert_eq!(send(companion, summon, Intent::ChooseMovement), Ok(None));
    let Some(MovementChange::Start(attempt)) =
        send(companion, summon, Intent::StartExercise(exercise)).unwrap()
    else {
        panic!("exact exercise must hand off one attempt");
    };
    attempt
}

#[test]
fn preferences_cover_every_catalog_loadout_and_preserve_semantic_signal() {
    let mut count = 0;
    for eyes in 0..16 {
        for head in 0..8 {
            for body in 0..7 {
                for top in 0..12 {
                    let loadout = format!("{eyes:x}{head:x}{body:x}{top:x}");
                    let parsed = Loadout::parse(&loadout).unwrap();
                    assert_eq!(parsed.to_string(), loadout);
                    count += 1;
                }
            }
        }
    }
    assert_eq!(count, Loadout::COMBINATION_COUNT);
    assert_eq!(Loadout::from_preference(Some("f77b")).to_string(), "3051");
    assert_eq!(Loadout::from_preference(Some("F76B")).to_string(), "f76b");
    assert!(Loadout::parse("🚀").is_none());
    assert_eq!(
        PetIdentity::from_preference(Some("retired")),
        PetIdentity::HaloBot
    );
    assert_eq!(
        [
            PetSize::Small.points(),
            PetSize::Medium.points(),
            PetSize::Large.points()
        ],
        [39, 59, 78]
    );

    let presence = Presence {
        status: SessionStatus::Working,
        activity: Activity::Tool,
        replay_id: 10,
    };
    let mut map = MotionMap::default();
    map.set(BodyState::Working, Motion::Idle);
    let sprite = SpriteFrame::sample(
        PetIdentity::HaloBot,
        Loadout::default(),
        SpriteSurface::Ambient,
        presence,
        map,
        Duration::ZERO,
        false,
    );
    assert_eq!(sprite.body_state(), BodyState::Working);
    assert_eq!(sprite.motion(), Motion::Idle);
    assert_eq!(sprite.signal(), Signal::ShellToolSkill);
}

#[test]
fn manual_companion_stays_pinned_and_preview_only_acknowledges_dismissal() {
    let now = Instant::now();
    let mut pet = Companion::default();
    let manual = summon(
        &mut pet,
        Purpose::ManualCompanion {
            requested_exercise: None,
        },
        "manual",
        now,
    );
    for purpose in [
        Purpose::FocusCompletion {
            next: BreakPhase::Short,
        },
        Purpose::BreakCompletion,
        Purpose::SetupPreview,
    ] {
        assert_eq!(
            pet.show(
                Summon::new("replacement", purpose),
                Presence::default(),
                now
            ),
            Err(CompanionError::ManualPinned),
        );
    }
    pet.set_settings(Settings {
        completion_enabled: false,
        ..pet.settings()
    });
    assert_eq!(pet.snapshot(now).unwrap().token, manual);
    send(&mut pet, manual, Intent::ToggleControls).unwrap();
    send(&mut pet, manual, Intent::OpenFocus).unwrap();
    assert_eq!(pet.take_action().unwrap().action, Action::OpenFocus);
    assert_eq!(pet.snapshot(now).unwrap().surface, Surface::Collapsed);
    send(&mut pet, manual, Intent::Dismiss).unwrap();
    assert!(pet.snapshot(now).is_none());
    assert_eq!(pet.take_action().unwrap().action, Action::Dismiss);

    let preview = summon(&mut pet, Purpose::SetupPreview, "preview", now);
    send(&mut pet, preview, Intent::ToggleControls).unwrap();
    for invalid in [
        Intent::ChooseMovement,
        Intent::StartBreak,
        Intent::StartFocus,
        Intent::OpenFocus,
        Intent::StartRequestedExercise(Exercise::Squat),
        Intent::StartExercise(Exercise::Squat),
    ] {
        assert_eq!(
            send(&mut pet, preview, invalid),
            Err(CompanionError::InvalidIntent)
        );
    }
    assert!(pet.take_action().is_none());
    send(&mut pet, preview, Intent::Dismiss).unwrap();
    assert_eq!(pet.take_action().unwrap().summon_id, "preview");
    assert!(pet.take_action().is_none());
}

#[test]
fn chooser_and_summon_are_camera_free_and_attempts_are_generation_scoped() {
    let now = Instant::now();
    let mut pet = Companion::default();
    let summon = summon(
        &mut pet,
        Purpose::ManualCompanion {
            requested_exercise: Some(Exercise::Squat),
        },
        "manual",
        now,
    );
    assert_eq!(pet.snapshot(now).unwrap().surface, Surface::Collapsed);
    assert_eq!(
        send(
            &mut pet,
            summon,
            Intent::StartRequestedExercise(Exercise::OverheadReach)
        ),
        Err(CompanionError::InvalidIntent)
    );

    let Some(MovementChange::Start(attempt)) = send(
        &mut pet,
        summon,
        Intent::StartRequestedExercise(Exercise::Squat),
    )
    .unwrap() else {
        panic!("original exact exercise click must hand off a movement attempt");
    };
    assert_eq!(pet.snapshot(now).unwrap().surface.size(), (600, 420));
    assert_eq!(
        pet.finish_movement(attempt, MovementOutcome::Cancelled, now),
        Ok(MovementChange::Stop(attempt))
    );
    assert_eq!(pet.snapshot(now).unwrap().surface.size(), (116, 88));
    assert_eq!(
        send(
            &mut pet,
            summon,
            Intent::StartRequestedExercise(Exercise::Squat)
        ),
        Err(CompanionError::InvalidIntent)
    );
    let second = start_picker(&mut pet, summon, Exercise::Squat);
    assert_ne!(attempt, second);
    assert_eq!(
        pet.finish_movement(second, MovementOutcome::Cancelled, now),
        Ok(MovementChange::Stop(second)),
    );
    assert_eq!(pet.snapshot(now).unwrap().surface, Surface::Collapsed);
    let second = start_picker(&mut pet, summon, Exercise::Squat);
    assert_eq!(
        pet.finish_movement(attempt, MovementOutcome::Completed { repetitions: 10 }, now),
        Err(CompanionError::StaleAttempt),
    );
    assert_eq!(
        pet.finish_movement(second, MovementOutcome::Completed { repetitions: 9 }, now),
        Err(CompanionError::IncompleteMovement),
    );
    assert_eq!(
        pet.snapshot(now).unwrap().surface,
        Surface::Movement(second)
    );
    assert_eq!(
        pet.finish_movement(second, MovementOutcome::Completed { repetitions: 10 }, now),
        Ok(MovementChange::Stop(second)),
    );
    let done = pet.snapshot(now).unwrap();
    assert_eq!(done.surface, Surface::Collapsed);
    assert_eq!(done.sprite.signal(), Signal::Done);
    assert_eq!(done.presence, Presence::default());
    assert_eq!(
        pet.snapshot(now + Duration::from_millis(1700))
            .unwrap()
            .sprite
            .signal(),
        Signal::None
    );
    assert!(pet.take_action().is_none());
}

#[test]
fn completion_actions_are_single_slot_and_carry_only_the_prepared_phase() {
    let now = Instant::now();
    let mut pet = Companion::new(Settings {
        offer_movement_after_focus: true,
        ..Settings::default()
    });
    let focus = summon(
        &mut pet,
        Purpose::FocusCompletion {
            next: BreakPhase::Long,
        },
        "focus-1",
        now,
    );
    let attempt = start_picker(&mut pet, focus, Exercise::OverheadReach);
    assert_eq!(
        pet.finish_movement(attempt, MovementOutcome::Completed { repetitions: 10 }, now),
        Ok(MovementChange::Stop(attempt)),
    );
    assert!(pet.snapshot(now).is_none());
    assert_eq!(
        pet.can_show(&Summon::new(
            "focus-1",
            Purpose::FocusCompletion {
                next: BreakPhase::Long
            }
        )),
        Err(CompanionError::AlreadyShown)
    );
    assert_eq!(
        pet.can_show(&Summon::new("break-1", Purpose::BreakCompletion)),
        Err(CompanionError::ActionPending)
    );
    assert_eq!(
        pet.finish_movement(attempt, MovementOutcome::Completed { repetitions: 10 }, now),
        Err(CompanionError::StaleAttempt)
    );
    assert_eq!(
        pet.take_action().unwrap(),
        ActionRequest {
            summon_id: "focus-1".to_string(),
            summon: focus,
            action: Action::MovementComplete(BreakPhase::Long)
        }
    );
    assert!(pet.take_action().is_none());

    let breaks = summon(&mut pet, Purpose::BreakCompletion, "break-1", now);
    send(&mut pet, breaks, Intent::ToggleControls).unwrap();
    assert_eq!(
        send(&mut pet, breaks, Intent::ChooseMovement),
        Err(CompanionError::InvalidIntent)
    );
    assert_eq!(
        send(&mut pet, focus, Intent::StartBreak),
        Err(CompanionError::StaleSummon)
    );
    send(&mut pet, breaks, Intent::StartFocus).unwrap();
    assert_eq!(pet.take_action().unwrap().action, Action::StartFocus);
    let focus = summon(
        &mut pet,
        Purpose::FocusCompletion {
            next: BreakPhase::Short,
        },
        "focus-2",
        now,
    );
    send(&mut pet, focus, Intent::ToggleControls).unwrap();
    send(&mut pet, focus, Intent::StartBreak).unwrap();
    assert_eq!(
        pet.take_action().unwrap().action,
        Action::StartBreak(BreakPhase::Short)
    );
}

#[test]
fn start_break_from_focus_movement_stops_the_attempt_and_queues_the_prepared_break_once() {
    let now = Instant::now();
    let mut pet = Companion::new(Settings {
        offer_movement_after_focus: true,
        ..Settings::default()
    });
    let focus = summon(
        &mut pet,
        Purpose::FocusCompletion {
            next: BreakPhase::Long,
        },
        "focus",
        now,
    );
    let attempt = start_picker(&mut pet, focus, Exercise::Squat);
    assert_eq!(
        send(&mut pet, focus, Intent::StartBreak),
        Ok(Some(MovementChange::Stop(attempt))),
    );
    assert!(pet.snapshot(now).is_none());
    assert_eq!(
        send(&mut pet, focus, Intent::StartBreak),
        Err(CompanionError::StaleSummon)
    );
    assert_eq!(
        pet.finish_movement(attempt, MovementOutcome::Failed, now),
        Err(CompanionError::StaleAttempt)
    );
    assert_eq!(
        pet.finish_movement(attempt, MovementOutcome::Completed { repetitions: 10 }, now),
        Err(CompanionError::StaleAttempt),
    );
    assert_eq!(
        pet.take_action(),
        Some(ActionRequest {
            summon_id: "focus".to_owned(),
            summon: focus,
            action: Action::StartBreak(BreakPhase::Long),
        }),
    );
    assert!(pet.take_action().is_none());
}

#[test]
fn start_break_during_manual_movement_leaves_the_attempt_and_action_queue_untouched() {
    let now = Instant::now();
    let mut pet = Companion::default();
    let manual = summon(
        &mut pet,
        Purpose::ManualCompanion {
            requested_exercise: None,
        },
        "manual",
        now,
    );
    let attempt = start_picker(&mut pet, manual, Exercise::OverheadReach);
    assert_eq!(
        send(&mut pet, manual, Intent::StartBreak),
        Err(CompanionError::InvalidIntent)
    );
    assert_eq!(
        pet.snapshot(now).unwrap().surface,
        Surface::Movement(attempt)
    );
    assert!(pet.take_action().is_none());
    assert_eq!(
        pet.finish_movement(attempt, MovementOutcome::Completed { repetitions: 10 }, now),
        Ok(MovementChange::Stop(attempt)),
    );
    assert_eq!(pet.snapshot(now).unwrap().surface, Surface::Collapsed);
    assert!(pet.take_action().is_none());
}

#[test]
fn settings_and_withdraw_stop_capture_without_producing_pomodoro_actions() {
    let now = Instant::now();
    let mut pet = Companion::new(Settings {
        offer_movement_after_focus: true,
        ..Settings::default()
    });
    let focus = summon(
        &mut pet,
        Purpose::FocusCompletion {
            next: BreakPhase::Short,
        },
        "first",
        now,
    );
    assert_eq!(
        pet.set_settings(Settings {
            offer_movement_after_focus: false,
            ..pet.settings()
        }),
        None
    );
    let attempt = start_picker(&mut pet, focus, Exercise::Squat);
    assert_eq!(
        pet.set_settings(Settings {
            completion_enabled: false,
            ..pet.settings()
        }),
        Some(MovementChange::Stop(attempt)),
    );
    assert!(pet.snapshot(now).is_none());
    assert_eq!(
        pet.finish_movement(attempt, MovementOutcome::Completed { repetitions: 10 }, now),
        Err(CompanionError::StaleAttempt)
    );
    assert_eq!(
        pet.can_show(&Summon::new("second", Purpose::BreakCompletion)),
        Err(CompanionError::CompletionDisabled),
    );
    assert!(pet.take_action().is_none());

    let manual = summon(
        &mut pet,
        Purpose::ManualCompanion {
            requested_exercise: None,
        },
        "manual",
        now,
    );
    let attempt = start_picker(&mut pet, manual, Exercise::Squat);
    assert_eq!(
        pet.withdraw(manual),
        Ok(Some(MovementChange::Stop(attempt)))
    );
    assert_eq!(pet.withdraw(manual), Err(CompanionError::StaleSummon));
    assert!(pet.take_action().is_none());
}

#[test]
fn reduced_motion_holds_final_done_frames_for_both_identities() {
    let presence = Presence {
        status: SessionStatus::Done,
        activity: Activity::Done,
        replay_id: 1,
    };
    for identity in [PetIdentity::HaloBot, PetIdentity::Haloform] {
        let sample = |elapsed, reduce| {
            SpriteFrame::sample(
                identity,
                Loadout::default(),
                SpriteSurface::Completion(PetSize::Large),
                presence,
                MotionMap::default(),
                Duration::from_millis(elapsed),
                reduce,
            )
        };
        assert_ne!(sample(0, false), sample(700, false));
        assert_eq!(sample(1700, false), sample(4000, false));
        assert_eq!(sample(0, true), sample(1700, false));
    }
}

#[test]
fn presence_updates_replay_only_for_the_current_summon() {
    let now = Instant::now();
    let mut pet = Companion::default();
    let previous = summon(&mut pet, Purpose::SetupPreview, "preview", now);
    let manual = summon(
        &mut pet,
        Purpose::ManualCompanion {
            requested_exercise: None,
        },
        "manual",
        now,
    );
    let presence = Presence {
        status: SessionStatus::Working,
        activity: Activity::Memory,
        replay_id: 1,
    };
    assert_eq!(
        pet.update_presence(previous, presence, now),
        Err(CompanionError::StaleSummon)
    );
    pet.update_presence(manual, presence, now).unwrap();
    let first = pet.snapshot(now).unwrap();
    assert_eq!(first.sprite.signal(), Signal::Memory);
    let later = now + Duration::from_millis(220);
    let running = pet.snapshot(later).unwrap();
    assert_ne!(first.sprite, running.sprite);
    pet.update_presence(manual, presence, later).unwrap();
    assert_eq!(pet.snapshot(later).unwrap().sprite, running.sprite);
    pet.update_presence(
        manual,
        Presence {
            replay_id: 2,
            ..presence
        },
        later,
    )
    .unwrap();
    assert_eq!(pet.snapshot(later).unwrap().sprite, first.sprite);
}
