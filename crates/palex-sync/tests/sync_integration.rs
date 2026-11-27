//! End-to-end integration tests for `palex-sync` over real local TCP HTTP/WS servers.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use http::StatusCode;
use palex_protocol::{ClientFrame, ClipItem, ClipKind, DevicePlatform, MAX_BLOB_BYTES, ServerFrame};
use palex_sync::{
    RelayBlobClient, SyncClient, SyncConfig, SyncError, SyncEvent, SyncStateStore, SyncStatus,
    sha256_hex,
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
