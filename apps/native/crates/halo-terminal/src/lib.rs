//! Terminal navigation for the native Sessions view.
//!
//! Call only in response to an explicit focus click. Resolve the request from
//! the host's current trusted session summary at the time of the click.

#[cfg(target_os = "macos")]
mod ghostty;
#[cfg(any(target_os = "macos", test))]
mod herdr;

#[cfg(any(target_os = "macos", test))]
use std::time::{Duration, Instant};

#[cfg(any(target_os = "macos", test))]
use herdr::{HerdrRequest, validate_response, verify_identity};
#[cfg(any(target_os = "macos", test))]
use serde_json::Value;

#[cfg(any(target_os = "macos", test))]
const HERDR_TIMEOUT: Duration = Duration::from_millis(1_800);
#[cfg(target_os = "macos")]
const GHOSTTY_TIMEOUT: Duration = Duration::from_millis(1_800);

#[derive(Debug, Clone, Copy)]
pub struct TerminalFocusRequest<'a> {
    pub conversation_id: &'a str,
    pub cwd: Option<&'a str>,
    pub herdr_target: Option<HerdrFocusTarget<'a>>,
}

#[derive(Debug, Clone, Copy)]
pub struct HerdrFocusTarget<'a> {
    pub socket_path: &'a str,
    pub pane_id: &'a str,
    pub source_pid: u32,
    pub source_started_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalFocusOutcome {
    FocusedHerdr { pane_id: String },
    FocusedGhostty { terminal: String },
    ActivatedGhostty { herdr_unavailable: bool },
}

impl TerminalFocusOutcome {
    /// Only exact outcomes count as UI success and dismiss the Sessions panel.
    pub fn is_exact_match(&self) -> bool {
        matches!(
            self,
            Self::FocusedHerdr { .. } | Self::FocusedGhostty { .. }
        )
    }

    pub fn message(&self) -> String {
        match self {
            Self::FocusedHerdr { pane_id } => format!("Focused Herdr · {pane_id}"),
            Self::FocusedGhostty { terminal } => format!("Focused Ghostty · {terminal}"),
            Self::ActivatedGhostty { herdr_unavailable } => {
                let message = "Activated Ghostty · exact terminal not found";
                if *herdr_unavailable {
                    format!("Herdr focus unavailable · {message}")
                } else {
                    message.to_owned()
                }
            }
        }
    }
}

/// Blocking native terminal navigation. UI hosts should run it off the UI thread.
pub fn focus_terminal(request: &TerminalFocusRequest<'_>) -> Result<TerminalFocusOutcome, String> {
    #[cfg(target_os = "macos")]
    return focus_with(request, &mut NativeTerminal);

    #[cfg(not(target_os = "macos"))]
    {
        let _ = request;
        Err("Terminal focus is unavailable on this platform".to_owned())
    }
}

#[cfg(any(target_os = "macos", test))]
trait TerminalIo {
    fn herdr_request(
        &mut self,
        target: HerdrFocusTarget<'_>,
        request: &HerdrRequest,
        deadline: Instant,
    ) -> Result<Value, String>;

    fn focus_ghostty(
        &mut self,
        conversation_id: &str,
        cwd: Option<&str>,
    ) -> Result<Option<String>, String>;

    fn activate_ghostty(&mut self) -> Result<(), String>;
}

#[cfg(any(target_os = "macos", test))]
fn focus_with(
    request: &TerminalFocusRequest<'_>,
    io: &mut impl TerminalIo,
) -> Result<TerminalFocusOutcome, String> {
    let mut herdr_unavailable = false;
    if let Some(mut target) = request.herdr_target {
        target.socket_path = target.socket_path.trim();
        target.pane_id = target.pane_id.trim();
        if !target.socket_path.is_empty() && !target.pane_id.is_empty() {
            if focus_herdr(request.conversation_id, target, io).is_ok() {
                return Ok(TerminalFocusOutcome::FocusedHerdr {
                    pane_id: target.pane_id.to_owned(),
                });
            }
            herdr_unavailable = true;
        }
    }

    if let Ok(Some(terminal)) = io.focus_ghostty(request.conversation_id, request.cwd) {
        return Ok(TerminalFocusOutcome::FocusedGhostty { terminal });
    }

    io.activate_ghostty()?;
    Ok(TerminalFocusOutcome::ActivatedGhostty { herdr_unavailable })
}

#[cfg(any(target_os = "macos", test))]
fn focus_herdr(
    conversation_id: &str,
    target: HerdrFocusTarget<'_>,
    io: &mut impl TerminalIo,
) -> Result<(), String> {
    herdr::validate_target_shape(target)?;
    let deadline = Instant::now() + HERDR_TIMEOUT;
    let get = HerdrRequest::get(target.pane_id);
    let response = io.herdr_request(target, &get, deadline)?;
    verify_identity(
        &validate_response(response, &get.id)?,
        target,
        conversation_id,
    )?;
    remaining(deadline)?;

    let focus = HerdrRequest::focus(target.pane_id);
    let response = validate_response(io.herdr_request(target, &focus, deadline)?, &focus.id)?;
    remaining(deadline)?;
    if response
        .get("result")
        .is_none_or(|result| result.is_null() || result.as_bool() == Some(false))
    {
        return Err("Herdr focus response had no result".to_owned());
    }
    io.activate_ghostty()
}

#[cfg(any(target_os = "macos", test))]
fn remaining(deadline: Instant) -> Result<Duration, String> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|duration| !duration.is_zero())
        .ok_or_else(|| "Terminal focus exceeded its deadline".to_owned())
}

#[cfg(target_os = "macos")]
struct NativeTerminal;

#[cfg(target_os = "macos")]
impl TerminalIo for NativeTerminal {
    fn herdr_request(
        &mut self,
        target: HerdrFocusTarget<'_>,
        request: &HerdrRequest,
        deadline: Instant,
    ) -> Result<Value, String> {
        herdr::socket_request(target.socket_path, request, deadline)
    }

    fn focus_ghostty(
        &mut self,
        conversation_id: &str,
        cwd: Option<&str>,
    ) -> Result<Option<String>, String> {
        ghostty::focus(conversation_id, cwd, Instant::now() + GHOSTTY_TIMEOUT)
    }

    fn activate_ghostty(&mut self) -> Result<(), String> {
        ghostty::activate(Instant::now() + GHOSTTY_TIMEOUT)
    }
}

#[cfg(test)]
mod tests;
