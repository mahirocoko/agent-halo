//! Private, versioned desktop settings and a reversible import from the Tauri app.
//!
//! The library performs no legacy file discovery or product side effects. Pass
//! the renderer export and optional native preference file contents explicitly.
//! Choose a dedicated native data directory under a trusted, existing parent.

mod schema;
mod wire;

pub use schema::SettingKey;
pub use wire::{
    LegacyImport, LegacyNativeFiles, MAX_RENDERER_EXPORT_BYTES, NativeFileIssue,
    NativeFileIssueKind, SCHEMA_VERSION,
};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Component, Path, PathBuf},
};
use tempfile::NamedTempFile;
use thiserror::Error;

const STATE_FILE: &str = "settings.json";
const LOCK_FILE: &str = "settings.lock";
const MAX_STORE_BYTES: usize = 18 * 1024 * 1024;

pub type Settings = BTreeMap<SettingKey, Value>;
pub type Changes = BTreeMap<SettingKey, Option<Value>>;
type SessionTombstones = BTreeMap<String, i64>;

#[derive(Debug, Error)]
pub enum Error {
    #[error("settings I/O failed: {0}")]
    Io(#[from] io::Error),
    #[error("settings directory or file is not private and owned by the current user")]
    UnsafeStorage,
    #[error("settings document exceeds the size limit")]
    TooLarge,
    #[error("invalid settings document")]
    InvalidDocument,
    #[error("unsupported settings schema version {0}")]
    UnsupportedVersion(u32),
    #[error("invalid value or source for setting {0:?}")]
    InvalidSetting(SettingKey),
    #[error("settings revision changed from {expected} to {actual}")]
    StaleRevision { expected: u64, actual: u64 },
    #[error("settings revision limit reached")]
    RevisionExhausted,
    #[error("no migration backup is available")]
    NoMigrationBackup,
    #[error("settings were replaced but directory sync failed: {0}")]
    DurabilityUnconfirmed(io::Error),
}

#[derive(Clone, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Snapshot {
    pub revision: u64,
    #[serde(deserialize_with = "wire::deserialize_settings")]
    pub values: Settings,
    /// Explicitly reset fields take precedence over a later legacy import.
    pub removed: BTreeSet<SettingKey>,
}

impl Snapshot {
    fn validate(&self) -> Result<(), Error> {
        for (key, value) in &self.values {
            if self.removed.contains(key) || !schema::valid(*key, value) {
                return Err(Error::InvalidSetting(*key));
            }
        }
        Ok(())
    }
}

/// Read together so history can distinguish reversible filters from deletions
/// without racing an import or restore in another consumer.
pub struct SessionSettings {
    pub active: Snapshot,
    pub reversible_deletions: BTreeMap<String, i64>,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct MigrationDeletions {
    #[serde(deserialize_with = "wire::deserialize_tombstones")]
    imported: SessionTombstones,
    #[serde(deserialize_with = "wire::deserialize_tombstones")]
    native: SessionTombstones,
}

impl MigrationDeletions {
    fn is_empty(&self) -> bool {
        self.imported.is_empty() && self.native.is_empty()
    }

    fn record_native(&mut self, active: &Snapshot, replacement: &Value) {
        let previous = session_tombstones(active.values.get(&SettingKey::DeletedSessions));
        for (id, cutoff) in session_tombstones(Some(replacement)) {
            if previous.get(&id).is_none_or(|old| cutoff > *old) {
                let saved = self.native.entry(id).or_insert(cutoff);
                *saved = (*saved).max(cutoff);
            }
        }
    }
}

fn session_tombstones(value: Option<&Value>) -> SessionTombstones {
    value
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter_map(|(id, value)| value.as_f64().map(|at| (id.clone(), at as i64)))
        .collect()
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Document {
    schema_version: u32,
    active: Snapshot,
    #[serde(deserialize_with = "required_optional_snapshot")]
    migration_backup: Option<Snapshot>,
    #[serde(default, skip_serializing_if = "MigrationDeletions::is_empty")]
    migration_deletions: MigrationDeletions,
}

fn required_optional_snapshot<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Snapshot>, D::Error> {
    Option::<Snapshot>::deserialize(deserializer)
}

impl Default for Document {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            active: Snapshot::default(),
            migration_backup: None,
            migration_deletions: MigrationDeletions::default(),
        }
    }
}

impl Document {
    fn check_revision(&self, expected: u64) -> Result<(), Error> {
        let actual = self.active.revision;
        if actual == expected {
            Ok(())
        } else {
            Err(Error::StaleRevision { expected, actual })
        }
    }

    fn advance_revision(&mut self) -> Result<(), Error> {
        self.active.revision = self
            .active
            .revision
            .checked_add(1)
            .ok_or(Error::RevisionExhausted)?;
        Ok(())
    }
}

#[derive(Debug, Default, Eq, PartialEq)]
pub struct ImportReport {
    pub revision: u64,
    pub imported: Vec<SettingKey>,
    pub unchanged: Vec<SettingKey>,
    /// Existing or explicitly reset native values won these conflicts.
    pub conflicts: Vec<SettingKey>,
    pub native_file_issues: Vec<NativeFileIssue>,
}

pub struct Store {
    directory: PathBuf,
}

impl Store {
    /// Use an absolute path to a dedicated directory. Its parent must exist and
    /// be trusted to keep the directory entry stable for the store lifetime.
    pub fn open(directory: impl AsRef<Path>) -> Result<Self, Error> {
        let directory = directory.as_ref();
        if !directory.is_absolute()
            || directory
                .components()
                .any(|part| part == Component::ParentDir)
        {
            return Err(Error::UnsafeStorage);
        }
        // Strip any trailing slash so metadata checks do not dereference a final symlink.
        let directory: PathBuf = directory.components().collect();
        let parent = directory.parent().ok_or(Error::UnsafeStorage)?;
        match DirBuilder::new().mode(0o700).create(&directory) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
        check_directory(&directory)?;
        File::open(parent)?.sync_all()?;
        Ok(Self { directory })
    }

    pub fn snapshot(&self) -> Result<Snapshot, Error> {
        let _lock = self.lock()?;
        Ok(self.read()?.active)
    }

    pub fn session_settings(&self) -> Result<SessionSettings, Error> {
        let _lock = self.lock()?;
        let Document {
            active,
            migration_deletions,
            ..
        } = self.read()?;
        let current = active
            .values
            .get(&SettingKey::DeletedSessions)
            .and_then(Value::as_object);
        let reversible_deletions = migration_deletions
            .imported
            .into_iter()
            .filter(|(id, at)| {
                current
                    .and_then(|entries| entries.get(id))
                    .and_then(Value::as_f64)
                    == Some(*at as f64)
                    && !migration_deletions.native.contains_key(id)
            })
            .collect();
        Ok(SessionSettings {
            active,
            reversible_deletions,
        })
    }

    /// Apply a validated batch at a known revision. A None value explicitly
    /// resets a setting and keeps stale legacy data from resurrecting it.
    pub fn apply(&self, expected_revision: u64, changes: Changes) -> Result<Snapshot, Error> {
        for (key, value) in &changes {
            if value
                .as_ref()
                .is_some_and(|value| !schema::valid(*key, value))
            {
                return Err(Error::InvalidSetting(*key));
            }
        }
        let _lock = self.lock()?;
        let mut document = self.read()?;
        document.check_revision(expected_revision)?;
        let mut changed = false;
        for (key, value) in changes {
            if let Some(value) = value {
                if document
                    .active
                    .values
                    .get(&key)
                    .is_some_and(|current| schema::same_value(current, &value))
                {
                    continue;
                }
                if key == SettingKey::DeletedSessions && document.migration_backup.is_some() {
                    document
                        .migration_deletions
                        .record_native(&document.active, &value);
                }
                document.active.removed.remove(&key);
                document.active.values.insert(key, value);
                changed = true;
            } else {
                let removed_value = document.active.values.remove(&key).is_some();
                let marked_reset = document.active.removed.insert(key);
                changed |= removed_value || marked_reset;
            }
        }
        if changed {
            document.advance_revision()?;
            self.write(&document)?;
        }
        Ok(document.active)
    }

    /// Insert missing fields. Native values and explicit resets win on conflict.
    /// The first effective import atomically saves the pre-import snapshot.
    pub fn import_legacy(
        &self,
        expected_revision: u64,
        legacy: &LegacyImport,
    ) -> Result<ImportReport, Error> {
        let _lock = self.lock()?;
        let mut document = self.read()?;
        document.check_revision(expected_revision)?;
        let mut report = ImportReport {
            native_file_issues: legacy.issues.clone(),
            ..ImportReport::default()
        };
        for (key, value) in &legacy.values {
            match document.active.values.get(key) {
                Some(current) if schema::same_value(current, value) => report.unchanged.push(*key),
                Some(_) => report.conflicts.push(*key),
                None if document.active.removed.contains(key) => report.conflicts.push(*key),
                None => report.imported.push(*key),
            }
        }
        if !report.imported.is_empty() {
            if document.migration_backup.is_none() {
                document.migration_backup = Some(document.active.clone());
            }
            for key in &report.imported {
                document
                    .active
                    .values
                    .insert(*key, legacy.values[key].clone());
                if *key == SettingKey::DeletedSessions {
                    document.migration_deletions.imported =
                        session_tombstones(legacy.values.get(key));
                }
            }
            document.advance_revision()?;
            self.write(&document)?;
        }
        report.revision = document.active.revision;
        Ok(report)
    }

    pub fn migration_backup(&self) -> Result<Option<Snapshot>, Error> {
        let _lock = self.lock()?;
        Ok(self.read()?.migration_backup)
    }

    /// Restore pre-import settings, consume the checkpoint, and advance the revision.
    /// Rollback removes session deletion records introduced by import and merges
    /// explicit native session deletions made after import into the restored snapshot.
    pub fn restore_migration_backup(&self, expected_revision: u64) -> Result<Snapshot, Error> {
        let _lock = self.lock()?;
        let mut document = self.read()?;
        document.check_revision(expected_revision)?;
        let mut backup = document
            .migration_backup
            .take()
            .ok_or(Error::NoMigrationBackup)?;
        let native = std::mem::take(&mut document.migration_deletions).native;
        if !native.is_empty() {
            let key = SettingKey::DeletedSessions;
            let mut deletions = session_tombstones(backup.values.get(&key));
            for (id, cutoff) in native {
                let saved = deletions.entry(id).or_insert(cutoff);
                *saved = (*saved).max(cutoff);
            }
            backup.removed.remove(&key);
            backup.values.insert(key, Value::from_iter(deletions));
        }
        backup.revision = document.active.revision;
        document.active = backup;
        document.advance_revision()?;
        self.write(&document)?;
        Ok(document.active)
    }

    fn lock(&self) -> Result<File, Error> {
        check_directory(&self.directory)?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(self.directory.join(LOCK_FILE))?;
        check_file(&file)?;
        file.lock()?;
        Ok(file)
    }

    fn read(&self) -> Result<Document, Error> {
        let state = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(self.directory.join(STATE_FILE))
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Document::default()),
            Err(error) => return Err(error.into()),
        };
        check_file(&state)?;
        let mut bytes = Vec::new();
        state
            .take(MAX_STORE_BYTES as u64 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() > MAX_STORE_BYTES {
            return Err(Error::TooLarge);
        }
        let document: Document =
            serde_json::from_slice(&bytes).map_err(|_| Error::InvalidDocument)?;
        if document.schema_version != SCHEMA_VERSION {
            return Err(Error::UnsupportedVersion(document.schema_version));
        }
        document.active.validate()?;
        if let Some(backup) = &document.migration_backup {
            if backup.revision >= document.active.revision {
                return Err(Error::InvalidDocument);
            }
            backup.validate()?;
        } else if !document.migration_deletions.is_empty() {
            return Err(Error::InvalidDocument);
        }
        Ok(document)
    }

    fn write(&self, document: &Document) -> Result<(), Error> {
        let bytes = serde_json::to_vec(document).map_err(|_| Error::InvalidDocument)?;
        if bytes.len() > MAX_STORE_BYTES {
            return Err(Error::TooLarge);
        }
        let mut temporary = NamedTempFile::new_in(&self.directory)?;
        temporary
            .as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
        temporary.write_all(&bytes)?;
        temporary.as_file().sync_all()?;
        temporary
            .persist(self.directory.join(STATE_FILE))
            .map_err(|failure| failure.error)?;
        File::open(&self.directory)
            .and_then(|directory| directory.sync_all())
            .map_err(Error::DurabilityUnconfirmed)?;
        Ok(())
    }
}

fn check_directory(path: &Path) -> Result<(), Error> {
    let metadata = fs::symlink_metadata(path)?;
    // SAFETY: geteuid takes no arguments and has no failure conditions.
    let uid = unsafe { libc::geteuid() };
    if !metadata.is_dir() || metadata.uid() != uid || metadata.mode() & 0o777 != 0o700 {
        return Err(Error::UnsafeStorage);
    }
    Ok(())
}

fn check_file(file: &File) -> Result<(), Error> {
    let metadata = file.metadata()?;
    // SAFETY: geteuid takes no arguments and has no failure conditions.
    let uid = unsafe { libc::geteuid() };
    if !metadata.is_file()
        || metadata.uid() != uid
        || metadata.mode() & 0o777 != 0o600
        || metadata.nlink() != 1
    {
        return Err(Error::UnsafeStorage);
    }
    Ok(())
}
