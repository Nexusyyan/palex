//! Low-memory streaming cross-device file transfer engine (LAN P2P primary + Relay <= 200 MiB).
//!
//! Guarantees strictly bounded RAM usage regardless of file size:
//! - LAN P2P reads/writes 256 KiB chunks directly from/to `tokio::fs::File` over a bounded
//!   backpressured channel (`Semaphore(2)` max concurrent transfers, bounded receiver sink).
//! - Relay mode streams files `<= MAX_RELAY_FILE_BYTES` (200 MiB) via `/v1/files/{sha256}`
//!   with incremental SHA-256 verification and `HEAD` deduplication.
//! - Received files are sanitized against path traversal / Windows reserved names, written to
//!   `.palex-xfer-*.part`, verified by SHA-256, and atomically renamed into the receive folder
//!   (defaulting to `~/Downloads/Palex`) with collision-safe `(1)` / `(2)` suffixes.
//! - By default (`modify_clipboard_on_receive = false`), incoming transfers NEVER mutate the
//!   receiver's OS clipboard; users can explicitly open, reveal, or copy received files.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use palex_clipboard::{ClipboardService, FILE_REF_MIME, StoredClipItem};
use palex_protocol::{
    ClipItem, ClipKind, FileRefEntry, FileRefPayload, FileTransferSourceMode,
    MAX_FILE_TRANSFER_ITEMS, MAX_RELAY_FILE_BYTES, sanitize_transfer_filename,
};
use palex_sync::{
    BLOB_CHUNK_SIZE, FileOfferEntry, FileOfferPayload, LanFileFrameEvent, LanFrame, LanHandle,
    SyncError, hash_file_streaming,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::sync::{Semaphore, mpsc};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::settings::{AppSettings, FileTransferSettings, SyncMode};
use crate::sync_manager::{DesktopEventSink, SyncManager};

const MAX_CONCURRENT_FILE_TRANSFERS: usize = 2;
const MAX_HISTORY_TRANSFERS: usize = 64;
const PROGRESS_EMIT_INTERVAL: Duration = Duration::from_millis(120);
const INBOUND_FRAME_CHANNEL_CAPACITY: usize = 16;

/// Direction of a tracked file transfer batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferDirection {
    Send,
    Receive,
}

/// Transport channel carrying the file transfer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferChannel {
    LanP2p,
    Relay,
}

/// Lifecycle state of a file transfer batch or individual file entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferStatus {
    Queued,
    Offering,
    Transferring,
    AvailableToPull,
    Completed,
    Failed,
    Cancelled,
}

impl TransferStatus {
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }
}

/// Per-file state snapshot inside a [`FileTransferDto`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TransferFileItemDto {
    pub file_index: u32,
    pub file_name: String,
    pub byte_size: u64,
    pub transferred_bytes: u64,
    pub sha256: String,
    pub mime: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_path: Option<String>,
    pub status: TransferStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// CamelCase transfer batch DTO exchanged over Tauri IPC and `palex://transfer-updated`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileTransferDto {
    pub transfer_id: String,
    pub direction: TransferDirection,
    pub channel: TransferChannel,
    pub source_mode: FileTransferSourceMode,
    pub peer_device_id: String,
    pub status: TransferStatus,
    pub files: Vec<TransferFileItemDto>,
    pub total_bytes: u64,
    pub transferred_bytes: u64,
    pub speed_bytes_per_sec: u64,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default)]
    pub skipped_directories: usize,
}

/// Resolves the active local receive directory (`settings.receive_dir` or `~/Downloads/Palex`).
pub fn resolve_receive_dir(settings: &FileTransferSettings) -> PathBuf {
    let configured = settings.receive_dir.trim();
    if !configured.is_empty() {
        return PathBuf::from(configured);
    }
    if let Some(home) = home_dir_from_env() {
        return home.join("Downloads").join("Palex");
    }
    std::env::temp_dir().join("palex-downloads")
}

fn home_dir_from_env() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        if let Some(profile) = std::env::var_os("USERPROFILE")
            && !profile.is_empty()
        {
            return Some(PathBuf::from(profile));
        }
    }
    if let Some(home) = std::env::var_os("HOME")
        && !home.is_empty()
    {
        return Some(PathBuf::from(home));
    }
    None
}

/// Returns a collision-free destination file path inside `dir`, appending ` (1)`, ` (2)`, etc.
pub fn next_unique_file_path(dir: &Path, raw_name: &str) -> PathBuf {
    let safe_name = sanitize_transfer_filename(raw_name);
    let direct = dir.join(&safe_name);
    if !direct.exists() {
        return direct;
    }

    let (stem, ext) = match safe_name.rfind('.') {
        Some(idx) if idx > 0 && idx + 1 < safe_name.len() => {
            (&safe_name[..idx], Some(&safe_name[idx..]))
        }
        _ => (safe_name.as_str(), None),
    };

    for counter in 1u32..10_000 {
        let candidate_name = match ext {
            Some(ext) => format!("{stem} ({counter}){ext}"),
            None => format!("{stem} ({counter})"),
        };
        let candidate = dir.join(candidate_name);
        if !candidate.exists() {
            return candidate;
        }
    }

    let suffix = &Uuid::new_v4().simple().to_string()[..8];
    let fallback_name = match ext {
        Some(ext) => format!("{stem}-{suffix}{ext}"),
        None => format!("{stem}-{suffix}"),
    };
    dir.join(fallback_name)
}

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn encode_hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

fn guess_mime_from_name(name: &str) -> &'static str {
    let ext = Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "gz" | "tgz" => "application/gzip",
        "7z" => "application/x-7z-compressed",
        "tar" => "application/x-tar",
        "json" => "application/json",
        "txt" | "log" | "md" | "rs" | "ts" | "tsx" | "js" | "py" | "toml" | "yaml" | "yml" => {
            "text/plain"
        }
        "mp4" => "video/mp4",
        "mov" => "video/quicktime",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "dmg" => "application/x-apple-diskimage",
        "exe" => "application/vnd.microsoft.portable-executable",
        _ => "application/octet-stream",
    }
}

struct ActiveReceiveWriter {
    file_index: u32,
    part_path: PathBuf,
    file: tokio::fs::File,
    hasher: Sha256,
    written_bytes: u64,
    total_size: u64,
    started_at: Instant,
    last_emit: Instant,
}

struct TransferStoreInner {
    records: HashMap<String, FileTransferDto>,
    order: VecDeque<String>,
    /// Local source paths for outbound / clipboard-shared transfers (`transfer_id -> paths`).
    local_sources: HashMap<String, Vec<PathBuf>>,
    /// Active cancellation tokens by `transfer_id`.
    cancellations: HashMap<String, CancellationToken>,
    /// Relay metadata for pending pullable transfers (`transfer_id -> FileRefPayload`).
    relay_pull_payloads: HashMap<String, FileRefPayload>,
}

impl TransferStoreInner {
    fn new() -> Self {
        Self {
            records: HashMap::new(),
            order: VecDeque::new(),
            local_sources: HashMap::new(),
            cancellations: HashMap::new(),
            relay_pull_payloads: HashMap::new(),
        }
    }

    fn upsert(&mut self, dto: FileTransferDto) {
        let id = dto.transfer_id.clone();
        if !self.records.contains_key(&id) {
            self.order.push_front(id.clone());
        }
        self.records.insert(id, dto);
        while self.order.len() > MAX_HISTORY_TRANSFERS {
            if let Some(evicted) = self.order.pop_back() {
                if self
                    .records
                    .get(&evicted)
                    .is_some_and(|r| !r.status.is_terminal() && r.status != TransferStatus::AvailableToPull)
                {
                    self.order.push_front(evicted);
                    break;
                }
                self.records.remove(&evicted);
                self.local_sources.remove(&evicted);
                self.cancellations.remove(&evicted);
                self.relay_pull_payloads.remove(&evicted);
            }
        }
    }

    fn list(&self) -> Vec<FileTransferDto> {
        self.order
            .iter()
            .filter_map(|id| self.records.get(id).cloned())
            .collect()
    }
}

/// Manages outbound/inbound streaming file transfers across LAN P2P and Relay transports.
pub struct FileTransferManager {
    data_dir: PathBuf,
    settings: Arc<RwLock<AppSettings>>,
    clipboard: Arc<ClipboardService>,
    sync_manager: Arc<SyncManager>,
    event_sink: Arc<RwLock<Arc<dyn DesktopEventSink>>>,
    store: Mutex<TransferStoreInner>,
    inbound_writers: tokio::sync::Mutex<HashMap<String, ActiveReceiveWriter>>,
    send_semaphore: Arc<Semaphore>,
    inbound_tx: mpsc::Sender<LanFileFrameEvent>,
    shutdown_token: CancellationToken,
}

impl FileTransferManager {
    /// Creates a new `FileTransferManager`, loads recent transfer history, and spawns the
    /// backpressured inbound LAN file-frame processor.
    pub fn new(
        data_dir: PathBuf,
        settings: Arc<RwLock<AppSettings>>,
        clipboard: Arc<ClipboardService>,
        sync_manager: Arc<SyncManager>,
        event_sink: Arc<RwLock<Arc<dyn DesktopEventSink>>>,
    ) -> Arc<Self> {
        let (inbound_tx, inbound_rx) =
            mpsc::channel::<LanFileFrameEvent>(INBOUND_FRAME_CHANNEL_CAPACITY);
        let manager = Arc::new(Self {
            data_dir,
            settings,
            clipboard,
            sync_manager: Arc::clone(&sync_manager),
            event_sink,
            store: Mutex::new(TransferStoreInner::new()),
            inbound_writers: tokio::sync::Mutex::new(HashMap::new()),
            send_semaphore: Arc::new(Semaphore::new(MAX_CONCURRENT_FILE_TRANSFERS)),
            inbound_tx: inbound_tx.clone(),
            shutdown_token: CancellationToken::new(),
        });

        manager.load_persisted_history();
        sync_manager.set_file_frame_sink(Some(inbound_tx));

        let pump_mgr = Arc::clone(&manager);
        let rt = sync_manager.runtime_handle();
        rt.spawn(async move {
            pump_mgr.run_inbound_lan_loop(inbound_rx).await;
        });

        manager
    }

    /// Returns a clone of the bounded inbound LAN file-frame sink (primarily for tests).
    pub fn inbound_frame_sender(&self) -> mpsc::Sender<LanFileFrameEvent> {
        self.inbound_tx.clone()
    }

    /// Returns all tracked transfers ordered newest-first.
    pub fn list_transfers(&self) -> Vec<FileTransferDto> {
        self.store
            .lock()
            .map(|guard| guard.list())
            .unwrap_or_default()
    }

    /// Removes completed, failed, and cancelled transfer rows from history.
    pub fn clear_finished(&self) -> Vec<FileTransferDto> {
        let remaining = {
            let Ok(mut guard) = self.store.lock() else {
                return Vec::new();
            };
            let to_remove: Vec<String> = guard
                .records
                .iter()
                .filter(|(_, dto)| dto.status.is_terminal())
                .map(|(id, _)| id.clone())
                .collect();
            for id in to_remove {
                guard.records.remove(&id);
                guard.order.retain(|item| item != &id);
                guard.cancellations.remove(&id);
                guard.relay_pull_payloads.remove(&id);
            }
            guard.list()
        };
        self.persist_history();
        remaining
    }

    /// Cancels an active send or receive transfer and notifies the remote peer if over LAN.
    pub async fn cancel_transfer(&self, transfer_id: &str) -> Result<FileTransferDto, String> {
        let (peer_id, channel, cancel_tok, dto) = {
            let mut guard = self
                .store
                .lock()
                .map_err(|_| "transfer store lock poisoned".to_string())?;
            let cancel_tok = guard.cancellations.remove(transfer_id);
            let record = guard
                .records
                .get_mut(transfer_id)
                .ok_or_else(|| format!("transfer '{transfer_id}' not found"))?;
            if record.status.is_terminal() {
                return Ok(record.clone());
            }
            record.status = TransferStatus::Cancelled;
            record.speed_bytes_per_sec = 0;
            record.updated_at_ms = now_unix_ms();
            record.error = Some("Cancelled by user.".to_string());
            for file in &mut record.files {
                if !file.status.is_terminal() {
                    file.status = TransferStatus::Cancelled;
                }
            }
            (
                record.peer_device_id.clone(),
                record.channel,
                cancel_tok,
                record.clone(),
            )
        };

        if let Some(tok) = cancel_tok {
            tok.cancel();
        }
        self.cleanup_inbound_writer(transfer_id).await;

        if channel == TransferChannel::LanP2p
            && let Some(lan) = self.sync_manager.active_lan_handle()
            && !peer_id.is_empty()
        {
            let _ = lan
                .send_file_frame(
                    &peer_id,
                    LanFrame::FileCancel {
                        transfer_id: transfer_id.to_string(),
                        reason: "cancelled by peer".to_string(),
                    },
                )
                .await;
        }

        self.emit_transfer(&dto);
        self.persist_history();
        Ok(dto)
    }

    /// Copies the locally saved files of a completed (or local) transfer to the OS clipboard
    /// only when explicitly invoked by the user.
    pub fn copy_transfer_files_to_clipboard(&self, transfer_id: &str) -> Result<usize, String> {
        let paths = self.resolve_transfer_local_paths(transfer_id);
        if paths.is_empty() {
            return Err("No local files available to copy for this transfer.".to_string());
        }
        self.clipboard
            .write_files_to_clipboard(&paths)
            .map_err(|err| format!("failed to copy files to clipboard: {err}"))?;
        Ok(paths.len())
    }

    /// Resolves existing local file paths for a transfer (received or sent).
    pub fn resolve_transfer_local_paths(&self, transfer_id: &str) -> Vec<PathBuf> {
        if let Ok(guard) = self.store.lock() {
            if let Some(record) = guard.records.get(transfer_id) {
                let saved: Vec<PathBuf> = record
                    .files
                    .iter()
                    .filter_map(|f| f.local_path.as_deref().map(PathBuf::from))
                    .filter(|p| std::fs::metadata(p).is_ok_and(|m| m.is_file()))
                    .collect();
                if !saved.is_empty() {
                    return saved;
                }
            }
            if let Some(sources) = guard.local_sources.get(transfer_id) {
                let existing: Vec<PathBuf> = sources
                    .iter()
                    .filter(|p| std::fs::metadata(p).is_ok_and(|m| m.is_file()))
                    .cloned()
                    .collect();
                if !existing.is_empty() {
                    return existing;
                }
            }
        }
        self.clipboard.resolve_local_file_ref_paths(transfer_id)
    }

    /// Initiates a quick file transfer for `raw_paths` using LAN P2P (preferred) or Relay (`<= 200 MiB`).
    pub async fn send_files(
        self: &Arc<Self>,
        raw_paths: Vec<PathBuf>,
        target_device_id: Option<String>,
        source_mode: FileTransferSourceMode,
    ) -> Result<FileTransferDto, String> {
        let settings = self.current_settings();
        if !settings.file_transfer.enabled {
            return Err("File transfer is disabled in Settings.".to_string());
        }
        if !settings.sync_enabled {
            return Err(
                "Cross-device sync is disabled. Enable LAN P2P or Relay sync in Settings first."
                    .to_string(),
            );
        }

        let (valid_files, skipped_directories) = inspect_regular_files(&raw_paths)?;
        if valid_files.is_empty() {
            return Err(if skipped_directories > 0 {
                "Folders are not supported yet; select regular files or compress the folder into a ZIP first."
                    .to_string()
            } else {
                "No readable files were selected.".to_string()
            });
        }

        let total_bytes: u64 = valid_files.iter().map(|(_, size, _, _)| *size).sum();
        let transfer_id = format!("xfer-{}", Uuid::now_v7());

        // Prefer active LAN P2P encrypted link whenever available.
        if let Some(lan) = self.sync_manager.active_lan_handle() {
            let connected = lan.connected_peer_ids();
            let peer_id = match target_device_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(explicit) if connected.iter().any(|id| id == explicit) => explicit.to_string(),
                Some(explicit) => {
                    return Err(format!("Peer '{explicit}' is not currently connected over LAN."));
                }
                None => connected.into_iter().next().ok_or_else(|| {
                    "No paired LAN peer is connected right now. Check LAN P2P / NetBird status."
                        .to_string()
                })?,
            };

            return self
                .start_lan_send(
                    lan,
                    transfer_id,
                    peer_id,
                    valid_files,
                    total_bytes,
                    skipped_directories,
                    source_mode,
                    source_mode != FileTransferSourceMode::ClipboardPull,
                )
                .await;
        }

        if settings.sync_mode == SyncMode::Relay {
            return self
                .start_relay_send(
                    transfer_id,
                    valid_files,
                    total_bytes,
                    skipped_directories,
                    source_mode,
                )
                .await;
        }

        Err("No active LAN P2P peer or Relay connection is available.".to_string())
    }

    /// Triggered when `ClipboardWatcher` captures local OS files (`ClipKind::FileRef`).
    ///
    /// - Small files (`<= clipboard_auto_pull_max_mb`): auto-offered over LAN or streamed to Relay.
    /// - Large files (`> clipboard_auto_pull_max_mb`): registers local sources and announces metadata
    ///   only (`ClipboardPull`) so the receiver pulls on demand without burning Wi-Fi automatically.
    pub fn handle_local_clipboard_file_ref(self: &Arc<Self>, item: StoredClipItem) {
        let settings = self.current_settings();
        if !settings.sync_enabled
            || !settings.file_transfer.enabled
            || !settings.file_transfer.clipboard_file_sync_enabled
        {
            return;
        }
        let Some(mut payload) = item
            .inline_text
            .as_deref()
            .and_then(FileRefPayload::from_json)
        else {
            return;
        };
        let local_paths = self
            .clipboard
            .resolve_local_file_ref_paths(&payload.transfer_id);
        if local_paths.is_empty() {
            return;
        }

        let auto_cap_bytes = u64::from(settings.file_transfer.clipboard_auto_pull_max_mb) * 1024 * 1024;
        let auto_pull = auto_cap_bytes > 0 && payload.total_bytes <= auto_cap_bytes;
        payload.source_mode = if auto_pull {
            FileTransferSourceMode::ClipboardAuto
        } else {
            FileTransferSourceMode::ClipboardPull
        };

        let mgr = Arc::clone(self);
        let rt = self.sync_manager.runtime_handle();
        rt.spawn(async move {
            if let Some(lan) = mgr.sync_manager.active_lan_handle() {
                let connected = lan.connected_peer_ids();
                if let Some(peer_id) = connected.into_iter().next() {
                    if let Ok((valid_files, skipped)) = inspect_regular_files(&local_paths)
                        && !valid_files.is_empty()
                    {
                        let _ = mgr
                            .start_lan_send(
                                lan,
                                payload.transfer_id.clone(),
                                peer_id,
                                valid_files,
                                payload.total_bytes,
                                skipped,
                                payload.source_mode,
                                auto_pull,
                            )
                            .await;
                    }
                } else {
                    // Record local sources so if peer pulls later we still know the paths.
                    if let Ok(mut guard) = mgr.store.lock() {
                        guard
                            .local_sources
                            .insert(payload.transfer_id.clone(), local_paths);
                    }
                }
                // Broadcast ClipItem metadata so remote clipboard history shows the FileRef entry.
                let mut updated = item;
                if let Ok(json) = payload.to_json() {
                    updated.inline_text = Some(json);
                }
                let _ = mgr.sync_manager.push_captured_item_async(updated).await;
                return;
            }

            if settings.sync_mode == SyncMode::Relay {
                let all_fit_relay = payload
                    .files
                    .iter()
                    .all(|entry| entry.byte_size <= MAX_RELAY_FILE_BYTES);
                if auto_pull && all_fit_relay {
                    if let Ok((valid_files, skipped)) = inspect_regular_files(&local_paths)
                        && !valid_files.is_empty()
                    {
                        let _ = mgr
                            .start_relay_send(
                                payload.transfer_id.clone(),
                                valid_files,
                                payload.total_bytes,
                                skipped,
                                FileTransferSourceMode::ClipboardAuto,
                            )
                            .await;
                    }
                } else {
                    // Metadata-only sync for oversized clipboard files in Relay mode.
                    let mut updated = item;
                    payload.source_mode = FileTransferSourceMode::ClipboardPull;
                    if let Ok(json) = payload.to_json() {
                        updated.inline_text = Some(json);
                    }
                    let _ = mgr.sync_manager.push_captured_item_async(updated).await;
                }
            }
        });
    }

    /// Invoked by `SyncManager` when a remote `ClipKind::FileRef` arrives over Relay or LAN.
    pub fn on_remote_file_ref_received(self: &Arc<Self>, item: &ClipItem) {
        let Some(payload) = item
            .inline_text
            .as_deref()
            .and_then(FileRefPayload::from_json)
        else {
            return;
        };
        let settings = self.current_settings();
        if !settings.file_transfer.enabled {
            return;
        }

        let all_relay = !payload.files.is_empty()
            && payload.files.iter().all(|f| f.relay_available && !f.sha256.is_empty());
        let channel = if all_relay {
            TransferChannel::Relay
        } else {
            TransferChannel::LanP2p
        };

        let auto_cap_bytes =
            u64::from(settings.file_transfer.clipboard_auto_pull_max_mb) * 1024 * 1024;
        let should_auto_pull_relay = all_relay
            && settings.file_transfer.auto_accept_from_paired
            && (payload.source_mode == FileTransferSourceMode::ExplicitSend
                || (payload.source_mode == FileTransferSourceMode::ClipboardAuto
                    && auto_cap_bytes > 0
                    && payload.total_bytes <= auto_cap_bytes));

        let now = now_unix_ms();
        let dto = FileTransferDto {
            transfer_id: payload.transfer_id.clone(),
            direction: TransferDirection::Receive,
            channel,
            source_mode: payload.source_mode,
            peer_device_id: item.origin_device_id.clone(),
            status: if should_auto_pull_relay {
                TransferStatus::Transferring
            } else {
                TransferStatus::AvailableToPull
            },
            files: payload
                .files
                .iter()
                .enumerate()
                .map(|(idx, f)| TransferFileItemDto {
                    file_index: idx as u32,
                    file_name: sanitize_transfer_filename(&f.file_name),
                    byte_size: f.byte_size,
                    transferred_bytes: 0,
                    sha256: f.sha256.clone(),
                    mime: f.mime.clone(),
                    local_path: None,
                    status: if should_auto_pull_relay {
                        TransferStatus::Queued
                    } else {
                        TransferStatus::AvailableToPull
                    },
                    error: None,
                })
                .collect(),
            total_bytes: payload.total_bytes,
            transferred_bytes: 0,
            speed_bytes_per_sec: 0,
            created_at_ms: now,
            updated_at_ms: now,
            error: None,
            skipped_directories: 0,
        };

        let already_tracked = {
            let Ok(mut guard) = self.store.lock() else {
                return;
            };
            if guard.records.contains_key(&payload.transfer_id) {
                true
            } else {
                if all_relay {
                    guard
                        .relay_pull_payloads
                        .insert(payload.transfer_id.clone(), payload.clone());
                }
                guard.upsert(dto.clone());
                false
            }
        };

        if already_tracked {
            return;
        }
        self.emit_transfer(&dto);

        if should_auto_pull_relay {
            let mgr = Arc::clone(self);
            let tid = payload.transfer_id.clone();
            self.sync_manager.runtime_handle().spawn(async move {
                let _ = mgr.pull_transfer(&tid).await;
            });
        }
    }

    /// Pulls an `AvailableToPull` transfer on demand (via LAN `FilePullRequest` or Relay streaming download).
    pub async fn pull_transfer(self: &Arc<Self>, transfer_id: &str) -> Result<FileTransferDto, String> {
        let (channel, peer_id, relay_payload) = {
            let guard = self
                .store
                .lock()
                .map_err(|_| "transfer store lock poisoned".to_string())?;
            let record = guard
                .records
                .get(transfer_id)
                .ok_or_else(|| format!("transfer '{transfer_id}' not found"))?;
            if record.status == TransferStatus::Completed {
                return Ok(record.clone());
            }
            (
                record.channel,
                record.peer_device_id.clone(),
                guard.relay_pull_payloads.get(transfer_id).cloned(),
            )
        };

        if channel == TransferChannel::LanP2p {
            let lan = self
                .sync_manager
                .active_lan_handle()
                .ok_or_else(|| "LAN P2P transport is not currently active.".to_string())?;
            self.begin_receiving_lan_file(&lan, &peer_id, transfer_id, 0)
                .await?;
            let updated = self
                .store
                .lock()
                .ok()
                .and_then(|g| g.records.get(transfer_id).cloned())
                .ok_or_else(|| "transfer record vanished".to_string())?;
            return Ok(updated);
        }

        let payload = relay_payload.ok_or_else(|| {
            "Relay download metadata is unavailable for this transfer.".to_string()
        })?;
        self.run_relay_download(transfer_id.to_string(), payload)
            .await
    }

    /// Cancels all active transfers cleanly during application shutdown.
    pub fn shutdown(&self) {
        self.shutdown_token.cancel();
        if let Ok(mut guard) = self.store.lock() {
            for (_, tok) in guard.cancellations.drain() {
                tok.cancel();
            }
        }
        self.persist_history();
    }

    #[allow(clippy::too_many_arguments)]
    async fn start_lan_send(
        self: &Arc<Self>,
        lan: LanHandle,
        transfer_id: String,
        peer_id: String,
        valid_files: Vec<(PathBuf, u64, String, String)>,
        total_bytes: u64,
        skipped_directories: usize,
        source_mode: FileTransferSourceMode,
        auto_accept: bool,
    ) -> Result<FileTransferDto, String> {
        let now = now_unix_ms();
        let offer_files: Vec<FileOfferEntry> = valid_files
            .iter()
            .enumerate()
            .map(|(idx, (_, size, safe_name, mime))| FileOfferEntry {
                file_index: idx as u32,
                file_name: safe_name.clone(),
                byte_size: *size,
                mime: mime.clone(),
                sha256: None,
            })
            .collect();

        let dto_files: Vec<TransferFileItemDto> = valid_files
            .iter()
            .enumerate()
            .map(|(idx, (path, size, safe_name, mime))| TransferFileItemDto {
                file_index: idx as u32,
                file_name: safe_name.clone(),
                byte_size: *size,
                transferred_bytes: 0,
                sha256: String::new(),
                mime: mime.clone(),
                local_path: Some(path.to_string_lossy().into_owned()),
                status: if auto_accept {
                    TransferStatus::Offering
                } else {
                    TransferStatus::AvailableToPull
                },
                error: None,
            })
            .collect();

        let dto = FileTransferDto {
            transfer_id: transfer_id.clone(),
            direction: TransferDirection::Send,
            channel: TransferChannel::LanP2p,
            source_mode,
            peer_device_id: peer_id.clone(),
            status: if auto_accept {
                TransferStatus::Offering
            } else {
                TransferStatus::AvailableToPull
            },
            files: dto_files,
            total_bytes,
            transferred_bytes: 0,
            speed_bytes_per_sec: 0,
            created_at_ms: now,
            updated_at_ms: now,
            error: None,
            skipped_directories,
        };

        let source_paths: Vec<PathBuf> = valid_files.into_iter().map(|(p, _, _, _)| p).collect();
        let cancel_tok = self.shutdown_token.child_token();

        {
            let mut guard = self
                .store
                .lock()
                .map_err(|_| "transfer store lock poisoned".to_string())?;
            guard
                .local_sources
                .insert(transfer_id.clone(), source_paths);
            guard
                .cancellations
                .insert(transfer_id.clone(), cancel_tok);
            guard.upsert(dto.clone());
        }

        self.emit_transfer(&dto);

        let offer = FileOfferPayload {
            transfer_id: transfer_id.clone(),
            source_mode,
            auto_accept,
            total_bytes,
            files: offer_files,
        };

        if let Err(err) = lan
            .send_file_frame(&peer_id, LanFrame::FileOffer { offer })
            .await
        {
            let failed = self.mark_transfer_failed(&transfer_id, err.to_string());
            return Err(failed
                .and_then(|d| d.error)
                .unwrap_or_else(|| err.to_string()));
        }

        Ok(dto)
    }

    async fn start_relay_send(
        self: &Arc<Self>,
        transfer_id: String,
        valid_files: Vec<(PathBuf, u64, String, String)>,
        total_bytes: u64,
        skipped_directories: usize,
        source_mode: FileTransferSourceMode,
    ) -> Result<FileTransferDto, String> {
        for (_, size, name, _) in &valid_files {
            if *size > MAX_RELAY_FILE_BYTES {
                return Err(format!(
                    "File '{}' ({:.1} MB) exceeds the 200 MB Relay limit. Switch to LAN P2P / NetBird direct sync for unlimited file sizes.",
                    name,
                    (*size as f64) / (1024.0 * 1024.0)
                ));
            }
        }

        let relay_client = self.sync_manager.build_relay_blob_client()?;
        let sync_handle = self
            .sync_manager
            .active_handle()
            .ok_or_else(|| "Relay WebSocket sync is not currently connected.".to_string())?;

        let now = now_unix_ms();
        let dto_files: Vec<TransferFileItemDto> = valid_files
            .iter()
            .enumerate()
            .map(|(idx, (path, size, safe_name, mime))| TransferFileItemDto {
                file_index: idx as u32,
                file_name: safe_name.clone(),
                byte_size: *size,
                transferred_bytes: 0,
                sha256: String::new(),
                mime: mime.clone(),
                local_path: Some(path.to_string_lossy().into_owned()),
                status: TransferStatus::Queued,
                error: None,
            })
            .collect();

        let initial_dto = FileTransferDto {
            transfer_id: transfer_id.clone(),
            direction: TransferDirection::Send,
            channel: TransferChannel::Relay,
            source_mode,
            peer_device_id: "relay".to_string(),
            status: TransferStatus::Transferring,
            files: dto_files,
            total_bytes,
            transferred_bytes: 0,
            speed_bytes_per_sec: 0,
            created_at_ms: now,
            updated_at_ms: now,
            error: None,
            skipped_directories,
        };

        let cancel_tok = self.shutdown_token.child_token();
        let source_paths: Vec<PathBuf> = valid_files.iter().map(|(p, _, _, _)| p.clone()).collect();
        {
            let mut guard = self
                .store
                .lock()
                .map_err(|_| "transfer store lock poisoned".to_string())?;
            guard
                .local_sources
                .insert(transfer_id.clone(), source_paths);
            guard
                .cancellations
                .insert(transfer_id.clone(), cancel_tok.clone());
            guard.upsert(initial_dto.clone());
        }
        self.emit_transfer(&initial_dto);

        let mgr = Arc::clone(self);
        let tid = transfer_id.clone();
        let settings = self.current_settings();
        let device_id = settings.device_id;
        let retention_days = settings.clipboard_retention_days;

        self.sync_manager.runtime_handle().spawn(async move {
            let Ok(_permit) = Arc::clone(&mgr.send_semaphore).acquire_owned().await else {
                return;
            };
            let started = Instant::now();
            let mut completed_prefix_bytes: u64 = 0;
            let mut ref_entries: Vec<FileRefEntry> = Vec::with_capacity(valid_files.len());

            for (idx, (path, _size, safe_name, mime)) in valid_files.into_iter().enumerate() {
                if cancel_tok.is_cancelled() {
                    return;
                }
                let (sha256, actual_size) = match hash_file_streaming(&path, Some(&cancel_tok)).await {
                    Ok(res) => res,
                    Err(SyncError::Shutdown) => return,
                    Err(err) => {
                        let _ = mgr.mark_transfer_failed(&tid, err.to_string());
                        return;
                    }
                };
                if actual_size > MAX_RELAY_FILE_BYTES {
                    let _ = mgr.mark_transfer_failed(
                        &tid,
                        "File grew above the 200 MB Relay cap while reading.".to_string(),
                    );
                    return;
                }

                let progress_mgr = Arc::clone(&mgr);
                let progress_tid = tid.clone();
                let last_emit = Arc::new(Mutex::new(Instant::now() - PROGRESS_EMIT_INTERVAL));
                let upload_res = relay_client
                    .upload_file_from_path(
                        &path,
                        &sha256,
                        actual_size,
                        &mime,
                        move |sent, _file_total| {
                            let should_emit = last_emit
                                .lock()
                                .map(|mut t| {
                                    if t.elapsed() >= PROGRESS_EMIT_INTERVAL {
                                        *t = Instant::now();
                                        true
                                    } else {
                                        false
                                    }
                                })
                                .unwrap_or(false);
                            if should_emit {
                                let overall = completed_prefix_bytes.saturating_add(sent);
                                let elapsed = started.elapsed().as_secs_f64().max(0.05);
                                let speed = (overall as f64 / elapsed) as u64;
                                progress_mgr.update_file_progress(
                                    &progress_tid,
                                    idx as u32,
                                    sent,
                                    overall,
                                    speed,
                                );
                            }
                        },
                        cancel_tok.clone(),
                    )
                    .await;

                match upload_res {
                    Ok(_) => {
                        completed_prefix_bytes = completed_prefix_bytes.saturating_add(actual_size);
                        mgr.mark_file_done(&tid, idx as u32, sha256.clone(), None);
                        ref_entries.push(FileRefEntry {
                            file_name: safe_name,
                            byte_size: actual_size,
                            sha256,
                            mime,
                            relay_available: true,
                        });
                    }
                    Err(SyncError::Shutdown) => return,
                    Err(err) => {
                        let _ = mgr.mark_transfer_failed(&tid, err.to_string());
                        return;
                    }
                }
            }

            let file_ref = FileRefPayload {
                version: 1,
                transfer_id: tid.clone(),
                source_mode,
                files: ref_entries,
                total_bytes: completed_prefix_bytes.max(total_bytes),
            };
            let Ok(inline_json) = file_ref.to_json() else {
                let _ = mgr.mark_transfer_failed(&tid, "File list metadata exceeds 64 KiB.".to_string());
                return;
            };
            let now_ms = now_unix_ms();
            let ttl_ms = now_ms.saturating_add(i64::from(retention_days) * 86_400_000);
            let clip_item = ClipItem {
                id: format!("xfer-clip-{tid}"),
                seq: 0,
                origin_device_id: device_id,
                origin_platform: palex_clipboard::current_platform(),
                created_at_ms: now_ms,
                kind: ClipKind::FileRef,
                mime: FILE_REF_MIME.to_string(),
                sha256: palex_clipboard::sha256_hex(inline_json.as_bytes()),
                byte_size: file_ref.total_bytes,
                inline_text: Some(inline_json),
                thumb_webp_b64: None,
                blob_sha256: None,
                ttl_expires_at_ms: ttl_ms,
                deleted: false,
            };

            if let Err(err) = sync_handle.push_item(clip_item) {
                let _ = mgr.mark_transfer_failed(&tid, format!("failed to announce file via relay: {err}"));
                return;
            }
            mgr.mark_transfer_completed(&tid, false);
        });

        Ok(initial_dto)
    }

    async fn run_relay_download(
        self: &Arc<Self>,
        transfer_id: String,
        payload: FileRefPayload,
    ) -> Result<FileTransferDto, String> {
        let relay_client = self.sync_manager.build_relay_blob_client()?;
        let settings = self.current_settings();
        let receive_dir = resolve_receive_dir(&settings.file_transfer);
        tokio::fs::create_dir_all(&receive_dir)
            .await
            .map_err(|err| format!("failed to create receive directory: {err}"))?;

        let cancel_tok = self.shutdown_token.child_token();
        let dto = {
            let mut guard = self
                .store
                .lock()
                .map_err(|_| "transfer store lock poisoned".to_string())?;
            guard
                .cancellations
                .insert(transfer_id.clone(), cancel_tok.clone());
            let record = guard
                .records
                .get_mut(&transfer_id)
                .ok_or_else(|| format!("transfer '{transfer_id}' not found"))?;
            record.status = TransferStatus::Transferring;
            record.error = None;
            record.updated_at_ms = now_unix_ms();
            record.clone()
        };
        self.emit_transfer(&dto);

        let started = Instant::now();
        let mut completed_prefix: u64 = 0;
        let mut saved_paths: Vec<PathBuf> = Vec::new();

        for (idx, file_entry) in payload.files.iter().enumerate() {
            if cancel_tok.is_cancelled() {
                return Err("Transfer cancelled.".to_string());
            }
            let safe_name = sanitize_transfer_filename(&file_entry.file_name);
            let part_path = receive_dir.join(format!(
                ".palex-xfer-{}-{idx}.part",
                sanitize_transfer_filename(&transfer_id)
            ));
            let last_emit = Mutex::new(Instant::now() - PROGRESS_EMIT_INTERVAL);
            let dl_res = relay_client
                .download_file_to_path(
                    &file_entry.sha256,
                    &part_path,
                    Some(file_entry.byte_size),
                    |done, _total| {
                        let should_emit = last_emit
                            .lock()
                            .map(|mut t| {
                                if t.elapsed() >= PROGRESS_EMIT_INTERVAL {
                                    *t = Instant::now();
                                    true
                                } else {
                                    false
                                }
                            })
                            .unwrap_or(false);
                        if should_emit {
                            let overall = completed_prefix.saturating_add(done);
                            let elapsed = started.elapsed().as_secs_f64().max(0.05);
                            let speed = (overall as f64 / elapsed) as u64;
                            self.update_file_progress(&transfer_id, idx as u32, done, overall, speed);
                        }
                    },
                    cancel_tok.clone(),
                )
                .await;

            match dl_res {
                Ok(written) => {
                    let final_path = next_unique_file_path(&receive_dir, &safe_name);
                    if let Err(err) = finalize_part_file(&part_path, &final_path).await {
                        let _ = tokio::fs::remove_file(&part_path).await;
                        let _ = self.mark_transfer_failed(&transfer_id, err.clone());
                        return Err(err);
                    }
                    completed_prefix = completed_prefix.saturating_add(written);
                    saved_paths.push(final_path.clone());
                    self.mark_file_done(
                        &transfer_id,
                        idx as u32,
                        file_entry.sha256.clone(),
                        Some(final_path.to_string_lossy().into_owned()),
                    );
                }
                Err(SyncError::Shutdown) => {
                    return Err("Transfer cancelled.".to_string());
                }
                Err(err) => {
                    let msg = err.to_string();
                    let _ = self.mark_transfer_failed(&transfer_id, msg.clone());
                    return Err(msg);
                }
            }
        }

        let _ = self
            .clipboard
            .record_local_file_ref_paths(&transfer_id, &saved_paths);
        if settings.file_transfer.modify_clipboard_on_receive {
            let _ = self.clipboard.write_files_to_clipboard(&saved_paths);
        }
        let completed = self.mark_transfer_completed(&transfer_id, true);
        Ok(completed.unwrap_or(dto))
    }

    async fn run_inbound_lan_loop(
        self: Arc<Self>,
        mut rx: mpsc::Receiver<LanFileFrameEvent>,
    ) {
        loop {
            let event = tokio::select! {
                biased;
                _ = self.shutdown_token.cancelled() => break,
                next = rx.recv() => match next {
                    Some(ev) => ev,
                    None => break,
                },
            };
            self.handle_inbound_lan_frame(event).await;
        }
    }

    async fn handle_inbound_lan_frame(self: &Arc<Self>, event: LanFileFrameEvent) {
        let peer_id = event.peer_id;
        match event.frame {
            LanFrame::FileOffer { offer } => {
                self.on_lan_file_offer(peer_id, offer).await;
            }
            LanFrame::FileAccept {
                transfer_id,
                file_index,
                offset,
            } => {
                self.on_lan_file_accept(peer_id, transfer_id, file_index, offset)
                    .await;
            }
            LanFrame::FilePullRequest {
                transfer_id,
                file_index,
            } => {
                self.on_lan_file_accept(peer_id, transfer_id, file_index, 0)
                    .await;
            }
            LanFrame::FileChunk {
                transfer_id,
                file_index,
                offset,
                total_size,
                is_last,
                data,
            } => {
                self.on_lan_file_chunk(
                    &peer_id,
                    &transfer_id,
                    file_index,
                    offset,
                    total_size,
                    is_last,
                    data,
                )
                .await;
            }
            LanFrame::FileComplete {
                transfer_id,
                file_index,
                sha256,
            } => {
                self.on_lan_file_complete(&peer_id, &transfer_id, file_index, &sha256)
                    .await;
            }
            LanFrame::FileReject {
                transfer_id,
                reason,
            } => {
                let _ = self.mark_transfer_failed(&transfer_id, reason);
            }
            LanFrame::FileCancel {
                transfer_id,
                reason,
            } => {
                let cancelled_dto = {
                    self.store.lock().ok().and_then(|mut guard| {
                        if let Some(tok) = guard.cancellations.remove(&transfer_id) {
                            tok.cancel();
                        }
                        let rec = guard.records.get_mut(&transfer_id)?;
                        rec.status = TransferStatus::Cancelled;
                        rec.speed_bytes_per_sec = 0;
                        rec.updated_at_ms = now_unix_ms();
                        rec.error = Some(reason);
                        for f in &mut rec.files {
                            if !f.status.is_terminal() {
                                f.status = TransferStatus::Cancelled;
                            }
                        }
                        Some(rec.clone())
                    })
                };
                self.cleanup_inbound_writer(&transfer_id).await;
                if let Some(cloned) = cancelled_dto {
                    self.emit_transfer(&cloned);
                    self.persist_history();
                }
            }
            _ => {}
        }
    }

    async fn on_lan_file_offer(self: &Arc<Self>, peer_id: String, offer: FileOfferPayload) {
        let settings = self.current_settings();
        if !settings.file_transfer.enabled {
            if let Some(lan) = self.sync_manager.active_lan_handle() {
                let _ = lan
                    .send_file_frame(
                        &peer_id,
                        LanFrame::FileReject {
                            transfer_id: offer.transfer_id,
                            reason: "File transfer is disabled on the receiving device.".to_string(),
                        },
                    )
                    .await;
            }
            return;
        }

        let auto_cap_bytes =
            u64::from(settings.file_transfer.clipboard_auto_pull_max_mb) * 1024 * 1024;
        let auto_start = offer.auto_accept
            && settings.file_transfer.auto_accept_from_paired
            && (offer.source_mode == FileTransferSourceMode::ExplicitSend
                || (offer.source_mode == FileTransferSourceMode::ClipboardAuto
                    && auto_cap_bytes > 0
                    && offer.total_bytes <= auto_cap_bytes));

        let already_active_or_done = self
            .store
            .lock()
            .ok()
            .and_then(|g| g.records.get(&offer.transfer_id).map(|r| r.status))
            .is_some_and(|st| matches!(st, TransferStatus::Transferring | TransferStatus::Completed));
        if already_active_or_done {
            return;
        }

        let now = now_unix_ms();
        let dto = FileTransferDto {
            transfer_id: offer.transfer_id.clone(),
            direction: TransferDirection::Receive,
            channel: TransferChannel::LanP2p,
            source_mode: offer.source_mode,
            peer_device_id: peer_id.clone(),
            status: if auto_start {
                TransferStatus::Transferring
            } else {
                TransferStatus::AvailableToPull
            },
            files: offer
                .files
                .iter()
                .map(|entry| TransferFileItemDto {
                    file_index: entry.file_index,
                    file_name: sanitize_transfer_filename(&entry.file_name),
                    byte_size: entry.byte_size,
                    transferred_bytes: 0,
                    sha256: entry.sha256.clone().unwrap_or_default(),
                    mime: entry.mime.clone(),
                    local_path: None,
                    status: if auto_start {
                        TransferStatus::Queued
                    } else {
                        TransferStatus::AvailableToPull
                    },
                    error: None,
                })
                .collect(),
            total_bytes: offer.total_bytes,
            transferred_bytes: 0,
            speed_bytes_per_sec: 0,
            created_at_ms: now,
            updated_at_ms: now,
            error: None,
            skipped_directories: 0,
        };

        {
            if let Ok(mut guard) = self.store.lock() {
                guard.upsert(dto.clone());
            }
        }
        self.emit_transfer(&dto);

        if auto_start
            && let Some(lan) = self.sync_manager.active_lan_handle()
            && let Err(err) = self
                .begin_receiving_lan_file(&lan, &peer_id, &offer.transfer_id, 0)
                .await
        {
            let _ = self.mark_transfer_failed(&offer.transfer_id, err);
        }
    }

    async fn begin_receiving_lan_file(
        &self,
        lan: &LanHandle,
        peer_id: &str,
        transfer_id: &str,
        file_index: u32,
    ) -> Result<(), String> {
        let settings = self.current_settings();
        let receive_dir = resolve_receive_dir(&settings.file_transfer);
        tokio::fs::create_dir_all(&receive_dir)
            .await
            .map_err(|err| format!("failed to create receive directory: {err}"))?;

        let total_size = {
            let mut guard = self
                .store
                .lock()
                .map_err(|_| "transfer store lock poisoned".to_string())?;
            let record = guard
                .records
                .get_mut(transfer_id)
                .ok_or_else(|| format!("transfer '{transfer_id}' not found"))?;
            let file_item = record
                .files
                .iter_mut()
                .find(|f| f.file_index == file_index)
                .ok_or_else(|| format!("file index {file_index} missing"))?;
            record.status = TransferStatus::Transferring;
            record.updated_at_ms = now_unix_ms();
            file_item.status = TransferStatus::Transferring;
            file_item.byte_size
        };

        let part_path = receive_dir.join(format!(
            ".palex-xfer-{}-{file_index}.part",
            sanitize_transfer_filename(transfer_id)
        ));
        let file = tokio::fs::File::create(&part_path)
            .await
            .map_err(|err| format!("failed to create receive temp file: {err}"))?;

        {
            let mut writers = self.inbound_writers.lock().await;
            writers.insert(
                transfer_id.to_string(),
                ActiveReceiveWriter {
                    file_index,
                    part_path,
                    file,
                    hasher: Sha256::new(),
                    written_bytes: 0,
                    total_size,
                    started_at: Instant::now(),
                    last_emit: Instant::now() - PROGRESS_EMIT_INTERVAL,
                },
            );
        }

        lan.send_file_frame(
            peer_id,
            LanFrame::FileAccept {
                transfer_id: transfer_id.to_string(),
                file_index,
                offset: 0,
            },
        )
        .await
        .map_err(|err| err.to_string())
    }

    async fn on_lan_file_accept(
        self: &Arc<Self>,
        peer_id: String,
        transfer_id: String,
        file_index: u32,
        offset: u64,
    ) {
        let lookup = {
            let Ok(mut guard) = self.store.lock() else {
                return;
            };
            let resolved_path = guard
                .local_sources
                .get(&transfer_id)
                .and_then(|paths| paths.get(file_index as usize))
                .cloned()
                .or_else(|| {
                    let from_clip = self.clipboard.resolve_local_file_ref_paths(&transfer_id);
                    if !from_clip.is_empty() {
                        let chosen = from_clip.get(file_index as usize).cloned();
                        guard
                            .local_sources
                            .insert(transfer_id.clone(), from_clip);
                        chosen
                    } else {
                        None
                    }
                });
            resolved_path.map(|path| {
                let tok = guard
                    .cancellations
                    .entry(transfer_id.clone())
                    .or_insert_with(|| self.shutdown_token.child_token())
                    .clone();
                let prefix = guard
                    .records
                    .get_mut(&transfer_id)
                    .map(|rec| {
                        rec.status = TransferStatus::Transferring;
                        rec.updated_at_ms = now_unix_ms();
                        if let Some(f) = rec.files.iter_mut().find(|f| f.file_index == file_index) {
                            f.status = TransferStatus::Transferring;
                        }
                        rec.files
                            .iter()
                            .filter(|f| f.status == TransferStatus::Completed)
                            .map(|f| f.byte_size)
                            .sum::<u64>()
                    })
                    .unwrap_or(0);
                (path, tok, prefix)
            })
        };
        let Some((src_path, cancel_tok, already_sent_bytes)) = lookup else {
            if let Some(lan) = self.sync_manager.active_lan_handle() {
                let _ = lan
                    .send_file_frame(
                        &peer_id,
                        LanFrame::FileCancel {
                            transfer_id: transfer_id.clone(),
                            reason: "Source file is no longer available on sender.".to_string(),
                        },
                    )
                    .await;
            }
            return;
        };

        let Some(lan) = self.sync_manager.active_lan_handle() else {
            let _ = self.mark_transfer_failed(&transfer_id, "LAN peer disconnected.".to_string());
            return;
        };

        let mgr = Arc::clone(self);
        self.sync_manager.runtime_handle().spawn(async move {
            let Ok(_permit) = Arc::clone(&mgr.send_semaphore).acquire_owned().await else {
                return;
            };
            if let Err(err) = mgr
                .stream_lan_file_to_peer(
                    &lan,
                    &peer_id,
                    &transfer_id,
                    file_index,
                    &src_path,
                    offset,
                    already_sent_bytes,
                    cancel_tok,
                )
                .await
                && !matches!(err, SyncError::Shutdown)
            {
                let _ = mgr.mark_transfer_failed(&transfer_id, err.to_string());
                let _ = lan
                    .send_file_frame(
                        &peer_id,
                        LanFrame::FileCancel {
                            transfer_id: transfer_id.clone(),
                            reason: err.to_string(),
                        },
                    )
                    .await;
            }
        });
    }

    #[allow(clippy::too_many_arguments)]
    async fn stream_lan_file_to_peer(
        &self,
        lan: &LanHandle,
        peer_id: &str,
        transfer_id: &str,
        file_index: u32,
        path: &Path,
        start_offset: u64,
        completed_prefix_bytes: u64,
        cancel_tok: CancellationToken,
    ) -> Result<(), SyncError> {
        let mut file = tokio::fs::File::open(path)
            .await
            .map_err(|err| SyncError::Io(format!("failed to open source file: {err}")))?;
        let total_size = file
            .metadata()
            .await
            .map_err(|err| SyncError::Io(format!("failed to stat source file: {err}")))?
            .len();

        let mut hasher = Sha256::new();

        if start_offset > 0 {
            let mut resume_buf = vec![0u8; BLOB_CHUNK_SIZE];
            let mut hashed = 0u64;
            while hashed < start_offset {
                let to_read = ((start_offset - hashed) as usize).min(resume_buf.len());
                let n = file
                    .read(&mut resume_buf[..to_read])
                    .await
                    .map_err(|err| SyncError::Io(format!("failed hashing resume prefix: {err}")))?;
                if n == 0 {
                    break;
                }
                hasher.update(&resume_buf[..n]);
                hashed += n as u64;
            }
            file.seek(std::io::SeekFrom::Start(start_offset))
                .await
                .map_err(|err| SyncError::Io(format!("failed seeking source file: {err}")))?;
        }

        let started = Instant::now();
        let mut last_emit = Instant::now() - PROGRESS_EMIT_INTERVAL;
        let mut offset = start_offset;

        if total_size == 0 {
            lan.send_file_frame(
                peer_id,
                LanFrame::FileChunk {
                    transfer_id: transfer_id.to_string(),
                    file_index,
                    offset: 0,
                    total_size: 0,
                    is_last: true,
                    data: Vec::new(),
                },
            )
            .await?;
        } else {
            while offset < total_size {
                if cancel_tok.is_cancelled() {
                    return Err(SyncError::Shutdown);
                }
                let to_read = ((total_size - offset) as usize).min(BLOB_CHUNK_SIZE);
                let mut chunk_data = vec![0u8; to_read];
                let n = file
                    .read(&mut chunk_data)
                    .await
                    .map_err(|err| SyncError::Io(format!("failed reading source chunk: {err}")))?;
                if n == 0 {
                    break;
                }
                chunk_data.truncate(n);
                hasher.update(&chunk_data);
                let next_offset = offset.saturating_add(n as u64);
                let is_last = next_offset >= total_size;

                lan.send_file_frame(
                    peer_id,
                    LanFrame::FileChunk {
                        transfer_id: transfer_id.to_string(),
                        file_index,
                        offset,
                        total_size,
                        is_last,
                        data: chunk_data,
                    },
                )
                .await?;

                offset = next_offset;
                if last_emit.elapsed() >= PROGRESS_EMIT_INTERVAL || is_last {
                    last_emit = Instant::now();
                    let overall = completed_prefix_bytes.saturating_add(offset);
                    let elapsed = started.elapsed().as_secs_f64().max(0.05);
                    let speed = ((offset.saturating_sub(start_offset)) as f64 / elapsed) as u64;
                    self.update_file_progress(transfer_id, file_index, offset, overall, speed);
                }
            }
        }

        let digest = encode_hex_lower(&hasher.finalize());
        lan.send_file_frame(
            peer_id,
            LanFrame::FileComplete {
                transfer_id: transfer_id.to_string(),
                file_index,
                sha256: digest.clone(),
            },
        )
        .await?;

        self.mark_file_done(transfer_id, file_index, digest, None);
        let all_done = self
            .store
            .lock()
            .ok()
            .and_then(|g| g.records.get(transfer_id).map(|r| r.files.iter().all(|f| f.status == TransferStatus::Completed)))
            .unwrap_or(false);
        if all_done {
            self.mark_transfer_completed(transfer_id, false);
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn on_lan_file_chunk(
        &self,
        peer_id: &str,
        transfer_id: &str,
        file_index: u32,
        offset: u64,
        total_size: u64,
        is_last: bool,
        data: Vec<u8>,
    ) {
        let mut progress_update: Option<(u64, u64)> = None;
        let mut failure_reason: Option<String> = None;

        {
            let mut writers = self.inbound_writers.lock().await;
            let Some(writer) = writers.get_mut(transfer_id) else {
                return;
            };
            if writer.file_index != file_index || writer.written_bytes != offset {
                failure_reason = Some(format!(
                    "Out-of-order chunk for file #{file_index} (expected offset {}, got {offset}).",
                    writer.written_bytes
                ));
            } else if offset.saturating_add(data.len() as u64) > writer.total_size.max(total_size) {
                failure_reason = Some("Incoming file chunk exceeded declared total size.".to_string());
            } else if !data.is_empty() {
                if let Err(err) = writer.file.write_all(&data).await {
                    failure_reason = Some(format!("Failed writing received file chunk: {err}"));
                } else {
                    writer.hasher.update(&data);
                    writer.written_bytes = writer.written_bytes.saturating_add(data.len() as u64);
                    if writer.last_emit.elapsed() >= PROGRESS_EMIT_INTERVAL || is_last {
                        writer.last_emit = Instant::now();
                        let elapsed = writer.started_at.elapsed().as_secs_f64().max(0.05);
                        let speed = (writer.written_bytes as f64 / elapsed) as u64;
                        progress_update = Some((writer.written_bytes, speed));
                    }
                }
            }
        }

        if let Some(reason) = failure_reason {
            self.cleanup_inbound_writer(transfer_id).await;
            let _ = self.mark_transfer_failed(transfer_id, reason.clone());
            if let Some(lan) = self.sync_manager.active_lan_handle() {
                let _ = lan
                    .send_file_frame(
                        peer_id,
                        LanFrame::FileCancel {
                            transfer_id: transfer_id.to_string(),
                            reason,
                        },
                    )
                    .await;
            }
            return;
        }

        if let Some((file_written, speed)) = progress_update {
            let prefix = self
                .store
                .lock()
                .ok()
                .and_then(|g| {
                    g.records.get(transfer_id).map(|r| {
                        r.files
                            .iter()
                            .filter(|f| f.status == TransferStatus::Completed)
                            .map(|f| f.byte_size)
                            .sum::<u64>()
                    })
                })
                .unwrap_or(0);
            self.update_file_progress(
                transfer_id,
                file_index,
                file_written,
                prefix.saturating_add(file_written),
                speed,
            );
        }
    }

    async fn on_lan_file_complete(
        &self,
        peer_id: &str,
        transfer_id: &str,
        file_index: u32,
        expected_sha256: &str,
    ) {
        let removed_writer = {
            let mut writers = self.inbound_writers.lock().await;
            writers.remove(transfer_id)
        };
        let Some(mut writer) = removed_writer else {
            return;
        };
        if writer.file_index != file_index {
            let _ = tokio::fs::remove_file(&writer.part_path).await;
            let _ = self.mark_transfer_failed(
                transfer_id,
                "Mismatched file index on FileComplete.".to_string(),
            );
            return;
        }

        if let Err(err) = writer.file.flush().await {
            drop(writer.file);
            let _ = tokio::fs::remove_file(&writer.part_path).await;
            let _ = self.mark_transfer_failed(transfer_id, format!("failed to flush file: {err}"));
            return;
        }
        drop(writer.file);

        let actual_sha = encode_hex_lower(&writer.hasher.finalize());
        if actual_sha != expected_sha256 {
            let _ = tokio::fs::remove_file(&writer.part_path).await;
            let _ = self.mark_transfer_failed(
                transfer_id,
                format!(
                    "SHA-256 verification failed (expected {}, got {}).",
                    &expected_sha256[..8.min(expected_sha256.len())],
                    &actual_sha[..8.min(actual_sha.len())]
                ),
            );
            return;
        }

        let settings = self.current_settings();
        let receive_dir = resolve_receive_dir(&settings.file_transfer);
        let safe_name = self
            .store
            .lock()
            .ok()
            .and_then(|g| {
                g.records.get(transfer_id).and_then(|r| {
                    r.files
                        .iter()
                        .find(|f| f.file_index == file_index)
                        .map(|f| f.file_name.clone())
                })
            })
            .unwrap_or_else(|| "file".to_string());

        let final_path = next_unique_file_path(&receive_dir, &safe_name);
        if let Err(err) = finalize_part_file(&writer.part_path, &final_path).await {
            let _ = tokio::fs::remove_file(&writer.part_path).await;
            let _ = self.mark_transfer_failed(transfer_id, err);
            return;
        }

        self.mark_file_done(
            transfer_id,
            file_index,
            actual_sha,
            Some(final_path.to_string_lossy().into_owned()),
        );

        let next_file_index = self.store.lock().ok().and_then(|g| {
            g.records.get(transfer_id).and_then(|r| {
                r.files
                    .iter()
                    .find(|f| f.status != TransferStatus::Completed)
                    .map(|f| f.file_index)
            })
        });

        if let Some(next_idx) = next_file_index {
            if let Some(lan) = self.sync_manager.active_lan_handle()
                && let Err(err) = self
                    .begin_receiving_lan_file(&lan, peer_id, transfer_id, next_idx)
                    .await
            {
                let _ = self.mark_transfer_failed(transfer_id, err);
            }
        } else {
            let saved_paths = self.resolve_transfer_local_paths(transfer_id);
            if !saved_paths.is_empty() {
                let _ = self
                    .clipboard
                    .record_local_file_ref_paths(transfer_id, &saved_paths);
                if settings.file_transfer.modify_clipboard_on_receive {
                    let _ = self.clipboard.write_files_to_clipboard(&saved_paths);
                }
            }
            self.mark_transfer_completed(transfer_id, true);
        }
    }

    async fn cleanup_inbound_writer(&self, transfer_id: &str) {
        let removed = {
            let mut writers = self.inbound_writers.lock().await;
            writers.remove(transfer_id)
        };
        if let Some(writer) = removed {
            drop(writer.file);
            let _ = tokio::fs::remove_file(&writer.part_path).await;
        }
    }

    fn update_file_progress(
        &self,
        transfer_id: &str,
        file_index: u32,
        file_bytes: u64,
        overall_bytes: u64,
        speed: u64,
    ) {
        let updated = {
            let Ok(mut guard) = self.store.lock() else {
                return;
            };
            let Some(rec) = guard.records.get_mut(transfer_id) else {
                return;
            };
            if rec.status.is_terminal() {
                return;
            }
            rec.status = TransferStatus::Transferring;
            rec.transferred_bytes = overall_bytes.min(rec.total_bytes);
            rec.speed_bytes_per_sec = speed;
            rec.updated_at_ms = now_unix_ms();
            if let Some(f) = rec.files.iter_mut().find(|f| f.file_index == file_index) {
                f.status = TransferStatus::Transferring;
                f.transferred_bytes = file_bytes.min(f.byte_size);
            }
            rec.clone()
        };
        self.emit_transfer(&updated);
    }

    fn mark_file_done(
        &self,
        transfer_id: &str,
        file_index: u32,
        sha256: String,
        local_path: Option<String>,
    ) {
        let updated = {
            let Ok(mut guard) = self.store.lock() else {
                return;
            };
            let Some(rec) = guard.records.get_mut(transfer_id) else {
                return;
            };
            if let Some(f) = rec.files.iter_mut().find(|f| f.file_index == file_index) {
                f.status = TransferStatus::Completed;
                f.transferred_bytes = f.byte_size;
                f.sha256 = sha256;
                if let Some(path) = local_path {
                    f.local_path = Some(path);
                }
            }
            rec.transferred_bytes = rec.files.iter().map(|f| f.transferred_bytes).sum();
            rec.updated_at_ms = now_unix_ms();
            rec.clone()
        };
        self.emit_transfer(&updated);
    }

    fn mark_transfer_completed(
        &self,
        transfer_id: &str,
        emit_clipboard_refresh: bool,
    ) -> Option<FileTransferDto> {
        let dto = {
            let mut guard = self.store.lock().ok()?;
            guard.cancellations.remove(transfer_id);
            let rec = guard.records.get_mut(transfer_id)?;
            rec.status = TransferStatus::Completed;
            rec.transferred_bytes = rec.total_bytes;
            rec.speed_bytes_per_sec = 0;
            rec.updated_at_ms = now_unix_ms();
            rec.error = None;
            rec.clone()
        };
        self.emit_transfer(&dto);
        if emit_clipboard_refresh
            && let Ok(sink) = self.event_sink.read()
        {
            sink.emit_clipboard_updated();
        }
        self.persist_history();
        Some(dto)
    }

    fn mark_transfer_failed(&self, transfer_id: &str, reason: String) -> Option<FileTransferDto> {
        let dto = {
            let mut guard = self.store.lock().ok()?;
            guard.cancellations.remove(transfer_id);
            let rec = guard.records.get_mut(transfer_id)?;
            if rec.status == TransferStatus::Cancelled {
                return Some(rec.clone());
            }
            rec.status = TransferStatus::Failed;
            rec.speed_bytes_per_sec = 0;
            rec.updated_at_ms = now_unix_ms();
            rec.error = Some(reason.clone());
            for f in &mut rec.files {
                if !f.status.is_terminal() {
                    f.status = TransferStatus::Failed;
                    f.error = Some(reason.clone());
                }
            }
            rec.clone()
        };
        self.emit_transfer(&dto);
        self.persist_history();
        Some(dto)
    }

    fn emit_transfer(&self, dto: &FileTransferDto) {
        if let Ok(sink) = self.event_sink.read() {
            sink.emit_transfer_updated(dto);
        }
    }

    fn current_settings(&self) -> AppSettings {
        self.settings
            .read()
            .map(|s| s.clone())
            .unwrap_or_default()
    }

    fn history_path(&self) -> PathBuf {
        self.data_dir.join("transfers.json")
    }

    fn load_persisted_history(&self) {
        let path = self.history_path();
        let Ok(raw) = std::fs::read_to_string(&path) else {
            return;
        };
        let Ok(items) = serde_json::from_str::<Vec<FileTransferDto>>(&raw) else {
            return;
        };
        let Ok(mut guard) = self.store.lock() else {
            return;
        };
        for mut dto in items.into_iter().rev().take(MAX_HISTORY_TRANSFERS) {
            if matches!(
                dto.status,
                TransferStatus::Queued | TransferStatus::Offering | TransferStatus::Transferring
            ) {
                dto.status = TransferStatus::Cancelled;
                dto.speed_bytes_per_sec = 0;
            }
            guard.upsert(dto);
        }
    }

    fn persist_history(&self) {
        let snapshot = self.list_transfers();
        let Ok(bytes) = serde_json::to_vec_pretty(&snapshot) else {
            return;
        };
        let path = self.history_path();
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let tmp = path.with_extension(format!("json.tmp-{}", std::process::id()));
        if std::fs::write(&tmp, bytes).is_ok() && std::fs::rename(&tmp, &path).is_err() {
            let _ = std::fs::copy(&tmp, &path);
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

type InspectedLocalFile = (PathBuf, u64, String, String);

fn inspect_regular_files(
    raw_paths: &[PathBuf],
) -> Result<(Vec<InspectedLocalFile>, usize), String> {
    let mut valid = Vec::new();
    let mut skipped_dirs = 0usize;
    let mut seen = std::collections::HashSet::new();

    for path in raw_paths {
        let key = path.to_string_lossy().to_string();
        if key.trim().is_empty() || !seen.insert(key) {
            continue;
        }
        let Ok(meta) = std::fs::metadata(path) else {
            continue;
        };
        if meta.is_dir() {
            skipped_dirs += 1;
            continue;
        }
        if !meta.is_file() {
            continue;
        }
        let raw_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("file");
        let safe_name = sanitize_transfer_filename(raw_name);
        let mime = guess_mime_from_name(&safe_name).to_string();
        valid.push((path.clone(), meta.len(), safe_name, mime));
        if valid.len() >= MAX_FILE_TRANSFER_ITEMS {
            break;
        }
    }
    Ok((valid, skipped_dirs))
}

async fn finalize_part_file(part_path: &Path, final_path: &Path) -> Result<(), String> {
    if tokio::fs::rename(part_path, final_path).await.is_ok() {
        return Ok(());
    }
    tokio::fs::copy(part_path, final_path)
        .await
        .map_err(|err| format!("failed to move received file into place: {err}"))?;
    let _ = tokio::fs::remove_file(part_path).await;
    Ok(())
}

/// Opens a native OS multi-file picker dialog without introducing heavy third-party GUI crates.
pub fn pick_local_files_dialog() -> Result<Vec<String>, String> {
    #[cfg(target_os = "windows")]
    {
        pick_files_windows()
    }
    #[cfg(target_os = "macos")]
    {
        pick_files_macos()
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        Err("Native file picker is not supported on this platform; drag and drop files onto Palex instead.".to_string())
    }
}

#[cfg(target_os = "windows")]
fn pick_files_windows() -> Result<Vec<String>, String> {
    use std::ptr;

    use windows_sys::Win32::UI::Controls::Dialogs::{
        GetOpenFileNameW, OFN_ALLOWMULTISELECT, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR,
        OPENFILENAMEW,
    };

    const FILE_BUF_UNITS: usize = 32_768;
    let mut file_buf = vec![0u16; FILE_BUF_UNITS];
    let filter: Vec<u16> = "All Files (*.*)\0*.*\0\0".encode_utf16().collect();
    let title: Vec<u16> = "Select files to send via Palex\0".encode_utf16().collect();

    let mut ofn: OPENFILENAMEW = unsafe { std::mem::zeroed() };
    ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
    ofn.hwndOwner = ptr::null_mut();
    ofn.lpstrFilter = filter.as_ptr();
    ofn.nFilterIndex = 1;
    ofn.lpstrFile = file_buf.as_mut_ptr();
    ofn.nMaxFile = FILE_BUF_UNITS as u32;
    ofn.lpstrTitle = title.as_ptr();
    ofn.Flags = OFN_ALLOWMULTISELECT | OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_NOCHANGEDIR;

    // SAFETY: `ofn` points to live NUL-terminated UTF-16 buffers for the duration of the call.
    let ok = unsafe { GetOpenFileNameW(&mut ofn) };
    if ok == 0 {
        return Ok(Vec::new());
    }

    Ok(parse_win32_multiselect_buffer(&file_buf))
}

#[cfg(any(target_os = "windows", test))]
fn parse_win32_multiselect_buffer(buf: &[u16]) -> Vec<String> {
    let mut parts = Vec::new();
    let mut start = 0usize;
    while start < buf.len() {
        let Some(rel_nul) = buf[start..].iter().position(|&u| u == 0) else {
            break;
        };
        if rel_nul == 0 {
            break;
        }
        parts.push(String::from_utf16_lossy(&buf[start..start + rel_nul]));
        start += rel_nul + 1;
    }

    match parts.as_slice() {
        [] => Vec::new(),
        [single] => vec![single.clone()],
        [dir, rest @ ..] => {
            let base = Path::new(dir);
            rest.iter()
                .map(|name| base.join(name).to_string_lossy().into_owned())
                .collect()
        }
    }
}

#[cfg(target_os = "macos")]
fn pick_files_macos() -> Result<Vec<String>, String> {
    use std::process::{Command, Stdio};

    let script = concat!(
        "set chosen to choose file with prompt \"Select files to send via Palex\" with multiple selections allowed\n",
        "set out to \"\"\n",
        "repeat with f in chosen\n",
        "  set out to out & POSIX path of f & linefeed\n",
        "end repeat\n",
        "return out"
    );
    let output = Command::new("/usr/bin/osascript")
        .args(["-e", script])
        .stdin(Stdio::null())
        .output()
        .map_err(|err| format!("failed to launch macOS file picker: {err}"))?;
    if !output.status.success() {
        // User clicked Cancel (-128) -> return empty selection cleanly.
        return Ok(Vec::new());
    }
    let text = String::from_utf8_lossy(&output.stdout);
    Ok(text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_unique_file_path_appends_incrementing_suffix_without_overwriting() {
        let dir = tempfile::tempdir().expect("tempdir");
        let p0 = next_unique_file_path(dir.path(), "report.pdf");
        assert_eq!(p0, dir.path().join("report.pdf"));
        std::fs::write(&p0, b"first").expect("write first");

        let p1 = next_unique_file_path(dir.path(), "report.pdf");
        assert_eq!(p1, dir.path().join("report (1).pdf"));
        std::fs::write(&p1, b"second").expect("write second");

        let p2 = next_unique_file_path(dir.path(), "../../report.pdf");
        assert_eq!(p2, dir.path().join("report (2).pdf"));
    }

    #[test]
    fn parse_win32_multiselect_buffer_handles_single_and_multiple_files() {
        let single: Vec<u16> = "C:\\Temp\\solo.txt\0\0".encode_utf16().collect();
        assert_eq!(
            parse_win32_multiselect_buffer(&single),
            vec!["C:\\Temp\\solo.txt".to_string()]
        );

        let multi: Vec<u16> = "C:\\Temp\0a.txt\0b.zip\0\0".encode_utf16().collect();
        let parsed = parse_win32_multiselect_buffer(&multi);
        assert_eq!(parsed.len(), 2);
        assert!(parsed[0].ends_with("a.txt"));
        assert!(parsed[1].ends_with("b.zip"));
    }
}
