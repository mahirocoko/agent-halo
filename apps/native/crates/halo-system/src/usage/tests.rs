use super::*;

fn agy_cli_fixture() -> Value {
    serde_json::from_str(include_str!("../../tests/fixtures/agy-cli-usage.json")).unwrap()
}

#[test]
fn antigravity_cli_preserves_real_fractions_and_reset_absence() {
    let snapshot = parse_antigravity_cli_usage(&agy_cli_fixture()).unwrap();
    assert_eq!(snapshot.lines.len(), 4);
    let expected = [
        ("Gemini 5h", 1.33, Some("2026-10-21T12:38:41Z")),
        ("Gemini Weekly", 39.56, Some("2026-10-24T03:35:06Z")),
        ("Claude and GPT 5h", 0.0, None),
        ("Claude and GPT Weekly", 100.0, Some("2026-10-24T11:44:04Z")),
    ];
    for (line, (label, expected_used, reset)) in snapshot.lines.iter().zip(expected) {
        let UsageMetricLine::Progress {
            label: actual,
            used,
            resets_at,
            ..
        } = line
        else {
            panic!("expected progress")
        };
        assert_eq!(actual, label);
        assert!((used - expected_used).abs() < 0.000001);
        assert_eq!(resets_at.as_deref(), reset);
    }
}

#[test]
fn antigravity_cli_rejects_turns_text_and_malformed_commands() {
    let mut fixture = agy_cli_fixture();
    fixture["num_turns"] = serde_json::json!(1);
    assert!(parse_antigravity_cli_usage(&fixture).is_none());
    fixture["num_turns"] = serde_json::json!(0);
    fixture["command"]["name"] = serde_json::json!("model");
    assert!(parse_antigravity_cli_usage(&fixture).is_none());
    assert!(
        parse_antigravity_cli_usage(&serde_json::json!({"response":"quota available"})).is_none()
    );
    fixture["command"]["name"] = serde_json::json!("usage");
    fixture["command"]["data"]["groups"] = serde_json::json!([{}]);
    assert!(parse_antigravity_cli_usage(&fixture).is_none());
}

#[test]
fn antigravity_cli_rejects_malformed_bucket_entries_instead_of_authoritative_empty() {
    for bucket in [
        serde_json::json!(null),
        serde_json::json!("not a bucket"),
        serde_json::json!({}),
        serde_json::json!({"id": 1}),
        serde_json::json!({"id": ""}),
        serde_json::json!({"id": "  "}),
        serde_json::json!({"id": " gemini-weekly", "remaining_fraction": 0.6}),
        serde_json::json!({"id": "gemini-weekly"}),
        serde_json::json!({"id": "gemini-weekly", "remaining_fraction": {}}),
        serde_json::json!({"id": "gemini-weekly", "remaining_fraction": null}),
        serde_json::json!({"id": "gemini-weekly", "remaining_fraction": "0.6"}),
        serde_json::json!({"id": "gemini-weekly", "remaining_fraction": true}),
        serde_json::json!({"id": "future-bucket", "remaining_fraction": {}}),
    ] {
        let mut fixture = agy_cli_fixture();
        fixture["command"]["data"]["groups"][0]["buckets"] = serde_json::json!([bucket]);
        assert!(parse_antigravity_cli_usage(&fixture).is_none());
    }
}

#[test]
fn antigravity_cli_validates_optional_reset_without_inventing_one() {
    for reset in [
        serde_json::json!(""),
        serde_json::json!("not a timestamp"),
        serde_json::json!(42),
        serde_json::json!({}),
    ] {
        let mut fixture = agy_cli_fixture();
        fixture["command"]["data"]["groups"][0]["buckets"][0]["reset_time"] = reset;
        assert!(parse_antigravity_cli_usage(&fixture).is_none());
    }
    let mut fixture = agy_cli_fixture();
    fixture["command"]["data"]["groups"][0]["buckets"][0]["reset_time"] = Value::Null;
    let snapshot = parse_antigravity_cli_usage(&fixture).unwrap();
    assert!(snapshot.lines.iter().any(|line| matches!(line, UsageMetricLine::Progress { label, resets_at: None, .. } if label == "Gemini Weekly")));
}

#[test]
fn antigravity_cli_accepts_empty_bucket_arrays_unknown_ids_and_excludes_argon() {
    let mut fixture = agy_cli_fixture();
    fixture["command"]["data"]["groups"] = serde_json::json!([
        {"name": "Gemini Models", "buckets": []},
        {"name": "Future Models", "buckets": [{"id": "future-bucket"}, {"id": "future-weekly", "remaining_fraction": 0.7, "reset_time": null}]},
        {"name": "Gemini 4 Argon", "buckets": [{"id": "gemini-weekly", "remaining_fraction": 0.8}]}
    ]);
    assert!(parse_antigravity_cli_usage(&fixture)
        .unwrap()
        .lines
        .is_empty());
}

#[test]
fn antigravity_cli_partial_and_empty_snapshots_do_not_fill_from_other_sources() {
    let mut fixture = agy_cli_fixture();
    fixture["command"]["data"]["groups"][0]["buckets"]
        .as_array_mut()
        .unwrap()
        .remove(0);
    let snapshot = parse_antigravity_cli_usage(&fixture).unwrap();
    assert_eq!(snapshot.lines.len(), 3);
    fixture["command"]["data"]["groups"] = serde_json::json!([]);
    assert!(parse_antigravity_cli_usage(&fixture)
        .unwrap()
        .lines
        .is_empty());
}

#[test]
fn antigravity_cli_malformed_output_cannot_enable_legacy_fallback() {
    for bytes in [b"not JSON".as_slice(), br#"{"num_turns":0,"command":{"name":"usage","data":{"groups":[{"name":"Gemini Models","buckets":[null]}]}}}"#.as_slice()] {
        assert_eq!(parse_antigravity_cli_output(bytes).unwrap_err(), AntigravityCliError::Unavailable);
    }
    assert!(parse_antigravity_cli_output(include_bytes!(
        "../../tests/fixtures/agy-cli-usage.json"
    ))
    .is_ok());
}

#[test]
fn antigravity_cli_parses_direct_groups_and_data_groups_payloads() {
    let groups = serde_json::json!([
        {
            "name": "Gemini Models",
            "buckets": [
                { "id": "gemini-5h", "remaining_fraction": 0.75, "reset_time": "2026-10-21T12:38:41Z" },
                { "id": "gemini-weekly", "remaining_fraction": 0.5, "reset_time": null }
            ]
        },
        {
            "name": "Gemini 4 Argon",
            "buckets": [
                { "id": "3p-weekly", "remaining_fraction": 0.2, "reset_time": null }
            ]
        }
    ]);
    for payload in [
        serde_json::json!({ "groups": groups.clone() }),
        serde_json::json!({ "data": { "groups": groups } }),
    ] {
        let snapshot = parse_antigravity_cli_usage(&payload).unwrap();
        assert_eq!(snapshot.lines.len(), 2);
        let UsageMetricLine::Progress {
            label,
            used,
            resets_at,
            ..
        } = &snapshot.lines[0]
        else {
            panic!("expected progress")
        };
        assert_eq!(label, "Gemini 5h");
        assert!((used - 25.0).abs() < 0.000001);
        assert_eq!(resets_at.as_deref(), Some("2026-10-21T12:38:41Z"));
        let UsageMetricLine::Progress {
            label,
            used,
            resets_at,
            ..
        } = &snapshot.lines[1]
        else {
            panic!("expected progress")
        };
        assert_eq!(label, "Gemini Weekly");
        assert!((used - 50.0).abs() < 0.000001);
        assert_eq!(resets_at.as_deref(), None);
    }
}

#[test]
fn antigravity_cli_rejects_malformed_direct_payloads_and_fails_closed() {
    for payload in [
        serde_json::json!({ "groups": "bad" }),
        serde_json::json!({ "data": { "groups": null } }),
        serde_json::json!({ "groups": [{}] }),
        serde_json::json!({ "groups": [{ "name": "Gemini Models", "buckets": [null] }] }),
        serde_json::json!({ "groups": [{ "name": "Gemini Models", "buckets": [{ "id": "gemini-5h" }] }] }),
        serde_json::json!({ "groups": [{ "name": "Gemini Models", "buckets": [{ "id": "gemini-5h", "remaining_fraction": 0.5, "reset_time": "bad" }] }] }),
        serde_json::json!({ "num_turns": 0, "groups": [] }),
        serde_json::json!({ "command": { "name": "usage" }, "groups": [] }),
    ] {
        let bytes = serde_json::to_vec(&payload).unwrap();
        assert_eq!(
            parse_antigravity_cli_output(&bytes).unwrap_err(),
            AntigravityCliError::Unavailable
        );
    }
}

#[test]
fn antigravity_cli_classifies_not_signed_in_vs_unavailable() {
    for message in [
        "Please sign in first",
        "ERROR: Not signed in.",
        "Authentication required to query usage",
        "Please visit the URL to log in: https://example.com",
    ] {
        assert!(is_antigravity_cli_not_signed_in(message.as_bytes(), b""));
        assert!(is_antigravity_cli_not_signed_in(b"", message.as_bytes()));
        assert_eq!(
            interpret_antigravity_cli_output(&AntigravityCliOutput {
                success: false,
                stdout: Some(Vec::new()),
                stderr: message.as_bytes().to_vec(),
            })
            .unwrap_err(),
            AntigravityCliError::NotSignedIn
        );
        assert_eq!(
            interpret_antigravity_cli_output(&AntigravityCliOutput {
                success: true,
                stdout: Some(message.as_bytes().to_vec()),
                stderr: Vec::new(),
            })
            .unwrap_err(),
            AntigravityCliError::NotSignedIn
        );
    }

    assert!(!is_antigravity_cli_not_signed_in(
        b"network timeout",
        b"503"
    ));
    assert_eq!(
        interpret_antigravity_cli_output(&AntigravityCliOutput {
            success: false,
            stdout: Some(Vec::new()),
            stderr: b"temporary backend error".to_vec(),
        })
        .unwrap_err(),
        AntigravityCliError::Unavailable
    );
    assert_eq!(
        interpret_antigravity_cli_output(&AntigravityCliOutput {
            success: true,
            stdout: Some(br#"{"groups":[{"name":"Gemini Models","buckets":[null]}]}"#.to_vec()),
            stderr: Vec::new(),
        })
        .unwrap_err(),
        AntigravityCliError::Unavailable
    );
    assert_eq!(
        interpret_antigravity_cli_output(&AntigravityCliOutput {
            success: true,
            stdout: None,
            stderr: Vec::new(),
        })
        .unwrap_err(),
        AntigravityCliError::Unavailable
    );
}

#[test]
fn antigravity_cli_detects_unknown_command_fallback_errors() {
    for message in [
        "Error: unknown command \"usage\"",
        "unknown flag: --json",
        "flag provided but not defined: -json",
        "Unrecognized subcommand 'usage'",
    ] {
        assert!(is_antigravity_cli_unknown_command(message.as_bytes(), b""));
        assert!(is_antigravity_cli_unknown_command(b"", message.as_bytes()));
    }
    assert!(!is_antigravity_cli_unknown_command(
        b"",
        b"Not signed in. Run agy login."
    ));
    assert!(!is_antigravity_cli_unknown_command(
        b"",
        b"request timed out"
    ));
}

fn claude_auth(access_token: &str, refresh_token: &str) -> ClaudeAuthState {
    ClaudeAuthState {
        credentials: ClaudeCredentialsFile {
            claude_ai_oauth: Some(ClaudeOauth {
                access_token: Some(access_token.to_string()),
                refresh_token: Some(refresh_token.to_string()),
                expires_at: None,
                subscription_type: None,
                rate_limit_tier: None,
                scopes: Some(vec!["user:profile".to_string()]),
            }),
        },
        service_name: Some("Claude Code-credentials".to_string()),
        file_path: None,
        inference_only: false,
        oauth_config: ClaudeOauthConfig {
            usage_url: CLAUDE_USAGE_URL.to_string(),
            refresh_url: CLAUDE_REFRESH_URL.to_string(),
            client_id: CLAUDE_CLIENT_ID.to_string(),
            oauth_file_suffix: String::new(),
        },
    }
}

#[test]
fn claude_environment_token_is_a_fallback_not_a_stored_login_override() {
    let stored = claude_auth("stored-access", "stored-refresh");
    let candidates = claude_auth_candidates_from(
        vec![stored.clone()],
        Some("environment-access".to_string()),
        stored.oauth_config.clone(),
    );

    assert_eq!(candidates.len(), 2);
    assert_eq!(
        claude_access_token(&candidates[0]).as_deref(),
        Ok("stored-access")
    );
    assert!(!candidates[0].inference_only);
    assert_eq!(
        claude_access_token(&candidates[1]).as_deref(),
        Ok("environment-access")
    );
    assert!(candidates[1].inference_only);
}

#[test]
fn claude_last_good_cache_is_credential_scoped() {
    let first = claude_auth("first-access", "first-refresh");
    let second = claude_auth("second-access", "second-refresh");
    let snapshot = UsageSnapshot {
        provider_id: UsageProvider::Claude,
        display_name: "Claude Code".to_string(),
        plan: Some("Max".to_string()),
        lines: vec![],
        fetched_at: now_iso(),
    };

    store_claude_last_good(&first, snapshot);
    assert!(read_claude_last_good(&first).is_some());
    assert!(read_claude_last_good(&second).is_none());
}

#[test]
fn claude_rate_limit_keeps_the_last_good_timestamp() {
    let auth = claude_auth("rate-limit-access", "rate-limit-refresh");
    let snapshot = UsageSnapshot {
        provider_id: UsageProvider::Claude,
        display_name: "Claude Code".to_string(),
        plan: Some("Max".to_string()),
        lines: vec![],
        fetched_at: "2026-07-25T12:00:00Z".to_string(),
    };

    store_claude_last_good(&auth, snapshot);
    let rate_limited = claude_rate_limited_snapshot(&auth, Some(60));

    assert_eq!(rate_limited.fetched_at, "2026-07-25T12:00:00Z");
    assert!(rate_limited
        .lines
        .iter()
        .any(|line| matches!(line, UsageMetricLine::Text { label, .. } if label == "Status")));
}

#[test]
fn codex_history_cache_identity_includes_account_and_home() {
    let base_auth = CodexAuthFile {
        openai_api_key: None,
        tokens: Some(CodexAuthTokens {
            access_token: Some("access".to_string()),
            refresh_token: Some("refresh".to_string()),
            id_token: None,
            account_id: Some("account-a".to_string()),
        }),
        last_refresh: None,
    };
    let first = CodexAuthState {
        auth: base_auth.clone(),
        source: CodexAuthSource::File(PathBuf::from("/tmp/codex-a/auth.json")),
    };
    let mut other_account = base_auth;
    other_account.tokens.as_mut().unwrap().account_id = Some("account-b".to_string());
    let second = CodexAuthState {
        auth: other_account,
        source: CodexAuthSource::File(PathBuf::from("/tmp/codex-a/auth.json")),
    };

    assert_ne!(
        codex_ccusage_cache_key(&first),
        codex_ccusage_cache_key(&second)
    );
}

#[test]
fn codex_history_day_keys_follow_the_given_local_offset() {
    let now = time::Date::from_calendar_date(2026, time::Month::July, 25)
        .unwrap()
        .with_hms(0, 30, 0)
        .unwrap()
        .assume_offset(time::UtcOffset::from_hms(7, 0, 0).unwrap());
    let (today, yesterday) = codex_history_day_keys(now);

    assert_eq!(today, "2026-07-25");
    assert_eq!(yesterday, "2026-07-24");
    assert_eq!(codex_ccusage_since_string_at(now, 30), "20260625");
}

#[test]
fn ccusage_runner_stays_on_the_replay_safe_pinned_version() {
    assert_eq!(CCUSAGE_PACKAGE, "ccusage@20.0.18");
}

#[test]
fn ccusage_publication_caches_before_releasing_waiters() {
    let cache = Mutex::new(None);
    let in_flight = Mutex::new(HashSet::from(["account-key".to_string()]));
    let usage = CcusageDailyUsage { daily: vec![] };

    publish_codex_ccusage_usage(&cache, &in_flight, "account-key".to_string(), &usage);

    assert!(cached_codex_ccusage_usage(&cache, "account-key").is_some());
    assert!(!in_flight.lock().unwrap().contains("account-key"));
}

#[test]
fn cursor_session_uses_workos_jwt_subject() {
    let payload = URL_SAFE_NO_PAD.encode(r#"{"sub":"workos|user-42"}"#);
    let access_token = format!("header.{payload}.signature");

    let session = cursor_session_from_access_token(&access_token).unwrap();

    assert_eq!(session.user_id, "user-42");
    assert_eq!(session.cookie_value, format!("user-42%3A%3A{access_token}"));
    assert!(cursor_session_from_access_token("not-a-jwt").is_none());
}

#[test]
fn cursor_export_parser_handles_quoted_rows_and_skips_bad_tokens() {
    let csv = concat!(
        "Date,Model,Input (w/ Cache Write),Input (w/o Cache Write),Cache Read,Output Tokens\n",
        "2026-07-24T23:30:00Z,\"gpt, test\",1,\"2,000\",3,4\n",
        "2026-07-25T01:30:00Z,bad-model,invalid,2,3,4\n",
        "2026-07-25T01:30:00Z,claude,5,,7,8\n"
    );
    let offset = time::UtcOffset::from_hms(7, 0, 0).unwrap();

    let export = parse_cursor_usage_export(csv, offset).unwrap();

    assert_eq!(export.daily.len(), 1);
    assert_eq!(export.daily[0].date, "2026-07-25");
    assert_eq!(export.daily[0].total_tokens, 2_028);
    assert_eq!(export.daily[0].models["gpt, test"], 2_008);
    assert_eq!(export.daily[0].models["claude"], 20);
    assert!(parse_cursor_usage_export("Date,Model\n", offset).is_err());
    assert!(parse_cursor_usage_export("Date,Model,Input (w/ Cache Write),Input (w/o Cache Write),Cache Read,Output Tokens\n\"unterminated", offset).is_err());
}

#[test]
fn cursor_export_aggregation_appends_history_without_pricing() {
    let export = CursorUsageExport {
        daily: vec![
            CursorUsageExportDay {
                date: "2026-07-24".to_string(),
                total_tokens: 400,
                models: BTreeMap::from([("claude".to_string(), 400)]),
            },
            CursorUsageExportDay {
                date: "2026-07-25".to_string(),
                total_tokens: 600,
                models: BTreeMap::from([("claude".to_string(), 100), ("gpt".to_string(), 500)]),
            },
        ],
    };
    let now = time::Date::from_calendar_date(2026, time::Month::July, 25)
        .unwrap()
        .with_hms(12, 0, 0)
        .unwrap()
        .assume_offset(time::UtcOffset::UTC);
    let mut snapshot = UsageSnapshot {
        provider_id: UsageProvider::Cursor,
        display_name: "Cursor".to_string(),
        plan: None,
        lines: vec![],
        fetched_at: now_iso(),
    };

    append_cursor_usage_export(&mut snapshot, &export, now);

    assert!(snapshot.lines.iter().any(|line| matches!(line, UsageMetricLine::Text { label, value } if label == "Today" && value == "600 tokens")));
    assert!(snapshot.lines.iter().any(|line| matches!(line, UsageMetricLine::Text { label, value } if label == "Yesterday" && value == "400 tokens")));
    assert!(snapshot.lines.iter().any(|line| matches!(line, UsageMetricLine::Text { label, value } if label == "Last 30 Days" && value == "1K tokens")));
    assert!(snapshot.lines.iter().any(|line| matches!(line, UsageMetricLine::BarChart { label, points, .. } if label == "Usage Trend" && points.len() == 2)));
    assert!(snapshot.lines.iter().any(|line| matches!(line, UsageMetricLine::Text { label, value } if label == "gpt" && value == "50%")));
}

#[test]
fn codex_reset_credits_prefer_dedicated_expiries_and_fallback_to_embedded_count() {
    let usage: CodexUsageEnvelope = serde_json::from_value(serde_json::json!({
        "rate_limit_reset_credits": { "available_count": 1 }
    }))
    .unwrap();
    let dedicated: CodexResetCreditsEnvelope = serde_json::from_value(serde_json::json!({
        "available_count": 2,
        "credits": [
            { "status": "available", "expires_at": "2026-08-03T12:00:00Z" },
            { "status": "consumed", "expires_at": "2026-08-01T12:00:00Z" },
            { "expires_at": "2026-08-01T09:00:00Z" }
        ]
    }))
    .unwrap();

    let (available, expiries) = read_codex_reset_credits(&usage, Some(&dedicated)).unwrap();

    assert_eq!(available, 2);
    assert_eq!(expiries.len(), 2);
    assert!(format_reset_credit_value(available, &expiries).starts_with("2 available · expires "));

    let malformed_dedicated: CodexResetCreditsEnvelope =
        serde_json::from_value(serde_json::json!({ "available_count": "unknown", "credits": [] }))
            .unwrap();
    assert_eq!(
        read_codex_reset_credits(&usage, Some(&malformed_dedicated)).map(|(count, _)| count),
        Some(1)
    );
}

#[test]
fn codex_mapping_classifies_windows_and_only_surfaces_spark() {
    let usage: CodexUsageEnvelope = serde_json::from_value(serde_json::json!({
        "rate_limit": {
            "primary_window": { "used_percent": 10, "limit_window_seconds": 604800 },
            "secondary_window": { "used_percent": 20, "limit_window_seconds": 18000 }
        },
        "additional_rate_limits": [
            {
                "limit_name": "GPT-5.4-Codex",
                "rate_limit": { "primary_window": { "used_percent": 30 } }
            },
            {
                "metered_feature": "GPT-5.3-Codex-Spark",
                "rate_limit": {
                    "primary_window": { "used_percent": 40, "limit_window_seconds": 18000 },
                    "secondary_window": { "used_percent": 50, "limit_window_seconds": 604800 }
                }
            }
        ]
    }))
    .unwrap();

    let snapshot = build_codex_usage_snapshot(usage, &reqwest::header::HeaderMap::new(), None);
    let labels = snapshot
        .lines
        .iter()
        .filter_map(|line| match line {
            UsageMetricLine::Progress { label, .. } => Some(label.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>();

    assert_eq!(labels, ["Session", "Weekly", "Spark", "Spark Weekly"]);
    assert!(!labels.iter().any(|label| label.contains("5.4")));
}

// Local HTTP fixtures only: never construct the production usage client or read auth.
fn antigravity_mock_host(
    status: u16,
    body: &str,
) -> (String, std::thread::JoinHandle<Option<String>>) {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    listener.set_nonblocking(true).unwrap();
    let body = body.to_string();
    let handle = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let mut stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    if std::time::Instant::now() >= deadline {
                        return None;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(error) => panic!("mock accept failed: {error}"),
            }
        };
        // Accepted sockets can inherit the listener's nonblocking mode.
        // Use a blocking stream so the read timeout governs request arrival.
        stream.set_nonblocking(false).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut request = Vec::new();
        let mut buffer = [0; 2048];
        loop {
            let count = stream.read(&mut buffer).unwrap();
            assert!(count > 0, "incomplete mock request");
            request.extend_from_slice(&buffer[..count]);
            if let Some(end) = request.windows(4).position(|bytes| bytes == b"\r\n\r\n") {
                let headers = String::from_utf8_lossy(&request[..end]);
                let length = headers
                    .lines()
                    .find_map(|line| {
                        let (key, value) = line.split_once(':')?;
                        key.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().unwrap())
                    })
                    .unwrap_or(0);
                if request.len() >= end + 4 + length {
                    break;
                }
            }
        }
        write!(stream, "HTTP/1.1 {status} Fixture\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        Some(String::from_utf8(request).unwrap())
    });
    (url, handle)
}

fn antigravity_mock_fetch(
    first: (u16, &str),
    second: (u16, &str),
) -> Result<Option<Vec<UsageMetricLine>>, AntigravityCloudError> {
    let (first_url, first_server) = antigravity_mock_host(first.0, first.1);
    let (second_url, second_server) = antigravity_mock_host(second.0, second.1);
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(2))
        .build()
        .unwrap();
    let result =
        fetch_antigravity_cloud_quota_lines(&client, "fixture-token", &[&first_url, &second_url]);
    for server in [first_server, second_server] {
        let request = server.join().unwrap().expect("expected host request");
        assert!(request.starts_with("POST /v1internal:retrieveUserQuotaSummary HTTP/1.1"));
        assert!(request
            .to_lowercase()
            .contains("authorization: bearer fixture-token"));
        assert!(request.ends_with("{}"));
    }
    result
}

#[test]
fn antigravity_cloud_merges_complementary_hosts_first_usable_wins() {
    let first = r#"{"groups":[{"buckets":[
        {"bucketId":"gemini-5h"},
        {"bucketId":"gemini-5h","remainingFraction":"NaN"},
        {"bucketId":"3p-5h","remainingFraction":0.8},
        {"bucketId":"3p-5h","remainingFraction":0.1}
    ]}]}"#;
    let second = r#"{"response":{"groups":[{"buckets":[
        {"bucketId":"gemini-5h","remainingFraction":0.7},
        {"bucketId":"gemini-weekly","remainingFraction":0.6},
        {"bucketId":"3p-5h","remainingFraction":0.2},
        {"bucketId":"3p-weekly","remainingFraction":0.5}
    ]}]}}"#;
    let lines = antigravity_mock_fetch((200, first), (200, second))
        .unwrap()
        .unwrap();
    let used = lines
        .iter()
        .map(|line| match line {
            UsageMetricLine::Progress { used, .. } => *used,
            _ => unreachable!(),
        })
        .collect::<Vec<_>>();
    for (actual, expected) in used.iter().zip([30.0, 40.0, 20.0, 50.0]) {
        assert!((actual - expected).abs() < 0.000001);
    }
}

#[test]
fn antigravity_cloud_tolerates_host_errors_and_malformed_summaries() {
    let valid = r#"{"groups":[{"buckets":[{"bucketId":"gemini-5h","remainingFraction":0.5}]}]}"#;
    for status in [401, 403, 500] {
        for reverse in [false, true] {
            let (first, second) = if reverse {
                ((200, valid), (status, "{}"))
            } else {
                ((status, "{}"), (200, valid))
            };
            assert_eq!(
                antigravity_mock_fetch(first, second)
                    .unwrap()
                    .unwrap()
                    .len(),
                1
            );
        }
    }
    for malformed in ["not-json", "{}", r#"{"groups":null}"#] {
        assert_eq!(
            antigravity_mock_fetch((200, malformed), (200, valid))
                .unwrap()
                .unwrap()
                .len(),
            1
        );
    }
    assert!(antigravity_mock_fetch((200, "{}"), (200, "{}"))
        .unwrap()
        .is_none());
    assert!(
        antigravity_mock_fetch((200, r#"{"groups":[]}"#), (500, "{}"))
            .unwrap()
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        antigravity_mock_fetch((401, "{}"), (403, "{}")).unwrap_err(),
        AntigravityCloudError::Auth
    );
    assert_eq!(
        antigravity_mock_fetch((500, "{}"), (200, "not-json")).unwrap_err(),
        AntigravityCloudError::Unavailable
    );
}

#[test]
fn antigravity_cloud_continues_after_connection_failure() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let failed_url = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let (url, server) = antigravity_mock_host(200, r#"{"groups":[]}"#);
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(2))
        .build()
        .unwrap();
    assert!(
        fetch_antigravity_cloud_quota_lines(&client, "fixture", &[&failed_url, &url])
            .unwrap()
            .unwrap()
            .is_empty()
    );
    assert!(server.join().unwrap().is_some());
}

#[test]
fn antigravity_cloud_skips_fallback_only_for_complete_non_argon_summary() {
    let shared = serde_json::json!({"buckets": [
        {"bucketId":"gemini-5h","remainingFraction":0.5},
        {"bucketId":"gemini-weekly","remainingFraction":0.5},
        {"bucketId":"3p-5h","remainingFraction":0.5},
        {"bucketId":"3p-weekly","remainingFraction":0.5}
    ]});
    let complete = serde_json::json!({"groups":[shared.clone()]}).to_string();
    let (url, server) = antigravity_mock_host(200, &complete);
    let (unused_url, unused_server) = antigravity_mock_host(500, "{}");
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .build()
        .unwrap();
    assert_eq!(
        fetch_antigravity_cloud_quota_lines(&client, "fixture", &[&url, &unused_url])
            .unwrap()
            .unwrap()
            .len(),
        4
    );
    assert!(server.join().unwrap().is_some());
    assert!(unused_server.join().unwrap().is_none());

    let mut argon = shared;
    argon["displayName"] = serde_json::json!("Gemini 4 Argon");
    let argon_only = serde_json::json!({"groups":[argon]}).to_string();
    assert!(
        build_antigravity_quota_summary_lines(&serde_json::from_str(&argon_only).unwrap())
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        antigravity_mock_fetch((200, &argon_only), (200, &complete))
            .unwrap()
            .unwrap()
            .len(),
        4
    );
}

#[test]
fn antigravity_cloud_request_metadata_and_paid_tier_mapping() {
    assert_eq!(
        AGY_CLOUD_CODE_BASE_URLS[0],
        "https://cloudcode-pa.googleapis.com"
    );
    let body = antigravity_load_code_assist_body();
    assert_eq!(
        body,
        serde_json::json!({"metadata":{"ideType":"ANTIGRAVITY","platform":"PLATFORM_UNSPECIFIED","pluginType":"GEMINI"}})
    );
    let ua = antigravity_client_user_agent();
    assert!(ua.starts_with("antigravity/2.24.0 (aidev_client; os_type=darwin; arch="));
    assert!(ua.ends_with(if cfg!(target_arch = "aarch64") {
        "arm64)"
    } else {
        "amd64)"
    }));
    for (id, expected) in [
        ("g1-pro-tier", "Pro"),
        ("g1-ultra-tier", "Ultra"),
        ("g1-ultra-lite-tier", "Ultra Lite"),
    ] {
        assert_eq!(
            read_antigravity_cloud_plan(&serde_json::json!({"paidTier":{"id":id,"name":"wrong"}}))
                .as_deref(),
            Some(expected)
        );
    }
    assert_eq!(read_antigravity_cloud_plan(&serde_json::json!({"paidTier":{"id":"future","name":"Custom"},"currentTier":{"name":"Free"}})).as_deref(), Some("Custom"));
    assert_eq!(
        read_antigravity_cloud_plan(&serde_json::json!({"currentTier":{"name":"Free"}})).as_deref(),
        Some("Free")
    );
    assert!(read_antigravity_cloud_plan(
        &serde_json::json!({"allowedTiers":[{"id":"g1-pro-tier"}]})
    )
    .is_none());
}

#[test]
fn antigravity_summary_uses_only_exact_supported_bucket_ids() {
    let response = serde_json::json!({
        "groups": [{ "buckets": [
            { "bucketId": "gemini-5h", "displayName": "Renamed", "remainingFraction": 0.8 },
            { "bucketId": "3p-weekly", "remainingFraction": 0.4 },
            { "bucketId": "gemini-image-5h", "remainingFraction": 0.1 },
            { "bucketId": "gemini-weekly" }
        ] }]
    });

    let lines = build_antigravity_quota_summary_lines(&response).unwrap();
    let labels = lines
        .iter()
        .map(|line| match line {
            UsageMetricLine::Progress { label, .. } => label.as_str(),
            _ => unreachable!(),
        })
        .collect::<Vec<_>>();

    assert_eq!(labels, ["Gemini 5h", "Claude and GPT Weekly"]);
}

#[test]
fn antigravity_valid_empty_summary_is_authoritative_no_data() {
    let response = serde_json::json!({ "groups": [] });

    assert!(matches!(
        build_antigravity_quota_summary_lines(&response),
        Some(lines) if lines.is_empty()
    ));
    assert!(build_antigravity_quota_summary_lines(&serde_json::json!({})).is_none());
}

#[test]
fn antigravity_cloud_auth_unwraps_the_agy_keychain_shape() {
    let payload = r#"{"token":{"access_token":"access","refresh_token":"refresh"}}"#;
    let wrapped = format!("go-keyring-base64:{}", STANDARD.encode(payload));
    let text = unwrap_go_keyring(&wrapped).unwrap();
    let value: Value = serde_json::from_str(&text).unwrap();

    assert_eq!(
        find_antigravity_auth_string(&value, &["access_token"]),
        Some("access".to_string())
    );
    assert_eq!(
        find_antigravity_auth_string(&value, &["refresh_token"]),
        Some("refresh".to_string())
    );
}

#[test]
fn antigravity_oauth_client_reads_local_config_shape_without_bundled_secret() {
    let value = serde_json::json!({
        "client_id": "local-client-id",
        "client_secret": "local-client-secret"
    });

    assert_eq!(
        parse_antigravity_oauth_client(&value),
        Some((
            "local-client-id".to_string(),
            "local-client-secret".to_string()
        ))
    );
    assert!(parse_antigravity_oauth_client(&serde_json::json!({
        "client_id": "local-client-id"
    }))
    .is_none());
}

#[test]
fn antigravity_cloud_summary_accepts_the_bare_remote_envelope() {
    let response = serde_json::json!({
        "response": { "groups": [{ "buckets": [
            { "bucketId": "gemini-5h", "remainingFraction": 0.75 }
        ] }] }
    });

    let lines = build_antigravity_quota_summary_lines(&response).unwrap();

    assert!(matches!(
        lines.first(),
        Some(UsageMetricLine::Progress { label, used, .. })
            if label == "Gemini 5h" && *used == 25.0
    ));
}

#[test]
fn cursor_cache_publication_requires_a_successful_direct_period_read() {
    use std::cell::Cell;

    let mut auth = CursorAuthState {
        access_token: Some("fixture-expired-access".into()),
        refresh_token: Some("fixture-refresh".into()),
        source: CursorAuthSource::Keychain,
    };
    let published = Cell::new(0);
    let error = read_cursor_period_usage(
        &mut auth,
        |_| Err(CodexUsageFetchError::RateLimited(Some(30))),
        |_| panic!("rate limit must not refresh credentials"),
        |_| published.set(published.get() + 1),
    )
    .unwrap_err();
    assert_eq!(error, "Cursor usage is rate limited. Try again shortly.");
    assert_eq!(published.get(), 0);

    let direct_usage = serde_json::json!({
        "billingCycleEnd": 1_790_000_000_000_i64,
        "planUsage": { "autoPercentUsed": 20 },
    });
    let result = read_cursor_period_usage(
        &mut auth,
        |auth| {
            if auth.access_token.as_deref() == Some("fixture-fresh-access") {
                Ok(direct_usage.clone())
            } else {
                Err(CodexUsageFetchError::Auth)
            }
        },
        |auth| {
            auth.access_token = Some("fixture-fresh-access".into());
            Ok(())
        },
        |usage| {
            assert_eq!(usage, &direct_usage);
            published.set(published.get() + 1);
        },
    )
    .unwrap();
    assert_eq!(result, direct_usage);
    assert_eq!(published.get(), 1);
}

#[test]
fn antigravity_cli_command_strips_host_acp_session_env_overrides() {
    use std::ffi::OsStr;

    let command =
        build_antigravity_cli_command(&["usage", "--json"], "/tmp/bin", Path::new("/tmp/home"));
    let envs: BTreeMap<_, _> = command.get_envs().collect();

    assert_eq!(
        envs.get(OsStr::new("PATH")),
        Some(&Some(OsStr::new("/tmp/bin")))
    );
    for key in AGY_CLI_STRIPPED_ENV_VARS {
        assert_eq!(
            envs.get(OsStr::new(key)),
            Some(&None),
            "expected {key} to be explicitly removed from child environment"
        );
    }
}
