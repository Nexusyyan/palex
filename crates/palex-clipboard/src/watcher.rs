//! Clipboard service facade and low-power background watcher with EchoGuard integration.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use palex_protocol::{
    ClipItem, ClipKind, DevicePlatform, EchoGuard, FileRefEntry, FileRefPayload,
    FileTransferSourceMode, MAX_FILE_TRANSFER_ITEMS, MAX_INLINE_TEXT_BYTES,
    sanitize_transfer_filename,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::blob_store::{BlobStore, GcReport, compute_image_pixel_digest, sha256_hex};
use crate::error::{ClipboardError, ClipboardResult};
use crate::os_clipboard::{
    ClipboardBackend, ClipboardPayload, ClipboardWriteOrigin, current_platform, default_backend,
};
use crate::privacy::{PrivacyPolicy, is_remote_sync_marker};
use crate::store::{
    ClipListQuery, ClipSearchCandidates, ClipboardStore, DEFAULT_PREVIEW_MAX_CHARS, FILE_REF_MIME,
    NewClipItem, PruneOutcome, StoredClipItem, build_preview_text, format_file_ref_preview,
    truncate_utf8_bytes,
};

/// Default low-power clipboard poll interval (750ms => <= 1.33 idle wakeups/s < 1.5 budget).
pub const DEFAULT_POLL_INTERVAL: Duration = Duration::from_millis(750);

/// Fast adaptive poll interval used while the user is actively interacting or right after a copy.
pub const ACTIVE_POLL_INTERVAL: Duration = Duration::from_millis(150);

/// Intermediate adaptive poll interval used briefly after activity cools down.
pub const WARM_POLL_INTERVAL: Duration = Duration::from_millis(500);

/// Low-power adaptive poll interval used when idle (>= 15s without user input or copies).
pub const IDLE_POLL_INTERVAL: Duration = Duration::from_millis(1_500);

/// Deep-idle adaptive poll interval used when idle (>= 60s without user input or copies).
pub const DEEP_IDLE_POLL_INTERVAL: Duration = Duration::from_millis(3_000);

/// Default loop-suppression window (milliseconds) for [`EchoGuard`].
pub const DEFAULT_ECHO_WINDOW_MS: i64 = 5_000;

/// Minimum loop-suppression window (milliseconds) for format-agnostic image pixel digests.
///
/// Covers multi-second roundtrips when external remote-desktop tools transcode clipboard
/// images (`PNG <-> TIFF <-> DIB`) and strip custom Palex origin markers.
pub const DEFAULT_IMAGE_PIXEL_ECHO_WINDOW_MS: i64 = 15_000;

/// Duration (milliseconds) that a local privacy-denied clipboard token stays shielded from
/// automated remote replacement while the OS clipboard change token remains unchanged.
pub const DEFAULT_PRIVACY_SHIELD_WINDOW_MS: i64 = 30_000;

/// Default maximum unpinned history entries retained locally.
pub const DEFAULT_MAX_UNPINNED_ITEMS: usize = 500;

/// Default retention window (days) for unpinned clipboard entries.
pub const DEFAULT_RETENTION_DAYS: u32 = 30;

/// Maximum combined UTF-8 byte length permitted for an ordered merged copy (20 MiB).
pub const MAX_MERGED_TEXT_BYTES: usize = palex_protocol::MAX_BLOB_BYTES as usize;

/// Reason why a selected clipboard entry cannot be merged safely as complete plain text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MergeClipIssueKind {
    NotFound,
    UnsupportedKind,
    TruncatedLegacy,
    MissingBlob,
    IntegrityMismatch,
    PrivacyBlocked,
}

/// Structured warning/blocker describing why a selected clip cannot be merged cleanly.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeClipIssue {
    pub id: String,
    pub preview_text: Option<String>,
    pub kind: MergeClipIssueKind,
    pub stored_bytes: Option<u64>,
    pub expected_bytes: Option<u64>,
    pub source_app: Option<String>,
    pub message: String,
}

/// Summary metadata for a single entry participating in an ordered merge plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MergedClipEntrySummary {
    pub id: String,
    pub preview_text: String,
    pub byte_size: u64,
    pub complete: bool,
    pub source_app: Option<String>,
}

/// Preview and completeness verification plan for an ordered text merge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MergedTextPlan {
    pub entries: Vec<MergedClipEntrySummary>,
    pub separator: String,
    pub merged_text: String,
    pub total_bytes: u64,
    pub total_chars: usize,
    pub complete: bool,
    pub issues: Vec<MergeClipIssue>,
}

/// Result returned after writing a validated merged payload to the OS clipboard.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MergedTextCopyOutcome {
    pub item_count: usize,
    pub byte_size: u64,
    pub char_count: usize,
    pub sha256: String,
}

/// Fast O(1) completeness check used when projecting search results into DTOs.
///
/// For `ClipKind::Text`, verifies either that the referenced local full-text blob file exists
/// with matching length, or that `inline_text` holds all `byte_size` bytes.
pub fn is_text_entry_complete_fast(item: &StoredClipItem) -> bool {
    if item.kind != ClipKind::Text {
        return true;
    }
    if let Some(blob_path) = item.blob_path.as_deref() {
        return std::fs::metadata(blob_path)
            .map(|meta| meta.is_file() && meta.len() == item.byte_size)
            .unwrap_or(false);
    }
    item.inline_text
        .as_ref()
        .is_some_and(|inline| inline.len() as u64 == item.byte_size)
}

/// Configuration for [`ClipboardService`].
#[derive(Debug, Clone)]
pub struct ClipboardConfig {
    pub data_dir: PathBuf,
    pub db_path: PathBuf,
    pub device_id: String,
    pub platform: DevicePlatform,
    pub poll_interval: Duration,
    pub echo_window_ms: i64,
    pub max_unpinned_items: usize,
    pub retention_days: u32,
    pub privacy: PrivacyPolicy,
}

impl ClipboardConfig {
    /// Creates a standard configuration storing SQLite and blobs inside `data_dir`.
    pub fn new(data_dir: impl Into<PathBuf>, device_id: impl Into<String>) -> Self {
        let data_dir = data_dir.into();
        let db_path = data_dir.join("clipboard.db");
        Self {
            data_dir,
            db_path,
            device_id: device_id.into(),
            platform: current_platform(),
            poll_interval: DEFAULT_POLL_INTERVAL,
            echo_window_ms: DEFAULT_ECHO_WINDOW_MS,
            max_unpinned_items: DEFAULT_MAX_UNPINNED_ITEMS,
            retention_days: DEFAULT_RETENTION_DAYS,
            privacy: PrivacyPolicy::new(),
        }
    }
}

/// Outcome returned by [`ClipboardService::poll_once`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureOutcome {
    /// OS clipboard change token did not advance since the previous poll.
    Unchanged,
    /// Clipboard is empty or contains only unsupported formats.
    Empty,
    /// Clipboard content was blocked by concealed markers or the app denylist.
    IgnoredPrivacy { reason: String },
    /// Clipboard content matched an active [`EchoGuard`] suppression window.
    SuppressedEcho { sha256: String },
    /// Clipboard content was persisted or bumped in SQLite.
    Captured(Box<StoredClipItem>),
}

/// Outcome returned when attempting to seamlessly replace the local OS clipboard with remote content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteReplaceOutcome {
    /// Local OS clipboard was updated with remote content and armed against echo loops.
    Replaced { sha256: String },
    /// Local OS clipboard currently holds a concealed or privacy-protected entry; left untouched.
    SkippedPrivacyShield,
    /// Local OS clipboard changed while the remote payload was being materialized; yielded to local copy.
    SkippedStaleLocalChange,
    /// Remote payload was empty or lacked a materialized local blob.
    SkippedEmpty,
}

#[derive(Debug, Clone)]
struct RuntimeSettings {
    device_id: String,
    platform: DevicePlatform,
    poll_interval: Duration,
    echo_window_ms: i64,
    max_unpinned_items: usize,
    retention_days: u32,
}

/// Thread-safe local clipboard service coordinating SQLite, disk blobs, privacy, and OS backend.
pub struct ClipboardService {
    store: Mutex<ClipboardStore>,
    blob_store: BlobStore,
    backend: Arc<dyn ClipboardBackend>,
    privacy: RwLock<PrivacyPolicy>,
    clipboard_io_lock: Mutex<()>,
    echo_guard: Mutex<EchoGuard>,
    recent_local_image_pixels: Mutex<EchoGuard>,
    last_change_token: Mutex<Option<u64>>,
    last_self_write: Mutex<Option<(u64, String)>>,
    last_protected_token: Mutex<Option<(u64, i64)>>,
    settings: RwLock<RuntimeSettings>,
}

impl ClipboardService {
    /// Creates a clipboard service with an explicit [`ClipboardBackend`].
    pub fn new(
        config: ClipboardConfig,
        backend: Arc<dyn ClipboardBackend>,
    ) -> ClipboardResult<Self> {
        let store = ClipboardStore::open(&config.db_path)?;
        let blob_store = BlobStore::with_limits(&config.data_dir, palex_protocol::MAX_BLOB_BYTES)?;

        Ok(Self {
            store: Mutex::new(store),
            blob_store,
            backend,
            privacy: RwLock::new(config.privacy),
            clipboard_io_lock: Mutex::new(()),
            echo_guard: Mutex::new(EchoGuard::default()),
            recent_local_image_pixels: Mutex::new(EchoGuard::default()),
            last_change_token: Mutex::new(None),
            last_self_write: Mutex::new(None),
            last_protected_token: Mutex::new(None),
            settings: RwLock::new(RuntimeSettings {
                device_id: config.device_id,
                platform: config.platform,
                poll_interval: config.poll_interval,
                echo_window_ms: config.echo_window_ms,
                max_unpinned_items: config.max_unpinned_items,
                retention_days: config.retention_days,
            }),
        })
    }

    /// Creates a clipboard service using the native OS backend for the current platform.
    pub fn with_default_backend(config: ClipboardConfig) -> ClipboardResult<Self> {
        Self::new(config, default_backend())
    }

    /// Returns the current O(1) OS clipboard change token.
    pub fn current_change_token(&self) -> ClipboardResult<u64> {
        self.backend.change_token()
    }

    /// Returns true when the active OS backend supports native event-driven change notifications.
    pub fn supports_os_change_events(&self) -> bool {
        self.backend.supports_os_change_events()
    }

    /// Returns true when the OS clipboard currently holds concealed or privacy-protected content.
    pub fn is_clipboard_privacy_shielded(&self) -> ClipboardResult<bool> {
        self.is_clipboard_privacy_shielded_at(now_epoch_ms())
    }

    /// Deterministic-clock variant of [`Self::is_clipboard_privacy_shielded`].
    pub fn is_clipboard_privacy_shielded_at(&self, now_ms: i64) -> ClipboardResult<bool> {
        let _io_guard = self
            .clipboard_io_lock
            .lock()
            .map_err(|_| ClipboardError::LockPoisoned)?;
        let token = self.backend.change_token()?;
        self.is_privacy_shield_active_locked(token, now_ms)
    }

    /// Seeds the tracked OS change token so pre-existing clipboard contents are not captured on first poll.
    pub fn seed_change_token(&self) -> ClipboardResult<u64> {
        let _io_guard = self
            .clipboard_io_lock
            .lock()
            .map_err(|_| ClipboardError::LockPoisoned)?;
        let token = self.backend.change_token()?;
        let mut last = self
            .last_change_token
            .lock()
            .map_err(|_| ClipboardError::LockPoisoned)?;
        *last = Some(token);
        Ok(token)
    }

    /// Polls the OS clipboard once using the current wall-clock timestamp.
    pub fn poll_once(&self) -> ClipboardResult<CaptureOutcome> {
        self.poll_once_at(now_epoch_ms())
    }

    /// Polls the OS clipboard once using an explicit millisecond timestamp (for deterministic tests).
    pub fn poll_once_at(&self, now_ms: i64) -> ClipboardResult<CaptureOutcome> {
        let _io_guard = self
            .clipboard_io_lock
            .lock()
            .map_err(|_| ClipboardError::LockPoisoned)?;
        let token = self.backend.change_token()?;
        {
            let mut last = self
                .last_change_token
                .lock()
                .map_err(|_| ClipboardError::LockPoisoned)?;
            if *last == Some(token) {
                return Ok(CaptureOutcome::Unchanged);
            }

            // Layer 1 loop suppression: O(1) self-write change token match with zero OS payload read.
            let mut self_write = self
                .last_self_write
                .lock()
                .map_err(|_| ClipboardError::LockPoisoned)?;
            if let Some((written_token, sha256)) = self_write.as_ref()
                && *written_token == token
            {
                let sha = sha256.clone();
                *self_write = None;
                *last = Some(token);
                return Ok(CaptureOutcome::SuppressedEcho { sha256: sha });
            }

            *last = Some(token);
        }

        let Some(snapshot) = self.backend.read_snapshot()? else {
            return Ok(CaptureOutcome::Empty);
        };
        if snapshot.change_token != token {
            let mut last = self
                .last_change_token
                .lock()
                .map_err(|_| ClipboardError::LockPoisoned)?;
            *last = Some(snapshot.change_token);

            let mut self_write = self
                .last_self_write
                .lock()
                .map_err(|_| ClipboardError::LockPoisoned)?;
            if let Some((written_token, sha256)) = self_write.as_ref()
                && *written_token == snapshot.change_token
            {
                let sha = sha256.clone();
                *self_write = None;
                return Ok(CaptureOutcome::SuppressedEcho { sha256: sha });
            }
        }

        // Layer 2 loop suppression: OS remote-sync origin marker short-circuits before privacy or payload checks.
        if snapshot
            .markers
            .iter()
            .any(|marker| is_remote_sync_marker(marker))
        {
            return Ok(CaptureOutcome::SuppressedEcho {
                sha256: String::new(),
            });
        }

        let decision = {
            let privacy = self
                .privacy
                .read()
                .map_err(|_| ClipboardError::LockPoisoned)?;
            privacy.inspect_with_trust(
                &snapshot.markers,
                snapshot.source_app.as_deref(),
                snapshot.source_bundle_id.as_deref(),
                snapshot.source_trust,
            )
        };
        if let Some(reason) = decision.reason() {
            let mut protected = self
                .last_protected_token
                .lock()
                .map_err(|_| ClipboardError::LockPoisoned)?;
            *protected = Some((snapshot.change_token, now_ms));
            return Ok(CaptureOutcome::IgnoredPrivacy { reason });
        }

        {
            let mut protected = self
                .last_protected_token
                .lock()
                .map_err(|_| ClipboardError::LockPoisoned)?;
            if protected
                .as_ref()
                .is_some_and(|(prot_token, _)| *prot_token != snapshot.change_token)
            {
                *protected = None;
            }
        }

        let Some(payload) = snapshot.payload else {
            return Ok(CaptureOutcome::Empty);
        };

        let runtime = {
            self.settings
                .read()
                .map_err(|_| ClipboardError::LockPoisoned)?
                .clone()
        };

        let new_item = match payload {
            ClipboardPayload::Text(text) => {
                if text.is_empty() {
                    return Ok(CaptureOutcome::Empty);
                }
                let sha256 = sha256_hex(text.as_bytes());
                if self.is_echo_suppressed(&sha256, now_ms)? {
                    return Ok(CaptureOutcome::SuppressedEcho { sha256 });
                }

                let byte_size = text.len() as u64;
                let preview_text = build_preview_text(&text, DEFAULT_PREVIEW_MAX_CHARS);
                // Keep inline_text bounded to the 64 KiB network sync / fast search limit,
                // while persisting full >64 KiB text locally in BlobStore for exact restore.
                let inline_text = Some(truncate_utf8_bytes(&text, MAX_INLINE_TEXT_BYTES));
                let blob_path = if text.len() > MAX_INLINE_TEXT_BYTES {
                    let stored_path = self.blob_store.store_text_bytes(&text)?;
                    Some(stored_path.to_string_lossy().into_owned())
                } else {
                    None
                };

                NewClipItem {
                    id: None,
                    kind: ClipKind::Text,
                    mime: "text/plain".to_string(),
                    sha256,
                    byte_size,
                    preview_text,
                    inline_text,
                    thumb_b64: None,
                    blob_path,
                    image_width: None,
                    image_height: None,
                    origin_device_id: runtime.device_id,
                    origin_platform: runtime.platform,
                    source_app: snapshot.source_app,
                    now_ms,
                    pinned: false,
                }
            }
            ClipboardPayload::Image { bytes, mime } => {
                if bytes.is_empty() {
                    return Ok(CaptureOutcome::Empty);
                }
                let raw_sha256 = sha256_hex(&bytes);
                if self.is_echo_suppressed(&raw_sha256, now_ms)? {
                    return Ok(CaptureOutcome::SuppressedEcho { sha256: raw_sha256 });
                }

                let asset = self.blob_store.store_image_bytes(&bytes, Some(&mime))?;
                let suppressed_by_sha = asset.sha256 != raw_sha256
                    && self.is_echo_suppressed(&asset.sha256, now_ms)?;
                let suppressed_by_pixel = self.is_echo_suppressed(&asset.pixel_digest, now_ms)?;
                let suppressed_by_transcoded_local = asset.sha256 != raw_sha256
                    && self.is_recent_local_image_pixel(&asset.pixel_digest, now_ms)?;
                if suppressed_by_sha || suppressed_by_pixel || suppressed_by_transcoded_local {
                    let blob_path_str = asset.blob_path.to_string_lossy();
                    let is_referenced = {
                        let store = self
                            .store
                            .lock()
                            .map_err(|_| ClipboardError::LockPoisoned)?;
                        store.get_by_sha256(&asset.sha256)?.is_some()
                            || store.is_blob_path_referenced(&blob_path_str)?
                    };
                    if !is_referenced {
                        let _ = self.blob_store.delete_blob_and_thumb(&asset.blob_path);
                    }
                    return Ok(CaptureOutcome::SuppressedEcho {
                        sha256: asset.sha256,
                    });
                }

                let pixel_window = runtime
                    .echo_window_ms
                    .max(DEFAULT_IMAGE_PIXEL_ECHO_WINDOW_MS);
                self.record_recent_local_image_pixel(&asset.pixel_digest, now_ms, pixel_window)?;

                let preview_text = format!(
                    "Image {}x{} ({})",
                    asset.width, asset.height, asset.mime
                );
                NewClipItem {
                    id: None,
                    kind: ClipKind::Image,
                    mime: asset.mime,
                    sha256: asset.sha256,
                    byte_size: asset.byte_size,
                    preview_text,
                    inline_text: None,
                    thumb_b64: Some(asset.thumb_data_url),
                    blob_path: Some(asset.blob_path.to_string_lossy().into_owned()),
                    image_width: Some(asset.width),
                    image_height: Some(asset.height),
                    origin_device_id: runtime.device_id,
                    origin_platform: runtime.platform,
                    source_app: snapshot.source_app,
                    now_ms,
                    pinned: false,
                }
            }
            ClipboardPayload::Files(paths) => {
                let mut valid_paths = Vec::new();
                let mut entries = Vec::new();
                let mut total_bytes: u64 = 0;

                for path in paths.into_iter().take(MAX_FILE_TRANSFER_ITEMS) {
                    let Ok(meta) = std::fs::metadata(&path) else {
                        continue;
                    };
                    if !meta.is_file() {
                        continue;
                    }
                    let byte_size = meta.len();
                    let raw_name = path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("file");
                    let file_name = sanitize_transfer_filename(raw_name);
                    let mime = guess_mime_from_filename(&file_name).to_string();
                    total_bytes = total_bytes.saturating_add(byte_size);
                    entries.push(FileRefEntry {
                        file_name,
                        byte_size,
                        sha256: String::new(),
                        mime,
                        relay_available: false,
                    });
                    valid_paths.push(path);
                }

                if valid_paths.is_empty() {
                    return Ok(CaptureOutcome::Empty);
                }

                let files_signature = compute_file_list_signature(&valid_paths);
                if self.is_echo_suppressed(&files_signature, now_ms)? {
                    return Ok(CaptureOutcome::SuppressedEcho {
                        sha256: files_signature,
                    });
                }

                let transfer_id = format!("clip-{}", Uuid::now_v7());
                let file_ref_payload = FileRefPayload {
                    version: 1,
                    transfer_id: transfer_id.clone(),
                    source_mode: FileTransferSourceMode::ClipboardAuto,
                    files: entries,
                    total_bytes,
                };
                let preview_text = format_file_ref_preview(&file_ref_payload);
                let inline_json = file_ref_payload
                    .to_json()
                    .map_err(|err| ClipboardError::Backend(err.to_string()))?;

                self.record_local_file_ref_paths(&transfer_id, &valid_paths)?;

                NewClipItem {
                    id: None,
                    kind: ClipKind::FileRef,
                    mime: FILE_REF_MIME.to_string(),
                    sha256: files_signature,
                    byte_size: total_bytes,
                    preview_text,
                    inline_text: Some(inline_json),
                    thumb_b64: None,
                    blob_path: None,
                    image_width: None,
                    image_height: None,
                    origin_device_id: runtime.device_id,
                    origin_platform: runtime.platform,
                    source_app: snapshot.source_app,
                    now_ms,
                    pinned: false,
                }
            }
        };

        let (stored, orphaned_paths) = {
            let mut store = self
                .store
                .lock()
                .map_err(|_| ClipboardError::LockPoisoned)?;
            let stored = store.insert_or_bump(new_item)?;
            let prune =
                store.prune_retention(runtime.max_unpinned_items, runtime.retention_days, now_ms)?;
            (stored, prune.orphaned_blob_paths)
        };

        if !orphaned_paths.is_empty() {
            let _ = self.blob_store.delete_orphaned_paths(&orphaned_paths);
        }

        Ok(CaptureOutcome::Captured(Box::new(stored)))
    }

    /// Copies a stored history entry back to the OS clipboard and arms [`EchoGuard`].
    pub fn copy_item_to_clipboard(&self, id: &str) -> ClipboardResult<StoredClipItem> {
        self.copy_item_to_clipboard_at(id, now_epoch_ms())
    }

    /// Deterministic-clock variant of [`Self::copy_item_to_clipboard`].
    pub fn copy_item_to_clipboard_at(
        &self,
        id: &str,
        now_ms: i64,
    ) -> ClipboardResult<StoredClipItem> {
        let item = {
            let store = self
                .store
                .lock()
                .map_err(|_| ClipboardError::LockPoisoned)?;
            store
                .get_by_id(id)?
                .ok_or_else(|| ClipboardError::NotFound(id.to_string()))?
        };

        match item.kind {
            ClipKind::Text => {
                let text = self.read_full_text(&item)?;
                self.write_text_serialized(
                    &text,
                    true,
                    ClipboardWriteOrigin::Local,
                    Some(&item.sha256),
                    now_ms,
                )?;
            }
            ClipKind::Image => {
                let blob_path_str = item.blob_path.as_deref().ok_or_else(|| {
                    ClipboardError::InvalidBlobReference(format!(
                        "image item {} has no blob_path",
                        item.id
                    ))
                })?;
                let png_bytes = self.blob_store.read_blob_as_png(Path::new(blob_path_str))?;
                self.write_image_serialized(
                    &png_bytes,
                    true,
                    ClipboardWriteOrigin::Local,
                    Some(&item.sha256),
                    now_ms,
                )?;
            }
            ClipKind::FileRef => {
                if let Some(payload) = item.inline_text.as_deref().and_then(FileRefPayload::from_json) {
                    let local_paths = self.resolve_local_file_ref_paths(&payload.transfer_id);
                    if !local_paths.is_empty() {
                        self.write_files_serialized(
                            &local_paths,
                            true,
                            ClipboardWriteOrigin::Local,
                            Some(&item.sha256),
                            now_ms,
                        )?;
                    } else {
                        return Err(ClipboardError::UnsupportedItem(
                            "files for this entry have not been downloaded locally yet".to_string(),
                        ));
                    }
                } else if item.blob_path.is_some() || item.inline_text.is_some() {
                    let text = self.read_full_text(&item)?;
                    self.write_text_serialized(
                        &text,
                        true,
                        ClipboardWriteOrigin::Local,
                        Some(&item.sha256),
                        now_ms,
                    )?;
                } else {
                    return Err(ClipboardError::UnsupportedItem(
                        "file_ref item has no inline path text".to_string(),
                    ));
                }
            }
        }

        let updated = {
            let store = self
                .store
                .lock()
                .map_err(|_| ClipboardError::LockPoisoned)?;
            store.touch(id, now_ms)?.unwrap_or(item)
        };
        Ok(updated)
    }

    /// Resolves the complete locally persisted text for a text or file-ref entry.
    ///
    /// Reads the full UTF-8 payload from disk when the entry exceeded `MAX_INLINE_TEXT_BYTES`
    /// and was stored with a local text `blob_path`, guaranteeing byte-exact restore.
    pub fn read_full_text(&self, item: &StoredClipItem) -> ClipboardResult<String> {
        if matches!(item.kind, ClipKind::Text | ClipKind::FileRef)
            && let Some(blob_path) = item.blob_path.as_deref()
        {
            return self.blob_store.read_text_blob(Path::new(blob_path));
        }
        Ok(item
            .inline_text
            .clone()
            .unwrap_or_else(|| item.preview_text.clone()))
    }

    /// Fetches the complete locally persisted text for clipboard entry `id`, if present.
    pub fn get_full_text(&self, id: &str) -> ClipboardResult<Option<String>> {
        let Some(item) = self.get_item(id)? else {
            return Ok(None);
        };
        self.read_full_text(&item).map(Some)
    }

    /// Reads and cryptographically verifies the full local text for each selected entry in
    /// order, enforcing active privacy exclusion rules and detecting legacy truncated or
    /// missing-blob entries before joining with `separator`.
    ///
    /// Never modifies the OS clipboard.
    pub fn prepare_merged_text(
        &self,
        ids: &[String],
        separator: &str,
    ) -> ClipboardResult<MergedTextPlan> {
        if ids.is_empty() {
            return Ok(MergedTextPlan {
                entries: Vec::new(),
                separator: separator.to_string(),
                merged_text: String::new(),
                total_bytes: 0,
                total_chars: 0,
                complete: true,
                issues: Vec::new(),
            });
        }

        let privacy = self
            .privacy
            .read()
            .map_err(|_| ClipboardError::LockPoisoned)?
            .clone();

        let mut entries = Vec::with_capacity(ids.len());
        let mut issues = Vec::new();
        let mut resolved_parts: Vec<String> = Vec::with_capacity(ids.len());

        for id in ids {
            let Some(item) = self.get_item(id)? else {
                issues.push(MergeClipIssue {
                    id: id.clone(),
                    preview_text: None,
                    kind: MergeClipIssueKind::NotFound,
                    stored_bytes: None,
                    expected_bytes: None,
                    source_app: None,
                    message: format!("Clipboard item `{id}` was not found in local history."),
                });
                continue;
            };

            if item.kind != ClipKind::Text {
                issues.push(MergeClipIssue {
                    id: item.id.clone(),
                    preview_text: Some(item.preview_text.clone()),
                    kind: MergeClipIssueKind::UnsupportedKind,
                    stored_bytes: None,
                    expected_bytes: Some(item.byte_size),
                    source_app: item.source_app.clone(),
                    message: format!(
                        "Entry `{}` is not a plain text item and cannot be merged.",
                        item.preview_text
                    ),
                });
                entries.push(MergedClipEntrySummary {
                    id: item.id,
                    preview_text: item.preview_text,
                    byte_size: item.byte_size,
                    complete: false,
                    source_app: item.source_app,
                });
                continue;
            }

            if let Some(ref source_app) = item.source_app
                && privacy.is_app_denied(source_app)
            {
                issues.push(MergeClipIssue {
                    id: item.id.clone(),
                    preview_text: Some(item.preview_text.clone()),
                    kind: MergeClipIssueKind::PrivacyBlocked,
                    stored_bytes: None,
                    expected_bytes: Some(item.byte_size),
                    source_app: Some(source_app.clone()),
                    message: format!(
                        "Entry from `{source_app}` is blocked by the active privacy exclusion list."
                    ),
                });
                entries.push(MergedClipEntrySummary {
                    id: item.id,
                    preview_text: item.preview_text,
                    byte_size: item.byte_size,
                    complete: false,
                    source_app: Some(source_app.clone()),
                });
                continue;
            }

            match self.resolve_verified_text_for_merge(&item) {
                Ok(full_text) => {
                    entries.push(MergedClipEntrySummary {
                        id: item.id,
                        preview_text: item.preview_text,
                        byte_size: item.byte_size,
                        complete: true,
                        source_app: item.source_app,
                    });
                    resolved_parts.push(full_text);
                }
                Err(issue) => {
                    issues.push(*issue);
                    entries.push(MergedClipEntrySummary {
                        id: item.id,
                        preview_text: item.preview_text,
                        byte_size: item.byte_size,
                        complete: false,
                        source_app: item.source_app,
                    });
                }
            }
        }

        let sep_bytes = separator.len() as u64;
        let mut projected_bytes: u64 = 0;
        for (idx, part) in resolved_parts.iter().enumerate() {
            if idx > 0 {
                projected_bytes = projected_bytes.saturating_add(sep_bytes);
            }
            projected_bytes = projected_bytes.saturating_add(part.len() as u64);
            if projected_bytes > MAX_MERGED_TEXT_BYTES as u64 {
                return Err(ClipboardError::MergedPayloadTooLarge {
                    actual: projected_bytes,
                    limit: MAX_MERGED_TEXT_BYTES as u64,
                });
            }
        }

        let merged_text = resolved_parts.join(separator);
        let total_bytes = merged_text.len() as u64;
        let total_chars = merged_text.chars().count();
        let complete = issues.is_empty();

        Ok(MergedTextPlan {
            entries,
            separator: separator.to_string(),
            merged_text,
            total_bytes,
            total_chars,
            complete,
            issues,
        })
    }

    fn resolve_verified_text_for_merge(
        &self,
        item: &StoredClipItem,
    ) -> Result<String, Box<MergeClipIssue>> {
        if let Some(blob_path) = item.blob_path.as_deref() {
            let full_text = match self.blob_store.read_text_blob(Path::new(blob_path)) {
                Ok(text) => text,
                Err(_) => {
                    return Err(Box::new(MergeClipIssue {
                        id: item.id.clone(),
                        preview_text: Some(item.preview_text.clone()),
                        kind: MergeClipIssueKind::MissingBlob,
                        stored_bytes: Some(
                            item.inline_text.as_ref().map_or(0, |t| t.len() as u64),
                        ),
                        expected_bytes: Some(item.byte_size),
                        source_app: item.source_app.clone(),
                        message: format!(
                            "Full local text file for `{}` is missing or unreadable ({} bytes expected).",
                            item.preview_text, item.byte_size
                        ),
                    }));
                }
            };
            if full_text.len() as u64 != item.byte_size
                || sha256_hex(full_text.as_bytes()) != item.sha256
            {
                return Err(Box::new(MergeClipIssue {
                    id: item.id.clone(),
                    preview_text: Some(item.preview_text.clone()),
                    kind: MergeClipIssueKind::IntegrityMismatch,
                    stored_bytes: Some(full_text.len() as u64),
                    expected_bytes: Some(item.byte_size),
                    source_app: item.source_app.clone(),
                    message: format!(
                        "Full local text for `{}` failed length or SHA-256 verification ({} stored vs {} expected).",
                        item.preview_text,
                        full_text.len(),
                        item.byte_size
                    ),
                }));
            }
            return Ok(full_text);
        }

        let Some(inline) = item.inline_text.as_deref() else {
            return Err(Box::new(MergeClipIssue {
                id: item.id.clone(),
                preview_text: Some(item.preview_text.clone()),
                kind: MergeClipIssueKind::TruncatedLegacy,
                stored_bytes: Some(0),
                expected_bytes: Some(item.byte_size),
                source_app: item.source_app.clone(),
                message: format!(
                    "Entry `{}` has no complete local text payload ({} bytes expected).",
                    item.preview_text, item.byte_size
                ),
            }));
        };

        if (inline.len() as u64) < item.byte_size {
            return Err(Box::new(MergeClipIssue {
                id: item.id.clone(),
                preview_text: Some(item.preview_text.clone()),
                kind: MergeClipIssueKind::TruncatedLegacy,
                stored_bytes: Some(inline.len() as u64),
                expected_bytes: Some(item.byte_size),
                source_app: item.source_app.clone(),
                message: format!(
                    "Entry `{}` is truncated ({} of {} bytes stored locally without full text blob).",
                    item.preview_text,
                    inline.len(),
                    item.byte_size
                ),
            }));
        }

        if (inline.len() as u64) != item.byte_size || sha256_hex(inline.as_bytes()) != item.sha256 {
            return Err(Box::new(MergeClipIssue {
                id: item.id.clone(),
                preview_text: Some(item.preview_text.clone()),
                kind: MergeClipIssueKind::IntegrityMismatch,
                stored_bytes: Some(inline.len() as u64),
                expected_bytes: Some(item.byte_size),
                source_app: item.source_app.clone(),
                message: format!(
                    "Entry `{}` failed length or SHA-256 verification.",
                    item.preview_text
                ),
            }));
        }

        Ok(inline.to_string())
    }

    /// Merges the ordered text entries using `separator` and writes the exact byte-for-byte
    /// result to the OS clipboard with [`EchoGuard`] armed.
    ///
    /// Refuses and leaves the OS clipboard untouched if any selected item is missing,
    /// non-text, privacy-blocked, or incomplete/truncated.
    pub fn copy_merged_texts(
        &self,
        ids: &[String],
        separator: &str,
    ) -> ClipboardResult<MergedTextCopyOutcome> {
        self.copy_merged_texts_at(ids, separator, now_epoch_ms())
    }

    /// Deterministic-clock variant of [`Self::copy_merged_texts`].
    pub fn copy_merged_texts_at(
        &self,
        ids: &[String],
        separator: &str,
        now_ms: i64,
    ) -> ClipboardResult<MergedTextCopyOutcome> {
        if ids.is_empty() {
            return Err(ClipboardError::EmptySelection);
        }

        let plan = self.prepare_merged_text(ids, separator)?;
        if !plan.complete
            && let Some(first_issue) = plan.issues.into_iter().next()
        {
            return Err(match first_issue.kind {
                MergeClipIssueKind::NotFound => ClipboardError::NotFound(first_issue.id),
                MergeClipIssueKind::UnsupportedKind => {
                    ClipboardError::UnsupportedItem(first_issue.message)
                }
                MergeClipIssueKind::PrivacyBlocked => ClipboardError::PrivacyBlocked {
                    id: first_issue.id,
                    source_app: first_issue.source_app.unwrap_or_default(),
                },
                MergeClipIssueKind::TruncatedLegacy
                | MergeClipIssueKind::MissingBlob
                | MergeClipIssueKind::IntegrityMismatch => ClipboardError::IncompleteText {
                    id: first_issue.id,
                    reason: first_issue.message,
                },
            });
        }

        let sha256 = sha256_hex(plan.merged_text.as_bytes());
        self.copy_plain_text_at(&plan.merged_text, true, now_ms)?;

        Ok(MergedTextCopyOutcome {
            item_count: plan.entries.len(),
            byte_size: plan.total_bytes,
            char_count: plan.total_chars,
            sha256,
        })
    }

    /// Writes arbitrary plain text (for example a calculator result) to the OS clipboard
    /// while optionally arming [`EchoGuard`] so it does not echo back as a duplicate capture.
    pub fn copy_plain_text(&self, text: &str, suppress_echo: bool) -> ClipboardResult<()> {
        self.copy_plain_text_at(text, suppress_echo, now_epoch_ms())
    }

    /// Deterministic-clock variant of [`Self::copy_plain_text`].
    pub fn copy_plain_text_at(
        &self,
        text: &str,
        suppress_echo: bool,
        now_ms: i64,
    ) -> ClipboardResult<()> {
        let _ = self.write_text_serialized(
            text,
            suppress_echo,
            ClipboardWriteOrigin::Local,
            None,
            now_ms,
        )?;
        Ok(())
    }

    /// Seamlessly replaces the OS clipboard with remote UTF-8 plain text while enforcing the
    /// concealed/password privacy shield, optional stale-token guard, OS remote-sync markers,
    /// self-write change token tracking, and multi-slot [`EchoGuard`].
    pub fn apply_remote_text_to_clipboard(
        &self,
        text: &str,
        expected_token: Option<u64>,
    ) -> ClipboardResult<RemoteReplaceOutcome> {
        self.apply_remote_text_to_clipboard_at(text, expected_token, now_epoch_ms())
    }

    /// Deterministic-clock variant of [`Self::apply_remote_text_to_clipboard`].
    pub fn apply_remote_text_to_clipboard_at(
        &self,
        text: &str,
        expected_token: Option<u64>,
        now_ms: i64,
    ) -> ClipboardResult<RemoteReplaceOutcome> {
        if text.is_empty() {
            return Ok(RemoteReplaceOutcome::SkippedEmpty);
        }
        let echo_window_ms = self
            .settings
            .read()
            .map_err(|_| ClipboardError::LockPoisoned)?
            .echo_window_ms;

        let _io_guard = self
            .clipboard_io_lock
            .lock()
            .map_err(|_| ClipboardError::LockPoisoned)?;
        let current_token = self.backend.change_token()?;
        if expected_token.is_some_and(|exp| exp != current_token) {
            return Ok(RemoteReplaceOutcome::SkippedStaleLocalChange);
        }
        if self.is_privacy_shield_active_locked(current_token, now_ms)? {
            return Ok(RemoteReplaceOutcome::SkippedPrivacyShield);
        }

        let write_sha = sha256_hex(text.as_bytes());
        self.record_echo_suppression(&write_sha, now_ms, echo_window_ms)?;
        self.backend
            .write_text_with_origin(text, ClipboardWriteOrigin::RemoteSync)?;
        self.record_self_write_token_locked(&write_sha)?;
        Ok(RemoteReplaceOutcome::Replaced { sha256: write_sha })
    }

    /// Seamlessly replaces the OS clipboard with a locally materialized remote image while
    /// enforcing the privacy shield, stale-token guard, and three-layer echo suppression.
    pub fn apply_remote_image_to_clipboard(
        &self,
        id: &str,
        expected_token: Option<u64>,
    ) -> ClipboardResult<RemoteReplaceOutcome> {
        self.apply_remote_image_to_clipboard_at(id, expected_token, now_epoch_ms())
    }

    /// Deterministic-clock variant of [`Self::apply_remote_image_to_clipboard`].
    pub fn apply_remote_image_to_clipboard_at(
        &self,
        id: &str,
        expected_token: Option<u64>,
        now_ms: i64,
    ) -> ClipboardResult<RemoteReplaceOutcome> {
        let item = {
            let store = self
                .store
                .lock()
                .map_err(|_| ClipboardError::LockPoisoned)?;
            store
                .get_by_id(id)?
                .ok_or_else(|| ClipboardError::NotFound(id.to_string()))?
        };
        if item.kind != ClipKind::Image {
            return Ok(RemoteReplaceOutcome::SkippedEmpty);
        }
        let Some(blob_path_str) = item.blob_path.as_deref() else {
            return Ok(RemoteReplaceOutcome::SkippedEmpty);
        };
        // Decode/transcode image blob outside clipboard_io_lock so local polling stays responsive.
        let png_bytes = self.blob_store.read_blob_as_png(Path::new(blob_path_str))?;
        if png_bytes.is_empty() {
            return Ok(RemoteReplaceOutcome::SkippedEmpty);
        }
        let pixel_digest = compute_image_pixel_digest(&png_bytes);

        let echo_window_ms = self
            .settings
            .read()
            .map_err(|_| ClipboardError::LockPoisoned)?
            .echo_window_ms;
        let pixel_window_ms = echo_window_ms.max(DEFAULT_IMAGE_PIXEL_ECHO_WINDOW_MS);

        let _io_guard = self
            .clipboard_io_lock
            .lock()
            .map_err(|_| ClipboardError::LockPoisoned)?;
        let current_token = self.backend.change_token()?;
        if expected_token.is_some_and(|exp| exp != current_token) {
            return Ok(RemoteReplaceOutcome::SkippedStaleLocalChange);
        }
        if self.is_privacy_shield_active_locked(current_token, now_ms)? {
            return Ok(RemoteReplaceOutcome::SkippedPrivacyShield);
        }

        let png_sha = sha256_hex(&png_bytes);
        self.record_echo_suppression(&item.sha256, now_ms, echo_window_ms)?;
        if png_sha != item.sha256 {
            self.record_echo_suppression(&png_sha, now_ms, echo_window_ms)?;
        }
        if let Some(ref px) = pixel_digest {
            self.record_echo_suppression(px, now_ms, pixel_window_ms)?;
        }
        self.backend
            .write_image_png_with_origin(&png_bytes, ClipboardWriteOrigin::RemoteSync)?;
        self.record_self_write_token_locked(&png_sha)?;
        Ok(RemoteReplaceOutcome::Replaced { sha256: png_sha })
    }

    /// Persists lazily fetched full UTF-8 text bytes (`> 64 KiB`) in [`BlobStore`] after
    /// verifying UTF-8 validity, byte length, and SHA-256 digest against entry `id`.
    pub fn attach_remote_text_bytes(
        &self,
        id: &str,
        bytes: &[u8],
    ) -> ClipboardResult<StoredClipItem> {
        let existing = self
            .get_item(id)?
            .ok_or_else(|| ClipboardError::NotFound(id.to_string()))?;
        let text = std::str::from_utf8(bytes).map_err(|err| {
            ClipboardError::Backend(format!("remote text blob is not valid UTF-8: {err}"))
        })?;
        let actual_sha = sha256_hex(bytes);
        if bytes.len() as u64 != existing.byte_size || actual_sha != existing.sha256 {
            return Err(ClipboardError::IncompleteText {
                id: id.to_string(),
                reason: format!(
                    "remote text blob integrity mismatch (expected {} bytes / {}, got {} bytes / {})",
                    existing.byte_size,
                    existing.sha256,
                    bytes.len(),
                    actual_sha
                ),
            });
        }

        let blob_path = self.blob_store.store_text_bytes(text)?;
        let blob_path_str = blob_path.to_string_lossy().into_owned();
        let attached = {
            let store = self
                .store
                .lock()
                .map_err(|_| ClipboardError::LockPoisoned)?;
            store.attach_blob(id, &blob_path_str, None, None)?
        };
        match attached {
            Some(item) => Ok(item),
            None => {
                let is_referenced = {
                    let store = self
                        .store
                        .lock()
                        .map_err(|_| ClipboardError::LockPoisoned)?;
                    store.is_blob_path_referenced(&blob_path_str)?
                };
                if !is_referenced {
                    let _ = self.blob_store.delete_blob_and_thumb(&blob_path);
                }
                Err(ClipboardError::NotFound(id.to_string()))
            }
        }
    }

    /// Writes local file paths (`CF_HDROP` / `NSURL`) to the OS clipboard and arms [`EchoGuard`]
    /// so user-initiated copies of received transfers do not echo back to remote peers.
    pub fn write_files_to_clipboard(&self, paths: &[PathBuf]) -> ClipboardResult<()> {
        let valid: Vec<PathBuf> = paths
            .iter()
            .filter(|p| std::fs::metadata(p).is_ok_and(|m| m.is_file()))
            .cloned()
            .collect();
        if valid.is_empty() {
            return Err(ClipboardError::UnsupportedItem(
                "no existing local files to copy to clipboard".to_string(),
            ));
        }
        self.write_files_serialized(&valid, true, ClipboardWriteOrigin::Local, None, now_epoch_ms())
            .map(|_| ())
    }

    /// Persists the local file paths associated with a `FileRef` `transfer_id` in an isolated
    /// manifest under `<data_dir>/file-refs/` without ever placing user source paths in `blob_path`.
    pub fn record_local_file_ref_paths(
        &self,
        transfer_id: &str,
        paths: &[PathBuf],
    ) -> ClipboardResult<()> {
        let dir = self.blob_store.data_dir().join("file-refs");
        std::fs::create_dir_all(&dir)?;
        let safe_id = sanitize_transfer_filename(transfer_id);
        let manifest_path = dir.join(format!("{safe_id}.json"));
        let serialized = serde_json::to_vec(
            &paths
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect::<Vec<_>>(),
        )
        .map_err(|err| ClipboardError::Backend(format!("failed to encode file-ref manifest: {err}")))?;
        let tmp_path = dir.join(format!("{safe_id}.json.tmp"));
        std::fs::write(&tmp_path, serialized)?;
        #[cfg(target_os = "windows")]
        if manifest_path.exists() {
            let _ = std::fs::remove_file(&manifest_path);
        }
        std::fs::rename(&tmp_path, &manifest_path)?;
        Ok(())
    }

    /// Resolves existing local file paths recorded for a `FileRef` `transfer_id`.
    pub fn resolve_local_file_ref_paths(&self, transfer_id: &str) -> Vec<PathBuf> {
        let safe_id = sanitize_transfer_filename(transfer_id);
        let manifest_path = self
            .blob_store
            .data_dir()
            .join("file-refs")
            .join(format!("{safe_id}.json"));
        let Ok(raw) = std::fs::read_to_string(&manifest_path) else {
            return Vec::new();
        };
        let Ok(list) = serde_json::from_str::<Vec<String>>(&raw) else {
            return Vec::new();
        };
        list.into_iter()
            .map(PathBuf::from)
            .filter(|p| std::fs::metadata(p).is_ok_and(|m| m.is_file()))
            .collect()
    }

    fn write_files_serialized(
        &self,
        paths: &[PathBuf],
        suppress_echo: bool,
        origin: ClipboardWriteOrigin,
        extra_echo_sha: Option<&str>,
        now_ms: i64,
    ) -> ClipboardResult<String> {
        let echo_window_ms = self
            .settings
            .read()
            .map_err(|_| ClipboardError::LockPoisoned)?
            .echo_window_ms;
        let _io_guard = self
            .clipboard_io_lock
            .lock()
            .map_err(|_| ClipboardError::LockPoisoned)?;
        let files_sha = compute_file_list_signature(paths);
        if suppress_echo {
            if let Some(extra) = extra_echo_sha
                && extra != files_sha
            {
                self.record_echo_suppression(extra, now_ms, echo_window_ms)?;
            }
            self.record_echo_suppression(&files_sha, now_ms, echo_window_ms)?;
        }
        self.backend.write_files_with_origin(paths, origin)?;
        if suppress_echo {
            self.record_self_write_token_locked(&files_sha)?;
        } else {
            self.clear_self_write_and_shield_locked()?;
        }
        Ok(files_sha)
    }

    fn write_text_serialized(
        &self,
        text: &str,
        suppress_echo: bool,
        origin: ClipboardWriteOrigin,
        extra_echo_sha: Option<&str>,
        now_ms: i64,
    ) -> ClipboardResult<String> {
        let echo_window_ms = self
            .settings
            .read()
            .map_err(|_| ClipboardError::LockPoisoned)?
            .echo_window_ms;
        let _io_guard = self
            .clipboard_io_lock
            .lock()
            .map_err(|_| ClipboardError::LockPoisoned)?;
        let write_sha = sha256_hex(text.as_bytes());
        if suppress_echo {
            if let Some(extra) = extra_echo_sha
                && extra != write_sha
            {
                self.record_echo_suppression(extra, now_ms, echo_window_ms)?;
            }
            self.record_echo_suppression(&write_sha, now_ms, echo_window_ms)?;
        }
        self.backend.write_text_with_origin(text, origin)?;
        if suppress_echo {
            self.record_self_write_token_locked(&write_sha)?;
        } else {
            self.clear_self_write_and_shield_locked()?;
        }
        Ok(write_sha)
    }

    fn write_image_serialized(
        &self,
        png_bytes: &[u8],
        suppress_echo: bool,
        origin: ClipboardWriteOrigin,
        extra_echo_sha: Option<&str>,
        now_ms: i64,
    ) -> ClipboardResult<String> {
        let echo_window_ms = self
            .settings
            .read()
            .map_err(|_| ClipboardError::LockPoisoned)?
            .echo_window_ms;
        let pixel_window_ms = echo_window_ms.max(DEFAULT_IMAGE_PIXEL_ECHO_WINDOW_MS);
        let pixel_digest = if suppress_echo {
            compute_image_pixel_digest(png_bytes)
        } else {
            None
        };
        let _io_guard = self
            .clipboard_io_lock
            .lock()
            .map_err(|_| ClipboardError::LockPoisoned)?;
        let png_sha = sha256_hex(png_bytes);
        if suppress_echo {
            if let Some(extra) = extra_echo_sha
                && extra != png_sha
            {
                self.record_echo_suppression(extra, now_ms, echo_window_ms)?;
            }
            self.record_echo_suppression(&png_sha, now_ms, echo_window_ms)?;
            if let Some(ref px) = pixel_digest {
                self.record_echo_suppression(px, now_ms, pixel_window_ms)?;
            }
        }
        self.backend.write_image_png_with_origin(png_bytes, origin)?;
        if suppress_echo {
            self.record_self_write_token_locked(&png_sha)?;
        } else {
            self.clear_self_write_and_shield_locked()?;
        }
        Ok(png_sha)
    }

    fn record_self_write_token_locked(&self, sha256: &str) -> ClipboardResult<()> {
        if let Ok(after_token) = self.backend.change_token() {
            let mut self_write = self
                .last_self_write
                .lock()
                .map_err(|_| ClipboardError::LockPoisoned)?;
            *self_write = Some((after_token, sha256.to_string()));
        }
        let mut protected = self
            .last_protected_token
            .lock()
            .map_err(|_| ClipboardError::LockPoisoned)?;
        *protected = None;
        Ok(())
    }

    fn clear_self_write_and_shield_locked(&self) -> ClipboardResult<()> {
        let mut self_write = self
            .last_self_write
            .lock()
            .map_err(|_| ClipboardError::LockPoisoned)?;
        *self_write = None;
        let mut protected = self
            .last_protected_token
            .lock()
            .map_err(|_| ClipboardError::LockPoisoned)?;
        *protected = None;
        Ok(())
    }

    fn is_privacy_shield_active_locked(
        &self,
        current_token: u64,
        now_ms: i64,
    ) -> ClipboardResult<bool> {
        if self.backend.has_concealed_marker()? {
            return Ok(true);
        }
        let mut protected = self
            .last_protected_token
            .lock()
            .map_err(|_| ClipboardError::LockPoisoned)?;
        if let Some((prot_token, observed_ms)) = *protected {
            if prot_token == current_token
                && now_ms.saturating_sub(observed_ms) <= DEFAULT_PRIVACY_SHIELD_WINDOW_MS
            {
                return Ok(true);
            }
            *protected = None;
        }
        Ok(false)
    }

    /// Registers a remote sync write in [`EchoGuard`] for Phase 2 sync integration.
    pub fn record_remote_write(&self, sha256: &str, now_ms: i64) -> ClipboardResult<()> {
        let echo_window_ms = self
            .settings
            .read()
            .map_err(|_| ClipboardError::LockPoisoned)?
            .echo_window_ms;
        self.record_echo_suppression(sha256, now_ms, echo_window_ms)
    }

    /// Upserts a replicated remote protocol [`ClipItem`] into local SQLite storage without
    /// downloading full image bytes, materializes any inline remote thumbnail to disk for
    /// zero-Base64 `asset://` display, then applies retention pruning.
    pub fn upsert_remote_item(&self, item: &ClipItem) -> ClipboardResult<StoredClipItem> {
        if item.kind == ClipKind::Image
            && let Some(ref raw_thumb) = item.thumb_webp_b64
        {
            let _ = self
                .blob_store
                .store_remote_thumbnail(&item.sha256, raw_thumb);
        }
        let runtime = self
            .settings
            .read()
            .map_err(|_| ClipboardError::LockPoisoned)?
            .clone();
        let now_ms = now_epoch_ms().max(item.created_at_ms);
        let (stored, orphaned_paths) = {
            let mut store = self
                .store
                .lock()
                .map_err(|_| ClipboardError::LockPoisoned)?;
            let stored = store.upsert_remote_item(item)?;
            let prune = store.prune_retention(runtime.max_unpinned_items, 0, now_ms)?;
            (stored, prune.orphaned_blob_paths)
        };
        if !orphaned_paths.is_empty() {
            let _ = self.blob_store.delete_orphaned_paths(&orphaned_paths);
        }
        Ok(stored)
    }

    /// Attaches a lazily fetched local blob path and dimensions to an existing entry.
    pub fn attach_blob(
        &self,
        id: &str,
        blob_path: &str,
        image_width: Option<u32>,
        image_height: Option<u32>,
    ) -> ClipboardResult<Option<StoredClipItem>> {
        let store = self
            .store
            .lock()
            .map_err(|_| ClipboardError::LockPoisoned)?;
        store.attach_blob(id, blob_path, image_width, image_height)
    }

    /// Stores lazily fetched remote image bytes in the local [`BlobStore`] and attaches
    /// the resulting disk path and dimensions to entry `id`.
    pub fn attach_remote_image_bytes(
        &self,
        id: &str,
        bytes: &[u8],
        preferred_mime: Option<&str>,
    ) -> ClipboardResult<StoredClipItem> {
        let asset = self.blob_store.store_image_bytes(bytes, preferred_mime)?;
        let echo_window_ms = self
            .settings
            .read()
            .map_err(|_| ClipboardError::LockPoisoned)?
            .echo_window_ms
            .max(DEFAULT_IMAGE_PIXEL_ECHO_WINDOW_MS);
        let _ = self.record_echo_suppression(&asset.pixel_digest, now_epoch_ms(), echo_window_ms);
        let blob_path_str = asset.blob_path.to_string_lossy().into_owned();
        let attached = {
            let store = self
                .store
                .lock()
                .map_err(|_| ClipboardError::LockPoisoned)?;
            store.attach_blob(id, &blob_path_str, Some(asset.width), Some(asset.height))?
        };
        match attached {
            Some(item) => Ok(item),
            None => {
                let is_referenced = {
                    let store = self
                        .store
                        .lock()
                        .map_err(|_| ClipboardError::LockPoisoned)?;
                    store.is_blob_path_referenced(&blob_path_str)?
                };
                if !is_referenced {
                    let _ = self.blob_store.delete_blob_and_thumb(&asset.blob_path);
                }
                Err(ClipboardError::NotFound(id.to_string()))
            }
        }
    }

    /// Updates the local device ID stamped onto newly captured items.
    pub fn update_device_id(&self, device_id: impl Into<String>) -> ClipboardResult<()> {
        let trimmed = device_id.into();
        let trimmed = trimmed.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        let mut settings = self
            .settings
            .write()
            .map_err(|_| ClipboardError::LockPoisoned)?;
        settings.device_id = trimmed.to_string();
        Ok(())
    }

    /// Returns the configured local device ID.
    pub fn device_id(&self) -> ClipboardResult<String> {
        Ok(self
            .settings
            .read()
            .map_err(|_| ClipboardError::LockPoisoned)?
            .device_id
            .clone())
    }

    /// Returns the configured local device platform.
    pub fn platform(&self) -> ClipboardResult<DevicePlatform> {
        Ok(self
            .settings
            .read()
            .map_err(|_| ClipboardError::LockPoisoned)?
            .platform)
    }

    /// Returns the existing on-disk thumbnail file path for `sha256`, if present.
    pub fn resolve_thumbnail_path(&self, sha256: &str) -> Option<PathBuf> {
        self.blob_store.resolve_thumbnail_path(sha256)
    }

    /// Lists stored clipboard entries using the given query filter.
    pub fn list_items(&self, query: &ClipListQuery) -> ClipboardResult<Vec<StoredClipItem>> {
        let store = self
            .store
            .lock()
            .map_err(|_| ClipboardError::LockPoisoned)?;
        store.list(query)
    }

    /// Searches across ALL stored clipboard entries using the SQLite FTS5 trigram index
    /// and returns lightweight candidate rows without loading thumbnails or full 64 KiB bodies.
    pub fn search_candidates(
        &self,
        query: &str,
        pinned_only: bool,
        candidate_limit: usize,
    ) -> ClipboardResult<ClipSearchCandidates> {
        let store = self
            .store
            .lock()
            .map_err(|_| ClipboardError::LockPoisoned)?;
        store.search_candidates(query, pinned_only, candidate_limit)
    }

    /// Batch-hydrates full stored clipboard items by ID (used after ranking and slicing).
    pub fn get_items_by_ids(&self, ids: &[&str]) -> ClipboardResult<Vec<StoredClipItem>> {
        let store = self
            .store
            .lock()
            .map_err(|_| ClipboardError::LockPoisoned)?;
        store.get_by_ids(ids)
    }

    /// Batch-fetches `inline_text` only for FTS5 matches whose hit occurred beyond `preview_text`.
    pub fn get_inline_texts_by_ids(&self, ids: &[&str]) -> ClipboardResult<Vec<(String, String)>> {
        let store = self
            .store
            .lock()
            .map_err(|_| ClipboardError::LockPoisoned)?;
        store.get_inline_texts_by_ids(ids)
    }

    /// Fetches a single clipboard entry by ID.
    pub fn get_item(&self, id: &str) -> ClipboardResult<Option<StoredClipItem>> {
        let store = self
            .store
            .lock()
            .map_err(|_| ClipboardError::LockPoisoned)?;
        store.get_by_id(id)
    }

    /// Toggles the pinned status of an entry.
    pub fn toggle_pin(&self, id: &str) -> ClipboardResult<Option<StoredClipItem>> {
        let store = self
            .store
            .lock()
            .map_err(|_| ClipboardError::LockPoisoned)?;
        store.toggle_pin(id)
    }

    /// Deletes a single entry by ID and immediately cleans up any orphaned disk blob and thumbnail.
    pub fn delete_item(&self, id: &str) -> ClipboardResult<bool> {
        let outcome = {
            let store = self
                .store
                .lock()
                .map_err(|_| ClipboardError::LockPoisoned)?;
            store.delete(id)?
        };
        let Some(outcome) = outcome else {
            return Ok(false);
        };
        if let Some(blob_path) = outcome.orphaned_blob_path {
            let _ = self.blob_store.delete_blob_and_thumb(Path::new(&blob_path));
        }
        Ok(true)
    }

    /// Clears all unpinned entries and deletes their orphaned disk blobs and thumbnails.
    pub fn clear_unpinned(&self) -> ClipboardResult<usize> {
        let outcome = {
            let mut store = self
                .store
                .lock()
                .map_err(|_| ClipboardError::LockPoisoned)?;
            store.clear_unpinned()?
        };
        if !outcome.orphaned_blob_paths.is_empty() {
            let _ = self
                .blob_store
                .delete_orphaned_paths(&outcome.orphaned_blob_paths);
        }
        Ok(outcome.removed_count)
    }

    /// Runs retention pruning using the service's configured limits and collects orphaned blobs.
    pub fn prune_retention(&self) -> ClipboardResult<PruneOutcome> {
        let runtime = self
            .settings
            .read()
            .map_err(|_| ClipboardError::LockPoisoned)?
            .clone();
        self.prune_retention_with(
            runtime.max_unpinned_items,
            runtime.retention_days,
            now_epoch_ms(),
        )
    }

    /// Runs retention pruning with explicit limits and timestamp, deleting orphaned blobs on disk.
    pub fn prune_retention_with(
        &self,
        max_unpinned: usize,
        retention_days: u32,
        now_ms: i64,
    ) -> ClipboardResult<PruneOutcome> {
        let outcome = {
            let mut store = self
                .store
                .lock()
                .map_err(|_| ClipboardError::LockPoisoned)?;
            store.prune_retention(max_unpinned, retention_days, now_ms)?
        };
        if !outcome.orphaned_blob_paths.is_empty() {
            let _ = self
                .blob_store
                .delete_orphaned_paths(&outcome.orphaned_blob_paths);
        }
        Ok(outcome)
    }

    /// Sweeps `blobs/` and `thumbs/` against SQLite references and removes unreferenced files.
    pub fn garbage_collect_blobs(&self) -> ClipboardResult<GcReport> {
        let (referenced_paths, referenced_hashes) = {
            let store = self
                .store
                .lock()
                .map_err(|_| ClipboardError::LockPoisoned)?;
            store.referenced_blobs()?
        };
        self.blob_store
            .garbage_collect(&referenced_paths, &referenced_hashes)
    }

    /// Returns total stored clipboard entries.
    pub fn count_items(&self) -> ClipboardResult<usize> {
        let store = self
            .store
            .lock()
            .map_err(|_| ClipboardError::LockPoisoned)?;
        store.count()
    }

    /// Returns total pinned clipboard entries.
    pub fn count_pinned_items(&self) -> ClipboardResult<usize> {
        let store = self
            .store
            .lock()
            .map_err(|_| ClipboardError::LockPoisoned)?;
        store.count_pinned()
    }

    /// Updates user-configured additional denylist entries (preserving built-in defaults).
    pub fn set_denylist<I, S>(&self, entries: I) -> ClipboardResult<()>
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let mut privacy = self
            .privacy
            .write()
            .map_err(|_| ClipboardError::LockPoisoned)?;
        privacy.set_denylist(entries);
        Ok(())
    }

    /// Replaces the entire active denylist (used when syncing with Settings UI denylist list).
    pub fn replace_denylist<I, S>(&self, entries: I) -> ClipboardResult<()>
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let mut privacy = self
            .privacy
            .write()
            .map_err(|_| ClipboardError::LockPoisoned)?;
        privacy.replace_denylist(entries);
        Ok(())
    }

    /// Restores built-in password-manager denylist defaults.
    pub fn restore_default_denylist(&self) -> ClipboardResult<()> {
        let mut privacy = self
            .privacy
            .write()
            .map_err(|_| ClipboardError::LockPoisoned)?;
        privacy.restore_defaults();
        Ok(())
    }

    /// Returns the currently active application denylist entries.
    pub fn effective_denylist(&self) -> ClipboardResult<Vec<String>> {
        let privacy = self
            .privacy
            .read()
            .map_err(|_| ClipboardError::LockPoisoned)?;
        Ok(privacy.effective_denylist())
    }

    /// Updates retention limits dynamically (for example when user edits Settings).
    pub fn update_retention(
        &self,
        max_unpinned_items: usize,
        retention_days: u32,
    ) -> ClipboardResult<()> {
        let mut settings = self
            .settings
            .write()
            .map_err(|_| ClipboardError::LockPoisoned)?;
        settings.max_unpinned_items = max_unpinned_items;
        settings.retention_days = retention_days;
        Ok(())
    }

    /// Returns the configured polling interval for background watching.
    pub fn poll_interval(&self) -> ClipboardResult<Duration> {
        Ok(self
            .settings
            .read()
            .map_err(|_| ClipboardError::LockPoisoned)?
            .poll_interval)
    }

    /// Returns a reference to the underlying content-addressed [`BlobStore`].
    pub fn blob_store(&self) -> &BlobStore {
        &self.blob_store
    }

    fn record_echo_suppression(
        &self,
        sha256: &str,
        now_ms: i64,
        window_ms: i64,
    ) -> ClipboardResult<()> {
        let mut guard = self
            .echo_guard
            .lock()
            .map_err(|_| ClipboardError::LockPoisoned)?;
        guard.record_remote_write(sha256, now_ms, window_ms);
        Ok(())
    }

    fn is_echo_suppressed(&self, sha256: &str, now_ms: i64) -> ClipboardResult<bool> {
        let guard = self
            .echo_guard
            .lock()
            .map_err(|_| ClipboardError::LockPoisoned)?;
        Ok(guard.should_suppress(sha256, now_ms))
    }

    fn record_recent_local_image_pixel(
        &self,
        pixel_digest: &str,
        now_ms: i64,
        window_ms: i64,
    ) -> ClipboardResult<()> {
        let mut guard = self
            .recent_local_image_pixels
            .lock()
            .map_err(|_| ClipboardError::LockPoisoned)?;
        guard.record_remote_write(pixel_digest, now_ms, window_ms);
        Ok(())
    }

    fn is_recent_local_image_pixel(&self, pixel_digest: &str, now_ms: i64) -> ClipboardResult<bool> {
        let guard = self
            .recent_local_image_pixels
            .lock()
            .map_err(|_| ClipboardError::LockPoisoned)?;
        Ok(guard.should_suppress(pixel_digest, now_ms))
    }
}

/// Low-power cooperative background watcher invoking a callback whenever an item is captured.
///
/// On Windows with [`crate::WindowsClipboardBackend`], uses native `AddClipboardFormatListener`
/// (`WM_CLIPBOARDUPDATE`) on a dedicated hidden message-only window (`HWND_MESSAGE`) for
/// 0 idle wakeups/sec and sub-10ms capture latency, falling back cleanly to cooperative polling
/// if listener creation is unavailable. On macOS and mock backends, polls `change_token()` at
/// [`DEFAULT_POLL_INTERVAL`] (750ms => `< 1.5` idle wakeups/sec).
pub struct ClipboardWatcher {
    shutdown: Arc<AtomicBool>,
    wake_pair: Arc<(Mutex<bool>, Condvar)>,
    #[cfg(target_os = "windows")]
    win32_hwnd: Arc<std::sync::atomic::AtomicUsize>,
    handle: Option<JoinHandle<()>>,
}

impl ClipboardWatcher {
    /// Starts the background clipboard watcher with `poll_interval` and `on_captured` hook.
    ///
    /// Use [`DEFAULT_POLL_INTERVAL`] (750ms) in production to stay below 1.5 idle wakeups/sec
    /// on polling platforms; Windows native backends automatically switch to event-driven
    /// `WM_CLIPBOARDUPDATE` notifications.
    pub fn start<F>(
        service: Arc<ClipboardService>,
        poll_interval: Duration,
        on_captured: F,
    ) -> ClipboardResult<Self>
    where
        F: Fn(StoredClipItem) + Send + 'static,
    {
        let interval = if poll_interval.is_zero() {
            Duration::from_millis(10)
        } else {
            poll_interval
        };

        let shutdown = Arc::new(AtomicBool::new(false));
        let wake_pair = Arc::new((Mutex::new(false), Condvar::new()));
        #[cfg(target_os = "windows")]
        let win32_hwnd = Arc::new(std::sync::atomic::AtomicUsize::new(0));

        let thread_shutdown = Arc::clone(&shutdown);
        let thread_wake = Arc::clone(&wake_pair);
        #[cfg(target_os = "windows")]
        let thread_hwnd = Arc::clone(&win32_hwnd);

        let handle = thread::Builder::new()
            .name("palex-clipboard-watcher".to_string())
            .spawn(move || {
                #[cfg(target_os = "windows")]
                {
                    let on_captured: std::rc::Rc<dyn Fn(StoredClipItem)> =
                        std::rc::Rc::new(on_captured);
                    if service.supports_os_change_events() {
                        let handled = win32_listener::run_event_loop(
                            Arc::clone(&service),
                            std::rc::Rc::clone(&on_captured),
                            Arc::clone(&thread_shutdown),
                            Arc::clone(&thread_hwnd),
                        );
                        if handled || thread_shutdown.load(Ordering::Acquire) {
                            return;
                        }
                    }
                    run_polling_loop(
                        &service,
                        on_captured.as_ref(),
                        &thread_shutdown,
                        &thread_wake,
                        interval,
                    );
                }

                #[cfg(not(target_os = "windows"))]
                run_polling_loop(&service, &on_captured, &thread_shutdown, &thread_wake, interval);
            })?;

        Ok(Self {
            shutdown,
            wake_pair,
            #[cfg(target_os = "windows")]
            win32_hwnd,
            handle: Some(handle),
        })
    }

    /// Signals cooperative shutdown and waits for the background watcher thread to exit.
    pub fn stop(mut self) {
        self.stop_inner();
    }

    /// Returns true if shutdown has been requested.
    pub fn is_stopped(&self) -> bool {
        self.shutdown.load(Ordering::Acquire)
    }

    fn stop_inner(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        #[cfg(target_os = "windows")]
        {
            win32_listener::signal_shutdown(&self.win32_hwnd);
        }
        let (lock, cvar) = &*self.wake_pair;
        if let Ok(mut stopped) = lock.lock() {
            *stopped = true;
            cvar.notify_all();
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// Adaptive polling state machine that achieves `<100ms` average capture latency
/// (`150ms` interval) during active user input or right after a copy, while backing off
/// to `1500ms..3000ms` (`0.33-0.67` wakeups/s, well under the `1.5/s` idle power budget)
/// when the system is idle.
#[derive(Debug, Clone)]
pub struct AdaptivePollSchedule {
    base_interval: Duration,
    last_activity_at: Instant,
}

impl AdaptivePollSchedule {
    /// Creates an adaptive schedule anchored to `base_interval`.
    ///
    /// Fast test intervals (`< 100ms`) bypass backoff and remain fixed at `base_interval`.
    pub fn new(base_interval: Duration, now: Instant) -> Self {
        Self {
            base_interval,
            last_activity_at: now,
        }
    }

    /// Records a clipboard change or explicit user activity burst.
    pub fn note_activity(&mut self, now: Instant) {
        self.last_activity_at = now;
    }

    /// Computes the next sleep duration given the current instant and optional OS HID idle time.
    pub fn next_interval(&self, now: Instant, os_hid_idle_secs: Option<f64>) -> Duration {
        // Keep short test intervals deterministic and fast.
        if self.base_interval < Duration::from_millis(100) {
            return self.base_interval;
        }

        let since_clip_secs = now
            .saturating_duration_since(self.last_activity_at)
            .as_secs_f64();
        let effective_idle_secs = match os_hid_idle_secs {
            Some(hid) if hid.is_finite() && hid >= 0.0 => since_clip_secs.min(hid),
            _ => since_clip_secs,
        };

        if effective_idle_secs < 3.0 {
            ACTIVE_POLL_INTERVAL.min(self.base_interval)
        } else if effective_idle_secs < 15.0 {
            WARM_POLL_INTERVAL.min(self.base_interval)
        } else if effective_idle_secs < 60.0 {
            IDLE_POLL_INTERVAL.max(self.base_interval)
        } else {
            DEEP_IDLE_POLL_INTERVAL.max(self.base_interval)
        }
    }
}

#[cfg(target_os = "macos")]
fn query_os_hid_idle_secs() -> Option<f64> {
    // kCGEventSourceStateCombinedSessionState = 0, kCGAnyInputEventType = ~0u32.
    const CG_EVENT_SOURCE_STATE_COMBINED_SESSION: i32 = 0;
    const CG_ANY_INPUT_EVENT_TYPE: u32 = u32::MAX;

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGEventSourceSecondsSinceLastEventType(state_id: i32, event_type: u32) -> f64;
    }

    // SAFETY: Read-only CoreGraphics query for elapsed HID idle seconds; requires no
    // Accessibility permission and returns a plain `f64`.
    let secs = unsafe {
        CGEventSourceSecondsSinceLastEventType(
            CG_EVENT_SOURCE_STATE_COMBINED_SESSION,
            CG_ANY_INPUT_EVENT_TYPE,
        )
    };
    (secs.is_finite() && secs >= 0.0).then_some(secs)
}

#[cfg(not(target_os = "macos"))]
fn query_os_hid_idle_secs() -> Option<f64> {
    None
}

fn run_polling_loop<F>(
    service: &ClipboardService,
    on_captured: &F,
    shutdown: &AtomicBool,
    wake_pair: &(Mutex<bool>, Condvar),
    interval: Duration,
) where
    F: Fn(StoredClipItem) + ?Sized,
{
    let mut schedule = AdaptivePollSchedule::new(interval, Instant::now());

    while !shutdown.load(Ordering::Acquire) {
        let now = Instant::now();
        match service.poll_once() {
            Ok(CaptureOutcome::Captured(item)) => {
                schedule.note_activity(now);
                on_captured(*item);
            }
            Ok(CaptureOutcome::SuppressedEcho { .. } | CaptureOutcome::IgnoredPrivacy { .. }) => {
                schedule.note_activity(now);
            }
            Ok(CaptureOutcome::Unchanged | CaptureOutcome::Empty) | Err(_) => {}
        }

        let sleep_dur = schedule.next_interval(Instant::now(), query_os_hid_idle_secs());
        let (lock, cvar) = wake_pair;
        let Ok(guard) = lock.lock() else {
            break;
        };
        if *guard || shutdown.load(Ordering::Acquire) {
            break;
        }
        let _ = cvar.wait_timeout(guard, sleep_dur);
    }
}

#[cfg(target_os = "windows")]
mod win32_listener {
    use std::cell::RefCell;
    use std::ptr;
    use std::rc::Rc;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

    use windows_sys::Win32::Foundation::{FALSE, HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::System::DataExchange::{
        AddClipboardFormatListener, RemoveClipboardFormatListener,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
        HWND_MESSAGE, KillTimer, MSG, PostMessageW, PostQuitMessage, RegisterClassExW, SetTimer,
        TranslateMessage, UnregisterClassW, WM_CLIPBOARDUPDATE, WM_CLOSE, WM_DESTROY, WM_TIMER,
        WNDCLASSEXW,
    };

    use crate::os_clipboard::encode_utf16_nul_terminated;
    use crate::store::StoredClipItem;
    use crate::watcher::{CaptureOutcome, ClipboardService};

    const RETRY_TIMER_ID: usize = 1;
    const RETRY_DELAY_MS: u32 = 60;
    static NEXT_CLASS_SEQ: AtomicU64 = AtomicU64::new(1);

    struct ListenerContext {
        service: Arc<ClipboardService>,
        on_captured: Rc<dyn Fn(StoredClipItem)>,
        shutdown: Arc<AtomicBool>,
    }

    thread_local! {
        static ACTIVE_CTX: RefCell<Option<ListenerContext>> = const { RefCell::new(None) };
    }

    struct CtxGuard;
    impl Drop for CtxGuard {
        fn drop(&mut self) {
            ACTIVE_CTX.with(|cell| {
                *cell.borrow_mut() = None;
            });
        }
    }

    pub fn signal_shutdown(hwnd_slot: &AtomicUsize) {
        let raw = hwnd_slot.load(Ordering::Acquire);
        if raw != 0 {
            let hwnd = raw as HWND;
            // SAFETY: Posting WM_CLOSE to a live HWND_MESSAGE window is thread-safe and wakes
            // the blocking GetMessageW loop immediately.
            unsafe {
                let _ = PostMessageW(hwnd, WM_CLOSE, 0, 0);
            }
        }
    }

    /// Runs a zero-idle-wakeup Win32 `WM_CLIPBOARDUPDATE` message loop on the current thread.
    ///
    /// Returns `true` if the native listener ran cleanly until shutdown, or `false` if window
    /// or listener initialization failed and the caller should fall back to timer polling.
    pub fn run_event_loop(
        service: Arc<ClipboardService>,
        on_captured: Rc<dyn Fn(StoredClipItem)>,
        shutdown: Arc<AtomicBool>,
        hwnd_slot: Arc<AtomicUsize>,
    ) -> bool {
        if shutdown.load(Ordering::Acquire) {
            return true;
        }

        // SAFETY: `GetModuleHandleW(null)` retrieves the current executable's HINSTANCE.
        let hinstance = unsafe { GetModuleHandleW(ptr::null()) };
        let seq = NEXT_CLASS_SEQ.fetch_add(1, Ordering::Relaxed);
        let class_name_str = format!("PalexClipboardListener_{}_{}", std::process::id(), seq);
        let class_name = encode_utf16_nul_terminated(&class_name_str);
        let title = encode_utf16_nul_terminated("PalexClipboardListener");

        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: ptr::null_mut(),
            hCursor: ptr::null_mut(),
            hbrBackground: ptr::null_mut(),
            lpszMenuName: ptr::null(),
            lpszClassName: class_name.as_ptr(),
            hIconSm: ptr::null_mut(),
        };

        // SAFETY: `wc` is fully initialized and `class_name` stays alive until UnregisterClassW.
        let atom = unsafe { RegisterClassExW(&wc) };
        if atom == 0 {
            return false;
        }

        // SAFETY: Creates a hidden message-only window (`HWND_MESSAGE`) owned by this thread.
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class_name.as_ptr(),
                title.as_ptr(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                ptr::null_mut(),
                hinstance,
                ptr::null(),
            )
        };
        if hwnd.is_null() {
            unsafe {
                let _ = UnregisterClassW(class_name.as_ptr(), hinstance);
            }
            return false;
        }

        // SAFETY: `hwnd` is a valid message-only window created on this thread.
        if unsafe { AddClipboardFormatListener(hwnd) } == FALSE {
            unsafe {
                let _ = DestroyWindow(hwnd);
                let _ = UnregisterClassW(class_name.as_ptr(), hinstance);
            }
            return false;
        }

        ACTIVE_CTX.with(|cell| {
            *cell.borrow_mut() = Some(ListenerContext {
                service,
                on_captured,
                shutdown: Arc::clone(&shutdown),
            });
        });
        let _ctx_guard = CtxGuard;

        hwnd_slot.store(hwnd as usize, Ordering::Release);
        if shutdown.load(Ordering::Acquire) {
            signal_shutdown(&hwnd_slot);
        }

        let mut msg: MSG = unsafe { std::mem::zeroed() };
        loop {
            // SAFETY: Standard Win32 blocking message pump; returns 0 on WM_QUIT, -1 on error.
            let res = unsafe { GetMessageW(&mut msg, ptr::null_mut(), 0, 0) };
            if res <= 0 {
                break;
            }
            unsafe {
                let _ = TranslateMessage(&msg);
                let _ = DispatchMessageW(&msg);
            }
        }

        hwnd_slot.store(0, Ordering::Release);
        // SAFETY: Unregisters the unique window class after the window has been destroyed.
        unsafe {
            let _ = UnregisterClassW(class_name.as_ptr(), hinstance);
        }
        true
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_CLIPBOARDUPDATE => {
                handle_clipboard_event(hwnd, true);
                0
            }
            WM_TIMER if wparam == RETRY_TIMER_ID => {
                // SAFETY: Cancels the one-shot retry timer so idle wakeups stay at 0/sec.
                unsafe {
                    let _ = KillTimer(hwnd, RETRY_TIMER_ID);
                }
                handle_clipboard_event(hwnd, false);
                0
            }
            WM_CLOSE => {
                // SAFETY: Destroys our message-only window, triggering WM_DESTROY -> PostQuitMessage.
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                0
            }
            WM_DESTROY => {
                // SAFETY: Unregisters clipboard notifications and terminates this thread's pump.
                unsafe {
                    let _ = KillTimer(hwnd, RETRY_TIMER_ID);
                    let _ = RemoveClipboardFormatListener(hwnd);
                    PostQuitMessage(0);
                }
                0
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    fn handle_clipboard_event(hwnd: HWND, allow_retry: bool) {
        let maybe_ctx = ACTIVE_CTX.with(|cell| {
            let borrow = cell.borrow();
            borrow.as_ref().map(|ctx| {
                (
                    Arc::clone(&ctx.service),
                    Rc::clone(&ctx.on_captured),
                    Arc::clone(&ctx.shutdown),
                )
            })
        });
        let Some((service, on_captured, shutdown)) = maybe_ctx else {
            return;
        };
        if shutdown.load(Ordering::Acquire) {
            return;
        }
        let mut schedule_retry = false;
        match service.poll_once() {
            Ok(CaptureOutcome::Captured(item)) => {
                on_captured(*item);
            }
            Ok(_) => {}
            Err(_) if allow_retry => {
                // Another app briefly held OpenClipboard during WM_CLIPBOARDUPDATE; retry once.
                schedule_retry = true;
            }
            Err(_) => {}
        }
        if schedule_retry {
            // SAFETY: Arms a single one-shot timer on our message-only window.
            unsafe {
                let _ = SetTimer(hwnd, RETRY_TIMER_ID, RETRY_DELAY_MS, None);
            }
        }
    }
}

impl Drop for ClipboardWatcher {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

/// Returns current Unix epoch time in milliseconds.
pub fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

fn compute_file_list_signature(paths: &[PathBuf]) -> String {
    let mut material = String::from("palex-files-v1");
    for path in paths {
        material.push('\0');
        material.push_str(&path.to_string_lossy());
        if let Ok(meta) = std::fs::metadata(path) {
            material.push(':');
            material.push_str(&meta.len().to_string());
        }
    }
    sha256_hex(material.as_bytes())
}

fn guess_mime_from_filename(name: &str) -> &'static str {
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
        "svg" => "image/svg+xml",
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

#[cfg(test)]
mod pixel_echo_tests {
    use std::io::Cursor;

    use image::{DynamicImage, ImageFormat, Rgba, RgbaImage};
    use palex_protocol::{ClipItem, ClipKind, DevicePlatform};

    use super::*;
    use crate::os_clipboard::MemoryClipboardBackend;

    fn make_test_image(seed: u8) -> DynamicImage {
        let mut img = RgbaImage::new(24, 16);
        for (x, y, px) in img.enumerate_pixels_mut() {
            *px = Rgba([
                seed.wrapping_add((x * 9) as u8),
                seed.wrapping_add((y * 13) as u8),
                seed.wrapping_add(((x + y) * 5) as u8),
                255,
            ]);
        }
        DynamicImage::ImageRgba8(img)
    }

    fn encode_image(img: &DynamicImage, fmt: ImageFormat) -> Vec<u8> {
        let mut buf = Vec::new();
        img.write_to(&mut Cursor::new(&mut buf), fmt)
            .expect("encode image");
        buf
    }

    #[test]
    fn pixel_echo_guard_suppresses_markerless_bmp_or_tiff_transcoded_remote_image() {
        let dir = tempfile::tempdir().expect("tempdir");
        let backend = Arc::new(MemoryClipboardBackend::new());
        let service = ClipboardService::new(
            ClipboardConfig::new(dir.path(), "mac-1"),
            Arc::clone(&backend) as Arc<dyn ClipboardBackend>,
        )
        .expect("service");

        let img = make_test_image(42);
        let png_bytes = encode_image(&img, ImageFormat::Png);
        let tiff_bytes = encode_image(&img, ImageFormat::Tiff);
        assert_ne!(sha256_hex(&png_bytes), sha256_hex(&tiff_bytes));

        let remote_item = ClipItem {
            id: "remote-img-1".to_string(),
            seq: 1,
            origin_device_id: "win-1".to_string(),
            origin_platform: DevicePlatform::Windows,
            created_at_ms: 10_000,
            kind: ClipKind::Image,
            mime: "image/png".to_string(),
            sha256: sha256_hex(&png_bytes),
            byte_size: png_bytes.len() as u64,
            inline_text: None,
            thumb_webp_b64: None,
            blob_sha256: Some(sha256_hex(&png_bytes)),
            ttl_expires_at_ms: 99_999,
            deleted: false,
        };
        service
            .upsert_remote_item(&remote_item)
            .expect("upsert remote");
        service
            .attach_remote_image_bytes("remote-img-1", &png_bytes, Some("image/png"))
            .expect("attach remote image");

        // Replace local clipboard with remote PNG (arms byte + pixel EchoGuard).
        let replaced = service
            .apply_remote_image_to_clipboard_at("remote-img-1", None, 20_000)
            .expect("apply remote image");
        assert!(matches!(replaced, RemoteReplaceOutcome::Replaced { .. }));

        // Simulate external remote-desktop tool (e.g. UU Remote) overwriting clipboard with
        // a markerless transcoded TIFF carrying identical pixels but a different byte hash.
        backend.push_image(
            tiff_bytes,
            "image/tiff",
            Vec::new(),
            Some("UURemoteServer".to_string()),
            None,
        );

        let outcome = service.poll_once_at(23_000).expect("poll transcoded echo");
        assert!(
            matches!(outcome, CaptureOutcome::SuppressedEcho { .. }),
            "expected pixel-hash EchoGuard to suppress transcoded markerless echo, got {outcome:?}"
        );

        // A genuinely different image of the same dimensions must still be captured normally.
        let other_img = make_test_image(180);
        let other_png = encode_image(&other_img, ImageFormat::Png);
        backend.push_image(
            other_png,
            "image/png",
            Vec::new(),
            Some("Preview".to_string()),
            None,
        );
        let captured = service
            .poll_once_at(24_000)
            .expect("poll distinct image");
        assert!(matches!(captured, CaptureOutcome::Captured(_)));
    }

    #[test]
    fn pixel_echo_guard_suppresses_transcoded_echo_of_recent_local_capture() {
        let dir = tempfile::tempdir().expect("tempdir");
        let backend = Arc::new(MemoryClipboardBackend::new());
        let service = ClipboardService::new(
            ClipboardConfig::new(dir.path(), "win-1"),
            Arc::clone(&backend) as Arc<dyn ClipboardBackend>,
        )
        .expect("service");

        let img = make_test_image(77);
        let png_bytes = encode_image(&img, ImageFormat::Png);
        let tiff_bytes = encode_image(&img, ImageFormat::Tiff);
        assert_ne!(sha256_hex(&png_bytes), sha256_hex(&tiff_bytes));

        backend.push_image(
            png_bytes,
            "image/png",
            Vec::new(),
            Some("chrome.exe".to_string()),
            None,
        );
        let first = service.poll_once_at(50_000).expect("capture initial png");
        assert!(matches!(first, CaptureOutcome::Captured(_)));

        // External tool echoes back the same pixels in TIFF format without Palex markers.
        backend.push_image(
            tiff_bytes,
            "image/tiff",
            Vec::new(),
            Some("GameViewer.exe".to_string()),
            None,
        );
        let second = service.poll_once_at(52_000).expect("poll transcoded bounce");
        assert!(matches!(second, CaptureOutcome::SuppressedEcho { .. }));
    }

    #[test]
    fn file_clipboard_captures_regular_files_without_touching_source_paths_and_suppresses_echo() {
        let dir = tempfile::tempdir().expect("tempdir");
        let user_dir = tempfile::tempdir().expect("user files dir");
        let file_a = user_dir.path().join("notes.txt");
        let sub_dir = user_dir.path().join("nested_folder");
        std::fs::write(&file_a, b"hello quick drop").expect("write sample file");
        std::fs::create_dir_all(&sub_dir).expect("create sample folder");

        let backend = Arc::new(MemoryClipboardBackend::new());
        let service = ClipboardService::new(
            ClipboardConfig::new(dir.path(), "win-1"),
            Arc::clone(&backend) as Arc<dyn ClipboardBackend>,
        )
        .expect("service");

        backend.push_files(
            vec![file_a.clone(), sub_dir.clone()],
            vec!["CF_HDROP".to_string()],
            Some("explorer.exe".to_string()),
            None,
        );
        let outcome = service.poll_once_at(100_000).expect("capture files");
        let CaptureOutcome::Captured(item) = outcome else {
            panic!("expected file capture, got {outcome:?}");
        };
        assert_eq!(item.kind, ClipKind::FileRef);
        assert_eq!(item.mime, FILE_REF_MIME);
        assert!(
            item.blob_path.is_none(),
            "user source file path must NEVER be placed in blob_path"
        );
        let payload = FileRefPayload::from_json(item.inline_text.as_deref().expect("inline json"))
            .expect("valid FileRefPayload");
        assert_eq!(payload.files.len(), 1);
        assert_eq!(payload.files[0].file_name, "notes.txt");
        assert_eq!(
            service.resolve_local_file_ref_paths(&payload.transfer_id),
            vec![file_a.clone()]
        );

        // Copying the entry back to the OS clipboard writes the real file list and suppresses echo.
        service
            .copy_item_to_clipboard_at(&item.id, 101_000)
            .expect("copy files back");
        assert_eq!(backend.written_files(), vec![vec![file_a.clone()]]);
        let echo = service.poll_once_at(101_500).expect("echo poll");
        assert!(matches!(echo, CaptureOutcome::SuppressedEcho { .. }));

        // Deleting the history entry must NEVER delete the user's original source file.
        service.delete_item(&item.id).expect("delete item");
        assert!(file_a.is_file(), "original user file must remain untouched");
    }
}
