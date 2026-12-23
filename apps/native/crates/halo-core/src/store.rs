//! Merge live, snapshot, and persisted activity and project it at a supplied time.

use std::{
    cmp::Reverse,
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    sync::Arc,
};

use serde::Serialize;

use crate::{
    liveness::{LivenessTarget, LivenessTracker, MAX_LIVENESS_TARGETS},
    presence::{
        DONE_SIGNAL_MS, Presence, PresenceStatus, PresenceView, STALE_AFTER_MS, SessionStatus,
    },
    protocol::{BridgeCapabilities, Event, EventType},
    sessions::{
        Activity, ActivityKind, EPOCH, MAX_RECENT_EVENTS, MAX_SESSION_EVENTS, SessionDetail,
        SessionSummary, herdr_target, project_name, shorten_path, summarize_session,
        usable_workspace,
    },
};

// A bridge snapshot holds up to 500 events. Keep a replay window larger than
// that and fold older activity into a reducer checkpoint.
const REPLAY_LIMIT: usize = 1024;
const TASK_ID_LIMIT: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Origin {
    History,
    Snapshot,
    Live,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Order {
    timestamp_ms: i64,
    origin: Origin,
    ordinal: u64,
}

#[derive(Debug, Clone)]
struct ObservedEvent {
    order: Order,
    event: Arc<Event>,
    seen_live: bool,
}

#[derive(Debug, Default)]
struct SessionEvents {
    activity: Vec<ObservedEvent>,
    tasks: Option<ObservedEvent>,
    task_ids: VecDeque<Arc<str>>,
}

impl SessionEvents {
    fn insert(&mut self, entry: ObservedEvent) {
        if entry.event.is_task_snapshot() {
            if self.task_ids.iter().any(|id| id.as_ref() == entry.event.id) {
                return;
            }
            self.task_ids.push_back(entry.event.id.as_str().into());
            if self.task_ids.len() > TASK_ID_LIMIT {
                self.task_ids.pop_front();
            }
            if self
                .tasks
                .as_ref()
                .is_none_or(|old| old.event.id != entry.event.id && old.order < entry.order)
            {
                self.tasks = Some(entry);
            }
            return;
        }
        if let Some(index) = self
            .activity
            .iter()
            .position(|old| old.event.id == entry.event.id)
        {
            if entry.order.origin != Origin::Live {
                return;
            }
            self.activity.remove(index);
        }
        let index = self.activity.partition_point(|old| old.order > entry.order);
        if index < MAX_SESSION_EVENTS {
            self.activity.insert(index, entry);
            self.activity.truncate(MAX_SESSION_EVENTS);
        }
    }

    fn events(&self) -> impl Iterator<Item = &Event> + Clone {
        self.activity.iter().map(|entry| entry.event.as_ref())
    }
}

#[derive(Debug, Default)]
pub struct PresenceStore {
    sessions: BTreeMap<String, SessionEvents>,
    replay: Vec<ObservedEvent>,
    replay_ids: HashSet<Arc<str>>,
    checkpoint_order: Option<Order>,
    checkpoint: Presence,
    presence: Presence,
    last_live_event: Option<ObservedEvent>,
    ordinal: u64,
    live_since_snapshot_started: bool,
    snapshot_order: HashMap<String, u64>,
    capabilities: BridgeCapabilities,
    liveness: LivenessTracker,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PresenceProjection {
    pub presence: Presence,
    pub view: PresenceView,
    pub sessions: Vec<SessionSummary>,
    pub ambient_status: SessionStatus,
    pub ambient_activity: ActivityKind,
    pub ambient_conversation_id: Option<String>,
    pub has_working_activity: bool,
}

impl PresenceStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn capabilities(&self) -> &BridgeCapabilities {
        &self.capabilities
    }

    pub fn presence(&self) -> &Presence {
        &self.presence
    }

    pub fn liveness(&self) -> &LivenessTracker {
        &self.liveness
    }

    pub fn liveness_mut(&mut self) -> &mut LivenessTracker {
        &mut self.liveness
    }

    pub fn last_live_event(&self) -> Option<&Event> {
        self.last_live_event
            .as_ref()
            .map(|entry| entry.event.as_ref())
    }

    pub fn recent_events(&self) -> impl Iterator<Item = &Event> {
        self.replay
            .iter()
            .rev()
            .take(MAX_RECENT_EVENTS)
            .map(|entry| entry.event.as_ref())
    }

    pub fn session_activity(&self, conversation_id: &str) -> impl Iterator<Item = &Event> + Clone {
        self.sessions
            .get(conversation_id)
            .into_iter()
            .flat_map(SessionEvents::events)
    }

    /// Restore persisted sessions in oldest-first order within each session.
    /// Persisted activity does not claim that a bridge is currently connected.
    pub fn import_history(&mut self, events: impl IntoIterator<Item = Event>) {
        self.merge(events, Origin::History, false);
    }

    /// Export the bounded registry, retaining a task observation separately
    /// from each session's activity budget.
    pub fn history(&self) -> impl Iterator<Item = &Event> {
        self.sessions.values().flat_map(|events| {
            events
                .activity
                .iter()
                .rev()
                .chain(events.tasks.iter())
                .map(|entry| entry.event.as_ref())
        })
    }

    /// Start a hydration window. When live delivery races hydration, the
    /// stream supplies presence and recent activity. The snapshot can still
    /// establish the order of already-live events with the same timestamp.
    pub fn begin_snapshot(&mut self) {
        self.live_since_snapshot_started = false;
    }

    /// Merge the bridge's oldest-first replay. A snapshot that raced live
    /// delivery still backfills session history and refreshes capabilities.
    pub fn apply_snapshot(
        &mut self,
        events: impl IntoIterator<Item = Event>,
        capabilities: Option<BridgeCapabilities>,
    ) {
        if let Some(capabilities) = capabilities {
            self.capabilities = capabilities;
        }
        let project_snapshot = !self.live_since_snapshot_started;
        self.merge(events, Origin::Snapshot, project_snapshot);
    }

    pub fn apply_live(&mut self, event: Event) {
        self.live_since_snapshot_started = true;
        self.merge([event], Origin::Live, true);
    }

    fn merge(
        &mut self,
        events: impl IntoIterator<Item = Event>,
        origin: Origin,
        project_events: bool,
    ) {
        let mut rebuild = false;
        let mut snapshot_order = HashMap::new();
        let mut tied_sessions = HashSet::new();
        let mut live_id = None;
        for mut event in events {
            event.normalize_identity();
            self.ordinal += 1;
            let order = Order {
                timestamp_ms: event.timestamp_ms(),
                origin,
                ordinal: self.ordinal,
            };
            if !event.is_task_snapshot() {
                if origin == Origin::Snapshot && snapshot_order.len() < REPLAY_LIMIT {
                    snapshot_order
                        .entry(event.id.clone())
                        .or_insert(order.ordinal);
                    tied_sessions.extend(event.scope.conversation_id.iter().cloned());
                }
                if origin == Origin::Live {
                    if self.snapshot_order.contains_key(&event.id) {
                        tied_sessions.extend(event.scope.conversation_id.iter().cloned());
                    }
                    live_id = Some(event.id.clone());
                }
            }
            if self.replay_ids.contains(event.id.as_str()) {
                if origin == Origin::Live
                    && !event.is_task_snapshot()
                    && let Some(known) = self
                        .replay
                        .iter_mut()
                        .find(|entry| entry.event.id == event.id)
                {
                    known.seen_live = true;
                }
                continue;
            }
            let entry = ObservedEvent {
                order,
                event: Arc::new(event),
                seen_live: origin == Origin::Live,
            };
            if let Some(id) = entry
                .event
                .scope
                .conversation_id
                .as_ref()
                .filter(|id| !id.is_empty())
            {
                self.sessions
                    .entry(id.clone())
                    .or_default()
                    .insert(entry.clone());
            }
            if !project_events
                || entry.event.is_task_snapshot()
                || self
                    .checkpoint_order
                    .is_some_and(|previous| order <= previous)
            {
                continue;
            }
            let index = self.replay.partition_point(|old| old.order < order);
            if index == self.replay.len() {
                self.presence.apply(&entry.event);
            } else {
                rebuild = true;
            }
            self.replay_ids.insert(entry.event.id.as_str().into());
            self.replay.insert(index, entry);
        }

        let use_live_ties = live_id
            .as_ref()
            .is_some_and(|id| self.snapshot_order.contains_key(id));
        let current_ties = if use_live_ties {
            &self.snapshot_order
        } else {
            &snapshot_order
        };
        for id in tied_sessions {
            if let Some(session) = self.sessions.get_mut(&id) {
                order_snapshot_ties(&mut session.activity, current_ties, true, |_| true);
            }
        }
        let replay_reordered = (origin == Origin::Snapshot || use_live_ties)
            && order_snapshot_ties(&mut self.replay, current_ties, false, |entry| {
                project_events || entry.seen_live
            });
        rebuild |= replay_reordered;
        if !snapshot_order.is_empty() {
            self.snapshot_order = snapshot_order;
        }

        let excess = self.replay.len().saturating_sub(REPLAY_LIMIT);
        for discarded in self.replay.drain(..excess) {
            self.replay_ids.remove(discarded.event.id.as_str());
            self.checkpoint.apply(&discarded.event);
            self.checkpoint_order = Some(discarded.order);
        }
        if rebuild {
            self.presence = self.checkpoint.clone();
            for entry in &self.replay {
                self.presence.apply(&entry.event);
            }
        }
        if let Some(latest) = self.replay.last().filter(|entry| {
            entry.seen_live && (replay_reordered || live_id.as_ref() == Some(&entry.event.id))
        }) {
            self.last_live_event = Some(latest.clone());
        }
    }

    fn summarize(
        &self,
        conversation_id: &str,
        now_ms: i64,
        home: Option<&str>,
    ) -> Option<SessionSummary> {
        if let Some(events) = self.sessions.get(conversation_id) {
            let task_event = events.tasks.as_ref().map(|entry| entry.event.as_ref());
            if let Some(summary) =
                summarize_session(conversation_id, events.events(), task_event, now_ms, home)
            {
                return Some(summary);
            }
        }
        if self.presence.conversation_id.as_deref() != Some(conversation_id)
            || conversation_id.is_empty()
        {
            return None;
        }
        let workspace_path = usable_workspace(self.presence.cwd.as_deref()).or_else(|| {
            self.session_activity(conversation_id)
                .find_map(|event| usable_workspace(event.scope.cwd.as_deref()))
        });
        let display_path = workspace_path.or(self.presence.cwd.as_deref());
        Some(SessionSummary {
            conversation_id: conversation_id.to_owned(),
            project: project_name(display_path),
            workspace: shorten_path(display_path, home),
            workspace_path: workspace_path.map(str::to_owned),
            model: self
                .presence
                .model
                .clone()
                .unwrap_or_else(|| "Letta".into()),
            activity: Activity {
                kind: ActivityKind::Session,
                label: "idle",
                detail: "idle".into(),
            },
            status: SessionStatus::Idle,
            last_activity_at: self
                .presence
                .last_event_at
                .clone()
                .unwrap_or_else(|| EPOCH.into()),
            last_activity_at_ms: self.presence.last_event_at_ms.unwrap_or_default(),
            herdr_target: self
                .session_activity(conversation_id)
                .find_map(herdr_target)
                .cloned(),
            tasks: None,
            tasks_observed_at: None,
        })
    }

    fn raw_sessions(&self, now_ms: i64, home: Option<&str>) -> Vec<SessionSummary> {
        let mut sessions: Vec<_> = self
            .sessions
            .keys()
            .filter_map(|id| self.summarize(id, now_ms, home))
            .collect();
        if let Some(id) = self.presence.conversation_id.as_deref()
            && !self.sessions.contains_key(id)
            && let Some(summary) = self.summarize(id, now_ms, home)
        {
            sessions.push(summary);
        }
        sessions.sort_by_key(|row| Reverse(row.last_activity_at_ms));
        sessions
    }

    fn liveness_target(&self, row: &SessionSummary) -> Option<LivenessTarget> {
        if !row.status.needs_liveness() {
            return None;
        }
        let (event, runtime) = self
            .session_activity(&row.conversation_id)
            .find_map(|event| {
                event
                    .scope
                    .runtime
                    .as_ref()
                    .filter(|runtime| runtime.is_host_identity())
                    .map(|runtime| (event, runtime))
            })?;
        LivenessTarget::new(row, event, runtime)
    }

    /// Eligible exact process identities in descending activity order. The app
    /// can sample these every five seconds and submit read-only observations.
    pub fn liveness_targets(&self, now_ms: i64) -> Vec<LivenessTarget> {
        self.raw_sessions(now_ms, None)
            .iter()
            .filter_map(|row| self.liveness_target(row))
            .filter(|target| !self.liveness.is_ended(&target.identity))
            .take(MAX_LIVENESS_TARGETS)
            .collect()
    }

    fn reconcile(&self, row: &mut SessionSummary) {
        if self
            .liveness_target(row)
            .is_some_and(|target| self.liveness.is_ended(&target.identity))
        {
            row.status = SessionStatus::Inactive;
        }
    }

    pub fn session_detail(
        &self,
        id: &str,
        now_ms: i64,
        home: Option<&str>,
    ) -> Option<SessionDetail> {
        let mut summary = self.summarize(id, now_ms, home)?;
        self.reconcile(&mut summary);
        let activity = self.session_activity(id);
        let latest = activity.clone().next();
        let current = self.presence.conversation_id.as_deref() == Some(id);
        let scope = latest.map(|event| &event.scope);
        let (agent_name, cwd, model, permission_mode) = if current {
            (
                self.presence.agent_name.as_deref(),
                self.presence.cwd.as_deref(),
                self.presence.model.as_deref(),
                self.presence.permission_mode.as_deref(),
            )
        } else {
            (
                scope.and_then(|scope| scope.agent_name.as_deref()),
                scope.and_then(|scope| scope.cwd.as_deref()),
                scope.and_then(|scope| scope.model.as_deref()),
                scope.and_then(|scope| scope.permission_mode.as_deref()),
            )
        };
        Some(SessionDetail {
            agent_name: agent_name.unwrap_or("Mahiro Code").into(),
            cwd: summary
                .workspace_path
                .as_deref()
                .or(cwd)
                .unwrap_or("No workspace")
                .into(),
            model: model.unwrap_or("Letta Code").into(),
            permission_mode: permission_mode.unwrap_or("—").into(),
            events: activity.cloned().collect(),
            summary,
        })
    }

    pub fn project(&self, now_ms: i64, home: Option<&str>) -> PresenceProjection {
        let mut sessions = self.raw_sessions(now_ms, home);
        for row in &mut sessions {
            self.reconcile(row);
        }
        let view = self.presence.view(now_ms, STALE_AFTER_MS);
        let live_unscoped_event = self
            .replay
            .last()
            .filter(|entry| entry.seen_live && entry.event.scope.conversation_id.is_none())
            .map(|entry| entry.event.as_ref());
        let unscoped_attention_at = live_unscoped_event
            .filter(|event| event.event_type() == EventType::AttentionRequested)
            .map(Event::timestamp_ms);
        let ambient_row = sessions
            .iter()
            .find(|row| row.status == SessionStatus::Attention)
            .or_else(|| {
                sessions.iter().find(|row| {
                    row.status == SessionStatus::Error
                        && now_ms.saturating_sub(row.last_activity_at_ms) <= STALE_AFTER_MS
                })
            })
            .or_else(|| {
                sessions
                    .iter()
                    .find(|row| row.status == SessionStatus::Working)
            })
            .or_else(|| {
                sessions.iter().find(|row| {
                    row.status == SessionStatus::Done
                        && now_ms.saturating_sub(row.last_activity_at_ms) <= DONE_SIGNAL_MS
                })
            })
            .filter(|row| {
                row.status != SessionStatus::Working
                    || !unscoped_attention_at.is_some_and(|at| row.last_activity_at_ms < at)
            });
        // A scoped inactive session must not be made active again by the
        // protocol fallback after its OS identity has been tombstoned.
        let fallback = if view.is_stale
            || self.presence.conversation_id.as_ref().is_some_and(|id| {
                sessions
                    .iter()
                    .any(|row| &row.conversation_id == id && row.status == SessionStatus::Inactive)
            }) {
            SessionStatus::Idle
        } else {
            match self.presence.status {
                PresenceStatus::Thinking | PresenceStatus::ToolRunning => SessionStatus::Working,
                PresenceStatus::Attention => SessionStatus::Attention,
                PresenceStatus::Error if view.stale_for_ms <= STALE_AFTER_MS => {
                    SessionStatus::Error
                }
                _ => SessionStatus::Idle,
            }
        };
        let unscoped_done = live_unscoped_event.is_some_and(|event| {
            matches!(
                event.event_type(),
                EventType::TurnStop | EventType::TurnComplete
            ) && now_ms.saturating_sub(event.timestamp_ms()) <= DONE_SIGNAL_MS
        });
        let ambient_status = ambient_row.map_or(
            if unscoped_done {
                SessionStatus::Done
            } else {
                fallback
            },
            |row| row.status,
        );
        let ambient_activity = ambient_row.map_or_else(
            || match ambient_status {
                SessionStatus::Attention => ActivityKind::Attention,
                SessionStatus::Done => ActivityKind::Done,
                SessionStatus::Error => ActivityKind::Error,
                SessionStatus::Working if self.presence.status == PresenceStatus::Thinking => {
                    ActivityKind::Thinking
                }
                _ => ActivityKind::Session,
            },
            |row| row.activity.kind,
        );
        PresenceProjection {
            presence: self.presence.clone(),
            view,
            ambient_status,
            ambient_activity,
            ambient_conversation_id: ambient_row.map(|row| row.conversation_id.clone()),
            has_working_activity: fallback == SessionStatus::Working
                || sessions
                    .iter()
                    .any(|row| row.status == SessionStatus::Working),
            sessions,
        }
    }
}

// Reorder only events of the same reported time that the bridge listed
// together. Unlisted events keep their existing positions in the bucket.
fn order_snapshot_ties(
    entries: &mut [ObservedEvent],
    snapshot_order: &HashMap<String, u64>,
    newest_first: bool,
    eligible: impl Fn(&ObservedEvent) -> bool,
) -> bool {
    let mut changed = false;
    for bucket in entries.chunk_by_mut(|a, b| a.order.timestamp_ms == b.order.timestamp_ms) {
        if bucket.len() < 2 {
            continue;
        }
        let mut listed: Vec<_> = bucket
            .iter()
            .enumerate()
            .filter(|(_, entry)| eligible(entry))
            .filter_map(|(index, entry)| {
                snapshot_order
                    .get(&entry.event.id)
                    .map(|order| (index, *order))
            })
            .collect();
        if newest_first {
            listed.reverse();
        }
        if listed.is_sorted_by_key(|(_, order)| *order) {
            continue;
        }
        let mut canonical = listed.clone();
        canonical.sort_by_key(|(_, order)| *order);
        let events: Vec<_> = canonical
            .into_iter()
            .map(|(index, _)| (bucket[index].event.clone(), bucket[index].seen_live))
            .collect();
        for ((index, _), (event, seen_live)) in listed.into_iter().zip(events) {
            bucket[index].event = event;
            bucket[index].seen_live = seen_live;
        }
        changed = true;
    }
    changed
}
