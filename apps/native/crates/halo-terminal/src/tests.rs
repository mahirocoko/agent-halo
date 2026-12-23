use std::collections::VecDeque;

use serde_json::json;

use super::*;

const CONVERSATION: &str = "conversation-synthetic-004";
const TARGET: HerdrFocusTarget<'static> = HerdrFocusTarget {
    socket_path: "/fixture/.config/herdr/session.sock",
    pane_id: "w3:pA8",
    source_pid: 4321,
    source_started_at_ms: 1_000_000,
};
const REQUEST: TerminalFocusRequest<'static> = TerminalFocusRequest {
    conversation_id: CONVERSATION,
    cwd: Some("/fixture/project"),
    herdr_target: Some(TARGET),
};

fn identity() -> Value {
    json!({
        "result": {
            "agent": {
                "pane_id": "w3:pA8",
                "agent": "letta",
                "agent_session": {
                    "source": "herdr:letta",
                    "agent": "letta",
                    "kind": "id",
                    "value": CONVERSATION,
                },
                "tokens": {
                    "letta_pid": "4321",
                    "letta_started_at": "1002000",
                    "letta_scope": "8d8b78f03cd4342f",
                }
            }
        }
    })
}

#[derive(Default)]
struct MockTerminal {
    herdr: VecDeque<Result<Value, String>>,
    ghostty: Option<Result<Option<String>, String>>,
    activation: VecDeque<Result<(), String>>,
    commands: Vec<String>,
    deadlines: Vec<Instant>,
}

impl TerminalIo for MockTerminal {
    fn herdr_request(
        &mut self,
        target: HerdrFocusTarget<'_>,
        request: &HerdrRequest,
        deadline: Instant,
    ) -> Result<Value, String> {
        assert_eq!(target.socket_path, TARGET.socket_path);
        let payload = request.payload();
        assert_eq!(payload["params"]["target"], TARGET.pane_id);
        assert_eq!(payload["id"], request.id);
        let method = payload["method"].as_str().unwrap();
        self.commands.push(method.to_owned());
        self.deadlines.push(deadline);
        let mut response = self.herdr.pop_front().expect("expected Herdr request")?;
        if response.get("id").is_none() {
            response["id"] = Value::String(request.id.clone());
        }
        Ok(response)
    }

    fn focus_ghostty(
        &mut self,
        conversation_id: &str,
        cwd: Option<&str>,
    ) -> Result<Option<String>, String> {
        assert_eq!(conversation_id, CONVERSATION);
        assert_eq!(cwd, REQUEST.cwd);
        self.commands.push("Ghostty exact".into());
        self.ghostty.take().unwrap_or(Ok(None))
    }

    fn activate_ghostty(&mut self) -> Result<(), String> {
        self.commands.push("Ghostty activate".into());
        self.activation.pop_front().unwrap_or(Ok(()))
    }
}

#[test]
fn exact_herdr_requires_identity_action_ack_and_activation_under_one_herdr_deadline() {
    let mut io = MockTerminal {
        herdr: [Ok(identity()), Ok(json!({ "result": { "type": "ok" } }))].into(),
        ..Default::default()
    };
    let start = Instant::now();
    let result = focus_with(&REQUEST, &mut io).unwrap();
    assert!(result.is_exact_match());
    assert_eq!(result.message(), "Focused Herdr · w3:pA8");
    assert_eq!(
        io.commands,
        ["agent.get", "agent.focus", "Ghostty activate"]
    );
    assert_eq!(io.deadlines[0], io.deadlines[1]);
    assert!(io.deadlines[0] >= start + HERDR_TIMEOUT);
    assert!(io.deadlines[0] <= Instant::now() + HERDR_TIMEOUT);
}

#[test]
fn missing_native_identity_remains_compatible_when_all_tokens_match() {
    let mut absent = identity();
    absent["result"]["agent"]
        .as_object_mut()
        .unwrap()
        .remove("agent_session");
    let mut null = identity();
    null["result"]["agent"]["agent_session"] = Value::Null;
    for payload in [absent, null] {
        assert!(verify_identity(&payload, TARGET, CONVERSATION).is_ok());
    }
}

#[test]
fn stale_conflicting_or_malformed_herdr_identity_never_sends_focus() {
    for (pointer, invalid) in [
        ("/result/agent/pane_id", json!("w3:pA80")),
        ("/result/agent/agent", json!("another-agent")),
        ("/result/agent/agent_session/source", json!("foreign:letta")),
        ("/result/agent/agent_session/agent", json!("other")),
        ("/result/agent/agent_session/kind", json!("title")),
        (
            "/result/agent/agent_session/value",
            json!("another-conversation"),
        ),
        (
            "/result/agent/agent_session",
            json!([CONVERSATION, "another-conversation"]),
        ),
        ("/result/agent/tokens/letta_pid", json!("4322")),
        ("/result/agent/tokens/letta_started_at", json!("1002001")),
        ("/result/agent/tokens/letta_scope", json!("wrong-scope")),
        ("/result/agent/tokens", Value::Null),
    ] {
        let mut payload = identity();
        *payload.pointer_mut(pointer).unwrap() = invalid;
        let mut io = MockTerminal {
            herdr: [Ok(payload)].into(),
            ..Default::default()
        };
        let result = focus_with(&REQUEST, &mut io).unwrap();
        assert!(!result.is_exact_match(), "{pointer}");
        assert_eq!(
            io.commands,
            ["agent.get", "Ghostty exact", "Ghostty activate"],
            "{pointer}"
        );
        assert_eq!(
            result.message(),
            "Herdr focus unavailable · Activated Ghostty · exact terminal not found",
        );
    }
}

#[test]
fn invalid_target_shapes_do_not_reach_herdr_transport() {
    for target in [
        HerdrFocusTarget {
            pane_id: "w3:pA8;other",
            ..TARGET
        },
        HerdrFocusTarget {
            pane_id: "w:p1",
            ..TARGET
        },
        HerdrFocusTarget {
            pane_id: "w3:p",
            ..TARGET
        },
        HerdrFocusTarget {
            socket_path: "relative.sock",
            ..TARGET
        },
        HerdrFocusTarget {
            socket_path: "/fixture/not-socket.txt",
            ..TARGET
        },
        HerdrFocusTarget {
            source_pid: 0,
            ..TARGET
        },
        HerdrFocusTarget {
            source_started_at_ms: 0,
            ..TARGET
        },
    ] {
        let mut io = MockTerminal::default();
        let request = TerminalFocusRequest {
            herdr_target: Some(target),
            ..REQUEST
        };
        let result = focus_with(&request, &mut io).unwrap();
        assert_eq!(io.commands, ["Ghostty exact", "Ghostty activate"]);
        assert_eq!(
            result,
            TerminalFocusOutcome::ActivatedGhostty {
                herdr_unavailable: true
            }
        );
    }
}

#[test]
fn response_errors_and_missing_acknowledgement_prevent_exact_herdr_result() {
    for bad_ack in [
        Ok(json!({ "id": "another-request", "result": { "type": "ok" } })),
        Ok(json!({ "error": { "message": "not available" }, "result": { "type": "ok" } })),
        Ok(json!({})),
        Ok(json!({ "result": null })),
        Ok(json!({ "result": false })),
        Err("deadline".to_owned()),
    ] {
        let mut io = MockTerminal {
            herdr: [Ok(identity()), bad_ack].into(),
            ..Default::default()
        };
        let result = focus_with(&REQUEST, &mut io).unwrap();
        assert!(!result.is_exact_match());
        assert_eq!(
            io.commands,
            [
                "agent.get",
                "agent.focus",
                "Ghostty exact",
                "Ghostty activate"
            ]
        );
    }
}

#[test]
fn exact_ghostty_fallback_reports_success_after_herdr_failure() {
    let mut io = MockTerminal {
        herdr: [Err("synthetic unavailable socket".into())].into(),
        ghostty: Some(Ok(Some("/fixture/project · terminal".into()))),
        ..Default::default()
    };
    let result = focus_with(&REQUEST, &mut io).unwrap();
    assert!(result.is_exact_match());
    assert_eq!(
        result.message(),
        "Focused Ghostty · /fixture/project · terminal"
    );
    assert_eq!(io.commands, ["agent.get", "Ghostty exact"]);
}

#[test]
fn ghostty_script_failure_falls_back_to_activation_and_preserves_activation_failure() {
    let request = TerminalFocusRequest {
        herdr_target: None,
        ..REQUEST
    };
    let mut io = MockTerminal {
        ghostty: Some(Err("synthetic script error".into())),
        ..Default::default()
    };
    let result = focus_with(&request, &mut io).unwrap();
    assert!(!result.is_exact_match());
    assert_eq!(
        result.message(),
        "Activated Ghostty · exact terminal not found"
    );
    assert_eq!(io.commands, ["Ghostty exact", "Ghostty activate"]);

    io.activation = [Err("synthetic activation failure".into())].into();
    assert_eq!(
        focus_with(&request, &mut io).unwrap_err(),
        "synthetic activation failure"
    );
}

#[test]
fn failed_host_activation_does_not_claim_herdr_success() {
    let mut io = MockTerminal {
        herdr: [Ok(identity()), Ok(json!({ "result": { "type": "ok" } }))].into(),
        activation: [Err("synthetic activation failure".into()), Ok(())].into(),
        ..Default::default()
    };
    let result = focus_with(&REQUEST, &mut io).unwrap();
    assert_eq!(
        result,
        TerminalFocusOutcome::ActivatedGhostty {
            herdr_unavailable: true
        }
    );
    assert_eq!(
        io.commands,
        [
            "agent.get",
            "agent.focus",
            "Ghostty activate",
            "Ghostty exact",
            "Ghostty activate"
        ]
    );
}
