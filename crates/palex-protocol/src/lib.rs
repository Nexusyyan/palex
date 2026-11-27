//! Shared wire protocol types, privacy rules, and loop suppression for Palex.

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

/// Prevents remote clipboard writes from echoing back as new local captures.
#[derive(Debug, Default)]
pub struct EchoGuard {
    last_sha256: Option<String>,
    suppress_until_ms: i64,
}

impl EchoGuard {
    pub fn record_remote_write(&mut self, sha256: impl Into<String>, now_ms: i64, window_ms: i64) {
        self.last_sha256 = Some(sha256.into());
        self.suppress_until_ms = now_ms.saturating_add(window_ms);
    }

    pub fn should_suppress(&self, sha256: &str, now_ms: i64) -> bool {
        now_ms <= self.suppress_until_ms && self.last_sha256.as_deref() == Some(sha256)
    }
}

/// macOS pasteboard UTI markers that must never be persisted or synced.
pub const MACOS_CONCEALED_MARKERS: &[&str] = &[
    "org.nspasteboard.ConcealedType",
    "org.nspasteboard.TransientType",
    "org.nspasteboard.AutoGeneratedType",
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
    fn client_and_server_frames_roundtrip_json() {
        let frame = ClientFrame::PushItem {
            item: sample_text_item(),
        };
        let encoded = serde_json::to_string(&frame).expect("serialize");
        let decoded: ClientFrame = serde_json::from_str(&encoded).expect("deserialize");
        assert_eq!(decoded, frame);
    }
}
