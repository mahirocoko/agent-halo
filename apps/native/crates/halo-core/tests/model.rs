use halo_core::{
    PresenceStore,
    bridge::BridgeSnapshot,
    liveness::{LivenessStatus, ProcessObservation},
    presence::{Presence, PresenceStatus, PresenceViewStatus, SessionStatus, event_session_status},
    protocol::{Event, EventData, TaskAvailability, TaskStatus, parse_timestamp_ms},
    sessions::{MAX_RECENT_EVENTS, MAX_SESSION_EVENTS, workspace_groups},
};
use serde_json::{Value, json};

const BASE: &str = "2026-10-01T10:00:00.000Z";

fn stamp(millis: usize) -> String {
    format!(
        "2026-10-01T10:00:{:02}.{:03}Z",
        millis / 1000,
        millis % 1000
    )
}

fn activity(id: &str, kind: &str, millis: usize, data: Value) -> Value {
    json!({
        "version": 2, "type": kind, "id": id, "timestamp": stamp(millis),
        "agentId": "test-agent", "conversationId": "test", "cwd": "/work/test",
        "data": data
    })
}

fn decode(value: Value) -> Event {
    serde_json::from_value(value).unwrap()
}

fn start(id: &str, millis: usize) -> Event {
    decode(activity(id, "turn_start", millis, json!({"inputCount": 1})))
}

fn done(id: &str, millis: usize) -> Event {
    decode(activity(
        id,
        "turn_complete",
        millis,
        json!({"hookEventName": "Stop", "source": "hook"}),
    ))
}

fn fixture() -> BridgeSnapshot {
    BridgeSnapshot::decode(include_bytes!("fixtures/presence-v2.json")).unwrap()
}

#[test]
fn malformed_runtime_retains_activity_and_a_non_wire_diagnostic() {
    let valid = json!({
        "sourcePid": 42, "sourceStartedAtMs": 1_700_000_000_000i64, "sourceKind": "codexHost",
    });
    let mut malformed_herdr = valid.clone();
    malformed_herdr["herdr"] = json!({"paneId": "incomplete-pane"});
    let cases = [
        (None, false, false),
        (Some(Value::Null), false, false),
        (Some(json!({"sourcePid": 42})), true, false),
        (Some(json!("unexpected-runtime-shape")), true, false),
        (Some(malformed_herdr), true, true),
        (Some(valid), false, true),
    ];
    let mut replay = Vec::new();
    for (index, (runtime, _, _)) in cases.iter().enumerate() {
        let mut event = activity(
            &format!("runtime-shape-{index}"),
            "turn_start",
            index,
            json!({"inputCount": 1}),
        );
        if let Some(runtime) = runtime {
            event["runtime"] = runtime.clone();
        }
        replay.push(event);
    }
    let snapshot = BridgeSnapshot::decode(
        &serde_json::to_vec(&json!({"ok": true, "recent": replay})).unwrap(),
    )
    .unwrap();
    assert_eq!(snapshot.rejected_events, 0);
    assert_eq!(snapshot.recent.len(), cases.len());
    for (event, (_, invalid, usable_host)) in snapshot.recent.iter().zip(cases) {
        assert_eq!(event.has_invalid_runtime_metadata(), invalid);
        assert_eq!(event.scope.runtime.is_some(), usable_host);
        assert_eq!(
            event_session_status(event, event.timestamp_ms()),
            SessionStatus::Working
        );
        let encoded = serde_json::to_value(event).unwrap();
        assert!(encoded.get("invalidRuntimeMetadata").is_none());
        assert!(encoded["runtime"]["herdr"].is_null());
    }
}

#[test]
fn replay_coverage_is_backward_compatible_and_fails_closed_on_an_invalid_flag() {
    let event = activity("replay-activity", "turn_start", 1, json!({"inputCount": 1}));
    for (flag, incomplete) in [
        (None, false),
        (Some(json!(false)), false),
        (Some(json!(true)), true),
        (Some(Value::Null), true),
        (Some(json!("unknown")), true),
    ] {
        let mut body = json!({"ok": true, "recent": [event]});
        if let Some(flag) = flag {
            body["replayIncomplete"] = flag;
        }
        let snapshot = BridgeSnapshot::decode(&serde_json::to_vec(&body).unwrap()).unwrap();
        assert_eq!(snapshot.replay_incomplete, incomplete);
        assert_eq!(snapshot.rejected_events, 0);
        assert_eq!(snapshot.recent[0].id, "replay-activity");
    }
}

#[test]
fn bridge_fixture_preserves_grouping_identity_focus_and_task_privacy() {
    let mut store = PresenceStore::new();
    let snapshot = fixture();
    assert_eq!(snapshot.rejected_events, 1);
    assert_eq!(snapshot.recent.len(), 8);
    let task_event = snapshot
        .recent
        .iter()
        .find(|event| event.id == "pi-tasks")
        .unwrap();
    let task_wire = serde_json::to_value(task_event).unwrap();
    for key in ["model", "cwd", "runtime", "permissionMode"] {
        assert!(task_wire[key].is_null(), "{key}");
    }
    assert!(task_wire["data"]["tasks"][0].get("description").is_none());
    store.apply_snapshot(snapshot.recent, snapshot.capabilities);
    assert!(store.capabilities().events.llm);

    let now = parse_timestamp_ms(BASE).unwrap() + 5_000;
    let view = store.project(now, Some("/Users/fixture"));
    assert_eq!(view.presence.status, PresenceStatus::Closed);
    assert_eq!(view.presence.last_event_at_ms, Some(now - 4_996));
    assert_eq!(view.ambient_status, SessionStatus::Attention);
    assert!(view.has_working_activity);
    assert_eq!(view.sessions.len(), 3);
    let groups = workspace_groups(&view.sessions);
    assert_eq!(groups.len(), 2);
    assert_eq!(groups[0].key, "cwd:/Users/fixture/work/shared");
    assert_eq!(groups[0].primary_session.conversation_id, "cursor:one");
    assert_eq!(groups[0].active_count, 2);
    assert_eq!(groups[1].done_count, 1);
    let letta = store
        .session_detail("agent:main", now, Some("/Users/fixture"))
        .unwrap();
    assert_eq!(letta.cwd, "/Users/fixture/work/shared");
    assert_eq!(letta.summary.workspace, "~/work/shared");
    assert_eq!(letta.summary.model, "provider/letta");
    assert_eq!(letta.summary.herdr_target.unwrap().pane_id, "w1:p1");
    let pi = store.session_detail("pi:main", now, None).unwrap();
    assert_eq!(pi.events.len(), 1);
    assert_eq!(pi.summary.status, SessionStatus::Done);
    assert_eq!(pi.summary.model, "provider/pi");
    let tasks = pi.summary.tasks.unwrap();
    assert_eq!(tasks.tasks.len(), 2);
    assert_eq!(tasks.tasks[0].role, "implementer");
    assert_eq!(tasks.tasks[0].status, TaskStatus::Running);
    assert_eq!(tasks.tasks[0].completed_at, None);
    assert_eq!(tasks.tasks[1].role, "reviewer");
    assert_eq!(tasks.tasks[1].started_at, None);
    assert_eq!(
        pi.summary.tasks_observed_at.as_deref(),
        Some("2026-10-01T10:00:01.000Z")
    );
    assert!(store.session_detail("pi:ghost", now, None).is_none());
    assert_eq!(store.recent_events().count(), 6);
}

#[test]
fn chronological_merge_reconciles_delays_duplicate_ids_and_equal_time_live_order() {
    let mut store = PresenceStore::new();
    let done = done("completed", 50);
    store.apply_live(done.clone());
    store.apply_snapshot(
        [start("earlier", 10), start("equal-snapshot", 50), done],
        None,
    );
    store.apply_live(start("relayed-late", 40));
    store.apply_snapshot([], None);
    assert_eq!(store.presence().status, PresenceStatus::Closed);
    assert_eq!(store.last_live_event().unwrap().id, "completed");
    let ids: Vec<_> = store
        .recent_events()
        .map(|event| event.id.as_str())
        .collect();
    assert_eq!(ids, ["completed", "relayed-late"]);
    assert_eq!(store.session_activity("test").count(), 4);
    store.apply_live(start("next-turn", 50));
    assert_eq!(store.presence().status, PresenceStatus::Thinking);
    assert_eq!(
        store.session_activity("test").next().unwrap().id,
        "next-turn"
    );
}

#[test]
fn a_live_copy_of_the_snapshot_head_keeps_its_order_and_marks_live_observation() {
    let mut store = PresenceStore::new();
    let active = start("active", 10);
    let complete = done("complete", 10);
    store.apply_snapshot([active.clone(), complete.clone()], None);
    store.apply_live(active);
    assert!(store.last_live_event().is_none());
    store.apply_live(complete);
    assert_eq!(store.last_live_event().unwrap().id, "complete");
    assert_eq!(store.presence().status, PresenceStatus::Closed);
    assert_eq!(store.recent_events().count(), 2);

    let mut restored = PresenceStore::new();
    restored.import_history(store.history().cloned());
    assert_eq!(restored.presence().status, PresenceStatus::Offline);
    assert_eq!(
        restored.session_activity("test").next().unwrap().id,
        "complete"
    );
}

#[test]
fn completion_from_overlapping_snapshot_and_stream_wins_at_the_same_millisecond() {
    let active = start("active", 10);
    let complete = done("complete", 10);
    let mut store = PresenceStore::new();
    store.begin_snapshot();
    store.apply_live(active.clone());
    store.apply_snapshot([active.clone(), complete.clone()], None);
    assert_eq!(store.recent_events().next().unwrap().id, "active");
    assert_eq!(
        store.session_activity("test").next().unwrap().id,
        "complete"
    );
    store.apply_live(complete.clone());
    assert_eq!(store.presence().status, PresenceStatus::Closed);
    assert_eq!(store.last_live_event().unwrap().id, "complete");
    assert_eq!(
        store
            .recent_events()
            .map(|event| event.id.as_str())
            .collect::<Vec<_>>(),
        ["complete", "active"]
    );

    let mut after_reconnect = PresenceStore::new();
    after_reconnect.apply_live(active.clone());
    after_reconnect.begin_snapshot();
    after_reconnect.apply_snapshot([active, complete], None);
    assert_eq!(after_reconnect.presence().status, PresenceStatus::Closed);
    assert_eq!(
        after_reconnect.recent_events().next().unwrap().id,
        "complete"
    );
    assert_eq!(
        after_reconnect.session_activity("test").next().unwrap().id,
        "complete"
    );

    let active = start("late-start", 10);
    let complete = done("observed-completion", 10);
    let mut reordered = PresenceStore::new();
    reordered.apply_live(complete.clone());
    reordered.apply_snapshot([active.clone(), complete], None);
    reordered.apply_live(active);
    assert_eq!(reordered.presence().status, PresenceStatus::Closed);
    assert_eq!(
        reordered.last_live_event().unwrap().id,
        "observed-completion"
    );
    assert_eq!(
        reordered.session_activity("test").next().unwrap().id,
        "observed-completion"
    );
}

#[test]
fn raced_hydration_keeps_unscoped_attention_and_backfills_on_quiet_reconnect() {
    let mut question = activity(
        "question",
        "attention_requested",
        10,
        json!({
            "hookEventName": "AskUserQuestion", "source": "tool", "kind": "question"
        }),
    );
    question["conversationId"] = Value::Null;
    let later_open = decode(activity(
        "later-open",
        "conversation_open",
        15,
        json!({"reason": "startup"}),
    ));
    let now = later_open.timestamp_ms();
    let mut store = PresenceStore::new();
    store.begin_snapshot();
    store.apply_live(decode(question));
    store.apply_snapshot([later_open.clone()], None);
    assert_eq!(
        store.project(now, None).ambient_status,
        SessionStatus::Attention
    );
    assert_eq!(store.presence().conversation_id, None);
    assert_eq!(store.last_live_event().unwrap().id, "question");
    assert_eq!(store.recent_events().next().unwrap().id, "question");
    assert_eq!(
        store.session_activity("test").next().unwrap().id,
        "later-open"
    );
    store.begin_snapshot();
    store.apply_snapshot([later_open], None);
    assert_eq!(store.presence().status, PresenceStatus::Idle);
    assert_eq!(store.recent_events().next().unwrap().id, "later-open");
}

#[test]
fn hydration_reorders_already_live_completion_with_equal_timestamp() {
    for scoped in [true, false] {
        let mut active = serde_json::to_value(start("same-ms-start", 10)).unwrap();
        let mut complete = serde_json::to_value(done("same-ms-complete", 10)).unwrap();
        if !scoped {
            active["conversationId"] = Value::Null;
            complete["conversationId"] = Value::Null;
        }
        let active = decode(active);
        let complete = decode(complete);
        let at = complete.timestamp_ms();
        let mut store = PresenceStore::new();
        store.begin_snapshot();
        store.apply_live(complete.clone());
        store.apply_live(active.clone());
        assert_eq!(store.presence().status, PresenceStatus::Thinking);
        store.apply_snapshot([active, complete], None);

        assert_eq!(
            store.presence().status,
            PresenceStatus::Closed,
            "scoped={scoped}"
        );
        assert_eq!(store.last_live_event().unwrap().id, "same-ms-complete");
        assert_eq!(
            store
                .recent_events()
                .map(|event| event.id.as_str())
                .collect::<Vec<_>>(),
            ["same-ms-complete", "same-ms-start",]
        );
        if scoped {
            assert_eq!(
                store
                    .session_detail("test", at, None)
                    .unwrap()
                    .summary
                    .status,
                SessionStatus::Done
            );
        }
        assert_eq!(store.project(at, None).ambient_status, SessionStatus::Done);
        let late = store.project(at + 15_000, None);
        assert_eq!(late.ambient_status, SessionStatus::Idle);
        assert!(!late.has_working_activity);
    }
}

#[test]
fn live_unscoped_question_stays_ambient_over_older_backfilled_work() {
    let mut question = activity(
        "question",
        "attention_requested",
        10,
        json!({
            "hookEventName": "AskUserQuestion", "source": "tool", "kind": "question"
        }),
    );
    question["conversationId"] = Value::Null;
    let question = decode(question);
    let at = question.timestamp_ms();
    let mut store = PresenceStore::new();
    store.begin_snapshot();
    store.apply_live(question);
    store.apply_snapshot([start("older-working", 5)], None);

    let projection = store.project(at, None);
    assert_eq!(projection.presence.status, PresenceStatus::Attention);
    assert_eq!(projection.ambient_status, SessionStatus::Attention);
    assert_eq!(projection.ambient_conversation_id, None);
    assert_eq!(projection.sessions[0].status, SessionStatus::Working);
    assert!(projection.has_working_activity);

    store.apply_live(start("fresh-working", 15));
    assert_eq!(
        store.project(at + 5, None).ambient_status,
        SessionStatus::Working
    );
}

#[test]
fn exact_expiry_windows_attention_and_sticky_completion() {
    for (name, data, timeout) in [
        ("turn_start", json!({"inputCount": 1}), 120_000),
        ("llm_start", json!({"model": "test"}), 600_000),
        (
            "tool_start",
            json!({"toolName": "TaskOutput", "argKeys": []}),
            1_800_000,
        ),
        ("compact_start", json!({"trigger": "manual"}), 600_000),
    ] {
        let event = decode(activity(name, name, 1, data));
        let at = event.timestamp_ms();
        assert_eq!(event_session_status(&event, at - 1), SessionStatus::Working);
        assert_eq!(
            event_session_status(&event, at + timeout),
            SessionStatus::Working
        );
        assert_eq!(
            event_session_status(&event, at + timeout + 1),
            SessionStatus::Inactive
        );
    }
    let question = decode(activity(
        "question",
        "attention_requested",
        2,
        json!({
            "hookEventName": "AskUserQuestion", "source": "tool", "kind": "question", "toolName": "AskUserQuestion"
        }),
    ));
    let completed = done("done", 3);
    let at = completed.timestamp_ms();
    let mut store = PresenceStore::new();
    store.apply_live(start("turn", 1));
    assert_eq!(
        store.presence().view(at + 30_000, 30_000).status,
        PresenceViewStatus::Stale
    );
    store.apply_live(question);
    assert_eq!(
        store.project(at + 9_000_000, None).ambient_status,
        SessionStatus::Attention
    );
    store.apply_live(completed);
    assert_eq!(
        store.project(at + 8_000, None).ambient_status,
        SessionStatus::Done
    );
    let view = store.project(at + 8_001, None);
    assert_eq!(view.ambient_status, SessionStatus::Idle);
    assert_eq!(view.sessions[0].status, SessionStatus::Done);
    assert!(!view.has_working_activity);
}

#[test]
fn reducer_covers_legacy_stop_unscoped_activity_counts_and_provider_errors() {
    let mut presence = Presence::default();
    for (i, (kind, data, status)) in [
        (
            "conversation_open",
            json!({"reason": "startup"}),
            PresenceStatus::Idle,
        ),
        (
            "tool_start",
            json!({"toolName": "TaskOutput", "argKeys": []}),
            PresenceStatus::ToolRunning,
        ),
        (
            "tool_end",
            json!({"toolName": "TaskOutput", "status": "error"}),
            PresenceStatus::Error,
        ),
        (
            "llm_start",
            json!({"model": "test"}),
            PresenceStatus::Thinking,
        ),
        (
            "llm_end",
            json!({"model": "test", "stopReason": "fail_stop"}),
            PresenceStatus::Error,
        ),
        (
            "llm_end",
            json!({"model": "test", "stopReason": "end_turn", "durationMs": 120.5}),
            PresenceStatus::Closed,
        ),
        (
            "compact_start",
            json!({"trigger": "manual"}),
            PresenceStatus::ToolRunning,
        ),
        (
            "compact_end",
            json!({"trigger": "manual"}),
            PresenceStatus::Thinking,
        ),
        (
            "conversation_close",
            json!({"reason": "quit", "messageCount": 2, "toolCallCount": 3}),
            PresenceStatus::Closed,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        presence.apply(&decode(activity(&format!("event-{i}"), kind, i, data)));
        assert_eq!(presence.status, status, "{kind}");
    }
    assert_eq!(presence.message_count, Some(2));
    assert_eq!(presence.tool_call_count, Some(3));
    presence.apply(&decode(activity(
        "open",
        "conversation_open",
        20,
        json!({"reason": "resume"}),
    )));
    assert_eq!(presence.message_count, None);
    let mut legacy = activity(
        "legacy",
        "turn_stop",
        21,
        json!({"hookEventName": "Stop", "source": "hook"}),
    );
    legacy["conversationId"] = Value::Null;
    presence.apply(&decode(legacy));
    assert_eq!(presence.status, PresenceStatus::Closed);
    assert_eq!(presence.conversation_id, None);
}

#[test]
fn tasks_are_bounded_and_an_old_snapshot_cannot_replace_live_tasks() {
    let mut old = serde_json::to_value(
        fixture()
            .recent
            .into_iter()
            .find(|event| event.id == "pi-tasks")
            .unwrap(),
    )
    .unwrap();
    let mut recent = old.clone();
    old["id"] = json!("old-tasks");
    recent["id"] = json!("new-tasks");
    recent["timestamp"] = json!(stamp(2_000));
    recent["data"]["omittedCount"] = json!(-3);
    recent["data"]["tasks"] = json!(
        (0..258)
            .map(|i| json!({
                "id": format!("task-{i}"), "type": "worker", "status": "queued"
            }))
            .collect::<Vec<_>>()
    );
    let bounded = decode(recent.clone());
    let EventData::TaskSnapshot(tasks) = &bounded.data else {
        panic!("expected tasks")
    };
    assert_eq!(tasks.tasks.len(), 256);
    assert_eq!(tasks.omitted_count, 2);

    let mut store = PresenceStore::new();
    let initial = fixture();
    store.apply_snapshot(initial.recent, initial.capabilities);
    store.apply_live(bounded);
    store.apply_snapshot([decode(old)], None);
    let now = parse_timestamp_ms(BASE).unwrap() + 10_000;
    let detail = store.session_detail("pi:main", now, None).unwrap();
    assert_eq!(detail.summary.tasks.unwrap().tasks.len(), 256);
    assert_eq!(detail.summary.status, SessionStatus::Done);
    recent["id"] = json!("unavailable-tasks");
    recent["data"]["availability"] = json!("unavailable");
    recent["cwd"] = json!(["invalid", "private"]);
    recent["model"] = json!({"private": "invalid"});
    store.apply_live(decode(recent.clone()));
    let detail = store.session_detail("pi:main", now, None).unwrap();
    let tasks = detail.summary.tasks.unwrap();
    assert_eq!(tasks.availability, TaskAvailability::Unavailable);
    assert!(tasks.tasks.is_empty());

    recent["agentId"] = json!("pi:other");
    assert!(serde_json::from_value::<Event>(recent).is_err());
}

#[test]
fn repeated_task_snapshot_ids_cannot_rewind_same_millisecond_task_status() {
    let mut store = PresenceStore::new();
    let snapshot = fixture();
    let old = snapshot
        .recent
        .iter()
        .find(|event| event.id == "pi-tasks")
        .unwrap()
        .clone();
    let mut recent = serde_json::to_value(&old).unwrap();
    recent["id"] = json!("pi-tasks-completed");
    recent["data"]["tasks"][0]["status"] = json!("completed");
    store.apply_snapshot(snapshot.recent, snapshot.capabilities);
    store.apply_live(decode(recent.clone()));
    store.apply_live(old.clone());
    store.begin_snapshot();
    store.apply_snapshot([decode(recent), old], None);
    let now = parse_timestamp_ms(BASE).unwrap() + 30_000;
    let detail = store.session_detail("pi:main", now, None).unwrap();
    assert_eq!(
        detail.summary.tasks.unwrap().tasks[0].status,
        TaskStatus::Completed
    );
}

#[test]
fn runtime_samples_end_only_the_observed_identity_and_do_not_fabricate_activity() {
    let snapshot = fixture();
    let mut store = PresenceStore::new();
    store.apply_snapshot(snapshot.recent, snapshot.capabilities);
    let now = parse_timestamp_ms(BASE).unwrap() + 100;
    let targets = store.liveness_targets(now);
    let cursor = &targets[0];
    assert_eq!(cursor.identity.conversation_id, "cursor:one");
    assert_eq!(cursor.runtime_event_id, "cursor-tool");
    let letta = &targets[1];
    assert_eq!(letta.identity.conversation_id, "agent:main");

    assert_eq!(
        store.liveness_mut().observe(
            cursor,
            ProcessObservation::Present {
                started_at_ms: cursor.identity.source_started_at_ms + 1,
                cwd: Some("/different")
            },
            now
        ),
        LivenessStatus::IdentityMismatch
    );
    assert_eq!(
        store
            .liveness_mut()
            .observe(letta, ProcessObservation::Unavailable, now),
        LivenessStatus::Unavailable
    );
    assert_eq!(store.liveness_targets(now).len(), 2);
    let stale_sample = store.liveness_mut().begin_sample();

    assert_eq!(
        store.liveness_mut().observe(
            cursor,
            ProcessObservation::Present {
                started_at_ms: cursor.identity.source_started_at_ms + 1,
                cwd: Some(&cursor.cwd)
            },
            now + 1
        ),
        LivenessStatus::Alive
    );
    store.liveness_mut().observe_for_sample(
        cursor,
        ProcessObservation::Missing,
        stale_sample,
        now + 10,
    );
    assert!(
        !store.liveness().is_ended(&cursor.identity),
        "ignore an older OS reply"
    );
    assert_eq!(
        store.liveness_mut().observe(
            cursor,
            ProcessObservation::Present {
                started_at_ms: cursor.identity.source_started_at_ms + 2,
                cwd: Some(&cursor.cwd)
            },
            now + 2
        ),
        LivenessStatus::PidReused
    );
    store
        .liveness_mut()
        .record_status(letta, LivenessStatus::Missing, now + 2);
    let view = store.project(now + 2, None);
    assert_eq!(
        view.sessions
            .iter()
            .find(|row| row.conversation_id == "cursor:one")
            .unwrap()
            .status,
        SessionStatus::Inactive
    );
    assert_eq!(
        view.sessions
            .iter()
            .find(|row| row.conversation_id == "pi:main")
            .unwrap()
            .status,
        SessionStatus::Done
    );
    assert!(!view.has_working_activity);
    assert_eq!(store.recent_events().count(), 6);
    assert_eq!(store.liveness_targets(now + 2).len(), 0);

    let mut relayed = activity("relayed", "turn_start", 99, json!({"inputCount": 1}));
    relayed["conversationId"] = json!("cursor:one");
    store.apply_live(decode(relayed));
    assert_eq!(store.presence().status, PresenceStatus::Thinking);
    assert!(!store.project(now + 2, None).has_working_activity);

    let mut replacement = activity("replacement", "turn_start", 100, json!({"inputCount": 1}));
    replacement["conversationId"] = json!("cursor:one");
    replacement["runtime"] = json!({
        "sourcePid": cursor.identity.process_id, "sourceStartedAtMs": cursor.identity.source_started_at_ms + 30_000,
        "sourceKind": "cursorHost"
    });
    store.apply_live(decode(replacement));
    store
        .liveness_mut()
        .record_status(cursor, LivenessStatus::Missing, now + 500);
    assert_eq!(
        store.project(now + 500, None).ambient_status,
        SessionStatus::Working
    );
    assert_eq!(store.liveness_targets(now + 500).len(), 1);

    let entries = store.liveness().ended_identities();
    let mut restored = PresenceStore::new();
    let snapshot = fixture();
    restored.apply_snapshot(snapshot.recent, snapshot.capabilities);
    restored.liveness_mut().restore_ended(entries, now + 500);
    assert!(restored.liveness_targets(now + 500).is_empty());
}

#[test]
fn liveness_orders_async_samples_by_dispatch_when_wall_time_rolls_back() {
    let mut store = PresenceStore::new();
    let snapshot = fixture();
    store.apply_snapshot(snapshot.recent, snapshot.capabilities);
    let now = parse_timestamp_ms(BASE).unwrap() + 100;
    let target = store.liveness_targets(now).remove(0);
    let old = store.liveness_mut().begin_sample();
    let alive = store.liveness_mut().begin_sample();
    store
        .liveness_mut()
        .record_status_for_sample(&target, LivenessStatus::Alive, alive, now);
    store
        .liveness_mut()
        .record_status_for_sample(&target, LivenessStatus::Missing, old, now + 10);
    assert!(!store.liveness().is_ended(&target.identity));
    let dead = store.liveness_mut().begin_sample();
    store
        .liveness_mut()
        .record_status_for_sample(&target, LivenessStatus::Missing, dead, now - 50);
    assert_eq!(store.liveness().ended_identities()[0].ended_at_ms, now - 50);
    assert_eq!(
        store
            .session_detail(&target.identity.conversation_id, now, None)
            .unwrap()
            .summary
            .status,
        SessionStatus::Inactive
    );
}

#[test]
fn unreadable_cwd_still_binds_the_original_native_process_start() {
    let mut store = PresenceStore::new();
    let snapshot = fixture();
    store.apply_snapshot(snapshot.recent, snapshot.capabilities);
    let now = parse_timestamp_ms(BASE).unwrap() + 100;
    let target = store.liveness_targets(now).remove(0);
    let start = target.identity.source_started_at_ms;
    assert_eq!(
        store.liveness_mut().observe(
            &target,
            ProcessObservation::Present {
                started_at_ms: start + 10,
                cwd: None,
            },
            now
        ),
        LivenessStatus::Unavailable
    );
    assert!(!store.liveness().is_ended(&target.identity));
    assert_eq!(
        store.liveness_mut().observe(
            &target,
            ProcessObservation::Present {
                started_at_ms: start + 11,
                cwd: Some(&target.cwd),
            },
            now + 5000
        ),
        LivenessStatus::PidReused
    );
    assert!(store.liveness().is_ended(&target.identity));
}

#[test]
fn event_and_liveness_budgets_preserve_current_state_and_exact_shared_host_lanes() {
    let mut store = PresenceStore::new();
    let mut open = activity(
        "model-context",
        "conversation_open",
        0,
        json!({"reason": "startup"}),
    );
    open["model"] = json!("provider/retained");
    store.apply_live(decode(open));
    for millis in 1..=1_040 {
        store.apply_live(start(&format!("turn-{millis}"), millis));
    }
    store.apply_snapshot([done("outside-window", 1)], None);
    assert_eq!(store.presence().status, PresenceStatus::Thinking);
    assert_eq!(store.presence().model.as_deref(), Some("provider/retained"));
    assert_eq!(store.recent_events().count(), MAX_RECENT_EVENTS);
    assert_eq!(store.session_activity("test").count(), MAX_SESSION_EVENTS);
    for id in 0..65 {
        let mut event = activity(
            &format!("live-{id}"),
            "turn_start",
            2_000 + id,
            json!({"inputCount": 1}),
        );
        event["conversationId"] = json!(format!("shared-host-{id}"));
        event["runtime"] =
            json!({"sourcePid": 42, "sourceStartedAtMs": 10, "sourceKind": "piHost"});
        store.apply_live(decode(event));
    }
    let now = parse_timestamp_ms(BASE).unwrap() + 3000;
    let targets = store.liveness_targets(now);
    assert_eq!(targets.len(), 64);
    assert_eq!(
        targets.first().unwrap().identity.conversation_id,
        "shared-host-64"
    );
    assert_eq!(
        targets.last().unwrap().identity.conversation_id,
        "shared-host-1"
    );
    store
        .liveness_mut()
        .observe(&targets[0], ProcessObservation::Missing, now);
    let remaining = store.liveness_targets(now);
    assert_eq!(remaining.len(), 64);
    assert_eq!(
        remaining.last().unwrap().identity.conversation_id,
        "shared-host-0"
    );
}
