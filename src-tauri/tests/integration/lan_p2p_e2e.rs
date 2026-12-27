//! End-to-end desktop integration tests for encrypted LAN P2P sync and live dual-mode
//! switching (`Relay <-> LanP2p`) using real `DesktopState`, `LanNode`, and `palex-relay`.

use std::io::Cursor;
use std::net::{IpAddr, Ipv4Addr, TcpListener as StdTcpListener};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use image::{ImageFormat, Rgba, RgbaImage};
use palex_clipboard::{
    CaptureOutcome, ClipboardConfig, ClipboardService, MemoryClipboardBackend,
};
use palex_core::{FrecencyStore, LauncherEngine};
use palex_lib::settings::{AppSettings, AutoReplaceClipboardMode, SyncMode};
use palex_lib::state::{DesktopState, ExecuteMode, PaletteCategory};
use palex_lib::sync_manager::{LanDiscoverySourceDto, SyncStateKind};
use palex_lib::token_store::MemoryTokenStore;
use palex_protocol::{ClipKind, DevicePlatform, MAX_INLINE_TEXT_BYTES};
use palex_relay::{RelayConfig, start_server};
use tempfile::TempDir;

const TEST_LAN_SECRET: &str = "palex-lan-e2e-pairing-key-2026";
const TEST_RELAY_TOKEN: &str = "palex-dual-mode-relay-token-2026";

struct TestDevice {
    _dir: TempDir,
    backend: Arc<MemoryClipboardBackend>,
    state: Arc<DesktopState>,
    settings_path: PathBuf,
    blobs_dir: PathBuf,
}

impl TestDevice {
    fn new(
        device_id: &str,
        platform: DevicePlatform,
        settings: AppSettings,
        relay_token: Option<&str>,
        lan_secret: Option<&str>,
    ) -> Self {
        let dir = tempfile::tempdir().expect("device tempdir");
        let clip_dir = dir.path().join("clipboard");
        let blobs_dir = clip_dir.join("blobs");
        let settings_path = dir.path().join("settings.json");
        let sync_state_path = dir.path().join("sync-state.json");

        let backend = Arc::new(MemoryClipboardBackend::new());
        let mut clip_cfg = ClipboardConfig::new(&clip_dir, device_id);
        clip_cfg.platform = platform;
        let clipboard =
            Arc::new(ClipboardService::new(clip_cfg, backend.clone()).expect("clipboard service"));

        let launcher =
            LauncherEngine::with_app_dirs(Vec::new(), None, FrecencyStore::new_in_memory());
        let token_store = Arc::new(
            MemoryTokenStore::with_credentials(relay_token, lan_secret).expect("credentials"),
        );

        let mut merged_settings = settings;
        merged_settings.device_id = device_id.to_string();

        let state = Arc::new(DesktopState::with_sync(
            launcher,
            clipboard,
            merged_settings,
            settings_path.clone(),
            sync_state_path,
            token_store,
        ));
        state
            .sync_manager()
            .set_lan_bind_addr(IpAddr::V4(Ipv4Addr::LOCALHOST));

        Self {
            _dir: dir,
            backend,
            state,
            settings_path,
            blobs_dir,
        }
    }
}

fn lan_settings(auto_copy_remote_text: bool, manual_peers: Vec<String>) -> AppSettings {
    AppSettings {
        sync_enabled: true,
        sync_mode: SyncMode::LanP2p,
        auto_copy_remote_text,
        auto_replace_mode: if auto_copy_remote_text {
            AutoReplaceClipboardMode::TextOnly
        } else {
            AutoReplaceClipboardMode::Off
        },
        lan_port: 0,
        lan_discovery_enabled: false,
        lan_peers: manual_peers,
        ..AppSettings::default()
    }
}

/// Generates a deterministic high-entropy PNG large enough (> 260 KiB) to span multiple
/// 256 KiB encrypted LAN blob chunks while decoding cleanly to `width x height`.
fn encode_multi_chunk_png(width: u32, height: u32) -> Vec<u8> {
    let mut img = RgbaImage::new(width, height);
    let mut seed: u32 = 0x51a7_9c3d;
    for y in 0..height {
        for x in 0..width {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let r = ((seed >> 16) as u8) ^ ((x & 0xff) as u8);
            let g = ((seed >> 8) as u8) ^ ((y & 0xff) as u8);
            let b = (seed & 0xff) as u8;
            img.put_pixel(x, y, Rgba([r, g, b, 255]));
        }
    }
    let mut out = Vec::new();
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut Cursor::new(&mut out), ImageFormat::Png)
        .expect("encode png");
    out
}

async fn wait_until<F>(timeout: Duration, description: &str, mut cond: F)
where
    F: FnMut() -> bool,
{
    let deadline = Instant::now() + timeout;
    loop {
        if cond() {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for: {description}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn count_files_in_dir(dir: &Path) -> usize {
    std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .filter(|e| e.path().is_file())
                .count()
        })
        .unwrap_or(0)
}

#[tokio::test]
async fn lan_p2p_text_sync_auto_copy_echoguard_lazy_image_and_delete() {
    let dev_a = TestDevice::new(
        "mac-lan-a",
        DevicePlatform::Macos,
        lan_settings(false, Vec::new()),
        None,
        Some(TEST_LAN_SECRET),
    );
    let status_a = dev_a.state.sync_manager().reconcile(false).await;
    assert_eq!(status_a.mode, SyncMode::LanP2p);
    assert_eq!(status_a.state, SyncStateKind::Connecting);
    let port_a = status_a
        .listen_port
        .expect("node A must report bound ephemeral TCP port");
    assert!(port_a > 0);

    let dev_b = TestDevice::new(
        "win-lan-b",
        DevicePlatform::Windows,
        lan_settings(true, vec![format!("127.0.0.1:{port_a}")]),
        None,
        Some(TEST_LAN_SECRET),
    );
    dev_b.state.sync_manager().reconcile(false).await;

    wait_until(Duration::from_secs(6), "LAN peers connected with RTT", || {
        let sa = dev_a.state.get_sync_status();
        let sb = dev_b.state.get_sync_status();
        sa.mode == SyncMode::LanP2p
            && sb.mode == SyncMode::LanP2p
            && sa.state == SyncStateKind::Connected
            && sb.state == SyncStateKind::Connected
            && sa.connected_peers == 1
            && sb.connected_peers == 1
            && sa.latency_ms.is_some()
            && sb.latency_ms.is_some()
    })
    .await;

    let peers_b = dev_b.state.get_lan_peers();
    assert_eq!(peers_b.len(), 1);
    assert_eq!(peers_b[0].device_id, "mac-lan-a");
    assert_eq!(peers_b[0].platform, DevicePlatform::Macos);
    assert_eq!(peers_b[0].discovered_via, LanDiscoverySourceDto::Manual);
    assert!(peers_b[0].connected);
    assert!(peers_b[0].latency_ms.is_some());

    // -------------------------------------------------------------------------
    // 1. Encrypted LAN text sync A -> B + autoCopyRemoteText + EchoGuard!
    // -------------------------------------------------------------------------
    let text_payload = "Encrypted LAN P2P clipboard text from mac-lan-a";
    dev_a.backend.push_text(
        text_payload,
        Vec::new(),
        Some("Notes".to_string()),
        None,
    );
    let captured_text = match dev_a
        .state
        .poll_clipboard_once_and_sync()
        .await
        .expect("capture & push text on A")
    {
        CaptureOutcome::Captured(item) => *item,
        other => panic!("expected text capture on A, got {other:?}"),
    };

    wait_until(Duration::from_secs(5), "remote LAN text arrived on B", || {
        dev_b
            .state
            .clipboard()
            .get_item(&captured_text.id)
            .ok()
            .flatten()
            .is_some()
    })
    .await;

    let remote_text_b = dev_b
        .state
        .clipboard()
        .get_item(&captured_text.id)
        .expect("read B")
        .expect("item on B");
    assert_eq!(remote_text_b.origin_device_id, "mac-lan-a");
    assert_eq!(remote_text_b.origin_platform, DevicePlatform::Macos);
    assert_eq!(remote_text_b.inline_text.as_deref(), Some(text_payload));
    assert_eq!(
        dev_b.backend.written_texts().last().map(String::as_str),
        Some(text_payload),
        "autoCopyRemoteText must write received LAN text to B's clipboard"
    );

    // Polling B immediately must be suppressed by EchoGuard (zero ping-pong loop!).
    let a_count_before = dev_a.state.clipboard().count_items().expect("count A");
    let echo_outcome = dev_b
        .state
        .poll_clipboard_once_and_sync()
        .await
        .expect("poll B for echo check");
    assert!(
        matches!(echo_outcome, CaptureOutcome::SuppressedEcho { .. }),
        "expected EchoGuard suppression on B, got {echo_outcome:?}"
    );
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_eq!(
        dev_a.state.clipboard().count_items().expect("count A after"),
        a_count_before,
        "suppressed echo must NEVER ping-pong back to A"
    );

    // Reverse direction text sync B -> A.
    let reply_payload = "Reply from win-lan-b over encrypted LAN";
    dev_b.backend.push_text(
        reply_payload,
        Vec::new(),
        Some("Terminal".to_string()),
        None,
    );
    let captured_reply = match dev_b
        .state
        .poll_clipboard_once_and_sync()
        .await
        .expect("capture & push reply on B")
    {
        CaptureOutcome::Captured(item) => *item,
        other => panic!("expected reply capture on B, got {other:?}"),
    };
    wait_until(Duration::from_secs(5), "reply text arrived on A", || {
        dev_a
            .state
            .clipboard()
            .get_item(&captured_reply.id)
            .ok()
            .flatten()
            .is_some()
    })
    .await;

    // -------------------------------------------------------------------------
    // 2. Encrypted LAN image sync: metadata + thumbnail only -> lazy chunked fetch!
    // -------------------------------------------------------------------------
    let png_bytes = encode_multi_chunk_png(360, 260);
    assert!(
        png_bytes.len() > 256 * 1024,
        "test PNG should exceed 256 KiB to exercise multi-chunk LAN blob streaming (got {} bytes)",
        png_bytes.len()
    );
    dev_a.backend.push_image(
        png_bytes.clone(),
        "image/png",
        Vec::new(),
        Some("Screenshot".to_string()),
        None,
    );
    let captured_img = match dev_a
        .state
        .poll_clipboard_once_and_sync()
        .await
        .expect("capture & broadcast image metadata on A")
    {
        CaptureOutcome::Captured(item) => *item,
        other => panic!("expected image capture on A, got {other:?}"),
    };
    assert_eq!(captured_img.kind, ClipKind::Image);
    assert!(captured_img.blob_path.is_some());

    wait_until(
        Duration::from_secs(5),
        "remote LAN image metadata arrived on B",
        || {
            dev_b
                .state
                .clipboard()
                .get_item(&captured_img.id)
                .ok()
                .flatten()
                .is_some()
        },
    )
    .await;

    let lazy_img_b = dev_b
        .state
        .clipboard()
        .get_item(&captured_img.id)
        .expect("read img on B")
        .expect("img on B");
    assert_eq!(lazy_img_b.kind, ClipKind::Image);
    assert_eq!(lazy_img_b.origin_device_id, "mac-lan-a");
    assert!(lazy_img_b.thumb_b64.is_some());
    assert!(
        lazy_img_b.blob_path.is_none(),
        "LAN image MUST remain lazy (blob_path == None) before user executes Copy"
    );
    assert_eq!(
        count_files_in_dir(&dev_b.blobs_dir),
        0,
        "zero full image blobs should exist on B before copy"
    );

    // Executing Copy on B triggers lazy encrypted chunked fetch from A, SHA-256 verification,
    // local disk attach, and clipboard write with EchoGuard!
    let exec_img = dev_b
        .state
        .execute_palette_item_async(
            &format!("clip:{}", captured_img.id),
            PaletteCategory::Clipboard,
            ExecuteMode::Default,
        )
        .await
        .expect("lazy LAN image copy on B");
    assert_eq!(exec_img.response.action, "copied_clip");

    let hydrated_img_b = dev_b
        .state
        .clipboard()
        .get_item(&captured_img.id)
        .expect("read hydrated img")
        .expect("hydrated img");
    let attached_path = hydrated_img_b
        .blob_path
        .as_deref()
        .expect("blob_path must be attached after lazy LAN fetch");
    assert!(Path::new(attached_path).is_file());
    assert_eq!(hydrated_img_b.image_width, Some(360));
    assert_eq!(hydrated_img_b.image_height, Some(260));
    assert_eq!(dev_b.backend.written_images().len(), 1);
    assert_eq!(dev_b.backend.written_images()[0], png_bytes);

    let img_echo = dev_b
        .state
        .poll_clipboard_once_and_sync()
        .await
        .expect("poll B after image copy");
    assert!(
        matches!(img_echo, CaptureOutcome::SuppressedEcho { .. }),
        "expected EchoGuard suppression after lazy LAN image copy, got {img_echo:?}"
    );

    // -------------------------------------------------------------------------
    // 3. Delete propagation across LAN P2P peers!
    // -------------------------------------------------------------------------
    let del_res = dev_a
        .state
        .delete_clip(&captured_text.id)
        .expect("delete text clip on A");
    assert!(del_res.deleted);

    wait_until(
        Duration::from_secs(5),
        "LAN delete tombstone removed clip on B",
        || {
            dev_b
                .state
                .clipboard()
                .get_item(&captured_text.id)
                .ok()
                .flatten()
                .is_none()
        },
    )
    .await;
    // Unrelated items must remain intact on B.
    assert!(
        dev_b
            .state
            .clipboard()
            .get_item(&captured_img.id)
            .expect("img still present on B")
            .is_some()
    );

    dev_b.state.shutdown_async().await;
    dev_a.state.shutdown_async().await;
}

#[tokio::test]
async fn lan_p2p_wrong_pairing_key_rejects_and_leaks_zero_items() {
    let secret_a = "palex-correct-lan-secret-1111";
    let secret_wrong = "palex-wrong-lan-secret-9999";

    let dev_a = TestDevice::new(
        "mac-auth-a",
        DevicePlatform::Macos,
        lan_settings(false, Vec::new()),
        None,
        Some(secret_a),
    );
    let status_a = dev_a.state.sync_manager().reconcile(false).await;
    let port_a = status_a.listen_port.expect("node A port");

    let dev_b = TestDevice::new(
        "win-auth-b",
        DevicePlatform::Windows,
        lan_settings(false, vec![format!("127.0.0.1:{port_a}")]),
        None,
        Some(secret_wrong),
    );
    dev_b.state.sync_manager().reconcile(false).await;

    wait_until(
        Duration::from_secs(5),
        "both peers observe pairing key rejection",
        || {
            let sa = dev_a.state.get_sync_status();
            let sb = dev_b.state.get_sync_status();
            sa.state == SyncStateKind::AuthError
                && sb.state == SyncStateKind::AuthError
                && sa.message.as_deref() == Some("Rejected LAN peer due to pairing key mismatch.")
                && sb.message.as_deref() == Some("Rejected LAN peer due to pairing key mismatch.")
        },
    )
    .await;

    let sa = dev_a.state.get_sync_status();
    let sb = dev_b.state.get_sync_status();
    assert_eq!(sa.connected_peers, 0);
    assert_eq!(sb.connected_peers, 0);
    assert!(!sa.message.as_deref().unwrap_or("").contains(secret_a));
    assert!(!sb.message.as_deref().unwrap_or("").contains(secret_wrong));

    // Capture a sensitive clip on A: zero items may leak to rejected peer B.
    dev_a.backend.push_text(
        "must-never-leak-to-wrong-lan-peer",
        Vec::new(),
        Some("Notes".to_string()),
        None,
    );
    let secret_clip = match dev_a
        .state
        .poll_clipboard_once_and_sync()
        .await
        .expect("capture on A")
    {
        CaptureOutcome::Captured(item) => *item,
        other => panic!("expected capture on A, got {other:?}"),
    };
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(dev_b.state.clipboard().count_items().expect("count B"), 0);
    assert!(
        dev_b
            .state
            .clipboard()
            .get_item(&secret_clip.id)
            .expect("get on B")
            .is_none()
    );

    // Updating B's pairing key via save_lan_secret_async recovers cleanly and connects!
    let (save_resp, updated_b, _) = dev_b
        .state
        .save_lan_secret_async(secret_a)
        .await
        .expect("save matching lan key on B");
    assert!(save_resp.has_lan_secret);
    assert!(updated_b.has_lan_secret);

    wait_until(
        Duration::from_secs(6),
        "B connects cleanly after saving matching LAN secret",
        || {
            let sa = dev_a.state.get_sync_status();
            let sb = dev_b.state.get_sync_status();
            sa.state == SyncStateKind::Connected
                && sb.state == SyncStateKind::Connected
                && sa.connected_peers == 1
                && sb.connected_peers == 1
                && sb.message.is_none()
        },
    )
    .await;

    dev_b.state.shutdown_async().await;
    dev_a.state.shutdown_async().await;
}

#[tokio::test]
async fn dual_mode_free_switching_relay_to_lan_and_back_preserves_both_keychain_secrets() {
    let relay_dir = tempfile::tempdir().expect("relay tempdir");
    let relay = start_server(RelayConfig::for_testing(
        relay_dir.path().to_path_buf(),
        TEST_RELAY_TOKEN,
    ))
    .await
    .expect("start in-process palex-relay");
    let relay_url = format!("http://{}", relay.addr());

    // Dedicated Relay peer connected to the private relay throughout the test.
    let relay_peer = TestDevice::new(
        "win-relay-peer",
        DevicePlatform::Windows,
        AppSettings {
            sync_enabled: true,
            sync_mode: SyncMode::Relay,
            relay_url: relay_url.clone(),
            ..AppSettings::default()
        },
        Some(TEST_RELAY_TOKEN),
        None,
    );
    relay_peer.state.sync_manager().reconcile(false).await;

    // Dedicated LAN peer listening on an ephemeral loopback port throughout the test.
    let lan_peer = TestDevice::new(
        "win-lan-peer",
        DevicePlatform::Windows,
        lan_settings(false, Vec::new()),
        None,
        Some(TEST_LAN_SECRET),
    );
    let lan_peer_status = lan_peer.state.sync_manager().reconcile(false).await;
    let lan_peer_port = lan_peer_status
        .listen_port
        .expect("lan_peer bound port");

    // Node A starts in Private Relay mode with BOTH Keychain secrets independently stored.
    let node_a = TestDevice::new(
        "mac-dual-a",
        DevicePlatform::Macos,
        AppSettings {
            sync_enabled: true,
            sync_mode: SyncMode::Relay,
            relay_url: relay_url.clone(),
            lan_port: 0,
            lan_discovery_enabled: false,
            lan_peers: vec![format!("127.0.0.1:{lan_peer_port}")],
            ..AppSettings::default()
        },
        Some(TEST_RELAY_TOKEN),
        Some(TEST_LAN_SECRET),
    );
    node_a.state.sync_manager().reconcile(false).await;

    let initial_a = node_a.state.get_settings().expect("get A settings");
    assert!(initial_a.has_sync_token);
    assert!(initial_a.has_lan_secret);

    // -------------------------------------------------------------------------
    // Phase 1: Private Relay active -> Node A syncs a clip to relay_peer.
    // -------------------------------------------------------------------------
    wait_until(
        Duration::from_secs(5),
        "Node A and relay_peer connected to palex-relay",
        || {
            node_a.state.get_sync_status().mode == SyncMode::Relay
                && node_a.state.get_sync_status().state == SyncStateKind::Connected
                && relay_peer.state.get_sync_status().state == SyncStateKind::Connected
                && relay.server().connected_devices() == 2
        },
    )
    .await;

    node_a.backend.push_text(
        "Phase 1 relay clip from mac-dual-a",
        Vec::new(),
        Some("Notes".to_string()),
        None,
    );
    let relay_clip_1 = match node_a
        .state
        .poll_clipboard_once_and_sync()
        .await
        .expect("push relay clip 1")
    {
        CaptureOutcome::Captured(item) => *item,
        other => panic!("expected relay clip 1 capture, got {other:?}"),
    };

    wait_until(
        Duration::from_secs(5),
        "relay_peer received Phase 1 clip",
        || {
            relay_peer
                .state
                .clipboard()
                .get_item(&relay_clip_1.id)
                .ok()
                .flatten()
                .is_some()
        },
    )
    .await;

    // -------------------------------------------------------------------------
    // Phase 2: Live switch Relay -> LanP2p (Relay drops, BOTH secrets kept, LAN syncs!)
    // -------------------------------------------------------------------------
    let mut a_lan_settings = node_a.state.get_settings().expect("get A settings");
    a_lan_settings.sync_mode = SyncMode::LanP2p;
    let (saved_lan, _, status_lan) = node_a
        .state
        .update_settings_async(a_lan_settings)
        .await
        .expect("switch Node A to LanP2p");
    assert_eq!(saved_lan.sync_mode, SyncMode::LanP2p);
    assert!(
        saved_lan.has_sync_token && saved_lan.has_lan_secret,
        "switching Relay -> LAN P2P must preserve BOTH Keychain secrets"
    );
    assert_eq!(status_lan.mode, SyncMode::LanP2p);
    let node_a_lan_port = status_lan
        .listen_port
        .expect("Node A must expose bound LAN TCP listen port");

    // Verify settings.json NEVER leaks either secret or secret flags.
    let raw_json = std::fs::read_to_string(&node_a.settings_path).expect("read settings.json");
    assert!(!raw_json.contains(TEST_RELAY_TOKEN));
    assert!(!raw_json.contains(TEST_LAN_SECRET));
    assert!(!raw_json.contains("hasSyncToken"));
    assert!(!raw_json.contains("hasLanSecret"));
    assert!(raw_json.contains("\"syncMode\": \"lan_p2p\""));

    wait_until(
        Duration::from_secs(6),
        "Relay disconnected cleanly and LAN P2P connected to lan_peer",
        || {
            relay.server().connected_devices() == 1
                && node_a.state.get_sync_status().mode == SyncMode::LanP2p
                && node_a.state.get_sync_status().state == SyncStateKind::Connected
                && node_a.state.get_sync_status().connected_peers == 1
                && lan_peer.state.get_sync_status().connected_peers == 1
        },
    )
    .await;

    node_a.backend.push_text(
        "Phase 2 direct encrypted LAN clip",
        Vec::new(),
        Some("Notes".to_string()),
        None,
    );
    let lan_clip = match node_a
        .state
        .poll_clipboard_once_and_sync()
        .await
        .expect("push LAN clip")
    {
        CaptureOutcome::Captured(item) => *item,
        other => panic!("expected LAN clip capture, got {other:?}"),
    };

    wait_until(
        Duration::from_secs(5),
        "lan_peer received direct LAN clip",
        || {
            lan_peer
                .state
                .clipboard()
                .get_item(&lan_clip.id)
                .ok()
                .flatten()
                .is_some()
        },
    )
    .await;
    // Relay peer must NOT receive LAN-only traffic.
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert!(
        relay_peer
            .state
            .clipboard()
            .get_item(&lan_clip.id)
            .expect("check relay_peer")
            .is_none()
    );

    // -------------------------------------------------------------------------
    // Phase 3: Live switch BACK LanP2p -> Relay (LAN listener stops, Relay reconnects!)
    // -------------------------------------------------------------------------
    let mut a_relay_again = node_a.state.get_settings().expect("get A settings");
    a_relay_again.sync_mode = SyncMode::Relay;
    let (saved_relay, _, status_relay) = node_a
        .state
        .update_settings_async(a_relay_again)
        .await
        .expect("switch Node A back to Relay");
    assert_eq!(saved_relay.sync_mode, SyncMode::Relay);
    assert!(
        saved_relay.has_sync_token && saved_relay.has_lan_secret,
        "switching LAN P2P -> Relay must preserve BOTH Keychain secrets"
    );
    assert_eq!(status_relay.mode, SyncMode::Relay);
    assert_eq!(status_relay.connected_peers, 0);
    assert_eq!(status_relay.listen_port, None);
    assert!(node_a.state.get_lan_peers().is_empty());

    // Confirm Node A's LAN TCP listener was stopped and its port is immediately bindable again.
    let rebind = StdTcpListener::bind(("127.0.0.1", node_a_lan_port));
    assert!(
        rebind.is_ok(),
        "Node A LAN TCP port {node_a_lan_port} was not released after switching back to Relay"
    );
    drop(rebind);

    wait_until(
        Duration::from_secs(6),
        "lan_peer sees disconnect and Node A reconnects to Relay without re-entering credentials",
        || {
            lan_peer.state.get_sync_status().connected_peers == 0
                && node_a.state.get_sync_status().mode == SyncMode::Relay
                && node_a.state.get_sync_status().state == SyncStateKind::Connected
                && relay.server().connected_devices() == 2
        },
    )
    .await;

    // Confirm clearing LAN secret while in Relay mode leaves Relay connected and token intact.
    let (clear_lan_resp, after_clear_lan, _) = node_a
        .state
        .clear_lan_secret_async()
        .await
        .expect("clear lan secret while in relay mode");
    assert!(!clear_lan_resp.has_lan_secret);
    assert!(!after_clear_lan.has_lan_secret);
    assert!(after_clear_lan.has_sync_token);
    assert_eq!(node_a.state.get_sync_status().state, SyncStateKind::Connected);

    node_a.backend.push_text(
        "Phase 3 relay clip after switching back",
        Vec::new(),
        Some("Notes".to_string()),
        None,
    );
    let relay_clip_2 = match node_a
        .state
        .poll_clipboard_once_and_sync()
        .await
        .expect("push relay clip 2")
    {
        CaptureOutcome::Captured(item) => *item,
        other => panic!("expected relay clip 2 capture, got {other:?}"),
    };

    wait_until(
        Duration::from_secs(5),
        "relay_peer received Phase 3 clip after switchback",
        || {
            relay_peer
                .state
                .clipboard()
                .get_item(&relay_clip_2.id)
                .ok()
                .flatten()
                .is_some()
        },
    )
    .await;

    node_a.state.shutdown_async().await;
    lan_peer.state.shutdown_async().await;
    relay_peer.state.shutdown_async().await;
    relay.shutdown().await.expect("clean relay shutdown");
}

#[tokio::test]
async fn lan_p2p_seamless_auto_replace_large_text_and_thresholded_image() {
    let mut cfg_a = lan_settings(false, Vec::new());
    cfg_a.auto_replace_mode = AutoReplaceClipboardMode::Off;
    let dev_a = TestDevice::new(
        "mac-lan-seamless-a",
        DevicePlatform::Macos,
        cfg_a,
        None,
        Some(TEST_LAN_SECRET),
    );
    let status_a = dev_a.state.sync_manager().reconcile(false).await;
    let port_a = status_a.listen_port.expect("node A bound port");

    let mut cfg_b = lan_settings(true, vec![format!("127.0.0.1:{port_a}")]);
    cfg_b.auto_replace_mode = AutoReplaceClipboardMode::TextAndImages;
    cfg_b.auto_replace_max_image_mb = 4;
    let dev_b = TestDevice::new(
        "win-lan-seamless-b",
        DevicePlatform::Windows,
        cfg_b,
        None,
        Some(TEST_LAN_SECRET),
    );
    dev_b.state.sync_manager().reconcile(false).await;

    wait_until(Duration::from_secs(6), "LAN seamless peers connected", || {
        dev_a.state.get_sync_status().state == SyncStateKind::Connected
            && dev_b.state.get_sync_status().state == SyncStateKind::Connected
            && dev_a.state.get_sync_status().connected_peers == 1
            && dev_b.state.get_sync_status().connected_peers == 1
    })
    .await;

    // 1. > 64 KiB UTF-8 text transfers over encrypted LAN blob chunks and replaces B byte-exact!
    let mut large_text = "L".repeat(MAX_INLINE_TEXT_BYTES + 512);
    large_text.push_str("-\u{4e2d}\u{6587}-\u{1F680}-LAN-EXACT-END");
    dev_a
        .backend
        .push_text(large_text.clone(), Vec::new(), Some("Code".to_string()), None);
    let large_clip = match dev_a
        .state
        .poll_clipboard_once_and_sync()
        .await
        .expect("capture large LAN text")
    {
        CaptureOutcome::Captured(item) => *item,
        other => panic!("expected large text capture, got {other:?}"),
    };

    wait_until(
        Duration::from_secs(6),
        "B fetched full LAN text blob and replaced clipboard byte-exact",
        || dev_b.backend.written_texts().last().map(String::as_str) == Some(large_text.as_str()),
    )
    .await;
    assert!(
        dev_b
            .state
            .clipboard()
            .get_item(&large_clip.id)
            .expect("get large clip on B")
            .expect("large clip on B")
            .blob_path
            .is_some()
    );
    assert!(matches!(
        dev_b
            .state
            .poll_clipboard_once_and_sync()
            .await
            .expect("echo check large LAN text"),
        CaptureOutcome::SuppressedEcho { .. }
    ));

    // 2. Multi-chunk (> 256 KiB, within 4 MiB cap) PNG auto-downloads and replaces B's clipboard!
    let png_bytes = encode_multi_chunk_png(360, 260);
    assert!(png_bytes.len() > 256 * 1024 && png_bytes.len() < 4 * 1024 * 1024);
    dev_a.backend.push_image(
        png_bytes.clone(),
        "image/png",
        Vec::new(),
        Some("Screenshot".to_string()),
        None,
    );
    let img_clip = match dev_a
        .state
        .poll_clipboard_once_and_sync()
        .await
        .expect("capture LAN image")
    {
        CaptureOutcome::Captured(item) => *item,
        other => panic!("expected image capture, got {other:?}"),
    };

    wait_until(
        Duration::from_secs(6),
        "B auto-downloaded multi-chunk PNG over encrypted LAN and replaced clipboard",
        || dev_b.backend.written_images().last() == Some(&png_bytes),
    )
    .await;
    let stored_img_b = dev_b
        .state
        .clipboard()
        .get_item(&img_clip.id)
        .expect("get img on B")
        .expect("img on B");
    assert!(stored_img_b.blob_path.is_some());
    assert!(matches!(
        dev_b
            .state
            .poll_clipboard_once_and_sync()
            .await
            .expect("echo check LAN image"),
        CaptureOutcome::SuppressedEcho { .. }
    ));

    dev_b.state.shutdown_async().await;
    dev_a.state.shutdown_async().await;
}
