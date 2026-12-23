use std::{
    fs,
    io::Write,
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use chrono::Utc;
#[cfg(target_os = "macos")]
use halo_runtime::SettingsReloadResult;
use halo_runtime::{
    BridgeConnection, HistoryResult, HistoryTarget, RuntimeConfig, RuntimeController,
    RuntimeSnapshot, SessionStatus, TrustedSessionTargets,
};
#[cfg(target_os = "macos")]
use halo_store::{LegacyImport, LegacyNativeFiles};
use halo_store::{SettingKey, Store};
use reqwest::blocking::Client;
use serde_json::{Value, json};

const QUESTION: &str = "synthetic private question text";
#[cfg(target_os = "macos")]
const HOST_SESSION: &str = "codex:trusted-fixture";
const HOOK_SESSION: &str = "codex:working-fixture";
const ATTENTION_SESSION: &str = "attention-fixture";
const TEST_TIMEOUT: Duration = Duration::from_secs(15);

struct LeasedChild(Child);

impl LeasedChild {
    fn close(mut self) {
        drop(self.0.stdin.take());
        let exit = Instant::now() + TEST_TIMEOUT;
        loop {
            if let Some(status) = self.0.try_wait().unwrap() {
                assert!(status.success(), "fixture child exited with {status}");
                return;
            }
            assert!(Instant::now() < exit, "fixture child failed to exit");
            thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for LeasedChild {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

struct Fixture {
    binary: PathBuf,
    directory: tempfile::TempDir,
    port: u16,
    client: Client,
}

impl Fixture {
    fn new() -> (Self, TcpListener) {
        let binary = PathBuf::from(
            std::env::var_os("HALO_BRIDGE_TEST_BINARY")
                .expect("set HALO_BRIDGE_TEST_BINARY to the isolated halo-bridge executable"),
        )
        .canonicalize()
        .unwrap();
        let directory = tempfile::tempdir().unwrap();
        let occupied = TcpListener::bind((halo_bridge::HOST, 0)).unwrap();
        let port = occupied.local_addr().unwrap().port();
        assert_ne!(port, halo_bridge::DEFAULT_PORT);
        let client = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(1))
            .build()
            .unwrap();
        (
            Self {
                binary,
                directory,
                port,
                client,
            },
            occupied,
        )
    }

    fn root(&self) -> &Path {
        self.directory.path()
    }

    fn config(&self) -> RuntimeConfig {
        RuntimeConfig::fixture(&self.binary, self.root(), self.port)
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    fn command(&self) -> Command {
        let mut command = Command::new(&self.binary);
        command.current_dir(self.root()).env("HOME", self.root());
        command
    }

    fn bridge_args(&self, command: &mut Command) {
        command
            .arg("--mod-dir")
            .arg(self.root().join("mods"))
            .arg("--port")
            .arg(self.port.to_string());
    }

    fn hook(&self, event: &str) {
        let mut command = self.command();
        command.args(["hook", "codex", "--event", event]);
        self.bridge_args(&mut command);
        let mut hook = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let input = json!({
            "session_id": "working-fixture",
            "working_directory": self.root(),
            "prompt": QUESTION,
        });
        hook.stdin
            .take()
            .unwrap()
            .write_all(input.to_string().as_bytes())
            .unwrap();
        let result = hook.wait_with_output().unwrap();
        assert!(result.status.success());
        assert_eq!(result.stdout, b"{}\n");
    }

    fn ingest(&self, event: Value) -> Value {
        self.send_ingest(event, None)
    }

    fn trusted_ingest(&self, event: Value) {
        let token = fs::read_to_string(self.root().join("mods/agent-halo.ingest-token")).unwrap();
        let response = self.send_ingest(event, Some(token.trim()));
        assert_eq!(response["runtimeTrusted"], true);
    }

    fn send_ingest(&self, event: Value, token: Option<&str>) -> Value {
        let mut request = self.client.post(self.url("/ingest")).json(&event);
        if let Some(token) = token {
            request = request.header("x-agent-halo-token", token);
        }
        let response = request.send().unwrap();
        assert_eq!(response.status(), 202);
        response.json().unwrap()
    }

    fn snapshot_wire(&self) -> Value {
        self.client
            .get(self.url("/snapshot"))
            .send()
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .unwrap()
    }

    fn assert_port_released(&self) {
        assert!(TcpStream::connect((halo_bridge::HOST, self.port)).is_err());
    }

    fn external_owner(&self) -> LeasedChild {
        let mut command = self.command();
        command
            .args(["serve", "--parent-stdio"])
            .arg("--log-file")
            .arg(self.root().join("bridge-events.ndjson"));
        self.bridge_args(&mut command);
        LeasedChild(
            command
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .spawn()
                .unwrap(),
        )
    }

    #[cfg(target_os = "macos")]
    fn legacy_owner(&self) -> LeasedChild {
        let mod_file = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../../mods/agent-halo.js")
            .canonicalize()
            .unwrap();
        let mods = self.root().join("mods");
        fs::create_dir(&mods).unwrap();
        let home = self.root().join("legacy-home");
        fs::create_dir_all(home.join(".letta")).unwrap();
        std::os::unix::fs::symlink(&mods, home.join(".letta/mods")).unwrap();
        fs::write(
            mods.join("agent-halo.config.json"),
            json!({
                "port": self.port, "logFile": self.root().join("bridge-events.ndjson"),
            })
            .to_string(),
        )
        .unwrap();
        let script = r#"
            import { pathToFileURL } from 'node:url';
            const { default: activate } = await import(pathToFileURL(process.argv[1]));
            const dispose = activate({
                capabilities: { events: { lifecycle: true, turns: true } },
                events: { on() { return () => {}; } }, diagnostics: { report() {} },
            });
            process.stdin.resume();
            process.stdin.once('end', dispose);
        "#;
        LeasedChild(
            Command::new("node")
                .args(["--input-type=module", "--eval", script])
                .arg(mod_file)
                .env_clear()
                .env("HOME", home)
                .env("PATH", std::env::var_os("PATH").unwrap_or_default())
                .current_dir(self.root())
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .spawn()
                .unwrap(),
        )
    }

    #[cfg(target_os = "macos")]
    fn trusted_host(&self) -> LeasedChild {
        let program = self.root().join("codex");
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/host.c");
        let compiler = Command::new("/usr/bin/cc")
            .args(["-Wall", "-Wextra", "-Werror", "-o"])
            .arg(&program)
            .arg(source)
            .status()
            .unwrap();
        assert!(compiler.success());
        LeasedChild(
            Command::new(program)
                .arg(&self.binary)
                .arg(self.root().join("mods"))
                .arg(self.port.to_string())
                .current_dir(self.root().canonicalize().unwrap())
                .env("HOME", self.root())
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .spawn()
                .unwrap(),
        )
    }
}

fn wait_for(
    runtime: &RuntimeController,
    pred: impl Fn(&RuntimeSnapshot) -> bool,
) -> Arc<RuntimeSnapshot> {
    let deadline = Instant::now() + TEST_TIMEOUT;
    let mut last = None;
    while Instant::now() < deadline {
        if let Some(snapshot) = runtime.drain() {
            if pred(&snapshot) {
                return snapshot;
            }
            last = Some(snapshot);
        }
        assert!(!runtime.is_stopped(), "runtime worker stopped unexpectedly");
        thread::sleep(Duration::from_millis(20));
    }
    panic!("timed out waiting for runtime projection. Latest update: {last:?}");
}

fn row(snapshot: &RuntimeSnapshot, id: &str, status: SessionStatus) -> bool {
    snapshot
        .sessions
        .iter()
        .any(|row| row.conversation_id == id && row.status == status)
}

fn target(snapshot: &RuntimeSnapshot, id: &str) -> HistoryTarget {
    snapshot
        .sessions
        .iter()
        .find(|row| row.conversation_id == id)
        .unwrap()
        .into()
}

fn has(snapshot: &RuntimeSnapshot, id: &str) -> bool {
    snapshot
        .sessions
        .iter()
        .any(|row| row.conversation_id == id)
}

fn connected(snapshot: &RuntimeSnapshot) -> bool {
    snapshot.connection == BridgeConnection::Connected
}

#[test]
#[ignore = "requires a built native halo-bridge fixture executable"]
fn native_bridge_hook_liveness_history_and_shutdown() {
    let group_session = "ก".repeat(700);
    let (fixture, occupied) = Fixture::new();
    let mut runtime = RuntimeController::start(fixture.config()).unwrap();
    let offline = wait_for(&runtime, |snapshot| {
        snapshot.connection == BridgeConnection::Disconnected
    });
    assert!(!offline.has_working_activity);
    assert_eq!(
        offline.trusted_session_targets,
        TrustedSessionTargets::Unknown
    );
    drop(occupied);
    wait_for(&runtime, |snapshot| {
        connected(snapshot)
            && snapshot.trusted_session_targets == TrustedSessionTargets::Complete(vec![])
    });
    println!("occupied loopback cleared and the native supervisor recovered");

    #[cfg(target_os = "macos")]
    {
        let host = fixture.trusted_host();
        let live = wait_for(&runtime, |snapshot| {
            row(snapshot, HOST_SESSION, SessionStatus::Working)
        });
        assert!(live.has_working_activity);
        let pid = host.0.id() as i32;
        wait_for(&runtime, |snapshot| {
            snapshot
                .trusted_session_target(HOST_SESSION)
                .is_some_and(|target| target.process_id == pid)
        });
        runtime.select_session(Some(HOST_SESSION.into())).unwrap();
        let selected = wait_for(&runtime, |snapshot| {
            snapshot
                .detail
                .as_ref()
                .is_some_and(|detail| detail.summary.conversation_id == HOST_SESSION)
        });
        assert!(
            selected
                .detail
                .as_ref()
                .unwrap()
                .events
                .iter()
                .all(|event| event.scope.runtime.is_none())
        );
        assert!(
            selected
                .recent
                .iter()
                .all(|event| event.scope.runtime.is_none())
        );
        host.close();
        let inactive = wait_for(&runtime, |snapshot| {
            row(snapshot, HOST_SESSION, SessionStatus::Inactive)
        });
        assert!(!inactive.has_working_activity);
        println!("trusted Codex hook host went from working to inactive after the real PID exited");
    }

    fixture.hook("UserPromptSubmit");
    let working = wait_for(&runtime, |snapshot| {
        row(snapshot, HOOK_SESSION, SessionStatus::Working)
    });
    assert!(working.has_working_activity);
    assert_eq!(working.notch.status, SessionStatus::Working);
    let stale_target = target(&working, HOOK_SESSION);
    let attention = json!({
        "version": 2,
        "id": "fixture-question",
        "timestamp": Utc::now().to_rfc3339(),
        "conversationId": ATTENTION_SESSION,
        "cwd": fixture.root(),
        "type": "attention_requested",
        "runtime": {"sourcePid": 42, "sourceStartedAtMs": 1, "sourceKind": "codexHost"},
        "data": { "hookEventName": "AskUserQuestion", "source": "tool", "kind": "question",
                  "toolName": "AskUserQuestion", "message": QUESTION },
    });
    assert_eq!(fixture.ingest(attention)["runtimeTrusted"], false);
    let mixed = wait_for(&runtime, |snapshot| {
        snapshot.notch.status == SessionStatus::Attention
    });
    assert!(mixed.has_working_activity);

    runtime
        .select_session(Some(ATTENTION_SESSION.into()))
        .unwrap();
    let detail_snapshot = wait_for(&runtime, |snapshot| {
        snapshot
            .detail
            .as_ref()
            .is_some_and(|detail| detail.summary.conversation_id == ATTENTION_SESSION)
    });
    let detail = detail_snapshot.detail.as_ref().unwrap();
    assert!(!serde_json::to_string(detail).unwrap().contains(QUESTION));
    assert!(
        !serde_json::to_string(&detail_snapshot.recent)
            .unwrap()
            .contains(QUESTION)
    );
    assert!(
        detail
            .events
            .iter()
            .all(|event| event.scope.runtime.is_none())
    );
    fixture.hook("Stop");
    fixture.ingest(json!({
        "version": 2,
        "id": "fixture-group-completion",
        "timestamp": Utc::now().to_rfc3339(),
        "conversationId": group_session,
        "cwd": fixture.root(),
        "type": "turn_complete",
        "data": { "hookEventName": "Stop", "source": "hook", "message": null },
    }));
    let done = wait_for(&runtime, |snapshot| {
        row(snapshot, HOOK_SESSION, SessionStatus::Done)
            && row(snapshot, &group_session, SessionStatus::Done)
    });
    assert!(!done.has_working_activity);
    runtime.select_session(Some(group_session.clone())).unwrap();
    wait_for(&runtime, |snapshot| {
        snapshot
            .detail
            .as_ref()
            .is_some_and(|detail| detail.summary.conversation_id == group_session)
    });
    assert_eq!(
        runtime
            .delete_history(vec![stale_target])
            .unwrap()
            .recv_timeout(TEST_TIMEOUT)
            .unwrap(),
        HistoryResult::Stale
    );
    assert_eq!(
        runtime
            .dismiss_completed(vec![
                target(&done, HOOK_SESSION),
                target(&done, &group_session)
            ])
            .unwrap()
            .recv_timeout(TEST_TIMEOUT)
            .unwrap(),
        HistoryResult::Applied
    );
    wait_for(&runtime, |snapshot| {
        !has(snapshot, HOOK_SESSION) && !has(snapshot, &group_session)
    });

    fixture.hook("UserPromptSubmit");
    let fresh = wait_for(&runtime, |snapshot| {
        row(snapshot, HOOK_SESSION, SessionStatus::Working)
    });
    assert!(fresh.has_working_activity);
    assert_eq!(
        runtime
            .delete_history(vec![target(&fresh, HOOK_SESSION)])
            .unwrap()
            .recv_timeout(TEST_TIMEOUT)
            .unwrap(),
        HistoryResult::Applied
    );
    let removed = wait_for(&runtime, |snapshot| !has(snapshot, HOOK_SESSION));
    assert!(!removed.has_working_activity);
    assert_eq!(removed.notch.status, SessionStatus::Attention);

    runtime.request_shutdown();
    runtime.shutdown_and_wait().unwrap();
    fixture.assert_port_released();
    let store = Store::open(fixture.root().join("settings").canonicalize().unwrap()).unwrap();
    let settings = store.snapshot().unwrap();
    assert!(settings.values[&SettingKey::DeletedSessions][HOOK_SESSION].is_i64());
    #[cfg(target_os = "macos")]
    assert!(
        settings.values[&SettingKey::RuntimeEndedIdentities]["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["key"].as_str().unwrap().ends_with(HOST_SESSION))
    );
    let cache = fs::read_to_string(fixture.root().join("settings/presence-history.json")).unwrap();
    let log = fs::read_to_string(fixture.root().join("bridge-events.ndjson")).unwrap();
    assert!(cache.contains(ATTENTION_SESSION));
    assert!(!cache.contains(HOOK_SESSION));
    assert!(log.contains(HOOK_SESSION));
    assert!(!cache.contains(QUESTION));
    assert!(!log.contains(QUESTION));
    println!(
        "attention won the notch while separate work held power, and delete purged the private cache"
    );

    let externally_owned = fixture.external_owner();
    let restarted = RuntimeController::start(fixture.config()).unwrap();
    let restored = wait_for(&restarted, |snapshot| {
        connected(snapshot) && snapshot.notch.status == SessionStatus::Attention
    });
    assert!(!has(&restored, HOOK_SESSION));
    assert!(!has(&restored, &group_session));
    assert!(!restored.has_working_activity);
    #[cfg(target_os = "macos")]
    assert!(row(&restored, HOST_SESSION, SessionStatus::Inactive));

    fixture.hook("UserPromptSubmit");
    restarted
        .select_session(Some(HOOK_SESSION.to_owned()))
        .unwrap();
    let resumed = wait_for(&restarted, |snapshot| {
        row(snapshot, HOOK_SESSION, SessionStatus::Working) && snapshot.detail.is_some()
    });
    assert_eq!(resumed.detail.as_ref().unwrap().events.len(), 1);
    assert!(resumed.has_working_activity);
    restarted.shutdown_and_wait().unwrap();
    assert!(
        fixture
            .client
            .get(fixture.url("/health"))
            .send()
            .unwrap()
            .status()
            .is_success()
    );
    let recovering = RuntimeController::start(fixture.config()).unwrap();
    wait_for(&recovering, |snapshot| {
        connected(snapshot) && snapshot.has_working_activity
    });
    externally_owned.close();
    let offline = wait_for(&recovering, |snapshot| {
        snapshot.connection == BridgeConnection::Disconnected
    });
    assert!(!offline.has_working_activity);
    let recovered = wait_for(&recovering, |snapshot| {
        connected(snapshot) && snapshot.has_working_activity
    });
    assert!(row(&recovered, HOOK_SESSION, SessionStatus::Working));
    recovering.shutdown_and_wait().unwrap();
    fixture.assert_port_released();
    println!(
        "restart honored deletion and ended identities on replay, and shutdown preserved an external native owner"
    );
    println!(
        "live owner exit cleared power, and fallback bridge replay recovered the working session"
    );
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires a built native halo-bridge fixture executable"]
fn setup_import_and_rollback_reconcile_a_running_runtime() {
    const DISMISS: &str = "import-dismiss-fixture";
    const DELETE: &str = "import-delete-fixture";
    const QUESTION_ID: &str = "import-unscoped-question";
    let (fixture, unused_port) = Fixture::new();
    drop(unused_port);
    let runtime = RuntimeController::start(fixture.config()).unwrap();
    wait_for(&runtime, |snapshot| {
        connected(snapshot)
            && snapshot.trusted_session_targets == TrustedSessionTargets::Complete(vec![])
    });
    let host = fixture.trusted_host();
    let current = wait_for(&runtime, |snapshot| {
        snapshot.trusted_session_target(HOST_SESSION).is_some()
    });
    let host_identity = current.trusted_session_target(HOST_SESSION).unwrap();
    let key = format!(
        "{}:{}:{}",
        host_identity.process_id, host_identity.started_at_ms, HOST_SESSION
    );

    let completion = |id: &str, scope: &str, timestamp: String| {
        json!({
            "version": 2, "id": id, "timestamp": timestamp, "conversationId": scope,
            "type": "turn_complete", "data": {"hookEventName": "Stop", "source": "hook", "message": null},
        })
    };
    for id in [DISMISS, DELETE] {
        fixture.ingest(completion(id, id, Utc::now().to_rfc3339()));
    }
    fixture.ingest(json!({
        "version": 2, "id": QUESTION_ID, "timestamp": Utc::now().to_rfc3339(),
        "type": "attention_requested", "data": {
            "hookEventName": "AskUserQuestion", "source": "tool", "kind": "question", "message": QUESTION,
        },
    }));
    let attention = |snapshot: &RuntimeSnapshot| {
        connected(snapshot)
            && snapshot.notch.status == SessionStatus::Attention
            && snapshot.notch.replay_id.as_deref() == Some(QUESTION_ID)
    };
    let before = wait_for(&runtime, |snapshot| {
        attention(snapshot) && has(snapshot, DISMISS) && has(snapshot, DELETE)
    });
    assert!(before.has_working_activity);

    let cutoff = Utc::now();
    let store = Store::open(fixture.root().join("settings").canonicalize().unwrap()).unwrap();
    let imported = LegacyImport::decode(
        &serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "values": {
                (SettingKey::DismissedSessions.as_str()): {(DISMISS): cutoff.timestamp_millis()},
                (SettingKey::DeletedSessions.as_str()): {(DELETE): cutoff.timestamp_millis()},
                (SettingKey::RuntimeEndedIdentities.as_str()): {"schemaVersion": 1, "entries": [
                    {"key": key, "endedAt": cutoff.timestamp_millis()},
                ]},
            },
        }))
        .unwrap(),
        LegacyNativeFiles::default(),
    )
    .unwrap();
    let revision = store.snapshot().unwrap().revision;
    let imported = store.import_legacy(revision, &imported).unwrap();
    assert_eq!(imported.imported.len(), 3);
    let reload = || {
        runtime
            .reload_settings()
            .unwrap()
            .recv_timeout(TEST_TIMEOUT)
            .unwrap()
    };
    assert_eq!(reload(), SettingsReloadResult::Applied);
    let imported_state = wait_for(&runtime, |snapshot| {
        !has(snapshot, DISMISS)
            && !has(snapshot, DELETE)
            && row(snapshot, HOST_SESSION, SessionStatus::Inactive)
    });
    assert!(attention(&imported_state));
    assert!(!imported_state.has_working_activity);
    assert_eq!(
        imported_state.trusted_session_targets,
        TrustedSessionTargets::Unknown
    );
    assert!(
        imported_state
            .trusted_session_target(HOST_SESSION)
            .is_none()
    );

    let replay_event = "completion-hidden-until-rollback";
    fixture.ingest(completion(replay_event, DELETE, cutoff.to_rfc3339()));
    let restored = store.restore_migration_backup(imported.revision).unwrap();
    assert_eq!(reload(), SettingsReloadResult::Applied);
    runtime.select_session(Some(DELETE.to_owned())).unwrap();
    let restored_state = wait_for(&runtime, |snapshot| {
        has(snapshot, DISMISS)
            && row(snapshot, HOST_SESSION, SessionStatus::Working)
            && snapshot.detail.as_ref().is_some_and(|detail| {
                detail.summary.conversation_id == DELETE
                    && detail.events.iter().any(|event| event.id == replay_event)
            })
    });
    assert!(attention(&restored_state));
    assert!(restored_state.has_working_activity);
    assert!(
        !serde_json::to_string(&restored_state.recent)
            .unwrap()
            .contains(QUESTION)
    );
    runtime.shutdown_and_wait().unwrap();
    let on_disk = store.snapshot().unwrap();
    assert_eq!(on_disk.revision, restored.revision);
    assert_eq!(on_disk.values, restored.values);
    host.close();
    fixture.assert_port_released();
    println!(
        "live import hid dismissed, deleted and ended rows; rollback restored replay and working power while preserving the question and store revision"
    );
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires a built native halo-bridge fixture executable"]
fn failed_reload_keeps_live_ownership_closed_until_a_successful_reload() {
    const ACTIVITY: &str = "reload-fixture-activity";
    let (fixture, unused_port) = Fixture::new();
    drop(unused_port);
    let settings_path = fixture.root().join("settings");
    let store = Store::open(&settings_path).unwrap();
    let initial = store.snapshot().unwrap();
    store
        .apply(
            initial.revision,
            halo_store::Changes::from([(SettingKey::SystemKeepAwakeMode, Some(json!("off")))]),
        )
        .unwrap();
    let state_path = settings_path.join("settings.json");
    let settings_bytes = fs::read(&state_path).unwrap();

    let runtime = RuntimeController::start(fixture.config()).unwrap();
    wait_for(&runtime, |snapshot| {
        connected(snapshot)
            && snapshot.trusted_session_targets == TrustedSessionTargets::Complete(vec![])
    });
    let host = fixture.trusted_host();
    wait_for(&runtime, |snapshot| {
        snapshot.trusted_session_target(HOST_SESSION).is_some()
    });

    fs::write(&state_path, b"{unreadable fixture document").unwrap();
    let reload = || {
        runtime
            .reload_settings()
            .unwrap()
            .recv_timeout(TEST_TIMEOUT)
            .unwrap()
    };
    assert_eq!(reload(), SettingsReloadResult::StorageUnavailable);
    let failed = wait_for(&runtime, |snapshot| snapshot.issues.settings_unavailable);
    assert_eq!(
        failed.trusted_session_targets,
        TrustedSessionTargets::Unknown
    );
    assert!(row(&failed, HOST_SESSION, SessionStatus::Working));

    fs::write(&state_path, &settings_bytes).unwrap();
    fixture.ingest(json!({
        "version": 2, "id": "background-cache-probe", "timestamp": Utc::now().to_rfc3339(),
        "conversationId": ACTIVITY, "type": "turn_start", "data": {"inputCount": 1},
    }));
    let cache = settings_path.join("presence-history.json");
    let deadline = Instant::now() + TEST_TIMEOUT;
    while !fs::read_to_string(&cache).is_ok_and(|history| history.contains(ACTIVITY)) {
        assert!(
            Instant::now() < deadline,
            "background settings reads did not recover"
        );
        thread::sleep(Duration::from_millis(20));
    }
    fixture.ingest(json!({
        "version": 2, "id": "background-cache-probe-complete", "timestamp": Utc::now().to_rfc3339(),
        "conversationId": ACTIVITY, "type": "turn_complete", "data": {"hookEventName": "Stop", "source": "hook"},
    }));
    let awaiting_reload = wait_for(&runtime, |snapshot| {
        row(snapshot, ACTIVITY, SessionStatus::Done)
    });
    assert!(awaiting_reload.issues.settings_unavailable);
    assert_eq!(
        awaiting_reload.trusted_session_targets,
        TrustedSessionTargets::Unknown
    );

    assert_eq!(reload(), SettingsReloadResult::Applied);
    let recovered = wait_for(&runtime, |snapshot| {
        snapshot.trusted_session_target(HOST_SESSION).is_some()
    });
    assert!(!recovered.issues.settings_unavailable);
    runtime.shutdown_and_wait().unwrap();
    host.close();
    fixture.assert_port_released();
    println!(
        "failed reload closed verified ownership, background reads stayed closed, and explicit success recovered the live host"
    );
}

#[test]
#[ignore = "requires a built native halo-bridge fixture executable"]
fn malformed_runtime_in_native_replay_keeps_activity_and_closes_trust() {
    let (fixture, unused_port) = Fixture::new();
    drop(unused_port);
    let event = json!({
        "version": 2, "id": "malformed-host-replay", "timestamp": Utc::now().to_rfc3339(),
        "conversationId": "malformed-host-fixture", "cwd": "/tmp/malformed-host-fixture",
        "type": "turn_start", "data": {"inputCount": 1},
        "runtime": {"sourcePid": 42},
    });
    fs::write(
        fixture.root().join("bridge-events.ndjson"),
        format!("{event}\n"),
    )
    .unwrap();
    let runtime = RuntimeController::start(fixture.config()).unwrap();
    let snapshot = wait_for(&runtime, |snapshot| {
        row(snapshot, "malformed-host-fixture", SessionStatus::Working)
    });
    assert!(snapshot.has_working_activity);
    assert!(snapshot.issues.bridge_data_unavailable);
    assert_eq!(
        snapshot.trusted_session_targets,
        TrustedSessionTargets::Unknown
    );
    runtime.shutdown_and_wait().unwrap();
    fixture.assert_port_released();
    println!("malformed host metadata survived native replay as Working with unknown ownership");
}

#[test]
#[ignore = "requires a built native halo-bridge fixture executable"]
fn malformed_attention_keeps_ownership_unknown_in_sse_and_after_native_restart() {
    let (fixture, unused_port) = Fixture::new();
    drop(unused_port);
    let runtime = RuntimeController::start(fixture.config()).unwrap();
    wait_for(&runtime, |snapshot| {
        connected(snapshot)
            && snapshot.trusted_session_targets == TrustedSessionTargets::Complete(vec![])
    });
    let claims = [json!(QUESTION), json!([{"question": QUESTION}])];
    for (index, claim) in claims.into_iter().enumerate() {
        let scope = format!("malformed-attention-{index}");
        fixture.trusted_ingest(json!({
            "version": 2, "id": scope, "timestamp": Utc::now().to_rfc3339(),
            "conversationId": scope, "type": "attention_requested", "runtime": claim,
            "data": {"hookEventName": "AskUserQuestion", "source": "tool", "kind": "question", "message": QUESTION},
        }));
        let snapshot = wait_for(&runtime, |snapshot| {
            row(snapshot, &scope, SessionStatus::Attention)
        });
        assert!(snapshot.issues.bridge_data_unavailable);
        assert_eq!(
            snapshot.trusted_session_targets,
            TrustedSessionTargets::Unknown
        );
    }
    let wire = fixture.snapshot_wire();
    assert!(!wire.to_string().contains(QUESTION));
    let attention: Vec<_> = wire["recent"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|event| event["type"] == "attention_requested")
        .collect();
    assert_eq!(attention.len(), 2);
    assert!(
        attention
            .iter()
            .all(|event| event["runtime"] == json!({}) && event["data"]["message"].is_null())
    );
    runtime.shutdown_and_wait().unwrap();
    assert!(
        !fs::read_to_string(fixture.root().join("bridge-events.ndjson"))
            .unwrap()
            .contains(QUESTION)
    );

    let restarted = RuntimeController::start(fixture.config()).unwrap();
    let replay = wait_for(&restarted, |snapshot| {
        connected(snapshot)
            && snapshot.notch.status == SessionStatus::Attention
            && snapshot
                .recent
                .iter()
                .filter(|event| event.has_invalid_runtime_metadata())
                .count()
                == 2
    });
    assert_eq!(
        replay.trusted_session_targets,
        TrustedSessionTargets::Unknown
    );
    assert!(replay.issues.bridge_data_unavailable);
    restarted.shutdown_and_wait().unwrap();
    fixture.assert_port_released();
    println!(
        "scalar and array host claims kept Attention and unknown ownership in live SSE and native replay"
    );
}

#[test]
#[ignore = "requires a built native halo-bridge fixture executable"]
fn corrupt_physical_rows_cannot_hide_truncated_native_replay() {
    const SCOPE: &str = "working-inside-replay-window";
    let (fixture, unused_port) = Fixture::new();
    drop(unused_port);
    let timestamp = Utc::now().to_rfc3339();
    let mut log = String::new();
    for index in 0..525 {
        if matches!(index, 510..=512) {
            log.push_str("{corrupt-fixture-row\n");
            continue;
        }
        let mut event = json!({
            "version": 2, "id": format!("replay-row-{index}"), "timestamp": timestamp,
            "conversationId": SCOPE, "type": "turn_start", "data": {"inputCount": 1},
        });
        if index == 0 {
            event["conversationId"] = json!("older-host-outside-the-window");
            event["runtime"] =
                json!({"sourcePid": 42, "sourceStartedAtMs": 1, "sourceKind": "codexHost"});
        }
        log.push_str(&event.to_string());
        log.push('\n');
    }
    fs::write(fixture.root().join("bridge-events.ndjson"), log).unwrap();

    for pass in 0..2 {
        let runtime = RuntimeController::start(fixture.config()).unwrap();
        let starting = wait_for(&runtime, |snapshot| {
            connected(snapshot) && row(snapshot, SCOPE, SessionStatus::Working)
        });
        let wire = fixture.snapshot_wire();
        let rows = wire["recent"].as_array().unwrap();
        assert_eq!(rows.len(), 498);
        assert_eq!(wire["replayIncomplete"], true);
        assert!(
            rows.iter()
                .all(|row| row["conversationId"] != "older-host-outside-the-window")
        );
        let ready_id = rows.last().unwrap()["id"].as_str().unwrap();
        let hydrated =
            |snapshot: &RuntimeSnapshot| snapshot.recent.iter().any(|event| event.id == ready_id);
        let replay = if hydrated(&starting) {
            starting
        } else {
            wait_for(&runtime, hydrated)
        };
        assert_eq!(
            replay.trusted_session_targets,
            TrustedSessionTargets::Unknown
        );
        assert!(replay.issues.bridge_data_unavailable);
        assert!(replay.has_working_activity);
        let live = format!("live-after-corrupt-replay-{pass}");
        fixture.ingest(json!({
            "version": 2, "id": live, "timestamp": Utc::now().to_rfc3339(),
            "conversationId": SCOPE, "type": "turn_start", "data": {"inputCount": 1},
        }));
        let after = wait_for(&runtime, |snapshot| {
            snapshot.recent.iter().any(|event| event.id == live)
        });
        assert_eq!(
            after.trusted_session_targets,
            TrustedSessionTargets::Unknown
        );
        runtime.shutdown_and_wait().unwrap();
        fixture.assert_port_released();
    }
    println!(
        "498 rows from a corrupt, truncated log kept ownership unknown through live SSE and restart"
    );
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires a built native halo-bridge fixture executable"]
fn live_tombstoned_host_stays_unavailable_after_native_restart_and_fresh_sse() {
    let (fixture, unused_port) = Fixture::new();
    drop(unused_port);
    let runtime = RuntimeController::start(fixture.config()).unwrap();
    wait_for(&runtime, |snapshot| {
        connected(snapshot)
            && snapshot.trusted_session_targets == TrustedSessionTargets::Complete(vec![])
    });
    let host = fixture.trusted_host();
    let current = wait_for(&runtime, |snapshot| {
        snapshot.trusted_session_target(HOST_SESSION).is_some()
    });
    let identity = current
        .trusted_session_target(HOST_SESSION)
        .unwrap()
        .clone();
    let key = format!(
        "{}:{}:{}",
        identity.process_id, identity.started_at_ms, HOST_SESSION
    );
    let store = Store::open(fixture.root().join("settings").canonicalize().unwrap()).unwrap();
    let baseline = store.snapshot().unwrap();
    let saved = store.apply(baseline.revision, halo_store::Changes::from([(
        SettingKey::RuntimeEndedIdentities, Some(json!({
            "schemaVersion": 1, "entries": [{"key": key, "endedAt": Utc::now().timestamp_millis()}],
        })),
    )])).unwrap();
    let reload = |runtime: &RuntimeController| {
        runtime
            .reload_settings()
            .unwrap()
            .recv_timeout(TEST_TIMEOUT)
            .unwrap()
    };
    assert_eq!(reload(&runtime), SettingsReloadResult::Applied);
    let inactive = wait_for(&runtime, |snapshot| {
        row(snapshot, HOST_SESSION, SessionStatus::Inactive)
    });
    assert_eq!(
        inactive.trusted_session_targets,
        TrustedSessionTargets::Unknown
    );
    assert!(inactive.trusted_session_target(HOST_SESSION).is_none());
    runtime.shutdown_and_wait().unwrap();
    fixture.assert_port_released();

    let restarted = RuntimeController::start(fixture.config()).unwrap();
    let replay = wait_for(&restarted, |snapshot| {
        connected(snapshot) && row(snapshot, HOST_SESSION, SessionStatus::Inactive)
    });
    assert_eq!(
        replay.trusted_session_targets,
        TrustedSessionTargets::Unknown
    );
    let fresh = "fresh-native-host-event-after-restart";
    fixture.trusted_ingest(json!({
        "version": 2, "id": fresh, "timestamp": Utc::now().to_rfc3339(),
        "conversationId": HOST_SESSION, "cwd": identity.cwd, "type": "turn_start", "data": {"inputCount": 1},
        "runtime": {"sourcePid": identity.process_id, "sourceStartedAtMs": identity.started_at_ms, "sourceKind": identity.source_kind},
    }));
    let after = wait_for(&restarted, |snapshot| {
        snapshot.recent.iter().any(|event| event.id == fresh)
    });
    assert_eq!(
        after.trusted_session_targets,
        TrustedSessionTargets::Unknown
    );
    // Give the real sampler a full cycle to confirm the fixture is still
    // running. Positive native evidence does not override the exact tombstone.
    let deadline =
        Instant::now() + Duration::from_millis(halo_core::liveness::LIVENESS_INTERVAL_MS + 1_000);
    while Instant::now() < deadline {
        if let Some(snapshot) = restarted.drain() {
            assert_eq!(
                snapshot.trusted_session_targets,
                TrustedSessionTargets::Unknown
            );
            assert!(snapshot.trusted_session_target(HOST_SESSION).is_none());
        }
        thread::sleep(Duration::from_millis(20));
    }

    store
        .apply(
            saved.revision,
            halo_store::Changes::from([(SettingKey::RuntimeEndedIdentities, None)]),
        )
        .unwrap();
    assert_eq!(reload(&restarted), SettingsReloadResult::Applied);
    let recovered = wait_for(&restarted, |snapshot| {
        snapshot.trusted_session_target(HOST_SESSION).is_some()
    });
    assert!(row(&recovered, HOST_SESSION, SessionStatus::Working));
    restarted.shutdown_and_wait().unwrap();
    host.close();
    fixture.assert_port_released();
    println!(
        "a live exact host stayed unavailable after tombstone reload, native restart, fresh SSE, and a native sampling cycle"
    );
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires Node and a built native halo-bridge fixture executable"]
fn legacy_bridge_ready_protects_its_host_without_blocking_sessions_or_takeover() {
    let (fixture, unused_port) = Fixture::new();
    drop(unused_port);
    let legacy = fixture.legacy_owner();
    let deadline = Instant::now() + TEST_TIMEOUT;
    let legacy_ready = loop {
        let response = fixture.client.get(fixture.url("/snapshot")).send();
        if let Ok(response) = response
            && let Ok(wire) = response.json::<Value>()
            && let Some(ready) = wire["recent"]
                .as_array()
                .and_then(|rows| rows.iter().find(|row| row["type"] == "bridge_ready"))
        {
            break ready.clone();
        }
        assert!(Instant::now() < deadline, "shipped Letta mod did not start");
        thread::sleep(Duration::from_millis(20));
    };
    let legacy_pid = legacy.0.id() as i32;
    let ready_id = legacy_ready["id"].as_str().unwrap();
    assert_eq!(legacy_ready["runtime"]["sourcePid"], legacy_pid);
    assert!(legacy_ready["conversationId"].is_null() && legacy_ready["cwd"].is_null());
    let legacy_start = legacy_ready["runtime"]["sourceStartedAtMs"]
        .as_u64()
        .unwrap();

    let runtime = RuntimeController::start(fixture.config()).unwrap();
    let ready = wait_for(&runtime, |snapshot| {
        snapshot.recent.iter().any(|event| event.id == ready_id)
    });
    assert_eq!(
        ready.trusted_session_targets,
        TrustedSessionTargets::Complete(vec![])
    );
    let protected = halo_runtime::ProtectedBridgeHost {
        process_id: legacy_pid,
        source_started_at_ms: legacy_start,
    };
    assert_eq!(ready.protected_bridge_hosts, [protected]);
    assert!(ready.sessions.is_empty());

    let host = fixture.trusted_host();
    let first = wait_for(&runtime, |snapshot| {
        snapshot.trusted_session_target(HOST_SESSION).is_some()
    });
    let scoped = first.trusted_session_target(HOST_SESSION).unwrap().clone();
    assert_eq!(scoped.process_id, host.0.id() as i32);
    assert_eq!(
        first.trusted_session_targets,
        TrustedSessionTargets::Complete(vec![scoped.clone()])
    );
    assert_eq!(first.protected_bridge_hosts, [protected]);

    legacy.close();
    let offline = wait_for(&runtime, |snapshot| {
        snapshot.connection == BridgeConnection::Disconnected
    });
    assert_eq!(
        offline.trusted_session_targets,
        TrustedSessionTargets::Unknown
    );
    assert_eq!(offline.protected_bridge_hosts, [protected]);
    wait_for(&runtime, |snapshot| {
        connected(snapshot)
            && snapshot
                .recent
                .iter()
                .filter(|event| event.event_type().as_str() == "bridge_ready")
                .count()
                == 2
    });
    let health: Value = fixture
        .client
        .get(fixture.url("/health"))
        .send()
        .unwrap()
        .json()
        .unwrap();
    assert_eq!(health["mode"], "standalone");
    fixture.trusted_ingest(json!({
        "version": 2, "id": "fresh-codex-on-native-fallback", "timestamp": Utc::now().to_rfc3339(),
        "conversationId": HOST_SESSION, "cwd": scoped.cwd, "type": "turn_start", "data": {"inputCount": 1},
        "runtime": {"sourcePid": scoped.process_id, "sourceStartedAtMs": scoped.started_at_ms, "sourceKind": scoped.source_kind},
    }));
    let fallback = wait_for(&runtime, |snapshot| {
        snapshot
            .trusted_session_target(HOST_SESSION)
            .is_some_and(|target| target.event_id == "fresh-codex-on-native-fallback")
    });
    assert_eq!(fallback.protected_bridge_hosts, [protected]);
    assert_eq!(fixture.snapshot_wire()["replayIncomplete"], Value::Null);

    fixture.trusted_ingest(json!({
        "version": 2, "id": "bad-scoped-session", "timestamp": Utc::now().to_rfc3339(),
        "conversationId": "incomplete-session", "type": "turn_start", "data": {"inputCount": 1},
        "runtime": {"sourcePid": scoped.process_id, "sourceStartedAtMs": scoped.started_at_ms, "sourceKind": scoped.source_kind},
    }));
    let incomplete = wait_for(&runtime, |snapshot| {
        row(snapshot, "incomplete-session", SessionStatus::Working)
    });
    assert_eq!(
        incomplete.trusted_session_targets,
        TrustedSessionTargets::Unknown
    );
    assert_eq!(incomplete.protected_bridge_hosts, [protected]);
    runtime.shutdown_and_wait().unwrap();
    host.close();
    fixture.assert_port_released();
    println!(
        "shipped Letta marker stayed deny-only across takeover, fresh scoped Codex ownership recovered, and malformed scope closed trust"
    );
}

#[test]
#[ignore = "starts local halo-bridge and checks live wake delivery"]
fn start_with_wake_notifies_promptly_on_live_event() {
    let (fixture, occupied) = Fixture::new();
    drop(occupied);
    let (wake_tx, wake_rx) = std::sync::mpsc::sync_channel::<()>(32);
    let runtime = RuntimeController::start_with_wake(fixture.config(), move || {
        let _ = wake_tx.try_send(());
    })
    .unwrap();

    wait_for(&runtime, connected);
    while wake_rx.try_recv().is_ok() {}

    let sent_at = Instant::now();
    fixture.trusted_ingest(json!({
        "version": 2,
        "id": "wake-live-event-1",
        "timestamp": Utc::now().to_rfc3339(),
        "conversationId": "wake-session",
        "cwd": fixture.root().to_string_lossy(),
        "type": "turn_start",
        "data": { "inputCount": 1 },
    }));

    let mut matched = None;
    let deadline = sent_at + Duration::from_secs(2);
    while Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(
            wake_rx.recv_timeout(remaining).is_ok(),
            "wake callback did not fire after live event"
        );
        if let Some(snapshot) = runtime.drain()
            && snapshot
                .recent
                .iter()
                .any(|event| event.id == "wake-live-event-1")
        {
            matched = Some((snapshot, sent_at.elapsed()));
            break;
        }
    }
    let (snapshot, elapsed) = matched.expect("woken snapshot did not include live event");
    assert!(row(&snapshot, "wake-session", SessionStatus::Working));
    assert!(
        elapsed < Duration::from_millis(500),
        "live wake delivery unexpectedly slow: {elapsed:?}"
    );

    runtime.shutdown_and_wait().unwrap();
    fixture.assert_port_released();
}
