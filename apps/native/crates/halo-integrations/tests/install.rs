#![cfg(unix)]

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Barrier};
use std::thread;

use halo_integrations::{HookPaths, LettaPaths, Target};
use serde_json::{Value, json};
use tempfile::TempDir;

fn write(path: &Path, bytes: impl AsRef<[u8]>) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

fn read_json(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

fn hook_fixture(provider: &str) -> (TempDir, HookPaths) {
    let root = tempfile::tempdir().unwrap();
    let paths = HookPaths {
        config: root.path().join(provider).join("hooks.json"),
        legacy_script: root
            .path()
            .join(provider)
            .join("with spaces")
            .join(format!("agent-halo-{provider}-hook.mjs")),
        bridge: root
            .path()
            .join("Halo's $(false); Nightly")
            .join("halo-bridge"),
    };
    write(&paths.bridge, "#!/bin/sh\nprintf '%s\\n' \"$@\"\n");
    fs::set_permissions(&paths.bridge, fs::Permissions::from_mode(0o700)).unwrap();
    (root, paths)
}

fn letta_fixture() -> (TempDir, LettaPaths) {
    let root = tempfile::tempdir().unwrap();
    let paths = LettaPaths {
        mod_file: root.path().join("letta/mods/agent-halo.js"),
        relay: root.path().join("letta/hooks/agent-halo-hook.mjs"),
    };
    (root, paths)
}

#[test]
fn cursor_replaces_duplicates_quotes_bridge_and_restores_original_bytes() {
    let (_root, paths) = hook_fixture("cursor");
    let target = Target::Cursor(paths.clone());
    let old = format!("node '{}' --event stop", paths.legacy_script.display());
    let other_command = "printf '%s' agent-halo-cursor-hook.mjs";
    let original = format!(
        r#"{{
  "version":1, "unrelated":123456789012345678901234567890,
  "hooks":{{
    "stop":[{{"command":{legacy}}},{{"command":{legacy}}},{{"command":"/previous/halo-bridge hook cursor --event stop"}},{{"command":{other},"timeout":250}}],
    "unknownEvent":[{{"command":"other-hook"}}]
  }}
}}"#,
        legacy = json!(old),
        other = json!(other_command),
    );
    write(&paths.config, original.as_bytes());
    write(&paths.legacy_script, "legacy file");
    fs::set_permissions(&paths.config, fs::Permissions::from_mode(0o640)).unwrap();

    // A mixed old/native file still needs repair.
    assert!(!target.status().unwrap().installed);
    let installation = target.install().unwrap();
    assert_eq!(installation.path, paths.config);
    let backup = installation.backup.unwrap();
    assert_eq!(
        fs::metadata(&backup).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        fs::metadata(&paths.config).unwrap().permissions().mode() & 0o777,
        0o640
    );
    assert!(target.status().unwrap().installed);

    let contents = fs::read_to_string(&paths.config).unwrap();
    assert!(contents.contains("123456789012345678901234567890"));
    let config: Value = serde_json::from_str(&contents).unwrap();
    let hooks = config["hooks"].as_object().unwrap();
    assert_eq!(hooks.len(), 9);
    assert_eq!(hooks["unknownEvent"], json!([{ "command": "other-hook" }]));
    let stop = hooks["stop"].as_array().unwrap();
    assert_eq!(stop.len(), 2);
    assert_eq!(stop[0], json!({ "command": other_command, "timeout": 250 }));
    let command = stop[1]["command"].as_str().unwrap();
    let result = Command::new("/bin/sh")
        .args(["-c", command])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(result.stdout, b"hook\ncursor\n--event\nstop\n");

    assert_eq!(target.install().unwrap().backup, None);
    assert_eq!(fs::read_to_string(&paths.config).unwrap(), contents);
    for _ in 0..2 {
        target.restore(&backup).unwrap();
        assert_eq!(fs::read(&paths.config).unwrap(), original.as_bytes());
    }
    assert_eq!(fs::read(&paths.legacy_script).unwrap(), b"legacy file");
    assert!(target.install().unwrap().backup.is_some());
}

#[test]
fn codex_keeps_other_handlers_in_mixed_groups() {
    let (_root, paths) = hook_fixture("codex");
    let target = Target::Codex(paths.clone());
    let other = json!({ "type": "command", "command": "notify-user", "timeout": 10 });
    let legacy = json!({
        "type": "command",
        "command": format!("node '{}' --event PreToolUse", paths.legacy_script.display())
    });
    let original = json!({
        "otherSetting": true,
        "hooks": {
            "PreToolUse": [
                { "matcher": "Edit", "custom": true, "hooks": [other, legacy] },
                { "hooks": [legacy] }
            ]
        }
    });
    write(&paths.config, original.to_string());
    write(&paths.legacy_script, "legacy file");
    assert!(!target.status().unwrap().installed);
    let backup = target.install().unwrap().backup.unwrap();
    let config = read_json(&paths.config);
    assert_eq!(config["otherSetting"], true);
    assert_eq!(config["hooks"].as_object().unwrap().len(), 9);
    let groups = config["hooks"]["PreToolUse"].as_array().unwrap();
    assert_eq!(groups.len(), 2);
    assert_eq!(
        groups[0],
        json!({ "matcher": "Edit", "custom": true, "hooks": [other] })
    );
    assert_eq!(groups[1]["hooks"][0]["timeout"], 1);
    assert!(
        groups[1]["hooks"][0]["command"]
            .as_str()
            .unwrap()
            .ends_with("hook codex --event PreToolUse")
    );
    assert!(target.status().unwrap().installed);
    assert_eq!(target.install().unwrap().backup, None);
    target.restore(&backup).unwrap();
    assert_eq!(read_json(&paths.config), original);
}

#[test]
fn agy_keeps_other_groups_and_flattens_owned_delivery_to_one_namespace() {
    let (_root, paths) = hook_fixture("agy");
    let target = Target::Antigravity(paths.clone());
    let other = json!({ "type": "command", "command": "voice-notify" });
    let legacy = json!({
        "type": "command",
        "command": format!("node {} --event PreToolUse", paths.legacy_script.display())
    });
    let group = json!({ "matcher": ".*", "hooks": [legacy, other] });
    let original = json!({
        "agent-halo": { "PreToolUse": [group], "futureEvent": [other] },
        "voice": { "PreToolUse": [group] },
        "preToolUse": [group],
        "unrelated": ["setting"]
    });
    write(&paths.config, original.to_string());
    write(&paths.legacy_script, "legacy file");
    assert!(!target.status().unwrap().installed);
    let backup = target.install().unwrap().backup.unwrap();
    let config = read_json(&paths.config);
    assert_eq!(config["unrelated"], json!(["setting"]));
    let clean = json!({ "matcher": ".*", "hooks": [other] });
    assert_eq!(config["voice"]["PreToolUse"], json!([clean]));
    assert_eq!(config["preToolUse"], json!([clean]));
    let halo = &config["agent-halo"];
    assert_eq!(halo.as_object().unwrap().len(), 5);
    assert_eq!(halo["futureEvent"], json!([other]));
    assert_eq!(halo["PreToolUse"][0], clean);
    assert_eq!(halo["PreToolUse"].as_array().unwrap().len(), 2);
    assert_eq!(halo["PreToolUse"][1]["matcher"], ".*");
    assert!(
        halo["PreToolUse"][1]["hooks"][0]["command"]
            .as_str()
            .unwrap()
            .ends_with("hook agy --event PreToolUse")
    );
    assert!(
        halo["Stop"][0]["command"]
            .as_str()
            .unwrap()
            .ends_with("hook agy --event Stop")
    );
    assert!(target.status().unwrap().installed);
    assert_eq!(target.install().unwrap().backup, None);
    assert!(
        !fs::read_to_string(&paths.config)
            .unwrap()
            .contains("agent-halo-agy-hook.mjs")
    );
    target.restore(&backup).unwrap();
    assert_eq!(read_json(&paths.config), original);
}

#[test]
fn legacy_status_requires_one_correct_registration_for_every_provider_event() {
    for (provider, events) in [
        (
            "agy",
            &["PreToolUse", "PostToolUse", "PreInvocation", "Stop"][..],
        ),
        (
            "cursor",
            &[
                "sessionStart",
                "sessionEnd",
                "beforeSubmitPrompt",
                "preToolUse",
                "postToolUse",
                "postToolUseFailure",
                "afterAgentResponse",
                "stop",
            ][..],
        ),
        (
            "codex",
            &[
                "SessionStart",
                "SessionEnd",
                "UserPromptSubmit",
                "PreToolUse",
                "PostToolUse",
                "Interrupt",
                "PreCompact",
                "PostCompact",
                "Stop",
            ][..],
        ),
    ] {
        let (_root, paths) = hook_fixture(provider);
        let target = match provider {
            "agy" => Target::Antigravity(paths.clone()),
            "cursor" => Target::Cursor(paths.clone()),
            _ => Target::Codex(paths.clone()),
        };
        let entry = |event| {
            let command = format!("node '{}' --event {event}", paths.legacy_script.display());
            match provider {
                "agy" if matches!(event, "PreToolUse" | "PostToolUse") => json!({
                    "matcher": ".*", "hooks": [{ "type": "command", "command": command }]
                }),
                "agy" => json!({ "type": "command", "command": command }),
                "cursor" => json!({ "command": command }),
                _ => json!({ "hooks": [{ "type": "command", "command": command, "timeout": 1 }] }),
            }
        };
        let namespace = if provider == "agy" {
            "agent-halo"
        } else {
            "hooks"
        };
        let stop = events[events.len() - 1];
        let mut config = json!({ namespace: { stop: [entry(stop)] } });
        write(&paths.legacy_script, "legacy script fixture");
        write(&paths.config, config.to_string());
        assert!(!target.status().unwrap().installed, "{provider}: only Stop");
        assert_eq!(read_json(&paths.config), config);

        for &event in events {
            config[namespace][event] = json!([entry(event)]);
        }
        write(&paths.config, config.to_string());
        assert!(target.status().unwrap().installed, "{provider}: all events");

        config[namespace][stop] = json!([entry(events[0])]);
        write(&paths.config, config.to_string());
        assert!(
            !target.status().unwrap().installed,
            "{provider}: wrong event"
        );

        config[namespace][stop] = json!([entry(stop), entry(stop)]);
        write(&paths.config, config.to_string());
        assert!(
            !target.status().unwrap().installed,
            "{provider}: duplicate event"
        );

        config[namespace][stop] = json!([entry(stop)]);
        config[namespace][events[0]][0]["matcher"] = json!("OnlyOneTool");
        write(&paths.config, config.to_string());
        assert!(
            !target.status().unwrap().installed,
            "{provider}: restricted matcher"
        );
        assert_eq!(read_json(&paths.config), config);
    }
}

#[test]
fn letta_status_requires_both_current_assets_and_does_not_repair_them() {
    let (_root, paths) = letta_fixture();
    let target = Target::Letta(paths.clone());
    let shipped_mod = include_bytes!("../../../../../mods/agent-halo.js");
    let shipped_relay = include_bytes!("../../../../../hooks/agent-halo-hook.mjs");
    write(&paths.mod_file, "placeholder module");
    write(&paths.relay, "placeholder relay");
    assert!(!target.status().unwrap().installed);
    assert_eq!(fs::read(&paths.mod_file).unwrap(), b"placeholder module");
    assert_eq!(fs::read(&paths.relay).unwrap(), b"placeholder relay");

    write(&paths.mod_file, shipped_mod);
    write(&paths.relay, "older relay with message forwarding");
    assert!(!target.status().unwrap().installed);
    assert_eq!(
        fs::read(&paths.relay).unwrap(),
        b"older relay with message forwarding"
    );

    write(&paths.relay, shipped_relay);
    assert!(target.status().unwrap().installed);
    write(&paths.mod_file, "older host module");
    assert!(!target.status().unwrap().installed);
    assert_eq!(fs::read(&paths.mod_file).unwrap(), b"older host module");
}

#[test]
fn letta_installs_exact_host_and_relay_without_settings_changes() {
    let (root, paths) = letta_fixture();
    let target = Target::Letta(paths.clone());
    let settings = root.path().join("letta/settings.json");
    let mod_bytes = b"legacy Letta mod\xff";
    write(&settings, "fixture settings");
    write(&paths.mod_file, mod_bytes);
    fs::set_permissions(&paths.mod_file, fs::Permissions::from_mode(0o640)).unwrap();
    assert!(!target.status().unwrap().installed);
    assert!(!paths.relay.exists());

    let installation = target.install().unwrap();
    assert_eq!(installation.path, paths.mod_file);
    let backup = installation.backup.unwrap();
    assert!(target.status().unwrap().installed);
    assert_eq!(fs::read(&settings).unwrap(), b"fixture settings");
    assert_eq!(
        fs::read(&paths.mod_file).unwrap(),
        include_bytes!("../../../../../mods/agent-halo.js")
    );
    assert_eq!(
        fs::read(&paths.relay).unwrap(),
        include_bytes!("../../../../../hooks/agent-halo-hook.mjs")
    );
    assert_eq!(target.install().unwrap().backup, None);

    // A change to either file blocks restoration before the other is changed.
    fs::write(&paths.relay, "newer relay").unwrap();
    assert!(
        target
            .restore(&backup)
            .unwrap_err()
            .to_string()
            .contains("file changed")
    );
    assert_eq!(
        fs::read(&paths.mod_file).unwrap(),
        include_bytes!("../../../../../mods/agent-halo.js")
    );
    fs::write(
        &paths.relay,
        include_bytes!("../../../../../hooks/agent-halo-hook.mjs"),
    )
    .unwrap();
    for _ in 0..2 {
        target.restore(&backup).unwrap();
        assert_eq!(fs::read(&paths.mod_file).unwrap(), mod_bytes);
        assert_eq!(
            fs::metadata(&paths.mod_file).unwrap().permissions().mode() & 0o777,
            0o640
        );
        assert!(!paths.relay.exists());
    }
    assert!(!target.status().unwrap().installed);
    assert_eq!(fs::read(&settings).unwrap(), b"fixture settings");
}

#[test]
fn malformed_configuration_has_no_side_effects() {
    for (provider, input) in [
        ("agy", r#"{"agent-halo":[]}"#),
        ("agy", r#"{"agent-halo":{"Stop":[{"hooks":null}]}}"#),
        ("cursor", "{"),
        ("cursor", "[]"),
        ("cursor", r#"{"hooks":{"stop":false}}"#),
        ("cursor", r#"{"extension":{"key":1,"\u006bey":2}}"#),
        ("codex", r#"{"hooks":{"Stop":[{"hooks":["bad"]}]}}"#),
        ("codex", r#"{"hooks":{"Stop":[null]}}"#),
    ] {
        let (_root, paths) = hook_fixture(provider);
        let target = match provider {
            "agy" => Target::Antigravity(paths.clone()),
            "cursor" => Target::Cursor(paths.clone()),
            _ => Target::Codex(paths.clone()),
        };
        write(&paths.config, input);
        assert!(target.status().is_err(), "{input}");
        assert!(target.install().is_err(), "{input}");
        assert_eq!(fs::read_to_string(&paths.config).unwrap(), input);
        assert_eq!(
            fs::read_dir(paths.config.parent().unwrap())
                .unwrap()
                .count(),
            1
        );
    }
}

#[test]
fn fresh_install_requires_executable_and_can_restore_missing_file() {
    let (_root, paths) = hook_fixture("cursor");
    let target = Target::Cursor(paths.clone());
    assert!(!target.status().unwrap().installed);
    fs::set_permissions(&paths.bridge, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(
        target
            .install()
            .unwrap_err()
            .to_string()
            .contains("not executable")
    );
    assert!(!paths.config.parent().unwrap().exists());
    fs::set_permissions(&paths.bridge, fs::Permissions::from_mode(0o700)).unwrap();

    let backup = target.install().unwrap().backup.unwrap();
    assert_eq!(read_json(&paths.config)["version"], 1);
    assert!(target.status().unwrap().installed);
    fs::remove_file(&paths.bridge).unwrap();
    assert!(!target.status().unwrap().installed);
    target.restore(&backup).unwrap();
    assert!(!paths.config.exists());
}

#[test]
fn symlink_destination_is_rejected_without_touching_target() {
    let (root, paths) = hook_fixture("codex");
    let target = Target::Codex(paths.clone());
    let neighbor = root.path().join("unrelated.json");
    write(&neighbor, "{}");
    fs::create_dir_all(paths.config.parent().unwrap()).unwrap();
    symlink(&neighbor, &paths.config).unwrap();
    assert!(target.status().is_err());
    assert!(target.install().is_err());
    assert_eq!(fs::read(&neighbor).unwrap(), b"{}");
    assert!(fs::symlink_metadata(&paths.config).unwrap().is_symlink());
}

#[test]
fn concurrent_install_creates_one_backup() {
    let (_root, paths) = hook_fixture("codex");
    let target = Target::Codex(paths);
    let ready = Arc::new(Barrier::new(2));
    let results = thread::scope(|scope| {
        let handles = [0, 1].map(|_| {
            scope.spawn(|| {
                ready.wait();
                target.install().unwrap()
            })
        });
        handles.map(|handle| handle.join().unwrap())
    });
    assert_eq!(
        results
            .iter()
            .filter(|result| result.backup.is_some())
            .count(),
        1
    );
    assert!(target.status().unwrap().installed);
}
