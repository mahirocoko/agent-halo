use std::io::{ErrorKind, Read, Result as IoResult};
use std::os::fd::AsRawFd;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use crate::remaining;

const EXACT_MATCHER: &str = include_str!("ghostty_match.applescript");
const FOCUS_SCRIPT: &str = include_str!("ghostty_focus.applescript");
const MAX_OUTPUT_BYTES: usize = 64 * 1024;

pub(super) fn focus(
    conversation_id: &str,
    cwd: Option<&str>,
    deadline: Instant,
) -> Result<Option<String>, String> {
    let conversation_id = conversation_id.trim();
    let cwd = cwd.unwrap_or_default().trim();
    if conversation_id.is_empty() && cwd.is_empty() {
        return Ok(None);
    }

    // Pass values as data so path/title characters cannot change the script.
    let mut command = Command::new("/usr/bin/osascript");
    command.args([
        "-e",
        EXACT_MATCHER,
        "-e",
        FOCUS_SCRIPT,
        "--",
        conversation_id,
        cwd,
    ]);
    let output = run_command(&mut command, deadline)?;
    match output.trim() {
        "unmatched" => Ok(None),
        result => result
            .strip_prefix("matched:")
            .filter(|terminal| !terminal.trim().is_empty())
            .map(|terminal| Some(terminal.to_owned()))
            .ok_or_else(|| "Ghostty returned no exact focus confirmation".to_owned()),
    }
}

pub(super) fn activate(deadline: Instant) -> Result<(), String> {
    let mut command = Command::new("/usr/bin/open");
    command.args(["-a", "Ghostty"]);
    run_command(&mut command, deadline)
        .map(|_| ())
        .map_err(|error| format!("Failed to activate Ghostty: {error}"))
}

fn run_command(command: &mut Command, deadline: Instant) -> Result<String, String> {
    remaining(deadline)?;
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("Failed to launch focus command: {error}"))?;
    let result = read_command(&mut child, deadline);
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

fn read_command(child: &mut Child, deadline: Instant) -> Result<String, String> {
    let mut stdout = child.stdout.take().expect("focus command stdout is piped");
    set_nonblocking(stdout.as_raw_fd())
        .map_err(|error| format!("Failed to bound focus command output: {error}"))?;
    let mut output = Vec::new();
    let mut chunk = [0_u8; 4_096];
    let mut eof = false;
    loop {
        let time_left = remaining(deadline)?;
        if !eof {
            match stdout.read(&mut chunk) {
                Ok(0) => eof = true,
                Ok(count) => {
                    output.extend_from_slice(&chunk[..count]);
                    if output.len() > MAX_OUTPUT_BYTES {
                        return Err("Focus command output exceeded the bounded limit".to_owned());
                    }
                    continue;
                }
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == ErrorKind::WouldBlock => {}
                Err(error) => return Err(format!("Failed to read focus command output: {error}")),
            }
        }
        if eof
            && let Some(status) = child
                .try_wait()
                .map_err(|error| format!("Failed to wait for focus command: {error}"))?
        {
            if !status.success() {
                return Err(format!("Focus command exited with {status}"));
            }
            return String::from_utf8(output)
                .map_err(|_| "Invalid focus command output".to_owned());
        }
        thread::sleep(time_left.min(Duration::from_millis(2)));
    }
}

fn set_nonblocking(fd: std::os::fd::RawFd) -> IoResult<()> {
    // SAFETY: fd is the borrowed descriptor of the child's open stdout pipe.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags == -1 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } == -1 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn script_matches_full_fields_and_rejects_ambiguity() {
        // Run the actual matching handler on synthetic rows. The Ghostty
        // application script is neither loaded nor executed here.
        let assertions = r#"
on run argv
  set expectedID to item 1 of argv
  set expectedCwd to item 2 of argv
  set partialRow to {"/fixture/project-extra", "session-complete suffix", "project", "window", "term-1", "tab-1", "win-1"}
  set exactCwdRow to {expectedCwd, "session title", "tab", "window", "term-2", "tab-2", "win-1"}
  set exactIdRow to {"/elsewhere", "session title", "tab", "window", expectedID, "tab-3", "win-2"}
  set exactTitleRow to {"/elsewhere", expectedID, "tab", "window", "term-3", "tab-3", "win-2"}
  set caseMismatch to {"/Fixture/project", "Session-complete", "tab", "window", "term-3", "tab-3", "win-2"}
  if my exactMatchIndex({partialRow, exactCwdRow}, expectedID, expectedCwd) is not 2 then error "exact cwd"
  if my exactMatchIndex({partialRow, exactIdRow}, expectedID, "") is not 2 then error "exact id"
  if my exactMatchIndex({exactTitleRow}, expectedID, "") is not 1 then error "exact title"
  if my exactMatchIndex({exactIdRow, exactCwdRow}, expectedID, expectedCwd) is not 0 then error "ambiguous identity"
  if my exactMatchIndex({exactCwdRow, exactCwdRow}, expectedID, expectedCwd) is not 0 then error "ambiguous cwd"
  if my exactMatchIndex({partialRow, caseMismatch}, expectedID, expectedCwd) is not 0 then error "partial or case mismatch"
  if my exactMatchIndex({exactCwdRow}, "", "") is not 0 then error "empty hints"
  return "synthetic Ghostty matching verified"
end run
"#;
        let mut command = Command::new("/usr/bin/osascript");
        command.args([
            "-e",
            EXACT_MATCHER,
            "-e",
            assertions,
            "--",
            "session-complete",
            "/fixture/project",
        ]);
        assert_eq!(
            run_command(&mut command, Instant::now() + Duration::from_secs(5))
                .unwrap()
                .trim(),
            "synthetic Ghostty matching verified",
        );
    }
}
