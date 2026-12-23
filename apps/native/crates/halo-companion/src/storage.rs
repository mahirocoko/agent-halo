use std::collections::BTreeSet;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use halo_focus::{FocusController, LegacyStorage};
use halo_store::{SettingKey, Settings, Snapshot, Store};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tempfile::NamedTempFile;

use crate::CompanionError;

const SNAPSHOT: &str = "focus-state.json";
const MAX_SNAPSHOT_BYTES: u64 = 2 * 1024 * 1024;
const MIGRATION: &str = "companionMigration";
const LEGACY_KEYS: [SettingKey; 6] = [
    SettingKey::Pomodoro,
    SettingKey::PomodoroSettings,
    SettingKey::Stopwatch,
    SettingKey::StopwatchHistory,
    SettingKey::CompletionPetEnabled,
    SettingKey::MovementBreakEnabled,
];

const TIMER_KEYS: [SettingKey; 4] = [
    SettingKey::Pomodoro,
    SettingKey::PomodoroSettings,
    SettingKey::Stopwatch,
    SettingKey::StopwatchHistory,
];

#[derive(Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Migration {
    source: Settings,
    native_edits: BTreeSet<SettingKey>,
    clear_old_notification: bool,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Position {
    pub display_id: String,
    pub display_fingerprint: String,
    pub x_ratio: f64,
    pub y_ratio: f64,
}

impl Position {
    pub fn new(
        display_id: String,
        display_fingerprint: String,
        x_ratio: f64,
        y_ratio: f64,
    ) -> Self {
        Self {
            display_id,
            display_fingerprint,
            x_ratio,
            y_ratio,
        }
    }
}

pub(crate) struct Storage {
    settings: Store,
    directory: PathBuf,
    last_snapshot: Option<String>,
    migration: Migration,
    // The stable lock inode remains in the directory between launches.
    _owner: File,
}

impl Storage {
    pub fn open(
        directory: &Path,
        now: u64,
    ) -> Result<(Self, FocusController, Option<Position>), CompanionError> {
        let settings = Store::open(directory)?;
        let owner = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(directory.join("focus-state.lock"))?;
        if !owner.metadata()?.is_file() {
            return Err(
                io::Error::new(io::ErrorKind::InvalidData, "Invalid Focus lock file").into(),
            );
        }
        // SAFETY: The descriptor stays open and owned by Storage for the lock lifetime.
        if unsafe { libc::flock(owner.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::WouldBlock {
                return Err(CompanionError::AlreadyRunning);
            }
            return Err(error.into());
        }

        let snapshot = settings.snapshot()?;
        let position = position(&snapshot)?;
        let last_snapshot = read_snapshot(directory)?;
        let (focus, migration) = if let Some(raw) = &last_snapshot {
            let focus = FocusController::from_snapshot_json(raw, now)?;
            let envelope: Value = serde_json::from_str(raw)?;
            let saved = envelope
                .get(MIGRATION)
                .and_then(|saved| serde_json::from_value(saved.clone()).ok());
            let migration = match saved {
                Some(migration) => migration,
                None => Migration::from_untracked(
                    &focus,
                    &snapshot,
                    settings.migration_backup()?.as_ref(),
                    now,
                ),
            };
            (focus, migration)
        } else {
            let source = source_records(&snapshot);
            let focus = from_store_records(&source, now);
            let migration = Migration {
                clear_old_notification: source.contains_key(&SettingKey::Pomodoro),
                source,
                ..Migration::default()
            };
            (focus, migration)
        };
        let mut storage = Self {
            settings,
            directory: directory.to_owned(),
            last_snapshot,
            migration,
            _owner: owner,
        };
        let focus = storage.reconcile(&snapshot, &focus, now)?.unwrap_or(focus);
        Ok((storage, focus, position))
    }

    pub fn reload(
        &mut self,
        focus: &FocusController,
        now: u64,
    ) -> Result<(Option<FocusController>, Option<Position>), CompanionError> {
        let snapshot = self.settings.snapshot()?;
        let position = position(&snapshot)?;
        Ok((self.reconcile(&snapshot, focus, now)?, position))
    }

    pub fn mark_native(&mut self, key: SettingKey) {
        self.migration.native_edits.insert(key);
    }

    pub fn needs_notification_cleanup(&self) -> bool {
        self.migration.clear_old_notification
    }

    pub fn complete_notification_cleanup(&mut self) {
        self.migration.clear_old_notification = false;
    }

    fn reconcile(
        &mut self,
        snapshot: &Snapshot,
        focus: &FocusController,
        now: u64,
    ) -> Result<Option<FocusController>, CompanionError> {
        let source = source_records(snapshot);
        let changed = |key: SettingKey| {
            !self.migration.native_edits.contains(&key)
                && source.get(&key) != self.migration.source.get(&key)
        };
        let replace_pomodoro = changed(SettingKey::Pomodoro)
            || (changed(SettingKey::PomodoroSettings)
                && !self.migration.native_edits.contains(&SettingKey::Pomodoro)
                && !source.contains_key(&SettingKey::Pomodoro));
        let replacement = if replace_pomodoro || LEGACY_KEYS.into_iter().any(changed) {
            let mut incoming = source.clone();
            if self
                .migration
                .native_edits
                .contains(&SettingKey::PomodoroSettings)
            {
                let native = focus.to_legacy();
                incoming.insert(
                    SettingKey::PomodoroSettings,
                    serde_json::from_str(&native[SettingKey::PomodoroSettings.as_str()])?,
                );
            }
            let incoming: Value =
                serde_json::from_str(&from_store_records(&incoming, now).to_snapshot_json())?;
            let mut current: Value = serde_json::from_str(&focus.to_snapshot_json())?;
            for key in LEGACY_KEYS {
                if changed(key) || (key == SettingKey::Pomodoro && replace_pomodoro) {
                    current["storage"][key.as_str()] = incoming["storage"][key.as_str()].clone();
                }
            }
            if replace_pomodoro {
                // Legacy notification flags describe the previous owner, not
                // the request that this coordinator will submit after commit.
                for field in [
                    "scheduledNotificationDeadlineMs",
                    "exactNotificationPossible",
                    "retryNotificationCancel",
                    "fallbackRecovery",
                ] {
                    current[field] = incoming[field].clone();
                }
            }
            Some(FocusController::from_snapshot_json(
                &current.to_string(),
                now,
            )?)
        } else {
            None
        };
        self.migration.source = source;
        self.migration.clear_old_notification |= replace_pomodoro;
        Ok(replacement)
    }

    pub fn save_focus(&mut self, snapshot: String) -> Result<(), CompanionError> {
        let mut snapshot: Value = serde_json::from_str(&snapshot)?;
        snapshot[MIGRATION] = serde_json::to_value(&self.migration)?;
        let snapshot = snapshot.to_string();
        if self.last_snapshot.as_ref() == Some(&snapshot) {
            return Ok(());
        }
        let mut candidate = NamedTempFile::new_in(&self.directory)?;
        candidate.write_all(snapshot.as_bytes())?;
        candidate.as_file().sync_all()?;
        candidate
            .persist(self.directory.join(SNAPSHOT))
            .map_err(|error| error.error)?;
        File::open(&self.directory)?.sync_all()?;
        self.last_snapshot = Some(snapshot);
        Ok(())
    }

    pub fn save_position(&self, position: &Position) -> Result<(), CompanionError> {
        let value = json!({
            "schemaVersion": 2,
            "displayId": position.display_id,
            "displayFingerprint": position.display_fingerprint,
            "xRatio": position.x_ratio,
            "yRatio": position.y_ratio,
        });
        for _ in 0..4 {
            let revision = self.settings.snapshot()?.revision;
            let changes = [(SettingKey::PetPosition, Some(value.clone()))].into();
            match self.settings.apply(revision, changes) {
                Ok(_) => return Ok(()),
                Err(halo_store::Error::StaleRevision { .. }) => continue,
                Err(error) => return Err(error.into()),
            }
        }
        Err(io::Error::other("Pet position could not be saved because settings changed").into())
    }
}

impl Migration {
    fn from_untracked(
        focus: &FocusController,
        active: &Snapshot,
        backup: Option<&Snapshot>,
        now: u64,
    ) -> Self {
        let source = source_records(backup.unwrap_or(active));
        let current = focus.to_legacy();
        let before_import = from_store_records(&source, now).to_legacy();
        let after_import = from_store_records(&source_records(active), now).to_legacy();
        // Older native snapshots have no explicit ownership. Keep any timer
        // record that differs from both possible legacy seeds.
        let native_edits = TIMER_KEYS
            .into_iter()
            .filter(|key| {
                let wire = key.as_str();
                current[wire] != before_import[wire] && current[wire] != after_import[wire]
            })
            .collect();
        Self {
            source,
            native_edits,
            clear_old_notification: false,
        }
    }
}

fn source_records(snapshot: &Snapshot) -> Settings {
    LEGACY_KEYS
        .into_iter()
        .filter_map(|key| Some((key, snapshot.values.get(&key)?.clone())))
        .collect()
}

fn from_store_records(source: &Settings, now: u64) -> FocusController {
    let mut legacy: LegacyStorage = source
        .iter()
        .map(|(key, value)| (key.as_str().into(), value.to_string()))
        .collect();
    // A legacy request belongs to the old app. Recovery installs a new one.
    if let Some(value) = source.get(&SettingKey::Pomodoro) {
        let mut pomodoro = value.clone();
        pomodoro["notificationScheduled"] = Value::Bool(false);
        if pomodoro["lastCompletion"].is_object() {
            pomodoro["lastCompletion"]["notificationScheduled"] = Value::Bool(false);
        }
        legacy.insert(SettingKey::Pomodoro.as_str().into(), pomodoro.to_string());
    }
    FocusController::from_legacy(&legacy, now)
}

fn position(snapshot: &Snapshot) -> Result<Option<Position>, serde_json::Error> {
    snapshot
        .values
        .get(&SettingKey::PetPosition)
        .map(|value| serde_json::from_value(value.clone()))
        .transpose()
}

fn read_snapshot(directory: &Path) -> Result<Option<String>, io::Error> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(directory.join(SNAPSHOT))
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid Focus state file",
        ));
    }
    let mut raw = String::new();
    file.take(MAX_SNAPSHOT_BYTES + 1).read_to_string(&mut raw)?;
    if raw.len() as u64 > MAX_SNAPSHOT_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Focus state file is too large",
        ));
    }
    Ok(Some(raw))
}
