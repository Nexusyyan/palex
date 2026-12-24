//! End-to-end integration tests for palex-relay over real loopback TCP sockets.

use std::net::SocketAddr;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use palex_protocol::{
    ClipItem, ClipKind, ClientFrame, DevicePlatform, MAX_BLOB_BYTES, MAX_INLINE_TEXT_BYTES,
    ServerFrame,
};
use palex_relay::storage::{encode_hex_lower, now_unix_ms};
use palex_relay::{BlobUploadResponse, ErrorBody, HealthResponse, RelayConfig, RunningRelay, start_server};
use reqwest::{Client, StatusCode};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

const TEST_TOKEN: &str = "palex-integration-test-token-42";

type WsClient = WebSocketStream<MaybeTlsStream<TcpStream>>;

fn sha256_hex(bytes: &[u8]) -> String {
    encode_hex_lower(&Sha256::digest(bytes))
}

fn http_url(addr: SocketAddr, path: &str) -> String {
    format!("http://{addr}{path}")
}

fn ws_url(addr: SocketAddr) -> String {
    format!("ws://{addr}/v1/ws")
}

/// Sends a raw HTTP/1.1 request over TCP (with `Connection: close`) and returns `(status, body)`.
/// Ignores write errors caused by an early server rejection (such as `413 Payload Too Large`).
async fn send_raw_http(addr: SocketAddr, request: &[u8]) -> (u16, String) {
    let mut stream = TcpStream::connect(addr).await.expect("connect raw tcp");
    let _ = stream.write_all(request).await;
    let _ = stream.flush().await;

    let mut buf = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut buf))
        .await
        .expect("read raw http response timeout");

    let raw = String::from_utf8_lossy(&buf).into_owned();
    let (head, body) = raw
        .split_once("\r\n\r\n")
        .unwrap_or_else(|| panic!("malformed HTTP response: {raw:?}"));
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .unwrap_or_else(|| panic!("missing status line in HTTP response: {head:?}"));
    (status, body.to_string())
}

async fn start_test_relay(dir: &TempDir) -> RunningRelay {
    let config = RelayConfig::for_testing(dir.path().to_path_buf(), TEST_TOKEN);
    start_server(config).await.expect("start relay")
}

async fn connect_ws(addr: SocketAddr, token: Option<&str>) -> Result<WsClient, StatusCode> {
    let mut request = ws_url(addr).into_client_request().expect("ws request");
    if let Some(tok) = token {
        request.headers_mut().insert(
            "Authorization",
            format!("Bearer {tok}").parse().expect("auth header"),
        );
    }
    match tokio_tungstenite::connect_async(request).await {
        Ok((stream, _)) => Ok(stream),
        Err(tokio_tungstenite::tungstenite::Error::Http(resp)) => Err(
            StatusCode::from_u16(resp.status().as_u16()).expect("valid status code"),
        ),
        Err(err) => panic!("unexpected ws connect error: {err}"),
    }
}

async fn send_client_frame(ws: &mut WsClient, frame: &ClientFrame) {
    let text = serde_json::to_string(frame).expect("serialize ClientFrame");
    ws.send(WsMessage::Text(text.into()))
        .await
        .expect("send ws text");
}

async fn recv_server_frame(ws: &mut WsClient) -> ServerFrame {
    tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(msg) = ws.next().await {
            match msg.expect("ws msg ok") {
                WsMessage::Text(text) => {
                    return serde_json::from_str::<ServerFrame>(text.as_str())
                        .expect("deserialize ServerFrame");
                }
                WsMessage::Ping(p) => {
                    ws.send(WsMessage::Pong(p)).await.expect("send pong");
                }
                WsMessage::Pong(_) => {}
                other => panic!("unexpected ws message: {other:?}"),
            }
        }
        panic!("ws closed before receiving expected ServerFrame");
    })
    .await
    .expect("timed out waiting for ServerFrame")
}

async fn connect_and_hello(
    addr: SocketAddr,
    device_id: &str,
    platform: DevicePlatform,
    last_seq: u64,
) -> (WsClient, Vec<ClipItem>, u64) {
    let mut ws = connect_ws(addr, Some(TEST_TOKEN))
        .await
        .expect("ws connect");
    send_client_frame(
        &mut ws,
        &ClientFrame::Hello {
            device_id: device_id.to_string(),
            platform,
            last_seq,
        },
    )
    .await;
    match recv_server_frame(&mut ws).await {
        ServerFrame::SyncBatch { items, latest_seq } => (ws, items, latest_seq),
        other => panic!("expected SyncBatch, got {other:?}"),
    }
}

fn sample_text_item(id: &str, device_id: &str, text: &str, ttl_expires_at_ms: i64) -> ClipItem {
    ClipItem {
        id: id.to_string(),
        seq: 0,
        origin_device_id: device_id.to_string(),
        origin_platform: DevicePlatform::Macos,
        created_at_ms: now_unix_ms(),
        kind: ClipKind::Text,
        mime: "text/plain".to_string(),
        sha256: sha256_hex(text.as_bytes()),
        byte_size: text.len() as u64,
        inline_text: Some(text.to_string()),
        thumb_webp_b64: None,
        blob_sha256: None,
        ttl_expires_at_ms,
        deleted: false,
    }
}

#[tokio::test]
async fn health_endpoint_and_bearer_auth_enforcement() {
    let dir = TempDir::new().expect("tempdir");
    let relay = start_test_relay(&dir).await;
    let addr = relay.addr();
    let client = Client::new();

    // Unauthenticated /health succeeds.
    let resp = client
        .get(http_url(addr, "/health"))
        .send()
        .await
        .expect("get health");
    assert_eq!(resp.status(), StatusCode::OK);
    let health: HealthResponse = resp.json().await.expect("parse health");
    assert_eq!(health.status, "ok");
    assert_eq!(health.version, env!("CARGO_PKG_VERSION"));
    assert_eq!(health.latest_seq, 0);
    assert_eq!(health.connected_devices, 0);

    // Missing and wrong Bearer tokens are rejected with 401 JSON on all /v1/* routes.
    let zero_digest = "0".repeat(64);
    let blob_url = http_url(addr, &format!("/v1/blobs/{zero_digest}"));

    for bad_token in [None, Some("wrong-token")] {
        let mut get_req = client.get(&blob_url);
        let mut head_req = client.head(&blob_url);
        let mut put_req = client.put(&blob_url).body("abc");
        if let Some(tok) = bad_token {
            get_req = get_req.bearer_auth(tok);
            head_req = head_req.bearer_auth(tok);
            put_req = put_req.bearer_auth(tok);
        }

        let r_get = get_req.send().await.expect("get");
        assert_eq!(r_get.status(), StatusCode::UNAUTHORIZED);
        let err_body: ErrorBody = r_get.json().await.expect("401 json");
        assert_eq!(err_body.code, "unauthorized");

        let r_head = head_req.send().await.expect("head");
        assert_eq!(r_head.status(), StatusCode::UNAUTHORIZED);

        let r_put = put_req.send().await.expect("put");
        assert_eq!(r_put.status(), StatusCode::UNAUTHORIZED);
        let put_err: ErrorBody = r_put.json().await.expect("put 401 json");
        assert_eq!(put_err.code, "unauthorized");

        let ws_err = connect_ws(addr, bad_token).await.unwrap_err();
        assert_eq!(ws_err, StatusCode::UNAUTHORIZED);
    }

    // Valid Bearer token on missing blob returns 404 (used by client test_connection).
    let valid_head = client
        .head(&blob_url)
        .bearer_auth(TEST_TOKEN)
        .send()
        .await
        .expect("valid head");
    assert_eq!(valid_head.status(), StatusCode::NOT_FOUND);

    relay.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn ws_two_device_live_push_no_self_echo_idempotency_and_ping_pong() {
    let dir = TempDir::new().expect("tempdir");
    let relay = start_test_relay(&dir).await;
    let addr = relay.addr();
    let client = Client::new();

    let (mut ws_a, batch_a, seq_a) = connect_and_hello(addr, "mac-a", DevicePlatform::Macos, 0).await;
    assert!(batch_a.is_empty());
    assert_eq!(seq_a, 0);

    let (mut ws_b, batch_b, seq_b) =
        connect_and_hello(addr, "win-b", DevicePlatform::Windows, 0).await;
    assert!(batch_b.is_empty());
    assert_eq!(seq_b, 0);

    let health: HealthResponse = client
        .get(http_url(addr, "/health"))
        .send()
        .await
        .expect("health")
        .json()
        .await
        .expect("health json");
    assert_eq!(health.connected_devices, 2);

    // Push from Device A.
    let item = sample_text_item("clip-1", "mac-a", "hello from mac", now_unix_ms() + 60_000);
    send_client_frame(&mut ws_a, &ClientFrame::PushItem { item: item.clone() }).await;

    // Device A receives Ack { id: "clip-1", seq: 1 }.
    assert_eq!(
        recv_server_frame(&mut ws_a).await,
        ServerFrame::Ack {
            id: "clip-1".to_string(),
            seq: 1,
        }
    );

    // Device B receives live ItemEvent with authoritative seq = 1.
    match recv_server_frame(&mut ws_b).await {
        ServerFrame::ItemEvent { item: received } => {
            assert_eq!(received.id, "clip-1");
            assert_eq!(received.seq, 1);
            assert_eq!(received.inline_text.as_deref(), Some("hello from mac"));
        }
        other => panic!("expected ItemEvent on device B, got {other:?}"),
    }

    // Verify no self-echo back to Device A using a Ping/Pong ordering barrier.
    send_client_frame(&mut ws_a, &ClientFrame::Ping { ts_ms: 111_222 }).await;
    assert_eq!(
        recv_server_frame(&mut ws_a).await,
        ServerFrame::Pong { ts_ms: 111_222 }
    );

    // Re-pushing identical active item is idempotent and does NOT double-broadcast.
    send_client_frame(&mut ws_a, &ClientFrame::PushItem { item }).await;
    assert_eq!(
        recv_server_frame(&mut ws_a).await,
        ServerFrame::Ack {
            id: "clip-1".to_string(),
            seq: 1,
        }
    );
    send_client_frame(&mut ws_b, &ClientFrame::Ping { ts_ms: 333_444 }).await;
    assert_eq!(
        recv_server_frame(&mut ws_b).await,
        ServerFrame::Pong { ts_ms: 333_444 }
    );

    // Verify WebSocket protocol-level Ping/Pong works cleanly.
    let payload = b"ws-proto-ping".to_vec();
    ws_a.send(WsMessage::Ping(payload.clone().into()))
        .await
        .expect("send proto ping");
    let pong = tokio::time::timeout(Duration::from_secs(5), ws_a.next())
        .await
        .expect("pong timeout")
        .expect("some msg")
        .expect("msg ok");
    match pong {
        WsMessage::Pong(bytes) => assert_eq!(bytes.as_ref(), payload.as_slice()),
        other => panic!("expected ws Pong, got {other:?}"),
    }

    // Disconnect Device A and confirm connected_devices decrements cleanly.
    let _ = ws_a.close(None).await;
    drop(ws_a);
    let mut observed_one = false;
    for _ in 0..20 {
        if relay.server().connected_devices() == 1 {
            observed_one = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(observed_one, "connected_devices did not decrement to 1");

    // Cooperative shutdown must cleanly close even with ws_b still connected.
    relay.shutdown().await.expect("graceful shutdown");
}

#[tokio::test]
async fn ws_invalid_hello_and_invalid_item_validation() {
    let dir = TempDir::new().expect("tempdir");
    let relay = start_test_relay(&dir).await;
    let addr = relay.addr();

    // Empty device_id in Hello -> invalid_hello + close.
    let mut ws_bad = connect_ws(addr, Some(TEST_TOKEN)).await.expect("connect");
    send_client_frame(
        &mut ws_bad,
        &ClientFrame::Hello {
            device_id: "   ".to_string(),
            platform: DevicePlatform::Macos,
            last_seq: 0,
        },
    )
    .await;
    match recv_server_frame(&mut ws_bad).await {
        ServerFrame::Error { code, .. } => assert_eq!(code, "invalid_hello"),
        other => panic!("expected invalid_hello error, got {other:?}"),
    }
    let closed = tokio::time::timeout(Duration::from_secs(5), ws_bad.next())
        .await
        .expect("close timeout");
    assert!(matches!(closed, None | Some(Ok(WsMessage::Close(_)))));

    // Non-Hello first frame -> invalid_hello + close.
    let mut ws_wrong_first = connect_ws(addr, Some(TEST_TOKEN)).await.expect("connect");
    send_client_frame(&mut ws_wrong_first, &ClientFrame::Ping { ts_ms: 1 }).await;
    match recv_server_frame(&mut ws_wrong_first).await {
        ServerFrame::Error { code, .. } => assert_eq!(code, "invalid_hello"),
        other => panic!("expected invalid_hello, got {other:?}"),
    }

    // Valid session rejects oversized inline text and image without blob_sha256.
    let (mut ws, _, _) = connect_and_hello(addr, "mac-val", DevicePlatform::Macos, 0).await;

    let mut oversized = sample_text_item("bad-text", "mac-val", "x", now_unix_ms() + 60_000);
    oversized.inline_text = Some("a".repeat(MAX_INLINE_TEXT_BYTES + 1));
    send_client_frame(&mut ws, &ClientFrame::PushItem { item: oversized }).await;
    match recv_server_frame(&mut ws).await {
        ServerFrame::Error { code, .. } => assert_eq!(code, "invalid_item"),
        other => panic!("expected invalid_item, got {other:?}"),
    }

    let mut bad_img = sample_text_item("bad-img", "mac-val", "x", now_unix_ms() + 60_000);
    bad_img.kind = ClipKind::Image;
    bad_img.mime = "image/webp".to_string();
    bad_img.inline_text = None;
    bad_img.blob_sha256 = None;
    send_client_frame(&mut ws, &ClientFrame::PushItem { item: bad_img }).await;
    match recv_server_frame(&mut ws).await {
        ServerFrame::Error { code, .. } => assert_eq!(code, "invalid_item"),
        other => panic!("expected invalid_item, got {other:?}"),
    }

    // Connection stays usable after validation error.
    send_client_frame(&mut ws, &ClientFrame::Ping { ts_ms: 999 }).await;
    assert_eq!(
        recv_server_frame(&mut ws).await,
        ServerFrame::Pong { ts_ms: 999 }
    );

    relay.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn ws_offline_cursor_catchup_tombstone_propagation_and_orphan_blob_gc() {
    let dir = TempDir::new().expect("tempdir");
    let relay = start_test_relay(&dir).await;
    let addr = relay.addr();
    let http = Client::new();

    // Upload a blob that will be referenced by an image item.
    let blob_bytes = b"fake-webp-image-payload-bytes".to_vec();
    let blob_digest = sha256_hex(&blob_bytes);
    let blob_url = http_url(addr, &format!("/v1/blobs/{blob_digest}"));
    let put_resp = http
        .put(&blob_url)
        .bearer_auth(TEST_TOKEN)
        .header("Content-Type", "image/webp")
        .body(blob_bytes.clone())
        .send()
        .await
        .expect("put blob");
    assert_eq!(put_resp.status(), StatusCode::OK);

    let (mut ws_a, _, _) = connect_and_hello(addr, "mac-a", DevicePlatform::Macos, 0).await;
    let (mut ws_live, _, _) = connect_and_hello(addr, "ios-live", DevicePlatform::Ios, 0).await;

    let ttl = now_unix_ms() + 120_000;
    let text_item = sample_text_item("item-text", "mac-a", "first clip", ttl);
    let image_item = ClipItem {
        id: "item-img".to_string(),
        seq: 0,
        origin_device_id: "mac-a".to_string(),
        origin_platform: DevicePlatform::Macos,
        created_at_ms: now_unix_ms(),
        kind: ClipKind::Image,
        mime: "image/webp".to_string(),
        sha256: blob_digest.clone(),
        byte_size: blob_bytes.len() as u64,
        inline_text: None,
        thumb_webp_b64: Some("UklGRg==".to_string()),
        blob_sha256: Some(blob_digest.clone()),
        ttl_expires_at_ms: ttl,
        deleted: false,
    };

    send_client_frame(&mut ws_a, &ClientFrame::PushItem { item: text_item }).await;
    assert_eq!(
        recv_server_frame(&mut ws_a).await,
        ServerFrame::Ack {
            id: "item-text".to_string(),
            seq: 1,
        }
    );
    let _ = recv_server_frame(&mut ws_live).await;

    send_client_frame(&mut ws_a, &ClientFrame::PushItem { item: image_item.clone() }).await;
    assert_eq!(
        recv_server_frame(&mut ws_a).await,
        ServerFrame::Ack {
            id: "item-img".to_string(),
            seq: 2,
        }
    );
    let _ = recv_server_frame(&mut ws_live).await;

    // Offline client catches up from seq 0 and sees both items in seq ASC order.
    let (ws_b, batch_b, latest_b) =
        connect_and_hello(addr, "win-offline", DevicePlatform::Windows, 0).await;
    assert_eq!(latest_b, 2);
    assert_eq!(batch_b.len(), 2);
    assert_eq!(batch_b[0].id, "item-text");
    assert_eq!(batch_b[0].seq, 1);
    assert_eq!(batch_b[1].id, "item-img");
    assert_eq!(batch_b[1].seq, 2);
    drop(ws_b);

    // Delete image item while win-offline is disconnected.
    send_client_frame(
        &mut ws_a,
        &ClientFrame::DeleteItem {
            id: "item-img".to_string(),
        },
    )
    .await;
    assert_eq!(
        recv_server_frame(&mut ws_a).await,
        ServerFrame::Ack {
            id: "item-img".to_string(),
            seq: 3,
        }
    );

    // Live device receives tombstone broadcast with payload stripped.
    match recv_server_frame(&mut ws_live).await {
        ServerFrame::ItemEvent { item: tomb } => {
            assert_eq!(tomb.id, "item-img");
            assert_eq!(tomb.seq, 3);
            assert!(tomb.deleted);
            assert!(tomb.inline_text.is_none());
            assert!(tomb.thumb_webp_b64.is_none());
            assert!(tomb.blob_sha256.is_none());
        }
        other => panic!("expected tombstone ItemEvent, got {other:?}"),
    }

    // Orphaned blob should have been GC'd immediately on delete.
    let head_after_del = http
        .head(&blob_url)
        .bearer_auth(TEST_TOKEN)
        .send()
        .await
        .expect("head after delete");
    assert_eq!(head_after_del.status(), StatusCode::NOT_FOUND);

    // Deleting an unknown ID is idempotent and acks with current latest_seq (3).
    send_client_frame(
        &mut ws_a,
        &ClientFrame::DeleteItem {
            id: "unknown-id".to_string(),
        },
    )
    .await;
    assert_eq!(
        recv_server_frame(&mut ws_a).await,
        ServerFrame::Ack {
            id: "unknown-id".to_string(),
            seq: 3,
        }
    );

    // Stale PushItem retry for deleted item-img must NOT resurrect the tombstone or broadcast.
    send_client_frame(&mut ws_a, &ClientFrame::PushItem { item: image_item }).await;
    assert_eq!(
        recv_server_frame(&mut ws_a).await,
        ServerFrame::Ack {
            id: "item-img".to_string(),
            seq: 3,
        }
    );
    send_client_frame(&mut ws_live, &ClientFrame::Ping { ts_ms: 77_888 }).await;
    assert_eq!(
        recv_server_frame(&mut ws_live).await,
        ServerFrame::Pong { ts_ms: 77_888 }
    );

    // Offline client reconnects with last_seq = 2 and receives the tombstone in SyncBatch!
    let (_ws_b2, batch_b2, latest_b2) =
        connect_and_hello(addr, "win-offline", DevicePlatform::Windows, 2).await;
    assert_eq!(latest_b2, 3);
    assert_eq!(batch_b2.len(), 1);
    assert_eq!(batch_b2[0].id, "item-img");
    assert_eq!(batch_b2[0].seq, 3);
    assert!(batch_b2[0].deleted);
    assert!(batch_b2[0].thumb_webp_b64.is_none());

    relay.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn blob_roundtrip_digest_mismatch_path_traversal_and_20_mib_cap() {
    let dir = TempDir::new().expect("tempdir");
    let relay = start_test_relay(&dir).await;
    let addr = relay.addr();
    let http = Client::new();

    // Valid PUT -> HEAD -> GET roundtrip.
    let payload = b"binary-blob-content-for-palex-relay-test".to_vec();
    let digest = sha256_hex(&payload);
    let url = http_url(addr, &format!("/v1/blobs/{digest}"));

    let put1 = http
        .put(&url)
        .bearer_auth(TEST_TOKEN)
        .header("Content-Type", "image/png")
        .body(payload.clone())
        .send()
        .await
        .expect("put1");
    assert_eq!(put1.status(), StatusCode::OK);
    let put1_json: BlobUploadResponse = put1.json().await.expect("put1 json");
    assert_eq!(put1_json.sha256, digest);
    assert_eq!(put1_json.byte_size, payload.len() as u64);

    // Idempotent second PUT succeeds cleanly.
    let put2 = http
        .put(&url)
        .bearer_auth(TEST_TOKEN)
        .body(payload.clone())
        .send()
        .await
        .expect("put2");
    assert_eq!(put2.status(), StatusCode::OK);

    // HEAD checks Content-Length + ETag.
    let head = http
        .head(&url)
        .bearer_auth(TEST_TOKEN)
        .send()
        .await
        .expect("head");
    assert_eq!(head.status(), StatusCode::OK);
    assert_eq!(
        head.headers()
            .get("content-length")
            .and_then(|v| v.to_str().ok()),
        Some(payload.len().to_string().as_str())
    );
    assert_eq!(
        head.headers().get("etag").and_then(|v| v.to_str().ok()),
        Some(format!("\"{digest}\"").as_str())
    );

    // GET returns stored Content-Type, ETag, and exact raw bytes.
    let get = http
        .get(&url)
        .bearer_auth(TEST_TOKEN)
        .send()
        .await
        .expect("get");
    assert_eq!(get.status(), StatusCode::OK);
    assert_eq!(
        get.headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok()),
        Some("image/png")
    );
    assert_eq!(
        get.headers().get("etag").and_then(|v| v.to_str().ok()),
        Some(format!("\"{digest}\"").as_str())
    );
    let downloaded = get.bytes().await.expect("bytes");
    assert_eq!(downloaded.as_ref(), payload.as_slice());

    // Digest mismatch returns 400 digest_mismatch.
    let wrong_digest = sha256_hex(b"different-content");
    let mismatch = http
        .put(http_url(addr, &format!("/v1/blobs/{wrong_digest}")))
        .bearer_auth(TEST_TOKEN)
        .body(payload.clone())
        .send()
        .await
        .expect("mismatch");
    assert_eq!(mismatch.status(), StatusCode::BAD_REQUEST);
    let mismatch_err: ErrorBody = mismatch.json().await.expect("mismatch json");
    assert_eq!(mismatch_err.code, "digest_mismatch");

    // Path traversal and malformed digests return 400 invalid_digest.
    let bad_paths = [
        format!("/v1/blobs/{}", digest.to_uppercase()),
        "/v1/blobs/short-digest".to_string(),
        "/v1/blobs/..%2F..%2Fetc%2Fpasswd".to_string(),
        "/v1/blobs/nested/path".to_string(),
    ];
    for bad in bad_paths {
        let resp = http
            .get(http_url(addr, &bad))
            .bearer_auth(TEST_TOKEN)
            .send()
            .await
            .expect("bad digest get");
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "path={bad}");
        let err: ErrorBody = resp.json().await.expect("bad digest json");
        assert_eq!(err.code, "invalid_digest", "path={bad}");
    }

    // Exceeding MAX_BLOB_BYTES (20 MiB + 1 byte) via Content-Length fast-rejects with 413
    // deterministically without racing a 20 MiB client body write against an early TCP close.
    let oversized_len = MAX_BLOB_BYTES + 1;
    let valid_digest = "a".repeat(64);
    let raw_req = format!(
        "PUT /v1/blobs/{valid_digest} HTTP/1.1\r\n\
         Host: {addr}\r\n\
         Authorization: Bearer {TEST_TOKEN}\r\n\
         Content-Type: application/octet-stream\r\n\
         Content-Length: {oversized_len}\r\n\
         Connection: close\r\n\
         \r\n"
    );
    let (oversized_status, oversized_body) = send_raw_http(addr, raw_req.as_bytes()).await;
    assert_eq!(oversized_status, StatusCode::PAYLOAD_TOO_LARGE.as_u16());
    let oversized_err: ErrorBody =
        serde_json::from_str(&oversized_body).expect("413 json body");
    assert_eq!(oversized_err.code, "payload_too_large");

    // Verify failed uploads left no stray `.tmp-*` files on disk.
    let stray_tmps: Vec<_> = std::fs::read_dir(dir.path().join("blobs"))
        .expect("read blobs dir")
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().starts_with(".tmp-"))
        .collect();
    assert!(stray_tmps.is_empty(), "found stray temp files: {stray_tmps:?}");

    relay.shutdown().await.expect("shutdown");
}

#[test]
fn binary_refuses_to_start_with_missing_or_placeholder_token() {
    let bin = env!("CARGO_BIN_EXE_palex-relay");

    let missing_out = std::process::Command::new(bin)
        .env_remove("PALEX_RELAY_TOKEN")
        .output()
        .expect("run palex-relay without token");
    assert!(!missing_out.status.success());

    let placeholder_out = std::process::Command::new(bin)
        .env("PALEX_RELAY_TOKEN", palex_relay::PLACEHOLDER_TOKEN)
        .output()
        .expect("run palex-relay with placeholder token");
    assert!(!placeholder_out.status.success());
}

#[tokio::test]
async fn ws_concurrent_pushes_deliver_all_events_in_strict_seq_order() {
    let dir = TempDir::new().expect("tempdir");
    let relay = start_test_relay(&dir).await;
    let addr = relay.addr();

    let (mut ws_a, _, _) = connect_and_hello(addr, "dev-a", DevicePlatform::Macos, 0).await;
    let (mut ws_b, _, _) = connect_and_hello(addr, "dev-b", DevicePlatform::Windows, 0).await;
    let (mut ws_obs, _, _) = connect_and_hello(addr, "observer", DevicePlatform::Linux, 0).await;

    const PER_DEVICE: usize = 15;
    let ttl = now_unix_ms() + 120_000;

    let task_a = tokio::spawn(async move {
        let mut acks = Vec::with_capacity(PER_DEVICE);
        let mut events = Vec::with_capacity(PER_DEVICE);
        let mut max_ack_seq = 0_u64;

        for i in 0..PER_DEVICE {
            let item = sample_text_item(&format!("a-{i}"), "dev-a", &format!("from-a-{i}"), ttl);
            send_client_frame(&mut ws_a, &ClientFrame::PushItem { item }).await;
        }

        while acks.len() < PER_DEVICE || events.len() < PER_DEVICE {
            match recv_server_frame(&mut ws_a).await {
                ServerFrame::Ack { id, seq } => {
                    max_ack_seq = max_ack_seq.max(seq);
                    acks.push((id, seq));
                }
                ServerFrame::ItemEvent { item } => {
                    assert_eq!(item.origin_device_id, "dev-b", "dev-a must never receive self-echo");
                    assert!(
                        item.seq > max_ack_seq,
                        "received remote event seq {} after Ack seq {} on dev-a",
                        item.seq,
                        max_ack_seq
                    );
                    events.push((item.id, item.seq));
                }
                other => panic!("unexpected frame on dev-a: {other:?}"),
            }
        }
        (acks, events)
    });

    let task_b = tokio::spawn(async move {
        let mut acks = Vec::with_capacity(PER_DEVICE);
        let mut events = Vec::with_capacity(PER_DEVICE);
        let mut max_ack_seq = 0_u64;

        for i in 0..PER_DEVICE {
            let item = sample_text_item(&format!("b-{i}"), "dev-b", &format!("from-b-{i}"), ttl);
            send_client_frame(&mut ws_b, &ClientFrame::PushItem { item }).await;
        }

        while acks.len() < PER_DEVICE || events.len() < PER_DEVICE {
            match recv_server_frame(&mut ws_b).await {
                ServerFrame::Ack { id, seq } => {
                    max_ack_seq = max_ack_seq.max(seq);
                    acks.push((id, seq));
                }
                ServerFrame::ItemEvent { item } => {
                    assert_eq!(item.origin_device_id, "dev-a", "dev-b must never receive self-echo");
                    assert!(
                        item.seq > max_ack_seq,
                        "received remote event seq {} after Ack seq {} on dev-b",
                        item.seq,
                        max_ack_seq
                    );
                    events.push((item.id, item.seq));
                }
                other => panic!("unexpected frame on dev-b: {other:?}"),
            }
        }
        (acks, events)
    });

    let mut obs_seqs = Vec::with_capacity(PER_DEVICE * 2);
    while obs_seqs.len() < PER_DEVICE * 2 {
        match recv_server_frame(&mut ws_obs).await {
            ServerFrame::ItemEvent { item } => obs_seqs.push(item.seq),
            other => panic!("unexpected frame on observer: {other:?}"),
        }
    }

    let (acks_a, events_a) = task_a.await.expect("task_a join");
    let (acks_b, events_b) = task_b.await.expect("task_b join");

    assert_eq!(acks_a.len(), PER_DEVICE);
    assert_eq!(acks_b.len(), PER_DEVICE);
    assert_eq!(events_a.len(), PER_DEVICE);
    assert_eq!(events_b.len(), PER_DEVICE);

    // Every broadcast delivered to observer must arrive in strict 1..=30 sequence order.
    let expected_seqs: Vec<u64> = (1..=(PER_DEVICE * 2) as u64).collect();
    assert_eq!(obs_seqs, expected_seqs);

    // Events delivered to dev-a and dev-b must each be strictly monotonically increasing.
    assert!(events_a.windows(2).all(|w| w[0].1 < w[1].1));
    assert!(events_b.windows(2).all(|w| w[0].1 < w[1].1));

    relay.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn blob_quota_lru_eviction_and_background_ttl_sweeper() {
    let dir = TempDir::new().expect("tempdir");
    let mut config = RelayConfig::for_testing(dir.path().to_path_buf(), TEST_TOKEN);
    // Quota holds 250 bytes -> three 100-byte blobs force LRU eviction of the oldest unused blob.
    config.max_blob_bytes = 250;
    config.ttl = Duration::from_millis(1200);
    config.sweep_interval = Duration::from_millis(50);

    let relay = start_server(config).await.expect("start relay");
    let addr = relay.addr();
    let http = Client::new();

    let blob_a = vec![b'A'; 100];
    let blob_b = vec![b'B'; 100];
    let blob_c = vec![b'C'; 100];
    let da = sha256_hex(&blob_a);
    let db = sha256_hex(&blob_b);
    let dc = sha256_hex(&blob_c);

    let put_a = http
        .put(http_url(addr, &format!("/v1/blobs/{da}")))
        .bearer_auth(TEST_TOKEN)
        .body(blob_a)
        .send()
        .await
        .expect("put a");
    assert_eq!(put_a.status(), StatusCode::OK);
    tokio::time::sleep(Duration::from_millis(25)).await;

    let put_b = http
        .put(http_url(addr, &format!("/v1/blobs/{db}")))
        .bearer_auth(TEST_TOKEN)
        .body(blob_b)
        .send()
        .await
        .expect("put b");
    assert_eq!(put_b.status(), StatusCode::OK);
    tokio::time::sleep(Duration::from_millis(25)).await;

    // GET blob A refreshes its last_accessed_at_ms so B becomes least recently used.
    let get_a = http
        .get(http_url(addr, &format!("/v1/blobs/{da}")))
        .bearer_auth(TEST_TOKEN)
        .send()
        .await
        .expect("get a");
    assert_eq!(get_a.status(), StatusCode::OK);
    tokio::time::sleep(Duration::from_millis(25)).await;

    let put_c = http
        .put(http_url(addr, &format!("/v1/blobs/{dc}")))
        .bearer_auth(TEST_TOKEN)
        .body(blob_c)
        .send()
        .await
        .expect("put c");
    assert_eq!(put_c.status(), StatusCode::OK);

    // Assert LRU eviction immediately after PUT c (before 413 checks) so it never races the TTL sweeper:
    // B must be evicted while A and C remain present.
    assert_eq!(
        http.head(http_url(addr, &format!("/v1/blobs/{db}")))
            .bearer_auth(TEST_TOKEN)
            .send()
            .await
            .expect("head b")
            .status(),
        StatusCode::NOT_FOUND
    );
    assert!(!dir.path().join("blobs").join(format!("{db}.bin")).exists());
    assert_eq!(
        http.head(http_url(addr, &format!("/v1/blobs/{da}")))
            .bearer_auth(TEST_TOKEN)
            .send()
            .await
            .expect("head a")
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        http.head(http_url(addr, &format!("/v1/blobs/{dc}")))
            .bearer_auth(TEST_TOKEN)
            .send()
            .await
            .expect("head c")
            .status(),
        StatusCode::OK
    );

    // Single blob exceeding operator's configured max_blob_bytes (250) via Content-Length -> 413.
    let too_big_for_quota = vec![b'Z'; 251];
    let d_too_big = sha256_hex(&too_big_for_quota);
    let quota_len_req = format!(
        "PUT /v1/blobs/{d_too_big} HTTP/1.1\r\n\
         Host: {addr}\r\n\
         Authorization: Bearer {TEST_TOKEN}\r\n\
         Content-Length: 251\r\n\
         Connection: close\r\n\
         \r\n"
    );
    let (quota_status, quota_body) = send_raw_http(addr, quota_len_req.as_bytes()).await;
    assert_eq!(quota_status, StatusCode::PAYLOAD_TOO_LARGE.as_u16());
    let quota_err: ErrorBody = serde_json::from_str(&quota_body).expect("quota 413 json");
    assert_eq!(quota_err.code, "payload_too_large");

    // Streaming cap path (Transfer-Encoding: chunked with NO Content-Length) exceeding 250 bytes -> 413
    // and leaves zero stray `.tmp-*` files on disk.
    let chunk1 = "a".repeat(150);
    let chunk2 = "b".repeat(150);
    let chunked_req = format!(
        "PUT /v1/blobs/{d_too_big} HTTP/1.1\r\n\
         Host: {addr}\r\n\
         Authorization: Bearer {TEST_TOKEN}\r\n\
         Transfer-Encoding: chunked\r\n\
         Connection: close\r\n\
         \r\n\
         {:x}\r\n{chunk1}\r\n\
         {:x}\r\n{chunk2}\r\n\
         0\r\n\r\n",
        chunk1.len(),
        chunk2.len()
    );
    let (chunked_status, chunked_body) = send_raw_http(addr, chunked_req.as_bytes()).await;
    assert_eq!(chunked_status, StatusCode::PAYLOAD_TOO_LARGE.as_u16());
    let chunked_err: ErrorBody = serde_json::from_str(&chunked_body).expect("chunked 413 json");
    assert_eq!(chunked_err.code, "payload_too_large");

    let stray_tmps: Vec<_> = std::fs::read_dir(dir.path().join("blobs"))
        .expect("read blobs dir")
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().starts_with(".tmp-"))
        .collect();
    assert!(stray_tmps.is_empty(), "found stray temp files after chunked 413: {stray_tmps:?}");

    // Push a short-TTL clip item, wait for the periodic background sweeper to fire,
    // and verify both expired items and aged unreferenced blobs are swept automatically.
    let (mut ws, _, _) = connect_and_hello(addr, "mac-ttl", DevicePlatform::Macos, 0).await;
    let short_item = sample_text_item("ttl-1", "mac-ttl", "ephemeral", now_unix_ms() + 40);
    send_client_frame(&mut ws, &ClientFrame::PushItem { item: short_item }).await;
    assert_eq!(
        recv_server_frame(&mut ws).await,
        ServerFrame::Ack {
            id: "ttl-1".to_string(),
            seq: 1,
        }
    );
    drop(ws);

    let mut swept = false;
    for _ in 0..80 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        let head_a = http
            .head(http_url(addr, &format!("/v1/blobs/{da}")))
            .bearer_auth(TEST_TOKEN)
            .send()
            .await
            .expect("poll head a");
        let head_c = http
            .head(http_url(addr, &format!("/v1/blobs/{dc}")))
            .bearer_auth(TEST_TOKEN)
            .send()
            .await
            .expect("poll head c");
        if head_a.status() == StatusCode::NOT_FOUND && head_c.status() == StatusCode::NOT_FOUND {
            swept = true;
            break;
        }
    }
    assert!(swept, "background TTL sweeper did not remove aged orphan blobs");

    // Reconnecting with cursor 0 returns empty items while preserving latest_seq = 1.
    let (_ws2, items_after_sweep, latest_after_sweep) =
        connect_and_hello(addr, "mac-ttl-2", DevicePlatform::Macos, 0).await;
    assert!(items_after_sweep.is_empty());
    assert_eq!(latest_after_sweep, 1);

    relay.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn streaming_upload_times_out_on_stalled_connection_and_cleans_up_temp_file() {
    let dir = TempDir::new().expect("tempdir");
    let mut config = RelayConfig::for_testing(dir.path().to_path_buf(), TEST_TOKEN);
    config.upload_idle_timeout = Duration::from_millis(150);
    config.upload_total_timeout = Duration::from_secs(2);
    let relay = start_server(config).await.expect("start relay");
    let addr = relay.addr();

    let digest = sha256_hex(b"never-completed-payload");
    let mut stream = TcpStream::connect(addr).await.expect("connect tcp");
    // Send valid headers promising 1024 bytes, write only 5 bytes, then stall.
    let partial_req = format!(
        "PUT /v1/blobs/{digest} HTTP/1.1\r\n\
         Host: {addr}\r\n\
         Authorization: Bearer {TEST_TOKEN}\r\n\
         Content-Type: application/octet-stream\r\n\
         Content-Length: 1024\r\n\
         Connection: close\r\n\
         \r\n\
         hello"
    );
    stream
        .write_all(partial_req.as_bytes())
        .await
        .expect("write partial upload");
    stream.flush().await.expect("flush partial upload");

    let mut resp_buf = Vec::new();
    tokio::time::timeout(Duration::from_secs(3), stream.read_to_end(&mut resp_buf))
        .await
        .expect("server must close with 408 before test timeout")
        .expect("read timeout response");

    let raw = String::from_utf8_lossy(&resp_buf);
    let (head, body) = raw
        .split_once("\r\n\r\n")
        .unwrap_or_else(|| panic!("malformed HTTP response: {raw:?}"));
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .expect("status code");
    assert_eq!(status, StatusCode::REQUEST_TIMEOUT.as_u16());
    let err: ErrorBody = serde_json::from_str(body).expect("408 json body");
    assert_eq!(err.code, "upload_timeout");

    // Verify no partial `.tmp-*` file remains on disk after timeout.
    let stray_tmps: Vec<_> = std::fs::read_dir(dir.path().join("blobs"))
        .expect("read blobs dir")
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().starts_with(".tmp-"))
        .collect();
    assert!(
        stray_tmps.is_empty(),
        "found stray temp files after upload timeout: {stray_tmps:?}"
    );

    relay.shutdown().await.expect("shutdown");
}
