//! Explicit Setup operations over paths resolved by the app.
//!
//! Status is read-only. Installation and restoration never launch a provider
//! or bridge, call a provider API, or resolve a home directory.

mod config;
mod files;

use std::error;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use config::Provider;
use files::{Change, Snapshot};

const LETTA_MOD: &[u8] = include_bytes!("../../../../../mods/agent-halo.js");
const LETTA_RELAY: &[u8] = include_bytes!("../../../../../hooks/agent-halo-hook.mjs");

#[derive(Clone, Debug)]
pub struct HookPaths {
    pub config: PathBuf,
    pub legacy_script: PathBuf,
    pub bridge: PathBuf,
}

#[derive(Clone, Debug)]
pub struct LettaPaths {
    pub mod_file: PathBuf,
    pub relay: PathBuf,
}

impl LettaPaths {
    fn assets(&self) -> [(&Path, &'static [u8]); 2] {
        // Publish the relay first so a new mod never precedes its companion.
        [(&self.relay, LETTA_RELAY), (&self.mod_file, LETTA_MOD)]
    }
}

#[derive(Clone, Debug)]
pub enum Target {
    Antigravity(HookPaths),
    Cursor(HookPaths),
    Codex(HookPaths),
    Letta(LettaPaths),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Status {
    pub path: PathBuf,
    pub installed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Installation {
    pub path: PathBuf,
    /// Private rollback record, present only if a file was changed.
    pub backup: Option<PathBuf>,
}

#[derive(Debug)]
pub struct Error(String);

impl Error {
    fn io(action: &str, path: &Path, error: io::Error) -> Self {
        Self(format!("{action} {}: {error}", path.display()))
    }

    fn invalid(path: &Path, message: &str) -> Self {
        Self(format!("{}: {message}", path.display()))
    }
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl error::Error for Error {}

impl Target {
    pub fn status(&self) -> Result<Status, Error> {
        self.validate_paths()?;
        let installed = match self.hook() {
            Some((provider, paths)) => {
                let snapshot = Snapshot::read(&paths.config)?;
                let plan = config::prepare(provider, paths, snapshot.as_ref())?;
                if plan.native {
                    plan.content.is_none() && is_executable(&paths.bridge)?
                } else {
                    plan.legacy_complete && is_file(&paths.legacy_script)?
                }
            }
            None => {
                let Self::Letta(paths) = self else {
                    unreachable!()
                };
                paths
                    .assets()
                    .into_iter()
                    .try_fold(true, |complete, (path, expected)| {
                        let snapshot = Snapshot::read(path)?;
                        Ok(complete && snapshot.is_some_and(|file| file.bytes == expected))
                    })?
            }
        };
        Ok(Status {
            path: self.primary().to_owned(),
            installed,
        })
    }

    pub fn install(&self) -> Result<Installation, Error> {
        self.validate_paths()?;
        // Validate existing inputs before creating the lock or backup.
        let backup = if self.plan()?.is_empty() {
            None
        } else {
            let _lock = files::lock(self.primary())?;
            let changes = self.plan()?;
            files::install(self.primary(), &changes)?
        };
        Ok(Installation {
            path: self.primary().to_owned(),
            backup,
        })
    }

    /// Restore a backup returned by this target's install, including after an
    /// app restart. A later edit to a changed file blocks the entire restore.
    /// The private backup remains available after restoring.
    pub fn restore(&self, backup: &Path) -> Result<(), Error> {
        self.validate_paths()?;
        let changes = files::read_backup(self.primary(), backup, &self.destinations())?;
        let _lock = files::lock(self.primary())?;
        files::restore(&changes)
    }

    fn plan(&self) -> Result<Vec<Change>, Error> {
        if let Some((provider, paths)) = self.hook() {
            let before = Snapshot::read(&paths.config)?;
            let plan = config::prepare(provider, paths, before.as_ref())?;
            if !is_executable(&paths.bridge)? {
                return Err(Error::invalid(
                    &paths.bridge,
                    "packaged bridge is not executable",
                ));
            }
            return Ok(plan
                .content
                .map(|bytes| Change::new(&paths.config, before, bytes))
                .into_iter()
                .collect());
        }
        let Self::Letta(paths) = self else {
            unreachable!()
        };
        paths
            .assets()
            .into_iter()
            .try_fold(Vec::new(), |mut changes, (path, bytes)| {
                let before = Snapshot::read(path)?;
                if !before.as_ref().is_some_and(|file| file.bytes == bytes) {
                    changes.push(Change::new(path, before, bytes.to_vec()));
                }
                Ok(changes)
            })
    }

    fn hook(&self) -> Option<(Provider, &HookPaths)> {
        match self {
            Self::Antigravity(paths) => Some((Provider::Antigravity, paths)),
            Self::Cursor(paths) => Some((Provider::Cursor, paths)),
            Self::Codex(paths) => Some((Provider::Codex, paths)),
            Self::Letta(_) => None,
        }
    }

    fn primary(&self) -> &Path {
        match self {
            Self::Antigravity(paths) | Self::Cursor(paths) | Self::Codex(paths) => &paths.config,
            Self::Letta(paths) => &paths.mod_file,
        }
    }

    fn destinations(&self) -> Vec<&Path> {
        match self {
            Self::Letta(paths) => vec![&paths.mod_file, &paths.relay],
            _ => vec![self.primary()],
        }
    }

    fn validate_paths(&self) -> Result<(), Error> {
        let paths = match self.hook() {
            Some((_, paths)) => vec![&paths.config, &paths.legacy_script, &paths.bridge],
            None => {
                let Self::Letta(paths) = self else {
                    unreachable!()
                };
                vec![&paths.mod_file, &paths.relay]
            }
        };
        for (index, path) in paths.iter().enumerate() {
            if !path.is_absolute()
                || path.file_name().is_none()
                || path.components().any(|part| part == Component::ParentDir)
                || path.to_str().is_none()
            {
                return Err(Error::invalid(path, "expected an absolute UTF-8 file path"));
            }
            if paths[..index].contains(path) {
                return Err(Error::invalid(path, "integration paths must be distinct"));
            }
        }
        Ok(())
    }
}

fn is_file(path: &Path) -> Result<bool, Error> {
    Ok(metadata(path)?.is_some_and(|data| data.is_file()))
}

fn is_executable(path: &Path) -> Result<bool, Error> {
    Ok(metadata(path)?.is_some_and(|data| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            data.is_file() && data.permissions().mode() & 0o111 != 0
        }
        #[cfg(not(unix))]
        data.is_file()
    }))
}

fn metadata(path: &Path) -> Result<Option<fs::Metadata>, Error> {
    match fs::metadata(path) {
        Ok(data) => Ok(Some(data)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(Error::io("inspect", path, error)),
    }
}
