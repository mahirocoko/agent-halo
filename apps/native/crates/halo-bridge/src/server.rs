use crate::{
    BridgeConfig,
    config::private_options,
    privacy::sanitize_question_event,
    scope::{HookSignal, Scope, Tracker, normalize_ingest, timestamp},
};
use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited, StreamBody, combinators::UnsyncBoxBody};
use hyper::{
    Method, Request, Response, StatusCode,
    body::{Frame, Incoming},
    header::{self, HeaderMap},
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::{TokioIo, TokioTimer};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    convert::Infallible,
    fs::{self, File},
    future::Future,
    io::{self, Read, Seek, SeekFrom, Write},
    net::SocketAddrV4,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;
use tokio::{
    net::TcpListener,
    sync::{broadcast, watch},
    task::JoinSet,
};

pub(crate) const MAX_BODY_UNITS: usize = 16_384;
const MAX_BODY_BYTES: usize = MAX_BODY_UNITS * 3;
const MAX_RECENT: usize = 500;
const MAX_CONNECTIONS: usize = 256;
const TOKEN_HEADER: &str = "x-agent-halo-token";

type Body = UnsyncBoxBody<Bytes, Infallible>;
type HttpResponse = Response<Body>;

/// A bound standalone bridge. Binding is exclusive and only on IPv4 loopback.
/// Use port 0 for an OS-assigned standalone port, then read `address()`.
pub struct Bridge {
    listener: TcpListener,
    address: SocketAddrV4,
    shared: Arc<Shared>,
}

struct Shared {
    token: Option<String>,
    capabilities: Value,
    events: broadcast::Sender<Bytes>,
    shutdown: watch::Sender<bool>,
    store: Mutex<Store>,
}

struct Store {
    log: File,
    recent: VecDeque<Value>,
    replay_incomplete: bool,
    tracker: Tracker,
    interrupted_append: bool,
}

impl Bridge {
    pub async fn bind(config: BridgeConfig) -> io::Result<Self> {
        // Acquire the port before touching either shared local file.
        let listener = TcpListener::bind(config.address()).await?;
        let std::net::SocketAddr::V4(address) = listener.local_addr()? else {
            return Err(io::Error::other("unexpected non-IPv4 bridge address"));
        };
        let token = config.create_token()?;
        if let Some(dir) = config
            .log_file
            .parent()
            .filter(|dir| !dir.as_os_str().is_empty())
        {
            fs::create_dir_all(dir)?;
        }
        let mut log = private_options()
            .append(true)
            .read(true)
            .create(true)
            .open(&config.log_file)?;
        let (recent, replay_incomplete) = read_tail(&mut log)?;
        // Seal an unterminated line from an interrupted legacy append before
        // writing bridge_ready. Recovery still ignores invalid JSON rows.
        seal_log_tail(&mut log)?;
        let bridge = Self {
            listener,
            address,
            shared: Arc::new(Shared {
                token,
                capabilities: json!({
                    "events": {"lifecycle": true, "turns": true, "tools": true, "compact": true, "llm": true},
                    "endpoints": {"health": true, "snapshot": true, "sse": true, "hookStop": true, "hookAttention": true, "ingest": true},
                    "sessionActions": {"focusTerminal": false, "endSession": false, "dismissEnded": true},
                }),
                events: broadcast::channel(128).0,
                shutdown: watch::channel(false).0,
                store: Mutex::new(Store {
                    log,
                    recent,
                    replay_incomplete,
                    tracker: Tracker::default(),
                    interrupted_append: false,
                }),
            }),
        };
        let ready = Scope::default().event(
            "bridge_ready",
            json!({
                "port": address.port(),
                "logFile": config.log_file.to_string_lossy(),
                "ssePath": "/events",
                "healthPath": "/health",
            }),
        );
        bridge
            .shared
            .with_store(|store| store.emit(&bridge.shared.events, ready, Instant::now()))?;
        Ok(bridge)
    }

    pub fn address(&self) -> SocketAddrV4 {
        self.address
    }

    /// Serve until shutdown completes, then close all owned connections, including SSE.
    pub async fn serve(self, shutdown: impl Future<Output = ()>) -> io::Result<()> {
        tokio::pin!(shutdown);
        let mut connections = JoinSet::new();
        loop {
            tokio::select! {
                biased;
                _ = &mut shutdown => break,
                _ = connections.join_next(), if !connections.is_empty() => (),
                accepted = self.listener.accept() => {
                    let (stream, _) = accepted?;
                    if connections.len() >= MAX_CONNECTIONS {
                        continue;
                    }
                    let shared = Arc::clone(&self.shared);
                    let mut shutdown = shared.shutdown.subscribe();
                    connections.spawn(async move {
                        let service = service_fn(move |req| {
                            let shared = Arc::clone(&shared);
                            async move {
                                let mut response = shared.route(req).await;
                                apply_cors(response.headers_mut());
                                Ok::<_, Infallible>(response)
                            }
                        });
                        let connection = http1::Builder::new()
                            .timer(TokioTimer::new())
                            .header_read_timeout(Duration::from_secs(5))
                            .serve_connection(TokioIo::new(stream), service);
                        tokio::pin!(connection);
                        tokio::select! {
                            _ = async { let _ = shutdown.wait_for(|stopping| *stopping).await; } => {
                                connection.as_mut().graceful_shutdown();
                                let _ = connection.await;
                            }
                            _ = &mut connection => {}
                        }
                    });
                }
            }
        }
        drop(self.listener);
        self.shared.shutdown.send_replace(true);
        let _ = tokio::time::timeout(Duration::from_millis(200), async {
            while connections.join_next().await.is_some() {}
        })
        .await;
        connections.shutdown().await;
        Ok(())
    }
}

impl Shared {
    fn with_store<T>(&self, apply: impl FnOnce(&mut Store) -> io::Result<T>) -> io::Result<T> {
        let mut store = self
            .store
            .lock()
            .map_err(|_| io::Error::other("bridge store unavailable"))?;
        apply(&mut store)
    }

    async fn route(&self, req: Request<Incoming>) -> HttpResponse {
        if req.method() == Method::OPTIONS {
            return Response::builder()
                .status(StatusCode::NO_CONTENT)
                .body(Full::new(Bytes::new()).boxed_unsync())
                .expect("valid OPTIONS response");
        }
        let path = req.uri().path_and_query().map(|part| part.as_str());
        match (req.method(), path) {
            (&Method::POST, Some("/ingest")) => self.ingest(req).await,
            (&Method::POST, Some("/hook/stop")) => self.hook(req, HookSignal::Stop).await,
            (&Method::POST, Some("/hook/attention")) => self.hook(req, HookSignal::Attention).await,
            (_, Some("/health")) => json_response(
                StatusCode::OK,
                json!({
                    "ok": true, "name": "agent-halo", "version": 2, "mode": "standalone",
                    "clients": self.events.receiver_count(), "capabilities": self.capabilities,
                }),
            ),
            (_, Some("/snapshot")) => match self.with_store(|store| {
                let mut response = json!({
                    "ok": true, "recent": store.recent, "capabilities": self.capabilities,
                });
                if store.replay_incomplete {
                    response["replayIncomplete"] = Value::Bool(true);
                }
                Ok(response)
            }) {
                Ok(snapshot) => json_response(StatusCode::OK, snapshot),
                Err(_) => log_error(),
            },
            (_, Some("/events")) => self.sse(),
            _ => error(StatusCode::NOT_FOUND, "not_found"),
        }
    }

    async fn ingest(&self, req: Request<Incoming>) -> HttpResponse {
        let trusted = self.token.as_ref().is_some_and(|expected| {
            let mut headers = req.headers().get_all(TOKEN_HEADER).iter();
            let token = headers.next();
            headers.next().is_none()
                && token
                    .is_some_and(|value| bool::from(expected.as_bytes().ct_eq(value.as_bytes())))
        });
        let mut event = match read_body(req.into_body()).await {
            Ok(event) => event,
            Err(response) => return response,
        };
        if !valid_event(&event) {
            return error(StatusCode::BAD_REQUEST, "invalid_event");
        }
        if !trusted {
            event["runtime"] = Value::Null;
        }
        normalize_ingest(&mut event);
        let kind = event["type"].clone();
        match self.with_store(|store| store.emit(&self.events, event, Instant::now())) {
            Ok(()) => json_response(
                StatusCode::ACCEPTED,
                json!({"ok": true, "type": kind, "runtimeTrusted": trusted}),
            ),
            Err(_) => log_error(),
        }
    }

    async fn hook(&self, req: Request<Incoming>, signal: HookSignal) -> HttpResponse {
        let data = match read_body(req.into_body()).await {
            Ok(data) => data,
            Err(response) => return response,
        };
        match self.with_store(|store| {
            let now = Instant::now();
            if let Some(event) = store.tracker.relay(signal, &data, now) {
                store.emit(&self.events, event, now)?;
                if let Some(delivered) = store.recent.back() {
                    store.tracker.record_delivery(signal, &data, delivered, now);
                }
            }
            Ok(())
        }) {
            Ok(()) => json_response(
                StatusCode::ACCEPTED,
                json!({"ok": true, "type": signal.kind()}),
            ),
            Err(_) => log_error(),
        }
    }

    fn sse(&self) -> HttpResponse {
        let hello = Bytes::from(format!(
            ": agent-halo standalone bridge connected {}\n\n",
            timestamp()
        ));
        let events = self.events.subscribe();
        let shutdown = self.shutdown.subscribe();
        let stream = futures_util::stream::unfold(
            (Some(hello), events, shutdown),
            |(hello, mut events, mut shutdown)| async {
                // The renderer hydrates again on reconnect. Disconnect a slow reader
                // if it falls behind instead of silently dropping activity frames.
                let bytes = match hello {
                    Some(hello) => hello,
                    None => tokio::select! {
                        biased;
                        _ = shutdown.wait_for(|stopping| *stopping) => return None,
                        bytes = events.recv() => bytes.ok()?,
                    },
                };
                Some((Ok(Frame::data(bytes)), (None, events, shutdown)))
            },
        );
        Response::builder()
            .header(header::CONTENT_TYPE, "text/event-stream; charset=utf-8")
            .header(header::CACHE_CONTROL, "no-cache, no-transform")
            .header(header::CONNECTION, "keep-alive")
            .header("x-accel-buffering", "no")
            .body(StreamBody::new(stream).boxed_unsync())
            .expect("valid SSE response")
    }
}

impl Store {
    fn emit(
        &mut self,
        events: &broadcast::Sender<Bytes>,
        mut event: Value,
        now: Instant,
    ) -> io::Result<()> {
        sanitize_question_event(&mut event);
        let serialized = event.to_string();
        if self.interrupted_append {
            seal_log_tail(&mut self.log)?;
        }
        self.interrupted_append = true;
        self.log.write_all(format!("{serialized}\n").as_bytes())?;
        self.interrupted_append = false;
        let kind = event["type"].as_str().expect("valid event");
        let _ = events.send(Bytes::from(format!(
            "event: {kind}\ndata: {serialized}\n\n"
        )));
        self.tracker.remember(&event, now);
        if self.recent.len() == MAX_RECENT {
            self.recent.pop_front();
        }
        self.recent.push_back(event);
        self.replay_incomplete |= self.recent.len() == MAX_RECENT;
        Ok(())
    }
}

fn valid_event(event: &Value) -> bool {
    event["id"].is_string()
        && event["type"]
            .as_str()
            .is_some_and(|kind| !kind.contains(['\r', '\n', '\0']))
}

fn seal_log_tail(log: &mut File) -> io::Result<()> {
    if log.metadata()?.len() > 0 {
        log.seek(SeekFrom::End(-1))?;
        let mut byte = [0];
        log.read_exact(&mut byte)?;
        if byte != *b"\n" {
            log.write_all(b"\n")?;
        }
    }
    Ok(())
}

fn read_tail(log: &mut File) -> io::Result<(VecDeque<Value>, bool)> {
    // Only read enough of the log to recover the newest 500 physical lines.
    // Bound startup work even when a corrupt log contains a huge line.
    const BLOCK: usize = 8192;
    const MAX_TAIL_BYTES: u64 = (MAX_RECENT * (MAX_BODY_BYTES + 1)) as u64;
    let end = log.metadata()?.len();
    let start = end.saturating_sub(MAX_TAIL_BYTES);
    let mut position = end;
    let mut newlines = 0;
    let mut blocks = Vec::new();
    while position > start && newlines <= MAX_RECENT {
        let size = (position - start).min(BLOCK as u64) as usize;
        position -= size as u64;
        log.seek(SeekFrom::Start(position))?;
        let mut block = vec![0; size];
        log.read_exact(&mut block)?;
        newlines += block.iter().filter(|&&byte| byte == b'\n').count();
        blocks.push(block);
    }
    let tail: Vec<u8> = blocks.into_iter().rev().flatten().collect();
    let mut incomplete = position != 0 || newlines > MAX_RECENT;
    let tail = tail.trim_ascii_end();
    // If the scan started inside a line, do not decode its suffix as a row.
    let tail = if position != 0 {
        tail.splitn(2, |&byte| byte == b'\n')
            .nth(1)
            .unwrap_or_default()
    } else {
        tail
    };
    let mut recent = VecDeque::with_capacity(MAX_RECENT);
    if tail.is_empty() {
        return Ok((recent, incomplete || end != 0));
    }
    for line in tail.rsplit(|&byte| byte == b'\n').take(MAX_RECENT) {
        if let Ok(mut event) = serde_json::from_slice::<Value>(line)
            && valid_event(&event)
        {
            sanitize_question_event(&mut event);
            recent.push_front(event);
        } else {
            incomplete = true;
        }
    }
    Ok((recent, incomplete))
}

async fn read_body(body: Incoming) -> Result<Value, HttpResponse> {
    let bytes = tokio::time::timeout(
        Duration::from_secs(2),
        Limited::new(body, MAX_BODY_BYTES).collect(),
    )
    .await
    .map_err(|_| error(StatusCode::REQUEST_TIMEOUT, "body_timeout"))?
    .map_err(|failure| {
        if failure.is::<http_body_util::LengthLimitError>() {
            error(StatusCode::PAYLOAD_TOO_LARGE, "body_too_large")
        } else {
            error(StatusCode::BAD_REQUEST, "invalid_body")
        }
    })?
    .to_bytes();
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return Err(error(StatusCode::BAD_REQUEST, "invalid_body"));
    };
    if text.encode_utf16().count() > MAX_BODY_UNITS {
        return Err(error(StatusCode::PAYLOAD_TOO_LARGE, "body_too_large"));
    }
    // Keep legacy empty/malformed-body fallback for hook POSTs.
    Ok(serde_json::from_str(text).unwrap_or_default())
}

fn apply_cors(headers: &mut HeaderMap) {
    headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*".parse().unwrap());
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        "GET, POST, OPTIONS".parse().unwrap(),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        "content-type, accept, x-agent-halo-token".parse().unwrap(),
    );
}

fn json_response(status: StatusCode, value: Value) -> HttpResponse {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
        .body(Full::new(Bytes::from(value.to_string())).boxed_unsync())
        .expect("valid JSON response")
}

fn error(status: StatusCode, code: &str) -> HttpResponse {
    json_response(status, json!({"ok": false, "error": code}))
}

fn log_error() -> HttpResponse {
    error(StatusCode::INTERNAL_SERVER_ERROR, "log_unavailable")
}
