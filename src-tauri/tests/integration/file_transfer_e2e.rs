//! End-to-end loopback integration tests for Palex cross-device streaming file transfer
//! over encrypted LAN P2P (`LanNode` + ChaCha20-Poly1305) and Relay HTTP streaming (`/v1/files/{sha256}`).

use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use palex_clipboard::{ClipboardConfig, ClipboardService, MemoryClipboardBackend, sha256_hex};
use palex_core::{FrecencyStore, LauncherEngine};
use palex_lib::file_transfer::{TransferChannel, TransferDirection, TransferStatus};
use palex_lib::settings::{AppSettings, FileTransferSettings, SyncMode};
use palex_lib::state::{DesktopState, PaletteTab};
use palex_lib::sync_manager::SyncStateKind;
use palex_lib::token_store::MemoryTokenStore;
use palex_protocol::{ClipKind, DevicePlatform};
use palex_relay::{RelayConfig, start_server};
use tempfile::TempDir;

const TEST_LAN_SECRET: &str = "palex-file-transfer-e2e-secret-2026";
const TEST_RELAY_TOKEN: &str = "palex-file-transfer-relay-token-2026";

struct TestDevice {
    _dir: TempDir,
    receive_dir: PathBuf,
    backend: Arc<MemoryClipboardBackend>,
    state: Arc<DesktopState>,
}

impl TestDevice {
    fn new(
        device_id: &str,
        platform: DevicePlatform,
        mut settings: AppSettings,
        relay_token: Option<&str>,
        lan_secret: Option<&str>,
    ) -> Self {
        let dir = tempfile::tempdir().expect("device tempdir");
        let clip_dir = dir.path().join("clipboard");
        let receive_dir = dir.path().join("received");
        let settings_path = dir.path().join("settings.json");
        let sync_state_path = dir.path().join("sync-states");

        settings.device_id = device_id.to_string();
        settings.file_transfer.receive_dir = receive_dir.to_string_lossy().into_owned();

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

        let state = Arc::new(DesktopState::with_sync(
            launcher,
            clipboard,
            settings,
            settings_path,
            sync_state_path,
            token_store,
        ));
        state
            .sync_manager()
            .set_lan_bind_addr(IpAddr::V4(Ipv4Addr::LOCALHOST));

        Self {
            _dir: dir,
            receive_dir,
            backend,
            state,
        }
    }
}

fn lan_settings(manual_peers: Vec<String>, auto_pull_max_mb: u32) -> AppSettings {
    AppSettings {
        sync_enabled: true,
        sync_mode: SyncMode::LanP2p,
        lan_port: 0,
        lan_discovery_enabled: false,
        lan_peers: manual_peers,
        file_transfer: FileTransferSettings {
            enabled: true,
            receive_dir: String::new(),
            clipboard_file_sync_enabled: true,
            clipboard_auto_pull_max_mb: auto_pull_max_mb,
            auto_accept_from_paired: true,
            modify_clipboard_on_receive: false,
        },
        ..AppSettings::default()
    }
}

fn deterministic_bytes(len: usize, seed_init: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(len);
    let mut seed = seed_init;
    for _ in 0..len {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        out.push((seed >> 24) as u8);
    }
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
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test]
async fn lan_p2p_streaming_multi_file_and_collision_safe_receive_without_mutating_clipboard() {
    let dev_a = TestDevice::new(
        "win-sender",
        DevicePlatform::Windows,
        lan_settings(Vec::new(), 50),
        None,
        Some(TEST_LAN_SECRET),
    );
    let status_a = dev_a.state.sync_manager().reconcile(false).await;
    let port_a = status_a.listen_port.expect("sender LAN port");

    let dev_b = TestDevice::new(
        "mac-receiver",
        DevicePlatform::Macos,
        lan_settings(vec![format!("127.0.0.1:{port_a}")], 50),
        None,
        Some(TEST_LAN_SECRET),
    );
    let _ = dev_b.state.sync_manager().reconcile(false).await;

    wait_until(Duration::from_secs(6), "LAN peers connected", || {
        dev_a.state.get_sync_status().connected_peers >= 1
            && dev_b.state.get_sync_status().connected_peers >= 1
    })
    .await;

    // Prepare a multi-chunk (~700 KiB) file, a small UTF-8 file, and a subdirectory that must be skipped.
    let src_dir = tempfile::tempdir().expect("source tempdir");
    let big_bytes = deterministic_bytes(700 * 1024 + 137, 0x1234_5678);
    let small_bytes = b"Palex LAN P2P quick file transfer payload\n".to_vec();
    let big_path = src_dir.path().join("archive.bin");
    let small_path = src_dir.path().join("notes.txt");
    let skipped_folder = src_dir.path().join("ignored-folder");
    std::fs::write(&big_path, &big_bytes).expect("write big file");
    std::fs::write(&small_path, &small_bytes).expect("write small file");
    std::fs::create_dir_all(&skipped_folder).expect("create folder");

    let sent = dev_a
        .state
        .send_files_async(
            vec![
                big_path.to_string_lossy().into_owned(),
                skipped_folder.to_string_lossy().into_owned(),
                small_path.to_string_lossy().into_owned(),
            ],
            Some("mac-receiver".to_string()),
        )
        .await
        .expect("send_files_async");
    assert_eq!(sent.channel, TransferChannel::LanP2p);
    assert_eq!(sent.direction, TransferDirection::Send);
    assert_eq!(sent.files.len(), 2);
    assert_eq!(sent.skipped_directories, 1);

    let transfer_id = sent.transfer_id.clone();
    wait_until(Duration::from_secs(10), "LAN batch completed on both peers", || {
        let sender_done = dev_a
            .state
            .list_file_transfers()
            .into_iter()
            .any(|t| t.transfer_id == transfer_id && t.status == TransferStatus::Completed);
        let receiver_done = dev_b
            .state
            .list_file_transfers()
            .into_iter()
            .any(|t| t.transfer_id == transfer_id && t.status == TransferStatus::Completed);
        sender_done && receiver_done
    })
    .await;

    let recv_big = dev_b.receive_dir.join("archive.bin");
    let recv_small = dev_b.receive_dir.join("notes.txt");
    assert_eq!(
        sha256_hex(&std::fs::read(&recv_big).expect("read received big")),
        sha256_hex(&big_bytes)
    );
    assert_eq!(
        std::fs::read(&recv_small).expect("read received small"),
        small_bytes
    );

    // Receiver OS clipboard MUST remain untouched by default (`modify_clipboard_on_receive = false`).
    assert!(
        dev_b.backend.written_files().is_empty(),
        "receiver clipboard must not be auto-mutated when modify_clipboard_on_receive is false"
    );

    // Explicit user click copies received paths to OS clipboard.
    let copied_count = dev_b
        .state
        .copy_transfer_files_to_clipboard(&transfer_id)
        .expect("explicit copy received files");
    assert_eq!(copied_count, 2);
    assert_eq!(dev_b.backend.written_files().len(), 1);
    assert_eq!(dev_b.backend.written_files()[0].len(), 2);

    // Sending the same filename a second time must create `notes (1).txt` without overwriting.
    let sent2 = dev_a
        .state
        .send_files_async(vec![small_path.to_string_lossy().into_owned()], None)
        .await
        .expect("second send");
    let tid2 = sent2.transfer_id.clone();
    wait_until(Duration::from_secs(6), "second transfer completed", || {
        dev_b
            .state
            .list_file_transfers()
            .into_iter()
            .any(|t| t.transfer_id == tid2 && t.status == TransferStatus::Completed)
    })
    .await;
    assert!(dev_b.receive_dir.join("notes (1).txt").is_file());

    dev_a.state.shutdown_async().await;
    dev_b.state.shutdown_async().await;
}

#[tokio::test]
async fn lan_p2p_clipboard_file_small_auto_pull_and_large_manual_pull() {
    let dev_a = TestDevice::new(
        "win-clip-a",
        DevicePlatform::Windows,
        lan_settings(Vec::new(), 1), // 1 MiB auto-pull cap
        None,
        Some(TEST_LAN_SECRET),
    );
    let status_a = dev_a.state.sync_manager().reconcile(false).await;
    let port_a = status_a.listen_port.expect("sender LAN port");

    let dev_b = TestDevice::new(
        "mac-clip-b",
        DevicePlatform::Macos,
        lan_settings(vec![format!("127.0.0.1:{port_a}")], 1),
        None,
        Some(TEST_LAN_SECRET),
    );
    let _ = dev_b.state.sync_manager().reconcile(false).await;

    wait_until(Duration::from_secs(6), "LAN peers connected", || {
        dev_a.state.get_sync_status().connected_peers >= 1
            && dev_b.state.get_sync_status().connected_peers >= 1
    })
    .await;

    let src_dir = tempfile::tempdir().expect("src dir");
    let small_path = src_dir.path().join("quick-spec.txt");
    let small_data = b"small clipboard file <= 1 MiB".to_vec();
    std::fs::write(&small_path, &small_data).expect("write small");

    // 1. Copy small file on Device A -> Device B auto-pulls and records FileRef with local_file_paths.
    dev_a.backend.push_files(
        vec![small_path.clone()],
        Vec::new(),
        Some("explorer.exe".to_string()),
        None,
    );
    let _ = dev_a
        .state
        .poll_clipboard_once_and_sync()
        .await
        .expect("poll small file");

    wait_until(
        Duration::from_secs(8),
        "small clipboard file auto-pulled and finalized on B",
        || {
            dev_b.receive_dir.join("quick-spec.txt").is_file()
                && dev_b.state.list_file_transfers().into_iter().any(|t| {
                    t.files.iter().any(|f| f.file_name == "quick-spec.txt")
                        && t.status == TransferStatus::Completed
                })
        },
    )
    .await;
    assert_eq!(
        std::fs::read(dev_b.receive_dir.join("quick-spec.txt")).expect("read small"),
        small_data
    );
    assert!(dev_b.backend.written_files().is_empty());

    let clip_resp = dev_b
        .state
        .search_palette_async("", PaletteTab::Clipboard, 20, None, None)
        .await
        .expect("search clipboard");
    let file_row = clip_resp
        .items
        .iter()
        .find(|i| i.clip.as_ref().is_some_and(|c| c.kind == ClipKind::FileRef))
        .expect("FileRef row in B clipboard");
    assert!(
        file_row
            .clip
            .as_ref()
            .and_then(|c| c.local_file_paths.as_ref())
            .is_some_and(|p| !p.is_empty()),
        "auto-pulled FileRef must expose resolved local_file_paths"
    );

    // 2. Copy large file (> 1 MiB) on Device A -> Device B stays AvailableToPull until manual pull.
    let large_path = src_dir.path().join("large-pack.bin");
    let large_data = deterministic_bytes(1_200_000, 0xdead_beef);
    std::fs::write(&large_path, &large_data).expect("write large");

    dev_a.backend.push_files(
        vec![large_path.clone()],
        Vec::new(),
        Some("explorer.exe".to_string()),
        None,
    );
    let _ = dev_a
        .state
        .poll_clipboard_once_and_sync()
        .await
        .expect("poll large file");

    let mut pullable_id = String::new();
    wait_until(Duration::from_secs(6), "large file offered as AvailableToPull", || {
        if let Some(t) = dev_b
            .state
            .list_file_transfers()
            .into_iter()
            .find(|t| {
                t.files.iter().any(|f| f.file_name == "large-pack.bin")
                    && t.status == TransferStatus::AvailableToPull
            })
        {
            pullable_id = t.transfer_id;
            true
        } else {
            false
        }
    })
    .await;
    assert!(!dev_b.receive_dir.join("large-pack.bin").exists());

    // Now pull on demand.
    let _ = dev_b
        .state
        .pull_transfer_file_async(&pullable_id)
        .await
        .expect("pull large file");
    wait_until(Duration::from_secs(10), "large file pulled cleanly", || {
        dev_b
            .state
            .list_file_transfers()
            .into_iter()
            .any(|t| t.transfer_id == pullable_id && t.status == TransferStatus::Completed)
    })
    .await;
    assert_eq!(
        sha256_hex(&std::fs::read(dev_b.receive_dir.join("large-pack.bin")).expect("read large")),
        sha256_hex(&large_data)
    );

    dev_a.state.shutdown_async().await;
    dev_b.state.shutdown_async().await;
}

#[tokio::test]
async fn relay_streaming_file_transfer_end_to_end() {
    let relay_dir = tempfile::tempdir().expect("relay tempdir");
    let server = start_server(RelayConfig::for_testing(
        relay_dir.path().to_path_buf(),
        TEST_RELAY_TOKEN,
    ))
    .await
    .expect("start relay");
    let relay_url = format!("http://{}", server.addr());

    let make_relay_settings = || AppSettings {
        sync_enabled: true,
        sync_mode: SyncMode::Relay,
        relay_url: relay_url.clone(),
        file_transfer: FileTransferSettings {
            enabled: true,
            receive_dir: String::new(),
            clipboard_file_sync_enabled: true,
            clipboard_auto_pull_max_mb: 50,
            auto_accept_from_paired: true,
            modify_clipboard_on_receive: false,
        },
        ..AppSettings::default()
    };

    let dev_a = TestDevice::new(
        "win-relay-a",
        DevicePlatform::Windows,
        make_relay_settings(),
        Some(TEST_RELAY_TOKEN),
        None,
    );
    let dev_b = TestDevice::new(
        "mac-relay-b",
        DevicePlatform::Macos,
        make_relay_settings(),
        Some(TEST_RELAY_TOKEN),
        None,
    );

    let _ = dev_a.state.sync_manager().reconcile(false).await;
    let _ = dev_b.state.sync_manager().reconcile(false).await;

    wait_until(Duration::from_secs(6), "both relay clients connected", || {
        dev_a.state.get_sync_status().state == SyncStateKind::Connected
            && dev_b.state.get_sync_status().state == SyncStateKind::Connected
    })
    .await;

    let src_dir = tempfile::tempdir().expect("src dir");
    let payload_bytes = deterministic_bytes(320 * 1024, 0x55aa_1122);
    let src_file = src_dir.path().join("relay-doc.pdf");
    std::fs::write(&src_file, &payload_bytes).expect("write relay file");

    let sent = dev_a
        .state
        .send_files_async(vec![src_file.to_string_lossy().into_owned()], None)
        .await
        .expect("relay send");
    assert_eq!(sent.channel, TransferChannel::Relay);

    let tid = sent.transfer_id.clone();
    wait_until(Duration::from_secs(12), "relay transfer completed on receiver", || {
        dev_b
            .state
            .list_file_transfers()
            .into_iter()
            .any(|t| t.transfer_id == tid && t.status == TransferStatus::Completed)
    })
    .await;

    let saved = dev_b.receive_dir.join("relay-doc.pdf");
    assert_eq!(
        sha256_hex(&std::fs::read(&saved).expect("read relay file")),
        sha256_hex(&payload_bytes)
    );
    assert!(dev_b.backend.written_files().is_empty());

    dev_a.state.shutdown_async().await;
    dev_b.state.shutdown_async().await;
    let _ = server.shutdown().await;
}
