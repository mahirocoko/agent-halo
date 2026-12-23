use serde_json::{Value, json};

#[derive(Debug)]
struct Process {
    parent: i32,
    name: String,
    started_at_ms: u64,
}

pub(crate) fn host_identity(names: &[&str], depth: usize, source_kind: &str) -> Value {
    #[cfg(unix)]
    let direct_parent = unsafe { libc::getppid() };
    #[cfg(not(unix))]
    let direct_parent = 0;

    let mut pid = direct_parent;
    for _ in 0..depth {
        if pid <= 1 {
            break;
        }
        let Some(process) = inspect(pid) else { break };
        if names
            .iter()
            .any(|name| process.name.eq_ignore_ascii_case(name))
            && process.started_at_ms > 0
        {
            return json!({
                "sourcePid": pid,
                "sourcePpid": direct_parent,
                "sourceStartedAtMs": process.started_at_ms,
                "sourceKind": source_kind,
            });
        }
        pid = process.parent;
    }
    Value::Null
}

#[cfg(target_os = "macos")]
fn inspect(pid: i32) -> Option<Process> {
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::zeroed();
    let expected = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
    // libproc populates the BSD info struct when it returns the full size.
    let read = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            expected,
        )
    };
    if read != expected {
        return None;
    }
    let info = unsafe { info.assume_init() };
    if info.pbi_pid != pid as u32 {
        return None;
    }
    let name = info
        .pbi_name
        .into_iter()
        .take_while(|&byte| byte != 0)
        .map(|byte| byte as u8)
        .collect::<Vec<_>>();
    Some(Process {
        parent: info.pbi_ppid as i32,
        name: String::from_utf8_lossy(&name).into_owned(),
        started_at_ms: info
            .pbi_start_tvsec
            .saturating_mul(1_000)
            .saturating_add(info.pbi_start_tvusec / 1_000),
    })
}

#[cfg(target_os = "linux")]
fn inspect(pid: i32) -> Option<Process> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let (_, fields) = stat.rsplit_once(')')?;
    let mut fields = fields.split_ascii_whitespace();
    let parent = fields.nth(1)?.parse().ok()?;
    let ticks: u64 = fields.nth(17)?.parse().ok()?;
    let name = std::fs::read_link(format!("/proc/{pid}/exe")).ok()?;
    let boot_seconds: u64 = std::fs::read_to_string("/proc/stat")
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("btime "))?
        .parse()
        .ok()?;
    let ticks_per_second = u64::try_from(unsafe { libc::sysconf(libc::_SC_CLK_TCK) }).ok()?;
    Some(Process {
        parent,
        name: name.file_name()?.to_string_lossy().into_owned(),
        started_at_ms: boot_seconds
            .checked_mul(1_000)?
            .checked_add(ticks.checked_mul(1_000)?.checked_div(ticks_per_second)?)?,
    })
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn inspect(_pid: i32) -> Option<Process> {
    None
}
