use std::time::Duration;

use halo_core::{
    BridgeClient, BridgeOptions, BridgeUpdate, PresenceStore,
    bridge::{BridgeConnection, BridgeError},
    presence::{PresenceStatus, SessionStatus},
};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::{mpsc, oneshot},
    time::{sleep, timeout},
};

fn turn(id: &str, second: u8, completed: bool) -> Value {
    let (kind, data) = if completed {
        (
            "turn_complete",
            json!({"hookEventName": "Stop", "source": "hook"}),
        )
    } else {
        ("turn_start", json!({"inputCount": 1}))
    };
    json!({
        "version": 2, "id": id, "type": kind, "timestamp": format!("2026-10-01T10:00:{second:02}.000Z"),
        "agentId": "fixture", "conversationId": "test", "cwd": "/work/test", "data": data
    })
}

async fn accept(listener: &TcpListener, path: &str) -> TcpStream {
    let (mut stream, _) = listener.accept().await.unwrap();
    let mut request = Vec::new();
    while !request.ends_with(b"\r\n\r\n") {
        request.push(stream.read_u8().await.unwrap());
        assert!(request.len() < 8192);
    }
    assert!(
        String::from_utf8(request)
            .unwrap()
            .starts_with(&format!("GET {path} HTTP/1.1\r\n"))
    );
    stream
}

async fn open_sse(stream: &mut TcpStream) {
    stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream; charset=utf-8\r\nTransfer-Encoding: chunked\r\n\r\n").await.unwrap();
    send_chunk(stream, b": agent-halo bridge connected\n\n").await;
}

async fn send_chunk(stream: &mut TcpStream, bytes: &[u8]) {
    stream
        .write_all(format!("{:x}\r\n", bytes.len()).as_bytes())
        .await
        .unwrap();
    stream.write_all(bytes).await.unwrap();
    stream.write_all(b"\r\n").await.unwrap();
}

async fn send_event(stream: &mut TcpStream, value: Value) {
    // The newline between the data lines becomes JSON whitespace.
    let wire = format!(
        "event: {}\r\ndata: {{\r\ndata: {}\r\n\r\n",
        value["type"].as_str().unwrap(),
        &value.to_string()[1..]
    );
    let split = wire.find('\n').unwrap();
    send_chunk(stream, &wire.as_bytes()[..split]).await;
    send_chunk(stream, &wire.as_bytes()[split..]).await;
}

async fn send_snapshot(stream: &mut TcpStream, recent: Vec<Value>) {
    let body = json!({"ok": true, "recent": recent, "capabilities": {
        "events": {"turns": true}
    }})
    .to_string();
    stream.write_all(format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len(),
    ).as_bytes()).await.unwrap();
    stream.shutdown().await.unwrap();
}

fn reader_for(listener: &TcpListener) -> BridgeClient {
    BridgeClient::new(BridgeOptions {
        port: listener.local_addr().unwrap().port(),
        request_timeout: Duration::from_secs(1),
        reconnect_min: Duration::from_millis(10),
        reconnect_max: Duration::from_millis(50),
    })
    .unwrap()
}

async fn next(updates: &mut mpsc::Receiver<BridgeUpdate>) -> BridgeUpdate {
    timeout(Duration::from_secs(3), updates.recv())
        .await
        .expect("timely bridge update")
        .expect("open update channel")
}

async fn receive_until(
    updates: &mut mpsc::Receiver<BridgeUpdate>,
    store: &mut PresenceStore,
    expected: impl Fn(&BridgeUpdate) -> bool,
) {
    timeout(Duration::from_secs(3), async {
        loop {
            let update = next(updates).await;
            let found = expected(&update);
            update.apply_to(store);
            if found {
                return;
            }
        }
    })
    .await
    .expect("matching bridge update");
}

#[tokio::test]
async fn delayed_snapshot_never_rewinds_sse_and_reconnect_backfills() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client = reader_for(&listener);
    let (send, mut receive) = mpsc::channel(16);
    let reader = tokio::spawn(async move { client.run(send).await });
    let (permit_snapshot, snapshot_permit) = oneshot::channel();
    let (terminate_stream, stream_close) = oneshot::channel();
    let (resume_stream, stream_resume) = oneshot::channel();
    let (finish_server, server_finish) = oneshot::channel();
    let server = tokio::spawn(async move {
        let mut sse = accept(&listener, "/events").await;
        open_sse(&mut sse).await;
        let mut snapshot = accept(&listener, "/snapshot").await;
        send_event(&mut sse, turn("first-live-completion", 10, true)).await;
        snapshot_permit.await.unwrap();
        send_snapshot(
            &mut snapshot,
            vec![
                turn("initial-history", 5, false),
                turn("equal-old", 10, false),
            ],
        )
        .await;
        stream_close.await.unwrap();
        sse.write_all(b"0\r\n\r\n").await.unwrap();
        drop(sse);

        let mut sse = accept(&listener, "/events").await;
        open_sse(&mut sse).await;
        let mut snapshot = accept(&listener, "/snapshot").await;
        send_snapshot(
            &mut snapshot,
            vec![
                turn("initial-history", 5, false),
                turn("equal-old", 10, false),
                turn("first-live-completion", 10, true),
                turn("missed-during-reconnect", 11, true),
            ],
        )
        .await;
        stream_resume.await.unwrap();
        send_chunk(&mut sse, b"event: turn_start\ndata: malformed\n\n").await;
        send_event(&mut sse, turn("out-of-order-live", 8, false)).await;
        send_event(&mut sse, turn("new-live-turn", 12, false)).await;
        server_finish.await.unwrap();
    });

    let mut store = PresenceStore::new();
    assert_eq!(
        next(&mut receive).await,
        BridgeUpdate::Connection(BridgeConnection::Connecting)
    );
    assert_eq!(
        next(&mut receive).await,
        BridgeUpdate::Connection(BridgeConnection::Connected)
    );
    let update = next(&mut receive).await;
    assert!(matches!(&update, BridgeUpdate::Event(event) if event.id == "first-live-completion"));
    update.apply_to(&mut store);
    assert_eq!(store.presence().status, PresenceStatus::Closed);
    permit_snapshot.send(()).unwrap();
    receive_until(&mut receive, &mut store, |update| {
        matches!(update, BridgeUpdate::Snapshot(_))
    })
    .await;
    assert_eq!(store.presence().status, PresenceStatus::Closed);
    assert_eq!(store.recent_events().count(), 1);
    assert_eq!(store.session_activity("test").count(), 3);
    assert!(store.capabilities().events.turns);
    terminate_stream.send(()).unwrap();
    receive_until(&mut receive, &mut store, |update| {
        *update == BridgeUpdate::Connection(BridgeConnection::Disconnected)
    })
    .await;
    receive_until(&mut receive, &mut store, |update| {
        *update == BridgeUpdate::Connection(BridgeConnection::Connected)
    })
    .await;
    receive_until(&mut receive, &mut store, |update| {
        matches!(update, BridgeUpdate::Snapshot(_))
    })
    .await;
    assert_eq!(
        store.recent_events().next().unwrap().id,
        "missed-during-reconnect"
    );
    resume_stream.send(()).unwrap();
    let mut saw_reordered = false;
    let mut saw_new_live = false;
    let mut saw_malformed = false;
    for _ in 0..3 {
        let update = next(&mut receive).await;
        saw_reordered |=
            matches!(&update, BridgeUpdate::Event(event) if event.id == "out-of-order-live");
        saw_new_live |=
            matches!(&update, BridgeUpdate::Event(event) if event.id == "new-live-turn");
        saw_malformed |=
            matches!(&update, BridgeUpdate::Warning(message) if message.contains("malformed"));
        update.apply_to(&mut store);
    }
    assert!(saw_reordered && saw_new_live && saw_malformed);
    assert_eq!(store.presence().status, PresenceStatus::Thinking);
    assert_eq!(
        store
            .project(store.presence().last_event_at_ms.unwrap(), None)
            .sessions[0]
            .status,
        SessionStatus::Working
    );
    assert_eq!(
        store
            .recent_events()
            .map(|event| event.id.as_str())
            .collect::<Vec<_>>(),
        [
            "new-live-turn",
            "missed-during-reconnect",
            "first-live-completion",
            "equal-old",
            "out-of-order-live",
            "initial-history"
        ]
    );
    drop(receive);
    timeout(Duration::from_secs(1), reader)
        .await
        .unwrap()
        .unwrap();
    finish_server.send(()).unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn quiet_stream_stays_open_after_header_timeout_and_snapshot_retries() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client = BridgeClient::new(BridgeOptions {
        request_timeout: Duration::from_millis(250),
        port: listener.local_addr().unwrap().port(),
        reconnect_min: Duration::from_millis(10),
        reconnect_max: Duration::from_millis(40),
    })
    .unwrap();
    let (send, mut receive) = mpsc::channel(8);
    let reader = tokio::spawn(async move { client.run(send).await });
    let server = tokio::spawn(async move {
        let mut sse = accept(&listener, "/events").await;
        open_sse(&mut sse).await;
        let mut first = accept(&listener, "/snapshot").await;
        first.write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await.unwrap();
        let mut retry = accept(&listener, "/snapshot").await;
        send_snapshot(&mut retry, vec![]).await;
        sleep(Duration::from_millis(350)).await;
        send_event(&mut sse, turn("after-idle", 1, false)).await;
    });
    assert_eq!(
        next(&mut receive).await,
        BridgeUpdate::Connection(BridgeConnection::Connecting)
    );
    assert_eq!(
        next(&mut receive).await,
        BridgeUpdate::Connection(BridgeConnection::Connected)
    );
    assert!(
        matches!(next(&mut receive).await, BridgeUpdate::Warning(warning) if warning.contains("503"))
    );
    assert!(matches!(
        next(&mut receive).await,
        BridgeUpdate::Snapshot(_)
    ));
    assert!(
        matches!(next(&mut receive).await, BridgeUpdate::Event(event) if event.id == "after-idle")
    );
    drop(receive);
    timeout(Duration::from_secs(1), reader)
        .await
        .unwrap()
        .unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn loopback_transport_rejects_redirects() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client = reader_for(&listener);
    let server = tokio::spawn(async move {
        let mut stream = accept(&listener, "/snapshot").await;
        stream
            .write_all(
                b"HTTP/1.1 302 Found\r\nLocation: http://192.0.2.1/\r\nContent-Length: 0\r\n\r\n",
            )
            .await
            .unwrap();
    });
    assert!(
        matches!(client.snapshot().await, Err(BridgeError::Status(status)) if status.as_u16() == 302)
    );
    server.await.unwrap();
}
