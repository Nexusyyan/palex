//! Clipboard service facade and low-power background watcher with EchoGuard integration.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use palex_protocol::{ClipItem, ClipKind, DevicePlatform, EchoGuard, MAX_INLINE_TEXT_BYTES};
use serde::{Deserialize, Serialize};

use crate::blob_store::{BlobStore, DEFAULT_THUMB_LRU_MAX_BYTES, GcReport, sha256_hex};
use crate::error::{ClipboardError, ClipboardResult};
use crate::os_clipboard::{ClipboardBackend, ClipboardPayload, current_platform, default_backend};
use crate::privacy::PrivacyPolicy;
use crate::store::{
    ClipListQuery, ClipboardStore, DEFAULT_PREVIEW_MAX_CHARS, NewClipItem, PruneOutcome,
    StoredClipItem, build_preview_text, truncate_utf8_bytes,
};

/// Default low-power clipboard poll interval (750ms => <= 1.33 idle wakeups/s < 1.5 budget).
pub const DEFAULT_POLL_INTERVAL: Duration = Duration::from_millis(750);

/// Default loop-suppression window (milliseconds) for [`EchoGuard`].
pub const DEFAULT_ECHO_WINDOW_MS: i64 = 2_000;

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
    pub thumb_cache_max_bytes: usize,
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
            thumb_cache_max_bytes: DEFAULT_THUMB_LRU_MAX_BYTES,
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
    echo_guard: Mutex<EchoGuard>,
    last_change_token: Mutex<Option<u64>>,
    settings: RwLock<RuntimeSettings>,
}

impl ClipboardService {
    /// Creates a clipboard service with an explicit [`ClipboardBackend`].
    pub fn new(
        config: ClipboardConfig,
        backend: Arc<dyn ClipboardBackend>,
    ) -> ClipboardResult<Self> {
        let store = ClipboardStore::open(&config.db_path)?;
        let blob_store = BlobStore::with_limits(
            &config.data_dir,
            palex_protocol::MAX_BLOB_BYTES,
            config.thumb_cache_max_bytes,
        )?;

        Ok(Self {
            store: Mutex::new(store),
            blob_store,
            backend,
            privacy: RwLock::new(config.privacy),
            echo_guard: Mutex::new(EchoGuard::default()),
            last_change_token: Mutex::new(None),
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

    /// Seeds the tracked OS change token so pre-existing clipboard contents are not captured on first poll.
    pub fn seed_change_token(&self) -> ClipboardResult<u64> {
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
        let token = self.backend.change_token()?;
        {
            let mut last = self
                .last_change_token
                .lock()
                .map_err(|_| ClipboardError::LockPoisoned)?;
            if *last == Some(token) {
                return Ok(CaptureOutcome::Unchanged);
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
            return Ok(CaptureOutcome::IgnoredPrivacy { reason });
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
                if asset.sha256 != raw_sha256 && self.is_echo_suppressed(&asset.sha256, now_ms)? {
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

        let echo_window_ms = self
            .settings
            .read()
            .map_err(|_| ClipboardError::LockPoisoned)?
            .echo_window_ms;

        match item.kind {
            ClipKind::Text => {
                let text = self.read_full_text(&item)?;
                let write_sha = sha256_hex(text.as_bytes());
                self.record_echo_suppression(&write_sha, now_ms, echo_window_ms)?;
                self.backend.write_text(&text)?;
            }
            ClipKind::Image => {
                let blob_path_str = item.blob_path.as_deref().ok_or_else(|| {
                    ClipboardError::InvalidBlobReference(format!(
                        "image item {} has no blob_path",
                        item.id
                    ))
                })?;
                let png_bytes = self.blob_store.read_blob_as_png(Path::new(blob_path_str))?;
                let png_sha = sha256_hex(&png_bytes);
                self.record_echo_suppression(&png_sha, now_ms, echo_window_ms)?;
                self.backend.write_image_png(&png_bytes)?;
            }
            ClipKind::FileRef => {
                if item.blob_path.is_some() || item.inline_text.is_some() {
                    let text = self.read_full_text(&item)?;
                    let write_sha = sha256_hex(text.as_bytes());
                    self.record_echo_suppression(&write_sha, now_ms, echo_window_ms)?;
                    self.backend.write_text(&text)?;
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
        if suppress_echo {
            let echo_window_ms = self
                .settings
                .read()
                .map_err(|_| ClipboardError::LockPoisoned)?
                .echo_window_ms;
            let sha = sha256_hex(text.as_bytes());
            self.record_echo_suppression(&sha, now_ms, echo_window_ms)?;
        }
        self.backend.write_text(text)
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
    /// downloading full image bytes, then applies retention pruning.
    pub fn upsert_remote_item(&self, item: &ClipItem) -> ClipboardResult<StoredClipItem> {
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

    /// Lists stored clipboard entries using the given query filter.
    pub fn list_items(&self, query: &ClipListQuery) -> ClipboardResult<Vec<StoredClipItem>> {
        let store = self
            .store
            .lock()
            .map_err(|_| ClipboardError::LockPoisoned)?;
        store.list(query)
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
}

/// Low-power cooperative background watcher invoking a callback whenever an item is captured.
pub struct ClipboardWatcher {
    shutdown: Arc<AtomicBool>,
    wake_pair: Arc<(Mutex<bool>, Condvar)>,
    handle: Option<JoinHandle<()>>,
}

impl ClipboardWatcher {
    /// Starts the background polling loop with the given `poll_interval` and `on_captured` hook.
    ///
    /// Use [`DEFAULT_POLL_INTERVAL`] (750ms) in production to stay below 1.5 idle wakeups/sec.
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

        let thread_shutdown = Arc::clone(&shutdown);
        let thread_wake = Arc::clone(&wake_pair);

        let handle = thread::Builder::new()
            .name("palex-clipboard-watcher".to_string())
            .spawn(move || {
                while !thread_shutdown.load(Ordering::Acquire) {
                    if let Ok(CaptureOutcome::Captured(item)) = service.poll_once() {
                        on_captured(*item);
                    }

                    let (lock, cvar) = &*thread_wake;
                    let Ok(guard) = lock.lock() else {
                        break;
                    };
                    if *guard || thread_shutdown.load(Ordering::Acquire) {
                        break;
                    }
                    let _ = cvar.wait_timeout(guard, interval);
                }
            })?;

        Ok(Self {
            shutdown,
            wake_pair,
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
