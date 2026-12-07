//! Shared wire protocol types, privacy rules, and loop suppression for Palex.

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Maximum inline UTF-8 text bytes pushed directly inside a WebSocket event.
pub const MAX_INLINE_TEXT_BYTES: usize = 64 * 1024;

/// Maximum inline WebP thumbnail bytes embedded in an image metadata event.
pub const MAX_INLINE_THUMB_BYTES: usize = 16 * 1024;

/// Default single blob upload cap enforced by relay and desktop clients.
pub const MAX_BLOB_BYTES: u64 = 20 * 1024 * 1024;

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
        if self.byte_size > MAX_BLOB_BYTES {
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
}
