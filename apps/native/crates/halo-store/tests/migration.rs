use halo_store::{
    Error, LegacyImport, LegacyNativeFiles, MAX_RENDERER_EXPORT_BYTES, NativeFileIssue,
    NativeFileIssueKind, SettingKey, Store,
};
use serde_json::json;
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    sync::{Arc, Barrier},
};
use tempfile::tempdir;

const EXPORT: &[u8] = include_bytes!("fixtures/renderer-export.json");
const RECOVERY_EXPORT: &[u8] = include_bytes!("fixtures/renderer-recovery-export.json");
const EMPTY: &[u8] = br#"{"schemaVersion":1,"values":{}}"#;

#[test]
fn host_focus_and_runtime_divider_ratios_survive_reopen() {
    use SettingKey::{FocusLayout, RuntimeLayout};
    let tmp = tempdir().unwrap();
    let path = tmp.path().join("native");
    let store = Store::open(&path).unwrap();
    let focus_ratios = json!([0.3494623655913978, 0.31720430107526876, 0.3333333333333333]);
    let runtime_ratios = json!([0.3488372093023256, 0.6511627906976745]);
    let written = store
        .apply(
            0,
            [
                (FocusLayout, Some(focus_ratios.clone())),
                (RuntimeLayout, Some(runtime_ratios.clone())),
            ]
            .into(),
        )
        .unwrap();
    assert_eq!(written.revision, 1);
    drop(store);

    let reopened = Store::open(path).unwrap().snapshot().unwrap();
    assert_eq!(reopened.revision, 1);
    assert_eq!(reopened.values[&FocusLayout], focus_ratios);
    assert_eq!(reopened.values[&RuntimeLayout], runtime_ratios);
}

#[test]
fn all_decimal_capable_settings_import_and_round_trip() {
    use SettingKey::{PetPosition, Pomodoro};
    let mut renderer: serde_json::Value = serde_json::from_slice(EXPORT).unwrap();
    renderer["values"][Pomodoro.as_str()]["schemaVersion"] = json!(2);
    renderer["values"][Pomodoro.as_str()]["phaseDurationMs"] = json!(1_800_000.375);
    renderer["values"][Pomodoro.as_str()]["remainingMs"] = json!(1_799_200.125);
    let legacy = LegacyImport::decode(
        &serde_json::to_vec(&renderer).unwrap(),
        LegacyNativeFiles {
            pet_position: Some(
                br#"{"schemaVersion":2,"displayId":"macos:123","displayFingerprint":"Fixture","xRatio":4.125e-1,"yRatio":0.7}"#,
            ),
            ..LegacyNativeFiles::default()
        },
    )
    .unwrap();
    assert!(legacy.native_file_issues().is_empty());
    let tmp = tempdir().unwrap();
    let path = tmp.path().join("native");
    let store = Store::open(&path).unwrap();
    let report = store.import_legacy(0, &legacy).unwrap();
    assert_eq!(report.imported.len(), 24);
    let reopened = Store::open(path).unwrap();
    let saved = reopened.snapshot().unwrap();
    assert_eq!(&saved.values, legacy.values());
    assert_eq!(saved.values[&PetPosition]["xRatio"].as_f64(), Some(0.4125));
    assert_eq!(
        saved.values[&Pomodoro]["remainingMs"].as_f64(),
        Some(1_799_200.125)
    );
    assert_eq!(reopened.import_legacy(1, &legacy).unwrap().revision, 1);
}

#[test]
fn number_shaped_objects_do_not_bypass_settings_validation() {
    use SettingKey::{FocusLayout, PetPosition, RuntimeLayout};
    for (key, value) in [
        (
            FocusLayout,
            r#"[{"$serde_json::private::Number":"0.4"},0.32,0.28]"#,
        ),
        (RuntimeLayout, r#"["0.3",0.7]"#),
        (RuntimeLayout, "[0.02,0.98]"),
    ] {
        let export = format!(
            r#"{{"schemaVersion":1,"values":{{"{}":{value}}}}}"#,
            key.as_str()
        );
        let error = LegacyImport::decode(export.as_bytes(), LegacyNativeFiles::default()).err();
        assert!(
            matches!(error, Some(Error::InvalidSetting(actual)) if actual == key),
            "unexpected result for {export}: {error:?}"
        );
    }
    let legacy = LegacyImport::decode(
        EMPTY,
        LegacyNativeFiles {
            pet_position: Some(
                br#"{"schemaVersion":2,"displayId":"macos:123","displayFingerprint":"Fixture","xRatio":{"$serde_json::private::Number":"0.4"},"yRatio":0.7}"#,
            ),
            ..LegacyNativeFiles::default()
        },
    )
    .unwrap();
    assert!(legacy.values().is_empty());
    assert_eq!(
        legacy.native_file_issues(),
        [NativeFileIssue {
            key: PetPosition,
            kind: NativeFileIssueKind::Invalid
        }]
    );
}

#[test]
fn strict_parsing_rejects_escaped_duplicates_and_invalid_numbers_and_bounds_depth() {
    for raw in [
        br#"{"schemaVersion":1,"values":{"agent-halo.deleted-sessions":{"fixture":1,"\u0066ixture":2}}}"#.as_slice(),
        br#"{"schemaVersion":1,"values":{"agent-halo.runtime-layout.v1":[1e400,0.7]}}"#.as_slice(),
        br#"{"schemaVersion":1,"values":{"agent-halo.runtime-layout.v1":[0.3,{"$serde_json::private::RawValue":"0.7"}]}}"#.as_slice(),
    ] {
        assert!(matches!(LegacyImport::decode(raw, LegacyNativeFiles::default()), Err(Error::InvalidDocument)));
    }
    let deep = format!(
        r#"{{"schemaVersion":1,"values":{{"agent-halo.runtime-layout.v1":{}0.3{}}}}}"#,
        "[".repeat(100),
        "]".repeat(100),
    );
    assert!(matches!(
        LegacyImport::decode(deep.as_bytes(), LegacyNativeFiles::default()),
        Err(Error::InvalidDocument)
    ));
}

#[test]
fn imports_the_renderer_fixture_and_native_files_and_reopens_without_rewriting() {
    let tmp = tempdir().unwrap();
    let path = tmp.path().join("native");
    let store = Store::open(&path).unwrap();
    let legacy = LegacyImport::decode(
        EXPORT,
        LegacyNativeFiles {
            display_preference: Some(br#"{"id":"macos:123","fingerprint":"Fixture|1920x1080|1.000"}"#),
            pet_position: Some(
                br#"{"schemaVersion":2,"displayId":"macos:123","displayFingerprint":"Fixture|1920x1080|1.000","xRatio":0.4,"yRatio":1.0}"#,
            ),
            battery_sleep: Some(br#"{"armed":true}"#),
        },
    )
    .unwrap();
    assert!(legacy.native_file_issues().is_empty());
    assert_eq!(legacy.values().len(), 26);
    let report = store.import_legacy(0, &legacy).unwrap();
    assert_eq!(report.imported.len(), 26);
    assert_eq!(report.revision, 1);
    assert!(report.conflicts.is_empty());

    let bytes = fs::read(path.join("settings.json")).unwrap();
    let reopened = Store::open(&path).unwrap();
    let snapshot = reopened.snapshot().unwrap();
    assert_eq!(&snapshot.values, legacy.values());
    assert_eq!(
        snapshot.values[&SettingKey::UsageVisibility],
        json!(["cursor", "codex"])
    );
    assert_eq!(
        snapshot.values[&SettingKey::Pomodoro]["endsAt"],
        1_780_001_080_000_u64
    );
    assert_eq!(snapshot.values[&SettingKey::DisplayPreference]["name"], "");
    assert_eq!(
        snapshot.values[&SettingKey::BatterySleep],
        json!({"armed": true, "thresholdPercent": 10})
    );

    let report = reopened.import_legacy(1, &legacy).unwrap();
    assert_eq!(report.unchanged.len(), 26);
    assert!(report.imported.is_empty());
    assert_eq!(report.revision, 1);
    assert_eq!(fs::read(path.join("settings.json")).unwrap(), bytes);
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o700
    );
    for name in ["settings.json", "settings.lock"] {
        assert_eq!(
            fs::metadata(path.join(name)).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}

#[test]
fn imports_recovered_stopwatch_usage_and_keep_awake_settings() {
    use SettingKey::{Stopwatch, StopwatchHistory, SystemKeepAwakeMode, UsageSettings};
    let tmp = tempdir().unwrap();
    let store = Store::open(tmp.path().join("native")).unwrap();
    let legacy = LegacyImport::decode(RECOVERY_EXPORT, LegacyNativeFiles::default()).unwrap();
    let report = store.import_legacy(0, &legacy).unwrap();
    assert_eq!(report.imported.len(), 4);

    let snapshot = store.snapshot().unwrap();
    assert_eq!(snapshot.values[&SystemKeepAwakeMode], "off");
    assert_eq!(snapshot.values[&UsageSettings]["refreshMs"], 3_600_000);
    assert_eq!(snapshot.values[&UsageSettings]["timeFormat"], "auto");
    assert_eq!(snapshot.values[&Stopwatch]["status"], "paused");
    assert_eq!(
        snapshot.values[&Stopwatch]["accumulatedMs"],
        31_536_000_000_u64
    );
    let entries = snapshot.values[&StopwatchHistory]["entries"]
        .as_array()
        .unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0]["durationMs"], 31_536_000_000_u64);
    assert_eq!(entries[1]["durationMs"], 10_000);
}

#[test]
fn runtime_identity_bounds_count_utf16_code_units() {
    use SettingKey::RuntimeEndedIdentities;
    let prefix = format!("{:x<42}", "19:1780000000000:workspace:/synthetic/");
    let long_key = format!("{prefix}{}", "界".repeat(230));
    let limit_key = format!("{prefix}{}😀", "界".repeat(468));
    let over_limit_key = format!("{limit_key}x");
    assert_eq!(long_key.encode_utf16().count(), 272);
    assert_eq!(long_key.len(), 732);
    assert_eq!(limit_key.encode_utf16().count(), 512);
    assert_eq!(over_limit_key.encode_utf16().count(), 513);
    let renderer_export = |keys: &[&str]| {
        serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "values": {
                RuntimeEndedIdentities.as_str(): {
                    "schemaVersion": 1,
                    "entries": keys.iter().map(|key| json!({"key": key, "endedAt": 1_780_000_002_000_u64})).collect::<Vec<_>>(),
                },
            },
        }))
        .unwrap()
    };
    let accepted = renderer_export(&[&long_key, &limit_key]);
    let legacy = LegacyImport::decode(&accepted, LegacyNativeFiles::default()).unwrap();
    let tmp = tempdir().unwrap();
    let path = tmp.path().join("native");
    let store = Store::open(&path).unwrap();
    assert_eq!(
        store.import_legacy(0, &legacy).unwrap().imported,
        vec![RuntimeEndedIdentities]
    );
    assert_eq!(
        Store::open(path).unwrap().snapshot().unwrap().values,
        *legacy.values()
    );

    let oversized = renderer_export(&[&over_limit_key]);
    assert!(matches!(
        LegacyImport::decode(&oversized, LegacyNativeFiles::default()),
        Err(Error::InvalidSetting(RuntimeEndedIdentities))
    ));
}

#[test]
fn pet_position_file_requires_the_legacy_integer_schema_version() {
    use SettingKey::PetPosition;
    let legacy = LegacyImport::decode(
        EMPTY,
        LegacyNativeFiles {
            pet_position: Some(
                br#"{"schemaVersion":2.0,"displayId":"macos:123","displayFingerprint":"Fixture","xRatio":0.4,"yRatio":0.7}"#,
            ),
            ..LegacyNativeFiles::default()
        },
    )
    .unwrap();
    assert!(legacy.values().is_empty());
    assert_eq!(
        legacy.native_file_issues(),
        [NativeFileIssue {
            key: PetPosition,
            kind: NativeFileIssueKind::Invalid
        }]
    );
}

#[test]
fn rejects_decimal_battery_thresholds_in_the_legacy_file_and_native_updates() {
    use SettingKey::BatterySleep;
    let legacy = LegacyImport::decode(
        EMPTY,
        LegacyNativeFiles {
            battery_sleep: Some(br#"{"armed":true,"thresholdPercent":10.0}"#),
            ..LegacyNativeFiles::default()
        },
    )
    .unwrap();
    assert!(legacy.values().is_empty());
    assert_eq!(
        legacy.native_file_issues(),
        [NativeFileIssue {
            key: BatterySleep,
            kind: NativeFileIssueKind::Invalid
        }]
    );

    let tmp = tempdir().unwrap();
    let store = Store::open(tmp.path().join("native")).unwrap();
    assert!(matches!(
        store.apply(
            0,
            [(
                BatterySleep,
                Some(json!({"armed":true,"thresholdPercent":10.0}))
            )]
            .into()
        ),
        Err(Error::InvalidSetting(BatterySleep))
    ));
    assert_eq!(store.snapshot().unwrap().revision, 0);

    let integer = LegacyImport::decode(
        EMPTY,
        LegacyNativeFiles {
            battery_sleep: Some(br#"{"armed":true,"thresholdPercent":10}"#),
            ..LegacyNativeFiles::default()
        },
    )
    .unwrap();
    assert!(integer.native_file_issues().is_empty());
    assert_eq!(
        store.import_legacy(0, &integer).unwrap().imported,
        vec![BatterySleep]
    );
    assert_eq!(
        store.snapshot().unwrap().values[&BatterySleep]["thresholdPercent"].as_u64(),
        Some(10)
    );
}

#[test]
fn native_values_and_resets_win_and_rollback_restores_the_first_checkpoint() {
    use SettingKey::{CompletionPetEnabled, Pet, UsageVisibility};
    let tmp = tempdir().unwrap();
    let path = tmp.path().join("native");
    let store = Store::open(&path).unwrap();
    let original = store
        .apply(
            0,
            [(Pet, Some(json!("halo-bot"))), (UsageVisibility, None)].into(),
        )
        .unwrap();
    let legacy = LegacyImport::decode(EXPORT, LegacyNativeFiles::default()).unwrap();

    assert!(matches!(
        store.import_legacy(0, &legacy),
        Err(Error::StaleRevision {
            expected: 0,
            actual: 1
        })
    ));
    let migration = store.import_legacy(1, &legacy).unwrap();
    assert_eq!(migration.conflicts, vec![UsageVisibility, Pet]);
    assert_eq!(migration.revision, 2);
    let backup = store.migration_backup().unwrap().unwrap();
    assert!(backup == original);
    assert_eq!(store.snapshot().unwrap().values[&Pet], "halo-bot");

    let extra = LegacyImport::decode(
        EMPTY,
        LegacyNativeFiles {
            battery_sleep: Some(br#"{"armed":false,"thresholdPercent":27}"#),
            ..LegacyNativeFiles::default()
        },
    )
    .unwrap();
    assert_eq!(store.import_legacy(2, &extra).unwrap().revision, 3);
    let edited = store
        .apply(3, [(CompletionPetEnabled, None)].into())
        .unwrap();
    assert!(edited.removed.contains(&CompletionPetEnabled));
    let retry = store.import_legacy(edited.revision, &legacy).unwrap();
    assert!(retry.conflicts.contains(&CompletionPetEnabled));
    assert_eq!(retry.revision, edited.revision);

    let reopened = Store::open(path).unwrap();
    assert!(matches!(
        reopened.restore_migration_backup(2),
        Err(Error::StaleRevision {
            expected: 2,
            actual: 4
        })
    ));
    let restored = reopened.restore_migration_backup(4).unwrap();
    assert_eq!(restored.revision, 5);
    assert_eq!(restored.values, original.values);
    assert_eq!(restored.removed, original.removed);
    assert!(matches!(
        reopened.restore_migration_backup(5),
        Err(Error::NoMigrationBackup)
    ));
    assert!(reopened.migration_backup().unwrap().is_none());
}

#[test]
fn numeric_equivalence_is_idempotent_and_invalid_native_batches_do_not_partially_write() {
    use SettingKey::{MovementBreakEnabled, UsageLayout};
    let tmp = tempdir().unwrap();
    let store = Store::open(tmp.path().join("native")).unwrap();
    let legacy = LegacyImport::decode(
        br#"{"schemaVersion":1,"values":{"agent-halo.usage-layout.v1":[1]}}"#,
        LegacyNativeFiles::default(),
    )
    .unwrap();
    store
        .apply(0, [(UsageLayout, Some(json!([1.0])))].into())
        .unwrap();
    let report = store.import_legacy(1, &legacy).unwrap();
    assert_eq!(report.revision, 1);
    assert_eq!(report.unchanged, vec![UsageLayout]);
    assert!(store.migration_backup().unwrap().is_none());

    assert!(matches!(
        store.apply(
            1,
            [
                (MovementBreakEnabled, Some(json!(true))),
                (UsageLayout, Some(json!([0.75, "synthetic-secret"]))),
            ]
            .into()
        ),
        Err(Error::InvalidSetting(UsageLayout))
    ));
    assert_eq!(store.snapshot().unwrap().revision, 1);
    assert!(
        !store
            .snapshot()
            .unwrap()
            .values
            .contains_key(&MovementBreakEnabled)
    );
}

#[test]
fn rejects_untrusted_renderer_values_and_surfaces_native_file_issues_without_raw_input() {
    let renderer_documents: &[&[u8]] = &[
        br#"{"schemaVersion":1,"values":{"agent-halo.usage-snapshots.v1":{}}}"#,
        br#"{"schemaVersion":1,"values":{"agent-halo.session-events":{}}}"#,
        br#"{"schemaVersion":1,"values":{"agent-halo.token":"synthetic-secret"}}"#,
        br#"{"schemaVersion":1,"values":{"battery-sleep-preference.json":{"armed":true,"thresholdPercent":10}}}"#,
        br#"{"schemaVersion":1,"values":{"agent-halo.pet":"synthetic-secret"}}"#,
        br#"{"schemaVersion":1,"values":{"agent-halo.pet":"halo-bot","agent-halo.pet":"haloform"}}"#,
        br#"{"schemaVersion":1,"values":{"agent-halo.deleted-sessions":{"fixture":1,"fixture":2}}}"#,
        br#"{"schemaVersion":1,"values":{"agent-halo.pomodoro":{"schemaVersion":2,"phase":"focus","status":"running","completedFocusSessions":2,"remainingMs":100,"phaseDurationMs":1800000,"endsAt":1,"runId":"test","notificationScheduled":"synthetic-secret","lastCompletion":null}}}"#,
        br#"{"schemaVersion":1,"values":{"agent-halo.pomodoro":{"schemaVersion":2,"phase":"focus","status":"paused","completedFocusSessions":2,"remainingMs":100,"phaseDurationMs":1800000,"endsAt":null,"runId":"test","notificationScheduled":false,"lastCompletion":{"id":"test","completedAt":0,"observedAt":0,"completedPhase":"focus","nextPhase":"short-break","notificationScheduled":false,"token":"synthetic-secret"}}}}"#,
    ];
    for document in renderer_documents {
        let error = LegacyImport::decode(document, LegacyNativeFiles::default())
            .err()
            .unwrap();
        assert!(!error.to_string().contains("synthetic-secret"));
    }
    assert!(matches!(
        LegacyImport::decode(
            br#"{"schemaVersion":2,"values":{}}"#,
            LegacyNativeFiles::default()
        ),
        Err(Error::UnsupportedVersion(2))
    ));
    assert!(matches!(
        LegacyImport::decode(
            &vec![b' '; MAX_RENDERER_EXPORT_BYTES + 1],
            LegacyNativeFiles::default()
        ),
        Err(Error::TooLarge)
    ));

    let large = vec![b' '; 8 * 1024 + 1];
    let legacy = LegacyImport::decode(
        EMPTY,
        LegacyNativeFiles {
            display_preference: Some(
                br#"{"id":"macos:1","fingerprint":"Fixture","token":"synthetic-secret"}"#,
            ),
            pet_position: Some(&large),
            battery_sleep: Some(br#"{"armed":false,"thresholdPercent":0}"#),
        },
    )
    .unwrap();
    assert!(legacy.values().is_empty());
    assert_eq!(
        legacy.native_file_issues(),
        [
            NativeFileIssue {
                key: SettingKey::DisplayPreference,
                kind: NativeFileIssueKind::Invalid
            },
            NativeFileIssue {
                key: SettingKey::PetPosition,
                kind: NativeFileIssueKind::TooLarge
            },
            NativeFileIssue {
                key: SettingKey::BatterySleep,
                kind: NativeFileIssueKind::Invalid
            },
        ]
    );
}

#[test]
fn store_never_replaces_corrupt_or_unsupported_data_and_rejects_symlinks() {
    use SettingKey::Pet;
    let tmp = tempdir().unwrap();
    let path = tmp.path().join("native");
    let store = Store::open(&path).unwrap();
    let state_file = path.join("settings.json");
    store
        .apply(0, [(Pet, Some(json!("halo-bot")))].into())
        .unwrap();
    for bytes in [
        br#"{"schemaVersion":99,"active":{"revision":1,"values":{},"removed":[]},"migrationBackup":null}"#.as_slice(),
        br#"{"schemaVersion":1,"active":{"revision":1,"values":{"agent-halo.runtime-layout.v1":[0.3,{"$serde_json::private::Number":"0.7"}]},"removed":[]},"migrationBackup":null}"#.as_slice(),
        b"broken".as_slice(),
    ] {
        fs::write(&state_file, bytes).unwrap();
        assert!(store.apply(1, [(Pet, Some(json!("haloform")))].into()).is_err());
        assert_eq!(fs::read(&state_file).unwrap(), bytes);
    }
    fs::rename(&state_file, path.join("saved")).unwrap();
    symlink(path.join("saved"), &state_file).unwrap();
    assert!(store.snapshot().is_err());
    let symlink_dir = tmp.path().join("linked");
    symlink(&path, &symlink_dir).unwrap();
    assert!(matches!(
        Store::open(symlink_dir.join("")),
        Err(Error::UnsafeStorage)
    ));
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(matches!(Store::open(path), Err(Error::UnsafeStorage)));
}

#[test]
fn concurrent_writers_cannot_both_commit_at_the_same_revision() {
    let tmp = tempdir().unwrap();
    let path = tmp.path().join("native");
    let barrier = Arc::new(Barrier::new(2));
    let handles = ["haloform", "halo-bot"].map(|pet| {
        let barrier = barrier.clone();
        let path = path.clone();
        std::thread::spawn(move || {
            let store = Store::open(path).unwrap();
            barrier.wait();
            store.apply(0, [(SettingKey::Pet, Some(json!(pet)))].into())
        })
    });
    let results = handles.map(|handle| handle.join().unwrap());
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
    assert_eq!(
        results
            .iter()
            .filter(|result| matches!(
                result,
                Err(Error::StaleRevision {
                    expected: 0,
                    actual: 1
                })
            ))
            .count(),
        1
    );
    assert_eq!(Store::open(path).unwrap().snapshot().unwrap().revision, 1);
}

#[test]
fn file_tray_enabled_accepts_only_booleans_and_persists() {
    use SettingKey::FileTrayEnabled;
    let tmp = tempdir().unwrap();
    let path = tmp.path().join("native");
    let store = Store::open(&path).unwrap();
    assert_eq!(FileTrayEnabled.as_str(), "agent-halo.file-tray-enabled");
    assert!(
        store
            .apply(0, [(FileTrayEnabled, Some(json!(true)))].into())
            .is_ok()
    );
    assert!(
        store
            .apply(1, [(FileTrayEnabled, Some(json!("yes")))].into())
            .is_err()
    );
    assert!(
        store
            .apply(1, [(FileTrayEnabled, Some(json!(1)))].into())
            .is_err()
    );
    drop(store);
    let reopened = Store::open(path).unwrap().snapshot().unwrap();
    assert_eq!(reopened.values[&FileTrayEnabled], json!(true));
}
