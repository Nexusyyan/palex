//! End-to-end cross-crate sync integration tests running a real in-process `palex-relay`
//! server with two independent `DesktopState` devices (`mac-dev-a` and `win-dev-b`).

use std::io::Cursor;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use image::{ImageFormat, Rgba, RgbaImage};
use palex_clipboard::{
    CaptureOutcome, ClipboardConfig, ClipboardService, MemoryClipboardBackend,
};
use palex_core::{FrecencyStore, LauncherEngine};
use palex_lib::settings::AppSettings;
use palex_lib::state::{DesktopState, ExecuteMode, PaletteCategory};
use palex_lib::sync_manager::SyncStateKind;
use palex_lib::token_store::MemoryTokenStore;
use palex_protocol::{ClipKind, DevicePlatform};
use palex_relay::{RelayConfig, start_server};
use tempfile::TempDir;

struct TestDevice {
    _dir: Option<TempDir>,
    backend: Arc<MemoryClipboardBackend>,
    state: Arc<DesktopState>,
    settings_path: std::path::PathBuf,
    blobs_dir: std::path::PathBuf,
    clipboard_db_path: std::path::PathBuf,
}

impl TestDevice {
    fn new(
        device_id: &str,
        platform: DevicePlatform,
        relay_url: &str,
        token: Option<&str>,
        sync_enabled: bool,
        auto_copy_remote_text: bool,
    ) -> Self {
        let dir = tempfile::tempdir().expect("device tempdir");
        let base_path = dir.path().to_path_buf();
        let mut dev = Self::open_in_dir(
            &base_path,
            device_id,
            platform,
            relay_url,
            token,
            sync_enabled,
            auto_copy_remote_text,
        );
        dev._dir = Some(dir);
        dev
    }

    fn open_in_dir(
        dir_path: &Path,
        device_id: &str,
        platform: DevicePlatform,
        relay_url: &str,
        token: Option<&str>,
        sync_enabled: bool,
        auto_copy_remote_text: bool,
    ) -> Self {
        let clip_dir = dir_path.join("clipboard");
        let blobs_dir = clip_dir.join("blobs");
        let clipboard_db_path = clip_dir.join("clipboard.db");
        let settings_path = dir_path.join("settings.json");
        let sync_state_path = dir_path.join("sync-states");

        let backend = Arc::new(MemoryClipboardBackend::new());
        let mut clip_cfg = ClipboardConfig::new(&clip_dir, device_id);
        clip_cfg.platform = platform;
        let clipboard =
            Arc::new(ClipboardService::new(clip_cfg, backend.clone()).expect("clipboard service"));

        let launcher =
            LauncherEngine::with_app_dirs(Vec::new(), None, FrecencyStore::new_in_memory());
        let token_store = match token {
            Some(tok) => Arc::new(MemoryTokenStore::with_token(tok).expect("token")),
            None => Arc::new(MemoryTokenStore::new()),
        };

        let settings = AppSettings {
            sync_enabled,
            relay_url: relay_url.to_string(),
            device_id: device_id.to_string(),
            auto_copy_remote_text,
            ..AppSettings::default()
        };

        let state = Arc::new(DesktopState::with_sync(
            launcher,
            clipboard,
            settings,
            settings_path.clone(),
            sync_state_path,
            token_store,
        ));

        Self {
            _dir: None,
            backend,
            state,
            settings_path,
            blobs_dir,
            clipboard_db_path,
        }
    }
}

fn encode_test_png(width: u32, height: u32) -> Vec<u8> {
    let mut img = RgbaImage::new(width, height);
    for y in 0..height {
        for x in 0..width {
            let r = ((x * 255) / width.max(1)) as u8;
            let g = ((y * 255) / height.max(1)) as u8;
            img.put_pixel(x, y, Rgba([r, g, 160, 255]));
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
async fn two_device_bidirectional_sync_lazy_images_offline_catchup_delete_and_auth() {
    let relay_dir = tempfile::tempdir().expect("relay tempdir");
    let valid_token = "palex-e2e-relay-bearer-secret-2026";
    let relay = start_server(RelayConfig::for_testing(
        relay_dir.path().to_path_buf(),
        valid_token,
    ))
    .await
    .expect("start in-process palex-relay");
    let relay_url = format!("http://{}", relay.addr());

    let dev_a = TestDevice::new(
        "mac-dev-a",
        DevicePlatform::Macos,
        &relay_url,
        Some(valid_token),
        true,
        false,
    );
    let dev_b = TestDevice::new(
        "win-dev-b",
        DevicePlatform::Windows,
        &relay_url,
        Some(valid_token),
        true,
        true, // Auto-copy remote text enabled on B!
    );

    // Verify connection test succeeds using saved Keychain/Memory token without exposing token.
    let conn_ok = dev_a.state.test_sync_connection(&relay_url, None).await;
    assert!(conn_ok.ok, "expected healthy relay test: {conn_ok:?}");
    assert_eq!(conn_ok.error_code, None);
    assert!(conn_ok.version.is_some());
    assert!(conn_ok.latency_ms.is_some());
    assert!(!conn_ok.message.contains(valid_token));

    // Start both sync clients and wait until both connect to the real relay.
    dev_a.state.sync_manager().reconcile(false).await;
    dev_b.state.sync_manager().reconcile(false).await;

    wait_until(Duration::from_secs(5), "both devices connected", || {
        dev_a.state.get_sync_status().state == SyncStateKind::Connected
            && dev_b.state.get_sync_status().state == SyncStateKind::Connected
            && relay.server().connected_devices() == 2
    })
    .await;

    // -------------------------------------------------------------------------
    // 1. Text captured on A -> arrives on B -> autoCopyRemoteText + EchoGuard!
    // -------------------------------------------------------------------------
    let text_payload = "Cross-device sync message from mac-dev-a";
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
        .expect("capture & sync text on A")
    {
        CaptureOutcome::Captured(item) => *item,
        other => panic!("expected text capture on A, got {other:?}"),
    };

    wait_until(Duration::from_secs(5), "remote text arrived on B", || {
        dev_b
            .state
            .clipboard()
            .get_item(&captured_text.id)
            .ok()
            .flatten()
            .is_some()
    })
    .await;

    let remote_text_on_b = dev_b
        .state
        .clipboard()
        .get_item(&captured_text.id)
        .expect("get on B")
        .expect("item on B");
    assert_eq!(remote_text_on_b.origin_device_id, "mac-dev-a");
    assert_eq!(remote_text_on_b.origin_platform, DevicePlatform::Macos);
    assert_eq!(remote_text_on_b.inline_text.as_deref(), Some(text_payload));
    assert_eq!(
        dev_b.backend.written_texts().last().map(String::as_str),
        Some(text_payload),
        "autoCopyRemoteText must write received text to B's clipboard"
    );

    // Polling B's clipboard immediately must suppress the auto-copied text via EchoGuard!
    let seq_before_echo_poll = relay.server().latest_seq().expect("latest_seq");
    let echo_outcome = dev_b
        .state
        .poll_clipboard_once_and_sync()
        .await
        .expect("poll B for echo check");
    assert!(
        matches!(echo_outcome, CaptureOutcome::SuppressedEcho { .. }),
        "expected EchoGuard suppression on B, got {echo_outcome:?}"
    );
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(
        relay.server().latest_seq().expect("latest_seq after echo"),
        seq_before_echo_poll,
        "suppressed echo must NEVER push back to relay"
    );

    // -------------------------------------------------------------------------
    // 2. Image captured on A -> blob PUT -> arrives LAZILY on B -> Copy fetches!
    // -------------------------------------------------------------------------
    let png_bytes = encode_test_png(120, 80);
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
        .expect("capture & upload image on A")
    {
        CaptureOutcome::Captured(item) => *item,
        other => panic!("expected image capture on A, got {other:?}"),
    };
    assert_eq!(captured_img.kind, ClipKind::Image);
    assert!(captured_img.blob_path.is_some());

    wait_until(Duration::from_secs(5), "remote image metadata arrived on B", || {
        dev_b
            .state
            .clipboard()
            .get_item(&captured_img.id)
            .ok()
            .flatten()
            .is_some()
    })
    .await;

    let lazy_img_on_b = dev_b
        .state
        .clipboard()
        .get_item(&captured_img.id)
        .expect("get img on B")
        .expect("img on B");
    assert_eq!(lazy_img_on_b.kind, ClipKind::Image);
    assert_eq!(lazy_img_on_b.origin_device_id, "mac-dev-a");
    assert!(lazy_img_on_b.thumb_b64.is_some());
    assert!(
        lazy_img_on_b.blob_path.is_none(),
        "remote image MUST stay lazy (blob_path == None) until user copies"
    );
    assert_eq!(
        count_files_in_dir(&dev_b.blobs_dir),
        0,
        "zero full image blobs should exist on B's disk before copy"
    );

    // Executing Copy on B triggers lazy GET /v1/blobs/{sha256}, local attach, and clipboard write!
    let exec_img = dev_b
        .state
        .execute_palette_item_async(
            &format!("clip:{}", captured_img.id),
            PaletteCategory::Clipboard,
            ExecuteMode::Default,
        )
        .await
        .expect("execute lazy image copy on B");
    assert_eq!(exec_img.response.action, "copied_clip");

    let hydrated_img_on_b = dev_b
        .state
        .clipboard()
        .get_item(&captured_img.id)
        .expect("get hydrated img")
        .expect("hydrated img");
    let attached_path = hydrated_img_on_b
        .blob_path
        .as_deref()
        .expect("blob_path must be attached after lazy fetch");
    assert!(Path::new(attached_path).is_file());
    assert_eq!(hydrated_img_on_b.image_width, Some(120));
    assert_eq!(hydrated_img_on_b.image_height, Some(80));
    assert_eq!(dev_b.backend.written_images().len(), 1);
    assert_eq!(dev_b.backend.written_images()[0], png_bytes);

    // -------------------------------------------------------------------------
    // 3. Offline catch-up: B disconnects, A pushes 2 items, B reconnects -> SyncBatch!
    // -------------------------------------------------------------------------
    let mut b_settings = dev_b.state.get_settings().expect("get B settings");
    b_settings.sync_enabled = false;
    let (saved_b, _, status_b) = dev_b
        .state
        .update_settings_async(b_settings.clone())
        .await
        .expect("disable sync on B");
    assert!(!saved_b.sync_enabled);
    assert_eq!(status_b.state, SyncStateKind::Disabled);

    // Confirm settings.json on disk NEVER persists token or hasSyncToken.
    let raw_settings_json = std::fs::read_to_string(&dev_b.settings_path).expect("read settings.json");
    assert!(!raw_settings_json.contains(valid_token));
    assert!(!raw_settings_json.contains("hasSyncToken"));

    wait_until(Duration::from_secs(5), "B disconnected from relay", || {
        relay.server().connected_devices() == 1
    })
    .await;

    dev_a.backend.push_text("Offline catch-up item #1", Vec::new(), None, None);
    let offline_1 = match dev_a
        .state
        .poll_clipboard_once_and_sync()
        .await
        .expect("push offline 1")
    {
        CaptureOutcome::Captured(item) => *item,
        other => panic!("expected offline_1 capture, got {other:?}"),
    };

    dev_a.backend.push_text("Offline catch-up item #2", Vec::new(), None, None);
    let offline_2 = match dev_a
        .state
        .poll_clipboard_once_and_sync()
        .await
        .expect("push offline 2")
    {
        CaptureOutcome::Captured(item) => *item,
        other => panic!("expected offline_2 capture, got {other:?}"),
    };

    let expected_seq = relay.server().latest_seq().expect("seq after offline pushes");
    wait_until(Duration::from_secs(5), "A acknowledged both offline items", || {
        dev_a.state.get_sync_status().pending_count == 0
            && dev_a.state.get_sync_status().latest_seq >= expected_seq
            && relay.server().latest_seq().unwrap_or(0) >= 4
    })
    .await;

    // Re-enable sync on B: SyncBatch catches up both items cleanly!
    b_settings.sync_enabled = true;
    dev_b
        .state
        .update_settings_async(b_settings)
        .await
        .expect("re-enable sync on B");

    wait_until(Duration::from_secs(5), "B caught up both offline items", || {
        dev_b.state.get_sync_status().state == SyncStateKind::Connected
            && dev_b
                .state
                .clipboard()
                .get_item(&offline_1.id)
                .ok()
                .flatten()
                .is_some()
            && dev_b
                .state
                .clipboard()
                .get_item(&offline_2.id)
                .ok()
                .flatten()
                .is_some()
    })
    .await;

    // -------------------------------------------------------------------------
    // 4. Delete propagation: A deletes an item -> tombstone removes it from B's SQLite!
    // -------------------------------------------------------------------------
    let del_res = dev_a
        .state
        .delete_clip(&offline_1.id)
        .expect("delete offline_1 on A");
    assert!(del_res.deleted);

    wait_until(Duration::from_secs(5), "tombstone deleted offline_1 on B", || {
        dev_b
            .state
            .clipboard()
            .get_item(&offline_1.id)
            .ok()
            .flatten()
            .is_none()
    })
    .await;
    // offline_2 must still remain on B!
    assert!(
        dev_b
            .state
            .clipboard()
            .get_item(&offline_2.id)
            .expect("get offline_2")
            .is_some()
    );

    // Clearing token on B stops active sync cleanly and updates hasSyncToken to false.
    let (clear_resp, cleared_settings, cleared_status) = dev_b
        .state
        .clear_sync_token_async()
        .await
        .expect("clear token on B");
    assert!(!clear_resp.has_sync_token);
    assert!(!cleared_settings.has_sync_token);
    assert_eq!(cleared_status.state, SyncStateKind::Disabled);

    // -------------------------------------------------------------------------
    // 5. Auth error: wrong token -> test_sync_connection unauthorized + AuthError without hot-loop!
    // -------------------------------------------------------------------------
    let wrong_token = "wrong-invalid-token-9999";
    let test_bad = dev_b
        .state
        .test_sync_connection(&relay_url, Some(wrong_token))
        .await;
    assert!(!test_bad.ok);
    assert_eq!(test_bad.error_code.as_deref(), Some("unauthorized"));
    assert!(
        !test_bad.message.contains(wrong_token),
        "raw token must never leak in error message"
    );

    let (saved_bad_resp, _, _) = dev_b
        .state
        .save_sync_token_async(wrong_token)
        .await
        .expect("save wrong token on B");
    assert!(saved_bad_resp.has_sync_token);

    wait_until(Duration::from_secs(5), "B transitions to auth_error", || {
        dev_b.state.get_sync_status().state == SyncStateKind::AuthError
    })
    .await;

    // Wait briefly and confirm B remains parked in AuthError (no reconnect hot-loop).
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_eq!(dev_b.state.get_sync_status().state, SyncStateKind::AuthError);
    assert_eq!(relay.server().connected_devices(), 1);

    // Clean shutdown of both devices and relay server.
    dev_a.state.shutdown_async().await;
    dev_b.state.shutdown_async().await;
    relay.shutdown().await.expect("clean relay shutdown");
}

#[tokio::test]
async fn switching_relay_isolates_pending_queue_and_cursor_across_two_independent_relays() {
    let relay_a_dir = tempfile::tempdir().expect("relay A tempdir");
    let relay_b_dir = tempfile::tempdir().expect("relay B tempdir");
    let token_a = "relay-a-e2e-token-2026";
    let token_b = "relay-b-e2e-token-2026";

    let relay_a = start_server(RelayConfig::for_testing(
        relay_a_dir.path().to_path_buf(),
        token_a,
    ))
    .await
    .expect("start relay A");
    let relay_a_addr = relay_a.addr();
    let relay_a_url = format!("http://{relay_a_addr}");

    let relay_b = start_server(RelayConfig::for_testing(
        relay_b_dir.path().to_path_buf(),
        token_b,
    ))
    .await
    .expect("start relay B");
    let relay_b_url = format!("http://{}", relay_b.addr());

    // Seed Relay A with 4 items (seq 1..4) via peer_a.
    let peer_a = TestDevice::new(
        "peer-on-a",
        DevicePlatform::Macos,
        &relay_a_url,
        Some(token_a),
        true,
        false,
    );
    peer_a.state.sync_manager().reconcile(false).await;
    wait_until(Duration::from_secs(5), "peer_a connected", || {
        peer_a.state.get_sync_status().state == SyncStateKind::Connected
    })
    .await;
    let mut relay_a_ids = Vec::new();
    for i in 1..=4 {
        peer_a
            .backend
            .push_text(format!("Relay A item #{i}"), Vec::new(), None, None);
        if let CaptureOutcome::Captured(item) = peer_a
            .state
            .poll_clipboard_once_and_sync()
            .await
            .expect("seed A")
        {
            relay_a_ids.push(item.id);
        }
    }
    wait_until(Duration::from_secs(5), "relay A seeded to seq 4", || {
        relay_a.server().latest_seq().unwrap_or(0) >= 4
            && peer_a.state.get_sync_status().pending_count == 0
    })
    .await;

    // Seed Relay B with 2 disjoint items (seq 1..2 < Relay A's seq 4!) via peer_b.
    let peer_b = TestDevice::new(
        "peer-on-b",
        DevicePlatform::Macos,
        &relay_b_url,
        Some(token_b),
        true,
        false,
    );
    peer_b.state.sync_manager().reconcile(false).await;
    wait_until(Duration::from_secs(5), "peer_b connected", || {
        peer_b.state.get_sync_status().state == SyncStateKind::Connected
    })
    .await;
    let mut relay_b_ids = Vec::new();
    for i in 1..=2 {
        peer_b
            .backend
            .push_text(format!("Relay B disjoint item #{i}"), Vec::new(), None, None);
        if let CaptureOutcome::Captured(item) = peer_b
            .state
            .poll_clipboard_once_and_sync()
            .await
            .expect("seed B")
        {
            relay_b_ids.push(item.id);
        }
    }
    wait_until(Duration::from_secs(5), "relay B seeded to seq 2", || {
        relay_b.server().latest_seq().unwrap_or(0) >= 2
            && peer_b.state.get_sync_status().pending_count == 0
    })
    .await;

    // 1. Connect switcher device to Relay A -> catches up seq 1..4.
    let switcher = TestDevice::new(
        "win-switcher",
        DevicePlatform::Windows,
        &relay_a_url,
        Some(token_a),
        true,
        false,
    );
    switcher.state.sync_manager().reconcile(false).await;
    wait_until(Duration::from_secs(5), "switcher caught up Relay A", || {
        switcher.state.get_sync_status().state == SyncStateKind::Connected
            && switcher.state.get_sync_status().latest_seq >= 4
            && relay_a_ids.iter().all(|id| {
                switcher
                    .state
                    .clipboard()
                    .get_item(id)
                    .ok()
                    .flatten()
                    .is_some()
            })
    })
    .await;

    // 2. Take Relay A offline and capture a pending text item bound to Relay A.
    peer_a.state.shutdown_async().await;
    relay_a.shutdown().await.expect("stop relay A");
    wait_until(Duration::from_secs(5), "switcher detects Relay A offline", || {
        switcher.state.get_sync_status().state == SyncStateKind::Reconnecting
    })
    .await;

    switcher.backend.push_text(
        "Pending secret strictly for Relay A",
        Vec::new(),
        Some("Notes".to_string()),
        None,
    );
    let pending_a_item = match switcher
        .state
        .poll_clipboard_once_and_sync()
        .await
        .expect("capture pending item for A")
    {
        CaptureOutcome::Captured(item) => *item,
        other => panic!("expected Captured, got {other:?}"),
    };
    assert_eq!(switcher.state.get_sync_status().pending_count, 1);

    // 3. Switch switcher device to Relay B (new URL + token):
    //    - Must start at cursor 0 on Relay B and catch up both disjoint items (seq 1..2).
    //    - Must NOT send Relay A's pending item to Relay B.
    let mut next_settings = switcher.state.get_settings().expect("get settings");
    next_settings.relay_url = relay_b_url.clone();
    switcher
        .state
        .update_settings_async(next_settings.clone())
        .await
        .expect("switch url to B");
    switcher
        .state
        .save_sync_token_async(token_b)
        .await
        .expect("switch token to B");

    wait_until(
        Duration::from_secs(5),
        "switcher connected to Relay B and caught up all disjoint items",
        || {
            switcher.state.get_sync_status().state == SyncStateKind::Connected
                && switcher.state.get_sync_status().pending_count == 0
                && relay_b_ids.iter().all(|id| {
                    switcher
                        .state
                        .clipboard()
                        .get_item(id)
                        .ok()
                        .flatten()
                        .is_some()
                })
        },
    )
    .await;

    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_eq!(
        relay_b.server().latest_seq().expect("relay B latest_seq"),
        2,
        "Relay B must NEVER receive pending items queued for Relay A"
    );
    assert!(
        peer_b
            .state
            .clipboard()
            .get_item(&pending_a_item.id)
            .expect("peer_b get")
            .is_none(),
        "peer on Relay B must never see Relay A's pending clipboard item"
    );

    // 4. Bring Relay A back online and switch back to Relay A -> pending item flushes to Relay A!
    let mut cfg_a_restart = RelayConfig::for_testing(relay_a_dir.path().to_path_buf(), token_a);
    cfg_a_restart.bind_addr = relay_a_addr;
    let relay_a_restarted = start_server(cfg_a_restart)
        .await
        .expect("restart relay A on original addr");

    next_settings.relay_url = relay_a_url.clone();
    switcher
        .state
        .update_settings_async(next_settings)
        .await
        .expect("switch url back to A");
    switcher
        .state
        .save_sync_token_async(token_a)
        .await
        .expect("switch token back to A");

    wait_until(
        Duration::from_secs(5),
        "switcher flushed original Relay A pending item back to Relay A",
        || {
            switcher.state.get_sync_status().state == SyncStateKind::Connected
                && switcher.state.get_sync_status().pending_count == 0
                && relay_a_restarted.server().latest_seq().unwrap_or(0) >= 5
        },
    )
    .await;

    switcher.state.shutdown_async().await;
    peer_b.state.shutdown_async().await;
    relay_a_restarted.shutdown().await.expect("shutdown relay A");
    relay_b.shutdown().await.expect("shutdown relay B");
}

#[tokio::test]
async fn sqlite_write_failure_prevents_cursor_advance_and_replays_insert_and_delete_after_restart()
{
    let relay_dir = tempfile::tempdir().expect("relay tempdir");
    let token = "sqlite-fault-token-2026";
    let relay = start_server(RelayConfig::for_testing(
        relay_dir.path().to_path_buf(),
        token,
    ))
    .await
    .expect("start relay");
    let relay_url = format!("http://{}", relay.addr());

    let dev_a = TestDevice::new(
        "mac-sender",
        DevicePlatform::Macos,
        &relay_url,
        Some(token),
        true,
        false,
    );
    let dev_b_dir = tempfile::tempdir().expect("dev B persistent dir");
    let dev_b = TestDevice::open_in_dir(
        dev_b_dir.path(),
        "win-receiver",
        DevicePlatform::Windows,
        &relay_url,
        Some(token),
        true,
        false,
    );

    dev_a.state.sync_manager().reconcile(false).await;
    dev_b.state.sync_manager().reconcile(false).await;
    wait_until(Duration::from_secs(5), "both connected", || {
        dev_a.state.get_sync_status().state == SyncStateKind::Connected
            && dev_b.state.get_sync_status().state == SyncStateKind::Connected
    })
    .await;

    // 1. Sync an initial item (seq=1) to B cleanly before injecting faults.
    dev_a.backend.push_text("initial-to-be-deleted", Vec::new(), None, None);
    let initial_item = match dev_a
        .state
        .poll_clipboard_once_and_sync()
        .await
        .expect("push initial")
    {
        CaptureOutcome::Captured(item) => *item,
        other => panic!("expected Captured, got {other:?}"),
    };
    wait_until(Duration::from_secs(5), "B committed seq=1", || {
        dev_b
            .state
            .clipboard()
            .get_item(&initial_item.id)
            .ok()
            .flatten()
            .is_some()
            && dev_b.state.get_sync_status().latest_seq >= 1
    })
    .await;
    let b_state_path = dev_b
        .state
        .sync_manager()
        .resolved_relay_state_path()
        .expect("resolved relay state path");

    // 2. Inject REAL SQLite write failures on B's clipboard.db (blocking both INSERT and DELETE).
    {
        let conn = rusqlite::Connection::open(&dev_b.clipboard_db_path).expect("open B sqlite");
        conn.execute_batch(
            "CREATE TRIGGER inject_fail_insert BEFORE INSERT ON clipboard_items
             BEGIN
                 SELECT RAISE(ABORT, 'simulated sqlite insert disk full');
             END;
             CREATE TRIGGER inject_fail_delete BEFORE DELETE ON clipboard_items
             BEGIN
                 SELECT RAISE(ABORT, 'simulated sqlite delete disk full');
             END;",
        )
        .expect("install fault triggers");
    }

    // 3. Device A pushes a new item (seq=2) and deletes the initial item (seq=3).
    dev_a.backend.push_text("must-replay-insert", Vec::new(), None, None);
    let new_item = match dev_a
        .state
        .poll_clipboard_once_and_sync()
        .await
        .expect("push new item")
    {
        CaptureOutcome::Captured(item) => *item,
        other => panic!("expected Captured, got {other:?}"),
    };
    dev_a
        .state
        .delete_clip(&initial_item.id)
        .expect("delete initial on A");
    wait_until(Duration::from_secs(5), "relay reached seq 3", || {
        relay.server().latest_seq().unwrap_or(0) >= 3
            && dev_a.state.get_sync_status().pending_count == 0
    })
    .await;

    // B must fail to apply seq=2, transition to Reconnecting, and keep persisted cursor == 1!
    wait_until(
        Duration::from_secs(5),
        "B transitioned to Reconnecting on SQLite insert failure",
        || dev_b.state.get_sync_status().state == SyncStateKind::Reconnecting,
    )
    .await;
    assert_eq!(dev_b.state.get_sync_status().latest_seq, 1);
    assert!(
        dev_b
            .state
            .clipboard()
            .get_item(&new_item.id)
            .expect("get new")
            .is_none()
    );
    assert!(
        dev_b
            .state
            .clipboard()
            .get_item(&initial_item.id)
            .expect("get initial")
            .is_some()
    );

    // Simulate process restart #1: shut down B, drop ONLY the INSERT trigger (DELETE still fails).
    dev_b.state.shutdown_async().await;
    drop(dev_b);
    let persisted_after_insert_fail =
        palex_sync::SyncStateStore::open(Some(b_state_path.clone())).expect("read state");
    assert_eq!(persisted_after_insert_fail.last_seq(), 1);

    {
        let conn = rusqlite::Connection::open(dev_b_dir.path().join("clipboard").join("clipboard.db"))
            .expect("open B sqlite");
        conn.execute("DROP TRIGGER inject_fail_insert", [])
            .expect("drop insert trigger");
    }

    let dev_b2 = TestDevice::open_in_dir(
        dev_b_dir.path(),
        "win-receiver",
        DevicePlatform::Windows,
        &relay_url,
        Some(token),
        true,
        false,
    );
    dev_b2.state.sync_manager().reconcile(false).await;
    wait_until(
        Duration::from_secs(5),
        "B2 replayed seq=2 insert then paused at seq=2 due to delete failure",
        || {
            dev_b2
                .state
                .clipboard()
                .get_item(&new_item.id)
                .ok()
                .flatten()
                .is_some()
                && dev_b2.state.get_sync_status().state == SyncStateKind::Reconnecting
        },
    )
    .await;
    assert_eq!(dev_b2.state.get_sync_status().latest_seq, 2);
    assert!(
        dev_b2
            .state
            .clipboard()
            .get_item(&initial_item.id)
            .expect("initial still present")
            .is_some()
    );

    // Simulate process restart #2: shut down B2, drop DELETE trigger, boot fresh B3.
    dev_b2.state.shutdown_async().await;
    drop(dev_b2);
    let persisted_after_delete_fail =
        palex_sync::SyncStateStore::open(Some(b_state_path.clone())).expect("read state");
    assert_eq!(persisted_after_delete_fail.last_seq(), 2);

    {
        let conn = rusqlite::Connection::open(dev_b_dir.path().join("clipboard").join("clipboard.db"))
            .expect("open B sqlite");
        conn.execute("DROP TRIGGER inject_fail_delete", [])
            .expect("drop delete trigger");
    }

    let dev_b3 = TestDevice::open_in_dir(
        dev_b_dir.path(),
        "win-receiver",
        DevicePlatform::Windows,
        &relay_url,
        Some(token),
        true,
        false,
    );
    dev_b3.state.sync_manager().reconcile(false).await;
    wait_until(
        Duration::from_secs(5),
        "B3 replayed seq=3 delete cleanly after restart",
        || {
            dev_b3.state.get_sync_status().state == SyncStateKind::Connected
                && dev_b3.state.get_sync_status().latest_seq >= 3
                && dev_b3
                    .state
                    .clipboard()
                    .get_item(&initial_item.id)
                    .ok()
                    .flatten()
                    .is_none()
        },
    )
    .await;
    assert!(
        dev_b3
            .state
            .clipboard()
            .get_item(&new_item.id)
            .expect("new_item preserved")
            .is_some()
    );

    dev_a.state.shutdown_async().await;
    dev_b3.state.shutdown_async().await;
    relay.shutdown().await.expect("shutdown relay");
}

#[tokio::test]
async fn offline_image_copy_survives_restart_and_uploads_on_relay_recovery() {
    let relay_dir = tempfile::tempdir().expect("relay tempdir");
    let token = "offline-image-e2e-token-2026";

    // Start relay briefly to acquire a guaranteed free local port, then shut it down so it is OFFLINE.
    let probe_relay = start_server(RelayConfig::for_testing(
        relay_dir.path().to_path_buf(),
        token,
    ))
    .await
    .expect("start probe relay");
    let relay_addr = probe_relay.addr();
    let relay_url = format!("http://{relay_addr}");
    probe_relay
        .shutdown()
        .await
        .expect("stop relay to simulate offline");

    // 1. Start Device A while Relay is completely offline.
    let dev_a_dir = tempfile::tempdir().expect("dev A persistent dir");
    let dev_a = TestDevice::open_in_dir(
        dev_a_dir.path(),
        "win-offline-sender",
        DevicePlatform::Windows,
        &relay_url,
        Some(token),
        true,
        false,
    );
    dev_a.state.sync_manager().reconcile(false).await;

    // 2. Copy an image while Relay is offline: must durably enqueue without failing/dropping.
    let png_bytes = encode_test_png(110, 70);
    dev_a.backend.push_image(
        png_bytes.clone(),
        "image/png",
        Vec::new(),
        Some("SnippingTool".to_string()),
        None,
    );
    let captured_img = match dev_a
        .state
        .poll_clipboard_once_and_sync()
        .await
        .expect("offline image capture and durable enqueue must succeed")
    {
        CaptureOutcome::Captured(item) => *item,
        other => panic!("expected image Captured, got {other:?}"),
    };
    assert_eq!(captured_img.kind, ClipKind::Image);
    assert_eq!(dev_a.state.get_sync_status().pending_count, 1);

    // 3. Simulate full application restart while Relay is still offline!
    dev_a.state.shutdown_async().await;
    drop(dev_a);

    let dev_a_restarted = TestDevice::open_in_dir(
        dev_a_dir.path(),
        "win-offline-sender",
        DevicePlatform::Windows,
        &relay_url,
        Some(token),
        true,
        false,
    );
    assert_eq!(
        dev_a_restarted.state.get_sync_status().pending_count,
        1,
        "pending image task must survive process restart"
    );
    dev_a_restarted.state.sync_manager().reconcile(false).await;

    // 4. Bring Relay back online on the original address and connect Device B.
    let mut recovered_cfg = RelayConfig::for_testing(relay_dir.path().to_path_buf(), token);
    recovered_cfg.bind_addr = relay_addr;
    let recovered_relay = start_server(recovered_cfg)
        .await
        .expect("restart recovered relay");

    wait_until(
        Duration::from_secs(10),
        "restarted Device A uploaded offline image blob and got Ack on Relay recovery",
        || {
            dev_a_restarted.state.get_sync_status().state == SyncStateKind::Connected
                && dev_a_restarted.state.get_sync_status().pending_count == 0
                && recovered_relay.server().latest_seq().unwrap_or(0) >= 1
        },
    )
    .await;

    // 5. Connect Device B -> receives image metadata AND lazily downloads the exact full PNG!
    let dev_b = TestDevice::new(
        "mac-receiver",
        DevicePlatform::Macos,
        &relay_url,
        Some(token),
        true,
        false,
    );
    dev_b.state.sync_manager().reconcile(false).await;
    wait_until(
        Duration::from_secs(5),
        "Device B received recovered offline image metadata",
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

    let exec = dev_b
        .state
        .execute_palette_item_async(
            &format!("clip:{}", captured_img.id),
            PaletteCategory::Clipboard,
            ExecuteMode::Default,
        )
        .await
        .expect("lazy fetch and copy recovered image on Device B");
    assert_eq!(exec.response.action, "copied_clip");
    assert_eq!(dev_b.backend.written_images().len(), 1);
    assert_eq!(dev_b.backend.written_images()[0], png_bytes);

    dev_a_restarted.state.shutdown_async().await;
    dev_b.state.shutdown_async().await;
    recovered_relay
        .shutdown()
        .await
        .expect("shutdown recovered relay");
}
