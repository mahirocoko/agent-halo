use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::HerdrFocusTarget;

pub(super) struct HerdrRequest {
    pub id: String,
    method: &'static str,
    pane_id: String,
}

impl HerdrRequest {
    pub fn get(pane_id: &str) -> Self {
        Self::new("agent.get", pane_id)
    }

    pub fn focus(pane_id: &str) -> Self {
        Self::new("agent.focus", pane_id)
    }

    fn new(method: &'static str, pane_id: &str) -> Self {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let process = std::process::id();
        let sequence = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        Self {
            id: format!("agent-halo-{process}-{sequence}"),
            method,
            pane_id: pane_id.to_owned(),
        }
    }

    pub fn payload(&self) -> Value {
        json!({
            "id": self.id,
            "method": self.method,
            "params": { "target": self.pane_id },
        })
    }
}

pub(super) fn validate_target_shape(target: HerdrFocusTarget<'_>) -> Result<(), String> {
    let pane_id_valid = target
        .pane_id
        .strip_prefix('w')
        .and_then(|id| id.split_once(":p"))
        .is_some_and(|(workspace, pane)| {
            !workspace.is_empty()
                && !pane.is_empty()
                && workspace
                    .bytes()
                    .chain(pane.bytes())
                    .all(|byte| byte.is_ascii_alphanumeric())
        });
    if !pane_id_valid {
        return Err("Invalid Herdr pane identity".to_owned());
    }

    let socket = Path::new(target.socket_path);
    if !socket.is_absolute() || socket.extension().and_then(|value| value.to_str()) != Some("sock")
    {
        return Err("Invalid Herdr socket path".to_owned());
    }
    if target.source_pid <= 1 || target.source_started_at_ms == 0 {
        return Err("Invalid Herdr source identity".to_owned());
    }
    Ok(())
}

pub(super) fn validate_response(payload: Value, expected_id: &str) -> Result<Value, String> {
    if payload.get("id").and_then(Value::as_str) != Some(expected_id) {
        return Err("Herdr response ID did not match the request".to_owned());
    }
    if let Some(error) = payload.get("error") {
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("Herdr returned an unspecified error");
        return Err(format!("Herdr focus failed: {message}"));
    }
    Ok(payload)
}

pub(super) fn verify_identity(
    payload: &Value,
    target: HerdrFocusTarget<'_>,
    conversation_id: &str,
) -> Result<(), String> {
    let agent = payload
        .pointer("/result/agent")
        .ok_or_else(|| "Herdr target has no active agent".to_owned())?;
    if agent.get("pane_id").and_then(Value::as_str) != Some(target.pane_id)
        || agent.get("agent").and_then(Value::as_str) != Some("letta")
    {
        return Err("Herdr pane no longer contains the expected Letta agent".to_owned());
    }
    if let Some(session) = agent
        .get("agent_session")
        .filter(|session| !session.is_null())
        && (session.get("source").and_then(Value::as_str) != Some("herdr:letta")
            || session.get("agent").and_then(Value::as_str) != Some("letta")
            || session.get("kind").and_then(Value::as_str) != Some("id")
            || session.get("value").and_then(Value::as_str) != Some(conversation_id))
    {
        return Err("Herdr native agent session does not match this Letta conversation".to_owned());
    }
    let tokens = agent
        .get("tokens")
        .and_then(Value::as_object)
        .ok_or_else(|| "Herdr pane has no Letta identity tokens".to_owned())?;
    let token_pid = tokens
        .get("letta_pid")
        .and_then(Value::as_str)
        .and_then(|value| value.parse::<u32>().ok());
    let token_started_at = tokens
        .get("letta_started_at")
        .and_then(Value::as_str)
        .and_then(|value| value.parse::<u64>().ok());
    let token_scope = tokens.get("letta_scope").and_then(Value::as_str);
    let start_delta = token_started_at.map(|value| value.abs_diff(target.source_started_at_ms));
    if token_pid != Some(target.source_pid)
        || start_delta.is_none_or(|delta| delta > 2_000)
        || token_scope != Some(scope_fingerprint(conversation_id).as_str())
    {
        return Err(
            "Herdr pane identity is stale or belongs to another Letta conversation".to_owned(),
        );
    }
    Ok(())
}

pub(super) fn scope_fingerprint(conversation_id: &str) -> String {
    let digest = Sha256::digest(conversation_id.as_bytes());
    digest[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[cfg(target_os = "macos")]
pub(super) use socket::request as socket_request;

#[cfg(target_os = "macos")]
mod socket {
    use std::fs;
    use std::io::{ErrorKind, Read, Write};
    use std::os::fd::OwnedFd;
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    use std::os::unix::net::UnixStream;
    use std::path::{Path, PathBuf};
    use std::thread;
    use std::time::{Duration, Instant};

    use serde_json::Value;
    use socket2::{Domain, SockAddr, Socket, Type};

    use super::HerdrRequest;
    use crate::remaining;

    const MAX_RESPONSE_BYTES: usize = 64 * 1024;

    pub(crate) fn request(
        socket_path: &str,
        request: &HerdrRequest,
        deadline: Instant,
    ) -> Result<Value, String> {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or_else(|| "Cannot validate Herdr socket without HOME".to_owned())?;
        let socket_path = validate_socket(Path::new(socket_path), &home)?;
        let address = SockAddr::unix(socket_path)
            .map_err(|error| format!("Invalid Herdr socket address: {error}"))?;
        let socket = Socket::new(Domain::UNIX, Type::STREAM, None)
            .map_err(|error| format!("Failed to create Herdr socket: {error}"))?;
        socket
            .connect_timeout(&address, remaining(deadline)?)
            .map_err(|error| format!("Failed to connect to Herdr: {error}"))?;
        let mut stream = UnixStream::from(OwnedFd::from(socket));
        stream
            .set_nonblocking(true)
            .map_err(|error| format!("Failed to bound Herdr request: {error}"))?;

        let body = format!("{}\n", request.payload());
        write_request(&mut stream, body.as_bytes(), deadline)?;
        read_response(&mut stream, deadline)
    }

    fn validate_socket(socket: &Path, home: &Path) -> Result<PathBuf, String> {
        let root = home
            .join(".config")
            .join("herdr")
            .canonicalize()
            .map_err(|error| format!("Cannot resolve Herdr config directory: {error}"))?;
        let parent = socket
            .parent()
            .ok_or_else(|| "Invalid Herdr socket parent".to_owned())?
            .canonicalize()
            .map_err(|error| format!("Cannot resolve Herdr socket directory: {error}"))?;
        if !parent.starts_with(&root) {
            return Err("Herdr socket must stay inside ~/.config/herdr".to_owned());
        }
        let socket = parent.join(
            socket
                .file_name()
                .ok_or_else(|| "Invalid Herdr socket filename".to_owned())?,
        );
        let metadata = fs::symlink_metadata(&socket)
            .map_err(|error| format!("Cannot inspect Herdr socket: {error}"))?;
        // SAFETY: geteuid takes no arguments and has no memory preconditions.
        let current_uid = unsafe { libc::geteuid() };
        validate_socket_properties(
            metadata.file_type().is_socket(),
            metadata.uid(),
            metadata.mode(),
            current_uid,
        )?;
        Ok(socket)
    }

    fn validate_socket_properties(
        direct_socket: bool,
        owner_uid: u32,
        mode: u32,
        current_uid: u32,
    ) -> Result<(), String> {
        // symlink_metadata was used above, so a symlink cannot appear as a socket.
        if !direct_socket {
            return Err("Herdr focus target must be a direct Unix socket".to_owned());
        }
        if owner_uid != current_uid {
            return Err("Herdr socket must be owned by the current user".to_owned());
        }
        if mode & 0o077 != 0 {
            return Err("Herdr socket must use private permissions".to_owned());
        }
        Ok(())
    }

    fn write_request(
        stream: &mut impl Write,
        mut bytes: &[u8],
        deadline: Instant,
    ) -> Result<(), String> {
        while !bytes.is_empty() {
            let time_left = remaining(deadline)?;
            match stream.write(bytes) {
                Ok(0) => return Err("Herdr closed the socket during the request".to_owned()),
                Ok(count) => bytes = &bytes[count..],
                Err(error) if error.kind() == ErrorKind::WouldBlock => {
                    thread::sleep(time_left.min(Duration::from_millis(2)));
                }
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error) => return Err(format!("Failed to request Herdr state: {error}")),
            }
        }
        Ok(())
    }

    fn read_response(stream: &mut impl Read, deadline: Instant) -> Result<Value, String> {
        let mut response = Vec::new();
        let mut chunk = [0_u8; 4_096];
        loop {
            let time_left = remaining(deadline)?;
            match stream.read(&mut chunk) {
                Ok(0) => break,
                Ok(count) => {
                    let newline = chunk[..count].iter().position(|byte| *byte == b'\n');
                    response.extend_from_slice(&chunk[..newline.unwrap_or(count)]);
                    if response.len() > MAX_RESPONSE_BYTES {
                        return Err("Herdr focus response exceeded the bounded limit".to_owned());
                    }
                    if newline.is_some() {
                        break;
                    }
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => {
                    thread::sleep(time_left.min(Duration::from_millis(2)));
                }
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error) => return Err(format!("Failed to read Herdr state response: {error}")),
            }
        }
        remaining(deadline)?;
        if response.is_empty() {
            return Err("Herdr returned an empty focus response".to_owned());
        }
        serde_json::from_slice(&response)
            .map_err(|error| format!("Herdr returned invalid state JSON: {error}"))
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::io::{self, Cursor};

        #[test]
        fn rejects_non_socket_foreign_owner_and_public_permissions() {
            assert!(validate_socket_properties(true, 501, 0o600, 501).is_ok());
            assert!(validate_socket_properties(false, 501, 0o600, 501).is_err());
            assert!(validate_socket_properties(true, 502, 0o600, 501).is_err());
            assert!(validate_socket_properties(true, 501, 0o640, 501).is_err());
            assert!(validate_socket_properties(true, 501, 0o601, 501).is_err());
        }

        #[test]
        fn accepts_one_bounded_frame_and_rejects_invalid_or_oversized_output() {
            let deadline = Instant::now() + Duration::from_secs(1);
            let mut response = Cursor::new(b"{\"id\":\"expected\"}\nignored");
            assert_eq!(
                read_response(&mut response, deadline).unwrap()["id"],
                "expected"
            );
            for bytes in [
                Vec::new(),
                b"not-json".to_vec(),
                vec![b' '; MAX_RESPONSE_BYTES + 1],
            ] {
                assert!(read_response(&mut Cursor::new(bytes), deadline).is_err());
            }
        }

        #[test]
        fn would_block_and_expired_writes_obey_the_total_deadline() {
            struct Pending;
            impl Read for Pending {
                fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                    Err(ErrorKind::WouldBlock.into())
                }
            }
            let deadline = Instant::now() + Duration::from_millis(5);
            assert!(
                read_response(&mut Pending, deadline)
                    .unwrap_err()
                    .contains("deadline")
            );
            let mut written = Vec::new();
            assert!(write_request(&mut written, b"request", deadline).is_err());
            assert!(written.is_empty());
        }
    }
}
