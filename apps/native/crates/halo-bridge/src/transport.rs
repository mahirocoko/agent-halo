use crate::{BridgeConfig, HOST};
use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper::{Method, Request, Response, StatusCode, body::Incoming, client::conn::http1, header};
use hyper_util::rt::TokioIo;
use serde_json::Value;
use std::{io::ErrorKind, net::SocketAddrV4, time::Duration};
use tokio::{net::TcpStream, task::JoinHandle, time::timeout};

const PROBE_TIMEOUT: Duration = Duration::from_millis(350);
const HOOK_TIMEOUT: Duration = Duration::from_millis(750);

/// An ambiguous listener is occupied, including failed/malformed HTTP probes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BridgeProbe {
    Healthy,
    Occupied,
    Offline,
}

/// Probe a canonical loopback port. Only an explicit connection refusal is offline.
pub async fn probe(port: u16) -> BridgeProbe {
    match timeout(PROBE_TIMEOUT, async {
        let mut connection = Connection::open(port).await?;
        connection
            .health()
            .await
            .map(|_| ())
            .ok_or(BridgeProbe::Occupied)
    })
    .await
    {
        Ok(Ok(())) => BridgeProbe::Healthy,
        Ok(Err(outcome)) => outcome,
        Err(_) => BridgeProbe::Occupied,
    }
}

/// Result of a best-effort hook invocation. In a multi-event invocation only
/// `Delivered` confirms acceptance of every event.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HookDelivery {
    Skipped,
    Delivered,
    Unavailable,
    ConnectionClosed,
    Rejected,
    TimedOut,
}

pub(crate) async fn relay(config: &BridgeConfig, posts: &[(&'static str, Value)]) -> HookDelivery {
    if posts.is_empty() {
        return HookDelivery::Skipped;
    }
    timeout(HOOK_TIMEOUT, async {
        let Ok(mut connection) = Connection::open(config.port).await else {
            return HookDelivery::Unavailable;
        };
        // A healthy short-lived owner can be reused by the supervisor, but hook
        // payloads and tokens must stay on the connection that proved its identity.
        let Some(health) = connection.health().await else {
            return HookDelivery::Unavailable;
        };
        if health.closes_connection {
            return HookDelivery::ConnectionClosed;
        }
        let token = posts
            .iter()
            .any(|(path, _)| *path == "/ingest")
            .then(|| config.token())
            .flatten();
        for (path, event) in posts {
            let token = token.as_deref().filter(|_| *path == "/ingest");
            let Some(response) = connection
                .send(Method::POST, path, event.to_string(), token)
                .await
            else {
                return HookDelivery::ConnectionClosed;
            };
            if !response.status().is_success() {
                return HookDelivery::Rejected;
            }
            if Limited::new(response.into_body(), 64 * 1024)
                .collect()
                .await
                .is_err()
            {
                return HookDelivery::ConnectionClosed;
            }
        }
        HookDelivery::Delivered
    })
    .await
    .unwrap_or(HookDelivery::TimedOut)
}

struct Health {
    closes_connection: bool,
}

struct Connection {
    port: u16,
    sender: http1::SendRequest<Full<Bytes>>,
    driver: JoinHandle<()>,
}

impl Connection {
    async fn open(port: u16) -> Result<Self, BridgeProbe> {
        if port == 0 {
            return Err(BridgeProbe::Occupied);
        }
        let stream = TcpStream::connect(SocketAddrV4::new(HOST, port))
            .await
            .map_err(|error| {
                if error.kind() == ErrorKind::ConnectionRefused {
                    BridgeProbe::Offline
                } else {
                    BridgeProbe::Occupied
                }
            })?;
        let (sender, driver) = http1::handshake(TokioIo::new(stream))
            .await
            .map_err(|_| BridgeProbe::Occupied)?;
        let driver = tokio::spawn(async move {
            let _ = driver.await;
        });
        Ok(Self {
            port,
            sender,
            driver,
        })
    }

    async fn health(&mut self) -> Option<Health> {
        let response = self
            .send(Method::GET, "/health", String::new(), None)
            .await?;
        if response.status() != StatusCode::OK {
            return None;
        }
        let closes_connection = response
            .headers()
            .get_all(header::CONNECTION)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .flat_map(|value| value.split(','))
            .any(|value| value.trim().eq_ignore_ascii_case("close"));
        let collected = Limited::new(response.into_body(), 64 * 1024)
            .collect()
            .await
            .ok()?;
        let body = serde_json::from_slice::<Value>(&collected.to_bytes()).ok()?;
        (body["ok"] == true && body["name"] == "agent-halo" && body["version"] == 2)
            .then_some(Health { closes_connection })
    }

    async fn send(
        &mut self,
        method: Method,
        path: &str,
        body: String,
        token: Option<&str>,
    ) -> Option<Response<Incoming>> {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header("host", format!("{HOST}:{}", self.port));
        if path != "/health" {
            request = request.header("content-type", "application/json");
        }
        if let Some(token) = token {
            request = request.header("x-agent-halo-token", token);
        }
        let request = request.body(Full::new(Bytes::from(body))).ok()?;
        self.sender.ready().await.ok()?;
        self.sender.send_request(request).await.ok()
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.driver.abort();
    }
}
