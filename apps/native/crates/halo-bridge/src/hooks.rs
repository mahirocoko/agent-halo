//! Best-effort hooks for the supported local provider harnesses.
use crate::{
    BridgeConfig,
    privacy::label,
    process::host_identity,
    scope::{Scope, truthy},
    transport,
};
use serde_json::{Value, json};
use std::{env, io::Read};
use uuid::Uuid;

pub use crate::transport::HookDelivery;

const MAX_INPUT_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Provider {
    Agy,
    Cursor,
    Codex,
    Letta,
}

impl Provider {
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "agy" => Some(Self::Agy),
            "cursor" => Some(Self::Cursor),
            "codex" => Some(Self::Codex),
            "letta" => Some(Self::Letta),
            _ => None,
        }
    }
}

/// Decode one provider hook payload. Keep host response semantics when input is
/// invalid or oversized. A valid explicit event remains usable in that case.
pub fn read_input(reader: impl Read) -> Value {
    let mut bytes = Vec::new();
    if reader
        .take(MAX_INPUT_BYTES + 1)
        .read_to_end(&mut bytes)
        .is_ok()
        && bytes.len() as u64 <= MAX_INPUT_BYTES
    {
        serde_json::from_slice(&bytes).unwrap_or_default()
    } else {
        Value::Null
    }
}

/// The provider's stdout response, together with its independent delivery status.
pub struct HookResult {
    pub response: Option<Value>,
    pub delivery: HookDelivery,
}

/// Deliver one hook invocation. Letta uses an empty stdout response.
pub async fn run(
    provider: Provider,
    event: Option<&str>,
    input: &Value,
    config: Option<&BridgeConfig>,
) -> HookResult {
    let event = event.map(str::trim).filter(|event| !event.is_empty());
    let letta_event = env::var("LETTA_HOOK_EVENT").ok();
    let event = event.or_else(|| match provider {
        Provider::Agy => None,
        Provider::Letta => input["event_type"].as_str().or(letta_event.as_deref()),
        _ => first_str([
            &input["hook_event_name"],
            &input["hookEventName"],
            &input["event"],
        ]),
    });
    let delivery = if let (Some(event), Some(config)) = (event, config) {
        let cwd = env::current_dir()
            .ok()
            .map(|cwd| cwd.to_string_lossy().into_owned());
        let posts = match provider {
            Provider::Agy => agy(event, input, cwd),
            Provider::Letta => letta(event, input, cwd),
            _ => shared(provider, event, input, cwd),
        };
        transport::relay(config, &posts).await
    } else {
        HookDelivery::Skipped
    };
    let response = match (provider, event) {
        (Provider::Agy, Some("PreToolUse")) => Some(json!({"decision": "allow"})),
        (Provider::Cursor, Some("preToolUse")) => Some(json!({"permission": "allow"})),
        (Provider::Letta, _) => None,
        _ => Some(json!({})),
    };
    HookResult { response, delivery }
}

type Posts = Vec<(&'static str, Value)>;

fn shared(provider: Provider, event: &str, input: &Value, cwd: Option<String>) -> Posts {
    let Some(session_id) = first_str([
        &input["session_id"],
        &input["sessionId"],
        &input["conversation_id"],
        &input["conversationId"],
    ]) else {
        return vec![];
    };
    let (prefix, provider_name, source_kind, hosts): (_, _, _, &[&str]) = match provider {
        Provider::Cursor => ("cursor", "Cursor", "cursorHost", &["agent", "cursor"]),
        Provider::Codex => ("codex", "Codex", "codexHost", &["codex"]),
        _ => unreachable!("shared hooks only map Cursor and Codex"),
    };

    let (kind, data) = match (provider, event) {
        (Provider::Cursor, "sessionStart") => ("conversation_open", json!({"reason": "startup"})),
        (Provider::Codex, "SessionStart") => (
            "conversation_open",
            json!({"reason": input["source"].as_str().unwrap_or("startup")}),
        ),
        (Provider::Cursor, "sessionEnd") => {
            ("conversation_close", json!({"reason": "session_end"}))
        }
        (Provider::Codex, "SessionEnd") => (
            "conversation_close",
            json!({"reason": input["reason"].as_str().unwrap_or("session_end")}),
        ),
        (Provider::Codex, "Interrupt") => ("conversation_close", json!({"reason": "interrupt"})),
        (Provider::Cursor, "beforeSubmitPrompt") | (Provider::Codex, "UserPromptSubmit") => {
            ("turn_start", json!({"inputCount": 1}))
        }
        (Provider::Cursor, "preToolUse") | (Provider::Codex, "PreToolUse") => {
            ("tool_start", tool_start(input))
        }
        (Provider::Cursor, "postToolUse" | "postToolUseFailure")
        | (Provider::Codex, "PostToolUse" | "PostToolUseFailure") => {
            ("tool_end", tool_end(event, input))
        }
        (Provider::Cursor, "stop") if input["status"] == "aborted" => {
            ("conversation_close", json!({"reason": "aborted"}))
        }
        (Provider::Cursor, "stop") if input["status"] == "error" => (
            "bridge_error",
            json!({"message": "Cursor turn failed", "code": "cursor_turn_error"}),
        ),
        (Provider::Cursor, "stop") | (Provider::Codex, "Stop") => (
            "turn_complete",
            json!({"hookEventName": event, "source": "hook"}),
        ),
        (Provider::Cursor, "afterAgentResponse") => (
            "llm_end",
            json!({"stopReason": "response", "usage": null, "durationMs": null}),
        ),
        (Provider::Codex, "PreCompact") => (
            "compact_start",
            json!({"trigger": input["trigger"].as_str()}),
        ),
        (Provider::Codex, "PostCompact") => {
            ("compact_end", json!({"trigger": input["trigger"].as_str()}))
        }
        _ => return vec![],
    };
    let conversation_id = format!("{prefix}:{session_id}");
    let scope = Scope {
        agent_id: Some(conversation_id.clone()),
        agent_name: Some(provider_name.into()),
        conversation_id: Some(conversation_id),
        cwd: first_str([
            &input["cwd"],
            &input["working_directory"],
            &input["workingDirectory"],
            &input["workspacePath"],
            &input["workspace_roots"][0],
        ])
        .map(str::to_owned)
        .or(cwd),
        model: first_str([
            &input["model"],
            &input["model_name"],
            &input["modelName"],
            &input["model_id"],
            &input["modelId"],
        ])
        .map(str::to_owned),
        runtime: host_identity(hosts, 8, source_kind),
        ..Scope::default()
    };
    vec![("/ingest", scope.event(kind, data))]
}

fn agy(event: &str, input: &Value, cwd: Option<String>) -> Posts {
    let cwd = input["workspacePaths"][0]
        .as_str()
        .map(str::to_owned)
        .or(cwd);
    let conversation = nonempty(&input["conversationId"]);
    if event == "Stop" {
        return vec![(
            "/hook/stop",
            relay_payload(
                event,
                cwd,
                None,
                conversation,
                None,
                input["terminationReason"].as_str(),
            ),
        )];
    }
    let mut events = Vec::new();
    match event {
        "PreToolUse" => events.push((
            "tool_start",
            json!({
                "toolCallId": null,
                "toolName": input["toolCall"]["name"].as_str().unwrap_or("unknown"),
                "argKeys": input_keys(&input["toolCall"]["args"]),
            }),
        )),
        "PostToolUse" => events.push((
            "tool_end",
            json!({
                "toolCallId": null,
                "toolName": input["toolCall"]["name"].as_str().unwrap_or("unknown"),
                "status": if truthy(&input["error"]) { "error" } else { "success" },
                "outputLength": null,
            }),
        )),
        "PreInvocation" => {
            if input["invocationNum"].as_f64() == Some(0.0) {
                events.push((
                    "conversation_open",
                    json!({"reason": "startup", "previousConversationId": null}),
                ));
            }
            events.push(("turn_start", json!({"inputCount": 1})));
        }
        _ => return vec![],
    }
    let scope = Scope {
        conversation_id: conversation,
        cwd,
        model: nonempty(&input["modelName"]),
        runtime: host_identity(&["agy"], 5, "agyHost"),
        ..Scope::default()
    };
    events
        .into_iter()
        .map(|(kind, data)| ("/ingest", scope.clone().event(kind, data)))
        .collect()
}

fn letta(event: &str, input: &Value, cwd: Option<String>) -> Posts {
    let path = match event {
        "PermissionRequest" | "Notification" => "/hook/attention",
        "Stop" => "/hook/stop",
        _ => return vec![],
    };
    let resolve = |field: &str, variables: &[&str]| {
        input[field]
            .as_str()
            .map(str::to_owned)
            .or_else(|| variables.iter().find_map(|key| env::var(key).ok()))
    };
    let tool = if event == "Stop" {
        input["tool_name"]
            .as_str()
            .or(input["permission"]["type"].as_str())
    } else {
        label(&input["tool_name"]).or_else(|| label(&input["permission"]["type"]))
    };
    vec![(
        path,
        relay_payload(
            event,
            resolve("working_directory", &["LETTA_WORKING_DIR", "USER_CWD"]).or(cwd),
            resolve("agent_id", &["LETTA_AGENT_ID", "AGENT_ID"]),
            resolve(
                "conversation_id",
                &["LETTA_CONVERSATION_ID", "CONVERSATION_ID"],
            ),
            tool,
            input["message"].as_str().filter(|_| event == "Stop"),
        ),
    )]
}

fn relay_payload(
    event: &str,
    cwd: Option<String>,
    agent: Option<String>,
    conversation: Option<String>,
    tool: Option<&str>,
    message: Option<&str>,
) -> Value {
    json!({
        "hookId": Uuid::new_v4().to_string(), "hookEventName": event, "source": "hook",
        "workingDirectory": cwd, "agentId": agent, "conversationId": conversation,
        "toolName": tool, "message": message,
    })
}

fn tool_start(input: &Value) -> Value {
    let tool_input = [
        &input["tool_input"],
        &input["toolInput"],
        &input["tool"]["input"],
        &input["toolCall"]["args"],
    ]
    .into_iter()
    .find(|value| !value.is_null())
    .unwrap_or(&Value::Null);
    json!({
        "toolCallId": tool_call_id(input),
        "toolName": tool_name(input),
        "argKeys": input_keys(tool_input),
    })
}

fn tool_end(event: &str, input: &Value) -> Value {
    json!({
        "toolCallId": tool_call_id(input),
        "toolName": tool_name(input),
        "status": if event.ends_with("Failure") || truthy(&input["error"]) { "error" } else { "success" },
        "outputLength": input["tool_output"].as_str().map(|output| output.encode_utf16().count()),
    })
}

fn tool_name(input: &Value) -> &str {
    first_str([
        &input["tool_name"],
        &input["toolName"],
        &input["tool"]["name"],
        &input["toolCall"]["name"],
    ])
    .unwrap_or("unknown")
}

fn tool_call_id(input: &Value) -> Value {
    match [&input["tool_call_id"], &input["toolCallId"]]
        .into_iter()
        .find(|value| !value.is_null())
    {
        Some(value) if value.is_string() || value.is_number() => value.clone(),
        _ => Value::Null,
    }
}

fn input_keys(input: &Value) -> Vec<&str> {
    let mut keys: Vec<_> = input
        .as_object()
        .into_iter()
        .flat_map(|object| object.keys().map(String::as_str))
        .collect();
    keys.sort_by(|left, right| left.encode_utf16().cmp(right.encode_utf16()));
    keys
}

fn first_str<const N: usize>(values: [&Value; N]) -> Option<&str> {
    values
        .into_iter()
        .filter_map(Value::as_str)
        .map(str::trim)
        .find(|value| !value.is_empty())
}

fn nonempty(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}
