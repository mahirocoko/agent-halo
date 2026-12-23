//! Protocol presence and desktop session expiry use the consumer's clock.

use serde::Serialize;

use crate::protocol::{Event, EventData, EventType};

pub const STALE_AFTER_MS: i64 = 30_000;
pub const TRANSITION_STALE_AFTER_MS: i64 = 120_000;
pub const LLM_STALE_AFTER_MS: i64 = 600_000;
pub const TOOL_STALE_AFTER_MS: i64 = 1_800_000;
pub const COMPACT_STALE_AFTER_MS: i64 = 600_000;
pub const DONE_SIGNAL_MS: i64 = 8_000;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum PresenceStatus {
    #[default]
    Offline,
    Idle,
    Thinking,
    ToolRunning,
    Attention,
    Closed,
    Error,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Presence {
    pub status: PresenceStatus,
    pub agent_id: Option<String>,
    pub agent_name: Option<String>,
    pub conversation_id: Option<String>,
    pub cwd: Option<String>,
    pub model: Option<String>,
    pub permission_mode: Option<String>,
    pub active_tool_name: Option<String>,
    pub last_event_type: Option<EventType>,
    pub last_event_at: Option<String>,
    pub last_event_at_ms: Option<i64>,
    pub message_count: Option<u64>,
    pub tool_call_count: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PresenceView {
    pub status: PresenceViewStatus,
    pub label: String,
    pub is_stale: bool,
    pub stale_for_ms: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum PresenceViewStatus {
    Offline,
    Idle,
    Thinking,
    ToolRunning,
    Attention,
    Closed,
    Error,
    Stale,
}

pub(crate) fn terminal_stop(reason: &str) -> bool {
    ["end", "stop", "done", "complete"]
        .iter()
        .any(|word| reason.contains(word))
}

impl Presence {
    /// Apply a single event in stream order. Use the store to merge unordered
    /// snapshot and stream inputs before applying these transitions.
    pub fn apply(&mut self, event: &Event) {
        if event.is_task_snapshot() {
            return;
        }
        use EventData::*;
        use PresenceStatus::*;

        let had_conversation = self
            .conversation_id
            .as_ref()
            .is_some_and(|id| !id.is_empty());
        let scope = &event.scope;
        inherit(&mut self.agent_id, &scope.agent_id);
        inherit(&mut self.agent_name, &scope.agent_name);
        inherit(&mut self.conversation_id, &scope.conversation_id);
        inherit(&mut self.cwd, &scope.cwd);
        inherit(&mut self.model, &scope.model);
        inherit(&mut self.permission_mode, &scope.permission_mode);
        self.last_event_type = Some(event.event_type());
        self.last_event_at = Some(event.timestamp().to_owned());
        self.last_event_at_ms = Some(event.timestamp_ms());

        let (status, tool) = match &event.data {
            BridgeReady { .. } => {
                if !had_conversation {
                    self.status = Idle;
                }
                return;
            }
            ConversationOpen { .. } => {
                self.message_count = None;
                self.tool_call_count = None;
                (Idle, None)
            }
            ConversationClose {
                message_count,
                tool_call_count,
                ..
            } => {
                self.message_count = *message_count;
                self.tool_call_count = *tool_call_count;
                (Closed, None)
            }
            TurnStart { .. } | LlmStart { .. } | CompactEnd { .. } => (Thinking, None),
            CompactStart { .. } => (ToolRunning, Some("compact".into())),
            TurnStop(_) | TurnComplete(_) => {
                self.conversation_id.clone_from(&scope.conversation_id);
                (Closed, None)
            }
            AttentionRequested { tool_name, .. } => {
                self.conversation_id.clone_from(&scope.conversation_id);
                (Attention, tool_name.clone())
            }
            ToolStart { tool_name, .. } => (ToolRunning, Some(tool_name.clone())),
            ToolEnd { status, .. } => (if status == "error" { Error } else { Thinking }, None),
            LlmEnd {
                stop_reason, error, ..
            } => {
                let reason = stop_reason.as_deref().unwrap_or_default().to_lowercase();
                let status =
                    if error.is_some() || reason.contains("error") || reason.contains("fail") {
                        Error
                    } else if terminal_stop(&reason) {
                        Closed
                    } else {
                        Thinking
                    };
                (status, None)
            }
            BridgeError { .. } => (Error, None),
            TaskSnapshot(_) => unreachable!("task snapshots are filtered before reduction"),
        };
        self.status = status;
        self.active_tool_name = tool;
    }

    pub fn view(&self, now_ms: i64, stale_after_ms: i64) -> PresenceView {
        use PresenceStatus::*;
        let stale_for_ms = self
            .last_event_at_ms
            .map_or(0, |at| now_ms.saturating_sub(at).max(0));
        let is_stale =
            matches!(self.status, Thinking | ToolRunning) && stale_for_ms > stale_after_ms;
        let (status, label) = if is_stale {
            (PresenceViewStatus::Stale, "stale".into())
        } else {
            match self.status {
                ToolRunning => (
                    PresenceViewStatus::ToolRunning,
                    self.active_tool_name
                        .as_ref()
                        .filter(|name| !name.is_empty())
                        .map_or_else(|| "tool-running".into(), |name| format!("tool: {name}")),
                ),
                Offline => (PresenceViewStatus::Offline, "offline".into()),
                Idle => (PresenceViewStatus::Idle, "idle".into()),
                Thinking => (PresenceViewStatus::Thinking, "thinking".into()),
                Attention => (PresenceViewStatus::Attention, "needs input".into()),
                Closed => (PresenceViewStatus::Closed, "closed".into()),
                Error => (PresenceViewStatus::Error, "error".into()),
            }
        };
        PresenceView {
            status,
            label,
            is_stale,
            stale_for_ms,
        }
    }
}

fn inherit(current: &mut Option<String>, incoming: &Option<String>) {
    if incoming.is_some() {
        current.clone_from(incoming);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionStatus {
    Inactive,
    Idle,
    Done,
    Working,
    Error,
    Attention,
}

impl SessionStatus {
    pub fn needs_liveness(self) -> bool {
        matches!(self, Self::Working | Self::Attention)
    }
}

pub fn stale_after_ms_for_event(event_type: EventType) -> i64 {
    match event_type {
        EventType::LlmStart => LLM_STALE_AFTER_MS,
        EventType::ToolStart => TOOL_STALE_AFTER_MS,
        EventType::CompactStart => COMPACT_STALE_AFTER_MS,
        EventType::TurnStart
        | EventType::ToolEnd
        | EventType::CompactEnd
        | EventType::LlmEnd
        | EventType::BridgeError => TRANSITION_STALE_AFTER_MS,
        _ => STALE_AFTER_MS,
    }
}

pub fn event_session_status(event: &Event, now_ms: i64) -> SessionStatus {
    use EventData::*;
    use SessionStatus::*;
    let expired =
        now_ms.saturating_sub(event.timestamp_ms()) > stale_after_ms_for_event(event.event_type());
    match &event.data {
        ConversationClose { .. } | TurnStop(_) | TurnComplete(_) => Done,
        AttentionRequested { .. } => Attention,
        BridgeReady { .. } | ConversationOpen { .. } | TaskSnapshot(_) => Idle,
        LlmEnd { stop_reason, .. }
            if terminal_stop(&stop_reason.as_deref().unwrap_or_default().to_lowercase()) =>
        {
            Done
        }
        _ if expired => Inactive,
        ToolEnd { status, .. } if status == "error" => Error,
        LlmEnd { error: Some(_), .. } | BridgeError { .. } => Error,
        _ => Working,
    }
}
