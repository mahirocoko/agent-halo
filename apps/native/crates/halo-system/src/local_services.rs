use std::{
    collections::{HashMap, HashSet},
    sync::Mutex,
};

use serde::{Deserialize, Serialize};

const DEFAULT_BRIDGE_PORT: u16 = 47_621;
const MAX_LOCAL_SERVICES: usize = 64;
const MAX_LOCAL_SERVICE_OWNER_TARGETS: usize = 512;
const FRONTEND_REGISTRY_SCHEMA_VERSION: u8 = 1;
const MAX_FRONTEND_REGISTRY_BYTES: u64 = 32 * 1024;
const MAX_FRONTEND_REGISTRY_ENTRIES: usize = 32;
const MAX_FRONTEND_REGISTRY_HORIZON_MS: u64 = 15 * 60 * 1_000;
const PROCESS_START_TOLERANCE_MS: u64 = 2_000;
const LOCAL_SERVICE_CONTROL_TTL_MS: u64 = 20_000;
const LOCAL_SERVICE_FORCE_TTL_MS: u64 = 15_000;

#[derive(Debug, Clone, Hash, PartialEq, Eq)]
struct LocalServiceControlKey {
    process_id: i32,
    process_start_time_ms: u64,
    bind_address: String,
    port: u16,
}

#[derive(Default)]
struct ProtectedHosts {
    confirmed: HashSet<(i32, u64)>,
    current_targets: Vec<(i32, u64)>,
}

pub struct LocalServicesControlState {
    bridge_port: u16,
    allowed: Mutex<HashMap<LocalServiceControlKey, u64>>,
    force_allowed: Mutex<HashMap<LocalServiceControlKey, u64>>,
    protected_hosts: Mutex<ProtectedHosts>,
}

impl Default for LocalServicesControlState {
    fn default() -> Self {
        Self::with_bridge_port(DEFAULT_BRIDGE_PORT)
    }
}

impl LocalServicesControlState {
    /// Protects the configured native bridge port as well as the legacy default.
    pub fn with_bridge_port(bridge_port: u16) -> Self {
        Self {
            bridge_port,
            allowed: Mutex::default(),
            force_allowed: Mutex::default(),
            protected_hosts: Mutex::default(),
        }
    }

    #[cfg(target_os = "macos")]
    fn is_bridge_port(&self, port: u16) -> bool {
        port == DEFAULT_BRIDGE_PORT || port == self.bridge_port
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum LocalServiceKind {
    Http,
    Tcp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum LocalServicesStatus {
    Ok,
    Error,
    Unsupported,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalService {
    pub process_id: i32,
    pub process_start_time_ms: Option<u64>,
    pub process_name: String,
    pub parent_process_id: Option<i32>,
    pub parent_process_name: Option<String>,
    pub executable_path: Option<String>,
    pub user_id: Option<u32>,
    pub physical_footprint_bytes: Option<u64>,
    pub resident_size_bytes: Option<u64>,
    pub bind_address: String,
    pub port: u16,
    pub kind: LocalServiceKind,
    pub web_frontend: bool,
    pub http_title: Option<String>,
    pub url: Option<String>,
    pub cwd: Option<String>,
    pub owner: Option<LocalServiceOwner>,
    pub control_available: bool,
    pub control_unavailable_reason: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LocalServiceControlRequest {
    pub process_id: i32,
    pub process_start_time_ms: u64,
    pub bind_address: String,
    pub port: u16,
    pub mode: LocalServiceControlMode,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LocalServiceControlMode {
    Stop,
    ForceKill,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum LocalServiceControlStatus {
    Stopped,
    Killed,
    AlreadyStopped,
    ListenerStopped,
    StillRunning,
    IdentityChanged,
    NotAllowed,
    PermissionDenied,
    RevalidationUnavailable,
    Failed,
    Unsupported,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum LocalServiceSignal {
    Sigterm,
    Sigkill,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalServiceControlResult {
    pub process_id: i32,
    pub bind_address: String,
    pub port: u16,
    pub status: LocalServiceControlStatus,
    pub signal: Option<LocalServiceSignal>,
    pub still_listening: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LocalServiceOwnerTarget {
    pub source_kind: Option<String>,
    pub related_conversation_count: Option<usize>,
    pub conversation_id: String,
    pub process_id: i32,
    pub expected_start_time_ms: u64,
    pub project: String,
    pub herdr_pane_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LocalServiceOwner {
    pub source_kind: Option<String>,
    pub related_conversation_count: usize,
    pub conversation_id: Option<String>,
    pub project: String,
    pub herdr_pane_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalServicesSnapshot {
    pub sampled_at_ms: u64,
    pub status: LocalServicesStatus,
    pub error: Option<String>,
    pub services: Vec<LocalService>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalServiceHttpEvidence {
    pub process_id: i32,
    pub bind_address: String,
    pub port: u16,
    pub kind: LocalServiceKind,
    pub web_frontend: bool,
    pub http_title: Option<String>,
    pub url: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalServiceHttpSnapshot {
    pub sampled_at_ms: u64,
    pub status: LocalServicesStatus,
    pub error: Option<String>,
    pub evidence: Vec<LocalServiceHttpEvidence>,
}

fn unix_time_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(not(target_os = "macos"))]
fn unsupported_snapshot() -> LocalServicesSnapshot {
    LocalServicesSnapshot {
        sampled_at_ms: unix_time_ms(),
        status: LocalServicesStatus::Unsupported,
        error: Some("Local service discovery currently supports macOS only".to_string()),
        services: Vec::new(),
    }
}

#[cfg(not(target_os = "macos"))]
fn unsupported_http_snapshot() -> LocalServiceHttpSnapshot {
    LocalServiceHttpSnapshot {
        sampled_at_ms: unix_time_ms(),
        status: LocalServicesStatus::Unsupported,
        error: Some("Local service discovery currently supports macOS only".to_string()),
        evidence: Vec::new(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Listener {
    process_id: i32,
    process_name: String,
    bind_address: String,
    port: u16,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct FrontendRegistry {
    schema_version: u8,
    entries: Vec<FrontendRegistryEntry>,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct FrontendRegistryEntry {
    process_id: i32,
    process_started_at_ms: u64,
    bind_address: String,
    port: u16,
    expires_at_ms: u64,
}

fn parse_frontend_registry(
    contents: &[u8],
    now_ms: u64,
) -> Result<Vec<FrontendRegistryEntry>, String> {
    if contents.len() as u64 > MAX_FRONTEND_REGISTRY_BYTES {
        return Err("Local web frontend registry exceeds 32 KiB".to_string());
    }
    let registry: FrontendRegistry = serde_json::from_slice(contents)
        .map_err(|error| format!("Local web frontend registry is invalid: {error}"))?;
    if registry.schema_version != FRONTEND_REGISTRY_SCHEMA_VERSION {
        return Err("Local web frontend registry schema is unsupported".to_string());
    }
    if registry.entries.len() > MAX_FRONTEND_REGISTRY_ENTRIES {
        return Err("Local web frontend registry exceeds 32 entries".to_string());
    }
    let mut seen = std::collections::HashSet::new();
    let mut entries = Vec::with_capacity(registry.entries.len());
    for entry in registry.entries {
        if entry.process_id <= 1
            || entry.process_started_at_ms == 0
            || entry.port == 0
            || !matches!(
                entry.bind_address.as_str(),
                "127.0.0.1" | "::1" | "0.0.0.0" | "::"
            )
            || entry.expires_at_ms > now_ms.saturating_add(MAX_FRONTEND_REGISTRY_HORIZON_MS)
        {
            return Err("Local web frontend registry contains an unsafe entry".to_string());
        }
        if entry.expires_at_ms <= now_ms {
            continue;
        }
        if !seen.insert((
            entry.process_id,
            entry.process_started_at_ms,
            entry.bind_address.clone(),
            entry.port,
        )) {
            return Err("Local web frontend registry contains duplicate entries".to_string());
        }
        entries.push(entry);
    }
    Ok(entries)
}

fn registry_entry_matches(
    entry: &FrontendRegistryEntry,
    listener: &Listener,
    actual_process_started_at_ms: Option<u64>,
    now_ms: u64,
) -> bool {
    entry.expires_at_ms > now_ms
        && entry.process_id == listener.process_id
        && entry.bind_address == listener.bind_address
        && entry.port == listener.port
        && actual_process_started_at_ms.is_some_and(|actual| {
            entry.process_started_at_ms.abs_diff(actual) <= PROCESS_START_TOLERANCE_MS
        })
}

fn parse_listener_name(value: &str) -> Option<(String, u16)> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }

    let (host, port) = if let Some(rest) = value.strip_prefix('[') {
        let (host, port) = rest.split_once("]:")?;
        (host.to_string(), port)
    } else {
        let (host, port) = value.rsplit_once(':')?;
        (host.to_string(), port)
    };
    let port = port.parse::<u16>().ok()?;
    let bind_address = match host.as_str() {
        "*" => "0.0.0.0".to_string(),
        "::" => "::".to_string(),
        _ => host,
    };
    Some((bind_address, port))
}

fn parse_lsof_listeners(output: &str) -> Vec<Listener> {
    let mut process_id: Option<i32> = None;
    let mut process_name = String::new();
    let mut listeners = Vec::new();
    let mut seen = std::collections::HashSet::new();

    for line in output.lines() {
        let (Some(field), Some(value)) = (line.get(0..1), line.get(1..)) else {
            continue;
        };
        match field {
            "p" => {
                process_id = value.parse::<i32>().ok();
                process_name.clear();
            }
            "c" => {
                process_name = value.trim().chars().take(120).collect();
            }
            "n" => {
                let Some(process_id) = process_id else {
                    continue;
                };
                let Some((bind_address, port)) = parse_listener_name(value) else {
                    continue;
                };
                let key = (process_id, bind_address.clone(), port);
                if seen.insert(key) {
                    listeners.push(Listener {
                        process_id,
                        process_name: if process_name.is_empty() {
                            "Unknown process".to_string()
                        } else {
                            process_name.clone()
                        },
                        bind_address,
                        port,
                    });
                }
            }
            _ => {}
        }
    }

    listeners.sort_by(|left, right| {
        left.port
            .cmp(&right.port)
            .then_with(|| left.process_name.cmp(&right.process_name))
            .then_with(|| left.process_id.cmp(&right.process_id))
    });
    listeners.truncate(MAX_LOCAL_SERVICES);
    listeners
}

#[cfg(target_os = "macos")]
mod macos {
    use super::{
        parse_frontend_registry, parse_lsof_listeners, registry_entry_matches, unix_time_ms,
        FrontendRegistryEntry, Listener, LocalService, LocalServiceControlKey,
        LocalServiceControlMode, LocalServiceControlRequest, LocalServiceControlResult,
        LocalServiceControlStatus, LocalServiceHttpEvidence, LocalServiceHttpSnapshot,
        LocalServiceKind, LocalServiceOwner, LocalServiceOwnerTarget, LocalServiceSignal,
        LocalServicesControlState, LocalServicesSnapshot, LocalServicesStatus,
        LOCAL_SERVICE_CONTROL_TTL_MS, LOCAL_SERVICE_FORCE_TTL_MS, MAX_FRONTEND_REGISTRY_BYTES,
        MAX_LOCAL_SERVICE_OWNER_TARGETS,
    };
    use std::{
        fs::OpenOptions,
        io::{Read, Write},
        mem::{size_of, size_of_val},
        net::{IpAddr, SocketAddr, TcpStream},
        os::{
            raw::c_void,
            unix::fs::{MetadataExt, OpenOptionsExt},
        },
        path::{Path, PathBuf},
        process::{Command, Stdio},
        sync::{
            atomic::{AtomicBool, AtomicUsize, Ordering},
            mpsc, Arc,
        },
        thread,
        time::{Duration, Instant},
    };

    const DISCOVERY_BUDGET: Duration = Duration::from_millis(1_500);
    const HTTP_PROBE_CONCURRENCY: usize = 8;
    const HTTP_PROBE_TIMEOUT: Duration = Duration::from_millis(120);
    const MAX_HTTP_PROBE_BYTES: usize = 8 * 1024;
    const MAX_LSOF_OUTPUT_BYTES: u64 = 256 * 1024;
    const FRONTEND_REGISTRY_RELATIVE_PATH: &str = ".config/agent-halo/local-web-frontends.v1.json";
    const CONTROL_REVALIDATION_BUDGET: Duration = Duration::from_millis(900);
    const STOP_GRACE_PERIOD: Duration = Duration::from_millis(1_200);
    const FORCE_KILL_GRACE_PERIOD: Duration = Duration::from_millis(800);

    #[derive(Debug, Clone, Default, PartialEq, Eq)]
    struct HttpEvidence {
        http: bool,
        web_frontend: bool,
        title: Option<String>,
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct ProcessIdentity {
        pid: i32,
        ppid: i32,
        start_time_ms: u64,
        name: String,
        effective_user_id: u32,
        real_user_id: u32,
        saved_user_id: u32,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum ControlTargetState {
        Ready,
        Stopped,
        ListenerStopped,
        IdentityChanged,
        NotAllowed,
        RevalidationUnavailable,
    }

    fn bounded_c_chars(ptr: *const libc::c_char, length: usize) -> String {
        let bytes = unsafe { std::slice::from_raw_parts(ptr.cast::<u8>(), length) };
        let end = bytes
            .iter()
            .position(|byte| *byte == 0)
            .unwrap_or(bytes.len());
        String::from_utf8_lossy(&bytes[..end]).into_owned()
    }

    fn frontend_registry_path() -> Option<PathBuf> {
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_dir())
            .map(|home| home.join(FRONTEND_REGISTRY_RELATIVE_PATH))
    }

    fn read_frontend_registry(now_ms: u64) -> Result<Vec<FrontendRegistryEntry>, String> {
        let Some(path) = frontend_registry_path() else {
            return Ok(Vec::new());
        };
        read_frontend_registry_path(&path, now_ms)
    }

    fn read_frontend_registry_path(
        path: &Path,
        now_ms: u64,
    ) -> Result<Vec<FrontendRegistryEntry>, String> {
        let mut options = OpenOptions::new();
        options
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        let file = match options.open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => {
                return Err(format!(
                    "Could not open local web frontend registry: {error}"
                ));
            }
        };
        let metadata = file
            .metadata()
            .map_err(|error| format!("Could not inspect local web frontend registry: {error}"))?;
        if !metadata.file_type().is_file()
            || metadata.uid() != unsafe { libc::geteuid() }
            || metadata.mode() & 0o077 != 0
        {
            return Err(
                "Local web frontend registry must be a current-user regular file with mode 0600"
                    .to_string(),
            );
        }
        if metadata.len() > MAX_FRONTEND_REGISTRY_BYTES {
            return Err("Local web frontend registry exceeds 32 KiB".to_string());
        }
        let mut contents = Vec::with_capacity(metadata.len() as usize);
        file.take(MAX_FRONTEND_REGISTRY_BYTES + 1)
            .read_to_end(&mut contents)
            .map_err(|error| format!("Could not read local web frontend registry: {error}"))?;
        parse_frontend_registry(&contents, now_ms)
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum ProcessLookupError {
        Exited,
        Unavailable,
    }

    fn read_process_identity(pid: i32) -> Result<ProcessIdentity, ProcessLookupError> {
        if pid <= 0 {
            return Err(ProcessLookupError::Unavailable);
        }
        let mut info = unsafe { std::mem::zeroed::<libc::proc_bsdinfo>() };
        let read = unsafe {
            // libproc returns zero on error. Reject stale errno from an earlier call.
            *libc::__error() = 0;
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDTBSDINFO,
                0,
                (&mut info as *mut libc::proc_bsdinfo).cast::<c_void>(),
                size_of::<libc::proc_bsdinfo>() as i32,
            )
        };
        decode_process_identity(
            pid,
            read,
            std::io::Error::last_os_error().raw_os_error(),
            &info,
        )
    }

    fn decode_process_identity(
        pid: i32,
        read: i32,
        errno: Option<i32>,
        info: &libc::proc_bsdinfo,
    ) -> Result<ProcessIdentity, ProcessLookupError> {
        if read == 0 && errno == Some(libc::ESRCH) {
            return Err(ProcessLookupError::Exited);
        }
        if read != size_of::<libc::proc_bsdinfo>() as i32 || info.pbi_pid != pid as u32 {
            return Err(ProcessLookupError::Unavailable);
        }
        let start_time_ms = info
            .pbi_start_tvsec
            .saturating_mul(1_000)
            .saturating_add(info.pbi_start_tvusec / 1_000);
        if start_time_ms == 0 {
            return Err(ProcessLookupError::Unavailable);
        }
        Ok(ProcessIdentity {
            pid,
            ppid: info.pbi_ppid as i32,
            start_time_ms,
            name: bounded_c_chars(info.pbi_name.as_ptr(), info.pbi_name.len()),
            effective_user_id: info.pbi_uid,
            real_user_id: info.pbi_ruid,
            saved_user_id: info.pbi_svuid,
        })
    }

    fn basic_process(pid: i32) -> Option<ProcessIdentity> {
        read_process_identity(pid).ok()
    }

    fn process_executable_path(pid: i32) -> Option<String> {
        let mut bytes = vec![0_u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
        let read = unsafe {
            libc::proc_pidpath(pid, bytes.as_mut_ptr().cast::<c_void>(), bytes.len() as u32)
        };
        if read <= 0 {
            return None;
        }
        bytes.truncate(read as usize);
        let path = String::from_utf8_lossy(&bytes)
            .trim_end_matches('\0')
            .to_string();
        (!path.is_empty()).then_some(path)
    }

    fn process_memory(pid: i32) -> (Option<u64>, Option<u64>) {
        let mut info = unsafe { std::mem::zeroed::<libc::rusage_info_v4>() };
        let result = unsafe {
            libc::proc_pid_rusage(
                pid,
                libc::RUSAGE_INFO_V4,
                (&mut info as *mut libc::rusage_info_v4).cast::<libc::rusage_info_t>(),
            )
        };
        if result == 0 {
            (Some(info.ri_phys_footprint), Some(info.ri_resident_size))
        } else {
            (None, None)
        }
    }

    fn process_cwd(pid: i32) -> Option<String> {
        let mut info = unsafe { std::mem::zeroed::<libc::proc_vnodepathinfo>() };
        let expected_size = size_of::<libc::proc_vnodepathinfo>() as i32;
        let read = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDVNODEPATHINFO,
                0,
                (&mut info as *mut libc::proc_vnodepathinfo).cast::<c_void>(),
                expected_size,
            )
        };
        if read != expected_size {
            return None;
        }
        let bytes = unsafe {
            std::slice::from_raw_parts(
                info.pvi_cdir.vip_path.as_ptr().cast::<u8>(),
                size_of_val(&info.pvi_cdir.vip_path),
            )
        };
        let end = bytes
            .iter()
            .position(|byte| *byte == 0)
            .unwrap_or(bytes.len());
        let path = String::from_utf8_lossy(&bytes[..end]).into_owned();
        (!path.is_empty()).then_some(path)
    }

    fn process_ancestry(pid: i32) -> Vec<ProcessIdentity> {
        let mut ancestry = Vec::new();
        let mut current = pid;
        let mut seen = std::collections::HashSet::new();
        while current > 1 && ancestry.len() < 32 && seen.insert(current) {
            let Some(process) = basic_process(current) else {
                break;
            };
            current = process.ppid;
            ancestry.push(process);
        }
        ancestry
    }

    fn safe_label(value: &str, maximum: usize) -> Option<String> {
        let value = value.trim();
        if value.is_empty() || value.chars().any(char::is_control) {
            return None;
        }
        Some(value.chars().take(maximum).collect())
    }

    fn safe_herdr_pane_id(value: &str) -> Option<String> {
        let pane_id = safe_label(value, 80)?;
        let (workspace, pane) = pane_id.split_once(":p")?;
        (workspace.starts_with('w')
            && workspace.len() >= 2
            && workspace[1..]
                .chars()
                .all(|character| character.is_ascii_alphanumeric())
            && !pane.is_empty()
            && pane
                .chars()
                .all(|character| character.is_ascii_alphanumeric()))
        .then_some(pane_id)
    }

    fn match_service_owner(
        ancestry: &[ProcessIdentity],
        targets: &[LocalServiceOwnerTarget],
    ) -> Option<LocalServiceOwner> {
        ancestry.iter().find_map(|process| {
            let matches: Vec<_> = targets
                .iter()
                .filter(|target| {
                    target.process_id == process.pid
                        && target
                            .expected_start_time_ms
                            .abs_diff(process.start_time_ms)
                            <= super::PROCESS_START_TOLERANCE_MS
                })
                .collect();
            let target = *matches.first()?;
            let related_conversation_count = matches.iter().fold(0usize, |count, target| {
                count.saturating_add(target.related_conversation_count.unwrap_or(1).max(1))
            });
            let source_kind = target
                .source_kind
                .as_deref()
                .filter(|kind| {
                    matches!(
                        *kind,
                        "lettaHost" | "agyHost" | "cursorHost" | "codexHost" | "piHost"
                    ) && matches
                        .iter()
                        .all(|other| other.source_kind.as_deref() == Some(*kind))
                })
                .map(str::to_string);
            if related_conversation_count > 1 {
                return Some(LocalServiceOwner {
                    source_kind,
                    related_conversation_count,
                    conversation_id: None,
                    project: "Shared host".to_string(),
                    herdr_pane_id: None,
                });
            }
            let herdr_pane_id = match target.herdr_pane_id.as_deref() {
                Some(pane_id) => Some(safe_herdr_pane_id(pane_id)?),
                None => None,
            };
            Some(LocalServiceOwner {
                source_kind,
                related_conversation_count,
                conversation_id: Some(safe_label(&target.conversation_id, 160)?),
                project: safe_label(&target.project, 120)?,
                herdr_pane_id,
            })
        })
    }

    fn is_registered_frontend(
        listener: &Listener,
        entries: &[FrontendRegistryEntry],
        now_ms: u64,
    ) -> bool {
        if entries.is_empty() {
            return false;
        }
        let process_started_at_ms =
            basic_process(listener.process_id).map(|process| process.start_time_ms);
        entries
            .iter()
            .any(|entry| registry_entry_matches(entry, listener, process_started_at_ms, now_ms))
    }

    fn remaining(deadline: Instant, maximum: Duration) -> Option<Duration> {
        let duration = deadline.checked_duration_since(Instant::now())?;
        if duration.is_zero() {
            None
        } else {
            Some(duration.min(maximum))
        }
    }

    fn run_bounded_output(mut command: Command, deadline: Instant) -> Result<Vec<u8>, String> {
        let mut child = command
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| format!("Could not inspect local service command: {error}"))?;
        let Some(stdout) = child.stdout.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return Err("Could not read local service command output".to_string());
        };
        let output_too_large = Arc::new(AtomicBool::new(false));
        let output_too_large_reader = Arc::clone(&output_too_large);
        let reader = thread::spawn(move || {
            let mut limited = stdout.take(MAX_LSOF_OUTPUT_BYTES + 1);
            let mut output = Vec::new();
            let result = limited.read_to_end(&mut output);
            if output.len() as u64 > MAX_LSOF_OUTPUT_BYTES {
                output_too_large_reader.store(true, Ordering::Release);
            }
            (output, result)
        });

        let mut timed_out = false;
        let mut child_error = None;
        loop {
            if output_too_large.load(Ordering::Acquire) {
                child_error =
                    Some("Local TCP listener output exceeded the safety limit".to_string());
                break;
            }
            match child.try_wait() {
                Ok(Some(status)) => {
                    if !status.success() {
                        child_error = Some(format!(
                            "lsof exited unsuccessfully ({})",
                            status
                                .code()
                                .map(|code| code.to_string())
                                .unwrap_or_else(|| "signal".to_string())
                        ));
                    }
                    break;
                }
                Ok(None) => {
                    if remaining(deadline, Duration::from_millis(20)).is_none() {
                        timed_out = true;
                        child_error = Some("Local service discovery timed out".to_string());
                        break;
                    }
                    thread::sleep(Duration::from_millis(5));
                }
                Err(error) => {
                    child_error = Some(format!("Could not inspect local service command: {error}"));
                    break;
                }
            }
        }

        if timed_out || child_error.is_some() {
            let _ = child.kill();
        }
        let _ = child.wait();
        let (output, read_result) = reader
            .join()
            .map_err(|_| "Could not read local service command output".to_string())?;
        read_result
            .map_err(|error| format!("Could not read local service command output: {error}"))?;
        if let Some(error) = child_error {
            return Err(error);
        }
        if output.len() as u64 > MAX_LSOF_OUTPUT_BYTES {
            return Err("Local TCP listener output exceeded the safety limit".to_string());
        }
        Ok(output)
    }

    fn run_lsof(deadline: Instant) -> Result<Vec<u8>, String> {
        let mut command = Command::new("/usr/sbin/lsof");
        command.args(["-nP", "-iTCP", "-sTCP:LISTEN", "-FpcLn"]);
        run_bounded_output(command, deadline)
    }

    fn run_lsof_for_process(pid: i32, deadline: Instant) -> Result<Vec<u8>, String> {
        let pid = pid.to_string();
        let mut command = Command::new("/usr/sbin/lsof");
        command.args(["-nP", "-iTCP", "-sTCP:LISTEN", "-a", "-p", &pid, "-FpcLn"]);
        match run_bounded_output(command, deadline) {
            Err(error) if error == "lsof exited unsuccessfully (1)" => Ok(Vec::new()),
            result => result,
        }
    }

    fn request_key(request: &LocalServiceControlRequest) -> LocalServiceControlKey {
        LocalServiceControlKey {
            process_id: request.process_id,
            process_start_time_ms: request.process_start_time_ms,
            bind_address: request.bind_address.clone(),
            port: request.port,
        }
    }

    fn process_owned_by_current_user(process: &ProcessIdentity) -> bool {
        let real_user_id = unsafe { libc::getuid() };
        let effective_user_id = unsafe { libc::geteuid() };
        real_user_id != 0
            && real_user_id == effective_user_id
            && process.effective_user_id == effective_user_id
            && process.real_user_id == real_user_id
            && process.saved_user_id == real_user_id
    }

    fn process_is_agent_halo_ancestor(process: &ProcessIdentity) -> bool {
        process_ancestry(std::process::id() as i32)
            .iter()
            .any(|ancestor| {
                ancestor.pid == process.pid && ancestor.start_time_ms == process.start_time_ms
            })
    }

    fn matches_owner_target(process: &ProcessIdentity, target: (i32, u64)) -> bool {
        let (pid, expected_start_time_ms) = target;
        process.pid == pid
            && process.start_time_ms.abs_diff(expected_start_time_ms)
                <= super::PROCESS_START_TOLERANCE_MS
    }

    fn refresh_protected_host_identities(
        owner_targets: &[LocalServiceOwnerTarget],
        state: &LocalServicesControlState,
        read_identity: impl Fn(i32) -> Result<ProcessIdentity, ProcessLookupError>,
    ) {
        let mut protected = state
            .protected_hosts
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        protected
            .confirmed
            .retain(|&(pid, start_time_ms)| match read_identity(pid) {
                Ok(process) => process.start_time_ms == start_time_ms,
                Err(ProcessLookupError::Exited) => false,
                Err(ProcessLookupError::Unavailable) => true,
            });
        let current_targets: Vec<_> = owner_targets
            .iter()
            .map(|target| (target.process_id, target.expected_start_time_ms))
            .collect();
        for &target in &current_targets {
            if let Ok(process) = read_identity(target.0) {
                if matches_owner_target(&process, target) {
                    protected
                        .confirmed
                        .insert((process.pid, process.start_time_ms));
                }
            }
        }
        protected.current_targets = current_targets;
    }

    fn observe_protected_host(
        process: &ProcessIdentity,
        owner_targets: &[LocalServiceOwnerTarget],
        state: &LocalServicesControlState,
    ) -> bool {
        let key = (process.pid, process.start_time_ms);
        let mut protected = state
            .protected_hosts
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if protected.confirmed.contains(&key) {
            return true;
        }
        // A later listener or action lookup may recover an identity missed by
        // the initial inventory. Retain the exact observed start time.
        let trusted = protected
            .current_targets
            .iter()
            .copied()
            .chain(
                owner_targets
                    .iter()
                    .map(|target| (target.process_id, target.expected_start_time_ms)),
            )
            .any(|target| matches_owner_target(process, target));
        if trusted {
            protected.confirmed.insert(key);
        }
        trusted
    }

    fn control_unavailable_reason(
        listener: &Listener,
        process: Option<&ProcessIdentity>,
        owner_targets: &[LocalServiceOwnerTarget],
        state: &LocalServicesControlState,
        is_ancestor: impl FnOnce(&ProcessIdentity) -> bool,
    ) -> Option<String> {
        let Some(process) = process else {
            return Some("Process identity is unavailable".to_string());
        };
        if process.pid <= 1 {
            return Some("System process is protected".to_string());
        }
        let protected_host = observe_protected_host(process, owner_targets, state);
        if state.is_bridge_port(listener.port) {
            return Some("Agent Halo bridge is protected".to_string());
        }
        if is_ancestor(process) {
            return Some("Agent Halo process is protected".to_string());
        }
        if protected_host {
            return Some("Agent host is protected".to_string());
        }
        if !process_owned_by_current_user(process) {
            return Some("Only current-user services can be stopped".to_string());
        }
        None
    }

    fn endpoint_is_listening(
        request: &LocalServiceControlRequest,
        deadline: Instant,
    ) -> Result<bool, String> {
        let output = run_lsof_for_process(request.process_id, deadline)?;
        Ok(parse_lsof_listeners(&String::from_utf8_lossy(&output))
            .iter()
            .any(|listener| {
                listener.process_id == request.process_id
                    && listener.bind_address == request.bind_address
                    && listener.port == request.port
            }))
    }

    fn revalidate_control_target(
        request: &LocalServiceControlRequest,
        state: &LocalServicesControlState,
        deadline: Instant,
    ) -> ControlTargetState {
        revalidate_control_target_with(
            request,
            state,
            read_process_identity,
            |request| endpoint_is_listening(request, deadline),
            |process| {
                process_is_agent_halo_ancestor(process) || !process_owned_by_current_user(process)
            },
        )
    }

    fn revalidate_control_target_with(
        request: &LocalServiceControlRequest,
        state: &LocalServicesControlState,
        read_identity: impl Fn(i32) -> Result<ProcessIdentity, ProcessLookupError>,
        check_endpoint: impl FnOnce(&LocalServiceControlRequest) -> Result<bool, String>,
        process_is_ineligible: impl FnOnce(&ProcessIdentity) -> bool,
    ) -> ControlTargetState {
        if request.process_id <= 1
            || request.process_start_time_ms == 0
            || request.port == 0
            || !(request.bind_address == "0.0.0.0"
                || request.bind_address == "::"
                || request.bind_address.parse::<IpAddr>().is_ok())
        {
            return ControlTargetState::NotAllowed;
        }
        let now_ms = unix_time_ms();
        let key = request_key(request);
        let allowed = state
            .allowed
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&key)
            .is_some_and(|expires_at_ms| *expires_at_ms >= now_ms);
        if !allowed {
            return ControlTargetState::NotAllowed;
        }
        let before = match read_identity(request.process_id) {
            Ok(process) => process,
            Err(ProcessLookupError::Exited) => return ControlTargetState::Stopped,
            Err(ProcessLookupError::Unavailable) => {
                return ControlTargetState::RevalidationUnavailable;
            }
        };
        let protected_before = observe_protected_host(&before, &[], state);
        if before.start_time_ms != request.process_start_time_ms {
            return ControlTargetState::IdentityChanged;
        }
        if before.pid <= 1
            || state.is_bridge_port(request.port)
            || protected_before
            || process_is_ineligible(&before)
        {
            return ControlTargetState::NotAllowed;
        }
        match check_endpoint(request) {
            Ok(false) => return ControlTargetState::ListenerStopped,
            Err(_) => return ControlTargetState::RevalidationUnavailable,
            Ok(true) => {}
        }
        let after = match read_identity(request.process_id) {
            Ok(process) => process,
            Err(ProcessLookupError::Exited) => return ControlTargetState::Stopped,
            Err(ProcessLookupError::Unavailable) => {
                return ControlTargetState::RevalidationUnavailable;
            }
        };
        let protected_after = observe_protected_host(&after, &[], state);
        if after.start_time_ms != request.process_start_time_ms {
            return ControlTargetState::IdentityChanged;
        }
        if after.effective_user_id != before.effective_user_id
            || after.real_user_id != before.real_user_id
            || after.saved_user_id != before.saved_user_id
        {
            return ControlTargetState::IdentityChanged;
        }
        if protected_after {
            return ControlTargetState::NotAllowed;
        }
        ControlTargetState::Ready
    }

    fn control_result(
        request: &LocalServiceControlRequest,
        status: LocalServiceControlStatus,
        signal: Option<LocalServiceSignal>,
        still_listening: bool,
        error: Option<&str>,
    ) -> LocalServiceControlResult {
        LocalServiceControlResult {
            process_id: request.process_id,
            bind_address: request.bind_address.clone(),
            port: request.port,
            status,
            signal,
            still_listening,
            error: error.map(str::to_string),
        }
    }

    fn wait_for_listener_exit(
        request: &LocalServiceControlRequest,
        state: &LocalServicesControlState,
        duration: Duration,
    ) -> ControlTargetState {
        let deadline = Instant::now() + duration;
        loop {
            if Instant::now() >= deadline {
                return ControlTargetState::Ready;
            }
            thread::sleep(Duration::from_millis(40));
            if Instant::now() >= deadline {
                return ControlTargetState::Ready;
            }
            let probe_deadline = (Instant::now() + Duration::from_millis(350)).min(deadline);
            let state = revalidate_control_target(request, state, probe_deadline);
            if state != ControlTargetState::Ready {
                return state;
            }
        }
    }

    pub(super) fn control<G>(
        request: LocalServiceControlRequest,
        state: &LocalServicesControlState,
        acquire_dispatch_guard: impl FnOnce() -> Option<G>,
    ) -> LocalServiceControlResult {
        control_with(
            request,
            state,
            |request| {
                revalidate_control_target(
                    request,
                    state,
                    Instant::now() + CONTROL_REVALIDATION_BUDGET,
                )
            },
            acquire_dispatch_guard,
            |pid, signal| {
                if unsafe { libc::kill(pid, signal) } == 0 {
                    Ok(())
                } else {
                    Err(std::io::Error::last_os_error())
                }
            },
            |request, grace_period| wait_for_listener_exit(request, state, grace_period),
        )
    }

    fn control_with<G>(
        request: LocalServiceControlRequest,
        state: &LocalServicesControlState,
        revalidate: impl FnOnce(&LocalServiceControlRequest) -> ControlTargetState,
        acquire_dispatch_guard: impl FnOnce() -> Option<G>,
        send_signal: impl FnOnce(i32, libc::c_int) -> std::io::Result<()>,
        wait_for_exit: impl FnOnce(&LocalServiceControlRequest, Duration) -> ControlTargetState,
    ) -> LocalServiceControlResult {
        let key = request_key(&request);
        if matches!(request.mode, LocalServiceControlMode::Stop) {
            state
                .force_allowed
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .remove(&key);
        } else {
            let now_ms = unix_time_ms();
            let force_allowed = state
                .force_allowed
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .remove(&key)
                .is_some_and(|expires_at_ms| expires_at_ms >= now_ms);
            if !force_allowed {
                return control_result(
                    &request,
                    LocalServiceControlStatus::NotAllowed,
                    None,
                    true,
                    Some("Force kill requires a recent unsuccessful Stop attempt"),
                );
            }
        }
        match revalidate(&request) {
            ControlTargetState::Stopped => {
                return control_result(
                    &request,
                    LocalServiceControlStatus::AlreadyStopped,
                    None,
                    false,
                    None,
                );
            }
            ControlTargetState::ListenerStopped => {
                return control_result(
                    &request,
                    LocalServiceControlStatus::ListenerStopped,
                    None,
                    false,
                    None,
                );
            }
            ControlTargetState::IdentityChanged => {
                return control_result(
                    &request,
                    LocalServiceControlStatus::IdentityChanged,
                    None,
                    false,
                    Some("Process identity changed; refresh Services"),
                );
            }
            ControlTargetState::NotAllowed => {
                return control_result(
                    &request,
                    LocalServiceControlStatus::NotAllowed,
                    None,
                    true,
                    Some("This process is not available for service control"),
                );
            }
            ControlTargetState::RevalidationUnavailable => {
                return control_result(
                    &request,
                    LocalServiceControlStatus::RevalidationUnavailable,
                    None,
                    true,
                    Some("Could not safely revalidate the listener"),
                );
            }
            ControlTargetState::Ready => {}
        }

        let (signal, signal_name, grace_period) = match request.mode {
            LocalServiceControlMode::Stop => (
                libc::SIGTERM,
                LocalServiceSignal::Sigterm,
                STOP_GRACE_PERIOD,
            ),
            LocalServiceControlMode::ForceKill => (
                libc::SIGKILL,
                LocalServiceSignal::Sigkill,
                FORCE_KILL_GRACE_PERIOD,
            ),
        };
        let dispatched = {
            let Some(_guard) = acquire_dispatch_guard() else {
                return control_result(
                    &request,
                    LocalServiceControlStatus::RevalidationUnavailable,
                    None,
                    true,
                    Some("Service protection changed. Refresh Services and confirm again."),
                );
            };
            send_signal(request.process_id, signal)
        };
        if let Err(error) = dispatched {
            return control_result(
                &request,
                if error.kind() == std::io::ErrorKind::PermissionDenied {
                    LocalServiceControlStatus::PermissionDenied
                } else {
                    LocalServiceControlStatus::Failed
                },
                None,
                true,
                Some("Could not signal the process"),
            );
        }

        match wait_for_exit(&request, grace_period) {
            ControlTargetState::Ready => {
                if matches!(request.mode, LocalServiceControlMode::Stop) {
                    state
                        .force_allowed
                        .lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .insert(
                            key,
                            unix_time_ms().saturating_add(LOCAL_SERVICE_FORCE_TTL_MS),
                        );
                }
                control_result(
                    &request,
                    LocalServiceControlStatus::StillRunning,
                    Some(signal_name),
                    true,
                    None,
                )
            }
            ControlTargetState::Stopped => control_result(
                &request,
                if matches!(request.mode, LocalServiceControlMode::ForceKill) {
                    LocalServiceControlStatus::Killed
                } else {
                    LocalServiceControlStatus::Stopped
                },
                Some(signal_name),
                false,
                None,
            ),
            ControlTargetState::ListenerStopped => control_result(
                &request,
                LocalServiceControlStatus::ListenerStopped,
                Some(signal_name),
                false,
                Some("Listener stopped, but the process is still running"),
            ),
            ControlTargetState::IdentityChanged => control_result(
                &request,
                LocalServiceControlStatus::IdentityChanged,
                Some(signal_name),
                false,
                Some("Process identity changed after the signal"),
            ),
            ControlTargetState::NotAllowed | ControlTargetState::RevalidationUnavailable => {
                control_result(
                    &request,
                    LocalServiceControlStatus::RevalidationUnavailable,
                    Some(signal_name),
                    true,
                    Some("Could not safely confirm the listener state"),
                )
            }
        }
    }

    fn probe_address(listener: &Listener) -> Option<SocketAddr> {
        let address = match listener.bind_address.as_str() {
            "*" | "0.0.0.0" => IpAddr::from([127, 0, 0, 1]),
            "::" => IpAddr::from(std::net::Ipv6Addr::LOCALHOST),
            value => value.parse().ok()?,
        };
        Some(SocketAddr::new(address, listener.port))
    }

    fn request_http(
        listener: &Listener,
        method: &str,
        path: &str,
        deadline: Instant,
    ) -> Option<Vec<u8>> {
        let Some(address) = probe_address(listener) else {
            return None;
        };
        let Some(timeout) = remaining(deadline, HTTP_PROBE_TIMEOUT) else {
            return None;
        };
        let Ok(mut stream) = TcpStream::connect_timeout(&address, timeout) else {
            return None;
        };
        let timeout = remaining(deadline, HTTP_PROBE_TIMEOUT)?;
        let _ = stream.set_write_timeout(Some(timeout));
        let request =
            format!("{method} {path} HTTP/1.0\r\nHost: localhost\r\nConnection: close\r\n\r\n");
        if stream.write_all(request.as_bytes()).is_err() {
            return None;
        }
        let mut response = Vec::with_capacity(MAX_HTTP_PROBE_BYTES);
        let mut chunk = [0_u8; 1_024];
        while response.len() < MAX_HTTP_PROBE_BYTES {
            let Some(timeout) = remaining(deadline, HTTP_PROBE_TIMEOUT) else {
                break;
            };
            if stream.set_read_timeout(Some(timeout)).is_err() {
                return None;
            }
            let remaining_bytes = MAX_HTTP_PROBE_BYTES - response.len();
            let read_size = remaining_bytes.min(chunk.len());
            match stream.read(&mut chunk[..read_size]) {
                Ok(0) => break,
                Ok(read) => {
                    response.extend_from_slice(&chunk[..read]);
                    if method == "HEAD" && response.windows(4).any(|window| window == b"\r\n\r\n") {
                        break;
                    }
                }
                Err(error)
                    if !response.is_empty()
                        && matches!(
                            error.kind(),
                            std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                        ) =>
                {
                    break;
                }
                Err(_) => return None,
            }
        }
        (!response.is_empty()).then_some(response)
    }

    fn response_status(response: &[u8]) -> Option<u16> {
        let first_line = response.split(|byte| *byte == b'\n').next()?;
        let first_line = std::str::from_utf8(first_line).ok()?.trim_end_matches('\r');
        let mut parts = first_line.split_ascii_whitespace();
        parts.next()?.starts_with("HTTP/").then_some(())?;
        parts.next()?.parse().ok()
    }

    fn response_content_type(response: &[u8]) -> Option<String> {
        let text = String::from_utf8_lossy(response);
        let headers = text
            .split_once("\r\n\r\n")
            .map_or(text.as_ref(), |(head, _)| head);
        headers.lines().skip(1).find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-type")
                .then(|| value.trim().to_ascii_lowercase())
        })
    }

    fn is_html_content_type(response: &[u8]) -> bool {
        response_content_type(response)
            .and_then(|content_type| {
                content_type
                    .split(';')
                    .next()
                    .map(str::trim)
                    .map(str::to_string)
            })
            .as_deref()
            == Some("text/html")
    }

    fn response_body(response: &[u8]) -> &[u8] {
        response
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .map_or(&[], |index| &response[index + 4..])
    }

    fn response_html_title(response: &[u8]) -> Option<String> {
        if !matches!(response_status(response), Some(200..=299)) || !is_html_content_type(response)
        {
            return None;
        }
        let body = String::from_utf8_lossy(response_body(response));
        let lowercase = body.to_ascii_lowercase();
        let title_start = lowercase.find("<title")?;
        let content_start = title_start + lowercase[title_start..].find('>')? + 1;
        let content_end = content_start + lowercase[content_start..].find("</title>")?;
        let title = body[content_start..content_end]
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        safe_label(&title, 120)
    }

    fn is_successful_javascript_response(response: &[u8]) -> bool {
        matches!(response_status(response), Some(200..=299))
            && response_content_type(response).is_some_and(|content_type| {
                content_type.contains("javascript")
                    || content_type.contains("ecmascript")
                    || content_type.contains("typescript")
            })
    }

    fn body_contains(response: &[u8], marker: &[u8]) -> bool {
        response_body(response)
            .windows(marker.len())
            .any(|window| window == marker)
    }

    fn is_vite_dev_client_response(response: &[u8]) -> bool {
        is_successful_javascript_response(response)
            && body_contains(response, b"HMRContext")
            && body_contains(response, b"vite:invalidate")
    }

    fn is_next_dev_manifest_response(response: &[u8]) -> bool {
        is_successful_javascript_response(response)
            && body_contains(response, b"self.__BUILD_MANIFEST")
    }

    fn is_web_app_document_response(response: &[u8]) -> bool {
        if !matches!(response_status(response), Some(200..=299)) || !is_html_content_type(response)
        {
            return false;
        }
        let body = String::from_utf8_lossy(response_body(response)).to_ascii_lowercase();
        let is_document = body.contains("<!doctype html") || body.contains("<html");
        let has_script = body.contains("<script") && body.contains("src=");
        let has_module_script = body.contains("<script")
            && (body.contains("type=\"module\"") || body.contains("type='module'"));
        let has_stylesheet = body.contains("<link")
            && (body.contains("rel=\"stylesheet\"") || body.contains("rel='stylesheet'"));
        let has_framework_marker = body.contains("__next_data__")
            || body.contains("/_next/static/")
            || body.contains("__nuxt__")
            || body.contains("/_nuxt/");
        let has_root_mount = ["id=\"root\"", "id='root'", "id=\"app\"", "id='app'"]
            .iter()
            .any(|marker| body.contains(marker));
        let has_bundled_module_preload = body.split("<link").skip(1).any(|candidate| {
            candidate.split_once('>').is_some_and(|(tag, _)| {
                (tag.contains("rel=\"modulepreload\"") || tag.contains("rel='modulepreload'"))
                    && tag.contains("/assets/")
                    && tag.contains(".js")
            })
        });
        let has_bundled_hydration = has_stylesheet && has_bundled_module_preload;
        is_document
            && (has_framework_marker
                || (has_module_script && has_stylesheet)
                || (has_root_mount && has_script)
                || has_bundled_hydration)
    }

    fn has_dev_frontend_runtime(listener: &Listener, deadline: Instant) -> bool {
        if request_http(listener, "GET", "/@vite/client", deadline)
            .as_deref()
            .is_some_and(is_vite_dev_client_response)
        {
            return true;
        }

        request_http(
            listener,
            "GET",
            "/_next/static/development/_buildManifest.js",
            deadline,
        )
        .as_deref()
        .is_some_and(is_next_dev_manifest_response)
    }

    fn inspect_http(listener: &Listener, deadline: Instant) -> HttpEvidence {
        let Some(root) = request_http(listener, "GET", "/", deadline) else {
            return HttpEvidence::default();
        };
        if response_status(&root).is_none() {
            return HttpEvidence::default();
        }
        let web_frontend =
            is_web_app_document_response(&root) || has_dev_frontend_runtime(listener, deadline);
        HttpEvidence {
            http: true,
            web_frontend,
            title: response_html_title(&root),
        }
    }

    fn inspect_http_parallel(listeners: &[Listener], deadline: Instant) -> Vec<HttpEvidence> {
        let mut evidence = vec![HttpEvidence::default(); listeners.len()];
        if listeners.is_empty() {
            return evidence;
        }

        let next = &AtomicUsize::new(0);
        let (sender, receiver) = mpsc::channel();
        let workers = HTTP_PROBE_CONCURRENCY.min(listeners.len());
        thread::scope(|scope| {
            for _ in 0..workers {
                let sender = sender.clone();
                scope.spawn(move || loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    if index >= listeners.len() {
                        break;
                    }
                    let http = inspect_http(&listeners[index], deadline);
                    if sender.send((index, http)).is_err() {
                        break;
                    }
                });
            }
            drop(sender);
            while let Ok((index, http)) = receiver.recv() {
                evidence[index] = http;
            }
        });
        evidence
    }

    fn browser_url(listener: &Listener) -> String {
        let host = match listener.bind_address.as_str() {
            "*" | "0.0.0.0" => "127.0.0.1".to_string(),
            "::" => "[::1]".to_string(),
            value if value.contains(':') => format!("[{value}]"),
            value => value.to_string(),
        };
        format!("http://{host}:{}", listener.port)
    }

    fn discover_listeners(deadline: Instant) -> Result<Vec<Listener>, String> {
        let output = run_lsof(deadline)?;
        Ok(parse_lsof_listeners(&String::from_utf8_lossy(&output)))
    }

    fn http_evidence_for_listener(
        listener: &Listener,
        http: &HttpEvidence,
        registry_entries: &[FrontendRegistryEntry],
        sampled_at_ms: u64,
    ) -> LocalServiceHttpEvidence {
        LocalServiceHttpEvidence {
            process_id: listener.process_id,
            bind_address: listener.bind_address.clone(),
            port: listener.port,
            kind: if http.http {
                LocalServiceKind::Http
            } else {
                LocalServiceKind::Tcp
            },
            web_frontend: http.web_frontend
                || is_registered_frontend(listener, registry_entries, sampled_at_ms),
            http_title: http.title.clone(),
            url: http.http.then(|| browser_url(listener)),
        }
    }

    pub(super) fn sample(
        owner_targets: Vec<LocalServiceOwnerTarget>,
        state: &LocalServicesControlState,
    ) -> LocalServicesSnapshot {
        let sampled_at_ms = unix_time_ms();
        state
            .allowed
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clear();
        let owner_targets = owner_targets
            .into_iter()
            .take(MAX_LOCAL_SERVICE_OWNER_TARGETS)
            .filter(|target| target.process_id > 1 && target.expected_start_time_ms > 0)
            .collect::<Vec<_>>();
        refresh_protected_host_identities(&owner_targets, state, read_process_identity);
        let (registry_entries, registry_error) = match read_frontend_registry(sampled_at_ms) {
            Ok(entries) => (entries, None),
            Err(error) => (Vec::new(), Some(error)),
        };
        let listeners = match discover_listeners(Instant::now() + DISCOVERY_BUDGET) {
            Ok(listeners) => listeners,
            Err(error) => {
                return LocalServicesSnapshot {
                    sampled_at_ms,
                    status: LocalServicesStatus::Error,
                    error: Some(error),
                    services: Vec::new(),
                };
            }
        };
        let services = listeners
            .iter()
            .map(|listener| {
                let process = basic_process(listener.process_id);
                let parent = process
                    .as_ref()
                    .and_then(|identity| basic_process(identity.ppid));
                let (physical_footprint_bytes, resident_size_bytes) =
                    process_memory(listener.process_id);
                let ancestry = process_ancestry(listener.process_id);
                let control_unavailable_reason = control_unavailable_reason(
                    listener,
                    process.as_ref(),
                    &owner_targets,
                    state,
                    process_is_agent_halo_ancestor,
                );
                LocalService {
                    process_id: listener.process_id,
                    process_start_time_ms: process.as_ref().map(|identity| identity.start_time_ms),
                    process_name: listener.process_name.clone(),
                    parent_process_id: parent.as_ref().map(|identity| identity.pid),
                    parent_process_name: parent
                        .as_ref()
                        .map(|identity| identity.name.clone())
                        .filter(|name| !name.is_empty()),
                    executable_path: process_executable_path(listener.process_id),
                    user_id: process.as_ref().map(|identity| identity.effective_user_id),
                    physical_footprint_bytes,
                    resident_size_bytes,
                    bind_address: listener.bind_address.clone(),
                    port: listener.port,
                    kind: LocalServiceKind::Tcp,
                    web_frontend: is_registered_frontend(
                        listener,
                        &registry_entries,
                        sampled_at_ms,
                    ),
                    http_title: None,
                    url: None,
                    cwd: process_cwd(listener.process_id),
                    owner: match_service_owner(&ancestry, &owner_targets),
                    control_available: control_unavailable_reason.is_none(),
                    control_unavailable_reason,
                }
            })
            .collect::<Vec<_>>();

        let expires_at_ms = sampled_at_ms.saturating_add(LOCAL_SERVICE_CONTROL_TTL_MS);
        let mut allowed = state
            .allowed
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        allowed.clear();
        for service in &services {
            let Some(process_start_time_ms) = service.process_start_time_ms else {
                continue;
            };
            if service.control_available {
                allowed.insert(
                    LocalServiceControlKey {
                        process_id: service.process_id,
                        process_start_time_ms,
                        bind_address: service.bind_address.clone(),
                        port: service.port,
                    },
                    expires_at_ms,
                );
            }
        }
        let allowed_keys = allowed
            .keys()
            .cloned()
            .collect::<std::collections::HashSet<_>>();
        drop(allowed);
        state
            .force_allowed
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .retain(|key, force_expires_at_ms| {
                *force_expires_at_ms >= sampled_at_ms && allowed_keys.contains(key)
            });

        LocalServicesSnapshot {
            sampled_at_ms,
            status: LocalServicesStatus::Ok,
            error: registry_error,
            services,
        }
    }

    pub(super) fn sample_http() -> LocalServiceHttpSnapshot {
        let sampled_at_ms = unix_time_ms();
        let (registry_entries, registry_error) = match read_frontend_registry(sampled_at_ms) {
            Ok(entries) => (entries, None),
            Err(error) => (Vec::new(), Some(error)),
        };
        let deadline = Instant::now() + DISCOVERY_BUDGET;
        let listeners = match discover_listeners(deadline) {
            Ok(listeners) => listeners,
            Err(error) => {
                return LocalServiceHttpSnapshot {
                    sampled_at_ms,
                    status: LocalServicesStatus::Error,
                    error: Some(error),
                    evidence: Vec::new(),
                };
            }
        };
        let probed = inspect_http_parallel(&listeners, deadline);
        let evidence = listeners
            .iter()
            .zip(probed)
            .map(|(listener, http)| {
                http_evidence_for_listener(listener, &http, &registry_entries, sampled_at_ms)
            })
            .collect::<Vec<_>>();

        LocalServiceHttpSnapshot {
            sampled_at_ms,
            status: LocalServicesStatus::Ok,
            error: registry_error,
            evidence,
        }
    }

    #[cfg(test)]
    mod tests {
        use super::ControlTargetState;
        use super::{
            control_unavailable_reason, control_with, inspect_http, inspect_http_parallel,
            is_next_dev_manifest_response, is_vite_dev_client_response,
            is_web_app_document_response, match_service_owner, read_frontend_registry_path,
            request_http, response_html_title, response_status, HttpEvidence, ProcessIdentity,
        };
        use crate::local_services::{
            Listener, LocalServiceControlMode, LocalServiceControlRequest,
            LocalServiceControlStatus, LocalServiceOwnerTarget, LocalServiceSignal,
            LocalServicesControlState, DEFAULT_BRIDGE_PORT,
        };
        use std::{
            fs,
            io::{Read, Write},
            net::TcpListener,
            os::unix::fs::{symlink, PermissionsExt},
            thread,
            time::{Duration, Instant, SystemTime, UNIX_EPOCH},
        };

        #[derive(Clone, Copy)]
        enum FixtureKind {
            Vite,
            WebApp,
            GenericHtml,
            FakeJavascript,
        }

        fn listener_for_port(port: u16, process_name: &str) -> Listener {
            Listener {
                process_id: 123,
                process_name: process_name.to_string(),
                bind_address: "127.0.0.1".to_string(),
                port,
            }
        }

        fn fixture_listener(
            kind: FixtureKind,
            process_name: &str,
        ) -> (Listener, thread::JoinHandle<()>) {
            let server = TcpListener::bind("127.0.0.1:0").expect("bind fixture server");
            let port = server.local_addr().expect("fixture address").port();
            let expected_requests = match kind {
                FixtureKind::WebApp => 1,
                FixtureKind::Vite => 2,
                FixtureKind::GenericHtml | FixtureKind::FakeJavascript => 3,
            };
            let handle = thread::spawn(move || {
                for _ in 0..expected_requests {
                    let (mut stream, _) = server.accept().expect("accept fixture request");
                    let mut request = [0_u8; 1_024];
                    let read = stream.read(&mut request).expect("read fixture request");
                    let request = String::from_utf8_lossy(&request[..read]);
                    let response = match kind {
                        FixtureKind::WebApp if request.contains(" / ") => {
                            "HTTP/1.0 200 OK\r\nContent-Type: text/html\r\n\r\n<!doctype html><html><head><link rel=\"stylesheet\" href=\"/assets/app.css\"></head><body><script type=\"module\" src=\"/assets/app.js\"></script></body></html>"
                        }
                        FixtureKind::Vite if request.contains(" /@vite/client ") => {
                            "HTTP/1.0 200 OK\r\nContent-Type: text/javascript\r\n\r\nclass HMRContext {}\nconst event = 'vite:invalidate';"
                        }
                        FixtureKind::FakeJavascript if request.contains(" /@vite/client ") => {
                            "HTTP/1.0 200 OK\r\nContent-Type: text/javascript\r\n\r\nconsole.log('ordinary endpoint');"
                        }
                        _ => "HTTP/1.0 200 OK\r\nContent-Type: text/html\r\n\r\n<title>App</title>",
                    };
                    stream
                        .write_all(response.as_bytes())
                        .expect("write fixture response");
                }
            });
            (listener_for_port(port, process_name), handle)
        }

        #[test]
        fn requires_framework_specific_vite_body_signatures() {
            let vite = b"HTTP/1.1 200 OK\r\nContent-Type: text/javascript\r\n\r\nclass HMRContext {}\nconst event = 'vite:invalidate';";
            let arbitrary_javascript = b"HTTP/1.1 200 OK\r\nContent-Type: text/javascript\r\n\r\nconsole.log('ordinary endpoint');";
            let html_fallback =
                b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\n\r\nHMRContext vite:invalidate";
            assert!(is_vite_dev_client_response(vite));
            assert!(!is_vite_dev_client_response(arbitrary_javascript));
            assert!(!is_vite_dev_client_response(html_fallback));
        }

        #[test]
        fn requires_the_next_development_manifest_signature() {
            let next = b"HTTP/1.1 200 OK\r\nContent-Type: application/javascript\r\n\r\nself.__BUILD_MANIFEST = {};";
            let arbitrary_javascript = b"HTTP/1.1 200 OK\r\nContent-Type: application/javascript\r\n\r\nwindow.manifest = {};";
            assert!(is_next_dev_manifest_response(next));
            assert!(!is_next_dev_manifest_response(arbitrary_javascript));
        }

        #[test]
        fn requires_browser_app_anatomy_for_a_root_html_document() {
            let web_app = b"HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\n\r\n<!doctype html><html><head><link rel=\"stylesheet\" href=\"/assets/app.css\"></head><body><script type=\"module\" src=\"/assets/app.js\"></script></body></html>";
            let python_listing = b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\n\r\n<!doctype html><html><title>Directory listing for /</title><ul><li>dist/</li></ul></html>";
            let api_error = b"HTTP/1.1 403 Forbidden\r\nContent-Type: text/html\r\n\r\n<!doctype html><html><title>Forbidden</title></html>";
            let streamed_ssr_app = b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\n\r\n<!doctype html><html><head><title>Haabiz   UI</title><link rel=\"stylesheet\" href=\"/assets/app.css\"><link rel=\"modulepreload\" href=\"/assets/entry.js\"></head><body><main>SSR content before late hydration</main></body></html>";
            let generic_static_page = b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\n\r\n<!doctype html><html><head><title>Static docs</title><link rel=\"stylesheet\" href=\"/assets/site.css\"></head><body><main>Plain HTML mentioning docs.js</main></body></html>";
            let mixed_unrelated_markers = b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\n\r\n<!doctype html><html><head><title>Static docs</title><link rel=\"stylesheet\" href=\"/assets/site.css\"><link rel=\"modulepreload\" href=\"/vendor/runtime.css\"></head><body><main>Plain HTML mentioning app.js</main></body></html>";
            let misleading_content_type = b"HTTP/1.1 200 OK\r\nContent-Type: text/htmlish\r\n\r\n<!doctype html><html><head><title>Not HTML</title><script type=\"module\" src=\"/app.js\"></script><link rel=\"stylesheet\" href=\"/app.css\"></head></html>";
            assert!(is_web_app_document_response(web_app));
            assert!(is_web_app_document_response(streamed_ssr_app));
            assert!(!is_web_app_document_response(generic_static_page));
            assert!(!is_web_app_document_response(mixed_unrelated_markers));
            assert!(!is_web_app_document_response(misleading_content_type));
            assert!(!is_web_app_document_response(python_listing));
            assert!(!is_web_app_document_response(api_error));
            assert_eq!(
                response_html_title(streamed_ssr_app),
                Some("Haabiz UI".to_string())
            );
            assert_eq!(response_html_title(misleading_content_type), None);
            let oversized_title = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\n\r\n<html><title>{}</title></html>",
                "A".repeat(180)
            );
            assert_eq!(
                response_html_title(oversized_title.as_bytes())
                    .expect("bounded title")
                    .chars()
                    .count(),
                120
            );
            assert_eq!(
                response_html_title(
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\n\r\n<html><title>Unsafe\0title</title></html>"
                ),
                None
            );
        }

        #[test]
        fn recognizes_http_status_without_treating_arbitrary_bytes_as_http() {
            assert_eq!(
                response_status(b"HTTP/1.0 401 Unauthorized\r\n\r\n"),
                Some(401)
            );
            assert_eq!(response_status(b"not-http"), None);
        }

        #[test]
        fn classifies_listeners_in_parallel_without_reordering() {
            let (web_listener, web_handle) = fixture_listener(FixtureKind::WebApp, "node");
            let (plain_listener, plain_handle) =
                fixture_listener(FixtureKind::GenericHtml, "Python");
            let evidence = inspect_http_parallel(
                &[web_listener, plain_listener],
                Instant::now() + Duration::from_secs(2),
            );

            assert_eq!(evidence.len(), 2);
            assert_eq!(
                evidence[0],
                HttpEvidence {
                    http: true,
                    web_frontend: true,
                    title: None,
                }
            );
            assert_eq!(
                evidence[1],
                HttpEvidence {
                    http: true,
                    web_frontend: false,
                    title: Some("App".to_string()),
                }
            );
            web_handle.join().expect("join web fixture server");
            plain_handle.join().expect("join plain fixture server");
        }

        #[test]
        fn classifies_a_bun_vite_client_as_a_web_frontend() {
            let (listener, handle) = fixture_listener(FixtureKind::Vite, "bun");
            assert_eq!(
                inspect_http(&listener, Instant::now() + Duration::from_secs(1)),
                HttpEvidence {
                    http: true,
                    web_frontend: true,
                    title: Some("App".to_string()),
                }
            );
            handle.join().expect("join fixture server");
        }

        #[test]
        fn classifies_a_bun_preview_document_as_a_web_frontend() {
            let (listener, handle) = fixture_listener(FixtureKind::WebApp, "bun");
            assert_eq!(
                inspect_http(&listener, Instant::now() + Duration::from_secs(1)),
                HttpEvidence {
                    http: true,
                    web_frontend: true,
                    title: None,
                }
            );
            handle.join().expect("join fixture server");
        }

        #[test]
        fn keeps_a_python_html_fallback_out_of_web_frontends() {
            let (listener, handle) = fixture_listener(FixtureKind::GenericHtml, "Python");
            assert_eq!(
                inspect_http(&listener, Instant::now() + Duration::from_secs(1)),
                HttpEvidence {
                    http: true,
                    web_frontend: false,
                    title: Some("App".to_string()),
                }
            );
            handle.join().expect("join fixture server");
        }

        #[test]
        fn keeps_an_arbitrary_javascript_endpoint_out_of_web_frontends() {
            let (listener, handle) = fixture_listener(FixtureKind::FakeJavascript, "node");
            assert_eq!(
                inspect_http(&listener, Instant::now() + Duration::from_secs(1)),
                HttpEvidence {
                    http: true,
                    web_frontend: false,
                    title: Some("App".to_string()),
                }
            );
            handle.join().expect("join fixture server");
        }

        #[test]
        fn reads_only_private_regular_frontend_registry_files_without_following_symlinks() {
            let unique = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("system time")
                .as_nanos();
            let directory = std::env::temp_dir().join(format!(
                "agent-halo-frontend-registry-{}-{unique}",
                std::process::id()
            ));
            fs::create_dir_all(&directory).expect("create registry fixture directory");
            let path = directory.join("registry.json");
            let link = directory.join("registry-link.json");
            let now_ms = 1_000_000;
            fs::write(
                &path,
                br#"{"schemaVersion":1,"entries":[{"processId":42,"processStartedAtMs":900000,"bindAddress":"127.0.0.1","port":4173,"expiresAtMs":1060000}]}"#,
            )
            .expect("write registry fixture");
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600))
                .expect("make registry private");
            assert_eq!(
                read_frontend_registry_path(&path, now_ms)
                    .expect("read private registry")
                    .len(),
                1
            );

            fs::set_permissions(&path, fs::Permissions::from_mode(0o644))
                .expect("make registry public");
            assert!(read_frontend_registry_path(&path, now_ms).is_err());
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600))
                .expect("restore registry privacy");
            symlink(&path, &link).expect("create registry symlink");
            assert!(read_frontend_registry_path(&link, now_ms).is_err());

            fs::remove_dir_all(directory).expect("remove registry fixture directory");
        }

        #[test]
        fn attributes_a_service_to_the_nearest_exact_trusted_process_ancestor() {
            let ancestry = vec![
                ProcessIdentity {
                    pid: 90_257,
                    ppid: 81_354,
                    start_time_ms: 2_000,
                    name: "bun".to_string(),
                    effective_user_id: 501,
                    real_user_id: 501,
                    saved_user_id: 501,
                },
                ProcessIdentity {
                    pid: 81_354,
                    ppid: 28_071,
                    start_time_ms: 1_000,
                    name: "letta".to_string(),
                    effective_user_id: 501,
                    real_user_id: 501,
                    saved_user_id: 501,
                },
            ];
            let targets = vec![LocalServiceOwnerTarget {
                source_kind: Some("piHost".to_string()),
                related_conversation_count: None,
                conversation_id: "local-conv-haabiz".to_string(),
                process_id: 81_354,
                expected_start_time_ms: 1_750,
                project: "admin-template".to_string(),
                herdr_pane_id: Some("wH:p1".to_string()),
            }];
            let owner = match_service_owner(&ancestry, &targets).expect("exact ancestor owner");
            assert_eq!(owner.source_kind.as_deref(), Some("piHost"));
            assert_eq!(owner.conversation_id.as_deref(), Some("local-conv-haabiz"));
            assert_eq!(owner.project, "admin-template");
            assert_eq!(owner.herdr_pane_id.as_deref(), Some("wH:p1"));

            let shared_targets = vec![LocalServiceOwnerTarget {
                related_conversation_count: Some(2),
                ..targets[0].clone()
            }];
            let shared = match_service_owner(&ancestry, &shared_targets).expect("shared Pi host");
            assert_eq!(shared.source_kind.as_deref(), Some("piHost"));
            assert_eq!(shared.related_conversation_count, 2);
            assert_eq!(shared.conversation_id, None);
            assert_eq!(shared.herdr_pane_id, None);
            assert_eq!(shared.project, "Shared host");

            let duplicate_targets = vec![
                targets[0].clone(),
                LocalServiceOwnerTarget {
                    conversation_id: "pi:other-session".to_string(),
                    ..targets[0].clone()
                },
            ];
            assert_eq!(
                match_service_owner(&ancestry, &duplicate_targets),
                Some(shared)
            );

            let legacy: LocalServiceOwnerTarget = serde_json::from_value(serde_json::json!({
                "conversationId": "legacy", "processId": 81354,
                "expectedStartTimeMs": 1750, "project": "legacy", "herdrPaneId": null
            }))
            .expect("legacy target without additive fields");
            let legacy_owner = match_service_owner(&ancestry, &[legacy]).expect("legacy owner");
            assert_eq!(legacy_owner.source_kind, None);
            assert_eq!(legacy_owner.related_conversation_count, 1);

            let stale_targets = vec![LocalServiceOwnerTarget {
                expected_start_time_ms: 10_000,
                ..targets[0].clone()
            }];
            assert!(match_service_owner(&ancestry, &stale_targets).is_none());

            let malformed_pane_targets = vec![LocalServiceOwnerTarget {
                herdr_pane_id: Some("not a pane".to_string()),
                ..targets[0].clone()
            }];
            assert!(match_service_owner(&ancestry, &malformed_pane_targets).is_none());

            let pane_less_targets = vec![LocalServiceOwnerTarget {
                herdr_pane_id: None,
                ..targets[0].clone()
            }];
            assert_eq!(
                match_service_owner(&ancestry, &pane_less_targets)
                    .expect("trusted non-Herdr owner")
                    .herdr_pane_id,
                None
            );
        }

        #[test]
        fn service_control_protects_agent_halo_bridge_hosts_and_other_users() {
            let user_id = unsafe { libc::geteuid() };
            let process = ProcessIdentity {
                pid: 42_424,
                ppid: 1,
                start_time_ms: 900_000,
                name: "node".to_string(),
                effective_user_id: user_id,
                real_user_id: user_id,
                saved_user_id: user_id,
            };
            let listener = Listener {
                process_id: process.pid,
                process_name: process.name.clone(),
                bind_address: "127.0.0.1".to_string(),
                port: 5_173,
            };
            let configured_port = 48_123;
            let state = LocalServicesControlState::with_bridge_port(configured_port);
            for port in [DEFAULT_BRIDGE_PORT, configured_port] {
                let bridge_listener = Listener {
                    port,
                    ..listener.clone()
                };
                assert_eq!(
                    control_unavailable_reason(
                        &bridge_listener,
                        Some(&process),
                        &[],
                        &state,
                        |_| false
                    )
                    .as_deref(),
                    Some("Agent Halo bridge is protected")
                );
            }
            assert_eq!(
                control_unavailable_reason(&listener, Some(&process), &[], &state, |_| true)
                    .as_deref(),
                Some("Agent Halo process is protected")
            );
            assert_eq!(
                control_unavailable_reason(
                    &listener,
                    Some(&process),
                    &[LocalServiceOwnerTarget {
                        source_kind: None,
                        related_conversation_count: None,
                        conversation_id: "local-conv".to_string(),
                        process_id: process.pid,
                        expected_start_time_ms: process.start_time_ms,
                        project: "agent-halo".to_string(),
                        herdr_pane_id: None,
                    }],
                    &state,
                    |_| false,
                )
                .as_deref(),
                Some("Agent host is protected")
            );
            let other_user = ProcessIdentity {
                pid: process.pid + 1,
                effective_user_id: user_id.saturating_add(1),
                ..process
            };
            let other_listener = Listener {
                process_id: other_user.pid,
                ..listener
            };
            assert_eq!(
                control_unavailable_reason(&other_listener, Some(&other_user), &[], &state, |_| {
                    false
                },)
                .as_deref(),
                Some("Only current-user services can be stopped")
            );
        }

        fn control_request(mode: LocalServiceControlMode) -> LocalServiceControlRequest {
            LocalServiceControlRequest {
                process_id: 42_424,
                process_start_time_ms: 900_000,
                bind_address: "127.0.0.1".to_string(),
                port: 5_173,
                mode,
            }
        }

        #[test]
        fn force_kill_requires_native_progression_state() {
            let result = super::super::control_local_service(
                control_request(LocalServiceControlMode::ForceKill),
                &LocalServicesControlState::default(),
            );
            assert_eq!(result.status, LocalServiceControlStatus::NotAllowed);
            assert_eq!(
                result.error.as_deref(),
                Some("Force kill requires a recent unsuccessful Stop attempt")
            );
        }

        #[test]
        fn force_progression_is_consumed_before_failed_revalidation() {
            let state = LocalServicesControlState::default();
            let request = control_request(LocalServiceControlMode::ForceKill);
            state
                .force_allowed
                .lock()
                .expect("lock force controls")
                .insert(super::request_key(&request), u64::MAX);

            let result = control_with(
                request.clone(),
                &state,
                |_| ControlTargetState::IdentityChanged,
                || Some(()),
                |_, _| panic!("stale identity must never be signaled"),
                |_, _| panic!("stale identity must never be polled"),
            );
            assert_eq!(result.status, LocalServiceControlStatus::IdentityChanged);
            assert!(result.signal.is_none());
            assert_eq!(
                super::super::control_local_service(request, &state).status,
                LocalServiceControlStatus::NotAllowed,
            );
        }

        #[test]
        fn listener_stopped_does_not_grant_force_kill() {
            let state = LocalServicesControlState::default();
            let result = control_with(
                control_request(LocalServiceControlMode::Stop),
                &state,
                |_| ControlTargetState::Ready,
                || Some(()),
                |pid, signal| {
                    assert_eq!(pid, 42_424);
                    assert_eq!(signal, libc::SIGTERM);
                    Ok(())
                },
                |_, _| ControlTargetState::ListenerStopped,
            );
            assert_eq!(result.status, LocalServiceControlStatus::ListenerStopped);
            assert_eq!(result.signal, Some(LocalServiceSignal::Sigterm));
            assert!(!result.still_listening);
            assert_eq!(
                super::super::control_local_service(
                    control_request(LocalServiceControlMode::ForceKill),
                    &state,
                )
                .status,
                LocalServiceControlStatus::NotAllowed,
            );
        }

        #[test]
        fn revoked_dispatch_guard_cancels_after_listener_revalidation() {
            let allowed = std::sync::Mutex::new(true);
            let state = LocalServicesControlState::default();
            let result = control_with(
                control_request(LocalServiceControlMode::Stop),
                &state,
                |_| {
                    *allowed.lock().unwrap() = false;
                    ControlTargetState::Ready
                },
                || {
                    let guard = allowed.lock().unwrap();
                    (*guard).then_some(guard)
                },
                |_, _| panic!("revoked action reached dispatch"),
                |_, _| panic!("cancelled action reached the exit wait"),
            );
            assert_eq!(
                result.status,
                LocalServiceControlStatus::RevalidationUnavailable
            );
            assert!(result.signal.is_none());

            *allowed.lock().unwrap() = true;
            let result = control_with(
                control_request(LocalServiceControlMode::Stop),
                &state,
                |_| ControlTargetState::Ready,
                || Some(allowed.lock().unwrap()),
                |_, _| {
                    assert!(allowed.try_lock().is_err());
                    Ok(())
                },
                |_, _| {
                    assert!(allowed.try_lock().is_ok());
                    ControlTargetState::Stopped
                },
            );
            assert_eq!(result.status, LocalServiceControlStatus::Stopped);
        }

        #[test]
        fn concurrent_force_kills_can_only_consume_proof_once() {
            let state = LocalServicesControlState::default();
            let stop = control_with(
                control_request(LocalServiceControlMode::Stop),
                &state,
                |_| ControlTargetState::Ready,
                || Some(()),
                |_, signal| {
                    assert_eq!(signal, libc::SIGTERM);
                    Ok(())
                },
                |_, _| ControlTargetState::Ready,
            );
            assert_eq!(stop.status, LocalServiceControlStatus::StillRunning);

            let force = || {
                control_with(
                    control_request(LocalServiceControlMode::ForceKill),
                    &state,
                    |_| ControlTargetState::Ready,
                    || Some(()),
                    |_, signal| {
                        assert_eq!(signal, libc::SIGKILL);
                        Ok(())
                    },
                    |_, _| ControlTargetState::Stopped,
                )
            };
            let results = thread::scope(|scope| {
                let first = scope.spawn(force);
                let second = scope.spawn(force);
                [first.join().unwrap(), second.join().unwrap()]
            });
            assert_eq!(
                results
                    .iter()
                    .filter(|result| result.signal == Some(LocalServiceSignal::Sigkill))
                    .count(),
                1,
            );
            assert!(results
                .iter()
                .any(|result| result.status == LocalServiceControlStatus::Killed));
            assert!(results
                .iter()
                .any(|result| result.status == LocalServiceControlStatus::NotAllowed));
        }

        fn confirmed_host(process: &ProcessIdentity, state: &LocalServicesControlState) -> bool {
            state
                .protected_hosts
                .lock()
                .unwrap()
                .confirmed
                .contains(&(process.pid, process.start_time_ms))
        }

        fn protected_host_fixture() -> (ProcessIdentity, LocalServiceOwnerTarget) {
            let process = ProcessIdentity {
                pid: 42_424,
                ppid: 1,
                start_time_ms: 900_000,
                name: "letta-fixture".into(),
                effective_user_id: 501,
                real_user_id: 501,
                saved_user_id: 501,
            };
            let target = LocalServiceOwnerTarget {
                source_kind: None,
                related_conversation_count: None,
                conversation_id: "fixture-conversation".into(),
                process_id: process.pid,
                expected_start_time_ms: process.start_time_ms,
                project: "fixture".into(),
                herdr_pane_id: None,
            };
            (process, target)
        }

        #[test]
        fn previously_protected_host_remains_ineligible_after_an_inconclusive_lookup() {
            let state = LocalServicesControlState::default();
            let (process, target) = protected_host_fixture();
            super::refresh_protected_host_identities(&[target], &state, |_| Ok(process.clone()));

            // The host drops out of the current targets. The inventory refresh
            // cannot read its identity, but the later listener lookup succeeds.
            super::refresh_protected_host_identities(&[], &state, |_| {
                Err(super::ProcessLookupError::Unavailable)
            });
            let listener = Listener {
                process_id: process.pid,
                process_name: process.name.clone(),
                bind_address: "127.0.0.1".into(),
                port: 5173,
            };
            assert!(confirmed_host(&process, &state));
            assert_eq!(
                control_unavailable_reason(&listener, Some(&process), &[], &state, |_| false)
                    .as_deref(),
                Some("Agent host is protected")
            );

            super::refresh_protected_host_identities(&[], &state, |_| Ok(process.clone()));
            assert!(confirmed_host(&process, &state));
        }

        #[test]
        fn recovered_listener_stays_protected_after_target_removal_until_pid_reuse() {
            let state = LocalServicesControlState::default();
            let (process, target) = protected_host_fixture();
            let owners = [target];
            let listener = Listener {
                process_id: process.pid,
                process_name: process.name.clone(),
                bind_address: "127.0.0.1".into(),
                port: 5173,
            };

            super::refresh_protected_host_identities(&owners, &state, |_| {
                Err(super::ProcessLookupError::Unavailable)
            });
            assert!(!confirmed_host(&process, &state));
            assert_eq!(
                control_unavailable_reason(&listener, Some(&process), &owners, &state, |_| false)
                    .as_deref(),
                Some("Agent host is protected")
            );
            super::refresh_protected_host_identities(&[], &state, |_| Ok(process.clone()));
            assert_eq!(
                control_unavailable_reason(&listener, Some(&process), &[], &state, |_| false)
                    .as_deref(),
                Some("Agent host is protected")
            );

            let reused = ProcessIdentity {
                start_time_ms: process.start_time_ms + 10_000,
                ..process.clone()
            };
            super::refresh_protected_host_identities(&[], &state, |_| Ok(reused.clone()));
            assert!(!confirmed_host(&process, &state));
            assert!(!confirmed_host(&reused, &state));
        }

        #[test]
        fn action_revalidates_protection_after_the_endpoint_check() {
            let state = LocalServicesControlState::default();
            let (process, target) = protected_host_fixture();
            let request = control_request(LocalServiceControlMode::Stop);
            assert_eq!(request.process_id, process.pid);
            assert_eq!(request.process_start_time_ms, process.start_time_ms);
            state
                .allowed
                .lock()
                .unwrap()
                .insert(super::request_key(&request), u64::MAX);

            let result = control_with(
                request.clone(),
                &state,
                |request| {
                    super::revalidate_control_target_with(
                        request,
                        &state,
                        |_| Ok(process.clone()),
                        |_| {
                            // Ownership became known while the endpoint was checked,
                            // but the inventory could not read the native identity.
                            super::refresh_protected_host_identities(&[target], &state, |_| {
                                Err(super::ProcessLookupError::Unavailable)
                            });
                            assert!(!confirmed_host(&process, &state));
                            Ok(true)
                        },
                        |_| false,
                    )
                },
                || Some(()),
                |_, _| panic!("a matched trusted host must never be signalled"),
                |_, _| panic!("an unsignalled process must not be polled"),
            );
            assert_eq!(result.status, LocalServiceControlStatus::NotAllowed);
            assert!(result.signal.is_none());
            assert!(confirmed_host(&process, &state));

            super::refresh_protected_host_identities(&[], &state, |_| Ok(process.clone()));
            let result = super::revalidate_control_target_with(
                &request,
                &state,
                |_| Ok(process.clone()),
                |_| panic!("a retained host must be blocked before the endpoint check"),
                |_| false,
            );
            assert_eq!(result, ControlTargetState::NotAllowed);
        }

        #[test]
        fn host_protection_expires_only_on_confirmed_exit_or_pid_reuse() {
            let (process, target) = protected_host_fixture();
            let reused = ProcessIdentity {
                start_time_ms: process.start_time_ms + 10_000,
                ..process.clone()
            };
            for observation in [Err(super::ProcessLookupError::Exited), Ok(reused.clone())] {
                let state = LocalServicesControlState::default();
                super::refresh_protected_host_identities(
                    std::slice::from_ref(&target),
                    &state,
                    |_| Ok(process.clone()),
                );
                super::refresh_protected_host_identities(&[], &state, |_| observation.clone());

                assert!(!confirmed_host(&process, &state));
                assert!(!confirmed_host(&reused, &state));
            }
        }

        #[test]
        fn only_explicit_esrch_from_a_failed_identity_read_confirms_exit() {
            let info = unsafe { std::mem::zeroed::<libc::proc_bsdinfo>() };
            assert_eq!(
                super::decode_process_identity(123, 0, Some(libc::ESRCH), &info),
                Err(super::ProcessLookupError::Exited)
            );
            for (read, errno) in [
                (0, Some(libc::EIO)),
                (0, Some(libc::EPERM)),
                (0, None),
                (1, Some(libc::ESRCH)),
            ] {
                assert_eq!(
                    super::decode_process_identity(123, read, errno, &info),
                    Err(super::ProcessLookupError::Unavailable)
                );
            }
        }

        #[test]
        fn stops_a_slow_drip_http_response_at_the_absolute_deadline() {
            let server = TcpListener::bind("127.0.0.1:0").expect("bind slow fixture server");
            let listener = listener_for_port(
                server.local_addr().expect("fixture address").port(),
                "Python",
            );
            let handle = thread::spawn(move || {
                let (mut stream, _) = server.accept().expect("accept slow fixture request");
                let mut request = [0_u8; 1_024];
                let _ = stream.read(&mut request);
                for byte in b"HTTP/1.0 200 OK\r\nContent-Type: text/html\r\n\r\n" {
                    if stream.write_all(&[*byte]).is_err() {
                        break;
                    }
                    thread::sleep(Duration::from_millis(40));
                }
            });

            let started = Instant::now();
            let _ = request_http(&listener, "HEAD", "/", started + Duration::from_millis(140));
            let elapsed = started.elapsed();
            assert!(
                elapsed < Duration::from_millis(350),
                "slow response exceeded the bounded deadline: {elapsed:?}"
            );
            handle.join().expect("join slow fixture server");
        }
    }
}

/// Runs bounded HTTP classification against the discovered local listeners.
pub fn local_service_http_evidence() -> LocalServiceHttpSnapshot {
    #[cfg(target_os = "macos")]
    {
        return macos::sample_http();
    }
    #[cfg(not(target_os = "macos"))]
    {
        unsupported_http_snapshot()
    }
}

/// Inventories local listeners and refreshes the native control capabilities.
/// Supply only trusted agent identities from the bridge.
pub fn local_services(
    owner_targets: Option<Vec<LocalServiceOwnerTarget>>,
    state: &LocalServicesControlState,
) -> LocalServicesSnapshot {
    #[cfg(target_os = "macos")]
    {
        return macos::sample(owner_targets.unwrap_or_default(), state);
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (owner_targets, state);
        unsupported_snapshot()
    }
}

/// Executes a user-confirmed request against a recent, exact listener identity.
/// Force kill also requires a preceding Stop attempt and one-shot native proof.
pub fn control_local_service(
    request: LocalServiceControlRequest,
    state: &LocalServicesControlState,
) -> LocalServiceControlResult {
    control_local_service_with_dispatch_guard(request, state, || Some(()))
}

/// Acquire the caller's authorization after native listener revalidation.
/// The guard lives only through dispatch and is released before the exit wait.
/// Returning `None` cancels dispatch.
pub fn control_local_service_with_dispatch_guard<G>(
    request: LocalServiceControlRequest,
    state: &LocalServicesControlState,
    acquire_dispatch_guard: impl FnOnce() -> Option<G>,
) -> LocalServiceControlResult {
    #[cfg(target_os = "macos")]
    {
        return macos::control(request, state, acquire_dispatch_guard);
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (state, acquire_dispatch_guard);
        LocalServiceControlResult {
            process_id: request.process_id,
            bind_address: request.bind_address,
            port: request.port,
            status: LocalServiceControlStatus::Unsupported,
            signal: None,
            still_listening: false,
            error: Some("Local service control currently supports macOS only".to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        parse_frontend_registry, parse_listener_name, parse_lsof_listeners, registry_entry_matches,
        FrontendRegistryEntry, Listener, LocalServiceControlRequest,
    };

    #[test]
    fn parses_ipv4_wildcard_and_loopback_endpoints() {
        assert_eq!(
            parse_listener_name("*:5173"),
            Some(("0.0.0.0".to_string(), 5173))
        );
        assert_eq!(
            parse_listener_name("127.0.0.1:3000"),
            Some(("127.0.0.1".to_string(), 3000))
        );
    }

    #[test]
    fn parses_bracketed_ipv6_endpoints() {
        assert_eq!(
            parse_listener_name("[::1]:5174"),
            Some(("::1".to_string(), 5174))
        );
    }

    #[test]
    fn parses_structured_lsof_output_and_deduplicates_file_descriptors() {
        let output = "p100\ncnode\nLmahiro\nf10\nn127.0.0.1:5173\nf11\nn127.0.0.1:5173\np200\ncpostgres\nn[::1]:5432\n";
        assert_eq!(
            parse_lsof_listeners(output),
            vec![
                super::Listener {
                    process_id: 100,
                    process_name: "node".to_string(),
                    bind_address: "127.0.0.1".to_string(),
                    port: 5173,
                },
                super::Listener {
                    process_id: 200,
                    process_name: "postgres".to_string(),
                    bind_address: "::1".to_string(),
                    port: 5432,
                },
            ]
        );
    }

    #[test]
    fn ignores_malformed_listener_records() {
        let output = "p100\ncbad\nnnot-a-socket\np101\ncnode\n";
        assert!(parse_lsof_listeners(output).is_empty());
    }

    #[test]
    fn accepts_a_bounded_current_frontend_registry() {
        let now_ms = 1_000_000;
        let contents = br#"{
          "schemaVersion": 1,
          "entries": [{
            "processId": 4242,
            "processStartedAtMs": 900000,
            "bindAddress": "127.0.0.1",
            "port": 4173,
            "expiresAtMs": 1060000
          }]
        }"#;
        let entries = parse_frontend_registry(contents, now_ms).expect("valid registry");
        assert_eq!(entries.len(), 1);
        assert!(registry_entry_matches(
            &entries[0],
            &Listener {
                process_id: 4242,
                process_name: "bun".to_string(),
                bind_address: "127.0.0.1".to_string(),
                port: 4173,
            },
            Some(900_750),
            now_ms,
        ));
    }

    #[test]
    fn ignores_expired_entries_and_rejects_future_schema_or_unsafe_entries() {
        let now_ms = 1_000_000;
        let expired = br#"{"schemaVersion":1,"entries":[{"processId":42,"processStartedAtMs":900000,"bindAddress":"127.0.0.1","port":4173,"expiresAtMs":999999}]}"#;
        let future_schema = br#"{"schemaVersion":2,"entries":[]}"#;
        let unsafe_address = br#"{"schemaVersion":1,"entries":[{"processId":42,"processStartedAtMs":900000,"bindAddress":"192.168.1.2","port":4173,"expiresAtMs":1060000}]}"#;
        assert!(parse_frontend_registry(expired, now_ms)
            .expect("expired entries are inert")
            .is_empty());
        assert!(parse_frontend_registry(future_schema, now_ms).is_err());
        assert!(parse_frontend_registry(unsafe_address, now_ms).is_err());
    }

    #[test]
    fn registry_match_requires_exact_process_start_and_endpoint_identity() {
        let now_ms = 1_000_000;
        let entry = FrontendRegistryEntry {
            process_id: 4242,
            process_started_at_ms: 900_000,
            bind_address: "127.0.0.1".to_string(),
            port: 4173,
            expires_at_ms: 1_060_000,
        };
        let listener = Listener {
            process_id: 4242,
            process_name: "bun".to_string(),
            bind_address: "127.0.0.1".to_string(),
            port: 4173,
        };
        assert!(!registry_entry_matches(
            &entry,
            &listener,
            Some(890_000),
            now_ms,
        ));
        assert!(!registry_entry_matches(
            &entry,
            &Listener {
                port: 5173,
                ..listener
            },
            Some(900_000),
            now_ms,
        ));
    }

    #[test]
    fn service_control_request_rejects_unknown_signal_or_command_fields() {
        let valid = br#"{
          "processId": 4242,
          "processStartTimeMs": 900000,
          "bindAddress": "127.0.0.1",
          "port": 4173,
          "mode": "stop"
        }"#;
        let unsafe_signal = br#"{
          "processId": 4242,
          "processStartTimeMs": 900000,
          "bindAddress": "127.0.0.1",
          "port": 4173,
          "mode": "stop",
          "signal": LocalServiceSignal::Sigkill
        }"#;
        assert!(serde_json::from_slice::<LocalServiceControlRequest>(valid).is_ok());
        assert!(serde_json::from_slice::<LocalServiceControlRequest>(unsafe_signal).is_err());
    }
}
