use serde_json::Value;
use std::{
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    net::{Ipv4Addr, SocketAddrV4},
    path::{Path, PathBuf},
};
use uuid::Uuid;

pub const HOST: Ipv4Addr = Ipv4Addr::LOCALHOST;
pub const DEFAULT_PORT: u16 = 47_621;
const CONFIG_FILE: &str = "agent-halo.config.json";
const LOG_FILE: &str = "agent-halo.events.ndjson";
const TOKEN_FILE: &str = "agent-halo.ingest-token";

#[derive(Clone, Debug)]
pub struct BridgeConfig {
    pub mod_dir: PathBuf,
    pub port: u16,
    pub log_file: PathBuf,
}

impl BridgeConfig {
    pub fn from_mod_dir(mod_dir: impl Into<PathBuf>) -> Self {
        let mod_dir = mod_dir.into();
        let parsed = read_bounded(&mod_dir.join(CONFIG_FILE), 64 * 1024)
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .unwrap_or_default();
        Self {
            port: parsed["port"]
                .as_u64()
                .and_then(|port| u16::try_from(port).ok())
                .filter(|port| *port != 0)
                .unwrap_or(DEFAULT_PORT),
            log_file: parsed["logFile"]
                .as_str()
                .map_or_else(|| mod_dir.join(LOG_FILE), PathBuf::from),
            mod_dir,
        }
    }

    pub fn from_home() -> io::Result<Self> {
        #[allow(deprecated)]
        let home = std::env::home_dir()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "home directory unavailable"))?;
        Ok(Self::from_mod_dir(home.join(".letta/mods")))
    }

    pub fn address(&self) -> SocketAddrV4 {
        SocketAddrV4::new(HOST, self.port)
    }

    pub(crate) fn token(&self) -> Option<String> {
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let file = options.open(self.mod_dir.join(TOKEN_FILE)).ok()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let metadata = file.metadata().ok()?;
            // Only a current-user private file may authorize PID metadata.
            if metadata.mode() & 0o077 != 0 || metadata.uid() != unsafe { libc::geteuid() } {
                return None;
            }
        }
        let bytes = read_bounded_file(file, 1_024)?;
        let token = std::str::from_utf8(&bytes).ok()?.trim();
        (token.len() == 64 && token.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .then(|| token.to_owned())
    }

    pub(crate) fn create_token(&self) -> io::Result<Option<String>> {
        let path = self.mod_dir.join(TOKEN_FILE);
        // Leave an existing (even malformed) token alone. Invalid tokens disable
        // runtime authentication while legacy producers can still send events.
        match fs::symlink_metadata(&path) {
            Ok(_) => return Ok(self.token()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        fs::create_dir_all(&self.mod_dir)?;
        let mut bytes = [0_u8; 32];
        getrandom::fill(&mut bytes).map_err(io::Error::other)?;
        use std::fmt::Write as _;
        let mut token = String::with_capacity(64);
        for byte in bytes {
            write!(token, "{byte:02x}").expect("writing hex to String");
        }

        // Publish a complete file atomically without overwriting another owner.
        let temporary = self
            .mod_dir
            .join(format!(".agent-halo-token-{}", Uuid::new_v4()));
        let mut file = private_options()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        let published = writeln!(file, "{token}").and_then(|()| fs::hard_link(&temporary, &path));
        let _ = fs::remove_file(temporary);
        match published {
            Ok(()) => Ok(Some(token)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(self.token()),
            Err(error) => Err(error),
        }
    }
}

pub(crate) fn private_options() -> OpenOptions {
    let mut opts = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts
}

fn read_bounded(path: &Path, limit: u64) -> Option<Vec<u8>> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    read_bounded_file(options.open(path).ok()?, limit)
}

fn read_bounded_file(file: fs::File, limit: u64) -> Option<Vec<u8>> {
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= limit).then_some(bytes)
}
