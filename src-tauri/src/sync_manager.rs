//! Cross-device sync lifecycle manager bridging `palex-sync`, `palex-clipboard`, and `TokenStore`.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use palex_clipboard::{ClipboardService, StoredClipItem, sha256_hex};
use palex_protocol::{ClipKind, DevicePlatform};
use palex_sync::{
    RelayBlobClient, SyncClient, SyncConfig, SyncError, SyncEvent, SyncHandle, SyncStateStore,
    SyncStatus,
};
use serde::{Deserialize, Serialize};
use tokio::task::JoinHandle;

use crate::settings::AppSettings;
use crate::token_store::{TokenStore, validate_and_trim_token};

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

/// CamelCase live sync status DTO matching `SyncStatusDto` in `src/types/ipc.ts`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncStatusDto {
    pub state: SyncStateKind,
    pub latest_seq: u64,
    pub latency_ms: Option<u64>,
    pub pending_count: usize,
    pub message: Option<String>,
}

/// Response DTO for `save_sync_token` and `clear_sync_token`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveSyncTokenResponse {
    pub has_sync_token: bool,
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
}

/// Default no-op event sink for headless tests.
#[derive(Debug, Default)]
pub struct NoopEventSink;

impl DesktopEventSink for NoopEventSink {
    fn emit_clipboard_updated(&self) {}
    fn emit_settings_updated(&self, _settings: &AppSettings) {}
    fn emit_sync_status(&self, _status: &SyncStatusDto) {}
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
struct SessionFingerprint {
    relay_url: String,
    device_id: String,
    token_sha256: String,
    platform: DevicePlatform,
}

struct ActiveSession {
    fingerprint: SessionFingerprint,
    handle: SyncHandle,
    event_task: JoinHandle<()>,
}

/// Coordinates the background `palex-sync` client, lazy blob fetch/upload, and UI status updates.
pub struct SyncManager {
    runtime: SyncRuntime,
    clipboard: Arc<ClipboardService>,
    settings: Arc<RwLock<AppSettings>>,
    token_store: Arc<dyn TokenStore>,
    sync_state_path: PathBuf,
    event_sink: Arc<RwLock<Arc<dyn DesktopEventSink>>>,
    generation: Arc<AtomicU64>,
    status: Arc<RwLock<SyncStatusDto>>,
    active_handle: Arc<RwLock<Option<SyncHandle>>>,
    session_lock: Arc<tokio::sync::Mutex<Option<ActiveSession>>>,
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
        let (initial_seq, initial_pending) = read_persisted_sync_counters(&sync_state_path);
        let initial_status = SyncStatusDto {
            state: SyncStateKind::Disabled,
            latest_seq: initial_seq,
            latency_ms: None,
            pending_count: initial_pending,
            message: None,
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
            session_lock: Arc::new(tokio::sync::Mutex::new(None)),
        }
    }

    /// Returns the shared Tokio runtime handle used for sync background tasks.
    pub fn runtime_handle(&self) -> tokio::runtime::Handle {
        self.runtime.handle()
    }

    /// Returns a snapshot of the current live sync status (enriched with live cursor & queue size).
    pub fn status(&self) -> SyncStatusDto {
        let mut snapshot = self
            .status
            .read()
            .map(|guard| guard.clone())
            .unwrap_or_default();
        if let Ok(guard) = self.active_handle.read()
            && let Some(ref handle) = *guard
        {
            snapshot.latest_seq = handle.last_seq();
            snapshot.pending_count = handle.pending_count();
        }
        snapshot
    }

    /// Returns a clone of the active `SyncHandle` if sync is currently running.
    pub fn active_handle(&self) -> Option<SyncHandle> {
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

    /// Reconciles the running `SyncClient` lifecycle against current settings and Keychain token.
    pub async fn reconcile(&self, force_restart: bool) -> SyncStatusDto {
        let mut session_guard = self.session_lock.lock().await;

        let settings = self
            .settings
            .read()
            .map(|guard| guard.clone())
            .unwrap_or_default();

        if !settings.sync_enabled {
            stop_session(&mut session_guard, &self.active_handle, &self.generation).await;
            let (latest_seq, pending_count) = read_persisted_sync_counters(&self.sync_state_path);
            let dto = SyncStatusDto {
                state: SyncStateKind::Disabled,
                latest_seq,
                latency_ms: None,
                pending_count,
                message: None,
            };
            self.set_and_emit_status(dto.clone());
            return dto;
        }

        let relay_url = settings.relay_url.trim().to_string();
        if relay_url.is_empty() {
            stop_session(&mut session_guard, &self.active_handle, &self.generation).await;
            let (latest_seq, pending_count) = read_persisted_sync_counters(&self.sync_state_path);
            let dto = SyncStatusDto {
                state: SyncStateKind::Disabled,
                latest_seq,
                latency_ms: None,
                pending_count,
                message: Some("Relay URL is required to enable sync.".to_string()),
            };
            self.set_and_emit_status(dto.clone());
            return dto;
        }

        let token = match self.token_store.get_token() {
            Ok(Some(tok)) => tok,
            Ok(None) => {
                stop_session(&mut session_guard, &self.active_handle, &self.generation).await;
                let (latest_seq, pending_count) =
                    read_persisted_sync_counters(&self.sync_state_path);
                let dto = SyncStatusDto {
                    state: SyncStateKind::Disabled,
                    latest_seq,
                    latency_ms: None,
                    pending_count,
                    message: Some("Save a relay Bearer token in Keychain to sync.".to_string()),
                };
                self.set_and_emit_status(dto.clone());
                return dto;
            }
            Err(err) => {
                stop_session(&mut session_guard, &self.active_handle, &self.generation).await;
                let (latest_seq, pending_count) =
                    read_persisted_sync_counters(&self.sync_state_path);
                let dto = SyncStatusDto {
                    state: SyncStateKind::AuthError,
                    latest_seq,
                    latency_ms: None,
                    pending_count,
                    message: Some(sanitize_message(&err, None)),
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
        let fingerprint = SessionFingerprint {
            relay_url: relay_url.clone(),
            device_id: device_id.clone(),
            token_sha256: sha256_hex(token.as_bytes()),
            platform,
        };

        if !force_restart
            && let Some(existing) = session_guard.as_ref()
            && existing.fingerprint == fingerprint
            && !matches!(existing.handle.status(), SyncStatus::AuthError { .. })
        {
            return self.status();
        }

        let mut config = SyncConfig::new(relay_url, token.clone(), device_id.clone(), platform);
        config.state_path = Some(self.sync_state_path.clone());

        if let Err(err) = config.validate() {
            stop_session(&mut session_guard, &self.active_handle, &self.generation).await;
            let (latest_seq, pending_count) = read_persisted_sync_counters(&self.sync_state_path);
            let dto = SyncStatusDto {
                state: SyncStateKind::Disabled,
                latest_seq,
                latency_ms: None,
                pending_count,
                message: Some(sanitize_message(&err.to_string(), Some(&token))),
            };
            self.set_and_emit_status(dto.clone());
            return dto;
        }

        stop_session(&mut session_guard, &self.active_handle, &self.generation).await;
        let next_gen = self.generation.fetch_add(1, Ordering::AcqRel) + 1;

        let rt_handle = self.runtime.handle();
        let start_res = {
            let _guard = rt_handle.enter();
            SyncClient::start(config)
        };

        let (handle, mut event_rx) = match start_res {
            Ok(pair) => pair,
            Err(err) => {
                let (latest_seq, pending_count) =
                    read_persisted_sync_counters(&self.sync_state_path);
                let dto = SyncStatusDto {
                    state: SyncStateKind::Disabled,
                    latest_seq,
                    latency_ms: None,
                    pending_count,
                    message: Some(sanitize_message(&err.to_string(), Some(&token))),
                };
                self.set_and_emit_status(dto.clone());
                return dto;
            }
        };

        if let Ok(mut guard) = self.active_handle.write() {
            *guard = Some(handle.clone());
        }

        let initial_dto = map_sync_status(&handle.status(), handle.last_seq(), handle.pending_count());
        self.set_and_emit_status(initial_dto.clone());

        let pump_handle = handle.clone();
        let pump_clipboard = Arc::clone(&self.clipboard);
        let pump_settings = Arc::clone(&self.settings);
        let pump_sink = Arc::clone(&self.event_sink);
        let pump_status = Arc::clone(&self.status);
        let pump_gen = Arc::clone(&self.generation);
        let local_device_id = device_id;

        let event_task = rt_handle.spawn(async move {
            while let Some(event) = event_rx.recv().await {
                if pump_gen.load(Ordering::Acquire) != next_gen {
                    break;
                }

                match event {
                    SyncEvent::RemoteItemReceived(item) => {
                        if item.origin_device_id == local_device_id {
                            continue;
                        }
                        match pump_clipboard.upsert_remote_item(&item) {
                            Ok(_stored) => {
                                let auto_copy = pump_settings
                                    .read()
                                    .map(|s| s.auto_copy_remote_text)
                                    .unwrap_or(false);
                                if auto_copy
                                    && item.kind == ClipKind::Text
                                    && let Some(text) = item.inline_text.as_deref()
                                    && !text.is_empty()
                                {
                                    // Arms EchoGuard inside ClipboardService so local watcher never echoes back.
                                    if let Err(err) = pump_clipboard.copy_plain_text(text, true) {
                                        eprintln!(
                                            "[palex] warning: auto-copy remote text failed: {err}"
                                        );
                                    }
                                }
                                emit_clipboard(&pump_sink);
                            }
                            Err(err) => {
                                eprintln!(
                                    "[palex] warning: failed to persist remote clip item: {err}"
                                );
                            }
                        }
                    }
                    SyncEvent::RemoteItemDeleted { id, .. } => {
                        match pump_clipboard.delete_item(&id) {
                            Ok(_) => emit_clipboard(&pump_sink),
                            Err(err) => {
                                eprintln!(
                                    "[palex] warning: failed to apply remote delete tombstone: {err}"
                                );
                            }
                        }
                    }
                    SyncEvent::StatusChanged(next_status) => {
                        if pump_gen.load(Ordering::Acquire) == next_gen {
                            let dto = map_sync_status(
                                &next_status,
                                pump_handle.last_seq(),
                                pump_handle.pending_count(),
                            );
                            store_and_emit_status(&pump_status, &pump_sink, dto);
                        }
                    }
                    SyncEvent::CursorAdvanced(_) | SyncEvent::AckReceived { .. } => {
                        if pump_gen.load(Ordering::Acquire) == next_gen {
                            let dto = map_sync_status(
                                &pump_handle.status(),
                                pump_handle.last_seq(),
                                pump_handle.pending_count(),
                            );
                            store_and_emit_status(&pump_status, &pump_sink, dto);
                        }
                    }
                }
            }
        });

        *session_guard = Some(ActiveSession {
            fingerprint,
            handle,
            event_task,
        });

        initial_dto
    }

    /// Spawns a background push for a locally captured clipboard item (uploading image blobs first).
    pub fn spawn_push_captured_item(self: &Arc<Self>, item: StoredClipItem) {
        if self.active_handle().is_none() {
            return;
        }
        let mgr = Arc::clone(self);
        self.runtime.handle().spawn(async move {
            if let Err(err) = mgr.push_captured_item_async(item).await {
                eprintln!("[palex] warning: sync push failed: {err}");
            }
        });
    }

    /// Uploads any image blob to the relay BEFORE pushing metadata so remote devices never see
    /// an image event before its blob is available for lazy fetch.
    pub async fn push_captured_item_async(&self, item: StoredClipItem) -> Result<(), String> {
        let Some(handle) = self.active_handle() else {
            return Ok(());
        };

        let (retention_days, device_id) = self
            .settings
            .read()
            .map(|s| (s.clipboard_retention_days, s.device_id.clone()))
            .unwrap_or((30, item.origin_device_id.clone()));

        let ttl_ms = i64::from(retention_days.max(1)).saturating_mul(86_400_000);
        let ttl_expires_at_ms = item.created_at_ms.saturating_add(ttl_ms);

        let mut protocol_item = item
            .to_protocol_item(0, ttl_expires_at_ms)
            .map_err(|err| format!("failed to build protocol item: {err}"))?;
        protocol_item.origin_device_id = device_id;
        protocol_item.origin_platform = self
            .clipboard
            .platform()
            .unwrap_or(protocol_item.origin_platform);

        if item.kind == ClipKind::Image {
            let Some(blob_path) = item.blob_path.as_deref() else {
                return Err(format!("local image item {} is missing blob_path", item.id));
            };
            let bytes = self
                .clipboard
                .blob_store()
                .read_blob(Path::new(blob_path))
                .map_err(|err| format!("failed to read local image blob: {err}"))?;
            handle
                .upload_blob(&item.sha256, &bytes, &item.mime)
                .await
                .map_err(|err| sanitize_message(&format!("failed to upload image blob: {err}"), None))?;
        }

        handle
            .push_item(protocol_item)
            .map_err(|err| sanitize_message(&format!("failed to enqueue sync push: {err}"), None))?;

        let dto = map_sync_status(&handle.status(), handle.last_seq(), handle.pending_count());
        self.set_and_emit_status(dto);
        Ok(())
    }

    /// Enqueues a remote tombstone delete if sync is active.
    pub fn propagate_delete(&self, clip_id: &str) {
        let Some(handle) = self.active_handle() else {
            return;
        };
        if let Err(err) = handle.delete_item(clip_id.to_string()) {
            eprintln!("[palex] warning: failed to enqueue sync delete: {err}");
            return;
        }
        let dto = map_sync_status(&handle.status(), handle.last_seq(), handle.pending_count());
        self.set_and_emit_status(dto);
    }

    /// Lazily fetches a verified image blob from the relay by SHA-256 digest.
    pub async fn fetch_blob(&self, sha256: &str) -> Result<Vec<u8>, String> {
        if let Some(handle) = self.active_handle() {
            return handle
                .fetch_blob(sha256)
                .await
                .map_err(|err| sanitize_message(&format!("failed to fetch remote image: {err}"), None));
        }

        // Fall back to a one-shot HTTP blob client if relay URL and Keychain token are configured.
        let settings = self
            .settings
            .read()
            .map(|s| s.clone())
            .map_err(|_| "settings lock poisoned".to_string())?;
        let relay_url = settings.relay_url.trim();
        if relay_url.is_empty() {
            return Err("sync relay URL is not configured to download remote image".to_string());
        }
        let token = self
            .token_store
            .get_token()?
            .ok_or_else(|| "no sync token saved in Keychain to download remote image".to_string())?;
        let platform = self
            .clipboard
            .platform()
            .unwrap_or_else(|_| palex_clipboard::current_platform());
        let cfg = SyncConfig::new(relay_url, token.clone(), settings.device_id, platform);
        let client = RelayBlobClient::new(&cfg)
            .map_err(|err| sanitize_message(&err.to_string(), Some(&token)))?;
        client
            .fetch_blob(sha256)
            .await
            .map_err(|err| sanitize_message(&format!("failed to fetch remote image: {err}"), Some(&token)))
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

    /// Cleanly shuts down any running `SyncClient` and awaits worker termination.
    pub async fn shutdown_async(&self) {
        let mut session_guard = self.session_lock.lock().await;
        stop_session(&mut session_guard, &self.active_handle, &self.generation).await;
        let (latest_seq, pending_count) = read_persisted_sync_counters(&self.sync_state_path);
        let dto = SyncStatusDto {
            state: SyncStateKind::Disabled,
            latest_seq,
            latency_ms: None,
            pending_count,
            message: None,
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
                && let Some(handle) = guard.take()
            {
                handle.request_shutdown();
            }
        }
    }

    fn set_and_emit_status(&self, dto: SyncStatusDto) {
        store_and_emit_status(&self.status, &self.event_sink, dto);
    }
}

async fn stop_session(
    session_guard: &mut Option<ActiveSession>,
    active_handle: &RwLock<Option<SyncHandle>>,
    generation: &AtomicU64,
) {
    generation.fetch_add(1, Ordering::AcqRel);
    if let Ok(mut guard) = active_handle.write() {
        *guard = None;
    }
    if let Some(session) = session_guard.take() {
        session.handle.shutdown().await;
        let _ = tokio::time::timeout(Duration::from_secs(2), session.event_task).await;
    }
}

fn read_persisted_sync_counters(sync_state_path: &Path) -> (u64, usize) {
    match SyncStateStore::open(Some(sync_state_path.to_path_buf())) {
        Ok(store) => (store.last_seq(), store.pending_len()),
        Err(_) => (0, 0),
    }
}

fn map_sync_status(status: &SyncStatus, latest_seq: u64, pending_count: usize) -> SyncStatusDto {
    match status {
        SyncStatus::Disabled => SyncStatusDto {
            state: SyncStateKind::Disabled,
            latest_seq,
            latency_ms: None,
            pending_count,
            message: None,
        },
        SyncStatus::Connecting => SyncStatusDto {
            state: SyncStateKind::Connecting,
            latest_seq,
            latency_ms: None,
            pending_count,
            message: None,
        },
        SyncStatus::Connected {
            latest_seq: seq,
            latency_ms,
        } => SyncStatusDto {
            state: SyncStateKind::Connected,
            latest_seq: (*seq).max(latest_seq),
            latency_ms: *latency_ms,
            pending_count,
            message: None,
        },
        SyncStatus::Reconnecting { message, .. } => SyncStatusDto {
            state: SyncStateKind::Reconnecting,
            latest_seq,
            latency_ms: None,
            pending_count,
            message: Some(sanitize_message(message, None)),
        },
        SyncStatus::AuthError { message } => SyncStatusDto {
            state: SyncStateKind::AuthError,
            latest_seq,
            latency_ms: None,
            pending_count,
            message: Some(sanitize_message(message, None)),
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
