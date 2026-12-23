use std::{
    collections::BTreeMap,
    fs::{File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

use halo_core::{
    liveness::{EndedIdentity, LivenessIdentity, MAX_ENDED_IDENTITIES},
    protocol::Event,
};
use halo_store::{Changes, Error, SessionSettings, SettingKey, Snapshot, Store};
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

use crate::{HistoryTarget, model::Cutoffs};

const MAX_HISTORY_BYTES: usize = 4 * 1024 * 1024;
const MAX_HISTORY_RECORD_BYTES: usize = 64 * 1024;
const HISTORY_FILE: &str = "presence-history.json";
const HEADER: &[u8] = b"{\"version\":1,\"events\":[\n";
const DEFERRED_HEADER: &[u8] = b"\n],\"deferred\":[\n";
const FOOTER: &[u8] = b"\n]}\n";
const MAX_HISTORY_FILE_BYTES: usize = 2 * MAX_HISTORY_BYTES + DEFERRED_HEADER.len();

pub struct HistoryFile {
    directory: PathBuf,
    _lease: File,
    last_written: Vec<u8>,
}

#[derive(Deserialize)]
struct HistoryDocument {
    version: u32,
    events: Vec<Event>,
    #[serde(default)]
    deferred: Vec<Event>,
}

impl HistoryFile {
    /// Acquire an exclusive writer lease while allowing halo-store to manage
    /// its own per-transaction lock for settings shared with other surfaces.
    pub fn open(directory: &Path) -> io::Result<(Self, Vec<Event>)> {
        let mut options = private_file();
        let lease = options
            .write(true)
            .create(true)
            .open(directory.join("presence-history.lock"))?;
        check_private(&lease)?;
        lease.try_lock()?;
        let path = directory.join(HISTORY_FILE);
        let mut last_written = Vec::new();
        let events = match private_file().open(path) {
            Ok(file) => {
                check_private(&file)?;
                file.take(MAX_HISTORY_FILE_BYTES as u64 + 1)
                    .read_to_end(&mut last_written)?;
                if last_written.len() > MAX_HISTORY_FILE_BYTES {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                let document: HistoryDocument = serde_json::from_slice(&last_written)
                    .map_err(|_| io::ErrorKind::InvalidData)?;
                if document.version != 1 {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                document
                    .events
                    .into_iter()
                    .chain(document.deferred)
                    .collect()
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(error) => return Err(error),
        };
        Ok((
            Self {
                directory: directory.to_owned(),
                _lease: lease,
                last_written,
            },
            events,
        ))
    }

    pub fn save<'a>(
        &mut self,
        history: impl Iterator<Item = &'a Event>,
        deferred: &[Event],
    ) -> io::Result<()> {
        // Both sets have a byte budget. One replacement moves records between
        // them atomically, and deferred migration rows leave room for new history.
        let mut bytes = Vec::new();
        bytes.extend_from_slice(HEADER);
        write_events(&mut bytes, history)?;
        if !deferred.is_empty() {
            bytes.extend_from_slice(DEFERRED_HEADER);
            write_events(&mut bytes, deferred.iter())?;
        }
        bytes.extend_from_slice(FOOTER);
        if bytes == self.last_written {
            return Ok(());
        }

        let mut temporary = NamedTempFile::new_in(&self.directory)?;
        temporary
            .as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o600))?;
        temporary.write_all(&bytes)?;
        temporary.as_file().sync_all()?;
        temporary
            .persist(self.directory.join(HISTORY_FILE))
            .map_err(|error| error.error)?;
        File::open(&self.directory)?.sync_all()?;
        self.last_written = bytes;
        Ok(())
    }
}

fn write_events<'a>(
    bytes: &mut Vec<u8>,
    history: impl Iterator<Item = &'a Event>,
) -> io::Result<()> {
    let mut events: Vec<_> = history.collect();
    events.sort_by_key(|event| event.timestamp_ms());
    let mut used = HEADER.len() + FOOTER.len();
    let mut records = Vec::new();
    for event in events.into_iter().rev() {
        let record = serde_json::to_vec(event).map_err(|_| io::ErrorKind::InvalidData)?;
        if record.len() > MAX_HISTORY_RECORD_BYTES {
            continue;
        }
        used += record.len() + 2;
        if used > MAX_HISTORY_BYTES {
            break;
        }
        records.push(record);
    }
    for (index, record) in records.into_iter().rev().enumerate() {
        if index != 0 {
            bytes.extend_from_slice(b",\n");
        }
        bytes.extend(record);
    }
    Ok(())
}

fn private_file() -> OpenOptions {
    let mut options = OpenOptions::new();
    options
        .read(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    options
}

fn check_private(file: &File) -> io::Result<()> {
    let metadata = file.metadata()?;
    if metadata.is_file()
        && metadata.uid() == unsafe { libc::geteuid() }
        && metadata.mode() & 0o777 == 0o600
        && metadata.nlink() == 1
    {
        return Ok(());
    }
    Err(io::ErrorKind::PermissionDenied.into())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct StoredEnded {
    key: String,
    ended_at: i64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct StoredEndedDocument {
    schema_version: u32,
    entries: Vec<StoredEnded>,
}

pub struct Settings {
    store: Store,
    directory: PathBuf,
}

impl Settings {
    pub fn open(directory: &Path) -> Result<(Self, SessionSettings), Error> {
        let store = Store::open(directory)?;
        let snapshot = store.session_settings()?;
        Ok((
            Self {
                store,
                directory: directory.into(),
            },
            snapshot,
        ))
    }

    pub fn snapshot(&self) -> Result<SessionSettings, Error> {
        self.store.session_settings()
    }

    pub fn change_history(
        &self,
        snapshot: &Snapshot,
        targets: &[HistoryTarget],
        delete: bool,
        now: i64,
    ) -> Result<Snapshot, Error> {
        let changes = {
            let mut dismissed = dismissals(snapshot);
            let mut deleted = deletions(snapshot);
            for target in targets {
                let id = &target.conversation_id;
                let cutoff = now.max(target.last_activity_at_ms);
                if delete {
                    dismissed.remove(id);
                    let existing = deleted.entry(id.to_owned()).or_default();
                    *existing = (*existing).max(cutoff);
                } else {
                    let existing = dismissed.entry(id.to_owned()).or_default();
                    *existing = (*existing).max(cutoff);
                }
            }
            let mut changes = Changes::from([(
                SettingKey::DismissedSessions,
                Some(serde_json::to_value(dismissed).expect("timestamp map")),
            )]);
            if delete {
                changes.insert(
                    SettingKey::DeletedSessions,
                    Some(serde_json::to_value(deleted).expect("timestamp map")),
                );
            }
            changes
        };
        self.apply(snapshot.revision, changes)
    }

    pub fn write_ended(
        &self,
        snapshot: &Snapshot,
        entries: &[EndedIdentity],
    ) -> Result<Snapshot, Error> {
        let changes = {
            let mut existing: BTreeMap<_, _> = ended_identities(snapshot)
                .into_iter()
                .map(|entry| (entry.identity, entry.ended_at_ms))
                .collect();
            for entry in entries {
                let ended_at = existing.entry(entry.identity.clone()).or_default();
                *ended_at = (*ended_at).max(entry.ended_at_ms);
            }
            let mut stored: Vec<_> = existing
                .into_iter()
                .filter_map(|(identity, ended_at)| {
                    let key = format!(
                        "{}:{}:{}",
                        identity.process_id,
                        identity.source_started_at_ms,
                        identity.conversation_id
                    );
                    (key.encode_utf16().count() <= 512).then_some(StoredEnded { key, ended_at })
                })
                .collect();
            stored.sort_unstable_by(|a, b| b.ended_at.cmp(&a.ended_at).then(a.key.cmp(&b.key)));
            stored.truncate(MAX_ENDED_IDENTITIES);
            Changes::from([(
                SettingKey::RuntimeEndedIdentities,
                Some(
                    serde_json::to_value(StoredEndedDocument {
                        schema_version: 1,
                        entries: stored,
                    })
                    .expect("ended identities"),
                ),
            )])
        };
        self.apply(snapshot.revision, changes)
    }

    fn apply(&self, expected_revision: u64, changes: Changes) -> Result<Snapshot, Error> {
        match self.store.apply(expected_revision, changes) {
            Err(Error::DurabilityUnconfirmed(_)) => {
                File::open(&self.directory)?.sync_all()?;
                let snapshot = self.store.snapshot()?;
                let expected = expected_revision.saturating_add(1);
                if snapshot.revision != expected {
                    return Err(Error::StaleRevision {
                        expected,
                        actual: snapshot.revision,
                    });
                }
                Ok(snapshot)
            }
            result => result,
        }
    }
}

pub fn dismissals(snapshot: &Snapshot) -> Cutoffs {
    cutoffs(snapshot, SettingKey::DismissedSessions)
}

pub fn deletions(snapshot: &Snapshot) -> Cutoffs {
    cutoffs(snapshot, SettingKey::DeletedSessions)
}

fn cutoffs(snapshot: &Snapshot, setting: SettingKey) -> Cutoffs {
    snapshot
        .values
        .get(&setting)
        .and_then(|value| value.as_object())
        .into_iter()
        .flatten()
        .filter_map(|(id, value)| {
            // Legacy JSON numbers can be normalized integral floats.
            value.as_f64().map(|at| (id.clone(), at as i64))
        })
        .collect()
}

pub fn ended_identities(snapshot: &Snapshot) -> Vec<EndedIdentity> {
    snapshot
        .values
        .get(&SettingKey::RuntimeEndedIdentities)
        .and_then(|value| value["entries"].as_array())
        .into_iter()
        .flatten()
        .filter_map(|value| {
            let text = value["key"].as_str()?;
            let mut parts = text.splitn(3, ':');
            let process_id = parts.next()?.parse().ok()?;
            let source_started_at_ms = parts.next()?.parse().ok()?;
            let conversation_id = parts.next()?.to_owned();
            let ended_at_ms = value["endedAt"].as_f64()? as i64;
            Some(EndedIdentity {
                identity: LivenessIdentity {
                    conversation_id,
                    process_id,
                    source_started_at_ms,
                },
                ended_at_ms,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pre_rollback_revision_cannot_write_history_or_ended_identities() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("settings");
        let (settings, baseline) = Settings::open(&directory).unwrap();
        let setup = Store::open(directory).unwrap();
        let legacy = halo_store::LegacyImport::decode(
            br#"{"schemaVersion":1,"values":{"agent-halo.dismissed-sessions":{"fixture":1000}}}"#,
            halo_store::LegacyNativeFiles::default(),
        )
        .unwrap();
        let imported = setup
            .import_legacy(baseline.active.revision, &legacy)
            .unwrap();
        let stale = settings.snapshot().unwrap().active;
        let rollback = setup.restore_migration_backup(imported.revision).unwrap();
        let ended = EndedIdentity {
            identity: LivenessIdentity {
                conversation_id: "fixture".into(),
                process_id: 42,
                source_started_at_ms: 1000,
            },
            ended_at_ms: 1500,
        };
        let target = HistoryTarget {
            conversation_id: "fixture".into(),
            last_activity_at_ms: 1000,
            status: crate::SessionStatus::Done,
        };
        assert!(matches!(
            settings.write_ended(&stale, &[ended]),
            Err(Error::StaleRevision { .. })
        ));
        assert!(matches!(
            settings.change_history(&stale, &[target], true, 2000),
            Err(Error::StaleRevision { .. })
        ));
        let current = settings.snapshot().unwrap().active;
        assert_eq!(current.revision, rollback.revision);
        assert_eq!(current.values, baseline.active.values);
    }

    #[test]
    fn ended_identity_limits_include_the_prefix_and_use_utf16() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("settings");
        let (settings, snapshot) = Settings::open(&directory).unwrap();
        let process_id = 42;
        let source_started_at_ms = 1_700_000_000_000;
        let prefix = format!("{process_id}:{source_started_at_ms}:");
        let at_limit = "ก".repeat(512 - prefix.len());
        let beyond_limit = format!("{at_limit}🟢");
        let identity = |conversation_id| EndedIdentity {
            identity: LivenessIdentity {
                conversation_id,
                process_id,
                source_started_at_ms,
            },
            ended_at_ms: 1_700_000_005_000,
        };
        let kept = identity(at_limit);
        settings
            .write_ended(&snapshot.active, &[kept.clone(), identity(beyond_limit)])
            .unwrap();
        let reopened = Store::open(directory).unwrap().snapshot().unwrap();
        assert_eq!(ended_identities(&reopened), [kept]);
    }
}
