use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};

const LEGACY_WINDOW: Duration = Duration::from_secs(5);
const COMPLETED_WINDOW: Duration = Duration::from_secs(15);
const HOOK_WINDOW: Duration = Duration::from_secs(60);
const ACTIVE_WINDOW: Duration = Duration::from_secs(30 * 60);

#[derive(Clone, Default)]
pub(crate) struct Scope {
    pub agent_id: Option<String>,
    pub agent_name: Option<String>,
    pub conversation_id: Option<String>,
    pub cwd: Option<String>,
    pub model: Option<String>,
    pub permission_mode: Option<String>,
    pub runtime: Value,
}

impl Scope {
    fn from_event(event: &Value) -> Self {
        Self {
            agent_id: owned_str(&event["agentId"]),
            agent_name: owned_str(&event["agentName"]),
            conversation_id: owned_str(&event["conversationId"]),
            cwd: owned_str(&event["cwd"]),
            model: owned_str(&event["model"]),
            permission_mode: owned_str(&event["permissionMode"]),
            runtime: event["runtime"]
                .as_object()
                .map_or(Value::Null, |value| json!(value)),
        }
    }

    pub(crate) fn event(self, kind: &str, data: Value) -> Value {
        json!({
            "version": 2,
            "id": uuid::Uuid::new_v4().to_string(),
            "type": kind,
            "timestamp": timestamp(),
            "agentId": self.agent_id,
            "agentName": self.agent_name,
            "conversationId": self.conversation_id,
            "cwd": self.cwd,
            "model": self.model,
            "permissionMode": self.permission_mode,
            "runtime": self.runtime,
            "data": data
        })
    }
}

pub(crate) fn timestamp() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn owned_str(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn normalize_conversation(scope: &mut Scope) {
    if scope.conversation_id.as_deref() == Some("default") {
        let id = scope
            .agent_id
            .as_ref()
            .map(|agent| format!("agent:{agent}"))
            .or_else(|| scope.cwd.as_ref().map(|cwd| format!("workspace:{cwd}")));
        scope.conversation_id = id;
    }
}

pub(crate) fn normalize_ingest(event: &mut Value) {
    if event["conversationId"] == "default" {
        let mut scope = Scope::from_event(event);
        normalize_conversation(&mut scope);
        event["conversationId"] = json!(scope.conversation_id);
    }
}

struct Record {
    scope: Scope,
    seen_at: Instant,
}

#[derive(Default)]
pub(crate) struct Tracker {
    active: HashMap<String, Record>,
    active_by_cwd: HashMap<String, HashSet<String>>,
    completed: HashMap<String, HashMap<String, Record>>,
    completion_at: HashMap<String, Instant>,
    hook_ids: HashMap<String, Instant>,
    legacy: HashMap<(HookSignal, Option<String>, Option<String>), Instant>,
    relayed_at: HashMap<HookSignal, Instant>,
    next_cleanup: Option<Instant>,
}

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
pub(crate) enum HookSignal {
    Stop,
    Attention,
}

impl HookSignal {
    pub(crate) fn kind(self) -> &'static str {
        match self {
            Self::Stop => "turn_complete",
            Self::Attention => "attention_requested",
        }
    }
}

impl Tracker {
    fn cleanup(&mut self, now: Instant) {
        if self.next_cleanup.is_some_and(|next| now < next) {
            return;
        }
        self.next_cleanup = Some(now + Duration::from_secs(1));
        self.active
            .retain(|_, record| recent(now, record.seen_at, ACTIVE_WINDOW));
        self.active_by_cwd.retain(|_, ids| {
            ids.retain(|id| self.active.contains_key(id));
            !ids.is_empty()
        });
        self.completed.retain(|_, scopes| {
            scopes.retain(|_, record| recent(now, record.seen_at, COMPLETED_WINDOW));
            !scopes.is_empty()
        });
        self.completion_at
            .retain(|_, seen| recent(now, *seen, COMPLETED_WINDOW));
        self.hook_ids
            .retain(|_, seen| recent(now, *seen, HOOK_WINDOW));
        self.legacy
            .retain(|_, seen| recent(now, *seen, LEGACY_WINDOW));
    }

    pub(crate) fn remember(&mut self, event: &Value, now: Instant) {
        self.cleanup(now);
        let mut scope = Scope::from_event(event);
        let kind = event["type"].as_str().unwrap_or_default();
        let opens = matches!(
            kind,
            "turn_start" | "tool_start" | "compact_start" | "llm_start" | "attention_requested"
        );
        let closes = matches!(kind, "turn_complete" | "turn_stop" | "conversation_close")
            || (kind == "llm_end" && terminal_llm(&event["data"]));
        if !opens && !closes {
            return;
        }
        if let Some(previous) = scope
            .conversation_id
            .as_ref()
            .and_then(|id| self.active.get(id))
            .filter(|record| recent(now, record.seen_at, ACTIVE_WINDOW))
            .filter(|record| compatible(&scope, &record.scope))
        {
            // Partial updates may reuse the same conversation's metadata.
            merge_missing(&mut scope, &previous.scope);
            if event.get("runtime").is_none() {
                scope.runtime = previous.scope.runtime.clone();
            }
        }
        if let Some(cwd) = &scope.cwd {
            if kind == "turn_start" {
                self.completion_at.remove(cwd);
            } else if closes {
                self.completion_at.insert(cwd.clone(), now);
            }
        }
        if let Some(id) = scope.conversation_id.clone() {
            self.remove_active(&id);
            if closes {
                if let Some(cwd) = scope.cwd.clone() {
                    self.completed.entry(cwd).or_default().insert(
                        id,
                        Record {
                            scope,
                            seen_at: now,
                        },
                    );
                }
            } else {
                if let Some(cwd) = scope.cwd.clone() {
                    self.active_by_cwd
                        .entry(cwd)
                        .or_default()
                        .insert(id.clone());
                }
                self.active.insert(
                    id,
                    Record {
                        scope,
                        seen_at: now,
                    },
                );
            }
        }
    }

    fn remove_active(&mut self, id: &str) {
        if let Some(Record {
            scope: Scope { cwd: Some(cwd), .. },
            ..
        }) = self.active.remove(id)
            && let Some(ids) = self.active_by_cwd.get_mut(&cwd)
        {
            ids.remove(id);
            if ids.is_empty() {
                self.active_by_cwd.remove(&cwd);
            }
        }
    }

    fn hook_scope(&self, data: &Value, now: Instant) -> Scope {
        let mut requested = Scope::from_event(data);
        requested.cwd = requested
            .cwd
            .or_else(|| owned_str(&data["workingDirectory"]));
        requested.runtime = Value::Null;
        normalize_conversation(&mut requested);

        let find_unique = |records: &mut dyn Iterator<Item = &Record>, window| {
            let mut candidates = records
                .filter(|record| recent(now, record.seen_at, window))
                .filter(|record| compatible(&requested, &record.scope))
                .filter(|record| {
                    requested.agent_id.is_none() || requested.agent_id == record.scope.agent_id
                });
            let candidate = candidates.next()?;
            candidates.next().is_none().then(|| candidate.scope.clone())
        };
        let matched = if let Some(id) = &requested.conversation_id {
            find_unique(&mut self.active.get(id).into_iter(), ACTIVE_WINDOW)
        } else if let Some(cwd) = &requested.cwd {
            let mut active = self
                .active_by_cwd
                .get(cwd)
                .into_iter()
                .flatten()
                .filter_map(|id| self.active.get(id))
                .filter(|record| recent(now, record.seen_at, ACTIVE_WINDOW))
                .peekable();
            if active.peek().is_some() {
                find_unique(&mut active, ACTIVE_WINDOW)
            } else {
                let mut completed = self
                    .completed
                    .get(cwd)
                    .into_iter()
                    .flat_map(HashMap::values);
                find_unique(&mut completed, COMPLETED_WINDOW)
            }
        } else {
            find_unique(&mut self.active.values(), ACTIVE_WINDOW)
        };
        if let Some(scope) = matched {
            merge_missing(&mut requested, &scope);
            requested.runtime = scope.runtime;
        }
        requested
    }

    pub(crate) fn relay(
        &mut self,
        signal: HookSignal,
        data: &Value,
        now: Instant,
    ) -> Option<Value> {
        self.cleanup(now);
        let scope = self.hook_scope(data, now);
        let notification = data["hookEventName"] == "Notification";

        if signal == HookSignal::Attention
            && notification
            && scope
                .cwd
                .as_ref()
                .and_then(|cwd| self.completion_at.get(cwd))
                .is_some_and(|seen| recent(now, *seen, COMPLETED_WINDOW))
        {
            return None;
        }

        if let Some(hook_id) = owned_str(&data["hookId"]) {
            if self
                .hook_ids
                .get(&hook_id)
                .is_some_and(|seen| recent(now, *seen, HOOK_WINDOW))
            {
                return None;
            }
        } else {
            if self
                .relayed_at
                .get(&signal)
                .is_some_and(|seen| recent(now, *seen, LEGACY_WINDOW))
            {
                return None;
            }
            let key = (signal, scope.conversation_id.clone(), scope.cwd.clone());
            if let Some(seen) = self.legacy.get_mut(&key)
                && recent(now, *seen, LEGACY_WINDOW)
            {
                *seen = now;
                return None;
            }
        }
        let fallback = match signal {
            HookSignal::Stop => "Stop",
            HookSignal::Attention => "PermissionRequest",
        };
        let mut output = json!({
            "hookEventName": data["hookEventName"].as_str().unwrap_or(fallback),
            "source": data["source"].as_str().unwrap_or("hook"),
            "message": if signal == HookSignal::Stop { data["message"].as_str() } else { None },
        });
        if signal == HookSignal::Attention {
            output["kind"] = json!(if notification { "question" } else { "approval" });
            output["toolName"] = json!(data["toolName"].as_str());
        }
        Some(scope.event(signal.kind(), output))
    }

    pub(crate) fn record_delivery(
        &mut self,
        signal: HookSignal,
        data: &Value,
        event: &Value,
        now: Instant,
    ) {
        if let Some(hook_id) = owned_str(&data["hookId"]) {
            self.hook_ids.insert(hook_id, now);
            self.relayed_at.insert(signal, now);
        } else {
            let key = (
                signal,
                owned_str(&event["conversationId"]),
                owned_str(&event["cwd"]),
            );
            self.legacy.insert(key, now);
        }
    }
}

fn recent(now: Instant, seen_at: Instant, window: Duration) -> bool {
    now.duration_since(seen_at) <= window
}

fn compatible(left: &Scope, right: &Scope) -> bool {
    fn agrees(left: &Option<String>, right: &Option<String>) -> bool {
        left.as_ref()
            .zip(right.as_ref())
            .is_none_or(|(left, right)| left == right)
    }
    agrees(&left.agent_id, &right.agent_id) && agrees(&left.cwd, &right.cwd)
}

fn merge_missing(target: &mut Scope, fallback: &Scope) {
    fn fill(target: &mut Option<String>, fallback: &Option<String>) {
        if target.is_none() {
            target.clone_from(fallback);
        }
    }
    fill(&mut target.agent_id, &fallback.agent_id);
    fill(&mut target.agent_name, &fallback.agent_name);
    fill(&mut target.conversation_id, &fallback.conversation_id);
    fill(&mut target.cwd, &fallback.cwd);
    fill(&mut target.model, &fallback.model);
    fill(&mut target.permission_mode, &fallback.permission_mode);
}

fn terminal_llm(data: &Value) -> bool {
    let reason = data["stopReason"]
        .as_str()
        .unwrap_or_default()
        .to_ascii_lowercase();
    ["end", "stop", "done", "complete"]
        .iter()
        .any(|marker| reason.contains(marker))
        || truthy(&data["error"])
}

pub(crate) fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(value) => value.as_f64() != Some(0.0),
        Value::String(value) => !value.is_empty(),
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn publish(tracker: &mut Tracker, kind: &str, id: &str, cwd: &str, now: Instant) {
        tracker.remember(
            &json!({
                "type": kind, "conversationId": id, "agentId": "a", "cwd": cwd,
                "runtime": {"sourcePid": 12},
            }),
            now,
        );
    }

    fn deliver(
        tracker: &mut Tracker,
        signal: HookSignal,
        data: Value,
        now: Instant,
    ) -> Option<Value> {
        let event = tracker.relay(signal, &data, now)?;
        tracker.record_delivery(signal, &data, &event, now);
        Some(event)
    }

    #[test]
    fn expires_scopes_and_deduplication_at_exact_windows() {
        let now = Instant::now();
        let mut tracker = Tracker::default();
        publish(&mut tracker, "turn_start", "first", "/one", now);
        assert_eq!(
            tracker
                .hook_scope(&json!({"cwd": "/one"}), now + ACTIVE_WINDOW)
                .conversation_id
                .as_deref(),
            Some("first")
        );
        assert_eq!(
            tracker
                .hook_scope(
                    &json!({"cwd": "/one"}),
                    now + ACTIVE_WINDOW + Duration::from_millis(1)
                )
                .conversation_id,
            None
        );
        publish(&mut tracker, "turn_complete", "first", "/one", now);
        assert_eq!(
            tracker
                .hook_scope(&json!({"cwd": "/one"}), now + COMPLETED_WINDOW)
                .conversation_id
                .as_deref(),
            Some("first")
        );
        assert_eq!(
            tracker
                .hook_scope(
                    &json!({"cwd": "/one"}),
                    now + COMPLETED_WINDOW + Duration::from_millis(1)
                )
                .conversation_id,
            None
        );

        let hook = json!({"hookId": "relay"});
        assert!(deliver(&mut tracker, HookSignal::Stop, hook.clone(), now).is_some());
        assert!(
            deliver(
                &mut tracker,
                HookSignal::Attention,
                hook.clone(),
                now + HOOK_WINDOW
            )
            .is_none()
        );
        assert!(
            deliver(
                &mut tracker,
                HookSignal::Attention,
                hook,
                now + HOOK_WINDOW + Duration::from_millis(1)
            )
            .is_some()
        );
    }

    #[test]
    fn legacy_signal_debounces_without_suppressing_distinct_relay_ids() {
        let now = Instant::now();
        let mut tracker = Tracker::default();
        let details = json!({"cwd": "/one"});
        assert!(deliver(&mut tracker, HookSignal::Stop, details.clone(), now).is_some());
        assert!(
            deliver(
                &mut tracker,
                HookSignal::Stop,
                details.clone(),
                now + LEGACY_WINDOW
            )
            .is_none()
        );
        assert!(
            deliver(
                &mut tracker,
                HookSignal::Stop,
                json!({"cwd": "/one", "hookId": "fresh"}),
                now
            )
            .is_some()
        );
        assert!(
            deliver(
                &mut tracker,
                HookSignal::Stop,
                json!({"cwd": "/one", "hookId": "other"}),
                now
            )
            .is_some()
        );
        assert!(
            deliver(
                &mut tracker,
                HookSignal::Stop,
                details,
                now + LEGACY_WINDOW + Duration::from_millis(1)
            )
            .is_none()
        );
    }

    #[test]
    fn new_turn_moves_cwd_index_without_borrowing_previous_scope() {
        let now = Instant::now();
        let mut tracker = Tracker::default();
        publish(&mut tracker, "turn_start", "first", "/one", now);
        tracker.remember(
            &json!({"type": "turn_start", "conversationId": "first", "cwd": "/two"}),
            now,
        );
        assert_eq!(
            tracker
                .hook_scope(&json!({"cwd": "/one"}), now)
                .conversation_id,
            None
        );
        let scope = tracker.hook_scope(&json!({"cwd": "/two"}), now);
        assert_eq!(scope.conversation_id.as_deref(), Some("first"));
        assert_eq!(scope.runtime, Value::Null);
        let scope = tracker.hook_scope(&json!({"cwd": "/one", "conversationId": "first"}), now);
        assert_eq!(scope.cwd.as_deref(), Some("/one"));
        assert_eq!(scope.runtime, Value::Null);
    }
}
