use serde_json::{Value, json};

/// Question text is never part of the bridge's attention projection.
/// Apply the same projection to live events and legacy rows loaded from disk.
pub(crate) fn sanitize_question_event(event: &mut Value) {
    let kind = event["type"].as_str().unwrap_or_default();
    let data = &event["data"];
    let payload = match kind {
        "attention_requested" => {
            let hook_event = label(&data["hookEventName"]);
            let tool = label(&data["toolName"]);
            let is_question = data["kind"] == "question"
                || hook_event == Some("Notification")
                || [hook_event, tool]
                    .into_iter()
                    .flatten()
                    .any(is_question_tool);
            json!({
                "hookEventName": hook_event,
                "source": label(&data["source"]),
                "kind": if is_question { "question" } else { "approval" },
                "toolName": tool,
                "message": null,
            })
        }
        "tool_start" if data["toolName"].as_str().is_some_and(is_question_tool) => json!({
            "toolCallId": tool_call_id(&data["toolCallId"]),
            "toolName": label(&data["toolName"]),
            "argKeys": data["argKeys"].as_array().into_iter().flatten().filter_map(label).collect::<Vec<_>>(),
        }),
        "tool_end" if data["toolName"].as_str().is_some_and(is_question_tool) => json!({
            "toolCallId": tool_call_id(&data["toolCallId"]),
            "toolName": label(&data["toolName"]),
            "status": data["status"].as_str().filter(|status| matches!(*status, "success" | "error")),
            "outputLength": data["outputLength"].as_u64(),
        }),
        _ => return,
    };

    // An allowlist also removes legacy top-level question and input fields.
    let scope = event.as_object_mut().expect("event envelope");
    scope.retain(|key, _| {
        matches!(
            key.as_str(),
            "version"
                | "id"
                | "type"
                | "timestamp"
                | "agentId"
                | "agentName"
                | "conversationId"
                | "cwd"
                | "model"
                | "permissionMode"
                | "runtime"
        )
    });
    for key in [
        "timestamp",
        "agentId",
        "agentName",
        "conversationId",
        "cwd",
        "model",
        "permissionMode",
    ] {
        if let Some(value) = scope.get_mut(key)
            && !value.is_string()
        {
            *value = Value::Null;
        }
    }
    if let Some(version) = scope.get_mut("version")
        && !version.is_number()
    {
        *version = json!(2);
    }
    if let Some(runtime) = scope.get_mut("runtime") {
        sanitize_runtime(runtime);
    }
    scope.insert("data".into(), payload);
}

fn is_question_tool(value: &str) -> bool {
    value.eq_ignore_ascii_case("AskUserQuestion")
}

pub(crate) fn label(value: &Value) -> Option<&str> {
    value.as_str().filter(|label| {
        !label.is_empty()
            && label.len() <= 128
            && label
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"_.:/-".contains(&byte))
    })
}

fn tool_call_id(value: &Value) -> Value {
    if value.is_number() {
        value.clone()
    } else {
        json!(label(value))
    }
}

fn sanitize_runtime(runtime: &mut Value) {
    if runtime.is_null() {
        return;
    }
    let valid = pid(&runtime["sourcePid"])
        && runtime["sourceStartedAtMs"].is_u64()
        && label(&runtime["sourceKind"]).is_some()
        && runtime
            .get("sourcePpid")
            .is_none_or(|value| value.is_null() || pid(value));
    if !valid {
        // Keep the value non-null so consumers distinguish malformed metadata
        // from an absent claim, without retaining any of its original content.
        *runtime = json!({});
        return;
    }
    let fields = runtime.as_object_mut().expect("validated runtime object");
    fields.retain(|key, _| {
        matches!(
            key.as_str(),
            "sourcePid" | "sourceStartedAtMs" | "sourcePpid" | "sourceKind" | "herdr"
        )
    });
    if let Some(herdr) = fields.get_mut("herdr") {
        sanitize_herdr(herdr);
    }
}

fn sanitize_herdr(herdr: &mut Value) {
    if herdr.is_null() {
        return;
    }
    let valid = pid(&herdr["sourcePid"])
        && herdr["sourceStartedAtMs"].is_u64()
        && herdr["socketPath"].is_string()
        && herdr["paneId"].is_string()
        && ["workspaceId", "tabId"].into_iter().all(|key| {
            herdr
                .get(key)
                .is_none_or(|value| value.is_null() || value.is_string())
        });
    if !valid {
        *herdr = json!({});
        return;
    }
    herdr
        .as_object_mut()
        .expect("validated Herdr object")
        .retain(|key, _| {
            matches!(
                key.as_str(),
                "sourcePid"
                    | "sourceStartedAtMs"
                    | "socketPath"
                    | "paneId"
                    | "workspaceId"
                    | "tabId"
            )
        });
}

fn pid(value: &Value) -> bool {
    value
        .as_i64()
        .is_some_and(|value| i32::try_from(value).is_ok())
}
