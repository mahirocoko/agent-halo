//! Wire types for the local bridge and the Pi task projection.

use std::collections::HashSet;

use chrono::DateTime;
use serde::{Deserialize, Deserializer, Serialize, de::Error as _};
use serde_json::Value;

pub const PROTOCOL_VERSION: u32 = 2;
pub const MAX_TASK_RECORDS: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Event {
    version: u32,
    pub id: String,
    timestamp: String,
    #[serde(skip)]
    timestamp_ms: i64,
    #[serde(skip)]
    invalid_runtime_metadata: bool,
    #[serde(flatten)]
    pub scope: EventScope,
    #[serde(flatten)]
    pub data: EventData,
}

impl Event {
    pub fn timestamp(&self) -> &str {
        &self.timestamp
    }

    pub fn timestamp_ms(&self) -> i64 {
        self.timestamp_ms
    }

    /// The bridge supplied non-null runtime metadata that was only partly or
    /// never decoded. Activity remains usable, but ownership is uncertain.
    pub fn has_invalid_runtime_metadata(&self) -> bool {
        self.invalid_runtime_metadata
    }

    pub fn event_type(&self) -> EventType {
        self.data.event_type()
    }

    pub fn is_task_snapshot(&self) -> bool {
        matches!(self.data, EventData::TaskSnapshot(_))
    }

    /// Migrate the legacy default session to the producer's scoped identity.
    pub fn normalize_identity(&mut self) {
        if self.scope.conversation_id.as_deref() != Some("default") {
            return;
        }
        if let Some(agent) = self.scope.agent_id.as_deref().filter(|id| !id.is_empty()) {
            self.scope.conversation_id = Some(format!("agent:{agent}"));
        } else if let Some(cwd) = self.scope.cwd.as_deref().filter(|cwd| !cwd.is_empty()) {
            self.scope.conversation_id = Some(format!("workspace:{cwd}"));
        }
    }
}

impl<'de> Deserialize<'de> for Event {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct WireEvent {
            version: u32,
            id: String,
            timestamp: String,
            runtime: Option<Value>,
            #[serde(flatten)]
            scope: EventScope,
            #[serde(flatten)]
            data: EventData,
        }

        let WireEvent {
            version,
            id,
            timestamp,
            runtime,
            mut scope,
            data,
        } = WireEvent::deserialize(deserializer)?;
        if version != PROTOCOL_VERSION || id.is_empty() {
            return Err(D::Error::custom("invalid Agent Halo event version or ID"));
        }
        let timestamp_ms = parse_timestamp_ms(&timestamp)
            .ok_or_else(|| D::Error::custom("invalid Agent Halo event timestamp"))?;
        // Decode runtime separately from other optional scope metadata so a
        // malformed value can be distinguished from absent or explicit null.
        let mut invalid_runtime_metadata = false;
        if let Some(value) = runtime {
            let has_herdr = value.get("herdr").is_some_and(|herdr| !herdr.is_null());
            scope.runtime = serde_json::from_value(value).ok();
            invalid_runtime_metadata = scope
                .runtime
                .as_ref()
                .is_none_or(|runtime| has_herdr && runtime.herdr.is_none());
        }
        if matches!(data, EventData::TaskSnapshot(_)) {
            let owner = scope.conversation_id.as_deref().unwrap_or_default();
            if !identifier(&id)
                || !owner.strip_prefix("pi:").is_some_and(identifier)
                || scope.agent_id.as_deref() != Some(owner)
                || scope.agent_name.as_deref() != Some("Pi")
            {
                return Err(D::Error::custom("invalid Pi task snapshot owner"));
            }
            scope = EventScope {
                agent_id: scope.agent_id,
                agent_name: scope.agent_name,
                conversation_id: scope.conversation_id,
                ..EventScope::default()
            };
        }
        Ok(Self {
            version,
            id,
            timestamp,
            timestamp_ms,
            invalid_runtime_metadata,
            scope,
            data,
        })
    }
}

pub fn parse_timestamp_ms(text: &str) -> Option<i64> {
    DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|time| time.timestamp_millis())
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventScope {
    #[serde(default, deserialize_with = "optional_metadata")]
    pub agent_id: Option<String>,
    #[serde(default, deserialize_with = "optional_metadata")]
    pub agent_name: Option<String>,
    #[serde(default, deserialize_with = "optional_metadata")]
    pub conversation_id: Option<String>,
    #[serde(default, deserialize_with = "optional_metadata")]
    pub cwd: Option<String>,
    #[serde(default, deserialize_with = "optional_metadata")]
    pub model: Option<String>,
    #[serde(default, deserialize_with = "optional_metadata")]
    pub permission_mode: Option<String>,
    #[serde(default, deserialize_with = "optional_metadata")]
    pub runtime: Option<EventRuntime>,
}

// Optional metadata with an invalid shape cannot supply an identity.
// Activity and the Pi task allowlist can still be projected.
fn optional_metadata<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: serde::de::DeserializeOwned,
{
    let value = Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value).ok())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventRuntime {
    pub source_pid: i32,
    pub source_ppid: Option<i32>,
    pub source_started_at_ms: u64,
    pub source_kind: String,
    #[serde(default, deserialize_with = "optional_metadata")]
    pub herdr: Option<HerdrTarget>,
}

impl EventRuntime {
    pub fn is_host_identity(&self) -> bool {
        matches!(
            self.source_kind.as_str(),
            "lettaHost" | "agyHost" | "cursorHost" | "codexHost" | "piHost"
        ) && self.source_pid > 1
            && self.source_started_at_ms > 0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HerdrTarget {
    pub socket_path: String,
    pub pane_id: String,
    pub source_pid: i32,
    pub source_started_at_ms: u64,
    pub workspace_id: Option<String>,
    pub tab_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventType {
    BridgeReady,
    ConversationOpen,
    ConversationClose,
    TurnStart,
    TurnStop,
    TurnComplete,
    AttentionRequested,
    ToolStart,
    ToolEnd,
    CompactStart,
    CompactEnd,
    LlmStart,
    LlmEnd,
    BridgeError,
    TaskSnapshot,
}

impl EventType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::BridgeReady => "bridge_ready",
            Self::ConversationOpen => "conversation_open",
            Self::ConversationClose => "conversation_close",
            Self::TurnStart => "turn_start",
            Self::TurnStop => "turn_stop",
            Self::TurnComplete => "turn_complete",
            Self::AttentionRequested => "attention_requested",
            Self::ToolStart => "tool_start",
            Self::ToolEnd => "tool_end",
            Self::CompactStart => "compact_start",
            Self::CompactEnd => "compact_end",
            Self::LlmStart => "llm_start",
            Self::LlmEnd => "llm_end",
            Self::BridgeError => "bridge_error",
            Self::TaskSnapshot => "task_snapshot",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    content = "data",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum EventData {
    BridgeReady {
        port: u16,
        log_file: String,
        sse_path: String,
        health_path: String,
    },
    ConversationOpen {
        reason: String,
        previous_conversation_id: Option<String>,
    },
    ConversationClose {
        duration_ms: Option<WireNumber>,
        message_count: Option<u64>,
        reason: String,
        tool_call_count: Option<u64>,
    },
    TurnStart {
        input_count: u64,
        user_text_preview: Option<String>,
    },
    TurnStop(StopData),
    TurnComplete(StopData),
    AttentionRequested {
        hook_event_name: String,
        source: String,
        kind: String,
        tool_name: Option<String>,
        message: Option<String>,
    },
    ToolStart {
        tool_call_id: Option<String>,
        tool_name: String,
        arg_keys: Vec<String>,
    },
    ToolEnd {
        tool_call_id: Option<String>,
        tool_name: String,
        status: String,
        output_length: Option<u64>,
    },
    CompactStart {
        trigger: String,
    },
    CompactEnd {
        trigger: String,
        messages_before: Option<u64>,
        messages_after: Option<u64>,
        context_tokens_before: Option<u64>,
        context_tokens_after: Option<u64>,
    },
    LlmStart {
        model: String,
        message_count: Option<u64>,
        context_window: Option<u64>,
    },
    LlmEnd {
        model: String,
        stop_reason: Option<String>,
        duration_ms: Option<WireNumber>,
        usage: Option<TokenUsage>,
        error: Option<LlmError>,
    },
    BridgeError {
        message: String,
        code: Option<String>,
    },
    TaskSnapshot(TaskSnapshot),
}

/// A protocol number that can retain a fractional duration.
pub type WireNumber = serde_json::Number;

impl EventData {
    pub fn event_type(&self) -> EventType {
        match self {
            Self::BridgeReady { .. } => EventType::BridgeReady,
            Self::ConversationOpen { .. } => EventType::ConversationOpen,
            Self::ConversationClose { .. } => EventType::ConversationClose,
            Self::TurnStart { .. } => EventType::TurnStart,
            Self::TurnStop(_) => EventType::TurnStop,
            Self::TurnComplete(_) => EventType::TurnComplete,
            Self::AttentionRequested { .. } => EventType::AttentionRequested,
            Self::ToolStart { .. } => EventType::ToolStart,
            Self::ToolEnd { .. } => EventType::ToolEnd,
            Self::CompactStart { .. } => EventType::CompactStart,
            Self::CompactEnd { .. } => EventType::CompactEnd,
            Self::LlmStart { .. } => EventType::LlmStart,
            Self::LlmEnd { .. } => EventType::LlmEnd,
            Self::BridgeError { .. } => EventType::BridgeError,
            Self::TaskSnapshot(_) => EventType::TaskSnapshot,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StopData {
    pub hook_event_name: String,
    pub source: String,
    pub message: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenUsage {
    pub prompt_tokens: Option<u64>,
    pub completion_tokens: Option<u64>,
    pub total_tokens: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LlmError {
    pub message: String,
    pub error_type: String,
    pub retryable: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskAvailability {
    Available,
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Queued,
    Running,
    Completed,
    Aborted,
    Stopped,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskRecord {
    pub id: String,
    pub role: String,
    pub status: TaskStatus,
    pub started_at: Option<u64>,
    pub completed_at: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskSnapshot {
    pub availability: TaskAvailability,
    pub omitted_count: u64,
    pub tasks: Vec<TaskRecord>,
}

fn identifier(value: &str) -> bool {
    (1..=128).contains(&value.len())
        && value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b':' | b'/' | b'-')
        })
}

fn positive_integer(value: &Value, max: u64) -> Option<u64> {
    let number = value.as_f64()?;
    (number > 0.0 && number <= max as f64 && number.fract() == 0.0).then_some(number as u64)
}

impl TaskRecord {
    fn project(value: &Value) -> Option<Self> {
        let id = value["id"].as_str().filter(|id| identifier(id))?;
        let role = match &value["role"] {
            Value::Null => &value["type"],
            role => role,
        };
        let role = role.as_str().filter(|role| identifier(role))?;
        let status = TaskStatus::deserialize(&value["status"]).ok()?;
        let time = |key| positive_integer(&value[key], 8_640_000_000_000_000);
        Some(Self {
            id: id.to_owned(),
            role: role.to_owned(),
            status,
            started_at: time("startedAt"),
            completed_at: time("completedAt"),
        })
    }
}

impl<'de> Deserialize<'de> for TaskSnapshot {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct WireTasks {
            availability: TaskAvailability,
            #[serde(default)]
            omitted_count: Value,
            tasks: Vec<Value>,
        }

        let wire = WireTasks::deserialize(deserializer)?;
        let omitted_count = positive_integer(&wire.omitted_count, 9_007_199_254_740_991)
            .unwrap_or(wire.tasks.len().saturating_sub(MAX_TASK_RECORDS) as u64);
        let mut seen = HashSet::new();
        let tasks = match wire.availability {
            TaskAvailability::Unavailable => Vec::new(),
            TaskAvailability::Available => wire
                .tasks
                .iter()
                .take(MAX_TASK_RECORDS)
                .filter_map(TaskRecord::project)
                .filter(|task| seen.insert(task.id.clone()))
                .collect(),
        };
        Ok(Self {
            availability: wire.availability,
            omitted_count,
            tasks,
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct BridgeCapabilities {
    #[serde(deserialize_with = "capability_group")]
    pub events: EventCapabilities,
    #[serde(deserialize_with = "capability_group")]
    pub endpoints: EndpointCapabilities,
    #[serde(deserialize_with = "capability_group")]
    pub session_actions: SessionCapabilities,
}

fn capability_group<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + serde::de::DeserializeOwned,
{
    let mut group = Value::deserialize(deserializer)?;
    if let Some(entries) = group.as_object_mut() {
        entries.retain(|_, value| value.is_boolean());
        Ok(serde_json::from_value(group).unwrap_or_default())
    } else {
        Ok(T::default())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct EventCapabilities {
    pub lifecycle: bool,
    pub turns: bool,
    pub tools: bool,
    pub compact: bool,
    pub llm: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct EndpointCapabilities {
    pub health: bool,
    pub snapshot: bool,
    pub sse: bool,
    pub hook_stop: bool,
    pub hook_attention: bool,
    pub ingest: bool,
}

impl Default for EndpointCapabilities {
    fn default() -> Self {
        Self {
            health: true,
            snapshot: true,
            sse: true,
            hook_stop: true,
            hook_attention: true,
            ingest: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SessionCapabilities {
    pub focus_terminal: bool,
    pub end_session: bool,
    pub dismiss_ended: bool,
}

impl Default for SessionCapabilities {
    fn default() -> Self {
        Self {
            focus_terminal: false,
            end_session: false,
            dismiss_ended: true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_and_round_trips_wire_events() {
        let json = json!({
            "version": 2, "id": "stop-1", "type": "turn_complete",
            "timestamp": "2026-10-01T10:00:00.125Z", "agentId": null,
            "conversationId": "case",
            "data": { "hookEventName": "Stop", "source": "hook" }
        });
        let event: Event = serde_json::from_value(json).unwrap();
        assert_eq!(event.event_type(), EventType::TurnComplete);
        assert_eq!(event.timestamp_ms() % 1000, 125);
        let wire = serde_json::to_value(&event).unwrap();
        assert_eq!(wire["type"], "turn_complete");
        assert_eq!(wire["data"]["hookEventName"], "Stop");
        assert_eq!(serde_json::from_value::<Event>(wire).unwrap(), event);
    }
}
