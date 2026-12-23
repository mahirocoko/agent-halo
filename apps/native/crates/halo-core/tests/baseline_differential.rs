//! Compare with checked-in output from the legacy TypeScript renderer.
//! Run explicitly from the Agent Halo checkout with `-- --ignored`.

use std::{collections::BTreeMap, fs, path::Path};

use halo_core::{
    BridgeUpdate, PresenceStore,
    bridge::{BridgeConnection, BridgeSnapshot},
    liveness::{LivenessIdentity, LivenessStatus},
    presence::{event_session_status, stale_after_ms_for_event},
    protocol::{Event, parse_timestamp_ms},
    sessions::{SessionSummary, workspace_groups},
};
use serde_json::{Value, json};

fn baseline(file: &str) -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../../tests/native-baseline")
        .join(file);
    serde_json::from_slice(
        &fs::read(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display())),
    )
    .unwrap()
}

fn events(input: &Value) -> BTreeMap<String, Event> {
    input["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|value| {
            let event: Event = serde_json::from_value(value.clone()).unwrap();
            (event.id.clone(), event)
        })
        .collect()
}

fn registry(store: &PresenceStore) -> Value {
    let mut registry = BTreeMap::<&str, Vec<_>>::new();
    for event in store.history() {
        let ids = registry
            .entry(event.scope.conversation_id.as_deref().unwrap())
            .or_default();
        if event.is_task_snapshot() {
            ids.push(event.id.as_str());
        } else {
            ids.insert(0, event.id.as_str());
        }
    }
    json!(registry)
}

fn legacy_row(row: &SessionSummary) -> Value {
    json!({
        "conversationId": row.conversation_id,
        "project": row.project,
        "workspace": row.workspace,
        "workspacePath": row.workspace_path,
        "detail": row.activity.detail,
        "activityKind": row.activity.kind,
        "model": row.model,
        "tasks": row.tasks,
        "tasksObservedAt": row.tasks_observed_at,
        "status": row.status,
        "lastActivityAt": row.last_activity_at,
        "herdrTarget": row.herdr_target,
    })
}

fn identity_key(id: &LivenessIdentity) -> String {
    format!(
        "{}:{}:{}",
        id.process_id, id.source_started_at_ms, id.conversation_id
    )
}

#[test]
#[ignore = "requires the repository's TypeScript baseline fixtures"]
fn projection_matches_legacy_baseline_with_duplicate_live_protection() {
    let input = baseline("replay-input.json");
    let expected = baseline("projection-expected.json");
    let events = events(&input);
    let mut store = PresenceStore::new();
    let checkpoints = input["projection"].as_array().unwrap();
    let expected_checkpoints = expected["checkpoints"].as_array().unwrap();
    assert_eq!(checkpoints.len(), expected_checkpoints.len());
    for (step, expected) in checkpoints.iter().zip(expected_checkpoints) {
        let name = step["name"].as_str().unwrap();
        assert_eq!(step["name"], expected["name"]);
        let now = parse_timestamp_ms(step["now"].as_str().unwrap()).unwrap();
        for id in step["deliver"].as_array().unwrap() {
            store.apply_live(events[id.as_str().unwrap()].clone());
        }
        let targets = store.liveness_targets(now);
        let sample = store.liveness_mut().begin_sample();
        for observed in step["samples"].as_array().unwrap() {
            let status: LivenessStatus =
                serde_json::from_value(observed["status"].clone()).unwrap();
            let target = targets
                .iter()
                .find(|target| {
                    target.identity.conversation_id == observed["conversationId"].as_str().unwrap()
                })
                .unwrap();
            store
                .liveness_mut()
                .record_status_for_sample(target, status, sample, now);
        }
        let projection = store.project(now, None);
        let mut expected_presence = expected["presence"].clone();
        if name == "sticky-completion" {
            // The legacy reducer rewinds to an old repeated Stop frame.
            assert_eq!(
                expected_presence["lastEventAt"],
                events["letta-done"].timestamp()
            );
            expected_presence["conversationId"] = json!("cursor:fixture");
            expected_presence["lastEventAt"] = json!(events["cursor-close"].timestamp());
        }
        assert_eq!(
            json!({
                "status": projection.presence.status,
                "conversationId": projection.presence.conversation_id,
                "lastEventAt": projection.presence.last_event_at,
            }),
            expected_presence,
            "{name} presence"
        );
        assert_eq!(registry(&store), expected["registry"], "{name} registry");
        let rows: BTreeMap<_, _> = projection
            .sessions
            .iter()
            .map(|row| (row.conversation_id.as_str(), legacy_row(row)))
            .collect();
        let expected_rows: BTreeMap<_, _> = expected["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| (row["conversationId"].as_str().unwrap(), row.clone()))
            .collect();
        assert_eq!(rows, expected_rows, "{name} sessions");
        let groups: Vec<_> = workspace_groups(&projection.sessions).into_iter().map(|group| json!({
            "key": group.key,
            "status": group.primary_session.status,
            "primary": group.primary_session.conversation_id,
            "sessions": group.sessions.into_iter().map(|row| row.conversation_id).collect::<Vec<_>>(),
        })).collect();
        assert_eq!(json!(groups), expected["groups"], "{name} groups");
        let mut ended: Vec<_> = store
            .liveness()
            .ended_identities()
            .iter()
            .map(|entry| identity_key(&entry.identity))
            .collect();
        let mut expected_ended: Vec<_> = expected["endedIdentities"]
            .as_array()
            .unwrap()
            .iter()
            .map(|id| id.as_str().unwrap().to_owned())
            .collect();
        ended.sort();
        expected_ended.sort();
        assert_eq!(ended, expected_ended, "{name} ended identities");
        assert_eq!(
            json!(
                store
                    .liveness_targets(now)
                    .iter()
                    .map(|target| identity_key(&target.identity))
                    .collect::<Vec<_>>()
            ),
            expected["sampleTargets"],
            "{name} targets"
        );
    }
    let expected_timeouts = expected["timeouts"].as_array().unwrap();
    let inputs = input["timeoutProjections"].as_array().unwrap();
    assert_eq!(inputs.len(), expected_timeouts.len());
    for (step, expected) in inputs.iter().zip(expected_timeouts) {
        let id = step["event"].as_str().unwrap();
        let event = &events[id];
        let threshold = step["timeoutMs"].as_i64().unwrap();
        let statuses = [threshold - 1, threshold, threshold + 1]
            .map(|offset| event_session_status(event, event.timestamp_ms() + offset));
        assert_eq!(
            json!({
                "event": id, "thresholdMs": stale_after_ms_for_event(event.event_type()), "statuses": statuses,
            }),
            *expected
        );
    }
}

#[test]
#[ignore = "requires the repository's TypeScript baseline fixtures"]
fn reconnect_presence_activity_and_registry_match_legacy_baseline() {
    let input = baseline("replay-input.json");
    let expected = baseline("reconnect-expected.json");
    let events = events(&input);
    let mut store = PresenceStore::new();
    let steps = input["reconnect"].as_array().unwrap();
    let outputs = expected.as_array().unwrap();
    assert_eq!(steps.len(), outputs.len());
    for (step, expected) in steps.iter().zip(outputs) {
        assert_eq!(step["name"], expected["name"]);
        if step["signal"] == "open" {
            BridgeUpdate::Connection(BridgeConnection::Connected).apply_to(&mut store);
        }
        if step["signal"] == "closed" {
            BridgeUpdate::Connection(BridgeConnection::Disconnected).apply_to(&mut store);
        }
        if let Some(id) = step["live"].as_str() {
            BridgeUpdate::Event(Box::new(events[id].clone())).apply_to(&mut store);
        }
        if let Some(ids) = step["snapshot"].as_array() {
            BridgeUpdate::Snapshot(BridgeSnapshot {
                recent: ids
                    .iter()
                    .map(|id| events[id.as_str().unwrap()].clone())
                    .collect(),
                capabilities: None,
                rejected_events: 0,
                replay_incomplete: false,
            })
            .apply_to(&mut store);
        }
        let projected = json!({
            "name": step["name"],
            "presence": {"status": store.presence().status, "conversationId": store.presence().conversation_id},
            "lastLiveEvent": store.last_live_event().map(|event| event.id.as_str()),
            "recent": store.recent_events().map(|event| event.id.as_str()).collect::<Vec<_>>(),
            "registry": registry(&store),
        });
        let mut expected = expected.clone();
        // Transport connection and diagnostics have their own native vocabulary.
        expected.as_object_mut().unwrap().remove("connection");
        assert_eq!(projected, expected);
    }
}
