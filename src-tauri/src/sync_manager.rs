//! Cross-device sync lifecycle manager bridging Relay (`SyncClient`), LAN P2P (`LanNode`),
//! `palex-clipboard`, and dual-secret `TokenStore`.

use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use palex_clipboard::{
    CaptureOutcome, ClipboardError, ClipboardService, RemoteReplaceOutcome, StoredClipItem,
    now_epoch_ms, sha256_hex,
};
use palex_plugin_api::{SearchPatchEvent, TaskStreamEvent};
use palex_protocol::{ClipItem, ClipKind, DevicePlatform, MAX_BLOB_BYTES, MAX_INLINE_TEXT_BYTES};
use palex_sync::{
    DEFAULT_LAN_DISCOVERY_PORT, LanConfig, LanDiscoverySource, LanEvent, LanFileFrameEvent,
    LanHandle, LanNode, LanPeerInfo, LanStatus, LocalBlobProvider, RelayBlobClient,
    RemoteDeliveryMode, RemoteEventApplier, SyncClient, SyncConfig, SyncError, SyncEvent,
    SyncHandle, SyncStateStore, SyncStatus, is_valid_sha256_hex,
};
use serde::{Deserialize, Serialize};
use tokio::task::JoinHandle;

use crate::settings::{AppSettings, AutoReplaceClipboardMode, SyncMode};
use crate::token_store::{TokenStore, validate_and_trim_token};

/// Optional environment variable overriding the LAN P2P bind IP (defaults to `0.0.0.0`).
pub const LAN_BIND_ADDR_ENV: &str = "PALEX_LAN_BIND_ADDR";

/// Optional environment variable overriding the LAN P2P UDP discovery port (defaults to `48788`).
pub const LAN_DISCOVERY_PORT_ENV: &str = "PALEX_LAN_DISCOVERY_PORT";

/// Freshness window (milliseconds) for optional reconnect `SyncBatch` auto-replace (2 minutes).
pub const CATCHUP_FRESHNESS_WINDOW_MS: i64 = 120_000;

const KNOWN_BLOB_EXTS: &[&str] = &["png", "webp", "jpg", "jpeg", "txt"];

/// Sync connection state serialized in snake_case matching `src/types/ipc.ts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncStateKind {
    #[default]
    Disabled,
    Connecting,
    Connected,
    Reconnecting,
    AuthError,
}

/// How a LAN peer was discovered or configured, matching `LanDiscoverySource` in `src/types/ipc.ts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LanDiscoverySourceDto {
    Multicast,
    Manual,
}

impl From<LanDiscoverySource> for LanDiscoverySourceDto {
    fn from(source: LanDiscoverySource) -> Self {
        match source {
            LanDiscoverySource::Multicast => Self::Multicast,
            LanDiscoverySource::Manual => Self::Manual,
        }
    }
}

/// CamelCase live LAN peer DTO matching `LanPeerDto` in `src/types/ipc.ts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LanPeerDto {
    pub device_id: String,
    pub platform: DevicePlatform,
    pub address: String,
    pub connected: bool,
    pub latency_ms: Option<u64>,
    pub last_seen_ms: i64,
    pub discovered_via: LanDiscoverySourceDto,
}

impl From<LanPeerInfo> for LanPeerDto {
    fn from(info: LanPeerInfo) -> Self {
        Self {
            device_id: info.device_id,
            platform: info.platform,
            address: info.address,
            connected: info.connected,
            latency_ms: info.latency_ms,
            last_seen_ms: info.last_seen_ms,
            discovered_via: info.discovered_via.into(),
        }
    }
}

/// CamelCase live sync status DTO matching `SyncStatusDto` in `src/types/ipc.ts`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncStatusDto {
    pub mode: SyncMode,
    pub state: SyncStateKind,
    pub latest_seq: u64,
    pub latency_ms: Option<u64>,
    pub pending_count: usize,
    pub connected_peers: usize,
    pub listen_port: Option<u16>,
    pub peers: Vec<LanPeerDto>,
    pub message: Option<String>,
    #[serde(default)]
    pub auto_replace_paused: bool,
}

/// Response DTO for `save_sync_token` and `clear_sync_token`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveSyncTokenResponse {
    pub has_sync_token: bool,
}

/// Response DTO for `save_lan_secret` and `clear_lan_secret`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveLanSecretResponse {
    pub has_lan_secret: bool,
}

/// Response DTO for `test_sync_connection`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncConnectionTestDto {
    pub ok: bool,
    pub version: Option<String>,
    pub latest_seq: Option<u64>,
    pub connected_devices: Option<usize>,
    pub latency_ms: Option<u64>,
    pub error_code: Option<String>,
    pub message: String,
}

/// UI event sink implemented by the Tauri host (and no-op in headless unit/E2E tests).
pub trait DesktopEventSink: Send + Sync {
    fn emit_clipboard_updated(&self);
    fn emit_settings_updated(&self, settings: &AppSettings);
    fn emit_sync_status(&self, status: &SyncStatusDto);

    fn emit_search_patch(&self, _patch: &SearchPatchEvent) {}
    fn emit_task_stream(&self, _event: &TaskStreamEvent) {}
    fn emit_update_status(&self, _status: &crate::updater::UpdateStatusDto) {}
    fn emit_transfer_updated(&self, _transfer: &crate::file_transfer::FileTransferDto) {}
    fn emit_pending_send_files(&self, _paths: &[String]) {}
}

/// Default no-op event sink for headless tests.
#[derive(Debug, Default)]
pub struct NoopEventSink;

impl DesktopEventSink for NoopEventSink {
    fn emit_clipboard_updated(&self) {}
    fn emit_settings_updated(&self, _settings: &AppSettings) {}
    fn emit_sync_status(&self, _status: &SyncStatusDto) {}
    fn emit_search_patch(&self, _patch: &SearchPatchEvent) {}
    fn emit_task_stream(&self, _event: &TaskStreamEvent) {}
    fn emit_update_status(&self, _status: &crate::updater::UpdateStatusDto) {}
    fn emit_transfer_updated(&self, _transfer: &crate::file_transfer::FileTransferDto) {}
    fn emit_pending_send_files(&self, _paths: &[String]) {}
}

struct ClipboardBlobProvider(Arc<ClipboardService>);

impl LocalBlobProvider for ClipboardBlobProvider {
    fn read_blob(&self, sha256: &str) -> Result<Option<Vec<u8>>, String> {
        if !is_valid_sha256_hex(sha256) {
            return Ok(None);
        }
        let blob_store = self.0.blob_store();
        let blobs_dir = blob_store.blobs_dir();
        for ext in KNOWN_BLOB_EXTS {
            let candidate = blobs_dir.join(format!("{sha256}.{ext}"));
            if candidate.is_file() {
                match blob_store.read_blob(&candidate) {
                    Ok(bytes) => return Ok(Some(bytes)),
                    Err(ClipboardError::Io(ref io_err))
                        if io_err.kind() == std::io::ErrorKind::NotFound =>
                    {
                        continue;
                    }
                    Err(err) => {
                        return Err(format!("failed to read local blob from disk: {err}"));
                    }
                }
            }
        }
        Ok(None)
    }
}

enum SyncRuntime {
    External(tokio::runtime::Handle),
    Owned(tokio::runtime::Runtime),
}

impl SyncRuntime {
    fn detect_or_create() -> Self {
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            return Self::External(handle);
        }
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .thread_name("palex-sync-rt")
            .build()
            .expect("failed to initialize Palex sync Tokio runtime");
        Self::Owned(rt)
    }

    fn handle(&self) -> tokio::runtime::Handle {
        match self {
            Self::External(handle) => handle.clone(),
            Self::Owned(rt) => rt.handle().clone(),
        }
    }

    fn is_owned(&self) -> bool {
        matches!(self, Self::Owned(_))
    }
}

#[derive(Clone, PartialEq, Eq)]
enum SessionFingerprint {
    Relay {
        relay_url: String,
        device_id: String,
        token_sha256: String,
        platform: DevicePlatform,
    },
    Lan {
        device_id: String,
        platform: DevicePlatform,
        secret_sha256: String,
        bind_addr: IpAddr,
        listen_port: u16,
        discovery_enabled: bool,
        discovery_port: u16,
        manual_peers: Vec<String>,
    },
}

struct RelaySession {
    fingerprint: SessionFingerprint,
    handle: SyncHandle,
    event_task: JoinHandle<()>,
}

struct LanSession {
    fingerprint: SessionFingerprint,
    handle: LanHandle,
    event_task: JoinHandle<()>,
}

enum ActiveTransport {
    Relay(Box<RelaySession>),
    Lan(LanSession),
}

#[derive(Clone)]
enum ActiveHandle {
    Relay(Box<SyncHandle>),
    Lan(LanHandle),
}

#[derive(Default)]
struct AutoReplaceState {
    paused: AtomicBool,
    replace_gen: AtomicU64,
    last_local_capture_ms: AtomicI64,
}

impl AutoReplaceState {
    fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Acquire)
    }

    fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Release);
        if paused {
            self.replace_gen.fetch_add(1, Ordering::AcqRel);
        }
    }

    fn bump_gen(&self) -> u64 {
        self.replace_gen.fetch_add(1, Ordering::AcqRel) + 1
    }

    fn current_gen(&self) -> u64 {
        self.replace_gen.load(Ordering::Acquire)
    }

    fn note_local_capture(&self, captured_at_ms: i64) {
        self.replace_gen.fetch_add(1, Ordering::AcqRel);
        self.last_local_capture_ms
            .fetch_max(captured_at_ms, Ordering::AcqRel);
    }

    fn last_local_capture_ms(&self) -> i64 {
        self.last_local_capture_ms.load(Ordering::Acquire)
    }
}

/// Callback triggered whenever a remote `ClipKind::FileRef` metadata item arrives.
pub type RemoteFileRefHook = Arc<dyn Fn(&ClipItem) + Send + Sync>;

/// Coordinates background Relay (`SyncClient`) and LAN P2P (`LanNode`) lifecycles,
/// lazy blob fetch/upload, seamless OS clipboard replacement, and UI status updates.
pub struct SyncManager {
    runtime: SyncRuntime,
    clipboard: Arc<ClipboardService>,
    settings: Arc<RwLock<AppSettings>>,
    token_store: Arc<dyn TokenStore>,
    sync_state_path: PathBuf,
    event_sink: Arc<RwLock<Arc<dyn DesktopEventSink>>>,
    generation: Arc<AtomicU64>,
    status: Arc<RwLock<SyncStatusDto>>,
    active_handle: Arc<RwLock<Option<ActiveHandle>>>,
    auto_replace: Arc<AutoReplaceState>,
    session_lock: Arc<tokio::sync::Mutex<Option<ActiveTransport>>>,
    lan_bind_addr_override: RwLock<Option<IpAddr>>,
    lan_discovery_port_override: RwLock<Option<u16>>,
    file_frame_sink: Arc<RwLock<Option<tokio::sync::mpsc::Sender<LanFileFrameEvent>>>>,
    remote_file_ref_hook: Arc<RwLock<Option<RemoteFileRefHook>>>,
}

impl SyncManager {
    /// Creates a new sync manager bound to the shared clipboard service, settings, and token store.
    pub fn new(
        clipboard: Arc<ClipboardService>,
        settings: Arc<RwLock<AppSettings>>,
        token_store: Arc<dyn TokenStore>,
        sync_state_path: PathBuf,
        event_sink: Arc<RwLock<Arc<dyn DesktopEventSink>>>,
    ) -> Self {
        let initial_settings = settings
            .read()
            .map(|s| s.clone())
            .unwrap_or_default();
        let initial_mode = initial_settings.sync_mode;
        let platform = clipboard
            .platform()
            .unwrap_or_else(|_| palex_clipboard::current_platform());
        let (initial_seq, initial_pending) = match initial_mode {
            SyncMode::Relay => {
                let token = token_store.get_token().ok().flatten();
                read_scoped_relay_counters(
                    &sync_state_path,
                    &initial_settings,
                    token.as_deref(),
                    platform,
                )
            }
            SyncMode::LanP2p => (0, 0),
        };
        let initial_status = SyncStatusDto {
            mode: initial_mode,
            state: SyncStateKind::Disabled,
            latest_seq: initial_seq,
            latency_ms: None,
            pending_count: initial_pending,
            connected_peers: 0,
            listen_port: None,
            peers: Vec::new(),
            message: None,
            auto_replace_paused: false,
        };

        Self {
            runtime: SyncRuntime::detect_or_create(),
            clipboard,
            settings,
            token_store,
            sync_state_path,
            event_sink,
            generation: Arc::new(AtomicU64::new(0)),
            status: Arc::new(RwLock::new(initial_status)),
            active_handle: Arc::new(RwLock::new(None)),
            auto_replace: Arc::new(AutoReplaceState::default()),
            session_lock: Arc::new(tokio::sync::Mutex::new(None)),
            lan_bind_addr_override: RwLock::new(None),
            lan_discovery_port_override: RwLock::new(None),
            file_frame_sink: Arc::new(RwLock::new(None)),
            remote_file_ref_hook: Arc::new(RwLock::new(None)),
        }
    }

    /// Registers or clears the bounded sink for inbound encrypted LAN P2P file transfer frames.
    ///
    /// Applies immediately to any active `LanHandle` and is automatically re-attached whenever
    /// LAN P2P sync restarts.
    pub fn set_file_frame_sink(&self, sink: Option<tokio::sync::mpsc::Sender<LanFileFrameEvent>>) {
        if let Ok(mut guard) = self.file_frame_sink.write() {
            *guard = sink.clone();
        }
        if let Some(lan) = self.active_lan_handle() {
            lan.set_file_frame_sink(sink);
        }
    }

    /// Registers or clears the callback invoked whenever a remote `ClipKind::FileRef` arrives.
    pub fn set_remote_file_ref_hook(&self, hook: Option<RemoteFileRefHook>) {
        if let Ok(mut guard) = self.remote_file_ref_hook.write() {
            *guard = hook;
        }
    }

    /// Builds an authenticated HTTP client for streaming file uploads/downloads against the
    /// configured Relay endpoint using the token saved in OS Keychain / Credential Manager.
    pub fn build_relay_blob_client(&self) -> Result<RelayBlobClient, String> {
        let settings = self
            .settings
            .read()
            .map(|s| s.clone())
            .map_err(|_| "settings lock poisoned".to_string())?;
        let relay_url = settings.relay_url.trim();
        if relay_url.is_empty() {
            return Err("Relay URL is not configured for file transfer.".to_string());
        }
        let token = self
            .token_store
            .get_token()?
            .ok_or_else(|| "No sync Bearer token saved in Keychain for Relay transfer.".to_string())?;
        let platform = self
            .clipboard
            .platform()
            .unwrap_or_else(|_| palex_clipboard::current_platform());
        let cfg = SyncConfig::new(relay_url, token.clone(), settings.device_id, platform);
        RelayBlobClient::new(&cfg)
            .map_err(|err| sanitize_message(&err.to_string(), Some(&token)))
    }

    /// Resolves the namespace-isolated Relay sync state file path for the currently
    /// configured Relay URL, device identity, and saved Bearer token (if valid).
    pub fn resolved_relay_state_path(&self) -> Option<PathBuf> {
        let settings = self.settings.read().ok()?.clone();
        let token = self.token_store.get_token().ok().flatten()?;
        let platform = self
            .clipboard
            .platform()
            .unwrap_or_else(|_| palex_clipboard::current_platform());
        resolve_relay_state_path(&self.sync_state_path, &settings, Some(&token), platform)
    }

    fn read_relay_counters_for(&self, settings: &AppSettings, token: Option<&str>) -> (u64, usize) {
        let platform = self
            .clipboard
            .platform()
            .unwrap_or_else(|_| palex_clipboard::current_platform());
        read_scoped_relay_counters(&self.sync_state_path, settings, token, platform)
    }

    /// Sets a per-instance bind address override for LAN P2P (useful in parallel isolated tests).
    pub fn set_lan_bind_addr(&self, addr: IpAddr) {
        if let Ok(mut guard) = self.lan_bind_addr_override.write() {
            *guard = Some(addr);
        }
    }

    /// Sets a per-instance UDP discovery port override for LAN P2P (useful in parallel isolated tests).
    pub fn set_lan_discovery_port(&self, port: u16) {
        if let Ok(mut guard) = self.lan_discovery_port_override.write() {
            *guard = Some(port);
        }
    }

    /// Returns the shared Tokio runtime handle used for sync background tasks.
    pub fn runtime_handle(&self) -> tokio::runtime::Handle {
        self.runtime.handle()
    }

    /// Returns whether automated remote clipboard replacement is temporarily paused in this session.
    pub fn is_auto_replace_paused(&self) -> bool {
        self.auto_replace.is_paused()
    }

    /// Toggles temporary runtime pause for automated OS clipboard replacement without mutating
    /// persisted `settings.json`, broadcasting the updated sync status immediately.
    pub fn set_auto_replace_paused(&self, paused: bool) -> SyncStatusDto {
        self.auto_replace.set_paused(paused);
        let dto = self.status();
        self.set_and_emit_status(dto.clone());
        dto
    }

    /// Records a local user clipboard capture, cancelling any older in-flight remote blob
    /// materialization so slower remote downloads never clobber a newer local copy.
    pub fn note_local_clip_captured(&self, captured_at_ms: i64) {
        self.auto_replace.note_local_capture(captured_at_ms);
    }

    /// Returns a snapshot of the current live sync status (enriched with live cursor or peer metrics).
    pub fn status(&self) -> SyncStatusDto {
        let mut snapshot = self
            .status
            .read()
            .map(|guard| guard.clone())
            .unwrap_or_default();
        snapshot.auto_replace_paused = self.auto_replace.is_paused();
        if let Ok(guard) = self.active_handle.read() {
            match *guard {
                Some(ActiveHandle::Relay(ref handle)) if snapshot.mode == SyncMode::Relay => {
                    snapshot.latest_seq = handle.last_seq();
                    snapshot.pending_count = handle.pending_count();
                    snapshot.connected_peers = 0;
                    snapshot.listen_port = None;
                    snapshot.peers.clear();
                    if let SyncStatus::Connected { latency_ms, .. } = handle.status() {
                        snapshot.latency_ms = latency_ms;
                    }
                }
                Some(ActiveHandle::Lan(ref handle)) if snapshot.mode == SyncMode::LanP2p => {
                    let peers: Vec<LanPeerDto> =
                        handle.peers().into_iter().map(LanPeerDto::from).collect();
                    let connected_peers = peers.iter().filter(|p| p.connected).count();
                    snapshot.connected_peers = connected_peers;
                    snapshot.listen_port = Some(handle.listen_port());
                    snapshot.peers = peers;
                    snapshot.latest_seq = 0;
                    snapshot.pending_count = 0;
                    if let LanStatus::Connected { latency_ms, .. } = handle.status() {
                        snapshot.latency_ms = latency_ms;
                    }
                }
                _ => {}
            }
        }
        snapshot
    }

    /// Returns a snapshot of discovered and connected LAN peers (empty when not running LAN P2P).
    pub fn lan_peers(&self) -> Vec<LanPeerDto> {
        match self.current_handle() {
            Some(ActiveHandle::Lan(handle)) => {
                handle.peers().into_iter().map(LanPeerDto::from).collect()
            }
            _ => Vec::new(),
        }
    }

    /// Returns a clone of the active Relay `SyncHandle` if Relay sync is currently running.
    pub fn active_handle(&self) -> Option<SyncHandle> {
        match self.current_handle() {
            Some(ActiveHandle::Relay(handle)) => Some(*handle),
            _ => None,
        }
    }

    /// Returns a clone of the active `LanHandle` if LAN P2P sync is currently running.
    pub fn active_lan_handle(&self) -> Option<LanHandle> {
        match self.current_handle() {
            Some(ActiveHandle::Lan(handle)) => Some(handle),
            _ => None,
        }
    }

    fn current_handle(&self) -> Option<ActiveHandle> {
        self.active_handle
            .read()
            .ok()
            .and_then(|guard| guard.clone())
    }

    /// Spawns a non-blocking reconcile task on the sync runtime (used by sync callers and startup).
    pub fn schedule_reconcile(self: &Arc<Self>, force_restart: bool) {
        let mgr = Arc::clone(self);
        self.runtime.handle().spawn(async move {
            let _ = mgr.reconcile(force_restart).await;
        });
    }

    /// Reconciles the running transport (`Relay` or `LanP2p`) against current settings and Keychain secrets.
    pub async fn reconcile(&self, force_restart: bool) -> SyncStatusDto {
        let mut session_guard = self.session_lock.lock().await;

        let settings = self
            .settings
            .read()
            .map(|guard| guard.clone())
            .unwrap_or_default();

        if !settings.sync_enabled {
            stop_transport(&mut session_guard, &self.active_handle, &self.generation).await;
            let (latest_seq, pending_count) = match settings.sync_mode {
                SyncMode::Relay => {
                    let token = self.token_store.get_token().ok().flatten();
                    self.read_relay_counters_for(&settings, token.as_deref())
                }
                SyncMode::LanP2p => (0, 0),
            };
            let dto = SyncStatusDto {
                mode: settings.sync_mode,
                state: SyncStateKind::Disabled,
                latest_seq,
                latency_ms: None,
                pending_count,
                connected_peers: 0,
                listen_port: None,
                peers: Vec::new(),
                message: None,
                auto_replace_paused: self.auto_replace.is_paused(),
            };
            self.set_and_emit_status(dto.clone());
            return dto;
        }

        match settings.sync_mode {
            SyncMode::Relay => {
                self.reconcile_relay(&mut session_guard, &settings, force_restart)
                    .await
            }
            SyncMode::LanP2p => {
                self.reconcile_lan(&mut session_guard, &settings, force_restart)
                    .await
            }
        }
    }

    async fn reconcile_relay(
        &self,
        session_guard: &mut Option<ActiveTransport>,
        settings: &AppSettings,
        force_restart: bool,
    ) -> SyncStatusDto {
        let relay_url = settings.relay_url.trim().to_string();
        if relay_url.is_empty() {
            stop_transport(session_guard, &self.active_handle, &self.generation).await;
            let dto = SyncStatusDto {
                mode: SyncMode::Relay,
                state: SyncStateKind::Disabled,
                latest_seq: 0,
                latency_ms: None,
                pending_count: 0,
                connected_peers: 0,
                listen_port: None,
                peers: Vec::new(),
                message: Some("Relay URL is required to enable sync.".to_string()),
                auto_replace_paused: self.auto_replace.is_paused(),
            };
            self.set_and_emit_status(dto.clone());
            return dto;
        }

        let token = match self.token_store.get_token() {
            Ok(Some(tok)) => tok,
            Ok(None) => {
                stop_transport(session_guard, &self.active_handle, &self.generation).await;
                let dto = SyncStatusDto {
                    mode: SyncMode::Relay,
                    state: SyncStateKind::Disabled,
                    latest_seq: 0,
                    latency_ms: None,
                    pending_count: 0,
                    connected_peers: 0,
                    listen_port: None,
                    peers: Vec::new(),
                    message: Some("Save a relay Bearer token in Keychain to sync.".to_string()),
                    auto_replace_paused: self.auto_replace.is_paused(),
                };
                self.set_and_emit_status(dto.clone());
                return dto;
            }
            Err(err) => {
                stop_transport(session_guard, &self.active_handle, &self.generation).await;
                let dto = SyncStatusDto {
                    mode: SyncMode::Relay,
                    state: SyncStateKind::AuthError,
                    latest_seq: 0,
                    latency_ms: None,
                    pending_count: 0,
                    connected_peers: 0,
                    listen_port: None,
                    peers: Vec::new(),
                    message: Some(sanitize_message(&err, None)),
                    auto_replace_paused: self.auto_replace.is_paused(),
                };
                self.set_and_emit_status(dto.clone());
                return dto;
            }
        };

        let platform = self
            .clipboard
            .platform()
            .unwrap_or_else(|_| palex_clipboard::current_platform());
        let device_id = settings.device_id.clone();

        let mut config = SyncConfig::new(relay_url, token.clone(), device_id.clone(), platform);

        if let Err(err) = config.validate() {
            stop_transport(session_guard, &self.active_handle, &self.generation).await;
            let dto = SyncStatusDto {
                mode: SyncMode::Relay,
                state: SyncStateKind::Disabled,
                latest_seq: 0,
                latency_ms: None,
                pending_count: 0,
                connected_peers: 0,
                listen_port: None,
                peers: Vec::new(),
                message: Some(sanitize_message(&err.to_string(), Some(&token))),
                auto_replace_paused: self.auto_replace.is_paused(),
            };
            self.set_and_emit_status(dto.clone());
            return dto;
        }

        let normalized_url = match config.normalized_http_base() {
            Ok(url) => url,
            Err(err) => {
                stop_transport(session_guard, &self.active_handle, &self.generation).await;
                let dto = SyncStatusDto {
                    mode: SyncMode::Relay,
                    state: SyncStateKind::Disabled,
                    latest_seq: 0,
                    latency_ms: None,
                    pending_count: 0,
                    connected_peers: 0,
                    listen_port: None,
                    peers: Vec::new(),
                    message: Some(sanitize_message(&err.to_string(), Some(&token))),
                    auto_replace_paused: self.auto_replace.is_paused(),
                };
                self.set_and_emit_status(dto.clone());
                return dto;
            }
        };

        let scoped_state_path = match config.scoped_state_path(&self.sync_state_path) {
            Ok(path) => path,
            Err(err) => {
                stop_transport(session_guard, &self.active_handle, &self.generation).await;
                let dto = SyncStatusDto {
                    mode: SyncMode::Relay,
                    state: SyncStateKind::Disabled,
                    latest_seq: 0,
                    latency_ms: None,
                    pending_count: 0,
                    connected_peers: 0,
                    listen_port: None,
                    peers: Vec::new(),
                    message: Some(sanitize_message(&err.to_string(), Some(&token))),
                    auto_replace_paused: self.auto_replace.is_paused(),
                };
                self.set_and_emit_status(dto.clone());
                return dto;
            }
        };

        let fingerprint = SessionFingerprint::Relay {
            relay_url: normalized_url,
            device_id: device_id.clone(),
            token_sha256: sha256_hex(token.as_bytes()),
            platform,
        };

        if !force_restart
            && let Some(ActiveTransport::Relay(existing)) = session_guard.as_ref()
            && existing.fingerprint == fingerprint
            && !matches!(existing.handle.status(), SyncStatus::AuthError { .. })
        {
            return self.status();
        }

        config.state_path = Some(scoped_state_path.clone());

        // Stop any active LAN or previous Relay transport cleanly before starting the new Relay session.
        stop_transport(session_guard, &self.active_handle, &self.generation).await;
        let next_gen = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        let _ = self.auto_replace.bump_gen();

        let rt_handle = self.runtime.handle();
        let coordinator = Arc::new(AutoReplaceCoordinator {
            clipboard: Arc::clone(&self.clipboard),
            settings: Arc::clone(&self.settings),
            sink: Arc::clone(&self.event_sink),
            active_handle: Arc::clone(&self.active_handle),
            runtime: rt_handle.clone(),
            session_gen: Arc::clone(&self.generation),
            expected_session_gen: next_gen,
            auto_replace: Arc::clone(&self.auto_replace),
        });

        let applier: Arc<dyn RemoteEventApplier> = Arc::new(ClipboardRemoteApplier {
            local_device_id: device_id.clone(),
            clipboard: Arc::clone(&self.clipboard),
            sink: Arc::clone(&self.event_sink),
            coordinator,
            remote_file_ref_hook: Arc::clone(&self.remote_file_ref_hook),
            generation: Arc::clone(&self.generation),
            expected_gen: next_gen,
        });

        let start_res = {
            let _guard = rt_handle.enter();
            SyncClient::start_with_applier(config, applier)
        };

        let (handle, mut event_rx) = match start_res {
            Ok(pair) => pair,
            Err(err) => {
                let (latest_seq, pending_count) = read_persisted_sync_counters(&scoped_state_path);
                let dto = SyncStatusDto {
                    mode: SyncMode::Relay,
                    state: SyncStateKind::Disabled,
                    latest_seq,
                    latency_ms: None,
                    pending_count,
                    connected_peers: 0,
                    listen_port: None,
                    peers: Vec::new(),
                    message: Some(sanitize_message(&err.to_string(), Some(&token))),
                    auto_replace_paused: self.auto_replace.is_paused(),
                };
                self.set_and_emit_status(dto.clone());
                return dto;
            }
        };

        if let Ok(mut guard) = self.active_handle.write() {
            *guard = Some(ActiveHandle::Relay(Box::new(handle.clone())));
        }

        let initial_dto = map_relay_status(
            &handle.status(),
            handle.last_seq(),
            handle.pending_count(),
            self.auto_replace.is_paused(),
        );
        self.set_and_emit_status(initial_dto.clone());

        let pump_handle = handle.clone();
        let pump_sink = Arc::clone(&self.event_sink);
        let pump_status = Arc::clone(&self.status);
        let pump_gen = Arc::clone(&self.generation);
        let pump_auto_replace = Arc::clone(&self.auto_replace);

        let event_task = rt_handle.spawn(async move {
            while let Some(event) = event_rx.recv().await {
                if pump_gen.load(Ordering::Acquire) != next_gen {
                    break;
                }

                match event {
                    // Remote inserts and deletes are already durably committed to SQLite and
                    // emitted to the UI by `ClipboardRemoteApplier` BEFORE the cursor advances.
                    SyncEvent::RemoteItemReceived(_) | SyncEvent::RemoteItemDeleted { .. } => {}
                    SyncEvent::StatusChanged(next_status) => {
                        if pump_gen.load(Ordering::Acquire) == next_gen {
                            let dto = map_relay_status(
                                &next_status,
                                pump_handle.last_seq(),
                                pump_handle.pending_count(),
                                pump_auto_replace.is_paused(),
                            );
                            store_and_emit_status(&pump_status, &pump_sink, dto);
                        }
                    }
                    SyncEvent::CursorAdvanced(_) | SyncEvent::AckReceived { .. } => {
                        if pump_gen.load(Ordering::Acquire) == next_gen {
                            let dto = map_relay_status(
                                &pump_handle.status(),
                                pump_handle.last_seq(),
                                pump_handle.pending_count(),
                                pump_auto_replace.is_paused(),
                            );
                            store_and_emit_status(&pump_status, &pump_sink, dto);
                        }
                    }
                }
            }
        });

        *session_guard = Some(ActiveTransport::Relay(Box::new(RelaySession {
            fingerprint,
            handle,
            event_task,
        })));

        initial_dto
    }

    async fn reconcile_lan(
        &self,
        session_guard: &mut Option<ActiveTransport>,
        settings: &AppSettings,
        force_restart: bool,
    ) -> SyncStatusDto {
        let secret = match self.token_store.get_lan_secret() {
            Ok(Some(secret)) => secret,
            Ok(None) => {
                stop_transport(session_guard, &self.active_handle, &self.generation).await;
                let dto = SyncStatusDto {
                    mode: SyncMode::LanP2p,
                    state: SyncStateKind::Disabled,
                    latest_seq: 0,
                    latency_ms: None,
                    pending_count: 0,
                    connected_peers: 0,
                    listen_port: None,
                    peers: Vec::new(),
                    message: Some(
                        "LAN pairing key is required to enable LAN P2P sync.".to_string(),
                    ),
                    auto_replace_paused: self.auto_replace.is_paused(),
                };
                self.set_and_emit_status(dto.clone());
                return dto;
            }
            Err(err) => {
                stop_transport(session_guard, &self.active_handle, &self.generation).await;
                let dto = SyncStatusDto {
                    mode: SyncMode::LanP2p,
                    state: SyncStateKind::AuthError,
                    latest_seq: 0,
                    latency_ms: None,
                    pending_count: 0,
                    connected_peers: 0,
                    listen_port: None,
                    peers: Vec::new(),
                    message: Some(sanitize_message(&err, None)),
                    auto_replace_paused: self.auto_replace.is_paused(),
                };
                self.set_and_emit_status(dto.clone());
                return dto;
            }
        };

        let bind_addr = match self.resolve_lan_bind_addr() {
            Ok(addr) => addr,
            Err(err) => {
                stop_transport(session_guard, &self.active_handle, &self.generation).await;
                let dto = SyncStatusDto {
                    mode: SyncMode::LanP2p,
                    state: SyncStateKind::Disabled,
                    latest_seq: 0,
                    latency_ms: None,
                    pending_count: 0,
                    connected_peers: 0,
                    listen_port: None,
                    peers: Vec::new(),
                    message: Some(sanitize_message(&err, Some(&secret))),
                    auto_replace_paused: self.auto_replace.is_paused(),
                };
                self.set_and_emit_status(dto.clone());
                return dto;
            }
        };

        let discovery_port = match self.resolve_lan_discovery_port() {
            Ok(port) => port,
            Err(err) => {
                stop_transport(session_guard, &self.active_handle, &self.generation).await;
                let dto = SyncStatusDto {
                    mode: SyncMode::LanP2p,
                    state: SyncStateKind::Disabled,
                    latest_seq: 0,
                    latency_ms: None,
                    pending_count: 0,
                    connected_peers: 0,
                    listen_port: None,
                    peers: Vec::new(),
                    message: Some(sanitize_message(&err, Some(&secret))),
                    auto_replace_paused: self.auto_replace.is_paused(),
                };
                self.set_and_emit_status(dto.clone());
                return dto;
            }
        };

        let platform = self
            .clipboard
            .platform()
            .unwrap_or_else(|_| palex_clipboard::current_platform());
        let device_id = settings.device_id.clone();

        let mut config = LanConfig::new(device_id.clone(), platform, secret.clone());
        config.bind_addr = bind_addr;
        config.listen_port = settings.lan_port;
        config.discovery_enabled = settings.lan_discovery_enabled;
        config.discovery_port = discovery_port;
        config.manual_peers = settings.lan_peers.clone();

        if let Err(err) = config.validate() {
            stop_transport(session_guard, &self.active_handle, &self.generation).await;
            let dto = SyncStatusDto {
                mode: SyncMode::LanP2p,
                state: SyncStateKind::Disabled,
                latest_seq: 0,
                latency_ms: None,
                pending_count: 0,
                connected_peers: 0,
                listen_port: None,
                peers: Vec::new(),
                message: Some(sanitize_message(&err.to_string(), Some(&secret))),
                auto_replace_paused: self.auto_replace.is_paused(),
            };
            self.set_and_emit_status(dto.clone());
            return dto;
        }

        let normalized_peers = config.normalized_manual_peers().unwrap_or_default();
        let fingerprint = SessionFingerprint::Lan {
            device_id: device_id.clone(),
            platform,
            secret_sha256: sha256_hex(secret.as_bytes()),
            bind_addr,
            listen_port: settings.lan_port,
            discovery_enabled: settings.lan_discovery_enabled,
            discovery_port,
            manual_peers: normalized_peers,
        };

        if !force_restart
            && let Some(ActiveTransport::Lan(existing)) = session_guard.as_ref()
            && existing.fingerprint == fingerprint
            && !matches!(existing.handle.status(), LanStatus::Error { .. })
        {
            return self.status();
        }

        // Stop any active Relay or previous LAN transport cleanly BEFORE starting the new LanNode.
        stop_transport(session_guard, &self.active_handle, &self.generation).await;
        let next_gen = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        let _ = self.auto_replace.bump_gen();

        let blob_provider: Arc<dyn LocalBlobProvider> =
            Arc::new(ClipboardBlobProvider(Arc::clone(&self.clipboard)));
        let rt_handle = self.runtime.handle();
        let start_res = {
            let _guard = rt_handle.enter();
            LanNode::start(config, blob_provider)
        };

        let (handle, mut event_rx) = match start_res {
            Ok(pair) => pair,
            Err(err) => {
                let dto = SyncStatusDto {
                    mode: SyncMode::LanP2p,
                    state: SyncStateKind::Disabled,
                    latest_seq: 0,
                    latency_ms: None,
                    pending_count: 0,
                    connected_peers: 0,
                    listen_port: None,
                    peers: Vec::new(),
                    message: Some(sanitize_message(&err.to_string(), Some(&secret))),
                    auto_replace_paused: self.auto_replace.is_paused(),
                };
                self.set_and_emit_status(dto.clone());
                return dto;
            }
        };

        if let Ok(guard) = self.file_frame_sink.read()
            && let Some(ref sink) = *guard
        {
            handle.set_file_frame_sink(Some(sink.clone()));
        }

        if let Ok(mut guard) = self.active_handle.write() {
            *guard = Some(ActiveHandle::Lan(handle.clone()));
        }

        let initial_dto = map_lan_status(&handle.status(), self.auto_replace.is_paused());
        self.set_and_emit_status(initial_dto.clone());

        let pump_handle = handle.clone();
        let pump_clipboard = Arc::clone(&self.clipboard);
        let pump_sink = Arc::clone(&self.event_sink);
        let pump_status = Arc::clone(&self.status);
        let pump_gen = Arc::clone(&self.generation);
        let pump_auto_replace = Arc::clone(&self.auto_replace);
        let pump_file_ref_hook = Arc::clone(&self.remote_file_ref_hook);
        let local_device_id = device_id;
        let coordinator = Arc::new(AutoReplaceCoordinator {
            clipboard: Arc::clone(&self.clipboard),
            settings: Arc::clone(&self.settings),
            sink: Arc::clone(&self.event_sink),
            active_handle: Arc::clone(&self.active_handle),
            runtime: rt_handle.clone(),
            session_gen: Arc::clone(&self.generation),
            expected_session_gen: next_gen,
            auto_replace: Arc::clone(&self.auto_replace),
        });

        let event_task = rt_handle.spawn(async move {
            while let Some(event) = event_rx.recv().await {
                if pump_gen.load(Ordering::Acquire) != next_gen {
                    break;
                }

                match event {
                    LanEvent::RemoteItemReceived(item) => {
                        handle_remote_item_received(
                            item,
                            &local_device_id,
                            &pump_clipboard,
                            &coordinator,
                            &pump_file_ref_hook,
                            &pump_sink,
                        );
                    }
                    LanEvent::RemoteItemDeleted { id } => {
                        handle_remote_item_deleted(&id, &pump_clipboard, &pump_sink);
                    }
                    LanEvent::StatusChanged(lan_status) => {
                        if pump_gen.load(Ordering::Acquire) == next_gen {
                            let dto = map_lan_status(&lan_status, pump_auto_replace.is_paused());
                            store_and_emit_status(&pump_status, &pump_sink, dto);
                        }
                    }
                    LanEvent::PeerAuthRejected { address: _ } => {
                        if pump_gen.load(Ordering::Acquire) == next_gen {
                            let mut dto =
                                map_lan_status(&pump_handle.status(), pump_auto_replace.is_paused());
                            if dto.connected_peers == 0 {
                                dto.state = SyncStateKind::AuthError;
                            }
                            dto.message = Some(
                                "Rejected LAN peer due to pairing key mismatch.".to_string(),
                            );
                            store_and_emit_status(&pump_status, &pump_sink, dto);
                        }
                    }
                }
            }
        });

        *session_guard = Some(ActiveTransport::Lan(LanSession {
            fingerprint,
            handle,
            event_task,
        }));

        initial_dto
    }

    fn resolve_lan_bind_addr(&self) -> Result<IpAddr, String> {
        if let Ok(guard) = self.lan_bind_addr_override.read()
            && let Some(addr) = *guard
        {
            return Ok(addr);
        }
        if let Ok(raw) = std::env::var(LAN_BIND_ADDR_ENV) {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                return trimmed
                    .parse::<IpAddr>()
                    .map_err(|_| format!("invalid {LAN_BIND_ADDR_ENV} IP address"));
            }
        }
        Ok(IpAddr::V4(Ipv4Addr::UNSPECIFIED))
    }

    fn resolve_lan_discovery_port(&self) -> Result<u16, String> {
        if let Ok(guard) = self.lan_discovery_port_override.read()
            && let Some(port) = *guard
        {
            return Ok(port);
        }
        if let Ok(raw) = std::env::var(LAN_DISCOVERY_PORT_ENV) {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                return trimmed
                    .parse::<u16>()
                    .map_err(|_| format!("invalid {LAN_DISCOVERY_PORT_ENV} UDP port"));
            }
        }
        Ok(DEFAULT_LAN_DISCOVERY_PORT)
    }

    /// Spawns a background push for a locally captured clipboard item across the active transport.
    pub fn spawn_push_captured_item(self: &Arc<Self>, item: StoredClipItem) {
        if self.current_handle().is_none() {
            return;
        }
        let mgr = Arc::clone(self);
        self.runtime.handle().spawn(async move {
            if let Err(err) = mgr.push_captured_item_async(item).await {
                eprintln!("[palex] warning: sync push failed: {err}");
            }
        });
    }

    /// Dispatches a locally captured item to the active transport:
    /// - Relay mode: uploads full image or `> 64 KiB` text blob first, then pushes metadata frame.
    /// - LAN P2P mode: pushes metadata (+ <= 16 KB thumbnail + `blob_sha256`) directly without
    ///   eagerly uploading full media bytes; peers fetch full blob chunks lazily or via auto-replace.
    pub async fn push_captured_item_async(&self, item: StoredClipItem) -> Result<(), String> {
        let Some(active) = self.current_handle() else {
            return Ok(());
        };
        let status_update = push_item_with_active_handle(
            &active,
            &self.clipboard,
            &self.settings,
            item,
            self.auto_replace.is_paused(),
        )?;
        if let Some(dto) = status_update {
            self.set_and_emit_status(dto);
        }
        Ok(())
    }

    /// Enqueues or broadcasts a remote tombstone delete if either sync transport is active.
    pub fn propagate_delete(&self, clip_id: &str) {
        let Some(active) = self.current_handle() else {
            return;
        };
        match active {
            ActiveHandle::Relay(handle) => {
                if let Err(err) = handle.delete_item(clip_id.to_string()) {
                    eprintln!("[palex] warning: failed to enqueue sync delete: {err}");
                    return;
                }
                let dto = map_relay_status(
                    &handle.status(),
                    handle.last_seq(),
                    handle.pending_count(),
                    self.auto_replace.is_paused(),
                );
                self.set_and_emit_status(dto);
            }
            ActiveHandle::Lan(handle) => {
                if let Err(err) = handle.delete_item(clip_id.to_string()) {
                    eprintln!("[palex] warning: failed to broadcast LAN delete: {err}");
                }
            }
        }
    }

    /// Lazily fetches a verified image blob by SHA-256 digest via the active transport
    /// (`Relay` HTTP blob store or encrypted `LanP2p` chunked peer stream).
    pub async fn fetch_blob(
        &self,
        sha256: &str,
        preferred_device_id: Option<&str>,
    ) -> Result<Vec<u8>, String> {
        match self.current_handle() {
            Some(ActiveHandle::Relay(handle)) => handle
                .fetch_blob(sha256)
                .await
                .map_err(|err| sanitize_message(&format!("failed to fetch remote image: {err}"), None)),
            Some(ActiveHandle::Lan(handle)) => handle
                .fetch_blob(sha256, preferred_device_id)
                .await
                .map_err(|err| {
                    sanitize_message(&format!("failed to fetch remote LAN image: {err}"), None)
                }),
            None => {
                // Fall back to a one-shot HTTP blob client ONLY when configured for Relay mode.
                let settings = self
                    .settings
                    .read()
                    .map(|s| s.clone())
                    .map_err(|_| "settings lock poisoned".to_string())?;
                if settings.sync_mode == SyncMode::LanP2p {
                    return Err(
                        "LAN P2P sync is not active to download remote image".to_string(),
                    );
                }
                let relay_url = settings.relay_url.trim();
                if relay_url.is_empty() {
                    return Err(
                        "sync relay URL is not configured to download remote image".to_string(),
                    );
                }
                let token = self.token_store.get_token()?.ok_or_else(|| {
                    "no sync token saved in Keychain to download remote image".to_string()
                })?;
                let platform = self
                    .clipboard
                    .platform()
                    .unwrap_or_else(|_| palex_clipboard::current_platform());
                let cfg = SyncConfig::new(relay_url, token.clone(), settings.device_id, platform);
                let client = RelayBlobClient::new(&cfg)
                    .map_err(|err| sanitize_message(&err.to_string(), Some(&token)))?;
                client.fetch_blob(sha256).await.map_err(|err| {
                    sanitize_message(&format!("failed to fetch remote image: {err}"), Some(&token))
                })
            }
        }
    }

    /// Tests connectivity, `/health` metadata, latency, and Bearer auth against `relay_url`.
    pub async fn test_connection(
        &self,
        relay_url: &str,
        provided_token: Option<&str>,
    ) -> SyncConnectionTestDto {
        let trimmed_url = relay_url.trim();
        if trimmed_url.is_empty() {
            return SyncConnectionTestDto {
                ok: false,
                version: None,
                latest_seq: None,
                connected_devices: None,
                latency_ms: None,
                error_code: Some("invalid_config".to_string()),
                message: "Relay URL is required.".to_string(),
            };
        }

        let resolved_token = match provided_token.map(str::trim).filter(|s| !s.is_empty()) {
            Some(raw) => match validate_and_trim_token(raw) {
                Ok(tok) => tok,
                Err(msg) => {
                    return SyncConnectionTestDto {
                        ok: false,
                        version: None,
                        latest_seq: None,
                        connected_devices: None,
                        latency_ms: None,
                        error_code: Some("invalid_config".to_string()),
                        message: msg,
                    };
                }
            },
            None => match self.token_store.get_token() {
                Ok(Some(tok)) => tok,
                Ok(None) => {
                    return SyncConnectionTestDto {
                        ok: false,
                        version: None,
                        latest_seq: None,
                        connected_devices: None,
                        latency_ms: None,
                        error_code: Some("missing_token".to_string()),
                        message: "No sync token saved in Keychain. Enter a token or save one first."
                            .to_string(),
                    };
                }
                Err(err) => {
                    return SyncConnectionTestDto {
                        ok: false,
                        version: None,
                        latest_seq: None,
                        connected_devices: None,
                        latency_ms: None,
                        error_code: Some("keychain_error".to_string()),
                        message: sanitize_message(&err, None),
                    };
                }
            },
        };

        let device_id = self
            .settings
            .read()
            .map(|s| s.device_id.clone())
            .unwrap_or_else(|_| "palex-probe".to_string());
        let platform = self
            .clipboard
            .platform()
            .unwrap_or_else(|_| palex_clipboard::current_platform());

        let mut cfg = SyncConfig::new(trimmed_url, resolved_token.clone(), device_id, platform);
        cfg.connect_timeout_secs = 8;
        cfg.http_timeout_secs = 15;

        let client = match RelayBlobClient::new(&cfg) {
            Ok(client) => client,
            Err(err) => {
                return SyncConnectionTestDto {
                    ok: false,
                    version: None,
                    latest_seq: None,
                    connected_devices: None,
                    latency_ms: None,
                    error_code: Some("invalid_config".to_string()),
                    message: sanitize_message(&err.to_string(), Some(&resolved_token)),
                };
            }
        };

        match client.test_connection().await {
            Ok(report) => SyncConnectionTestDto {
                ok: true,
                version: Some(report.version.clone()),
                latest_seq: Some(report.latest_seq),
                connected_devices: Some(report.connected_devices),
                latency_ms: Some(report.latency_ms),
                error_code: None,
                message: format!(
                    "Connected | v{} | {} ms | {} device(s)",
                    report.version, report.latency_ms, report.connected_devices
                ),
            },
            Err(SyncError::Unauthorized(msg)) => SyncConnectionTestDto {
                ok: false,
                version: None,
                latest_seq: None,
                connected_devices: None,
                latency_ms: None,
                error_code: Some("unauthorized".to_string()),
                message: sanitize_message(&msg, Some(&resolved_token)),
            },
            Err(SyncError::InvalidConfig(msg)) => SyncConnectionTestDto {
                ok: false,
                version: None,
                latest_seq: None,
                connected_devices: None,
                latency_ms: None,
                error_code: Some("invalid_config".to_string()),
                message: sanitize_message(&msg, Some(&resolved_token)),
            },
            Err(SyncError::HttpStatus { status, message }) => SyncConnectionTestDto {
                ok: false,
                version: None,
                latest_seq: None,
                connected_devices: None,
                latency_ms: None,
                error_code: Some(format!("http_{status}")),
                message: sanitize_message(&message, Some(&resolved_token)),
            },
            Err(err) => SyncConnectionTestDto {
                ok: false,
                version: None,
                latest_seq: None,
                connected_devices: None,
                latency_ms: None,
                error_code: Some("network_error".to_string()),
                message: sanitize_message(&err.to_string(), Some(&resolved_token)),
            },
        }
    }

    /// Cleanly shuts down whichever transport (`Relay` or `Lan`) is active and awaits termination.
    pub async fn shutdown_async(&self) {
        let mut session_guard = self.session_lock.lock().await;
        stop_transport(&mut session_guard, &self.active_handle, &self.generation).await;
        let settings = self
            .settings
            .read()
            .map(|s| s.clone())
            .unwrap_or_default();
        let mode = settings.sync_mode;
        let (latest_seq, pending_count) = match mode {
            SyncMode::Relay => {
                let token = self.token_store.get_token().ok().flatten();
                self.read_relay_counters_for(&settings, token.as_deref())
            }
            SyncMode::LanP2p => (0, 0),
        };
        let dto = SyncStatusDto {
            mode,
            state: SyncStateKind::Disabled,
            latest_seq,
            latency_ms: None,
            pending_count,
            connected_peers: 0,
            listen_port: None,
            peers: Vec::new(),
            message: None,
            auto_replace_paused: self.auto_replace.is_paused(),
        };
        self.set_and_emit_status(dto);
    }

    /// Synchronous shutdown entry point safe for `RunEvent::Exit` and `Drop`.
    pub fn shutdown_blocking(&self) {
        if self.runtime.is_owned() {
            let rt = self.runtime.handle();
            let _ = rt.block_on(tokio::time::timeout(
                Duration::from_secs(2),
                self.shutdown_async(),
            ));
        } else {
            self.generation.fetch_add(1, Ordering::AcqRel);
            if let Ok(mut guard) = self.active_handle.write()
                && let Some(active) = guard.take()
            {
                match active {
                    ActiveHandle::Relay(handle) => handle.request_shutdown(),
                    ActiveHandle::Lan(handle) => handle.request_shutdown(),
                }
            }
        }
    }

    fn set_and_emit_status(&self, mut dto: SyncStatusDto) {
        dto.auto_replace_paused = self.auto_replace.is_paused();
        store_and_emit_status(&self.status, &self.event_sink, dto);
    }
}

fn push_item_with_active_handle(
    active: &ActiveHandle,
    clipboard: &Arc<ClipboardService>,
    settings: &Arc<RwLock<AppSettings>>,
    item: StoredClipItem,
    auto_replace_paused: bool,
) -> Result<Option<SyncStatusDto>, String> {
    let (retention_days, device_id) = settings
        .read()
        .map(|s| (s.clipboard_retention_days, s.device_id.clone()))
        .unwrap_or((30, item.origin_device_id.clone()));

    let ttl_ms = i64::from(retention_days.max(1)).saturating_mul(86_400_000);
    let ttl_expires_at_ms = item.created_at_ms.saturating_add(ttl_ms);

    let mut protocol_item = item
        .to_protocol_item(0, ttl_expires_at_ms)
        .map_err(|err| format!("failed to build protocol item: {err}"))?;
    protocol_item.origin_device_id = device_id;
    protocol_item.origin_platform = clipboard
        .platform()
        .unwrap_or(protocol_item.origin_platform);

    match active {
        ActiveHandle::Relay(handle) => {
            let needs_blob_upload = protocol_item.blob_sha256.is_some()
                && matches!(item.kind, ClipKind::Image | ClipKind::Text);
            if needs_blob_upload {
                let Some(blob_path) = item.blob_path.as_deref() else {
                    return Err(format!("local blob item {} is missing blob_path", item.id));
                };
                let blob_path = PathBuf::from(blob_path);
                if !blob_path.is_file() {
                    return Err(format!(
                        "local blob for item {} does not exist on disk",
                        item.id
                    ));
                }
                // Durably persist the pending upload task BEFORE attempting network upload so
                // offline copies survive restarts and upload -> push -> ack in order on reconnect.
                handle
                    .push_item_with_blob(protocol_item, blob_path)
                    .map_err(|err| {
                        sanitize_message(
                            &format!("failed to enqueue pending blob sync push: {err}"),
                            None,
                        )
                    })?;
            } else {
                handle.push_item(protocol_item).map_err(|err| {
                    sanitize_message(&format!("failed to enqueue sync push: {err}"), None)
                })?;
            }

            let dto = map_relay_status(
                &handle.status(),
                handle.last_seq(),
                handle.pending_count(),
                auto_replace_paused,
            );
            Ok(Some(dto))
        }
        ActiveHandle::Lan(handle) => {
            // LAN P2P never eagerly pushes full blob payloads; peers fetch blobs on demand.
            handle.push_item(protocol_item).map_err(|err| {
                sanitize_message(&format!("failed to broadcast LAN clip item: {err}"), None)
            })?;
            Ok(None)
        }
    }
}

/// Coordinates seamless OS clipboard replacement with privacy-shield checks, local-copy preservation,
/// catch-up gating, and cancellable background materialization for images and `> 64 KiB` text blobs.
struct AutoReplaceCoordinator {
    clipboard: Arc<ClipboardService>,
    settings: Arc<RwLock<AppSettings>>,
    sink: Arc<RwLock<Arc<dyn DesktopEventSink>>>,
    active_handle: Arc<RwLock<Option<ActiveHandle>>>,
    runtime: tokio::runtime::Handle,
    session_gen: Arc<AtomicU64>,
    expected_session_gen: u64,
    auto_replace: Arc<AutoReplaceState>,
}

impl AutoReplaceCoordinator {
    fn is_session_current(&self) -> bool {
        self.session_gen.load(Ordering::Acquire) == self.expected_session_gen
    }

    fn flush_local_before_replace(&self) {
        if let Ok(CaptureOutcome::Captured(local_item)) = self.clipboard.poll_once() {
            // Persist & sync any unpolled local copy BEFORE overwriting the OS clipboard so the
            // user never loses a copy made within the previous watcher interval.
            self.auto_replace
                .last_local_capture_ms
                .fetch_max(local_item.created_at_ms, Ordering::AcqRel);
            emit_clipboard(&self.sink);
            if let Ok(guard) = self.active_handle.read()
                && let Some(active) = guard.as_ref()
            {
                let _ = push_item_with_active_handle(
                    active,
                    &self.clipboard,
                    &self.settings,
                    *local_item,
                    self.auto_replace.is_paused(),
                );
            }
        }
    }

    fn maybe_apply_remote(self: &Arc<Self>, item: &ClipItem, delivery: RemoteDeliveryMode) {
        if !self.is_session_current() || self.auto_replace.is_paused() {
            return;
        }
        let (mode, max_image_mb, catchup_enabled) = match self.settings.read() {
            Ok(s) => (
                s.auto_replace_mode,
                s.auto_replace_max_image_mb,
                s.auto_replace_catchup,
            ),
            Err(_) => return,
        };
        if mode == AutoReplaceClipboardMode::Off {
            return;
        }
        if delivery == RemoteDeliveryMode::CatchUp {
            if !catchup_enabled {
                return;
            }
            let now_ms = now_epoch_ms();
            if now_ms.saturating_sub(item.created_at_ms) > CATCHUP_FRESHNESS_WINDOW_MS {
                return;
            }
            let last_local = self.auto_replace.last_local_capture_ms();
            if last_local > 0 && item.created_at_ms <= last_local {
                return;
            }
        }

        match item.kind {
            ClipKind::Text => {
                let inline_complete = item.byte_size <= MAX_INLINE_TEXT_BYTES as u64
                    && item
                        .inline_text
                        .as_deref()
                        .is_some_and(|t| !t.is_empty() && t.len() as u64 == item.byte_size);
                if inline_complete {
                    let Some(text) = item.inline_text.as_deref() else {
                        return;
                    };
                    let _ = self.auto_replace.bump_gen();
                    self.flush_local_before_replace();
                    match self.clipboard.apply_remote_text_to_clipboard(text, None) {
                        Ok(RemoteReplaceOutcome::Replaced { .. })
                        | Ok(RemoteReplaceOutcome::SkippedPrivacyShield)
                        | Ok(RemoteReplaceOutcome::SkippedStaleLocalChange)
                        | Ok(RemoteReplaceOutcome::SkippedEmpty) => {}
                        Err(err) => {
                            eprintln!("[palex] warning: seamless remote text replace failed: {err}");
                        }
                    }
                    return;
                }

                // Never overwrite the OS clipboard with truncated >64 KiB inline text; fetch the
                // complete content-addressed text blob asynchronously and verify SHA-256 first.
                let Some(blob_sha) = item.blob_sha256.clone() else {
                    return;
                };
                if item.byte_size == 0 || item.byte_size > MAX_BLOB_BYTES {
                    return;
                }
                self.spawn_async_text_blob_replace(item.clone(), blob_sha);
            }
            ClipKind::Image => {
                if mode != AutoReplaceClipboardMode::TextAndImages {
                    return;
                }
                let max_image_bytes = u64::from(max_image_mb).saturating_mul(1024 * 1024);
                if item.byte_size == 0 || item.byte_size > max_image_bytes {
                    return;
                }
                let Some(blob_sha) = item.blob_sha256.clone() else {
                    return;
                };
                self.spawn_async_image_blob_replace(item.clone(), blob_sha);
            }
            ClipKind::FileRef => {}
        }
    }

    fn spawn_async_text_blob_replace(self: &Arc<Self>, item: ClipItem, blob_sha: String) {
        self.flush_local_before_replace();
        let Ok(start_token) = self.clipboard.current_change_token() else {
            return;
        };
        let my_gen = self.auto_replace.bump_gen();
        let coord = Arc::clone(self);
        self.runtime.spawn(async move {
            if !coord.is_candidate_active(my_gen) {
                return;
            }
            let needs_fetch = coord
                .clipboard
                .get_item(&item.id)
                .ok()
                .flatten()
                .and_then(|stored| stored.blob_path)
                .is_none_or(|path| !Path::new(&path).is_file());
            if needs_fetch {
                let bytes = match coord
                    .fetch_blob_active(&blob_sha, Some(&item.origin_device_id))
                    .await
                {
                    Ok(bytes) => bytes,
                    Err(err) => {
                        eprintln!(
                            "[palex] warning: seamless large-text blob fetch failed for {}: {err}",
                            item.id
                        );
                        return;
                    }
                };
                if !coord.is_candidate_active(my_gen) {
                    return;
                }
                if let Err(err) = coord.clipboard.attach_remote_text_bytes(&item.id, &bytes) {
                    eprintln!(
                        "[palex] warning: failed to attach remote large-text blob {}: {err}",
                        item.id
                    );
                    return;
                }
                emit_clipboard(&coord.sink);
            }

            if !coord.is_candidate_active(my_gen) {
                return;
            }
            let clipboard = Arc::clone(&coord.clipboard);
            let item_id = item.id.clone();
            let coord_blocking = Arc::clone(&coord);
            let _ = tokio::task::spawn_blocking(move || {
                if !coord_blocking.is_candidate_active(my_gen) {
                    return;
                }
                coord_blocking.flush_local_before_replace();
                if !coord_blocking.is_candidate_active(my_gen) {
                    return;
                }
                let Ok(Some(full_text)) = clipboard.get_full_text(&item_id) else {
                    return;
                };
                if let Err(err) =
                    clipboard.apply_remote_text_to_clipboard(&full_text, Some(start_token))
                {
                    eprintln!("[palex] warning: seamless large-text replace failed: {err}");
                }
            })
            .await;
        });
    }

    fn spawn_async_image_blob_replace(self: &Arc<Self>, item: ClipItem, blob_sha: String) {
        self.flush_local_before_replace();
        let Ok(start_token) = self.clipboard.current_change_token() else {
            return;
        };
        let my_gen = self.auto_replace.bump_gen();
        let coord = Arc::clone(self);
        self.runtime.spawn(async move {
            if !coord.is_candidate_active(my_gen) {
                return;
            }
            let needs_fetch = coord
                .clipboard
                .get_item(&item.id)
                .ok()
                .flatten()
                .and_then(|stored| stored.blob_path)
                .is_none_or(|path| !Path::new(&path).is_file());
            if needs_fetch {
                let bytes = match coord
                    .fetch_blob_active(&blob_sha, Some(&item.origin_device_id))
                    .await
                {
                    Ok(bytes) => bytes,
                    Err(err) => {
                        eprintln!(
                            "[palex] warning: seamless image blob fetch failed for {}: {err}",
                            item.id
                        );
                        return;
                    }
                };
                if !coord.is_candidate_active(my_gen) {
                    return;
                }
                if let Err(err) = coord
                    .clipboard
                    .attach_remote_image_bytes(&item.id, &bytes, Some(&item.mime))
                {
                    eprintln!(
                        "[palex] warning: failed to attach remote image blob {}: {err}",
                        item.id
                    );
                    return;
                }
                emit_clipboard(&coord.sink);
            }

            if !coord.is_candidate_active(my_gen) {
                return;
            }
            let clipboard = Arc::clone(&coord.clipboard);
            let item_id = item.id.clone();
            let coord_blocking = Arc::clone(&coord);
            let _ = tokio::task::spawn_blocking(move || {
                if !coord_blocking.is_candidate_active(my_gen) {
                    return;
                }
                coord_blocking.flush_local_before_replace();
                if !coord_blocking.is_candidate_active(my_gen) {
                    return;
                }
                if let Err(err) =
                    clipboard.apply_remote_image_to_clipboard(&item_id, Some(start_token))
                {
                    eprintln!("[palex] warning: seamless image replace failed: {err}");
                }
            })
            .await;
        });
    }

    fn is_candidate_active(&self, my_gen: u64) -> bool {
        self.is_session_current()
            && !self.auto_replace.is_paused()
            && self.auto_replace.current_gen() == my_gen
    }

    async fn fetch_blob_active(
        &self,
        sha256: &str,
        preferred_device_id: Option<&str>,
    ) -> Result<Vec<u8>, String> {
        let active = self
            .active_handle
            .read()
            .ok()
            .and_then(|guard| guard.clone());
        match active {
            Some(ActiveHandle::Relay(handle)) => handle
                .fetch_blob(sha256)
                .await
                .map_err(|err| sanitize_message(&err.to_string(), None)),
            Some(ActiveHandle::Lan(handle)) => handle
                .fetch_blob(sha256, preferred_device_id)
                .await
                .map_err(|err| sanitize_message(&err.to_string(), None)),
            None => Err("sync transport is no longer active".to_string()),
        }
    }
}

async fn stop_transport(
    session_guard: &mut Option<ActiveTransport>,
    active_handle: &RwLock<Option<ActiveHandle>>,
    generation: &AtomicU64,
) {
    generation.fetch_add(1, Ordering::AcqRel);
    if let Ok(mut guard) = active_handle.write() {
        *guard = None;
    }
    match session_guard.take() {
        Some(ActiveTransport::Relay(session)) => {
            session.handle.shutdown().await;
            let _ = tokio::time::timeout(Duration::from_secs(2), session.event_task).await;
        }
        Some(ActiveTransport::Lan(session)) => {
            session.handle.shutdown().await;
            let _ = tokio::time::timeout(Duration::from_secs(2), session.event_task).await;
        }
        None => {}
    }
}

fn handle_remote_item_received(
    item: ClipItem,
    local_device_id: &str,
    clipboard: &Arc<ClipboardService>,
    coordinator: &Arc<AutoReplaceCoordinator>,
    remote_file_ref_hook: &Arc<RwLock<Option<RemoteFileRefHook>>>,
    sink: &Arc<RwLock<Arc<dyn DesktopEventSink>>>,
) {
    if item.origin_device_id == local_device_id {
        return;
    }
    match clipboard.upsert_remote_item(&item) {
        Ok(_stored) => {
            if item.kind == ClipKind::FileRef {
                if let Ok(guard) = remote_file_ref_hook.read()
                    && let Some(ref hook) = *guard
                {
                    hook(&item);
                }
            } else {
                coordinator.maybe_apply_remote(&item, RemoteDeliveryMode::Live);
            }
            emit_clipboard(sink);
        }
        Err(err) => {
            eprintln!("[palex] warning: failed to persist remote clip item: {err}");
        }
    }
}

fn handle_remote_item_deleted(
    id: &str,
    clipboard: &Arc<ClipboardService>,
    sink: &Arc<RwLock<Arc<dyn DesktopEventSink>>>,
) {
    match clipboard.delete_item(id) {
        Ok(_) => emit_clipboard(sink),
        Err(err) => {
            eprintln!("[palex] warning: failed to apply remote delete tombstone: {err}");
        }
    }
}

struct ClipboardRemoteApplier {
    local_device_id: String,
    clipboard: Arc<ClipboardService>,
    sink: Arc<RwLock<Arc<dyn DesktopEventSink>>>,
    coordinator: Arc<AutoReplaceCoordinator>,
    remote_file_ref_hook: Arc<RwLock<Option<RemoteFileRefHook>>>,
    generation: Arc<AtomicU64>,
    expected_gen: u64,
}

impl RemoteEventApplier for ClipboardRemoteApplier {
    fn apply_remote_item(&self, item: &ClipItem) -> Result<(), String> {
        self.apply_remote_item_with_mode(item, RemoteDeliveryMode::Live)
    }

    fn apply_remote_item_with_mode(
        &self,
        item: &ClipItem,
        mode: RemoteDeliveryMode,
    ) -> Result<(), String> {
        if self.generation.load(Ordering::Acquire) != self.expected_gen {
            return Err("sync session superseded".to_string());
        }
        if item.origin_device_id == self.local_device_id {
            return Ok(());
        }
        self.clipboard
            .upsert_remote_item(item)
            .map_err(|err| format!("failed to persist remote clip item: {err}"))?;

        if item.kind == ClipKind::FileRef {
            if let Ok(guard) = self.remote_file_ref_hook.read()
                && let Some(ref hook) = *guard
            {
                hook(item);
            }
        } else if mode == RemoteDeliveryMode::Live {
            // CatchUp items persist to SQLite first and are evaluated ONCE after batch completion
            // inside `on_sync_batch_complete` to prevent reconnect clipboard storms.
            self.coordinator.maybe_apply_remote(item, mode);
        }
        emit_clipboard(&self.sink);
        Ok(())
    }

    fn on_sync_batch_complete(&self, latest_remote_item: Option<&ClipItem>) {
        if self.generation.load(Ordering::Acquire) != self.expected_gen {
            return;
        }
        if let Some(latest) = latest_remote_item
            && latest.origin_device_id != self.local_device_id
        {
            self.coordinator
                .maybe_apply_remote(latest, RemoteDeliveryMode::CatchUp);
        }
    }

    fn apply_remote_delete(&self, id: &str, _seq: u64) -> Result<(), String> {
        if self.generation.load(Ordering::Acquire) != self.expected_gen {
            return Err("sync session superseded".to_string());
        }
        self.clipboard
            .delete_item(id)
            .map_err(|err| format!("failed to apply remote delete tombstone: {err}"))?;
        emit_clipboard(&self.sink);
        Ok(())
    }
}

fn resolve_relay_state_path(
    sync_state_base: &Path,
    settings: &AppSettings,
    token: Option<&str>,
    platform: DevicePlatform,
) -> Option<PathBuf> {
    let relay_url = settings.relay_url.trim();
    if relay_url.is_empty() {
        return None;
    }
    let token = token?.trim();
    if token.is_empty() {
        return None;
    }
    let cfg = SyncConfig::new(relay_url, token, settings.device_id.clone(), platform);
    cfg.scoped_state_path(sync_state_base).ok()
}

fn read_scoped_relay_counters(
    sync_state_base: &Path,
    settings: &AppSettings,
    token: Option<&str>,
    platform: DevicePlatform,
) -> (u64, usize) {
    let Some(scoped_path) = resolve_relay_state_path(sync_state_base, settings, token, platform)
    else {
        return (0, 0);
    };
    read_persisted_sync_counters(&scoped_path)
}

fn read_persisted_sync_counters(sync_state_path: &Path) -> (u64, usize) {
    match SyncStateStore::open(Some(sync_state_path.to_path_buf())) {
        Ok(store) => (store.last_seq(), store.pending_len()),
        Err(_) => (0, 0),
    }
}

fn map_relay_status(
    status: &SyncStatus,
    latest_seq: u64,
    pending_count: usize,
    auto_replace_paused: bool,
) -> SyncStatusDto {
    match status {
        SyncStatus::Disabled => SyncStatusDto {
            mode: SyncMode::Relay,
            state: SyncStateKind::Disabled,
            latest_seq,
            latency_ms: None,
            pending_count,
            connected_peers: 0,
            listen_port: None,
            peers: Vec::new(),
            message: None,
            auto_replace_paused,
        },
        SyncStatus::Connecting => SyncStatusDto {
            mode: SyncMode::Relay,
            state: SyncStateKind::Connecting,
            latest_seq,
            latency_ms: None,
            pending_count,
            connected_peers: 0,
            listen_port: None,
            peers: Vec::new(),
            message: None,
            auto_replace_paused,
        },
        SyncStatus::Connected {
            latest_seq: seq,
            latency_ms,
        } => SyncStatusDto {
            mode: SyncMode::Relay,
            state: SyncStateKind::Connected,
            latest_seq: (*seq).max(latest_seq),
            latency_ms: *latency_ms,
            pending_count,
            connected_peers: 0,
            listen_port: None,
            peers: Vec::new(),
            message: None,
            auto_replace_paused,
        },
        SyncStatus::Reconnecting { message, .. } => SyncStatusDto {
            mode: SyncMode::Relay,
            state: SyncStateKind::Reconnecting,
            latest_seq,
            latency_ms: None,
            pending_count,
            connected_peers: 0,
            listen_port: None,
            peers: Vec::new(),
            message: Some(sanitize_message(message, None)),
            auto_replace_paused,
        },
        SyncStatus::AuthError { message } => SyncStatusDto {
            mode: SyncMode::Relay,
            state: SyncStateKind::AuthError,
            latest_seq,
            latency_ms: None,
            pending_count,
            connected_peers: 0,
            listen_port: None,
            peers: Vec::new(),
            message: Some(sanitize_message(message, None)),
            auto_replace_paused,
        },
    }
}

fn map_lan_status(status: &LanStatus, auto_replace_paused: bool) -> SyncStatusDto {
    match status {
        LanStatus::Disabled => SyncStatusDto {
            mode: SyncMode::LanP2p,
            state: SyncStateKind::Disabled,
            latest_seq: 0,
            latency_ms: None,
            pending_count: 0,
            connected_peers: 0,
            listen_port: None,
            peers: Vec::new(),
            message: None,
            auto_replace_paused,
        },
        LanStatus::Listening { listen_port, peers } => {
            let mapped_peers: Vec<LanPeerDto> =
                peers.iter().cloned().map(LanPeerDto::from).collect();
            SyncStatusDto {
                mode: SyncMode::LanP2p,
                state: SyncStateKind::Connecting,
                latest_seq: 0,
                latency_ms: None,
                pending_count: 0,
                connected_peers: 0,
                listen_port: Some(*listen_port),
                peers: mapped_peers,
                message: None,
                auto_replace_paused,
            }
        }
        LanStatus::Connected {
            listen_port,
            latency_ms,
            peers,
        } => {
            let mapped_peers: Vec<LanPeerDto> =
                peers.iter().cloned().map(LanPeerDto::from).collect();
            let connected_peers = mapped_peers.iter().filter(|p| p.connected).count();
            SyncStatusDto {
                mode: SyncMode::LanP2p,
                state: SyncStateKind::Connected,
                latest_seq: 0,
                latency_ms: *latency_ms,
                pending_count: 0,
                connected_peers,
                listen_port: Some(*listen_port),
                peers: mapped_peers,
                message: None,
                auto_replace_paused,
            }
        }
        LanStatus::Error { message } => SyncStatusDto {
            mode: SyncMode::LanP2p,
            state: SyncStateKind::AuthError,
            latest_seq: 0,
            latency_ms: None,
            pending_count: 0,
            connected_peers: 0,
            listen_port: None,
            peers: Vec::new(),
            message: Some(sanitize_message(message, None)),
            auto_replace_paused,
        },
    }
}

fn store_and_emit_status(
    status: &RwLock<SyncStatusDto>,
    sink: &RwLock<Arc<dyn DesktopEventSink>>,
    dto: SyncStatusDto,
) {
    if let Ok(mut guard) = status.write() {
        *guard = dto.clone();
    }
    if let Ok(guard) = sink.read() {
        guard.emit_sync_status(&dto);
    }
}

fn emit_clipboard(sink: &RwLock<Arc<dyn DesktopEventSink>>) {
    if let Ok(guard) = sink.read() {
        guard.emit_clipboard_updated();
    }
}

/// Redacts any secret token substring and strips control characters from diagnostic messages.
pub fn sanitize_message(raw: &str, secret_token: Option<&str>) -> String {
    let redacted = match secret_token {
        Some(tok) if !tok.is_empty() => raw.replace(tok, "[REDACTED]"),
        _ => raw.to_string(),
    };
    let mut out = String::with_capacity(redacted.len().min(256));
    for ch in redacted.chars() {
        if out.len() >= 256 {
            break;
        }
        if ch == '\r' || ch == '\n' || ch == '\t' {
            out.push(' ');
        } else if !ch.is_control() {
            out.push(ch);
        }
    }
    let trimmed = out.trim();
    if trimmed.is_empty() {
        "sync error".to_string()
    } else {
        trimmed.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_lan_status_and_serializes_ipc_contract_camel_case() {
        let peer = LanPeerInfo {
            device_id: "win-desktop".to_string(),
            platform: DevicePlatform::Windows,
            address: "192.168.1.42:48787".to_string(),
            connected: true,
            latency_ms: Some(2),
            last_seen_ms: 1_795_755_000_000,
            discovered_via: LanDiscoverySource::Multicast,
        };
        let dto = map_lan_status(
            &LanStatus::Connected {
                listen_port: 48787,
                latency_ms: Some(2),
                peers: vec![peer],
            },
            false,
        );
        assert_eq!(dto.mode, SyncMode::LanP2p);
        assert_eq!(dto.state, SyncStateKind::Connected);
        assert_eq!(dto.connected_peers, 1);
        assert_eq!(dto.listen_port, Some(48787));
        assert_eq!(dto.latency_ms, Some(2));
        assert_eq!(dto.peers.len(), 1);
        assert_eq!(dto.peers[0].discovered_via, LanDiscoverySourceDto::Multicast);

        let json = serde_json::to_value(&dto).expect("serialize SyncStatusDto");
        assert_eq!(json["mode"], "lan_p2p");
        assert_eq!(json["state"], "connected");
        assert_eq!(json["connectedPeers"], 1);
        assert_eq!(json["listenPort"], 48787);
        assert_eq!(json["peers"][0]["deviceId"], "win-desktop");
        assert_eq!(json["peers"][0]["discoveredVia"], "multicast");
        assert_eq!(json["peers"][0]["latencyMs"], 2);
        assert_eq!(json["peers"][0]["lastSeenMs"], 1_795_755_000_000_i64);
    }
}
