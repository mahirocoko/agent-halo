use std::{collections::HashMap, sync::Mutex, time::Instant};

use serde::{Deserialize, Serialize};

const MAX_TREE_DEPTH: usize = 32;
const MAX_TREE_PROCESSES: usize = 512;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeUsageTarget {
    pub conversation_id: String,
    pub event_id: String,
    pub process_id: i32,
    pub expected_start_time_ms: Option<u64>,
    pub cwd: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeProcessMetrics {
    pub physical_footprint_bytes: u64,
    pub resident_size_bytes: u64,
    pub cpu_percent: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeChildProcess {
    pub process_id: i32,
    pub name: String,
    pub physical_footprint_bytes: u64,
    pub cpu_percent: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeChildMetrics {
    pub process_count: usize,
    pub physical_footprint_bytes: u64,
    pub resident_size_bytes: u64,
    pub cpu_percent: Option<f64>,
    pub top_processes: Vec<RuntimeChildProcess>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum RuntimeUsageStatus {
    Ok,
    Missing,
    Unavailable,
    PidReused,
    IdentityMismatch,
    Unsupported,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeUsageSnapshot {
    pub conversation_id: String,
    pub process_id: i32,
    pub process_start_time_ms: Option<u64>,
    pub cwd: Option<String>,
    pub sampled_at_ms: u64,
    pub status: RuntimeUsageStatus,
    pub error: Option<String>,
    pub host: Option<RuntimeProcessMetrics>,
    pub children: Option<RuntimeChildMetrics>,
}

#[derive(Debug, Clone)]
struct CpuBaseline {
    total_cpu_ns: u64,
    sampled_at: Instant,
}

#[derive(Default)]
pub struct RuntimeUsageState {
    baselines: Mutex<HashMap<(i32, u64), CpuBaseline>>,
    target_identities: Mutex<HashMap<(String, String, i32), u64>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredAgentHost {
    pub kind: &'static str,
    pub process_id: i32,
    pub start_time_ms: u64,
    pub cwd: Option<String>,
    pub project: String,
    pub process_name: String,
    pub is_gui_app: bool,
    pub total_cpu_ns: Option<u64>,
}

pub fn classify_official_agent_process(
    process_name: &str,
    executable_path: Option<&str>,
) -> Option<&'static str> {
    let name = process_name.trim().to_ascii_lowercase();
    let path = executable_path
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let basename = path
        .rsplit('/')
        .next()
        .filter(|segment| !segment.is_empty())
        .unwrap_or(name.as_str());

    if name.contains("halo-app")
        || basename.contains("halo-app")
        || name.contains("letta")
        || path.contains("letta")
        || name.contains("herdr")
        || path.contains("herdr")
        || basename == "pi"
        || name == "pi"
        || path.contains("/pi-agent")
        || path.contains(".app/contents/frameworks/")
        || basename.contains(" helper")
        || name.contains(" helper")
    {
        return None;
    }

    if basename == "codex"
        || basename == "codex-app-server"
        || basename.starts_with("codex-")
        || path.ends_with("/codex.app/contents/macos/codex")
        || matches!(name.as_str(), "codex" | "codex-app-server")
    {
        return Some("codexHost");
    }
    if basename == "claude"
        || basename == "claude-code"
        || path.ends_with("/claude.app/contents/macos/claude")
        || matches!(name.as_str(), "claude" | "claude-code")
    {
        return Some("claudeHost");
    }
    if basename == "antigravity"
        || basename == "antigravity-acp"
        || basename == "agy"
        || path.ends_with("/antigravity.app/contents/macos/antigravity")
        || path.ends_with("/antigravity-acp")
        || matches!(name.as_str(), "antigravity" | "antigravity-acp" | "agy")
    {
        return Some("agyHost");
    }
    if basename == "cursor-agent"
        || basename == "cursor"
        || path.ends_with("/cursor.app/contents/macos/cursor")
        || matches!(name.as_str(), "cursor-agent" | "cursor")
    {
        return Some("cursorHost");
    }
    None
}

fn project_name_for_cwd(cwd: Option<&str>, fallback: &str) -> String {
    cwd.and_then(|path| {
        std::path::Path::new(path)
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| !name.trim().is_empty())
    })
    .map(str::to_owned)
    .unwrap_or_else(|| fallback.to_owned())
}

#[derive(Debug, Clone)]
struct BasicProcess {
    pid: i32,
    ppid: i32,
    start_time_ms: u64,
    name: String,
}

#[derive(Debug, Clone)]
struct ProcessReading {
    basic: BasicProcess,
    physical_footprint_bytes: u64,
    resident_size_bytes: u64,
    cpu_percent: Option<f64>,
}

fn unix_time_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

fn calculate_cpu_percent(
    previous_cpu_ns: u64,
    current_cpu_ns: u64,
    elapsed: std::time::Duration,
) -> Option<f64> {
    if current_cpu_ns < previous_cpu_ns || elapsed.is_zero() {
        return None;
    }
    let elapsed_ns = elapsed.as_nanos() as f64;
    if elapsed_ns <= 0.0 {
        return None;
    }
    Some(((current_cpu_ns - previous_cpu_ns) as f64 / elapsed_ns) * 100.0)
}

fn collect_descendants(root_pid: i32, children_by_parent: &HashMap<i32, Vec<i32>>) -> Vec<i32> {
    let mut descendants = Vec::new();
    let mut visited = std::collections::HashSet::from([root_pid]);
    let mut stack = children_by_parent
        .get(&root_pid)
        .into_iter()
        .flatten()
        .copied()
        .map(|pid| (pid, 1usize))
        .collect::<Vec<_>>();

    while let Some((pid, depth)) = stack.pop() {
        if descendants.len() >= MAX_TREE_PROCESSES || depth > MAX_TREE_DEPTH || !visited.insert(pid)
        {
            continue;
        }
        descendants.push(pid);
        if let Some(children) = children_by_parent.get(&pid) {
            stack.extend(children.iter().copied().map(|child| (child, depth + 1)));
        }
    }

    descendants.sort_unstable();
    descendants
}

fn same_cwd(expected: &str, actual: &str) -> bool {
    if expected.trim_end_matches('/') == actual.trim_end_matches('/') {
        return true;
    }
    match (
        std::fs::canonicalize(expected),
        std::fs::canonicalize(actual),
    ) {
        (Ok(expected), Ok(actual)) => expected == actual,
        _ => false,
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use super::*;
    use std::{
        mem::{size_of, size_of_val},
        os::raw::c_void,
        sync::OnceLock,
    };

    #[repr(C)]
    #[derive(Default)]
    struct MachTimebaseInfo {
        numer: u32,
        denom: u32,
    }

    extern "C" {
        fn mach_timebase_info(info: *mut MachTimebaseInfo) -> libc::c_int;
    }

    fn mach_time_to_ns(ticks: u64) -> u64 {
        static TIMEBASE: OnceLock<(u64, u64)> = OnceLock::new();
        let (numer, denom) = *TIMEBASE.get_or_init(|| {
            let mut info = MachTimebaseInfo::default();
            let res = unsafe { mach_timebase_info(&mut info) };
            if res == 0 && info.denom > 0 {
                (info.numer as u64, info.denom as u64)
            } else {
                (1, 1)
            }
        });
        (ticks as u128 * numer as u128 / denom as u128) as u64
    }

    fn bounded_c_chars(ptr: *const libc::c_char, length: usize) -> String {
        let bytes = unsafe { std::slice::from_raw_parts(ptr.cast::<u8>(), length) };
        let end = bytes
            .iter()
            .position(|byte| *byte == 0)
            .unwrap_or(bytes.len());
        String::from_utf8_lossy(&bytes[..end]).into_owned()
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum ProcessLookupError {
        Missing,
        Unavailable,
    }

    fn basic_process(pid: i32) -> Result<BasicProcess, ProcessLookupError> {
        if pid <= 0 {
            return Err(ProcessLookupError::Unavailable);
        }
        let mut info = unsafe { std::mem::zeroed::<libc::proc_bsdinfo>() };
        let expected_size = size_of::<libc::proc_bsdinfo>() as i32;
        let read = unsafe {
            // libproc returns zero on failure. Clear errno so an old ESRCH
            // cannot turn an empty result into a durable exit observation.
            *libc::__error() = 0;
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDTBSDINFO,
                0,
                (&mut info as *mut libc::proc_bsdinfo).cast::<c_void>(),
                expected_size,
            )
        };
        let errno = std::io::Error::last_os_error().raw_os_error();
        decode_process_info(pid, read, errno, &info)
    }

    fn decode_process_info(
        pid: i32,
        read: i32,
        errno: Option<i32>,
        info: &libc::proc_bsdinfo,
    ) -> Result<BasicProcess, ProcessLookupError> {
        if read == 0 && errno == Some(libc::ESRCH) {
            return Err(ProcessLookupError::Missing);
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
        Ok(BasicProcess {
            pid,
            ppid: info.pbi_ppid as i32,
            start_time_ms,
            name: bounded_c_chars(info.pbi_name.as_ptr(), info.pbi_name.len()),
        })
    }

    fn list_all_pids(buffer: Option<&mut [i32]>) -> i32 {
        match buffer {
            None => unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) },
            Some(pids) => unsafe {
                libc::proc_listallpids(pids.as_mut_ptr().cast::<c_void>(), size_of_val(pids) as i32)
            },
        }
    }

    fn scan_pids(list_pids: impl Fn(Option<&mut [i32]>) -> i32) -> Option<Vec<i32>> {
        let requested = list_pids(None);
        if requested <= 0 {
            return None;
        }

        // Allow the process table to grow between the count and the read.
        let capacity = (requested as usize).checked_add(128)?;
        i32::try_from(capacity.checked_mul(size_of::<i32>())?).ok()?;
        let mut pids = vec![0; capacity];
        let read = list_pids(Some(&mut pids));
        if read <= 0 || read as usize >= capacity {
            // A full buffer can hide a target at the end of the process table.
            return None;
        }
        pids.truncate(read as usize);
        Some(pids)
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
        let path = bounded_c_chars(
            info.pvi_cdir.vip_path.as_ptr().cast::<libc::c_char>(),
            size_of_val(&info.pvi_cdir.vip_path),
        );
        (!path.is_empty()).then_some(path)
    }

    fn rusage(pid: i32) -> Option<libc::rusage_info_v4> {
        let mut info = unsafe { std::mem::zeroed::<libc::rusage_info_v4>() };
        let result = unsafe {
            libc::proc_pid_rusage(
                pid,
                libc::RUSAGE_INFO_V4,
                (&mut info as *mut libc::rusage_info_v4).cast::<libc::rusage_info_t>(),
            )
        };
        (result == 0).then_some(info)
    }

    fn process_executable_path(pid: i32) -> Option<String> {
        let mut buffer = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
        let read = unsafe {
            libc::proc_pidpath(
                pid,
                buffer.as_mut_ptr().cast::<c_void>(),
                buffer.len() as u32,
            )
        };
        if read <= 0 {
            return None;
        }
        let end = (read as usize).min(buffer.len());
        let path = String::from_utf8_lossy(&buffer[..end]).into_owned();
        (!path.is_empty()).then_some(path)
    }

    fn read_bsd_info(pid: i32, current_uid: u32) -> Option<(u64, String)> {
        let mut info = unsafe { std::mem::zeroed::<libc::proc_bsdinfo>() };
        let expected_size = size_of::<libc::proc_bsdinfo>() as i32;
        let read = unsafe {
            *libc::__error() = 0;
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDTBSDINFO,
                0,
                (&mut info as *mut libc::proc_bsdinfo).cast::<c_void>(),
                expected_size,
            )
        };
        if read != expected_size || info.pbi_pid != pid as u32 || info.pbi_uid != current_uid {
            return None;
        }
        let start_time_ms = info
            .pbi_start_tvsec
            .saturating_mul(1_000)
            .saturating_add(info.pbi_start_tvusec / 1_000);
        if start_time_ms == 0 {
            return None;
        }
        let name = bounded_c_chars(info.pbi_name.as_ptr(), info.pbi_name.len());
        Some((start_time_ms, name))
    }

    pub fn discover_official_hosts() -> Option<Vec<DiscoveredAgentHost>> {
        let pids = scan_pids(list_all_pids)?;
        let self_pid = std::process::id() as i32;
        let current_uid = unsafe { libc::geteuid() };
        let mut hosts = Vec::new();
        for pid in pids {
            if pid <= 1 || pid == self_pid {
                continue;
            }
            let Some((start_time_ms, name)) = read_bsd_info(pid, current_uid) else {
                continue;
            };
            let exec_path = process_executable_path(pid);
            let Some(kind) = classify_official_agent_process(&name, exec_path.as_deref()) else {
                continue;
            };
            let cwd = process_cwd(pid);
            let total_cpu_ns = rusage(pid).map(|usage| {
                mach_time_to_ns(usage.ri_user_time.saturating_add(usage.ri_system_time))
            });
            // Re-verify process identity after reading path/cwd/rusage to defend against PID reuse.
            let Some((confirmed_start_ms, _)) = read_bsd_info(pid, current_uid) else {
                continue;
            };
            if confirmed_start_ms != start_time_ms {
                continue;
            }
            let is_gui_app = exec_path
                .as_deref()
                .is_some_and(|path| path.to_ascii_lowercase().contains(".app/contents/macos/"));
            let fallback = match kind {
                "codexHost" => "Codex",
                "claudeHost" => "Claude Code",
                "agyHost" => "Antigravity",
                "cursorHost" => "Cursor",
                _ => &name,
            };
            let project = project_name_for_cwd(cwd.as_deref(), fallback);
            if hosts.len() >= 64 {
                // Fail closed instead of silently truncating the trusted host set.
                return None;
            }
            hosts.push(DiscoveredAgentHost {
                kind,
                process_id: pid,
                start_time_ms,
                cwd,
                project,
                process_name: name,
                is_gui_app,
                total_cpu_ns,
            });
        }
        hosts.sort_by_key(|host| (host.process_id, host.start_time_ms));
        Some(hosts)
    }

    pub fn sample(
        targets: Vec<RuntimeUsageTarget>,
        state: &RuntimeUsageState,
    ) -> Vec<RuntimeUsageSnapshot> {
        sample_with(
            targets,
            state,
            list_all_pids,
            basic_process,
            rusage,
            process_cwd,
        )
    }

    fn sample_with(
        targets: Vec<RuntimeUsageTarget>,
        state: &RuntimeUsageState,
        list_pids: impl Fn(Option<&mut [i32]>) -> i32,
        read_process: impl Fn(i32) -> Result<BasicProcess, ProcessLookupError>,
        read_usage: impl Fn(i32) -> Option<libc::rusage_info_v4>,
        read_cwd: impl Fn(i32) -> Option<String>,
    ) -> Vec<RuntimeUsageSnapshot> {
        let sampled_at_ms = unix_time_ms();
        let sampled_at = Instant::now();
        let Some(pids) = scan_pids(list_pids) else {
            return targets
                .into_iter()
                .map(|target| {
                    unavailable_process(
                        target,
                        sampled_at_ms,
                        "Could not read the complete local process list",
                    )
                })
                .collect();
        };
        let mut processes = pids
            .into_iter()
            .filter(|pid| *pid > 0)
            .map(|pid| (pid, read_process(pid)))
            .collect::<HashMap<_, _>>();
        for target in &targets {
            processes.entry(target.process_id).or_insert_with(|| {
                // The list may omit a live PID. Only the direct lookup can
                // confirm absence, and it cannot recover missing tree data.
                match read_process(target.process_id) {
                    Err(ProcessLookupError::Missing) => Err(ProcessLookupError::Missing),
                    _ => Err(ProcessLookupError::Unavailable),
                }
            });
        }
        let mut children_by_parent: HashMap<i32, Vec<i32>> = HashMap::new();
        for process in processes.values().filter_map(|lookup| lookup.as_ref().ok()) {
            children_by_parent
                .entry(process.ppid)
                .or_default()
                .push(process.pid);
        }

        let mut requested_pids = std::collections::HashSet::new();
        for target in &targets {
            requested_pids.insert(target.process_id);
            requested_pids.extend(collect_descendants(target.process_id, &children_by_parent));
        }

        let mut baselines = state
            .baselines
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let mut readings = HashMap::new();
        let mut observed_identities = std::collections::HashSet::new();
        for pid in requested_pids {
            let Some(Ok(basic)) = processes.get(&pid).cloned() else {
                continue;
            };
            let Some(usage) = read_usage(pid) else {
                continue;
            };
            let key = (pid, basic.start_time_ms);
            let total_cpu_ticks = usage.ri_user_time.saturating_add(usage.ri_system_time);
            let total_cpu_ns = mach_time_to_ns(total_cpu_ticks);
            let cpu_percent = baselines.get(&key).and_then(|previous| {
                calculate_cpu_percent(
                    previous.total_cpu_ns,
                    total_cpu_ns,
                    sampled_at.duration_since(previous.sampled_at),
                )
            });
            baselines.insert(
                key,
                CpuBaseline {
                    total_cpu_ns,
                    sampled_at,
                },
            );
            observed_identities.insert(key);
            readings.insert(
                pid,
                ProcessReading {
                    basic,
                    physical_footprint_bytes: usage.ri_phys_footprint,
                    resident_size_bytes: usage.ri_resident_size,
                    cpu_percent,
                },
            );
        }
        baselines.retain(|key, _| observed_identities.contains(key));
        drop(baselines);

        project_samples(
            targets,
            state,
            sampled_at_ms,
            &processes,
            &readings,
            &children_by_parent,
            read_cwd,
        )
    }

    fn unavailable_process(
        target: RuntimeUsageTarget,
        sampled_at_ms: u64,
        error: &str,
    ) -> RuntimeUsageSnapshot {
        RuntimeUsageSnapshot {
            conversation_id: target.conversation_id,
            process_id: target.process_id,
            process_start_time_ms: None,
            cwd: None,
            sampled_at_ms,
            status: RuntimeUsageStatus::Unavailable,
            error: Some(error.to_string()),
            host: None,
            children: None,
        }
    }

    fn project_samples(
        targets: Vec<RuntimeUsageTarget>,
        state: &RuntimeUsageState,
        sampled_at_ms: u64,
        processes: &HashMap<i32, Result<BasicProcess, ProcessLookupError>>,
        readings: &HashMap<i32, ProcessReading>,
        children_by_parent: &HashMap<i32, Vec<i32>>,
        read_cwd: impl Fn(i32) -> Option<String>,
    ) -> Vec<RuntimeUsageSnapshot> {
        let mut target_identities = state
            .target_identities
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let current_target_keys = targets
            .iter()
            .map(|target| {
                (
                    target.conversation_id.clone(),
                    target.event_id.clone(),
                    target.process_id,
                )
            })
            .collect::<std::collections::HashSet<_>>();
        target_identities.retain(|key, _| current_target_keys.contains(key));

        targets
            .into_iter()
            .map(|target| {
                let root_basic = match processes.get(&target.process_id) {
                    Some(Ok(process)) => process,
                    Some(Err(ProcessLookupError::Missing)) => {
                        return RuntimeUsageSnapshot {
                            conversation_id: target.conversation_id,
                            process_id: target.process_id,
                            process_start_time_ms: None,
                            cwd: None,
                            sampled_at_ms,
                            status: RuntimeUsageStatus::Missing,
                            error: Some("Agent host process is no longer available".to_string()),
                            host: None,
                            children: None,
                        };
                    }
                    _ => {
                        return unavailable_process(
                            target,
                            sampled_at_ms,
                            "Could not confirm the agent host process identity",
                        );
                    }
                };
                let Some(root) = readings.get(&target.process_id) else {
                    return RuntimeUsageSnapshot {
                        conversation_id: target.conversation_id,
                        process_id: target.process_id,
                        process_start_time_ms: Some(root_basic.start_time_ms),
                        cwd: read_cwd(root_basic.pid),
                        sampled_at_ms,
                        status: RuntimeUsageStatus::Unavailable,
                        error: Some("Could not read agent host resource usage".to_string()),
                        host: None,
                        children: None,
                    };
                };
                let Some(expected_start_time_ms) = target.expected_start_time_ms else {
                    return RuntimeUsageSnapshot {
                        conversation_id: target.conversation_id,
                        process_id: target.process_id,
                        process_start_time_ms: Some(root.basic.start_time_ms),
                        cwd: read_cwd(root.basic.pid),
                        sampled_at_ms,
                        status: RuntimeUsageStatus::Unavailable,
                        error: Some("Runtime event is missing process start identity".to_string()),
                        host: None,
                        children: None,
                    };
                };
                if expected_start_time_ms.abs_diff(root.basic.start_time_ms) > 2_000 {
                    return RuntimeUsageSnapshot {
                        conversation_id: target.conversation_id,
                        process_id: target.process_id,
                        process_start_time_ms: Some(root.basic.start_time_ms),
                        cwd: read_cwd(root.basic.pid),
                        sampled_at_ms,
                        status: RuntimeUsageStatus::PidReused,
                        error: Some(
                            "PID start time no longer matches this runtime event".to_string(),
                        ),
                        host: None,
                        children: None,
                    };
                }
                let target_key = (
                    target.conversation_id.clone(),
                    target.event_id.clone(),
                    target.process_id,
                );
                if target_identities
                    .get(&target_key)
                    .is_some_and(|start_time| *start_time != root.basic.start_time_ms)
                {
                    return RuntimeUsageSnapshot {
                        conversation_id: target.conversation_id,
                        process_id: target.process_id,
                        process_start_time_ms: Some(root.basic.start_time_ms),
                        cwd: read_cwd(root.basic.pid),
                        sampled_at_ms,
                        status: RuntimeUsageStatus::PidReused,
                        error: Some("PID was reused after this event was recorded".to_string()),
                        host: None,
                        children: None,
                    };
                }
                target_identities.insert(target_key, root.basic.start_time_ms);
                let actual_cwd = read_cwd(root.basic.pid);
                let (Some(expected), Some(actual)) = (target.cwd.as_deref(), actual_cwd.as_deref())
                else {
                    return RuntimeUsageSnapshot {
                        conversation_id: target.conversation_id,
                        process_id: target.process_id,
                        process_start_time_ms: Some(root.basic.start_time_ms),
                        cwd: actual_cwd,
                        sampled_at_ms,
                        status: RuntimeUsageStatus::Unavailable,
                        error: Some("Strong process identity requires a readable cwd".to_string()),
                        host: None,
                        children: None,
                    };
                };
                if !same_cwd(expected, actual) {
                    return RuntimeUsageSnapshot {
                        conversation_id: target.conversation_id,
                        process_id: target.process_id,
                        process_start_time_ms: Some(root.basic.start_time_ms),
                        cwd: actual_cwd,
                        sampled_at_ms,
                        status: RuntimeUsageStatus::IdentityMismatch,
                        error: Some("PID now belongs to a different working directory".to_string()),
                        host: None,
                        children: None,
                    };
                }

                let descendant_ids = collect_descendants(root.basic.pid, children_by_parent);
                let mut descendants = descendant_ids
                    .into_iter()
                    .filter_map(|pid| readings.get(&pid).cloned())
                    .collect::<Vec<_>>();
                descendants
                    .sort_by_key(|reading| std::cmp::Reverse(reading.physical_footprint_bytes));
                let tool_cpu_values = descendants
                    .iter()
                    .filter_map(|reading| reading.cpu_percent)
                    .collect::<Vec<_>>();
                let tool_cpu = if descendants.is_empty() {
                    Some(0.0)
                } else if tool_cpu_values.is_empty() {
                    None
                } else {
                    Some(tool_cpu_values.into_iter().sum())
                };
                let children = RuntimeChildMetrics {
                    process_count: descendants.len(),
                    physical_footprint_bytes: descendants
                        .iter()
                        .map(|reading| reading.physical_footprint_bytes)
                        .sum(),
                    resident_size_bytes: descendants
                        .iter()
                        .map(|reading| reading.resident_size_bytes)
                        .sum(),
                    cpu_percent: tool_cpu,
                    top_processes: descendants
                        .iter()
                        .take(5)
                        .map(|reading| RuntimeChildProcess {
                            process_id: reading.basic.pid,
                            name: reading.basic.name.clone(),
                            physical_footprint_bytes: reading.physical_footprint_bytes,
                            cpu_percent: reading.cpu_percent,
                        })
                        .collect(),
                };

                RuntimeUsageSnapshot {
                    conversation_id: target.conversation_id,
                    process_id: target.process_id,
                    process_start_time_ms: Some(root.basic.start_time_ms),
                    cwd: actual_cwd,
                    sampled_at_ms,
                    status: RuntimeUsageStatus::Ok,
                    error: None,
                    host: Some(RuntimeProcessMetrics {
                        physical_footprint_bytes: root.physical_footprint_bytes,
                        resident_size_bytes: root.resident_size_bytes,
                        cpu_percent: root.cpu_percent,
                    }),
                    children: Some(children),
                }
            })
            .collect()
    }
    #[cfg(test)]
    mod tests {
        use super::*;

        fn target_fixture(pid: i32) -> RuntimeUsageTarget {
            RuntimeUsageTarget {
                conversation_id: format!("fixture-{pid}"),
                event_id: "fixture-event".into(),
                process_id: pid,
                expected_start_time_ms: Some(10_000),
                cwd: Some("/fixture/workspace".into()),
            }
        }

        #[test]
        fn failed_pid_list_read_never_reports_an_exit() {
            for fail_count in [true, false] {
                let results = sample_with(
                    vec![target_fixture(123), target_fixture(456)],
                    &RuntimeUsageState::default(),
                    |buffer| match buffer {
                        None if !fail_count => 2,
                        Some(_) if fail_count => panic!("failed estimate cannot start a scan"),
                        _ => 0, // libproc returns zero for an I/O error.
                    },
                    |_| panic!("failed inventory cannot identify processes"),
                    |_| panic!("failed inventory cannot read usage"),
                    |_| panic!("failed inventory cannot read cwd"),
                );
                assert_eq!(results.len(), 2);
                for result in results {
                    assert_eq!(result.status, RuntimeUsageStatus::Unavailable);
                    assert!(result.host.is_none() && result.children.is_none());
                    assert_eq!(
                        serde_json::to_value(result).unwrap()["status"],
                        "unavailable"
                    );
                }
            }
        }

        #[test]
        fn full_pid_buffer_never_reports_an_exit() {
            let results = sample_with(
                vec![target_fixture(123)],
                &RuntimeUsageState::default(),
                |buffer| match buffer {
                    None => 1,
                    Some(pids) => {
                        pids.fill(321);
                        pids.len() as i32
                    }
                },
                |_| panic!("potentially truncated inventory cannot identify processes"),
                |_| panic!("potentially truncated inventory cannot read usage"),
                |_| panic!("potentially truncated inventory cannot read cwd"),
            );
            assert_eq!(results[0].status, RuntimeUsageStatus::Unavailable);
        }

        #[test]
        fn incomplete_inventory_requires_direct_evidence_of_exit() {
            let results = sample_with(
                [123, 200, 321, 456, 789]
                    .into_iter()
                    .map(target_fixture)
                    .collect(),
                &RuntimeUsageState::default(),
                |buffer| match buffer {
                    None => 2,
                    Some(pids) => {
                        pids[..2].copy_from_slice(&[321, 456]);
                        2
                    }
                },
                |pid| match pid {
                    // The list omitted a live target.
                    123 => Ok(BasicProcess {
                        pid,
                        ppid: 1,
                        start_time_ms: 10_000,
                        name: "fixture-host".into(),
                    }),
                    // One listed target exited while sampling. The other
                    // exited target was already absent from the list.
                    200 | 321 => Err(ProcessLookupError::Missing),
                    // Lookup errors are possible for both listed and unlisted PIDs.
                    456 | 789 => Err(ProcessLookupError::Unavailable),
                    _ => panic!("unexpected fixture PID"),
                },
                |_| panic!("none of the targets has a complete sample"),
                |_| panic!("none of the targets has readable process identity"),
            );
            use RuntimeUsageStatus::{Missing, Unavailable};
            assert_eq!(
                results
                    .iter()
                    .map(|result| result.status)
                    .collect::<Vec<_>>(),
                [Unavailable, Missing, Missing, Unavailable, Unavailable]
            );
            assert!(results
                .iter()
                .all(|result| result.host.is_none() && result.children.is_none()));
        }

        #[test]
        fn incomplete_process_info_never_reports_an_exit_without_esrch() {
            let process = unsafe { std::mem::zeroed::<libc::proc_bsdinfo>() };
            assert_eq!(
                decode_process_info(123, 0, Some(libc::ESRCH), &process).unwrap_err(),
                ProcessLookupError::Missing
            );
            for (read, errno) in [
                (0, Some(libc::EIO)),
                (0, Some(libc::EPERM)),
                (0, None),
                (1, Some(libc::ESRCH)),
                (size_of::<libc::proc_bsdinfo>() as i32, Some(libc::ESRCH)),
            ] {
                assert_eq!(
                    decode_process_info(123, read, errno, &process).unwrap_err(),
                    ProcessLookupError::Unavailable
                );
            }
            let matching_pid_without_start = libc::proc_bsdinfo {
                pbi_pid: 123,
                ..process
            };
            assert_eq!(
                decode_process_info(
                    123,
                    size_of::<libc::proc_bsdinfo>() as i32,
                    None,
                    &matching_pid_without_start,
                )
                .unwrap_err(),
                ProcessLookupError::Unavailable
            );
        }

        #[test]
        fn sampler_projects_metrics_only_for_matching_identity() {
            let state = RuntimeUsageState::default();
            let basic = BasicProcess {
                pid: 123,
                ppid: 1,
                start_time_ms: 10_000,
                name: "fixture-host".into(),
            };
            let target = RuntimeUsageTarget {
                conversation_id: "fixture-conversation".into(),
                event_id: "fixture-event".into(),
                process_id: basic.pid,
                expected_start_time_ms: Some(basic.start_time_ms),
                cwd: Some("/fixture/workspace/".into()),
            };
            let mut processes = HashMap::from([(basic.pid, Ok(basic.clone()))]);
            let mut readings = HashMap::from([(
                basic.pid,
                ProcessReading {
                    basic: basic.clone(),
                    physical_footprint_bytes: 8_000,
                    resident_size_bytes: 9_000,
                    cpu_percent: Some(50.0),
                },
            )]);
            let sample = |target,
                          processes: &HashMap<i32, Result<BasicProcess, ProcessLookupError>>,
                          readings: &HashMap<i32, ProcessReading>| {
                project_samples(
                    vec![target],
                    &state,
                    12_000,
                    processes,
                    readings,
                    &HashMap::new(),
                    |_| Some("/fixture/workspace".into()),
                )
                .pop()
                .unwrap()
            };

            let exact = sample(target.clone(), &processes, &readings);
            assert_eq!(exact.status, RuntimeUsageStatus::Ok);
            let host = exact.host.unwrap();
            assert_eq!(host.cpu_percent, Some(50.0));
            assert_eq!(host.physical_footprint_bytes, 8_000);

            let different_cwd = RuntimeUsageTarget {
                cwd: Some("/other".into()),
                ..target.clone()
            };
            let mismatch = sample(different_cwd, &processes, &readings);
            assert_eq!(mismatch.status, RuntimeUsageStatus::IdentityMismatch);
            assert!(mismatch.host.is_none());

            // Within the external observation tolerance but distinct from the
            // process start time already recorded for this exact event.
            let recycled = BasicProcess {
                start_time_ms: 10_100,
                ..basic
            };
            processes.insert(recycled.pid, Ok(recycled.clone()));
            readings.get_mut(&target.process_id).unwrap().basic = recycled;
            let reused = sample(target.clone(), &processes, &readings);
            assert_eq!(reused.status, RuntimeUsageStatus::PidReused);
            assert!(reused.host.is_none());

            let unavailable = sample(target.clone(), &processes, &HashMap::new());
            assert_eq!(unavailable.status, RuntimeUsageStatus::Unavailable);
            assert!(unavailable.host.is_none());

            let unobserved = sample(target, &HashMap::new(), &HashMap::new());
            assert_eq!(unobserved.status, RuntimeUsageStatus::Unavailable);
            assert!(unobserved.host.is_none());
        }
    }
}

/// Discovers running official AI agent host processes (Codex, Claude Code,
/// Cursor, Antigravity) owned by the current user on macOS.
/// Returns `None` if the process inventory could not be read completely.
pub fn discover_official_agent_hosts() -> Option<Vec<DiscoveredAgentHost>> {
    #[cfg(target_os = "macos")]
    {
        macos::discover_official_hosts()
    }
    #[cfg(not(target_os = "macos"))]
    {
        Some(Vec::new())
    }
}

/// Samples trusted bridge event identities supplied by the caller.
pub fn runtime_usage(
    targets: Vec<RuntimeUsageTarget>,
    state: &RuntimeUsageState,
) -> Vec<RuntimeUsageSnapshot> {
    if targets.len() > 64 {
        return targets
            .into_iter()
            .map(|target| RuntimeUsageSnapshot {
                conversation_id: target.conversation_id,
                process_id: target.process_id,
                process_start_time_ms: None,
                cwd: None,
                sampled_at_ms: unix_time_ms(),
                status: RuntimeUsageStatus::Unavailable,
                error: Some("Runtime monitor accepts at most 64 sessions per sample".to_string()),
                host: None,
                children: None,
            })
            .collect();
    }
    #[cfg(target_os = "macos")]
    {
        macos::sample(targets, state)
    }
    #[cfg(not(target_os = "macos"))]
    {
        targets
            .into_iter()
            .map(|target| RuntimeUsageSnapshot {
                conversation_id: target.conversation_id,
                process_id: target.process_id,
                process_start_time_ms: None,
                cwd: target.cwd,
                sampled_at_ms: unix_time_ms(),
                status: RuntimeUsageStatus::Unsupported,
                error: Some("Runtime monitor currently supports macOS only".to_string()),
                host: None,
                children: None,
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn cpu_percent_uses_one_core_as_one_hundred_percent() {
        assert_eq!(
            calculate_cpu_percent(1_000_000_000, 1_500_000_000, Duration::from_secs(1)),
            Some(50.0)
        );
        assert_eq!(
            calculate_cpu_percent(1_000_000_000, 3_000_000_000, Duration::from_secs(1)),
            Some(200.0)
        );
    }

    #[test]
    fn cpu_percent_rejects_counter_regression() {
        assert_eq!(
            calculate_cpu_percent(2_000_000_000, 1_000_000_000, Duration::from_secs(1)),
            None
        );
    }

    #[test]
    fn descendants_are_recursive_bounded_and_cycle_safe() {
        let children = HashMap::from([(10, vec![11, 12]), (11, vec![13]), (13, vec![10])]);
        assert_eq!(collect_descendants(10, &children), vec![11, 12, 13]);
    }

    #[test]
    fn cwd_comparison_ignores_only_trailing_slashes() {
        assert!(same_cwd("/tmp/work/", "/tmp/work"));
        assert!(!same_cwd("/tmp/work", "/tmp/other"));
    }

    #[test]
    fn oversized_sample_returns_unavailable_without_process_probes() {
        let state = RuntimeUsageState::default();
        let target = RuntimeUsageTarget {
            conversation_id: "fixture-conversation".into(),
            event_id: "fixture-event".into(),
            process_id: 123,
            expected_start_time_ms: Some(1_000),
            cwd: Some("/fixture".into()),
        };
        let snapshots = runtime_usage(vec![target; 65], &state);
        assert_eq!(snapshots.len(), 65);
        assert!(snapshots.iter().all(|snapshot| {
            snapshot.status == RuntimeUsageStatus::Unavailable
                && snapshot.host.is_none()
                && snapshot.children.is_none()
        }));
        assert_eq!(
            serde_json::to_value(&snapshots[0]).unwrap()["status"],
            "unavailable"
        );
    }

    #[test]
    fn official_agent_classifier_matches_only_supported_official_hosts() {
        assert_eq!(
            classify_official_agent_process("codex", Some("/opt/homebrew/bin/codex")),
            Some("codexHost")
        );
        assert_eq!(
            classify_official_agent_process("claude", Some("/usr/local/bin/claude")),
            Some("claudeHost")
        );
        // Empty executable path must fall back to process_name rather than failing closed.
        assert_eq!(
            classify_official_agent_process("claude", None),
            Some("claudeHost")
        );
        // Node/Bun-hosted official CLIs that set process.title/pbi_name.
        assert_eq!(
            classify_official_agent_process("claude", Some("/opt/homebrew/bin/node")),
            Some("claudeHost")
        );
        assert_eq!(
            classify_official_agent_process(
                "antigravity-acp",
                Some("/Users/test/.t3/providers/antigravity/antigravity-acp")
            ),
            Some("agyHost")
        );
        assert_eq!(
            classify_official_agent_process(
                "Cursor",
                Some("/Applications/Cursor.app/Contents/MacOS/Cursor")
            ),
            Some("cursorHost")
        );
        assert_eq!(
            classify_official_agent_process(
                "Claude",
                Some("/Applications/Claude.app/Contents/MacOS/Claude")
            ),
            Some("claudeHost")
        );
        // Electron/macOS nested helpers must NOT flood the host list.
        assert_eq!(
            classify_official_agent_process(
                "Claude Helper (Renderer)",
                Some("/Applications/Claude.app/Contents/Frameworks/Claude Helper (Renderer).app/Contents/MacOS/Claude Helper (Renderer)")
            ),
            None
        );
        assert_eq!(
            classify_official_agent_process(
                "Codex Helper (GPU)",
                Some("/Applications/Codex.app/Contents/Frameworks/Codex Helper (GPU).app/Contents/MacOS/Codex Helper (GPU)")
            ),
            None
        );
        assert_eq!(
            classify_official_agent_process(
                "Antigravity Helper",
                Some("/Applications/Antigravity.app/Contents/Frameworks/Antigravity Helper.app/Contents/MacOS/Antigravity Helper")
            ),
            None
        );
        assert_eq!(
            classify_official_agent_process("letta", Some("/usr/local/bin/letta")),
            None
        );
        assert_eq!(
            classify_official_agent_process(
                "herdr",
                Some("/Applications/Herdr.app/Contents/MacOS/herdr")
            ),
            None
        );
        assert_eq!(
            classify_official_agent_process("pi", Some("/usr/local/bin/pi")),
            None
        );
        assert_eq!(
            classify_official_agent_process("halo-app", Some("/tmp/halo-app")),
            None
        );
    }
}
