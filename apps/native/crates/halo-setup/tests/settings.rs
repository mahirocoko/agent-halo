#![cfg(target_os = "macos")]

use halo_setup::{
    AwakeMode, AwakeTarget, BatteryPreference, BodyState, DisplayPreference, Motion, PartCategory,
    PetIdentity, PetSize, PreferenceEdit, SetupSettings, ShellFinish, Store,
};
use halo_store::{Error, LegacyImport, LegacyNativeFiles, SettingKey};

#[test]
fn setup_edits_round_trip_through_the_shared_store() {
    let temporary = tempfile::tempdir().unwrap();
    let directory = temporary.path().join("prefs");
    let store = Store::open(&directory).unwrap();
    let defaults = SetupSettings::read(&store).unwrap();
    assert_eq!(defaults.display_awake, AwakeMode::Off);
    assert_eq!(defaults.system_awake, AwakeMode::Agent);
    assert_eq!(defaults.battery, BatteryPreference::default());
    assert_eq!(defaults.shell_finish, ShellFinish::OledBlack);
    assert_eq!(defaults.pet, PetIdentity::HaloBot);
    assert_eq!(defaults.pet_size, PetSize::Large);
    assert!(defaults.completion_pet);
    assert!(!defaults.movement_offer);
    assert!(!defaults.file_tray_enabled);

    let preference = DisplayPreference {
        id: "macos:27".into(),
        fingerprint: "synthetic display".into(),
        name: "Fixture".into(),
    };
    let edits = [
        PreferenceEdit::Display(Some(preference.clone())),
        PreferenceEdit::Awake(AwakeTarget::Display, AwakeMode::On),
        PreferenceEdit::Awake(AwakeTarget::System, AwakeMode::Off),
        PreferenceEdit::PetPart(PartCategory::Eyes, 15),
        PreferenceEdit::Pet(PetIdentity::Haloform),
        PreferenceEdit::CompletionPet(false),
        PreferenceEdit::PetSize(PetSize::Small),
        PreferenceEdit::MovementOffer(true),
        PreferenceEdit::PetMotion(BodyState::Attention, Motion::Done),
        PreferenceEdit::NavigationRatio(0.31),
    ];
    let current = edits.iter().fold(defaults, |settings, edit| {
        settings.save(&store, edit).unwrap()
    });
    let reopened = Store::open(directory).unwrap();
    assert_eq!(SetupSettings::read(&reopened).unwrap(), current);
    assert_eq!(current.display, Some(preference));
    assert_eq!(current.display_awake, AwakeMode::On);
    assert_eq!(current.system_awake, AwakeMode::Off);
    assert_eq!(current.pet, PetIdentity::Haloform);
    assert_eq!(current.loadout.to_string(), "f051");
    assert_eq!(current.pet_size, PetSize::Small);
    assert_eq!(current.motion.get(BodyState::Attention), Motion::Done);
    assert_eq!(current.motion.get(BodyState::Working), Motion::Working);
    assert!(!current.completion_pet);
    assert!(current.movement_offer);
    assert_eq!(current.navigation_ratio, 0.31);
    assert_eq!(
        current
            .save(&store, &PreferenceEdit::ResetPetMotion)
            .unwrap()
            .motion,
        Default::default()
    );
}

#[test]
fn stale_compound_edits_and_invalid_values_cannot_overwrite_settings() {
    let temporary = tempfile::tempdir().unwrap();
    let store = Store::open(temporary.path().join("prefs")).unwrap();
    let stale = SetupSettings::read(&store).unwrap();
    let edit = PreferenceEdit::PetPart(PartCategory::Body, 6);
    let current = stale.save(&store, &edit).unwrap();
    assert!(matches!(
        stale.save(&store, &PreferenceEdit::PetPart(PartCategory::Head, 2)),
        Err(Error::StaleRevision { .. })
    ));
    assert!(matches!(
        current.save(&store, &PreferenceEdit::PetPart(PartCategory::Head, 8)),
        Err(Error::InvalidSetting(SettingKey::HaloBotLoadout))
    ));
    assert!(matches!(
        current.save(&store, &PreferenceEdit::NavigationRatio(f64::NAN)),
        Err(Error::InvalidSetting(SettingKey::SetupLayout))
    ));
    assert!(matches!(
        current.save(
            &store,
            &PreferenceEdit::Display(Some(DisplayPreference {
                id: "bad".into(),
                fingerprint: String::new(),
                name: String::new(),
            }))
        ),
        Err(Error::InvalidSetting(SettingKey::DisplayPreference))
    ));
    assert_eq!(SetupSettings::read(&store).unwrap(), current);
}

#[test]
fn power_owner_can_persist_battery_values_without_touching_awake_modes() {
    let temporary = tempfile::tempdir().unwrap();
    let store = Store::open(temporary.path().join("prefs")).unwrap();
    let legacy = LegacyImport::decode(
        br#"{"schemaVersion":1,"values":{}}"#,
        LegacyNativeFiles {
            battery_sleep: Some(br#"{"armed":false}"#),
            ..Default::default()
        },
    )
    .unwrap();
    let report = store.import_legacy(0, &legacy).unwrap();
    let initial = store.snapshot().unwrap();
    assert_eq!(initial.revision, report.revision);
    let settings = SetupSettings::from_snapshot(&initial);
    assert_eq!(settings.battery, BatteryPreference::default());
    let next = BatteryPreference {
        armed: false,
        threshold_percent: 23,
    }
    .save(&store, settings.revision)
    .unwrap();
    let settings = SetupSettings::from_snapshot(&next);
    assert_eq!(settings.battery.threshold_percent, 23);
    assert_eq!(settings.display_awake, AwakeMode::Off);
    assert_eq!(settings.system_awake, AwakeMode::Agent);
    assert!(matches!(
        BatteryPreference {
            armed: false,
            threshold_percent: 101
        }
        .save(&store, settings.revision),
        Err(Error::InvalidSetting(SettingKey::BatterySleep))
    ));
}

#[test]
fn display_automatic_is_an_explicit_reset_and_survives_import() {
    let temporary = tempfile::tempdir().unwrap();
    let store = Store::open(temporary.path().join("prefs")).unwrap();
    let settings = SetupSettings::read(&store)
        .unwrap()
        .save(&store, &PreferenceEdit::Display(None))
        .unwrap();
    let legacy = LegacyImport::decode(
        br#"{"schemaVersion":1,"values":{}}"#,
        LegacyNativeFiles {
            display_preference: Some(br#"{"id":"macos:42","fingerprint":"saved"}"#),
            ..Default::default()
        },
    )
    .unwrap();
    let report = store.import_legacy(settings.revision, &legacy).unwrap();
    assert_eq!(report.conflicts, [SettingKey::DisplayPreference]);
    assert!(report.imported.is_empty());
    assert_eq!(SetupSettings::read(&store).unwrap(), settings);
}

#[test]
fn shell_finish_defaults_to_oled_black_and_persists_dynamic_glass() {
    let temporary = tempfile::tempdir().unwrap();
    let directory = temporary.path().join("prefs");
    let store = Store::open(&directory).unwrap();
    let defaults = SetupSettings::read(&store).unwrap();
    assert_eq!(defaults.shell_finish, ShellFinish::OledBlack);

    let glass = defaults
        .save(
            &store,
            &PreferenceEdit::ShellFinish(ShellFinish::DynamicGlass),
        )
        .unwrap();
    assert_eq!(glass.shell_finish, ShellFinish::DynamicGlass);

    let reopened = Store::open(&directory).unwrap();
    let reread = SetupSettings::read(&reopened).unwrap();
    assert_eq!(reread.shell_finish, ShellFinish::DynamicGlass);
    assert_eq!(reread, glass);

    let tray_on = reread
        .save(&reopened, &PreferenceEdit::FileTrayEnabled(true))
        .unwrap();
    assert!(tray_on.file_tray_enabled);
    let tray_reread = SetupSettings::read(&Store::open(&directory).unwrap()).unwrap();
    assert!(tray_reread.file_tray_enabled);
}
