use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tempfile::{Builder, NamedTempFile};

use crate::Error;

const BACKUP_PREFIX: &str = ".agent-halo-rollback-";

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct Snapshot {
    pub(crate) bytes: Vec<u8>,
    #[cfg(unix)]
    mode: u32,
}

impl Snapshot {
    pub(crate) fn read(path: &Path) -> Result<Option<Self>, Error> {
        let mut file = match options().read(true).open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(Error::io("open", path, error)),
        };
        let data = file
            .metadata()
            .map_err(|error| Error::io("inspect", path, error))?;
        if !data.is_file() {
            return Err(Error::invalid(path, "expected a regular file"));
        }
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)
            .map_err(|error| Error::io("read", path, error))?;
        Ok(Some(Self {
            bytes,
            #[cfg(unix)]
            mode: {
                use std::os::unix::fs::PermissionsExt;
                data.permissions().mode() & 0o777
            },
        }))
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct Change {
    path: PathBuf,
    before: Option<Snapshot>,
    after: Option<Snapshot>,
}

impl Change {
    pub(crate) fn new(path: &Path, before: Option<Snapshot>, bytes: Vec<u8>) -> Self {
        let after = Some(Snapshot {
            bytes,
            #[cfg(unix)]
            mode: before.as_ref().map_or(0o600, |snapshot| snapshot.mode),
        });
        Self {
            path: path.to_owned(),
            before,
            after,
        }
    }
}

#[derive(Deserialize)]
struct Backup {
    version: u8,
    changes: Vec<Change>,
}

pub(crate) fn lock(primary: &Path) -> Result<File, Error> {
    let parent = parent(primary);
    create_dir(parent)?;
    let name = primary.file_name().unwrap().to_string_lossy();
    let path = parent.join(format!(".{name}.agent-halo.lock"));
    let mut open = options();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open.mode(0o600);
    }
    let file = open
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .map_err(|error| Error::io("open installation lock", &path, error))?;
    if !file
        .metadata()
        .map_err(|error| Error::io("inspect lock", &path, error))?
        .is_file()
    {
        return Err(Error::invalid(&path, "expected a regular lock file"));
    }
    file.lock()
        .map_err(|error| Error::io("lock", &path, error))?;
    Ok(file)
}

pub(crate) fn install(primary: &Path, changes: &[Change]) -> Result<Option<PathBuf>, Error> {
    if changes.is_empty() {
        return Ok(None);
    }
    let mut backup = Builder::new()
        .prefix(BACKUP_PREFIX)
        .suffix(".json")
        .tempfile_in(parent(primary))
        .map_err(|error| Error::io("create backup", primary, error))?;
    #[derive(Serialize)]
    struct Record<'a> {
        version: u8,
        changes: &'a [Change],
    }
    let record = Record {
        version: 1,
        changes,
    };
    serde_json::to_writer(&mut backup, &record)
        .map_err(|error| Error::invalid(backup.path(), &format!("write backup: {error}")))?;
    backup
        .as_file()
        .sync_all()
        .map_err(|error| Error::io("sync backup", backup.path(), error))?;
    let (_, path) = backup
        .keep()
        .map_err(|error| Error::io("keep backup", primary, error.error))?;
    sync_parent(&path)?;
    apply(changes)
        .map_err(|error| Error(format!("{error}. Recovery record: {}", path.display())))?;
    Ok(Some(path))
}

pub(crate) fn read_backup(
    primary: &Path,
    backup: &Path,
    destinations: &[&Path],
) -> Result<Vec<Change>, Error> {
    if backup.parent() != primary.parent()
        || !backup
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with(BACKUP_PREFIX) && name.ends_with(".json"))
    {
        return Err(Error::invalid(
            backup,
            "expected a backup beside the integration file",
        ));
    }
    let snapshot =
        Snapshot::read(backup)?.ok_or_else(|| Error::invalid(backup, "backup is missing"))?;
    let record: Backup = serde_json::from_slice(&snapshot.bytes)
        .map_err(|error| Error::invalid(backup, &format!("invalid backup: {error}")))?;
    if record.version != 1 || record.changes.is_empty() {
        return Err(Error::invalid(backup, "unrecognized backup"));
    }
    for (index, change) in record.changes.iter().enumerate() {
        if !destinations.contains(&change.path.as_path())
            || record.changes[..index]
                .iter()
                .any(|entry| entry.path == change.path)
            || change.after.is_none()
            || change.before == change.after
        {
            return Err(Error::invalid(
                backup,
                "backup does not match the integration files",
            ));
        }
        #[cfg(unix)]
        if change
            .before
            .iter()
            .chain(&change.after)
            .any(|file| file.mode > 0o777)
        {
            return Err(Error::invalid(backup, "invalid file permissions in backup"));
        }
    }
    Ok(record.changes)
}

pub(crate) fn restore(changes: &[Change]) -> Result<(), Error> {
    let mut restore = Vec::new();
    for change in changes.iter().rev() {
        let current = Snapshot::read(&change.path)?;
        if current == change.before {
            continue;
        }
        if current != change.after {
            return Err(conflict(&change.path));
        }
        restore.push(Change {
            path: change.path.clone(),
            before: change.after.clone(),
            after: change.before.clone(),
        });
    }
    apply(&restore)
}

fn apply(changes: &[Change]) -> Result<(), Error> {
    let mut applied = Vec::new();
    for change in changes {
        let result = replace(&change.path, &change.before, &change.after).and_then(|()| {
            applied.push(change);
            sync_parent(&change.path)
        });
        if let Err(error) = result {
            let mut rollback_errors = Vec::new();
            for change in applied.into_iter().rev() {
                if let Err(error) = replace(&change.path, &change.after, &change.before)
                    .and_then(|()| sync_parent(&change.path))
                {
                    rollback_errors.push(error.to_string());
                }
            }
            if rollback_errors.is_empty() {
                return Err(error);
            }
            return Err(Error(format!(
                "{error}. Rollback incomplete: {}",
                rollback_errors.join(", ")
            )));
        }
    }
    Ok(())
}

fn replace(
    path: &Path,
    expected: &Option<Snapshot>,
    replacement: &Option<Snapshot>,
) -> Result<(), Error> {
    let staged = replacement
        .as_ref()
        .map(|value| stage(path, value))
        .transpose()?;
    if Snapshot::read(path)? != *expected {
        return Err(conflict(path));
    }
    match staged {
        Some(file) => {
            let result = if expected.is_none() {
                file.persist_noclobber(path)
            } else {
                file.persist(path)
            };
            result.map_err(|error| Error::io("replace", path, error.error))?;
        }
        None => fs::remove_file(path).map_err(|error| Error::io("remove", path, error))?,
    }
    Ok(())
}

fn stage(path: &Path, value: &Snapshot) -> Result<NamedTempFile, Error> {
    let parent = parent(path);
    create_dir(parent)?;
    let mut staged = NamedTempFile::new_in(parent)
        .map_err(|error| Error::io("stage replacement", path, error))?;
    staged
        .write_all(&value.bytes)
        .map_err(|error| Error::io("write replacement", path, error))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        staged
            .as_file()
            .set_permissions(fs::Permissions::from_mode(value.mode))
            .map_err(|error| Error::io("set replacement permissions", path, error))?;
    }
    staged
        .as_file()
        .sync_all()
        .map_err(|error| Error::io("sync replacement", path, error))?;
    Ok(staged)
}

fn sync_parent(path: &Path) -> Result<(), Error> {
    #[cfg(unix)]
    File::open(parent(path))
        .and_then(|directory| directory.sync_all())
        .map_err(|error| Error::io("sync parent directory", parent(path), error))?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

fn conflict(path: &Path) -> Error {
    Error::invalid(path, "file changed since it was read")
}

fn create_dir(path: &Path) -> Result<(), Error> {
    fs::create_dir_all(path).map_err(|error| Error::io("create directory", path, error))
}

fn parent(path: &Path) -> &Path {
    path.parent().expect("validated absolute file path")
}

fn options() -> OpenOptions {
    #[allow(unused_mut)]
    let mut open = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    open
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_second_write_reverts_first_write() {
        let root = tempfile::tempdir().unwrap();
        let first = root.path().join("first");
        let second = root.path().join("second");
        fs::write(&first, b"original").unwrap();
        fs::write(&second, b"expected").unwrap();
        let first_before = Snapshot::read(&first).unwrap();
        let second_before = Snapshot::read(&second).unwrap();
        let changes = [
            Change::new(&first, first_before, b"new".to_vec()),
            Change::new(&second, second_before, b"new".to_vec()),
        ];
        fs::write(&second, b"later edit").unwrap();
        let error = apply(&changes).unwrap_err();
        assert!(error.to_string().contains("file changed"));
        assert_eq!(fs::read(first).unwrap(), b"original");
        assert_eq!(fs::read(second).unwrap(), b"later edit");
    }
}
