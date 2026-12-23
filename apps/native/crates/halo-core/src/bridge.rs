//! Read-only local HTTP and SSE transport. The bridge publishes no event cursor,
//! so each subscription opens before its snapshot request and backfills by ID.

use std::{future::pending, time::Duration};

use reqwest::{Client, Response, StatusCode, header};
use serde::Deserialize;
use serde_json::Value;
use thiserror::Error;
use tokio::{sync::mpsc, time};

use crate::{
    protocol::{BridgeCapabilities, Event},
    store::PresenceStore,
};

pub const DEFAULT_PORT: u16 = 47621;
const MAX_SNAPSHOT_BYTES: usize = 16 * 1024 * 1024;
const MAX_SSE_FRAME_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone)]
pub struct BridgeOptions {
    pub port: u16,
    pub request_timeout: Duration,
    pub reconnect_min: Duration,
    pub reconnect_max: Duration,
}

impl Default for BridgeOptions {
    fn default() -> Self {
        Self {
            port: DEFAULT_PORT,
            request_timeout: Duration::from_secs(3),
            reconnect_min: Duration::from_millis(250),
            reconnect_max: Duration::from_secs(5),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BridgeConnection {
    Connecting,
    Connected,
    Disconnected,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BridgeSnapshot {
    /// Validated events in bridge append order, oldest first.
    pub recent: Vec<Event>,
    pub capabilities: Option<BridgeCapabilities>,
    pub rejected_events: usize,
    /// The producer could not cover the complete log during replay.
    pub replay_incomplete: bool,
}

impl BridgeSnapshot {
    pub fn decode(body: &[u8]) -> Result<Self, BridgeError> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct WireSnapshot {
            ok: bool,
            recent: Vec<Value>,
            capabilities: Option<Value>,
            #[serde(default, deserialize_with = "replay_incomplete_flag")]
            replay_incomplete: bool,
        }
        if body.len() > MAX_SNAPSHOT_BYTES {
            return Err(BridgeError::SnapshotTooLarge);
        }
        let wire: WireSnapshot = serde_json::from_slice(body)?;
        if !wire.ok {
            return Err(BridgeError::SnapshotUnavailable);
        }
        let mut rejected_events = 0;
        let recent = wire
            .recent
            .into_iter()
            .filter_map(|raw| match serde_json::from_value(raw) {
                Ok(event) => Some(event),
                Err(_) => {
                    rejected_events += 1;
                    None
                }
            })
            .collect();
        let capabilities = wire
            .capabilities
            .map(|raw| serde_json::from_value(raw).unwrap_or_default());
        Ok(Self {
            recent,
            capabilities,
            rejected_events,
            replay_incomplete: wire.replay_incomplete,
        })
    }
}

fn replay_incomplete_flag<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<bool, D::Error> {
    // A malformed explicit diagnostic does not prove that replay is complete.
    Ok(Value::deserialize(deserializer)? != Value::Bool(false))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BridgeUpdate {
    Connection(BridgeConnection),
    Snapshot(BridgeSnapshot),
    Event(Box<Event>),
    /// Request or frame failure. Events after an invalid complete frame can
    /// still be delivered on the same stream.
    Warning(String),
}

impl BridgeUpdate {
    /// Apply activity to the model. The app owns connection presentation and
    /// chooses when to re-project with its wall clock.
    pub fn apply_to(self, store: &mut PresenceStore) {
        match self {
            Self::Snapshot(snapshot) => {
                store.apply_snapshot(snapshot.recent, snapshot.capabilities)
            }
            Self::Event(event) => store.apply_live(*event),
            Self::Connection(BridgeConnection::Connected) => store.begin_snapshot(),
            Self::Connection(_) | Self::Warning(_) => {}
        }
    }
}

#[derive(Debug, Error)]
pub enum BridgeError {
    #[error("invalid Agent Halo bridge options")]
    InvalidOptions,
    #[error("Agent Halo bridge HTTP request failed")]
    Http(#[from] reqwest::Error),
    #[error("Agent Halo bridge returned HTTP {0}")]
    Status(StatusCode),
    #[error("Agent Halo bridge request timed out")]
    Timeout,
    #[error("Agent Halo bridge snapshot was unavailable")]
    SnapshotUnavailable,
    #[error("Agent Halo bridge snapshot was too large")]
    SnapshotTooLarge,
    #[error("Agent Halo bridge snapshot was malformed")]
    SnapshotJson(#[from] serde_json::Error),
    #[error("Agent Halo bridge response was not an SSE stream")]
    InvalidStream,
    #[error("Agent Halo bridge SSE frame exceeded its size limit")]
    FrameTooLarge,
    #[error("Agent Halo bridge SSE stream ended")]
    StreamEnded,
}

#[derive(Debug, Clone)]
pub struct BridgeClient {
    client: Client,
    options: BridgeOptions,
}

impl BridgeClient {
    pub fn new(options: BridgeOptions) -> Result<Self, BridgeError> {
        if options.port == 0
            || options.request_timeout.is_zero()
            || options.reconnect_min.is_zero()
            || options.reconnect_min > options.reconnect_max
        {
            return Err(BridgeError::InvalidOptions);
        }
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(options.request_timeout)
            .build()?;
        Ok(Self { client, options })
    }

    /// Fetch a bounded snapshot from the canonical IPv4 loopback bridge.
    pub async fn snapshot(&self) -> Result<BridgeSnapshot, BridgeError> {
        time::timeout(self.options.request_timeout, async {
            let mut response = self.get("/snapshot", "application/json").await?;
            if response
                .content_length()
                .is_some_and(|length| length > MAX_SNAPSHOT_BYTES as u64)
            {
                return Err(BridgeError::SnapshotTooLarge);
            }
            let mut body = Vec::new();
            while let Some(chunk) = response.chunk().await? {
                if body.len() + chunk.len() > MAX_SNAPSHOT_BYTES {
                    return Err(BridgeError::SnapshotTooLarge);
                }
                body.extend_from_slice(&chunk);
            }
            BridgeSnapshot::decode(&body)
        })
        .await
        .map_err(|_| BridgeError::Timeout)?
    }

    /// Run on a Tokio runtime until the receiver closes or the task is canceled.
    /// A quiet stream is allowed to remain open because the bridge sends no heartbeat.
    pub async fn run(&self, updates: mpsc::Sender<BridgeUpdate>) {
        tokio::select! {
            _ = updates.closed() => {}
            _ = self.reconnect(&updates) => {}
        }
    }

    async fn reconnect(&self, updates: &mpsc::Sender<BridgeUpdate>) {
        let mut delay = self.options.reconnect_min;
        loop {
            if updates
                .send(BridgeUpdate::Connection(BridgeConnection::Connecting))
                .await
                .is_err()
            {
                return;
            }
            let result = self.open_stream().await;
            let connected_at = time::Instant::now();
            let error = match result {
                Ok(response) => {
                    if updates
                        .send(BridgeUpdate::Connection(BridgeConnection::Connected))
                        .await
                        .is_err()
                    {
                        return;
                    }
                    match self.read_stream(response, updates).await {
                        Ok(()) => return,
                        Err(error) => error,
                    }
                }
                Err(error) => error,
            };
            if updates
                .send(BridgeUpdate::Connection(BridgeConnection::Disconnected))
                .await
                .is_err()
                || updates
                    .send(BridgeUpdate::Warning(error.to_string()))
                    .await
                    .is_err()
            {
                return;
            }
            if connected_at.elapsed() >= self.options.reconnect_max {
                delay = self.options.reconnect_min;
            }
            time::sleep(delay).await;
            delay = delay.saturating_mul(2).min(self.options.reconnect_max);
        }
    }

    async fn get(&self, path: &str, accept: &str) -> Result<Response, BridgeError> {
        let response = self
            .client
            .get(format!("http://127.0.0.1:{}{path}", self.options.port))
            .header(header::ACCEPT, accept)
            .send()
            .await?;
        if response.status() != StatusCode::OK {
            return Err(BridgeError::Status(response.status()));
        }
        Ok(response)
    }

    async fn open_stream(&self) -> Result<Response, BridgeError> {
        let response = time::timeout(
            self.options.request_timeout,
            self.get("/events", "text/event-stream"),
        )
        .await
        .map_err(|_| BridgeError::Timeout)??;
        let mime = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .map(str::trim);
        if !mime.is_some_and(|mime| mime.eq_ignore_ascii_case("text/event-stream")) {
            return Err(BridgeError::InvalidStream);
        }
        Ok(response)
    }

    async fn read_stream(
        &self,
        mut response: Response,
        updates: &mpsc::Sender<BridgeUpdate>,
    ) -> Result<(), BridgeError> {
        let mut decoder = SseDecoder::default();
        let hydrate = self.hydrate(updates);
        tokio::pin!(hydrate);
        loop {
            tokio::select! {
                _ = &mut hydrate => return Ok(()),
                chunk = response.chunk() => {
                    let chunk = chunk?.ok_or(BridgeError::StreamEnded)?;
                    for frame in decoder.push(&chunk)? {
                        let update = match frame.event() {
                            Some(event) => BridgeUpdate::Event(Box::new(event)),
                            None => BridgeUpdate::Warning("Received malformed Agent Halo SSE event".into()),
                        };
                        if updates.send(update).await.is_err() {
                            return Ok(());
                        }
                    }
                }
            }
        }
    }

    async fn hydrate(&self, updates: &mpsc::Sender<BridgeUpdate>) {
        loop {
            match self.snapshot().await {
                Ok(snapshot) => {
                    if updates.send(BridgeUpdate::Snapshot(snapshot)).await.is_ok() {
                        pending::<()>().await;
                    }
                    return;
                }
                Err(error) => {
                    if updates
                        .send(BridgeUpdate::Warning(error.to_string()))
                        .await
                        .is_err()
                    {
                        return;
                    }
                    time::sleep(self.options.reconnect_max).await;
                }
            }
        }
    }
}

#[derive(Default)]
struct SseDecoder {
    line: Vec<u8>,
    event_name: Vec<u8>,
    data: Vec<u8>,
    after_cr: bool,
    saw_line: bool,
}

struct SseFrame {
    event_name: Vec<u8>,
    data: Vec<u8>,
}

impl SseFrame {
    fn event(&self) -> Option<Event> {
        let event: Event = serde_json::from_slice(&self.data).ok()?;
        (self.event_name.is_empty()
            || self.event_name == b"message"
            || self.event_name == event.event_type().as_str().as_bytes())
        .then_some(event)
    }
}

impl SseDecoder {
    fn push(&mut self, chunk: &[u8]) -> Result<Vec<SseFrame>, BridgeError> {
        let mut frames = Vec::new();
        for &byte in chunk {
            let after_cr = std::mem::replace(&mut self.after_cr, byte == b'\r');
            if byte == b'\n' && after_cr {
                continue;
            }
            if byte == b'\r' || byte == b'\n' {
                self.finish_line(&mut frames);
                self.line.clear();
            } else {
                self.line.push(byte);
            }
            if self.line.len() + self.data.len() + self.event_name.len() > MAX_SSE_FRAME_BYTES {
                return Err(BridgeError::FrameTooLarge);
            }
        }
        Ok(frames)
    }

    fn finish_line(&mut self, frames: &mut Vec<SseFrame>) {
        let line = if std::mem::replace(&mut self.saw_line, true) {
            &self.line
        } else {
            self.line
                .strip_prefix(b"\xef\xbb\xbf")
                .unwrap_or(&self.line)
        };
        if line.is_empty() {
            if let Some(last) = self.data.pop() {
                debug_assert_eq!(last, b'\n');
                frames.push(SseFrame {
                    event_name: std::mem::take(&mut self.event_name),
                    data: std::mem::take(&mut self.data),
                });
            }
            self.event_name.clear();
            return;
        }
        let colon = line
            .iter()
            .position(|byte| *byte == b':')
            .unwrap_or(line.len());
        let field = &line[..colon];
        let value = line.get(colon + 1..).unwrap_or_default();
        let value = value.strip_prefix(b" ").unwrap_or(value);
        match field {
            b"event" => {
                self.event_name.clear();
                self.event_name.extend_from_slice(value);
            }
            b"data" => {
                self.data.extend_from_slice(value);
                self.data.push(b'\n');
            }
            _ => {}
        }
    }
}
