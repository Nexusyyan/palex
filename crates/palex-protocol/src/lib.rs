//! Shared wire protocol types, privacy rules, and loop suppression for Palex.

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Maximum inline UTF-8 text bytes pushed directly inside a WebSocket event.
pub const MAX_INLINE_TEXT_BYTES: usize = 64 * 1024;

/// Maximum inline WebP thumbnail bytes embedded in an image metadata event.
pub const MAX_INLINE_THUMB_BYTES: usize = 16 * 1024;

/// Default single blob upload cap enforced by relay and desktop clients for clipboard media.
pub const MAX_BLOB_BYTES: u64 = 20 * 1024 * 1024;

/// Maximum single file size permitted when relaying quick file transfers through a private relay (200 MiB).
pub const MAX_RELAY_FILE_BYTES: u64 = 200 * 1024 * 1024;

/// Maximum file entries allowed inside a single file-transfer batch or clipboard file reference.
pub const MAX_FILE_TRANSFER_ITEMS: usize = 64;

/// Maximum UTF-8 character count preserved in a sanitized transfer filename.
pub const MAX_TRANSFER_FILENAME_CHARS: usize = 180;

/// Default WebSocket keepalive heartbeat interval in seconds.
pub const DEFAULT_WS_HEARTBEAT_SECS: u64 = 45;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ProtocolError {
    #[error("inline text exceeds limit ({actual} > {limit} bytes)")]
    InlineTextTooLarge { actual: usize, limit: usize },
    #[error("inline thumbnail exceeds limit ({actual} > {limit} bytes)")]
    ThumbnailTooLarge { actual: usize, limit: usize },
    #[error("blob exceeds limit ({actual} > {limit} bytes)")]
    BlobTooLarge { actual: u64, limit: u64 },
    #[error("missing blob_sha256 for non-inline media item")]
    MissingBlobDigest,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClipKind {
    Text,
    Image,
    FileRef,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DevicePlatform {
    Macos,
    Windows,
    Ios,
    Linux,
}

/// Origin mode describing how a cross-device file transfer or file reference was triggered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileTransferSourceMode {
    /// Explicitly sent via drag-and-drop, palette action, tray picker, or `--send` CLI forwarding.
    #[default]
    ExplicitSend,
    /// Captured from local OS file clipboard and eligible for automatic background pull (small files).
    ClipboardAuto,
    /// Captured from local OS file clipboard above auto-pull cap; metadata only until user pulls.
    ClipboardPull,
}

/// Compact metadata describing a single file inside a [`FileRefPayload`] or LAN file offer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileRefEntry {
    pub file_name: String,
    pub byte_size: u64,
    #[serde(default)]
    pub sha256: String,
    pub mime: String,
    #[serde(default)]
    pub relay_available: bool,
}

/// Structured JSON payload serialized into `ClipItem.inline_text` when `kind == ClipKind::FileRef`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileRefPayload {
    pub version: u8,
    pub transfer_id: String,
    pub source_mode: FileTransferSourceMode,
    pub files: Vec<FileRefEntry>,
    pub total_bytes: u64,
}

impl FileRefPayload {
    /// Parses a [`FileRefPayload`] from a `ClipItem.inline_text` JSON string.
    pub fn from_json(raw: &str) -> Option<Self> {
        serde_json::from_str(raw).ok()
    }

    /// Serializes this payload into compact JSON bounded by [`MAX_INLINE_TEXT_BYTES`].
    pub fn to_json(&self) -> Result<String, ProtocolError> {
        let json = serde_json::to_string(self).unwrap_or_default();
        if json.len() > MAX_INLINE_TEXT_BYTES {
            return Err(ProtocolError::InlineTextTooLarge {
                actual: json.len(),
                limit: MAX_INLINE_TEXT_BYTES,
            });
        }
        Ok(json)
    }
}

/// Sanitizes an untrusted remote filename into a safe single-segment basename across Windows and macOS.
///
/// Strips directory components (`/` and `\`), control characters, Windows-illegal characters,
/// leading/trailing dots/spaces, and Windows reserved device names (`CON`, `PRN`, `AUX`, `NUL`,
/// `COM1`..`COM9`, `LPT1`..`LPT9`), while preserving the file extension when truncating.
pub fn sanitize_transfer_filename(raw: &str) -> String {
    let basename = raw
        .rsplit(['/', '\\'])
        .find(|seg| !seg.is_empty())
        .unwrap_or("file");

    let mut cleaned = String::with_capacity(basename.len());
    for ch in basename.chars() {
        let forbidden = ch.is_control()
            || matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*');
        if forbidden {
            cleaned.push('_');
        } else {
            cleaned.push(ch);
        }
    }

    let trimmed = cleaned.trim_matches(|c: char| c.is_whitespace() || c == '.');
    let mut candidate = if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        "file".to_string()
    } else {
        trimmed.to_string()
    };

    // Guard against Windows reserved DOS device names (with or without extension).
    let stem_upper = candidate
        .split('.')
        .next()
        .unwrap_or("")
        .to_ascii_uppercase();
    let is_reserved = matches!(
        stem_upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    );
    if is_reserved {
        candidate = format!("_{candidate}");
    }

    if candidate.chars().count() > MAX_TRANSFER_FILENAME_CHARS {
        if let Some(dot_idx) = candidate.rfind('.')
            && dot_idx > 0
            && dot_idx + 1 < candidate.len()
        {
            let ext = &candidate[dot_idx..];
            let ext_chars = ext.chars().count();
            if ext_chars <= 24 {
                let keep_stem = MAX_TRANSFER_FILENAME_CHARS - ext_chars;
                let stem: String = candidate[..dot_idx].chars().take(keep_stem).collect();
                candidate = format!("{stem}{ext}");
                return candidate;
            }
        }
        candidate = candidate
            .chars()
            .take(MAX_TRANSFER_FILENAME_CHARS)
            .collect();
    }

    candidate
}

/// Canonical clipboard event replicated across desktop clients and relay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipItem {
    pub id: String,
    pub seq: u64,
    pub origin_device_id: String,
    pub origin_platform: DevicePlatform,
    pub created_at_ms: i64,
    pub kind: ClipKind,
    pub mime: String,
    pub sha256: String,
    pub byte_size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inline_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumb_webp_b64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob_sha256: Option<String>,
    pub ttl_expires_at_ms: i64,
    #[serde(default)]
    pub deleted: bool,
}

impl ClipItem {
    /// Validates payload size caps and lazy-blob invariants before transmission.
    pub fn validate(&self) -> Result<(), ProtocolError> {
        if self.kind != ClipKind::FileRef && self.byte_size > MAX_BLOB_BYTES {
            return Err(ProtocolError::BlobTooLarge {
                actual: self.byte_size,
                limit: MAX_BLOB_BYTES,
            });
        }
        if let Some(ref text) = self.inline_text
            && text.len() > MAX_INLINE_TEXT_BYTES
        {
            return Err(ProtocolError::InlineTextTooLarge {
                actual: text.len(),
                limit: MAX_INLINE_TEXT_BYTES,
            });
        }
        if let Some(ref thumb) = self.thumb_webp_b64 {
            // Base64 expands 3 bytes to 4 characters.
            let approx_bytes = (thumb.len() * 3) / 4;
            if approx_bytes > MAX_INLINE_THUMB_BYTES {
                return Err(ProtocolError::ThumbnailTooLarge {
                    actual: approx_bytes,
                    limit: MAX_INLINE_THUMB_BYTES,
                });
            }
        }
        if self.kind == ClipKind::Image && !self.deleted && self.blob_sha256.is_none() {
            return Err(ProtocolError::MissingBlobDigest);
        }
        Ok(())
    }
}

/// Frames sent from desktop client to relay over `WSS /v1/ws`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientFrame {
    Hello {
        device_id: String,
        platform: DevicePlatform,
        last_seq: u64,
    },
    PushItem {
        item: ClipItem,
    },
    DeleteItem {
        id: String,
    },
    Ping {
        ts_ms: i64,
    },
}

/// Frames sent from relay to desktop client over `WSS /v1/ws`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerFrame {
    SyncBatch {
        items: Vec<ClipItem>,
        latest_seq: u64,
    },
    ItemEvent {
        item: ClipItem,
    },
    Ack {
        id: String,
        seq: u64,
    },
    Pong {
        ts_ms: i64,
    },
    Error {
        code: String,
        message: String,
    },
}

/// Default maximum number of concurrent loop-suppression digests retained by [`EchoGuard`].
pub const DEFAULT_ECHO_GUARD_CAPACITY: usize = 16;

/// Prevents remote clipboard writes from echoing back as new local captures.
///
/// Tracks a bounded ring buffer of recently written SHA-256 digests with per-entry expiry
/// timestamps so rapid consecutive remote updates and multi-format image roundtrips never
/// evict each other or cause ping-pong loops.
#[derive(Debug, Default)]
pub struct EchoGuard {
    entries: VecDeque<(String, i64)>,
}

impl EchoGuard {
    /// Records `sha256` as an intentional Palex clipboard write suppressed until `now_ms + window_ms`.
    pub fn record_remote_write(&mut self, sha256: impl Into<String>, now_ms: i64, window_ms: i64) {
        let digest = sha256.into();
        if digest.is_empty() {
            return;
        }
        let expires_at = now_ms.saturating_add(window_ms.max(0));
        self.prune_expired(now_ms);
        self.entries.retain(|(existing, _)| existing != &digest);
        while self.entries.len() >= DEFAULT_ECHO_GUARD_CAPACITY {
            self.entries.pop_front();
        }
        self.entries.push_back((digest, expires_at));
    }

    /// Returns true if `sha256` matches any non-expired suppression entry at `now_ms`.
    pub fn should_suppress(&self, sha256: &str, now_ms: i64) -> bool {
        self.entries
            .iter()
            .any(|(digest, expires_at)| now_ms <= *expires_at && digest == sha256)
    }

    /// Returns the number of tracked suppression entries (primarily for diagnostics and tests).
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns true when no suppression digests are currently stored.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn prune_expired(&mut self, now_ms: i64) {
        self.entries.retain(|(_, expires_at)| now_ms <= *expires_at);
    }
}

/// Custom macOS pasteboard UTI attached to automated Palex remote sync writes.
pub const MACOS_REMOTE_SYNC_MARKER: &str = "io.github.nexusyyan.palex.remote-sync";

/// Custom Windows registered clipboard format attached to automated Palex remote sync writes.
pub const WINDOWS_REMOTE_SYNC_FORMAT: &str = "PalexRemoteSyncOrigin";

/// macOS pasteboard UTI markers that must never be persisted or synced.
pub const MACOS_CONCEALED_MARKERS: &[&str] = &[
    "org.nspasteboard.ConcealedType",
    "org.nspasteboard.TransientType",
    "org.nspasteboard.AutoGeneratedType",
];

/// macOS pasteboard UTI markers indicating sensitive/transient clipboard data that automated
/// remote replacement must NEVER overwrite while active.
pub const MACOS_SHIELD_MARKERS: &[&str] = &[
    "org.nspasteboard.ConcealedType",
    "org.nspasteboard.TransientType",
];

/// Windows clipboard formats that forbid history persistence or cloud sync.
pub const WINDOWS_CONCEALED_FORMATS: &[&str] = &[
    "ExcludeClipboardContentFromMonitorProcessing",
    "CanIncludeInClipboardHistory",
    "CanUploadToCloudClipboard",
];

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_text_item() -> ClipItem {
        ClipItem {
            id: "01JTEST0000000000000000001".to_string(),
            seq: 1,
            origin_device_id: "mac-1".to_string(),
            origin_platform: DevicePlatform::Macos,
            created_at_ms: 1_795_755_000_000,
            kind: ClipKind::Text,
            mime: "text/plain".to_string(),
            sha256: "abc123".to_string(),
            byte_size: 11,
            inline_text: Some("hello palex".to_string()),
            thumb_webp_b64: None,
            blob_sha256: None,
            ttl_expires_at_ms: 1_796_359_800_000,
            deleted: false,
        }
    }

    #[test]
    fn validates_text_and_rejects_oversized_inline_payload() {
        let mut item = sample_text_item();
        assert_eq!(item.validate(), Ok(()));

        item.inline_text = Some("a".repeat(MAX_INLINE_TEXT_BYTES + 1));
        assert!(matches!(
            item.validate(),
            Err(ProtocolError::InlineTextTooLarge { .. })
        ));
    }

    #[test]
    fn image_item_requires_blob_digest_for_lazy_fetch() {
        let mut item = sample_text_item();
        item.kind = ClipKind::Image;
        item.mime = "image/webp".to_string();
        item.inline_text = None;
        assert_eq!(item.validate(), Err(ProtocolError::MissingBlobDigest));

        item.blob_sha256 = Some("deadbeef".to_string());
        assert_eq!(item.validate(), Ok(()));
    }

    #[test]
    fn echo_guard_suppresses_within_window_only() {
        let mut guard = EchoGuard::default();
        guard.record_remote_write("sha-1", 10_000, 2_000);
        assert!(guard.should_suppress("sha-1", 11_500));
        assert!(!guard.should_suppress("sha-2", 11_500));
        assert!(!guard.should_suppress("sha-1", 12_001));
    }

    #[test]
    fn echo_guard_tracks_multiple_rapid_writes_and_bounds_capacity() {
        let mut guard = EchoGuard::default();
        guard.record_remote_write("sha-first", 10_000, 5_000);
        guard.record_remote_write("sha-second", 10_100, 5_000);

        // Second rapid write must NOT evict the first write's suppression slot.
        assert!(guard.should_suppress("sha-first", 12_000));
        assert!(guard.should_suppress("sha-second", 12_000));

        // Exceeding DEFAULT_ECHO_GUARD_CAPACITY evicts only the oldest entries.
        for idx in 0..DEFAULT_ECHO_GUARD_CAPACITY {
            guard.record_remote_write(format!("sha-fill-{idx}"), 11_000 + idx as i64, 5_000);
        }
        assert_eq!(guard.len(), DEFAULT_ECHO_GUARD_CAPACITY);
        assert!(!guard.should_suppress("sha-first", 12_000));
        assert!(guard.should_suppress("sha-fill-0", 12_000));
        assert!(guard.should_suppress("sha-fill-15", 12_000));
    }

    #[test]
    fn client_and_server_frames_roundtrip_json() {
        let frame = ClientFrame::PushItem {
            item: sample_text_item(),
        };
        let encoded = serde_json::to_string(&frame).expect("serialize");
        let decoded: ClientFrame = serde_json::from_str(&encoded).expect("deserialize");
        assert_eq!(decoded, frame);
    }

    #[test]
    fn sanitize_transfer_filename_blocks_traversal_reserved_names_and_preserves_extension() {
        assert_eq!(sanitize_transfer_filename("../../etc/passwd"), "passwd");
        assert_eq!(
            sanitize_transfer_filename("C:\\Users\\Alice\\evil:name?.zip"),
            "evil_name_.zip"
        );
        assert_eq!(sanitize_transfer_filename("CON.txt"), "_CON.txt");
        assert_eq!(sanitize_transfer_filename("nul"), "_nul");
        assert_eq!(sanitize_transfer_filename("..."), "file");

        let long_name = format!("{}.tar.gz", "a".repeat(260));
        let sanitized = sanitize_transfer_filename(&long_name);
        assert!(sanitized.chars().count() <= MAX_TRANSFER_FILENAME_CHARS);
        assert!(sanitized.ends_with(".gz"));
    }

    #[test]
    fn file_ref_clip_item_allows_large_declared_size_while_bounding_inline_json() {
        let payload = FileRefPayload {
            version: 1,
            transfer_id: "xfer-01".to_string(),
            source_mode: FileTransferSourceMode::ClipboardPull,
            files: vec![FileRefEntry {
                file_name: "archive.iso".to_string(),
                byte_size: 4 * 1024 * 1024 * 1024,
                sha256: String::new(),
                mime: "application/octet-stream".to_string(),
                relay_available: false,
            }],
            total_bytes: 4 * 1024 * 1024 * 1024,
        };
        let json = payload.to_json().expect("encode file_ref payload");
        let decoded = FileRefPayload::from_json(&json).expect("decode file_ref payload");
        assert_eq!(decoded, payload);

        let mut item = sample_text_item();
        item.kind = ClipKind::FileRef;
        item.mime = "application/vnd.palex.file-ref+json".to_string();
        item.byte_size = payload.total_bytes;
        item.inline_text = Some(json);
        assert_eq!(item.validate(), Ok(()));
    }
}
