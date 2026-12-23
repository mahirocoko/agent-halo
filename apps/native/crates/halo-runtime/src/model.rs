use std::{
    cmp::Reverse,
    collections::{BTreeMap, HashSet},
};

use halo_core::{
    PresenceStore,
    bridge::BridgeUpdate,
    liveness::{LivenessTarget, MAX_LIVENESS_TARGETS},
    presence::{DONE_SIGNAL_MS, PresenceStatus, STALE_AFTER_MS},
    protocol::{Event, EventData, EventType},
};

use crate::{
    ActivityKind, BridgeConnection, HistoryTarget, MAX_SESSIONS, NotchProjection, RuntimeIssues,
    RuntimeSnapshot, SessionStatus, SessionSummary, TrustedSessionTargets, ownership::Ownership,
    valid_session_id,
};

pub type Cutoffs = BTreeMap<String, i64>;

pub struct Model {
    pub store: PresenceStore,
    pub connection: BridgeConnection,
    pub dismissed: Cutoffs,
    pub deleted: Cutoffs,
    pub selected: Option<String>,
    pub ownership: Ownership,
    retained: BTreeMap<String, i64>,
    observed: BTreeMap<String, i64>,
    observed_unscoped: Option<i64>,
    live_since_connection: bool,
}

impl Default for Model {
    fn default() -> Self {
        Self {
            store: PresenceStore::new(),
            connection: BridgeConnection::Connecting,
            dismissed: Cutoffs::new(),
            deleted: Cutoffs::new(),
            selected: None,
            ownership: Ownership::default(),
            retained: BTreeMap::new(),
            observed: BTreeMap::new(),
            observed_unscoped: None,
            live_since_connection: false,
        }
    }
}

impl Model {
    pub fn import(&mut self, events: Vec<Event>, now: i64) {
        let events = self.accept(events, now, None);
        self.store.import_history(events);
        self.prune(now);
    }

    /// Returns whether the event cache may need flushing.
    pub fn apply(&mut self, update: BridgeUpdate, now: i64) -> bool {
        let changed = match update {
            BridgeUpdate::Connection(connection) => {
                self.observed.clear();
                self.observed_unscoped = None;
                self.live_since_connection = false;
                self.ownership
                    .reset((connection == BridgeConnection::Connected).then_some(now));
                self.connection = connection;
                BridgeUpdate::Connection(connection).apply_to(&mut self.store);
                return false;
            }
            BridgeUpdate::Snapshot(mut snapshot) => {
                self.ownership
                    .snapshot(snapshot.recent.len(), snapshot.rejected_events);
                if snapshot.replay_incomplete {
                    self.ownership.mark_partial();
                }
                snapshot.recent = self.accept(snapshot.recent, now, Some(false));
                let changed = snapshot
                    .recent
                    .iter()
                    .any(|event| event.scope.conversation_id.is_some());
                BridgeUpdate::Snapshot(snapshot).apply_to(&mut self.store);
                changed
            }
            BridgeUpdate::Event(event) => {
                let mut events = self.accept(vec![*event], now, Some(true));
                let Some(event) = events.pop() else {
                    return false;
                };
                let changed = event.scope.conversation_id.is_some();
                self.live_since_connection = true;
                BridgeUpdate::Event(Box::new(event)).apply_to(&mut self.store);
                changed
            }
            BridgeUpdate::Warning(warning) => {
                self.ownership.warning(&warning);
                return false;
            }
        };
        self.prune(now);
        changed
    }

    fn accept(&mut self, events: Vec<Event>, now: i64, stream_live: Option<bool>) -> Vec<Event> {
        let online = stream_live.is_some();
        events
            .into_iter()
            .filter_map(|event| {
                let scoped_bridge_ready = event.event_type() == EventType::BridgeReady
                    && (event.scope.conversation_id.is_some()
                        || event.scope.cwd.is_some()
                        || event.scope.agent_id.is_some());
                let had_runtime = event.scope.runtime.is_some();
                let sanitized = sanitize(event, now);
                if let Some(live) = stream_live {
                    if let Some(event) = &sanitized
                        && !event.has_invalid_runtime_metadata()
                        && !scoped_bridge_ready
                        && (!had_runtime || event.scope.runtime.is_some())
                    {
                        self.ownership.observe(event, live);
                    } else {
                        if let Some(event) = &sanitized {
                            self.ownership.remember(event);
                        }
                        self.ownership.mark_partial();
                    }
                } else if let Some(event) = &sanitized {
                    self.ownership.remember(event);
                }
                sanitized
            })
            .filter(|event| !suppressed(&self.deleted, event))
            .inspect(|event| {
                if let Some(id) = &event.scope.conversation_id {
                    remember_newest(&mut self.retained, id, event.timestamp_ms());
                    if online && !event.is_task_snapshot() {
                        remember_newest(&mut self.observed, id, event.timestamp_ms());
                    }
                } else if online {
                    let at = event.timestamp_ms();
                    self.observed_unscoped = Some(
                        self.observed_unscoped
                            .map_or(at, |previous| previous.max(at)),
                    );
                }
            })
            .collect()
    }

    fn prune(&mut self, now: i64) {
        if self.retained.len() <= MAX_SESSIONS {
            return;
        }
        let live: HashSet<_> = self
            .store
            .project(now, None)
            .sessions
            .into_iter()
            .filter(|row| row.status.needs_liveness())
            .map(|row| row.conversation_id)
            .collect();
        let mut ranked: Vec<_> = self.retained.iter().collect();
        ranked
            .sort_unstable_by_key(|(id, time)| (Reverse(live.contains(*id)), Reverse(**time), *id));
        let excess: Vec<_> = ranked[MAX_SESSIONS..]
            .iter()
            .map(|(id, _)| (*id).clone())
            .collect();
        for id in excess {
            self.retained.remove(&id);
        }
        self.rebuild(now);
    }

    /// Rebuild the bounded reducer after eviction or deletion. The sibling
    /// store exposes import and replay but has no removal API.
    pub fn rebuild(&mut self, now: i64) {
        let keep = |event: &&Event| {
            event
                .scope
                .conversation_id
                .as_ref()
                .is_none_or(|id| self.retained.contains_key(id))
                && !suppressed(&self.deleted, event)
        };
        let history: Vec<_> = self.store.history().filter(keep).cloned().collect();
        let mut replay: Vec<_> = self.store.recent_events().filter(keep).cloned().collect();
        replay.reverse();
        // An earlier connection's live marker would close the new snapshot's
        // hydration window if applied as live during this rebuild.
        let live = self
            .store
            .last_live_event()
            .filter(|_| self.live_since_connection)
            .filter(keep)
            .cloned();
        let capabilities = self.store.capabilities().clone();
        let liveness = std::mem::take(self.store.liveness_mut());
        self.store = PresenceStore::new();
        self.store.import_history(history);
        self.store.apply_snapshot(replay, Some(capabilities));
        if let Some(event) = live {
            self.store.apply_live(event);
        }
        *self.store.liveness_mut() = liveness;
        self.retained
            .retain(|id, at| self.deleted.get(id).is_none_or(|cutoff| *at > *cutoff));
        self.observed.retain(|id, at| {
            self.retained.contains_key(id)
                && self.deleted.get(id).is_none_or(|cutoff| *at > *cutoff)
        });
        if self
            .selected
            .as_ref()
            .is_some_and(|id| self.visible_row(id, now, None).is_none())
        {
            self.selected = None;
        }
    }

    fn visible(&self, row: &SessionSummary) -> bool {
        [&self.dismissed, &self.deleted].into_iter().all(|cutoffs| {
            cutoffs
                .get(&row.conversation_id)
                .is_none_or(|cutoff| row.last_activity_at_ms > *cutoff)
        })
    }

    fn visible_row(&self, id: &str, now: i64, home: Option<&str>) -> Option<SessionSummary> {
        self.store
            .session_detail(id, now, home)
            .map(|detail| detail.summary)
            .filter(|row| self.visible(row))
    }

    pub fn validates(&self, targets: &[HistoryTarget], delete: bool, now: i64) -> bool {
        targets.iter().all(|target| {
            self.visible_row(&target.conversation_id, now, None)
                .is_some_and(|row| {
                    (delete || row.status == SessionStatus::Done)
                        && target.last_activity_at_ms == row.last_activity_at_ms
                        && target.status == row.status
                })
        })
    }

    pub fn liveness_targets(&self, now: i64) -> Vec<LivenessTarget> {
        self.store.liveness_targets(now)
    }

    pub fn sampling_targets(&self, now: i64) -> Vec<LivenessTarget> {
        let mut targets = self.liveness_targets(now);
        for owner in self.ownership.sampling_targets() {
            if targets.len() >= MAX_LIVENESS_TARGETS {
                break;
            }
            if !targets.iter().any(|target| {
                target.identity == owner.identity
                    && target.cwd == owner.cwd
                    && target.source_kind == owner.source_kind
            }) {
                targets.push(owner.clone());
            }
        }
        targets
    }

    pub fn project(&self, now: i64, home: Option<&str>, issues: RuntimeIssues) -> RuntimeSnapshot {
        let projection = self.store.project(now, home);
        let mut sessions = projection.sessions;
        let trusted_session_targets = if issues.settings_unavailable
            || self.ownership.has_tombstone_conflict(self.store.liveness())
        {
            TrustedSessionTargets::Unknown
        } else {
            self.ownership
                .project(&sessions, now, std::time::Instant::now())
        };
        sessions.retain(|row| self.visible(row));

        // The disk cache supplies history on startup. An ambient or power
        // signal needs a matching observation in the current bridge connection.
        let connected = self.connection == BridgeConnection::Connected;
        let current = |row: &&SessionSummary| {
            connected && self.observed.get(&row.conversation_id) == Some(&row.last_activity_at_ms)
        };
        let eligible = sessions.iter().filter(current);
        let ambient = eligible
            .clone()
            .find(|row| row.status == SessionStatus::Attention)
            .or_else(|| {
                eligible.clone().find(|row| {
                    row.status == SessionStatus::Error
                        && now.saturating_sub(row.last_activity_at_ms) <= STALE_AFTER_MS
                })
            })
            .or_else(|| {
                eligible
                    .clone()
                    .find(|row| row.status == SessionStatus::Working)
            })
            .or_else(|| {
                eligible.clone().find(|row| {
                    row.status == SessionStatus::Done
                        && now.saturating_sub(row.last_activity_at_ms) <= DONE_SIGNAL_MS
                })
            });

        let unscoped = connected
            && projection.presence.conversation_id.is_none()
            && self.observed_unscoped == projection.presence.last_event_at_ms;
        let fallback = if unscoped && !projection.view.is_stale {
            match projection.presence.status {
                PresenceStatus::Thinking | PresenceStatus::ToolRunning => SessionStatus::Working,
                PresenceStatus::Attention => SessionStatus::Attention,
                PresenceStatus::Error if projection.view.stale_for_ms <= STALE_AFTER_MS => {
                    SessionStatus::Error
                }
                PresenceStatus::Closed
                    if self.store.last_live_event().is_some_and(|event| {
                        projection.presence.last_event_at_ms == Some(event.timestamp_ms())
                            && matches!(
                                event.event_type(),
                                EventType::TurnStop | EventType::TurnComplete
                            )
                            && now.saturating_sub(event.timestamp_ms()) <= DONE_SIGNAL_MS
                    }) =>
                {
                    SessionStatus::Done
                }
                _ => SessionStatus::Idle,
            }
        } else {
            SessionStatus::Idle
        };
        let ambient = ambient.filter(|row| {
            fallback != SessionStatus::Attention || row.status == SessionStatus::Attention
        });
        let status = ambient.map_or(fallback, |row| row.status);
        let activity = ambient.map_or_else(
            || match status {
                SessionStatus::Attention => ActivityKind::Attention,
                SessionStatus::Error => ActivityKind::Error,
                SessionStatus::Done => ActivityKind::Done,
                SessionStatus::Working => ActivityKind::Thinking,
                _ => ActivityKind::Session,
            },
            |row| row.activity.kind,
        );
        let replay_id = if let Some(row) = ambient {
            self.store
                .session_activity(&row.conversation_id)
                .next()
                .map(|event| event.id.clone())
        } else if status != SessionStatus::Idle {
            self.store
                .recent_events()
                .next()
                .map(|event| event.id.clone())
        } else {
            None
        };
        let notch = NotchProjection {
            status,
            activity,
            conversation_id: ambient.map(|row| row.conversation_id.clone()),
            replay_id,
        };
        let mut detail = self
            .selected
            .as_ref()
            .and_then(|id| self.store.session_detail(id, now, home))
            .filter(|detail| self.visible(&detail.summary));
        let has_working_activity = fallback == SessionStatus::Working
            || eligible
                .clone()
                .any(|row| row.status == SessionStatus::Working);

        let verified_herdr = |id: &str| match &trusted_session_targets {
            TrustedSessionTargets::Unknown => None,
            TrustedSessionTargets::Complete(targets) => targets
                .iter()
                .find(|target| target.conversation_id == id)
                .and_then(|target| target.herdr.clone()),
        };
        for row in &mut sessions {
            row.herdr_target = verified_herdr(&row.conversation_id);
        }
        if let Some(detail) = &mut detail {
            detail.summary.herdr_target = verified_herdr(&detail.summary.conversation_id);
            for event in &mut detail.events {
                event.scope.runtime = None;
            }
        }
        let recent = self
            .store
            .recent_events()
            .cloned()
            .map(|mut event| {
                event.scope.runtime = None;
                event
            })
            .collect();

        RuntimeSnapshot {
            connection: self.connection,
            capabilities: self.store.capabilities().clone(),
            sessions,
            detail,
            recent,
            trusted_session_targets,
            protected_bridge_hosts: self.ownership.protected_bridge_hosts(),
            notch,
            has_working_activity,
            issues,
        }
    }
}

fn remember_newest(recent: &mut BTreeMap<String, i64>, id: &str, time: i64) {
    let entry = recent.entry(id.to_owned()).or_insert(time);
    *entry = (*entry).max(time);
}

pub fn suppressed(cutoffs: &Cutoffs, event: &Event) -> bool {
    event
        .scope
        .conversation_id
        .as_ref()
        .and_then(|id| cutoffs.get(id))
        .is_some_and(|cutoff| event.timestamp_ms() <= *cutoff)
}

fn bounded(text: &str, length: usize) -> bool {
    !text.is_empty() && text.len() <= length && !text.chars().any(char::is_control)
}

fn label(text: &str) -> bool {
    bounded(text, 128)
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_.:/-".contains(&byte))
}

fn replace_unless_label(text: &mut String, fallback: &str) {
    if !label(text) {
        *text = fallback.into();
    }
}

/// Drop free-form event bodies before they can reach the presence store,
/// AppKit, or disk. Scope, clocks, source identity and status are still useful.
pub(crate) fn sanitize(mut event: Event, now: i64) -> Option<Event> {
    if !bounded(&event.id, 512)
        || event.timestamp().len() > 64
        || !(0..=now.saturating_add(300_000)).contains(&event.timestamp_ms())
    {
        return None;
    }

    let scope = &mut event.scope;
    scope.agent_id.take_if(|text| !bounded(text, 512));
    scope.agent_name.take_if(|text| !bounded(text, 256));
    scope
        .cwd
        .take_if(|text| !bounded(text, 4096) || !text.starts_with('/'));
    scope.model.take_if(|text| !bounded(text, 256));
    scope.permission_mode.take_if(|text| !label(text));
    event.normalize_identity();
    let scope = &mut event.scope;
    if scope
        .conversation_id
        .as_deref()
        .is_some_and(|id| !valid_session_id(id))
    {
        return None;
    }
    scope.runtime.take_if(|runtime| !runtime.is_host_identity());
    if let Some(runtime) = &mut scope.runtime {
        runtime.herdr.take_if(|herdr| {
            !bounded(&herdr.socket_path, 4096)
                || !herdr.socket_path.starts_with('/')
                || !bounded(&herdr.pane_id, 256)
                || herdr
                    .workspace_id
                    .as_ref()
                    .is_some_and(|id| !bounded(id, 256))
                || herdr.tab_id.as_ref().is_some_and(|id| !bounded(id, 256))
        });
    }

    match &mut event.data {
        EventData::BridgeReady {
            log_file,
            sse_path,
            health_path,
            ..
        } => {
            log_file.clear();
            *sse_path = "/events".into();
            *health_path = "/health".into();
        }
        EventData::TurnStart {
            user_text_preview, ..
        } => *user_text_preview = None,
        EventData::AttentionRequested {
            hook_event_name,
            source,
            kind,
            tool_name,
            message,
        } => {
            replace_unless_label(hook_event_name, "Attention");
            replace_unless_label(source, "hook");
            if kind != "question" {
                *kind = "approval".into();
            }
            tool_name.take_if(|name| !label(name));
            *message = None;
        }
        EventData::TurnStop(stop) | EventData::TurnComplete(stop) => {
            replace_unless_label(&mut stop.hook_event_name, "Stop");
            replace_unless_label(&mut stop.source, "hook");
            stop.message = None;
        }
        EventData::ToolStart {
            tool_call_id,
            tool_name,
            arg_keys,
        } => {
            replace_unless_label(tool_name, "tool");
            tool_call_id.take_if(|id| !label(id));
            *arg_keys = Vec::new();
        }
        EventData::ToolEnd {
            tool_call_id,
            tool_name,
            status,
            ..
        } => {
            replace_unless_label(tool_name, "tool");
            replace_unless_label(status, "success");
            tool_call_id.take_if(|id| !label(id));
        }
        EventData::LlmStart { model, .. } => replace_unless_label(model, "model"),
        EventData::LlmEnd {
            model,
            stop_reason,
            error,
            ..
        } => {
            replace_unless_label(model, "model");
            stop_reason.take_if(|reason| !label(reason));
            if let Some(error) = error {
                error.message = "Provider request failed".into();
                replace_unless_label(&mut error.error_type, "provider_error");
            }
        }
        EventData::BridgeError { message, code } => {
            *message = "Bridge error".into();
            code.take_if(|code| !label(code));
        }
        EventData::ConversationOpen {
            reason,
            previous_conversation_id,
        } => {
            replace_unless_label(reason, "open");
            previous_conversation_id.take_if(|id| !valid_session_id(id));
        }
        EventData::ConversationClose { reason, .. } => replace_unless_label(reason, "closed"),
        EventData::CompactStart { trigger } | EventData::CompactEnd { trigger, .. } => {
            replace_unless_label(trigger, "compact");
        }
        EventData::TaskSnapshot(_) => {}
    }
    Some(event)
}

#[cfg(test)]
mod tests {
    use halo_core::bridge::{BridgeError, BridgeSnapshot};
    use halo_system::runtime_usage::{RuntimeUsageSnapshot, RuntimeUsageStatus};
    use serde_json::{Value, json};

    use super::*;

    fn event(id: &str, timestamp: &str, session: Option<&str>, kind: &str, data: Value) -> Event {
        serde_json::from_value(json!({
            "version": 2,
            "id": id,
            "timestamp": timestamp,
            "conversationId": session,
            "type": kind,
            "data": data,
        }))
        .unwrap()
    }

    fn apply_live(model: &mut Model, event: Event) {
        let at = event.timestamp_ms();
        model.apply(BridgeUpdate::Event(Box::new(event)), at);
    }

    #[test]
    fn reconnect_snapshot_keeps_unscoped_attention_after_deletion() {
        for current_live in [false, true] {
            let stop = json!({"hookEventName": "Stop", "source": "hook", "message": null});
            let complete = event(
                "scoped-stop",
                "2026-01-02T00:00:00Z",
                Some("finished"),
                "turn_complete",
                stop.clone(),
            );
            let previous = event(
                "old-stop",
                "2026-01-02T00:00:01Z",
                None,
                "turn_complete",
                stop.clone(),
            );
            let current = event(
                "new-stop",
                "2026-01-02T00:00:02Z",
                None,
                "turn_complete",
                stop,
            );
            let attention = event(
                "attention",
                "2026-01-02T00:00:03Z",
                None,
                "attention_requested",
                json!({
                    "hookEventName": "AskUserQuestion", "source": "tool", "kind": "question",
                    "toolName": "AskUserQuestion", "message": null,
                }),
            );
            let now = attention.timestamp_ms();

            let mut model = Model::default();
            model.apply(BridgeUpdate::Connection(BridgeConnection::Connected), now);
            apply_live(&mut model, complete);
            apply_live(&mut model, previous);
            model.apply(
                BridgeUpdate::Connection(BridgeConnection::Disconnected),
                now,
            );
            model.apply(BridgeUpdate::Connection(BridgeConnection::Connected), now);
            if current_live {
                apply_live(&mut model, current);
            }
            model.deleted.insert("finished".into(), now);
            model.rebuild(now);
            model.apply(
                BridgeUpdate::Snapshot(BridgeSnapshot {
                    recent: vec![attention],
                    capabilities: None,
                    rejected_events: 0,
                    replay_incomplete: false,
                }),
                now,
            );

            let snapshot = model.project(now, None, RuntimeIssues::default());
            assert!(snapshot.sessions.is_empty());
            if current_live {
                assert_eq!(model.store.presence().status, PresenceStatus::Closed);
            } else {
                assert_eq!(snapshot.notch.status, SessionStatus::Attention);
                assert_eq!(snapshot.notch.replay_id.as_deref(), Some("attention"));
            }
        }
    }

    #[test]
    fn session_ids_count_utf16_code_units() {
        assert!(valid_session_id(&"ก".repeat(2048)));
        assert!(!valid_session_id(&"ก".repeat(2049)));
        assert!(valid_session_id(&"🟢".repeat(1024)));
        assert!(!valid_session_id(&"🟢".repeat(1025)));
        for invalid in ["", "__proto__", "prototype", "constructor", "control\n"] {
            assert!(!valid_session_id(invalid));
        }
    }

    #[test]
    fn live_unscoped_question_outranks_hydrated_working_without_clearing_power() {
        let work = event(
            "working",
            "2026-01-02T00:00:00Z",
            Some("other-scope"),
            "turn_start",
            json!({"inputCount": 1}),
        );
        let question = event(
            "question",
            "2026-01-02T00:00:01Z",
            None,
            "attention_requested",
            json!({
                "hookEventName": "AskUserQuestion", "source": "tool", "kind": "question",
                "toolName": "AskUserQuestion", "message": "private synthetic question",
            }),
        );
        let now = question.timestamp_ms();
        let mut model = Model::default();
        model.apply(BridgeUpdate::Connection(BridgeConnection::Connected), now);
        model.apply(
            BridgeUpdate::Snapshot(BridgeSnapshot {
                recent: vec![work],
                capabilities: None,
                rejected_events: 0,
                replay_incomplete: false,
            }),
            now,
        );
        apply_live(&mut model, question);
        let snapshot = model.project(now, None, RuntimeIssues::default());
        assert_eq!(snapshot.notch.status, SessionStatus::Attention);
        assert_eq!(snapshot.notch.replay_id.as_deref(), Some("question"));
        assert!(snapshot.has_working_activity);
        assert!(
            !serde_json::to_string(&snapshot.recent)
                .unwrap()
                .contains("private synthetic question")
        );
    }

    #[test]
    fn a_clean_snapshot_recovers_timeout_but_not_a_gap_in_the_live_stream() {
        let live: Event = serde_json::from_value(json!({
            "version": 2, "id": "fresh-after-snapshot-delay", "timestamp": "2026-01-02T00:00:00Z",
            "conversationId": "fixture-session", "cwd": "/tmp/workspace-fixture",
            "runtime": {"sourcePid": 42, "sourceStartedAtMs": 1_700_000_000_000i64, "sourceKind": "codexHost"},
            "type": "turn_start", "data": {"inputCount": 1},
        })).unwrap();
        let at = live.timestamp_ms();
        for (warning, recovers) in [
            (BridgeError::Timeout.to_string(), true),
            ("Received malformed Agent Halo SSE event".into(), false),
        ] {
            for live_first in [true, false] {
                let mut model = Model::default();
                model.apply(BridgeUpdate::Connection(BridgeConnection::Connected), at);
                model.apply(BridgeUpdate::Warning(warning.clone()), at);
                assert_eq!(
                    model
                        .project(at, None, RuntimeIssues::default())
                        .trusted_session_targets,
                    TrustedSessionTargets::Unknown
                );
                if live_first {
                    apply_live(&mut model, live.clone());
                }
                let replay = if live_first {
                    vec![live.clone()]
                } else {
                    vec![]
                };
                model.apply(
                    BridgeUpdate::Snapshot(BridgeSnapshot {
                        recent: replay,
                        capabilities: None,
                        rejected_events: 0,
                        replay_incomplete: false,
                    }),
                    at,
                );
                if !live_first {
                    apply_live(&mut model, live.clone());
                }
                let target = model.ownership.sampling_targets().next().unwrap().clone();
                model.ownership.record(
                    &target,
                    &RuntimeUsageSnapshot {
                        conversation_id: target.identity.conversation_id.clone(),
                        process_id: target.identity.process_id,
                        process_start_time_ms: Some(target.identity.source_started_at_ms),
                        cwd: Some(target.cwd.clone()),
                        sampled_at_ms: at as u64,
                        status: RuntimeUsageStatus::Ok,
                        error: None,
                        host: None,
                        children: None,
                    },
                    std::time::Instant::now(),
                );
                let snapshot = model.project(at, None, RuntimeIssues::default());
                assert_eq!(
                    snapshot.trusted_session_target("fixture-session").is_some(),
                    recovers,
                    "{warning}, live first: {live_first}"
                );
            }
        }
    }

    #[test]
    fn malformed_runtime_closes_ownership_in_snapshot_and_live_activity() {
        for replay in [false, true] {
            let valid_activity = |id: &str| {
                json!({
                    "version": 2, "id": id, "timestamp": "2026-01-02T00:00:00Z",
                    "conversationId": "fixture-session", "cwd": "/tmp/workspace-fixture",
                    "type": "turn_start", "data": {"inputCount": 1},
                })
            };
            let healthy = valid_activity("activity-only");
            let mut malformed = valid_activity("incomplete-host");
            malformed["runtime"] = json!({"sourcePid": 42});
            let at = halo_core::protocol::parse_timestamp_ms("2026-01-02T00:00:00Z").unwrap();
            let mut model = Model::default();
            model.apply(BridgeUpdate::Connection(BridgeConnection::Connected), at);
            let decode_snapshot = |event: Value| {
                BridgeSnapshot::decode(
                    &serde_json::to_vec(&json!({"ok": true, "recent": [event]})).unwrap(),
                )
                .unwrap()
            };
            model.apply(BridgeUpdate::Snapshot(decode_snapshot(healthy.clone())), at);
            assert_eq!(
                model
                    .project(at, None, RuntimeIssues::default())
                    .trusted_session_targets,
                TrustedSessionTargets::Complete(vec![])
            );

            if replay {
                model.apply(BridgeUpdate::Snapshot(decode_snapshot(malformed)), at);
            } else {
                apply_live(&mut model, serde_json::from_value(malformed).unwrap());
            }
            let snapshot = model.project(at, None, RuntimeIssues::default());
            assert_eq!(
                snapshot.trusted_session_targets,
                TrustedSessionTargets::Unknown
            );
            assert_eq!(snapshot.sessions[0].status, SessionStatus::Working);
            assert!(snapshot.has_working_activity);
            assert!(model.sampling_targets(at).is_empty());

            model.apply(BridgeUpdate::Connection(BridgeConnection::Disconnected), at);
            model.apply(BridgeUpdate::Connection(BridgeConnection::Connected), at);
            model.apply(BridgeUpdate::Snapshot(decode_snapshot(healthy)), at);
            assert_eq!(
                model
                    .project(at, None, RuntimeIssues::default())
                    .trusted_session_targets,
                TrustedSessionTargets::Complete(vec![])
            );
        }
    }
}
