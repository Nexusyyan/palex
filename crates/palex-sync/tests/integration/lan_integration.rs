//! End-to-end loopback integration tests for encrypted Palex LAN P2P clipboard sync.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, TcpListener as StdTcpListener};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use palex_protocol::{ClipItem, ClipKind, DevicePlatform, MAX_INLINE_TEXT_BYTES};
use palex_sync::{
    LanConfig, LanDiscoverySource, LanEvent, LanHandle, LanNode, LanStatus, LocalBlobProvider,
    NoopBlobProvider, SyncError, sha256_hex,
};
use palex_sync::lan::{
    BLOB_CHUNK_SIZE, CipherState, ClientAuth, ClientHello, DEFAULT_HANDSHAKE_TIMEOUT,
    LAN_PROTOCOL_VERSION, LanFrame, ServerAuthResult, ServerHello, compute_handshake_mac,
    derive_session_keys, handshake_client, handshake_server,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;

const TEST_SECRET: &str = "palex-lan-test-pairing-secret-01";

#[derive(Default)]
struct MemoryBlobProvider {
    blobs: Mutex<HashMap<String, Vec<u8>>>,
}

impl MemoryBlobProvider {
    fn insert(&self, sha256: impl Into<String>, bytes: Vec<u8>) {
        self.blobs
            .lock()
            .expect("lock blobs")
            .insert(sha256.into(), bytes);
    }
}

impl LocalBlobProvider for MemoryBlobProvider {
    fn read_blob(&self, sha256: &str) -> Result<Option<Vec<u8>>, String> {
        Ok(self.blobs.lock().expect("lock blobs").get(sha256).cloned())
    }
}

fn loopback_config(device_id: &str, platform: DevicePlatform, secret: &str) -> LanConfig {
    let mut cfg = LanConfig::new(device_id, platform, secret);
    cfg.bind_addr = IpAddr::V4(Ipv4Addr::LOCALHOST);
    cfg.listen_port = 0;
    cfg.discovery_enabled = false;
    cfg.heartbeat_interval = Duration::from_secs(5);
    cfg.peer_timeout = Duration::from_secs(15);
    cfg
}

fn reserve_free_loopback_port() -> u16 {
    let listener = StdTcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    listener.local_addr().expect("local addr").port()
}

fn sample_text_item(id: &str, origin_device_id: &str, text: &str) -> ClipItem {
    ClipItem {
        id: id.to_string(),
        seq: 0,
        origin_device_id: origin_device_id.to_string(),
        origin_platform: DevicePlatform::Macos,
        created_at_ms: 1_795_755_000_000,
        kind: ClipKind::Text,
        mime: "text/plain".to_string(),
        sha256: sha256_hex(text.as_bytes()),
        byte_size: text.len() as u64,
        inline_text: Some(text.to_string()),
        thumb_webp_b64: None,
        blob_sha256: None,
        ttl_expires_at_ms: 1_796_359_800_000,
        deleted: false,
    }
}

async fn wait_for_event<F>(
    rx: &mut mpsc::UnboundedReceiver<LanEvent>,
    timeout: Duration,
    mut predicate: F,
) -> LanEvent
where
    F: FnMut(&LanEvent) -> bool,
{
    let deadline = Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(!remaining.is_zero(), "timed out waiting for expected LanEvent");
        let maybe_ev = tokio::time::timeout(remaining, rx.recv())
            .await
            .expect("timed out waiting for LanEvent");
        let ev = maybe_ev.expect("event channel closed unexpectedly");
        if predicate(&ev) {
            return ev;
        }
    }
}

async fn wait_until<F>(timeout: Duration, mut predicate: F)
where
    F: FnMut() -> bool,
{
    let deadline = Instant::now() + timeout;
    loop {
        if predicate() {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for condition to become true"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn connected_peer_count(handle: &LanHandle) -> usize {
    handle.peers().iter().filter(|p| p.connected).count()
}

#[tokio::test]
async fn bidirectional_text_push_delete_rtt_and_zero_peer_safety() {
    let cfg_a = loopback_config("mac-alpha", DevicePlatform::Macos, TEST_SECRET);
    let (handle_a, mut rx_a) =
        LanNode::start(cfg_a, Arc::new(NoopBlobProvider)).expect("start node A");
    let port_a = handle_a.listen_port();
    assert!(port_a > 0);
    assert!(matches!(
        handle_a.status(),
        LanStatus::Listening {
            listen_port,
            ref peers
        } if listen_port == port_a && peers.is_empty()
    ));

    // Pushing with 0 connected peers must return Ok(0) and never fail fatally.
    let lonely_item = sample_text_item("clip-lonely", "mac-alpha", "nobody listening yet");
    assert_eq!(handle_a.push_item(lonely_item).expect("push 0 peers"), 0);
    assert_eq!(
        handle_a
            .delete_item("clip-lonely".to_string())
            .expect("delete 0 peers"),
        0
    );

    // Invalid oversized item must be rejected before transmission.
    let mut oversized = sample_text_item("clip-big", "mac-alpha", "ok");
    oversized.inline_text = Some("z".repeat(MAX_INLINE_TEXT_BYTES + 1));
    assert!(handle_a.push_item(oversized).is_err());

    // Start Node B configured with Node A as a manual peer.
    let mut cfg_b = loopback_config("win-beta", DevicePlatform::Windows, TEST_SECRET);
    cfg_b.manual_peers = vec![format!("127.0.0.1:{port_a}")];
    let (handle_b, mut rx_b) =
        LanNode::start(cfg_b, Arc::new(NoopBlobProvider)).expect("start node B");

    // Both nodes should connect and populate RTT latency via initial Ping/Pong.
    wait_until(Duration::from_secs(5), || {
        connected_peer_count(&handle_a) == 1
            && connected_peer_count(&handle_b) == 1
            && matches!(
                handle_a.status(),
                LanStatus::Connected {
                    latency_ms: Some(_),
                    ..
                }
            )
            && matches!(
                handle_b.status(),
                LanStatus::Connected {
                    latency_ms: Some(_),
                    ..
                }
            )
    })
    .await;

    let peers_b = handle_b.peers();
    assert_eq!(peers_b.len(), 1);
    assert_eq!(peers_b[0].device_id, "mac-alpha");
    assert_eq!(peers_b[0].platform, DevicePlatform::Macos);
    assert_eq!(peers_b[0].discovered_via, LanDiscoverySource::Manual);
    assert!(peers_b[0].connected);
    assert!(peers_b[0].latency_ms.is_some());

    // Push A -> B.
    let item_ab = sample_text_item("clip-ab", "mac-alpha", "hello from macos over encrypted lan");
    assert_eq!(handle_a.push_item(item_ab.clone()).expect("push A->B"), 1);
    let ev_b = wait_for_event(&mut rx_b, Duration::from_secs(3), |ev| {
        matches!(ev, LanEvent::RemoteItemReceived(item) if item.id == "clip-ab")
    })
    .await;
    assert_eq!(ev_b, LanEvent::RemoteItemReceived(item_ab));

    // Push B -> A.
    let mut item_ba = sample_text_item("clip-ba", "win-beta", "reply from windows desktop");
    item_ba.origin_platform = DevicePlatform::Windows;
    assert_eq!(handle_b.push_item(item_ba.clone()).expect("push B->A"), 1);
    let ev_a = wait_for_event(&mut rx_a, Duration::from_secs(3), |ev| {
        matches!(ev, LanEvent::RemoteItemReceived(item) if item.id == "clip-ba")
    })
    .await;
    assert_eq!(ev_a, LanEvent::RemoteItemReceived(item_ba));

    // Delete B -> A.
    assert_eq!(
        handle_b
            .delete_item("clip-ab".to_string())
            .expect("delete B->A"),
        1
    );
    let del_ev = wait_for_event(&mut rx_a, Duration::from_secs(3), |ev| {
        matches!(ev, LanEvent::RemoteItemDeleted { id } if id == "clip-ab")
    })
    .await;
    assert_eq!(
        del_ev,
        LanEvent::RemoteItemDeleted {
            id: "clip-ab".to_string()
        }
    );

    // Cooperative shutdown frees ports and rejects subsequent handle operations.
    handle_b.shutdown().await;
    handle_a.shutdown().await;
    assert_eq!(handle_a.status(), LanStatus::Disabled);
    assert_eq!(handle_b.status(), LanStatus::Disabled);
    assert!(matches!(
        handle_a.delete_item("after-stop".to_string()),
        Err(SyncError::Shutdown)
    ));
    assert!(matches!(
        handle_a
            .fetch_blob(&sha256_hex(b"anything"), None)
            .await,
        Err(SyncError::Shutdown)
    ));

    // Confirm TCP port_a is immediately reusable after clean shutdown.
    let rebind = StdTcpListener::bind(format!("127.0.0.1:{port_a}"));
    assert!(rebind.is_ok(), "port {port_a} was not released after shutdown");
}

#[tokio::test]
async fn simultaneous_bidirectional_dial_deduplicates_to_single_clean_connection() {
    let port_a = reserve_free_loopback_port();
    let mut port_b = reserve_free_loopback_port();
    if port_b == port_a {
        port_b = reserve_free_loopback_port();
    }

    let mut cfg_a = loopback_config("alpha-node", DevicePlatform::Macos, TEST_SECRET);
    cfg_a.listen_port = port_a;
    cfg_a.manual_peers = vec![format!("127.0.0.1:{port_b}")];

    let mut cfg_b = loopback_config("beta-node", DevicePlatform::Windows, TEST_SECRET);
    cfg_b.listen_port = port_b;
    cfg_b.manual_peers = vec![format!("127.0.0.1:{port_a}")];

    let (handle_a, mut rx_a) =
        LanNode::start(cfg_a, Arc::new(NoopBlobProvider)).expect("start alpha");
    let (handle_b, mut rx_b) =
        LanNode::start(cfg_b, Arc::new(NoopBlobProvider)).expect("start beta");

    wait_until(Duration::from_secs(5), || {
        connected_peer_count(&handle_a) == 1 && connected_peer_count(&handle_b) == 1
    })
    .await;

    // Allow any simultaneous duplicate socket teardown to settle cleanly.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(connected_peer_count(&handle_a), 1);
    assert_eq!(connected_peer_count(&handle_b), 1);
    assert_eq!(handle_a.peers().len(), 1);
    assert_eq!(handle_b.peers().len(), 1);

    // Confirm traffic flows cleanly in both directions without duplicate delivery.
    let item_1 = sample_text_item("dedup-1", "alpha-node", "single wire check A->B");
    assert_eq!(handle_a.push_item(item_1.clone()).expect("push 1"), 1);
    let recv_1 = wait_for_event(&mut rx_b, Duration::from_secs(3), |ev| {
        matches!(ev, LanEvent::RemoteItemReceived(item) if item.id == "dedup-1")
    })
    .await;
    assert_eq!(recv_1, LanEvent::RemoteItemReceived(item_1));

    let item_2 = sample_text_item("dedup-2", "beta-node", "single wire check B->A");
    assert_eq!(handle_b.push_item(item_2.clone()).expect("push 2"), 1);
    let recv_2 = wait_for_event(&mut rx_a, Duration::from_secs(3), |ev| {
        matches!(ev, LanEvent::RemoteItemReceived(item) if item.id == "dedup-2")
    })
    .await;
    assert_eq!(recv_2, LanEvent::RemoteItemReceived(item_2));

    // Verify no duplicate RemoteItemReceived arrives on the channel.
    tokio::time::sleep(Duration::from_millis(120)).await;
    while let Ok(extra) = rx_b.try_recv() {
        assert!(
            !matches!(extra, LanEvent::RemoteItemReceived(ref item) if item.id == "dedup-1"),
            "received duplicate item after dedup: {extra:?}"
        );
    }

    handle_a.shutdown().await;
    handle_b.shutdown().await;
}

#[tokio::test]
async fn wrong_pairing_secret_emits_auth_rejected_and_refuses_connection() {
    let cfg_a = loopback_config("mac-alpha", DevicePlatform::Macos, "secret-group-alpha");
    let (handle_a, mut rx_a) =
        LanNode::start(cfg_a, Arc::new(NoopBlobProvider)).expect("start A");
    let port_a = handle_a.listen_port();

    let mut cfg_b = loopback_config("win-beta", DevicePlatform::Windows, "secret-group-wrong");
    cfg_b.manual_peers = vec![format!("127.0.0.1:{port_a}")];
    let (handle_b, mut rx_b) =
        LanNode::start(cfg_b, Arc::new(NoopBlobProvider)).expect("start B");

    let rej_a = wait_for_event(&mut rx_a, Duration::from_secs(5), |ev| {
        matches!(ev, LanEvent::PeerAuthRejected { .. })
    })
    .await;
    let rej_b = wait_for_event(&mut rx_b, Duration::from_secs(5), |ev| {
        matches!(ev, LanEvent::PeerAuthRejected { .. })
    })
    .await;

    assert!(matches!(rej_a, LanEvent::PeerAuthRejected { .. }));
    assert!(matches!(rej_b, LanEvent::PeerAuthRejected { .. }));
    assert_eq!(connected_peer_count(&handle_a), 0);
    assert_eq!(connected_peer_count(&handle_b), 0);

    handle_b.shutdown().await;
    handle_a.shutdown().await;
}

#[tokio::test]
async fn chunked_lazy_blob_fetch_preferred_fallback_and_corrupted_blob_rejection() {
    let provider_a = Arc::new(MemoryBlobProvider::default());
    let provider_b = Arc::new(MemoryBlobProvider::default());
    let provider_c = Arc::new(MemoryBlobProvider::default());

    // Multi-chunk 700 KiB payload spanning 3 x 256 KiB raw binary chunks.
    let large_blob: Vec<u8> = (0..(BLOB_CHUNK_SIZE * 2 + 180_000))
        .map(|i| ((i * 31 + 7) % 251) as u8)
        .collect();
    let large_sha = sha256_hex(&large_blob);
    provider_b.insert(large_sha.clone(), large_blob.clone());

    // Corrupted blob stored on peer C under a mismatched sha256 digest.
    let expected_good_sha = sha256_hex(b"expected authentic image payload");
    provider_c.insert(
        expected_good_sha.clone(),
        b"tampered corrupted image payload!".to_vec(),
    );

    let cfg_b = loopback_config("peer-b", DevicePlatform::Windows, TEST_SECRET);
    let (handle_b, _rx_b) = LanNode::start(cfg_b, provider_b).expect("start B");
    let port_b = handle_b.listen_port();

    let cfg_c = loopback_config("peer-c", DevicePlatform::Linux, TEST_SECRET);
    let (handle_c, _rx_c) = LanNode::start(cfg_c, provider_c).expect("start C");
    let port_c = handle_c.listen_port();

    let mut cfg_a = loopback_config("peer-a", DevicePlatform::Macos, TEST_SECRET);
    cfg_a.manual_peers = vec![format!("127.0.0.1:{port_b}"), format!("127.0.0.1:{port_c}")];
    let (handle_a, _rx_a) = LanNode::start(cfg_a, provider_a).expect("start A");

    wait_until(Duration::from_secs(5), || connected_peer_count(&handle_a) == 2).await;

    // 1. Direct preferred fetch from peer-b succeeds across multiple chunks.
    let fetched = handle_a
        .fetch_blob(&large_sha, Some("peer-b"))
        .await
        .expect("fetch multi-chunk blob from preferred peer");
    assert_eq!(fetched, large_blob);

    // 2. Preferring peer-c (which does NOT have large_sha) transparently falls back to peer-b.
    let fallback_fetched = handle_a
        .fetch_blob(&large_sha, Some("peer-c"))
        .await
        .expect("fallback fetch from secondary peer");
    assert_eq!(fallback_fetched, large_blob);

    // 3. Missing blob across all peers returns SyncError::BlobNotFound.
    let missing_sha = sha256_hex(b"missing-everywhere");
    assert!(matches!(
        handle_a.fetch_blob(&missing_sha, None).await,
        Err(SyncError::BlobNotFound { ref sha256 }) if sha256 == &missing_sha
    ));

    // 4. Corrupted bytes served by peer-c fail incremental SHA-256 verification cleanly.
    let corrupt_err = handle_a
        .fetch_blob(&expected_good_sha, Some("peer-c"))
        .await
        .expect_err("corrupted blob must fail digest verification");
    assert!(matches!(
        corrupt_err,
        SyncError::DigestMismatch { ref expected, .. } if expected == &expected_good_sha
    ));

    handle_a.shutdown().await;
    handle_b.shutdown().await;
    handle_c.shutdown().await;
}

#[tokio::test]
async fn peer_disconnect_triggers_automatic_reconnect_when_peer_returns() {
    let port_b = reserve_free_loopback_port();

    let mut cfg_b = loopback_config("win-beta", DevicePlatform::Windows, TEST_SECRET);
    cfg_b.listen_port = port_b;
    let (handle_b1, _rx_b1) =
        LanNode::start(cfg_b.clone(), Arc::new(NoopBlobProvider)).expect("start B1");

    let mut cfg_a = loopback_config("mac-alpha", DevicePlatform::Macos, TEST_SECRET);
    cfg_a.manual_peers = vec![format!("127.0.0.1:{port_b}")];
    let (handle_a, _rx_a) =
        LanNode::start(cfg_a, Arc::new(NoopBlobProvider)).expect("start A");

    wait_until(Duration::from_secs(5), || connected_peer_count(&handle_a) == 1).await;

    // Shut down Node B; Node A must notice disconnect and transition back to Listening.
    handle_b1.shutdown().await;
    wait_until(Duration::from_secs(5), || {
        connected_peer_count(&handle_a) == 0
            && matches!(handle_a.status(), LanStatus::Listening { .. })
    })
    .await;

    // Restart Node B on the exact same port; Node A must auto-reconnect and deliver items.
    let (handle_b2, mut rx_b2) =
        LanNode::start(cfg_b, Arc::new(NoopBlobProvider)).expect("restart B2");

    wait_until(Duration::from_secs(6), || {
        connected_peer_count(&handle_a) == 1 && connected_peer_count(&handle_b2) == 1
    })
    .await;

    let item = sample_text_item("after-reconnect", "mac-alpha", "reconnected cleanly");
    assert_eq!(handle_a.push_item(item.clone()).expect("push after reconnect"), 1);
    let ev = wait_for_event(&mut rx_b2, Duration::from_secs(3), |ev| {
        matches!(ev, LanEvent::RemoteItemReceived(it) if it.id == "after-reconnect")
    })
    .await;
    assert_eq!(ev, LanEvent::RemoteItemReceived(item));

    handle_b2.shutdown().await;
    handle_a.shutdown().await;
}

#[tokio::test]
async fn wire_aead_tampering_over_tcp_is_rejected_immediately() {
    // Set up an MITM proxy between client and server that forwards handshake intact,
    // then flips 1 bit inside the first encrypted ChaCha20-Poly1305 frame.
    let server_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind server");
    let server_addr = server_listener.local_addr().expect("server addr");

    let proxy_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind proxy");
    let proxy_addr = proxy_listener.local_addr().expect("proxy addr");

    let proxy_task = tokio::spawn(async move {
        let (mut c_sock, _) = proxy_listener.accept().await.expect("accept client");
        let mut s_sock = TcpStream::connect(server_addr).await.expect("connect server");

        async fn forward_one(
            src: &mut TcpStream,
            dst: &mut TcpStream,
            flip_byte: bool,
        ) -> std::io::Result<()> {
            let mut len_buf = [0u8; 4];
            src.read_exact(&mut len_buf).await?;
            let len = u32::from_be_bytes(len_buf) as usize;
            let mut body = vec![0u8; len];
            src.read_exact(&mut body).await?;
            if flip_byte && !body.is_empty() {
                body[0] ^= 0x80;
            }
            dst.write_all(&len_buf).await?;
            dst.write_all(&body).await?;
            dst.flush().await
        }

        // Forward 4 handshake messages cleanly (2 roundtrips).
        forward_one(&mut c_sock, &mut s_sock, false).await.expect("fwd hello");
        forward_one(&mut s_sock, &mut c_sock, false).await.expect("fwd srv hello");
        forward_one(&mut c_sock, &mut s_sock, false).await.expect("fwd auth");
        forward_one(&mut s_sock, &mut c_sock, false).await.expect("fwd ack");

        // Tamper 1 bit of the first encrypted post-handshake frame C -> S.
        let _ = forward_one(&mut c_sock, &mut s_sock, true).await;
    });

    let server_task = tokio::spawn(async move {
        let (sock, _) = server_listener.accept().await.expect("accept proxy");
        let (_id, mut enc) = handshake_server(
            sock,
            "server-1",
            DevicePlatform::Linux,
            TEST_SECRET,
            DEFAULT_HANDSHAKE_TIMEOUT,
        )
        .await
        .expect("server handshake");
        enc.recv_frame().await
    });

    let client_sock = TcpStream::connect(proxy_addr).await.expect("connect proxy");
    let (_id, mut client_enc) = handshake_client(
        client_sock,
        "client-1",
        DevicePlatform::Macos,
        48787,
        TEST_SECRET,
        DEFAULT_HANDSHAKE_TIMEOUT,
    )
    .await
    .expect("client handshake");

    client_enc
        .send_frame(&LanFrame::Ping { ts_ms: 999 })
        .await
        .expect("send ping");

    let server_recv = server_task.await.expect("join server");
    assert!(
        server_recv.is_err(),
        "tampered AEAD ciphertext over TCP must be rejected"
    );
    let _ = proxy_task.await;
}

#[tokio::test]
async fn udp_multicast_discovery_connects_matching_group_and_ignores_wrong_secret() {
    // Pick a dedicated high UDP port so tests never collide with default port 48788.
    let disc_port: u16 = 54_888 + ((std::process::id() % 1000) as u16);

    let mut cfg_a = loopback_config("disc-alpha", DevicePlatform::Macos, TEST_SECRET);
    cfg_a.discovery_enabled = true;
    cfg_a.discovery_port = disc_port;
    cfg_a.beacon_interval = Duration::from_millis(120);

    let mut cfg_b = loopback_config("disc-beta", DevicePlatform::Windows, TEST_SECRET);
    cfg_b.discovery_enabled = true;
    cfg_b.discovery_port = disc_port;
    cfg_b.beacon_interval = Duration::from_millis(120);

    let mut cfg_intruder = loopback_config(
        "disc-intruder",
        DevicePlatform::Linux,
        "different-secret-group-99",
    );
    cfg_intruder.discovery_enabled = true;
    cfg_intruder.discovery_port = disc_port;
    cfg_intruder.beacon_interval = Duration::from_millis(120);

    let (handle_a, _rx_a) =
        LanNode::start(cfg_a, Arc::new(NoopBlobProvider)).expect("start disc A");
    let (handle_b, _rx_b) =
        LanNode::start(cfg_b, Arc::new(NoopBlobProvider)).expect("start disc B");
    let (handle_intruder, _rx_i) =
        LanNode::start(cfg_intruder, Arc::new(NoopBlobProvider)).expect("start intruder");

    // Wait for matching peers A and B to discover each other via UDP multicast and connect.
    wait_until(Duration::from_secs(6), || {
        connected_peer_count(&handle_a) == 1 && connected_peer_count(&handle_b) == 1
    })
    .await;

    tokio::time::sleep(Duration::from_millis(300)).await;

    let peers_a = handle_a.peers();
    assert_eq!(peers_a.len(), 1);
    assert_eq!(peers_a[0].device_id, "disc-beta");
    assert_eq!(peers_a[0].discovered_via, LanDiscoverySource::Multicast);
    assert!(peers_a[0].connected);

    // Intruder with mismatched group_fp must remain isolated with 0 peers.
    assert_eq!(connected_peer_count(&handle_intruder), 0);
    assert!(handle_intruder.peers().is_empty());

    handle_intruder.shutdown().await;
    handle_b.shutdown().await;
    handle_a.shutdown().await;
}

#[tokio::test]
async fn oversized_delete_item_is_rejected_without_dropping_connected_peers() {
    let cfg_a = loopback_config("mac-alpha", DevicePlatform::Macos, TEST_SECRET);
    let (handle_a, _rx_a) =
        LanNode::start(cfg_a, Arc::new(NoopBlobProvider)).expect("start A");
    let port_a = handle_a.listen_port();

    let mut cfg_b = loopback_config("win-beta", DevicePlatform::Windows, TEST_SECRET);
    cfg_b.manual_peers = vec![format!("127.0.0.1:{port_a}")];
    let (handle_b, mut rx_b) =
        LanNode::start(cfg_b, Arc::new(NoopBlobProvider)).expect("start B");

    wait_until(Duration::from_secs(5), || {
        connected_peer_count(&handle_a) == 1 && connected_peer_count(&handle_b) == 1
    })
    .await;

    // Oversized (> 256 bytes) delete ID must be rejected locally BEFORE queuing to peer writers.
    let oversized_id = "x".repeat(300);
    assert!(matches!(
        handle_a.delete_item(oversized_id),
        Err(SyncError::InvalidConfig(_))
    ));

    // Connected peer must NOT have been dropped; normal PushItem continues flowing immediately.
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(connected_peer_count(&handle_a), 1);
    assert_eq!(connected_peer_count(&handle_b), 1);

    let item = sample_text_item("still-alive", "mac-alpha", "connection survived bad delete");
    assert_eq!(handle_a.push_item(item.clone()).expect("push"), 1);
    let ev = wait_for_event(&mut rx_b, Duration::from_secs(3), |ev| {
        matches!(ev, LanEvent::RemoteItemReceived(it) if it.id == "still-alive")
    })
    .await;
    assert_eq!(ev, LanEvent::RemoteItemReceived(item));

    handle_b.shutdown().await;
    handle_a.shutdown().await;
}

#[tokio::test]
async fn idle_multicast_beacons_do_not_spam_status_changed_events() {
    let disc_port: u16 = 56_888 + ((std::process::id() % 1000) as u16);

    let mut cfg_a = loopback_config("quiet-alpha", DevicePlatform::Macos, TEST_SECRET);
    cfg_a.discovery_enabled = true;
    cfg_a.discovery_port = disc_port;
    cfg_a.beacon_interval = Duration::from_millis(80);
    cfg_a.heartbeat_interval = Duration::from_secs(30);
    cfg_a.peer_timeout = Duration::from_secs(75);

    let mut cfg_b = loopback_config("quiet-beta", DevicePlatform::Windows, TEST_SECRET);
    cfg_b.discovery_enabled = true;
    cfg_b.discovery_port = disc_port;
    cfg_b.beacon_interval = Duration::from_millis(80);
    cfg_b.heartbeat_interval = Duration::from_secs(30);
    cfg_b.peer_timeout = Duration::from_secs(75);

    let (handle_a, mut rx_a) =
        LanNode::start(cfg_a, Arc::new(NoopBlobProvider)).expect("start A");
    let (handle_b, _rx_b) =
        LanNode::start(cfg_b, Arc::new(NoopBlobProvider)).expect("start B");

    // Wait for connection and initial RTT Pong to settle.
    wait_until(Duration::from_secs(6), || {
        matches!(
            handle_a.status(),
            LanStatus::Connected {
                latency_ms: Some(_),
                ..
            }
        )
    })
    .await;
    tokio::time::sleep(Duration::from_millis(120)).await;

    // Drain all startup StatusChanged events.
    while rx_a.try_recv().is_ok() {}
    let seen_before = handle_a.peers()[0].last_seen_ms;

    // Wait across ~6 multicast beacon intervals (80ms each).
    tokio::time::sleep(Duration::from_millis(500)).await;

    let mut spurious_status_events = 0usize;
    while let Ok(ev) = rx_a.try_recv() {
        if matches!(ev, LanEvent::StatusChanged(_)) {
            spurious_status_events += 1;
        }
    }
    assert_eq!(
        spurious_status_events, 0,
        "idle multicast beacons must not emit redundant StatusChanged events"
    );
    assert!(
        handle_a.peers()[0].last_seen_ms >= seen_before,
        "peers snapshot should continue refreshing last_seen_ms quietly"
    );

    handle_b.shutdown().await;
    handle_a.shutdown().await;
}

#[tokio::test]
async fn empty_non_last_blob_chunk_from_malicious_peer_is_rejected_immediately() {
    // Raw authenticated peer server that sends a malicious encrypted 0-byte non-final BlobChunk
    // when asked for a blob, verifying immediate rejection without stalling until timeout.
    let fake_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let fake_addr = fake_listener.local_addr().expect("addr");
    let target_sha = sha256_hex(b"target-blob-data");
    let target_sha_for_server = target_sha.clone();

    let server_task = tokio::spawn(async move {
        async fn write_frame(sock: &mut TcpStream, data: &[u8]) {
            let len = (data.len() as u32).to_be_bytes();
            sock.write_all(&len).await.expect("write len");
            sock.write_all(data).await.expect("write body");
            sock.flush().await.expect("flush");
        }
        async fn read_frame(sock: &mut TcpStream) -> Vec<u8> {
            let mut len_buf = [0u8; 4];
            sock.read_exact(&mut len_buf).await.expect("read len");
            let len = u32::from_be_bytes(len_buf) as usize;
            let mut buf = vec![0u8; len];
            sock.read_exact(&mut buf).await.expect("read body");
            buf
        }

        let (mut sock, _) = fake_listener.accept().await.expect("accept");
        let hello_bytes = read_frame(&mut sock).await;
        let hello: ClientHello = serde_json::from_slice(&hello_bytes).expect("parse hello");
        let nonce_b = [0x42u8; 32];
        let keys = derive_session_keys(TEST_SECRET, &hello.nonce_a, &nonce_b).expect("hkdf");
        let mac_s = compute_handshake_mac(
            &keys.auth_key,
            b"server",
            &hello.device_id,
            "malicious-peer",
            &hello.nonce_a,
            &nonce_b,
        );
        let srv_hello = ServerHello {
            version: LAN_PROTOCOL_VERSION,
            device_id: "malicious-peer".to_string(),
            platform: DevicePlatform::Linux,
            nonce_b,
            mac_s,
        };
        write_frame(&mut sock, &serde_json::to_vec(&srv_hello).expect("enc")).await;
        let auth_bytes = read_frame(&mut sock).await;
        let _auth: ClientAuth = serde_json::from_slice(&auth_bytes).expect("parse auth");
        let ack = ServerAuthResult {
            accepted: true,
            reason: None,
        };
        write_frame(&mut sock, &serde_json::to_vec(&ack).expect("enc")).await;

        let mut send_cipher = CipherState::new(&keys.key_s2c);
        let mut recv_cipher = CipherState::new(&keys.key_c2s);

        // Read frames until we see BlobRequest, replying to Ping cleanly first.
        loop {
            let ct = read_frame(&mut sock).await;
            let pt = recv_cipher.decrypt(&ct).expect("decrypt");
            match LanFrame::decode(&pt).expect("decode") {
                LanFrame::Ping { ts_ms } => {
                    let pong_pt = LanFrame::Pong { ts_ms }.encode().expect("enc pong");
                    let pong_ct = send_cipher.encrypt(&pong_pt).expect("enc");
                    write_frame(&mut sock, &pong_ct).await;
                }
                LanFrame::BlobRequest { request_id, .. } => {
                    // Handcraft raw TAG_BLOB_CHUNK (0x04) with 0 data bytes and is_last = false.
                    let mut bad_chunk = Vec::with_capacity(90);
                    bad_chunk.push(0x04);
                    bad_chunk.extend_from_slice(&request_id.to_be_bytes());
                    bad_chunk.extend_from_slice(target_sha_for_server.as_bytes());
                    bad_chunk.extend_from_slice(&0u64.to_be_bytes());
                    bad_chunk.extend_from_slice(&128u64.to_be_bytes());
                    bad_chunk.push(0x00); // is_last = false, 0 payload bytes!
                    let bad_ct = send_cipher.encrypt(&bad_chunk).expect("encrypt bad chunk");
                    write_frame(&mut sock, &bad_ct).await;
                    break;
                }
                _ => {}
            }
        }
    });

    let mut cfg_a = loopback_config("victim-alpha", DevicePlatform::Macos, TEST_SECRET);
    cfg_a.manual_peers = vec![fake_addr.to_string()];
    let (handle_a, _rx_a) =
        LanNode::start(cfg_a, Arc::new(NoopBlobProvider)).expect("start victim");

    wait_until(Duration::from_secs(5), || connected_peer_count(&handle_a) == 1).await;

    // fetch_blob must reject immediately (<< 15s BLOB_CHUNK_TIMEOUT) and drop the misbehaving peer.
    let started = Instant::now();
    let res = handle_a.fetch_blob(&target_sha, Some("malicious-peer")).await;
    assert!(res.is_err(), "malicious 0-byte non-final BlobChunk must fail");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "malicious 0-byte BlobChunk must fail immediately, took {:?}",
        started.elapsed()
    );

    handle_a.shutdown().await;
    let _ = server_task.await;
}
