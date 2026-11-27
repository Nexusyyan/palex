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
    _dir: TempDir,
    backend: Arc<MemoryClipboardBackend>,
    state: Arc<DesktopState>,
    settings_path: std::path::PathBuf,
    blobs_dir: std::path::PathBuf,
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
            _dir: dir,
            backend,
            state,
            settings_path,
            blobs_dir,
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
