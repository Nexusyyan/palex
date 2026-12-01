//! End-to-end integration tests for `palex-sync` over real local TCP HTTP/WS servers.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use http::StatusCode;
use palex_protocol::{ClientFrame, ClipItem, ClipKind, DevicePlatform, MAX_BLOB_BYTES, ServerFrame};
use palex_sync::{
    RelayBlobClient, RemoteEventApplier, SyncClient, SyncConfig, SyncError, SyncEvent,
    SyncStateStore, SyncStatus, sha256_hex,
};
use tempfile::tempdir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Mutex, mpsc};
use tokio_tungstenite::accept_hdr_async;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::protocol::Message;

fn make_text_item(id: &str, device_id: &str, seq: u64, text: &str, deleted: bool) -> ClipItem {
    ClipItem {
        id: id.to_string(),
        seq,
        origin_device_id: device_id.to_string(),
        origin_platform: DevicePlatform::Macos,
        created_at_ms: 1_795_755_000_000,
        kind: ClipKind::Text,
        mime: "text/plain".to_string(),
        sha256: sha256_hex(text.as_bytes()),
        byte_size: text.len() as u64,
        inline_text: if deleted {
            None
        } else {
            Some(text.to_string())
        },
        thumb_webp_b64: None,
        blob_sha256: None,
        ttl_expires_at_ms: 1_796_359_800_000,
        deleted,
    }
}

struct MockHttpState {
    expected_token: String,
    blobs: Mutex<HashMap<String, Vec<u8>>>,
    head_count: AtomicUsize,
    put_count: AtomicUsize,
    corrupt_digest: Mutex<Option<String>>,
    oversized_digest: Mutex<Option<String>>,
    latest_seq: AtomicU64,
    connected_devices: AtomicUsize,
}

async fn spawn_mock_http_server(token: &str) -> (String, Arc<MockHttpState>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind http");
    let addr = listener.local_addr().expect("local addr");
    let state = Arc::new(MockHttpState {
        expected_token: token.to_string(),
        blobs: Mutex::new(HashMap::new()),
        head_count: AtomicUsize::new(0),
        put_count: AtomicUsize::new(0),
        corrupt_digest: Mutex::new(None),
        oversized_digest: Mutex::new(None),
        latest_seq: AtomicU64::new(42),
        connected_devices: AtomicUsize::new(3),
    });

    let server_state = Arc::clone(&state);
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let st = Arc::clone(&server_state);
            tokio::spawn(async move {
                let _ = handle_http_conn(stream, st).await;
            });
        }
    });

    (format!("http://{addr}"), state)
}

async fn handle_http_conn(mut stream: TcpStream, state: Arc<MockHttpState>) -> std::io::Result<()> {
    let mut raw = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            return Ok(());
        }
        raw.extend_from_slice(&chunk[..n]);
        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
    };

    let header_text = String::from_utf8_lossy(&raw[..header_end]).to_string();
    let mut lines = header_text.split("\r\n");
    let request_line = lines.next().unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let path = parts.next().unwrap_or("");

    let mut content_length: usize = 0;
    let mut auth_header: Option<String> = None;
    for line in lines {
        if let Some((name, val)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                content_length = val.trim().parse().unwrap_or(0);
            } else if name.eq_ignore_ascii_case("authorization") {
                auth_header = Some(val.trim().to_string());
            }
        }
    }

    let mut body = raw[header_end..].to_vec();
    while body.len() < content_length {
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..n]);
    }
    body.truncate(content_length);

    if method == "GET" && path == "/health" {
        let payload = format!(
            r#"{{"status":"ok","version":"0.1.0-test","latest_seq":{},"connected_devices":{}}}"#,
            state.latest_seq.load(Ordering::Relaxed),
            state.connected_devices.load(Ordering::Relaxed),
        );
        return write_http_response(&mut stream, 200, "application/json", payload.as_bytes()).await;
    }

    let expected_auth = format!("Bearer {}", state.expected_token);
    if auth_header.as_deref() != Some(expected_auth.as_str()) {
        let payload = br#"{"code":"unauthorized","message":"invalid bearer token"}"#;
        return write_http_response(&mut stream, 401, "application/json", payload).await;
    }

    if let Some(sha) = path.strip_prefix("/v1/blobs/") {
        match method {
            "HEAD" => {
                state.head_count.fetch_add(1, Ordering::SeqCst);
                let blobs = state.blobs.lock().await;
                if let Some(existing) = blobs.get(sha) {
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nETag: \"{}\"\r\nConnection: close\r\n\r\n",
                        existing.len(),
                        sha
                    );
                    return stream.write_all(resp.as_bytes()).await;
                }
                let resp = "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                return stream.write_all(resp.as_bytes()).await;
            }
            "PUT" => {
                state.put_count.fetch_add(1, Ordering::SeqCst);
                let len = body.len() as u64;
                state.blobs.lock().await.insert(sha.to_string(), body);
                let payload = format!(r#"{{"sha256":"{sha}","byte_size":{len}}}"#);
                return write_http_response(
                    &mut stream,
                    200,
                    "application/json",
                    payload.as_bytes(),
                )
                .await;
            }
            "GET" => {
                if state.oversized_digest.lock().await.as_deref() == Some(sha) {
                    let fake_len = MAX_BLOB_BYTES + 1024;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {fake_len}\r\nConnection: close\r\n\r\n"
                    );
                    return stream.write_all(resp.as_bytes()).await;
                }
                if state.corrupt_digest.lock().await.as_deref() == Some(sha) {
                    return write_http_response(
                        &mut stream,
                        200,
                        "application/octet-stream",
                        b"corrupted-payload-bytes",
                    )
                    .await;
                }
                let blobs = state.blobs.lock().await;
                if let Some(bytes) = blobs.get(sha) {
                    return write_http_response(
                        &mut stream,
                        200,
                        "application/octet-stream",
                        bytes,
                    )
                    .await;
                }
                let payload = br#"{"code":"not_found","message":"blob missing"}"#;
                return write_http_response(&mut stream, 404, "application/json", payload).await;
            }
            _ => {}
        }
    }

    write_http_response(&mut stream, 404, "text/plain", b"not found").await
}

async fn write_http_response(
    stream: &mut TcpStream,
    status: u16,
    content_type: &str,
    body: &[u8],
) -> std::io::Result<()> {
    let reason = match status {
        200 => "OK",
        401 => "Unauthorized",
        404 => "Not Found",
        _ => "Error",
    };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(body).await?;
    stream.flush().await
}

#[tokio::test]
async fn blob_client_upload_dedup_fetch_integrity_and_test_connection() {
    let token = "tok-blob-secret-123";
    let (base_url, state) = spawn_mock_http_server(token).await;

    let cfg = SyncConfig::new(&base_url, token, "mac-1", DevicePlatform::Macos);
    let client = RelayBlobClient::new(&cfg).expect("blob client");
    assert!(!format!("{client:?}").contains(token));

    // test_connection succeeds with valid token.
    let report = client.test_connection().await.expect("test_connection ok");
    assert_eq!(report.status, "ok");
    assert_eq!(report.version, "0.1.0-test");
    assert_eq!(report.latest_seq, 42);
    assert_eq!(report.connected_devices, 3);

    // test_connection fails with Unauthorized on bad token without leaking token.
    let bad_token = "wrong-secret-token-xyz";
    let bad_cfg = SyncConfig::new(&base_url, bad_token, "mac-1", DevicePlatform::Macos);
    let bad_client = RelayBlobClient::new(&bad_cfg).expect("bad client");
    let err = bad_client
        .test_connection()
        .await
        .expect_err("expected unauthorized");
    assert!(matches!(err, SyncError::Unauthorized(_)));
    assert!(!err.to_string().contains(bad_token));

    // Upload new blob -> HEAD (404) + PUT (200).
    let payload = b"hello lazy webp blob bytes";
    let digest = sha256_hex(payload);
    assert!(!client.blob_exists(&digest).await.expect("head missing"));

    let first = client
        .upload_blob(&digest, payload, "image/webp")
        .await
        .expect("first upload");
    assert_eq!(first.sha256, digest);
    assert_eq!(first.byte_size, payload.len() as u64);
    assert!(!first.already_existed);
    assert_eq!(state.put_count.load(Ordering::SeqCst), 1);

    // Second upload hits HEAD (200) and skips PUT.
    let second = client
        .upload_blob(&digest, payload, "image/webp")
        .await
        .expect("second upload skip");
    assert!(second.already_existed);
    assert_eq!(state.put_count.load(Ordering::SeqCst), 1);

    // Fetch returns verified bytes.
    let downloaded = client.fetch_blob(&digest).await.expect("fetch blob");
    assert_eq!(downloaded, payload);

    // Missing blob returns BlobNotFound.
    let missing_digest = sha256_hex(b"not-uploaded");
    assert!(matches!(
        client.fetch_blob(&missing_digest).await,
        Err(SyncError::BlobNotFound { .. })
    ));

    // Local digest mismatch fails before hitting server.
    let wrong_digest = sha256_hex(b"different");
    assert!(matches!(
        client.upload_blob(&wrong_digest, payload, "image/webp").await,
        Err(SyncError::DigestMismatch { .. })
    ));
    assert_eq!(state.put_count.load(Ordering::SeqCst), 1);

    // Corrupted download fails SHA-256 verification.
    let corrupt_target = sha256_hex(b"expected-clean-content");
    *state.corrupt_digest.lock().await = Some(corrupt_target.clone());
    assert!(matches!(
        client.fetch_blob(&corrupt_target).await,
        Err(SyncError::DigestMismatch { .. })
    ));

    // Oversized Content-Length download is rejected before buffering.
    let oversized_target = sha256_hex(b"huge-content");
    *state.oversized_digest.lock().await = Some(oversized_target.clone());
    assert!(matches!(
        client.fetch_blob(&oversized_target).await,
        Err(SyncError::BlobTooLarge { .. })
    ));

    // Client-side upload cap enforcement (> MAX_BLOB_BYTES).
    let too_big = vec![0u8; (MAX_BLOB_BYTES as usize) + 1];
    let too_big_digest = "b".repeat(64);
    assert!(matches!(
        client
            .upload_blob(&too_big_digest, &too_big, "application/octet-stream")
            .await,
        Err(SyncError::BlobTooLarge { .. })
    ));
}

async fn next_event(rx: &mut mpsc::UnboundedReceiver<SyncEvent>) -> SyncEvent {
    tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("timed out waiting for SyncEvent")
        .expect("SyncEvent channel closed")
}

async fn recv_until<F>(rx: &mut mpsc::UnboundedReceiver<SyncEvent>, mut predicate: F) -> SyncEvent
where
    F: FnMut(&SyncEvent) -> bool,
{
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(!remaining.is_zero(), "timed out waiting for matching SyncEvent");
        let evt = tokio::time::timeout(remaining, rx.recv())
            .await
            .expect("event timeout")
            .expect("event channel closed");
        if predicate(&evt) {
            return evt;
        }
    }
}

#[allow(clippy::result_large_err)]
async fn accept_with_bearer(
    stream: TcpStream,
    expected_token: Option<&str>,
) -> Result<
    tokio_tungstenite::WebSocketStream<TcpStream>,
    tokio_tungstenite::tungstenite::Error,
> {
    let expected = expected_token.map(|t| format!("Bearer {t}"));
    accept_hdr_async(stream, move |req: &Request, resp: Response| {
        if let Some(ref expected_header) = expected {
            let actual = req
                .headers()
                .get("authorization")
                .and_then(|v| v.to_str().ok());
            if actual == Some(expected_header.as_str()) {
                return Ok(resp);
            }
        }
        let err: ErrorResponse = http::Response::builder()
            .status(StatusCode::UNAUTHORIZED)
            .body(Some(
                r#"{"code":"unauthorized","message":"token rejected"}"#.to_string(),
            ))
            .expect("401 response");
        Err(err)
    })
    .await
}

#[tokio::test]
async fn ws_sync_batch_catchup_live_events_offline_queue_flush_and_shutdown() {
    let expected_token = "ws-secret-token-alpha";
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind ws");
    let addr = listener.local_addr().expect("addr");

    let saw_close = Arc::new(AtomicBool::new(false));
    let saw_close_server = Arc::clone(&saw_close);
    let received_client_frames: Arc<Mutex<Vec<ClientFrame>>> = Arc::new(Mutex::new(Vec::new()));
    let frames_server = Arc::clone(&received_client_frames);
    let conn_count = Arc::new(AtomicUsize::new(0));
    let conn_count_server = Arc::clone(&conn_count);

    let (trigger_drop_tx, mut trigger_drop_rx) = mpsc::unbounded_channel::<()>();

    tokio::spawn(async move {
        let mut next_seq: u64 = 10;
        while let Ok((stream, _)) = listener.accept().await {
            let attempt_idx = conn_count_server.fetch_add(1, Ordering::SeqCst) + 1;
            let mut ws = accept_with_bearer(stream, Some(expected_token))
                .await
                .expect("ws accept");

            // Read Hello frame.
            let hello_msg = ws.next().await.expect("hello").expect("hello ok");
            let hello_frame: ClientFrame =
                serde_json::from_str(hello_msg.to_text().expect("text")).expect("parse hello");
            frames_server.lock().await.push(hello_frame.clone());

            let batch = if attempt_idx == 1 {
                ServerFrame::SyncBatch {
                    items: vec![
                        make_text_item("remote-1", "win-pc", 2, "from windows", false),
                        make_text_item("self-echo", "mac-1", 3, "my own echo", false),
                        make_text_item("tombstone-1", "win-pc", 4, "", true),
                    ],
                    latest_seq: 5,
                }
            } else {
                ServerFrame::SyncBatch {
                    items: vec![],
                    latest_seq: next_seq,
                }
            };
            ws.send(Message::text(serde_json::to_string(&batch).unwrap()))
                .await
                .expect("send batch");

            if attempt_idx == 1 {
                // Also broadcast one live remote item after SyncBatch.
                let live = ServerFrame::ItemEvent {
                    item: make_text_item("live-1", "win-pc", 6, "live broadcast", false),
                };
                ws.send(Message::text(serde_json::to_string(&live).unwrap()))
                    .await
                    .expect("send live");
            }

            loop {
                tokio::select! {
                    Some(()) = trigger_drop_rx.recv() => {
                        // Simulate abrupt network drop without waiting.
                        drop(ws);
                        break;
                    }
                    msg = ws.next() => {
                        match msg {
                            Some(Ok(Message::Text(text))) => {
                                let frame: ClientFrame = serde_json::from_str(text.as_str()).expect("frame");
                                frames_server.lock().await.push(frame.clone());
                                match frame {
                                    ClientFrame::PushItem { item } => {
                                        next_seq += 1;
                                        let ack = ServerFrame::Ack { id: item.id, seq: next_seq };
                                        ws.send(Message::text(serde_json::to_string(&ack).unwrap()))
                                            .await
                                            .expect("send ack");
                                    }
                                    ClientFrame::DeleteItem { id } => {
                                        next_seq += 1;
                                        let ack = ServerFrame::Ack { id, seq: next_seq };
                                        ws.send(Message::text(serde_json::to_string(&ack).unwrap()))
                                            .await
                                            .expect("send ack");
                                    }
                                    ClientFrame::Ping { ts_ms } => {
                                        let pong = ServerFrame::Pong { ts_ms };
                                        ws.send(Message::text(serde_json::to_string(&pong).unwrap()))
                                            .await
                                            .expect("send pong");
                                    }
                                    ClientFrame::Hello { .. } => {}
                                }
                            }
                            Some(Ok(Message::Close(_))) => {
                                saw_close_server.store(true, Ordering::SeqCst);
                                let _ = ws.close(None).await;
                                break;
                            }
                            Some(Ok(_)) => {}
                            _ => break,
                        }
                    }
                }
            }
        }
    });

    // Pre-populate persisted offline queue before starting SyncClient.
    let dir = tempdir().expect("tempdir");
    let state_path = dir.path().join("sync_state.json");
    {
        let mut pre_store = SyncStateStore::open(Some(state_path.clone())).expect("pre open");
        pre_store
            .enqueue_push(make_text_item("offline-push-1", "mac-1", 0, "queued offline", false))
            .expect("enqueue push");
        pre_store
            .enqueue_delete("offline-del-1".to_string())
            .expect("enqueue delete");
    }

    let mut cfg = SyncConfig::new(
        format!("ws://{addr}"),
        expected_token,
        "mac-1",
        DevicePlatform::Macos,
    );
    cfg.initial_backoff_ms = 50;
    cfg.max_backoff_ms = 200;
    cfg.state_path = Some(state_path.clone());

    let (handle, mut events) = SyncClient::start(cfg).expect("start");
    assert!(!format!("{handle:?}").contains(expected_token));

    // Verify SyncBatch catch-up events, self-echo suppression, live broadcast, and offline flush Acks.
    let mut saw_remote_1 = false;
    let mut saw_self_echo = false;
    let mut saw_tombstone = false;
    let mut saw_live_1 = false;
    let mut acked_ids = Vec::new();

    while !(saw_remote_1 && saw_tombstone && saw_live_1 && acked_ids.len() >= 2) {
        match next_event(&mut events).await {
            SyncEvent::RemoteItemReceived(item) => {
                if item.id == "remote-1" {
                    saw_remote_1 = true;
                } else if item.id == "self-echo" {
                    saw_self_echo = true;
                } else if item.id == "live-1" {
                    saw_live_1 = true;
                }
            }
            SyncEvent::RemoteItemDeleted { id, seq } => {
                if id == "tombstone-1" && seq == 4 {
                    saw_tombstone = true;
                }
            }
            SyncEvent::AckReceived { id, .. } => {
                acked_ids.push(id);
            }
            _ => {}
        }
    }

    assert!(!saw_self_echo, "self-origin non-deleted item must not echo");
    assert_eq!(acked_ids, vec!["offline-push-1", "offline-del-1"]);
    assert_eq!(handle.pending_count(), 0);
    assert_eq!(handle.last_seq(), 12);

    // Trigger abrupt disconnect, queue a new item while reconnecting, verify automatic flush on reconnect.
    trigger_drop_tx.send(()).expect("trigger drop");
    let _ = recv_until(&mut events, |e| {
        matches!(e, SyncEvent::StatusChanged(SyncStatus::Reconnecting { .. }))
    })
    .await;

    handle
        .push_item(make_text_item("reconnect-item", "mac-1", 0, "during drop", false))
        .expect("enqueue during drop");

    let ack_evt = recv_until(&mut events, |e| {
        matches!(e, SyncEvent::AckReceived { id, .. } if id == "reconnect-item")
    })
    .await;
    assert!(matches!(ack_evt, SyncEvent::AckReceived { seq: 13, .. }));
    assert_eq!(handle.pending_count(), 0);
    assert_eq!(handle.last_seq(), 13);

    // Confirm second Hello carried updated last_seq == 12.
    {
        let recorded = received_client_frames.lock().await;
        let hellos: Vec<u64> = recorded
            .iter()
            .filter_map(|f| match f {
                ClientFrame::Hello { last_seq, .. } => Some(*last_seq),
                _ => None,
            })
            .collect();
        assert_eq!(hellos, vec![0, 12]);
    }

    // Confirm atomic disk persistence reflects latest seq and empty queue.
    let persisted = SyncStateStore::open(Some(state_path)).expect("reopen persisted");
    assert_eq!(persisted.last_seq(), 13);
    assert!(persisted.is_empty());

    // Cooperative graceful shutdown.
    handle.shutdown().await;
    assert_eq!(handle.status(), SyncStatus::Disabled);
    assert!(saw_close.load(Ordering::SeqCst), "server should observe WS Close frame");
    assert!(matches!(
        handle.push_item(make_text_item("after-stop", "mac-1", 0, "nope", false)),
        Err(SyncError::Shutdown)
    ));
}

#[tokio::test]
async fn ws_401_unauthorized_stops_without_hot_looping() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind ws");
    let addr = listener.local_addr().expect("addr");
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_server = Arc::clone(&attempts);

    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            attempts_server.fetch_add(1, Ordering::SeqCst);
            let _ = accept_with_bearer(stream, None).await;
        }
    });

    let bad_secret = "never-leak-this-invalid-token";
    let mut cfg = SyncConfig::new(
        format!("http://{addr}"),
        bad_secret,
        "mac-auth-test",
        DevicePlatform::Macos,
    );
    cfg.initial_backoff_ms = 20;
    cfg.max_backoff_ms = 50;

    let (handle, mut events) = SyncClient::start(cfg).expect("start");
    let evt = recv_until(&mut events, |e| {
        matches!(e, SyncEvent::StatusChanged(SyncStatus::AuthError { .. }))
    })
    .await;

    if let SyncEvent::StatusChanged(SyncStatus::AuthError { message }) = evt {
        assert!(!message.contains(bad_secret));
        assert!(message.contains("token rejected") || message.contains("unauthorized"));
    }

    // Wait well past several backoff intervals to prove the client does NOT hot-loop on 401.
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_eq!(attempts.load(Ordering::SeqCst), 1);

    handle.shutdown().await;
    assert_eq!(handle.status(), SyncStatus::Disabled);
}

#[tokio::test]
async fn ws_heartbeat_ping_pong_updates_latency_and_timeout_triggers_reconnect() {
    let token = "heartbeat-token";
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind ws");
    let addr = listener.local_addr().expect("addr");

    let connection_num = Arc::new(AtomicUsize::new(0));
    let conn_num_server = Arc::clone(&connection_num);

    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let conn = conn_num_server.fetch_add(1, Ordering::SeqCst) + 1;
            let mut ws = accept_with_bearer(stream, Some(token))
                .await
                .expect("accept");

            // Consume Hello, send SyncBatch.
            let _ = ws.next().await;
            let batch = ServerFrame::SyncBatch {
                items: vec![],
                latest_seq: 1,
            };
            ws.send(Message::text(serde_json::to_string(&batch).unwrap()))
                .await
                .expect("batch");

            let mut ping_count = 0usize;
            while let Some(Ok(msg)) = ws.next().await {
                if let Message::Text(text) = msg
                    && let Ok(ClientFrame::Ping { ts_ms }) = serde_json::from_str(text.as_str())
                {
                    ping_count += 1;
                    // On connection 1, answer the first Ping with Pong, then ignore the second Ping
                    // so the client detects Pong timeout and reconnects as connection 2.
                    if (conn == 1 && ping_count == 1) || conn >= 2 {
                        let pong = ServerFrame::Pong { ts_ms };
                        let _ = ws
                            .send(Message::text(serde_json::to_string(&pong).unwrap()))
                            .await;
                    }
                }
            }
        }
    });

    let mut cfg = SyncConfig::new(
        format!("ws://{addr}"),
        token,
        "mac-hb",
        DevicePlatform::Macos,
    );
    cfg.heartbeat_secs = 1;
    cfg.initial_backoff_ms = 50;
    cfg.max_backoff_ms = 100;

    let (handle, mut events) = SyncClient::start(cfg).expect("start");

    // 1. Wait for Ping -> Pong to populate latency_ms on connection 1.
    let latency_evt = recv_until(&mut events, |e| {
        matches!(
            e,
            SyncEvent::StatusChanged(SyncStatus::Connected {
                latency_ms: Some(_),
                ..
            })
        )
    })
    .await;
    assert!(matches!(
        latency_evt,
        SyncEvent::StatusChanged(SyncStatus::Connected {
            latest_seq: 1,
            latency_ms: Some(_),
        })
    ));

    // 2. Second Ping is ignored by server -> client times out Pong and reconnects!
    let reconnect_evt = recv_until(&mut events, |e| {
        matches!(e, SyncEvent::StatusChanged(SyncStatus::Reconnecting { message, .. }) if message.contains("pong timed out"))
    })
    .await;
    assert!(matches!(
        reconnect_evt,
        SyncEvent::StatusChanged(SyncStatus::Reconnecting { attempt: 1, .. })
    ));

    // 3. Reconnects cleanly as connection 2.
    let _ = recv_until(&mut events, |e| {
        matches!(e, SyncEvent::StatusChanged(SyncStatus::Connected { .. }))
    })
    .await;
    assert!(connection_num.load(Ordering::SeqCst) >= 2);

    handle.shutdown().await;
}

#[tokio::test]
async fn ws_superseding_delete_while_push_in_flight_and_validation_guards() {
    let token = "inflight-test-token";
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind ws");
    let addr = listener.local_addr().expect("addr");

    let (push_seen_tx, mut push_seen_rx) = mpsc::unbounded_channel::<String>();
    let (delete_seen_tx, mut delete_seen_rx) = mpsc::unbounded_channel::<String>();
    let (release_push_ack_tx, release_push_ack_rx) = tokio::sync::oneshot::channel::<()>();

    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept tcp");
        let mut ws = accept_with_bearer(stream, Some(token))
            .await
            .expect("accept ws");

        // Consume Hello and reply SyncBatch.
        let _ = ws.next().await;
        let batch = ServerFrame::SyncBatch {
            items: vec![],
            latest_seq: 1,
        };
        ws.send(Message::text(serde_json::to_string(&batch).unwrap()))
            .await
            .expect("send batch");

        // Expect PushItem("x") first.
        let first_msg = ws.next().await.expect("first frame").expect("ok");
        let first_frame: ClientFrame =
            serde_json::from_str(first_msg.to_text().expect("text")).expect("parse");
        match first_frame {
            ClientFrame::PushItem { item } => {
                push_seen_tx.send(item.id).expect("notify push seen");
            }
            other => panic!("expected PushItem, got {other:?}"),
        }

        // Wait until test queues DeleteItem("x") and checks no second frame was sent yet.
        let _ = release_push_ack_rx.await;

        // First send a spurious Ack for an id not in flight to verify it cannot remove queued ops.
        let spurious_ack = ServerFrame::Ack {
            id: "spurious-id".to_string(),
            seq: 2,
        };
        ws.send(Message::text(serde_json::to_string(&spurious_ack).unwrap()))
            .await
            .expect("send spurious ack");

        // Send Ack for the in-flight PushItem("x").
        let push_ack = ServerFrame::Ack {
            id: "x".to_string(),
            seq: 3,
        };
        ws.send(Message::text(serde_json::to_string(&push_ack).unwrap()))
            .await
            .expect("send push ack");

        // Now client must flush the superseding DeleteItem("x").
        let second_msg = ws.next().await.expect("second frame").expect("ok");
        let second_frame: ClientFrame =
            serde_json::from_str(second_msg.to_text().expect("text")).expect("parse");
        match second_frame {
            ClientFrame::DeleteItem { id } => {
                delete_seen_tx.send(id.clone()).expect("notify delete seen");
                let del_ack = ServerFrame::Ack { id, seq: 4 };
                ws.send(Message::text(serde_json::to_string(&del_ack).unwrap()))
                    .await
                    .expect("send del ack");
            }
            other => panic!("expected DeleteItem, got {other:?}"),
        }

        // Complete graceful close.
        while let Some(Ok(msg)) = ws.next().await {
            if matches!(msg, Message::Close(_)) {
                let _ = ws.close(None).await;
                break;
            }
        }
    });

    let cfg = SyncConfig::new(
        format!("ws://{addr}"),
        token,
        "mac-inflight",
        DevicePlatform::Macos,
    );
    let (handle, mut events) = SyncClient::start(cfg).expect("start");

    // Wait for Connected.
    let _ = recv_until(&mut events, |e| {
        matches!(e, SyncEvent::StatusChanged(SyncStatus::Connected { .. }))
    })
    .await;

    // Empty / whitespace item.id must be rejected locally without enqueueing.
    assert!(matches!(
        handle.push_item(make_text_item("", "mac-inflight", 0, "bad", false)),
        Err(SyncError::InvalidConfig(_))
    ));
    assert!(matches!(
        handle.push_item(make_text_item("   ", "mac-inflight", 0, "bad", false)),
        Err(SyncError::InvalidConfig(_))
    ));
    assert_eq!(handle.pending_count(), 0);

    // 1. Push item "x" and wait until relay has received it (still un-acked).
    handle
        .push_item(make_text_item("x", "mac-inflight", 0, "hello", false))
        .expect("push x");
    let pushed_id = tokio::time::timeout(Duration::from_secs(3), push_seen_rx.recv())
        .await
        .expect("push timeout")
        .expect("push id");
    assert_eq!(pushed_id, "x");
    assert_eq!(handle.pending_count(), 1);

    // 2. Enqueue superseding Delete("x") while Push("x") is still in flight.
    handle.delete_item("x".to_string()).expect("delete x");
    assert_eq!(handle.pending_count(), 1);

    // Delete must NOT be sent until Push("x") is acknowledged.
    assert!(
        tokio::time::timeout(Duration::from_millis(80), delete_seen_rx.recv())
            .await
            .is_err(),
        "superseding Delete must wait for in-flight Push Ack"
    );

    // 3. Release spurious Ack + Push Ack; client must keep Delete("x") and flush it immediately.
    release_push_ack_tx.send(()).expect("release ack");

    let first_x_ack = recv_until(&mut events, |e| {
        matches!(e, SyncEvent::AckReceived { id, seq: 3 } if id == "x")
    })
    .await;
    assert!(matches!(first_x_ack, SyncEvent::AckReceived { seq: 3, .. }));

    let deleted_id = tokio::time::timeout(Duration::from_secs(3), delete_seen_rx.recv())
        .await
        .expect("delete flush timeout")
        .expect("delete id");
    assert_eq!(deleted_id, "x");

    let second_x_ack = recv_until(&mut events, |e| {
        matches!(e, SyncEvent::AckReceived { id, seq: 4 } if id == "x")
    })
    .await;
    assert!(matches!(second_x_ack, SyncEvent::AckReceived { seq: 4, .. }));
    assert_eq!(handle.pending_count(), 0);
    assert_eq!(handle.last_seq(), 4);

    handle.shutdown().await;
}

#[tokio::test]
async fn ws_switching_relays_isolates_pending_queue_and_cursor_with_two_independent_relays() {
    let token_a = "relay-a-secret-token";
    let token_b = "relay-b-secret-token";

    // Relay A: seq 1..5 history; accepts connection 1, then drops it; connection 2 receives pending push.
    let listener_a = TcpListener::bind("127.0.0.1:0").await.expect("bind relay A");
    let addr_a = listener_a.local_addr().expect("addr A");
    let hellos_a: Arc<Mutex<Vec<u64>>> = Arc::new(Mutex::new(Vec::new()));
    let pushes_a: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let (drop_a_tx, mut drop_a_rx) = mpsc::unbounded_channel::<()>();

    let hellos_a_srv = Arc::clone(&hellos_a);
    let pushes_a_srv = Arc::clone(&pushes_a);
    tokio::spawn(async move {
        let mut next_seq_a = 5u64;
        while let Ok((stream, _)) = listener_a.accept().await {
            let mut ws = accept_with_bearer(stream, Some(token_a))
                .await
                .expect("accept A");
            let hello_msg = ws.next().await.expect("hello A").expect("ok");
            let hello: ClientFrame =
                serde_json::from_str(hello_msg.to_text().expect("text")).expect("parse hello A");
            let client_last_seq = match hello {
                ClientFrame::Hello { last_seq, .. } => last_seq,
                other => panic!("expected Hello on A, got {other:?}"),
            };
            hellos_a_srv.lock().await.push(client_last_seq);

            let items = if client_last_seq == 0 {
                vec![
                    make_text_item("a-item-1", "peer-a", 1, "from relay A #1", false),
                    make_text_item("a-item-2", "peer-a", 5, "from relay A #5", false),
                ]
            } else {
                vec![]
            };
            let batch = ServerFrame::SyncBatch {
                items,
                latest_seq: next_seq_a,
            };
            ws.send(Message::text(serde_json::to_string(&batch).unwrap()))
                .await
                .expect("send batch A");

            loop {
                tokio::select! {
                    Some(()) = drop_a_rx.recv() => {
                        drop(ws);
                        break;
                    }
                    msg = ws.next() => {
                        match msg {
                            Some(Ok(Message::Text(text))) => {
                                let frame: ClientFrame = serde_json::from_str(text.as_str()).expect("frame A");
                                if let ClientFrame::PushItem { item } = frame {
                                    pushes_a_srv.lock().await.push(item.id.clone());
                                    next_seq_a += 1;
                                    let ack = ServerFrame::Ack { id: item.id, seq: next_seq_a };
                                    ws.send(Message::text(serde_json::to_string(&ack).unwrap()))
                                        .await
                                        .expect("ack A");
                                }
                            }
                            Some(Ok(Message::Close(_))) => {
                                let _ = ws.close(None).await;
                                break;
                            }
                            Some(Ok(_)) => {}
                            _ => break,
                        }
                    }
                }
            }
        }
    });

    // Relay B: disjoint history with lower max seq (seq 1..2 < Relay A's seq 5!).
    let listener_b = TcpListener::bind("127.0.0.1:0").await.expect("bind relay B");
    let addr_b = listener_b.local_addr().expect("addr B");
    let hellos_b: Arc<Mutex<Vec<u64>>> = Arc::new(Mutex::new(Vec::new()));
    let pushes_b: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));

    let hellos_b_srv = Arc::clone(&hellos_b);
    let pushes_b_srv = Arc::clone(&pushes_b);
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener_b.accept().await {
            let mut ws = accept_with_bearer(stream, Some(token_b))
                .await
                .expect("accept B");
            let hello_msg = ws.next().await.expect("hello B").expect("ok");
            let hello: ClientFrame =
                serde_json::from_str(hello_msg.to_text().expect("text")).expect("parse hello B");
            let client_last_seq = match hello {
                ClientFrame::Hello { last_seq, .. } => last_seq,
                other => panic!("expected Hello on B, got {other:?}"),
            };
            hellos_b_srv.lock().await.push(client_last_seq);

            let items = if client_last_seq < 2 {
                vec![
                    make_text_item("b-item-1", "peer-b", 1, "from relay B #1", false),
                    make_text_item("b-item-2", "peer-b", 2, "from relay B #2", false),
                ]
            } else {
                vec![]
            };
            let batch = ServerFrame::SyncBatch {
                items,
                latest_seq: 2,
            };
            ws.send(Message::text(serde_json::to_string(&batch).unwrap()))
                .await
                .expect("send batch B");

            while let Some(Ok(msg)) = ws.next().await {
                match msg {
                    Message::Text(text) => {
                        let frame: ClientFrame = serde_json::from_str(text.as_str()).expect("frame B");
                        if let ClientFrame::PushItem { item } = frame {
                            pushes_b_srv.lock().await.push(item.id.clone());
                            let ack = ServerFrame::Ack { id: item.id, seq: 99 };
                            let _ = ws
                                .send(Message::text(serde_json::to_string(&ack).unwrap()))
                                .await;
                        }
                    }
                    Message::Close(_) => {
                        let _ = ws.close(None).await;
                        break;
                    }
                    _ => {}
                }
            }
        }
    });

    let dir = tempdir().expect("tempdir");
    // Deliberately pass the SAME base path to both clients to prove namespace isolation
    // even at the SyncClient layer.
    let shared_state_path = dir.path().join("sync-state.json");

    // 1. Connect to Relay A, catch up to seq=5, disconnect, queue an item bound to Relay A.
    let mut cfg_a = SyncConfig::new(
        format!("ws://{addr_a}"),
        token_a,
        "dev-switcher",
        DevicePlatform::Windows,
    );
    cfg_a.initial_backoff_ms = 5_000;
    cfg_a.max_backoff_ms = 10_000;
    cfg_a.state_path = Some(shared_state_path.clone());

    let (handle_a, mut events_a) = SyncClient::start(cfg_a.clone()).expect("start A");
    let _ = recv_until(&mut events_a, |e| {
        matches!(e, SyncEvent::StatusChanged(SyncStatus::Connected { latest_seq: 5, .. }))
    })
    .await;

    drop_a_tx.send(()).expect("drop A");
    let _ = recv_until(&mut events_a, |e| {
        matches!(e, SyncEvent::StatusChanged(SyncStatus::Reconnecting { .. }))
    })
    .await;

    handle_a
        .push_item(make_text_item(
            "pending-only-for-a",
            "dev-switcher",
            0,
            "secret bound to relay A",
            false,
        ))
        .expect("queue pending for A");
    assert_eq!(handle_a.pending_count(), 1);
    handle_a.shutdown().await;

    // 2. Switch to Relay B using the same base state path:
    //    - Must NOT send "pending-only-for-a" to Relay B.
    //    - Must send Hello(last_seq=0) and receive all of Relay B's disjoint history (seq 1..2).
    let mut cfg_b = SyncConfig::new(
        format!("ws://{addr_b}"),
        token_b,
        "dev-switcher",
        DevicePlatform::Windows,
    );
    cfg_b.initial_backoff_ms = 50;
    cfg_b.max_backoff_ms = 200;
    cfg_b.state_path = Some(shared_state_path.clone());

    let (handle_b, mut events_b) = SyncClient::start(cfg_b).expect("start B");
    let mut received_b_ids = Vec::new();
    while received_b_ids.len() < 2 {
        if let SyncEvent::RemoteItemReceived(item) = next_event(&mut events_b).await {
            received_b_ids.push(item.id);
        }
    }
    let _ = recv_until(&mut events_b, |e| {
        matches!(e, SyncEvent::StatusChanged(SyncStatus::Connected { latest_seq: 2, .. }))
    })
    .await;
    tokio::time::sleep(Duration::from_millis(80)).await;

    assert_eq!(received_b_ids, vec!["b-item-1", "b-item-2"]);
    assert_eq!(*hellos_b.lock().await, vec![0]);
    assert!(
        pushes_b.lock().await.is_empty(),
        "Relay B must NEVER receive items queued for Relay A"
    );
    assert_eq!(handle_b.pending_count(), 0);
    handle_b.shutdown().await;

    // 3. Switch back to Relay A: original cursor (5) and pending item remain intact and flush to A!
    cfg_a.initial_backoff_ms = 50;
    cfg_a.max_backoff_ms = 200;
    let (handle_a2, mut events_a2) = SyncClient::start(cfg_a).expect("restart A");
    let ack = recv_until(&mut events_a2, |e| {
        matches!(e, SyncEvent::AckReceived { id, .. } if id == "pending-only-for-a")
    })
    .await;
    assert!(matches!(ack, SyncEvent::AckReceived { seq: 6, .. }));
    assert_eq!(*hellos_a.lock().await, vec![0, 5]);
    assert_eq!(*pushes_a.lock().await, vec!["pending-only-for-a"]);
    assert_eq!(handle_a2.pending_count(), 0);
    assert_eq!(handle_a2.last_seq(), 6);
    handle_a2.shutdown().await;
}

struct InjectableApplier {
    fail_insert: AtomicBool,
    fail_delete: AtomicBool,
    applied_inserts: Mutex<Vec<String>>,
    applied_deletes: Mutex<Vec<String>>,
}

impl RemoteEventApplier for InjectableApplier {
    fn apply_remote_item(&self, item: &ClipItem) -> Result<(), String> {
        if self.fail_insert.load(Ordering::Acquire) {
            return Err("injected sqlite insert failure".to_string());
        }
        self.applied_inserts.blocking_lock().push(item.id.clone());
        Ok(())
    }

    fn apply_remote_delete(&self, id: &str, _seq: u64) -> Result<(), String> {
        if self.fail_delete.load(Ordering::Acquire) {
            return Err("injected sqlite delete failure".to_string());
        }
        self.applied_deletes.blocking_lock().push(id.to_string());
        Ok(())
    }
}

#[tokio::test]
async fn ws_cursor_waits_for_durable_apply_and_replays_insert_and_delete_after_restart() {
    let token = "durable-apply-token";
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind ws");
    let addr = listener.local_addr().expect("addr");
    let seen_hellos: Arc<Mutex<Vec<u64>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_hellos_srv = Arc::clone(&seen_hellos);

    tokio::spawn(async move {
        let log = [
            make_text_item("remote-insert-1", "mac-peer", 2, "must not be lost", false),
            make_text_item("remote-delete-1", "mac-peer", 3, "", true),
        ];
        while let Ok((stream, _)) = listener.accept().await {
            let mut ws = accept_with_bearer(stream, Some(token))
                .await
                .expect("accept");
            let hello_msg = ws.next().await.expect("hello").expect("ok");
            let hello: ClientFrame =
                serde_json::from_str(hello_msg.to_text().expect("text")).expect("parse hello");
            let since = match hello {
                ClientFrame::Hello { last_seq, .. } => last_seq,
                other => panic!("expected Hello, got {other:?}"),
            };
            seen_hellos_srv.lock().await.push(since);

            let items: Vec<ClipItem> = log
                .iter()
                .filter(|item| item.seq > since)
                .cloned()
                .collect();
            let batch = ServerFrame::SyncBatch {
                items,
                latest_seq: 3,
            };
            ws.send(Message::text(serde_json::to_string(&batch).unwrap()))
                .await
                .expect("send batch");

            while let Some(Ok(msg)) = ws.next().await {
                if matches!(msg, Message::Close(_)) {
                    let _ = ws.close(None).await;
                    break;
                }
            }
        }
    });

    let dir = tempdir().expect("tempdir");
    let state_path = dir.path().join("durable-cursor.json");

    let mut cfg = SyncConfig::new(
        format!("ws://{addr}"),
        token,
        "win-receiver",
        DevicePlatform::Windows,
    );
    cfg.initial_backoff_ms = 2_000;
    cfg.max_backoff_ms = 5_000;
    cfg.state_path = Some(state_path.clone());

    // 1. Fail remote INSERT -> client must NOT advance cursor past 0 and must reconnect.
    let applier_fail_insert = Arc::new(InjectableApplier {
        fail_insert: AtomicBool::new(true),
        fail_delete: AtomicBool::new(true),
        applied_inserts: Mutex::new(Vec::new()),
        applied_deletes: Mutex::new(Vec::new()),
    });
    let (h1, mut e1) =
        SyncClient::start_with_applier(cfg.clone(), Arc::clone(&applier_fail_insert) as _)
            .expect("start phase 1");
    let _ = recv_until(&mut e1, |e| {
        matches!(e, SyncEvent::StatusChanged(SyncStatus::Reconnecting { .. }))
    })
    .await;
    assert_eq!(h1.last_seq(), 0);
    h1.shutdown().await;
    let persisted_1 = SyncStateStore::open(Some(state_path.clone())).expect("read phase 1");
    assert_eq!(persisted_1.last_seq(), 0);

    // 2. Restart with INSERT succeeding and DELETE failing -> seq advances to 2 ONLY, NOT 3!
    let applier_fail_delete = Arc::new(InjectableApplier {
        fail_insert: AtomicBool::new(false),
        fail_delete: AtomicBool::new(true),
        applied_inserts: Mutex::new(Vec::new()),
        applied_deletes: Mutex::new(Vec::new()),
    });
    let (h2, mut e2) =
        SyncClient::start_with_applier(cfg.clone(), Arc::clone(&applier_fail_delete) as _)
            .expect("start phase 2");
    let _ = recv_until(&mut e2, |e| {
        matches!(e, SyncEvent::StatusChanged(SyncStatus::Reconnecting { .. }))
    })
    .await;
    assert_eq!(h2.last_seq(), 2);
    assert_eq!(
        *applier_fail_delete.applied_inserts.lock().await,
        vec!["remote-insert-1"]
    );
    assert!(applier_fail_delete.applied_deletes.lock().await.is_empty());
    h2.shutdown().await;
    let persisted_2 = SyncStateStore::open(Some(state_path.clone())).expect("read phase 2");
    assert_eq!(persisted_2.last_seq(), 2);

    // 3. Restart with healthy storage -> Hello(last_seq=2) replays DELETE (seq=3) and commits cursor 3!
    let applier_ok = Arc::new(InjectableApplier {
        fail_insert: AtomicBool::new(false),
        fail_delete: AtomicBool::new(false),
        applied_inserts: Mutex::new(Vec::new()),
        applied_deletes: Mutex::new(Vec::new()),
    });
    let (h3, mut e3) =
        SyncClient::start_with_applier(cfg, Arc::clone(&applier_ok) as _).expect("start phase 3");
    let _ = recv_until(&mut e3, |e| {
        matches!(e, SyncEvent::StatusChanged(SyncStatus::Connected { latest_seq: 3, .. }))
    })
    .await;
    assert_eq!(h3.last_seq(), 3);
    assert!(applier_ok.applied_inserts.lock().await.is_empty());
    assert_eq!(
        *applier_ok.applied_deletes.lock().await,
        vec!["remote-delete-1"]
    );
    assert_eq!(*seen_hellos.lock().await, vec![0, 0, 2]);
    h3.shutdown().await;

    let persisted_3 = SyncStateStore::open(Some(state_path)).expect("read phase 3");
    assert_eq!(persisted_3.last_seq(), 3);
}

#[tokio::test]
async fn ws_pending_image_blob_uploads_before_metadata_push_and_survives_restart() {
    let token = "offline-blob-token";
    let dir = tempdir().expect("tempdir");
    let state_path = dir.path().join("offline-blob-state.json");
    let blob_path = dir.path().join("offline-image.png");
    let blob_bytes = b"synthetic-offline-png-payload-bytes".to_vec();
    let blob_sha = sha256_hex(&blob_bytes);
    std::fs::write(&blob_path, &blob_bytes).expect("write local blob");

    // Reserve a free port and immediately drop the listener so the relay starts OFFLINE.
    let reserved_addr = {
        let probe = TcpListener::bind("127.0.0.1:0").await.expect("bind probe");
        probe.local_addr().expect("probe addr")
    };

    let mut cfg = SyncConfig::new(
        format!("http://{reserved_addr}"),
        token,
        "win-offline-img",
        DevicePlatform::Windows,
    );
    cfg.initial_backoff_ms = 50;
    cfg.max_backoff_ms = 150;
    cfg.state_path = Some(state_path.clone());

    let img_item = ClipItem {
        id: "offline-img-1".to_string(),
        seq: 0,
        origin_device_id: "win-offline-img".to_string(),
        origin_platform: DevicePlatform::Windows,
        created_at_ms: 1_795_755_000_000,
        kind: ClipKind::Image,
        mime: "image/png".to_string(),
        sha256: blob_sha.clone(),
        byte_size: blob_bytes.len() as u64,
        inline_text: None,
        thumb_webp_b64: Some("UklGRh4AAABXRUJQ".to_string()),
        blob_sha256: Some(blob_sha.clone()),
        ttl_expires_at_ms: 1_796_359_800_000,
        deleted: false,
    };

    // 1. Copy image while Relay is offline -> durably persisted BEFORE network upload, then shut down ("restart").
    let (h1, _e1) = SyncClient::start(cfg.clone()).expect("start offline client");
    h1.push_item_with_blob(img_item.clone(), blob_path.clone())
        .expect("enqueue offline image");
    assert_eq!(h1.pending_count(), 1);
    h1.shutdown().await;

    // Confirm durable persistence across shutdown.
    let on_disk = SyncStateStore::open(Some(state_path.clone())).expect("reopen offline state");
    assert_eq!(on_disk.pending_len(), 1);

    // 2. Bring up a combined mock HTTP + WS server on `reserved_addr` recording strict event order.
    let timeline: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let uploaded_blobs: Arc<Mutex<HashMap<String, Vec<u8>>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let listener = TcpListener::bind(reserved_addr)
        .await
        .expect("bind recovered relay");

    let timeline_srv = Arc::clone(&timeline);
    let blobs_srv = Arc::clone(&uploaded_blobs);
    let expected_auth = format!("Bearer {token}");
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let timeline = Arc::clone(&timeline_srv);
            let blobs = Arc::clone(&blobs_srv);
            let auth = expected_auth.clone();
            tokio::spawn(async move {
                let mut peek_buf = [0u8; 256];
                let n = match stream.peek(&mut peek_buf).await {
                    Ok(n) if n > 0 => n,
                    _ => return,
                };
                let head_preview = String::from_utf8_lossy(&peek_buf[..n]);
                if head_preview.starts_with("GET /v1/ws ") {
                    let mut ws = match accept_with_bearer(stream, Some(token)).await {
                        Ok(ws) => ws,
                        Err(_) => return,
                    };
                    let _ = ws.next().await; // Hello
                    let batch = ServerFrame::SyncBatch {
                        items: vec![],
                        latest_seq: 0,
                    };
                    let _ = ws
                        .send(Message::text(serde_json::to_string(&batch).unwrap()))
                        .await;
                    while let Some(Ok(msg)) = ws.next().await {
                        match msg {
                            Message::Text(text) => {
                                if let Ok(ClientFrame::PushItem { item }) =
                                    serde_json::from_str::<ClientFrame>(text.as_str())
                                {
                                    timeline
                                        .lock()
                                        .await
                                        .push(format!("ws_push:{}", item.id));
                                    let ack = ServerFrame::Ack {
                                        id: item.id,
                                        seq: 1,
                                    };
                                    let _ = ws
                                        .send(Message::text(serde_json::to_string(&ack).unwrap()))
                                        .await;
                                }
                            }
                            Message::Close(_) => {
                                let _ = ws.close(None).await;
                                break;
                            }
                            _ => {}
                        }
                    }
                    return;
                }

                // Minimal HTTP handler for HEAD/PUT /v1/blobs/{sha}.
                let mut raw = Vec::new();
                let mut chunk = [0u8; 4096];
                let header_end = loop {
                    let read_n = match stream.read(&mut chunk).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => n,
                    };
                    raw.extend_from_slice(&chunk[..read_n]);
                    if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        break pos + 4;
                    }
                };
                let header_text = String::from_utf8_lossy(&raw[..header_end]).to_string();
                let mut lines = header_text.split("\r\n");
                let req_line = lines.next().unwrap_or("");
                let mut parts = req_line.split_whitespace();
                let method = parts.next().unwrap_or("");
                let path = parts.next().unwrap_or("");
                let mut content_len = 0usize;
                let mut req_auth = None;
                for line in lines {
                    if let Some((k, v)) = line.split_once(':') {
                        if k.eq_ignore_ascii_case("content-length") {
                            content_len = v.trim().parse().unwrap_or(0);
                        } else if k.eq_ignore_ascii_case("authorization") {
                            req_auth = Some(v.trim().to_string());
                        }
                    }
                }
                let mut body = raw[header_end..].to_vec();
                while body.len() < content_len {
                    let read_n = match stream.read(&mut chunk).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    body.extend_from_slice(&chunk[..read_n]);
                }
                body.truncate(content_len);

                if req_auth.as_deref() != Some(auth.as_str()) {
                    let _ = write_http_response(&mut stream, 401, "application/json", b"{}").await;
                    return;
                }
                if let Some(sha) = path.strip_prefix("/v1/blobs/") {
                    match method {
                        "HEAD" => {
                            let exists = blobs.lock().await.contains_key(sha);
                            let resp = if exists {
                                "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            } else {
                                "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            };
                            let _ = stream.write_all(resp.as_bytes()).await;
                        }
                        "PUT" => {
                            let len = body.len() as u64;
                            blobs.lock().await.insert(sha.to_string(), body);
                            timeline.lock().await.push(format!("blob_put:{sha}"));
                            let payload = format!(r#"{{"sha256":"{sha}","byte_size":{len}}}"#);
                            let _ = write_http_response(
                                &mut stream,
                                200,
                                "application/json",
                                payload.as_bytes(),
                            )
                            .await;
                        }
                        _ => {}
                    }
                }
            });
        }
    });

    // 3. Restart SyncClient -> must upload blob first, submit PushItem second, then clear queue on Ack.
    let (h2, mut e2) = SyncClient::start(cfg).expect("restart client");
    let ack = recv_until(&mut e2, |e| {
        matches!(e, SyncEvent::AckReceived { id, seq: 1 } if id == "offline-img-1")
    })
    .await;
    assert!(matches!(ack, SyncEvent::AckReceived { seq: 1, .. }));
    assert_eq!(h2.pending_count(), 0);
    assert_eq!(h2.last_seq(), 1);
    h2.shutdown().await;

    assert_eq!(
        *timeline.lock().await,
        vec![
            format!("blob_put:{blob_sha}"),
            "ws_push:offline-img-1".to_string(),
        ]
    );
    assert_eq!(
        uploaded_blobs.lock().await.get(&blob_sha),
        Some(&blob_bytes)
    );
}
