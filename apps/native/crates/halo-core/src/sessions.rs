//! Desktop session details, activity descriptors, and workspace grouping.

use std::{cmp::Reverse, collections::BTreeMap};

use serde::Serialize;

use crate::{
    presence::{SessionStatus, event_session_status},
    protocol::{Event, EventData, HerdrTarget, TaskSnapshot, TokenUsage},
};

pub const MAX_SESSION_EVENTS: usize = 32;
pub const MAX_RECENT_EVENTS: usize = 80;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivityKind {
    Session,
    Thinking,
    Planning,
    Tool,
    Shell,
    Editing,
    Delegating,
    Visual,
    Memory,
    Asking,
    Skill,
    Goal,
    Compact,
    Model,
    Attention,
    Done,
    Error,
    Bridge,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Activity {
    pub kind: ActivityKind,
    pub label: &'static str,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSummary {
    pub conversation_id: String,
    pub project: String,
    pub workspace: String,
    pub workspace_path: Option<String>,
    pub model: String,
    pub activity: Activity,
    pub status: SessionStatus,
    pub last_activity_at: String,
    pub last_activity_at_ms: i64,
    pub herdr_target: Option<HerdrTarget>,
    pub tasks: Option<TaskSnapshot>,
    pub tasks_observed_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionDetail {
    pub summary: SessionSummary,
    pub agent_name: String,
    pub cwd: String,
    pub model: String,
    pub permission_mode: String,
    pub events: Vec<Event>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceGroup {
    pub key: String,
    pub primary_session: SessionSummary,
    pub sessions: Vec<SessionSummary>,
    pub active_count: usize,
    pub done_count: usize,
    pub last_activity_at: String,
    pub last_activity_at_ms: i64,
}

pub fn workspace_groups(sessions: &[SessionSummary]) -> Vec<WorkspaceGroup> {
    let mut groups: BTreeMap<String, Vec<SessionSummary>> = BTreeMap::new();
    for session in sessions {
        let key = session.workspace_path.as_ref().map_or_else(
            || format!("session:{}", session.conversation_id),
            |path| format!("cwd:{path}"),
        );
        groups.entry(key).or_default().push(session.clone());
    }
    let mut groups: Vec<_> = groups
        .into_iter()
        .map(|(key, mut sessions)| {
            sessions.sort_by_key(|row| Reverse(row.last_activity_at_ms));
            let primary = sessions
                .iter()
                .min_by_key(|row| Reverse((row.status, row.last_activity_at_ms)))
                .expect("workspace group has at least one session");
            WorkspaceGroup {
                key,
                primary_session: primary.clone(),
                active_count: sessions
                    .iter()
                    .filter(|row| row.status.needs_liveness())
                    .count(),
                done_count: sessions
                    .iter()
                    .filter(|row| row.status == SessionStatus::Done)
                    .count(),
                last_activity_at: sessions[0].last_activity_at.clone(),
                last_activity_at_ms: sessions[0].last_activity_at_ms,
                sessions,
            }
        })
        .collect();
    groups.sort_by_key(|group| Reverse((group.primary_session.status, group.last_activity_at_ms)));
    groups
}

pub(crate) const EPOCH: &str = "1970-01-01T00:00:00.000Z";

pub(crate) fn project_name(path: Option<&str>) -> String {
    path.and_then(|path| path.split('/').rfind(|part| !part.is_empty()))
        .unwrap_or("Agent Halo")
        .to_owned()
}

pub(crate) fn shorten_path(path: Option<&str>, home: Option<&str>) -> String {
    let Some(path) = path.filter(|path| !path.is_empty()) else {
        return "No workspace".into();
    };
    let normalized = home
        .filter(|home| !home.is_empty())
        .map_or_else(|| path.to_owned(), |home| path.replacen(home, "~", 1));
    let segments: Vec<_> = normalized
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();
    if segments.len() <= 3 {
        normalized
    } else {
        format!("…/{}", segments[segments.len() - 3..].join("/"))
    }
}

fn internal_workspace(path: &str) -> bool {
    path.contains("/.letta/lc-local-backend/memfs/")
        || path.contains("/.letta/mod-cache/")
        || path.ends_with("/.letta/mods")
        || path.ends_with("/memory")
}

pub(crate) fn usable_workspace(path: Option<&str>) -> Option<&str> {
    path.filter(|path| !path.is_empty() && !internal_workspace(path))
}

pub(crate) fn herdr_target(event: &Event) -> Option<&HerdrTarget> {
    event
        .scope
        .runtime
        .as_ref()?
        .herdr
        .as_ref()
        .filter(|target| !target.socket_path.is_empty() && !target.pane_id.is_empty())
}

pub(crate) fn summarize_session<'a>(
    conversation_id: &str,
    events: impl Iterator<Item = &'a Event> + Clone,
    tasks: Option<&Event>,
    now_ms: i64,
    home: Option<&str>,
) -> Option<SessionSummary> {
    let latest = events.clone().next()?;
    let workspace_path = events
        .clone()
        .find_map(|event| usable_workspace(event.scope.cwd.as_deref()));
    if conversation_id == "default" && workspace_path.is_none() {
        return None;
    }
    let display_path = workspace_path.or(latest.scope.cwd.as_deref());
    let (tasks, tasks_observed_at) = match tasks {
        Some(snapshot) => match &snapshot.data {
            EventData::TaskSnapshot(tasks) => {
                (Some(tasks.clone()), Some(snapshot.timestamp().to_owned()))
            }
            _ => (None, None),
        },
        None => (None, None),
    };
    Some(SessionSummary {
        conversation_id: conversation_id.to_owned(),
        project: project_name(display_path),
        workspace: shorten_path(display_path, home),
        workspace_path: workspace_path.map(str::to_owned),
        activity: event_activity(latest),
        model: events
            .clone()
            .find_map(|event| event.scope.model.as_ref().filter(|model| !model.is_empty()))
            .cloned()
            .unwrap_or_else(|| "Letta".into()),
        status: event_session_status(latest, now_ms),
        last_activity_at: latest.timestamp().to_owned(),
        last_activity_at_ms: latest.timestamp_ms(),
        herdr_target: events.filter_map(herdr_target).next().cloned(),
        tasks,
        tasks_observed_at,
    })
}

fn tool_activity(tool: &str) -> (ActivityKind, &'static str, &str) {
    use ActivityKind::*;
    match tool {
        "UpdatePlan" => (Planning, "plan", "update plan"),
        "exec_command" => (Shell, "shell", "command"),
        "write_stdin" => (Shell, "shell", "terminal input"),
        "TaskOutput" => (Shell, "shell", "task output"),
        "TaskStop" => (Shell, "shell", "stop task"),
        "ApplyPatch" => (Editing, "edit", "patch files"),
        "Agent" | "Task" => (Delegating, "agent", "subagent task"),
        "ViewImage" => (Visual, "visual", "inspect image"),
        "memory_apply_patch" => (Memory, "memory", "write memory"),
        "AskUserQuestion" => (Asking, "ask", "ask user"),
        "Skill" => (Skill, "skill", "run skill"),
        "CreateGoal" => (Goal, "goal", "create goal"),
        "UpdateGoal" => (Goal, "goal", "update goal"),
        "GetGoal" => (Goal, "goal", "read goal"),
        _ => (Tool, "tool", tool),
    }
}

fn compact_number(value: u64) -> String {
    let mut scale = 1_000_u64;
    if value < scale {
        return value.to_string();
    }
    for suffix in ["K", "M", "B", "T"] {
        let tenths = ((u128::from(value) * 10 + u128::from(scale) / 2) / u128::from(scale)) as u64;
        if tenths < 10_000 || suffix == "T" {
            return if tenths.is_multiple_of(10) {
                format!("{}{suffix}", tenths / 10)
            } else {
                format!("{}.{}{suffix}", tenths / 10, tenths % 10)
            };
        }
        scale *= 1_000;
    }
    unreachable!("the final suffix accepts every value")
}

fn usage_tokens(usage: &TokenUsage) -> Option<u64> {
    usage
        .prompt_tokens
        .zip(usage.completion_tokens)
        .map(|(prompt, completion)| prompt.saturating_add(completion))
        .or(usage.total_tokens)
}

pub fn event_activity(event: &Event) -> Activity {
    use ActivityKind::*;
    use EventData::*;
    let (kind, label, detail) = match &event.data {
        TaskSnapshot(_) => (Session, "tasks", "Subagent task snapshot".into()),
        BridgeReady { port, .. } => (Bridge, "bridge", format!(":{port}")),
        ConversationOpen { reason, .. } => (Session, "open", reason.clone()),
        ConversationClose { reason, .. } => (Done, "closed", reason.clone()),
        TurnStart { input_count, .. } => (Thinking, "thinking", format!("{input_count} input")),
        TurnStop(stop) | TurnComplete(stop) => (
            Done,
            "done",
            stop.message
                .clone()
                .unwrap_or_else(|| "turn complete".into()),
        ),
        AttentionRequested { kind, .. } if kind == "question" => {
            (Attention, "question", "Question".into())
        }
        AttentionRequested { .. } => (Attention, "approval", "Approval needed".into()),
        ToolStart { tool_name, .. } => {
            let (kind, label, detail) = tool_activity(tool_name);
            (kind, label, detail.into())
        }
        ToolEnd {
            tool_name, status, ..
        } => {
            let (kind, _, detail) = tool_activity(tool_name);
            if status == "error" {
                (Error, "error", format!("{detail} failed"))
            } else {
                (kind, "done", format!("{detail} complete"))
            }
        }
        CompactStart { trigger } => (Compact, "compact", trigger.clone()),
        CompactEnd {
            trigger,
            context_tokens_before,
            context_tokens_after,
            ..
        } => {
            let detail = context_tokens_before
                .zip(*context_tokens_after)
                .map_or_else(
                    || trigger.clone(),
                    |(before, after)| {
                        format!(
                            "{}→{} tokens",
                            compact_number(before),
                            compact_number(after)
                        )
                    },
                );
            (Compact, "compacted", detail)
        }
        LlmStart { model, .. } => (
            Model,
            "model",
            model.rsplit('/').next().unwrap_or(model).into(),
        ),
        LlmEnd {
            error: Some(error), ..
        } => {
            let mut parts = Vec::new();
            if !error.message.is_empty() {
                parts.push(error.message.as_str());
            }
            if let Some(retryable) = error.retryable {
                parts.push(if retryable {
                    "retryable"
                } else {
                    "not retryable"
                });
            }
            (Error, "model error", parts.join(" · "))
        }
        LlmEnd {
            stop_reason,
            duration_ms,
            usage,
            ..
        } => {
            let mut parts = Vec::new();
            if let Some(tokens) = usage.as_ref().and_then(usage_tokens) {
                parts.push(format!("{} tokens", compact_number(tokens)));
            }
            if let Some(duration) = duration_ms.as_ref().and_then(|number| number.as_f64()) {
                parts.push(format!("{:.1}s", (duration / 1000.0).max(0.1)));
            }
            let detail = if parts.is_empty() {
                stop_reason.clone().unwrap_or_else(|| "complete".into())
            } else {
                parts.join(" · ")
            };
            (Model, "model", detail)
        }
        BridgeError { message, .. } => (Error, "error", message.clone()),
    };
    Activity {
        kind,
        label,
        detail,
    }
}
