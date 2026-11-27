//! Cross-platform clipboard capture, privacy filtering, SQLite history, and disk blob storage.

pub mod blob_store;
pub mod error;
pub mod os_clipboard;
pub mod privacy;
pub mod store;
pub mod watcher;

pub use blob_store::{
    BlobStore, CachedThumbnail, DEFAULT_THUMB_LRU_MAX_BYTES, GcReport, MAX_THUMB_ENCODED_BYTES,
    StoredImageAsset, THUMB_MAX_EDGE_PX, ThumbnailLruCache, sha256_hex,
};
pub use error::{ClipboardError, ClipboardResult};
#[cfg(target_os = "macos")]
pub use os_clipboard::MacOsClipboardBackend;
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub use os_clipboard::StubClipboardBackend;
#[cfg(target_os = "windows")]
pub use os_clipboard::WindowsClipboardBackend;
pub use os_clipboard::{
    ClipboardBackend, ClipboardPayload, ClipboardSnapshot, MemoryClipboardBackend,
    current_platform, default_backend,
};
pub use privacy::{
    DEFAULT_DENYLIST_APPS, PrivacyDecision, PrivacyPolicy, is_concealed_marker,
};
pub use store::{
    ClipListOrder, ClipListQuery, ClipboardStore, DEFAULT_PREVIEW_MAX_CHARS, DeleteOutcome,
    NewClipItem, PruneOutcome, StoredClipItem, build_preview_text, truncate_utf8_bytes,
};
pub use watcher::{
    CaptureOutcome, ClipboardConfig, ClipboardService, ClipboardWatcher, DEFAULT_ECHO_WINDOW_MS,
    DEFAULT_MAX_UNPINNED_ITEMS, DEFAULT_POLL_INTERVAL, DEFAULT_RETENTION_DAYS, now_epoch_ms,
};
