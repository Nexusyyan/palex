//! Cross-platform clipboard capture, privacy filtering, SQLite history, and disk blob storage.

pub mod blob_store;
pub mod error;
pub mod os_clipboard;
pub mod privacy;
pub mod store;
pub mod watcher;

pub use blob_store::{
    BlobStore, CachedThumbnail, GcReport, MAX_THUMB_ENCODED_BYTES, StoredImageAsset,
    THUMB_MAX_EDGE_PX, compute_decoded_image_pixel_digest, compute_image_pixel_digest, sha256_hex,
};
pub use error::{ClipboardError, ClipboardResult};
#[cfg(target_os = "macos")]
pub use os_clipboard::MacOsClipboardBackend;
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub use os_clipboard::StubClipboardBackend;
#[cfg(target_os = "windows")]
pub use os_clipboard::WindowsClipboardBackend;
pub use os_clipboard::{
    ClipboardBackend, ClipboardPayload, ClipboardSnapshot, ClipboardWriteOrigin, MAX_DIB_EDGE_PX,
    MAX_RAW_DIB_BYTES, MAX_WIN32_HDROP_BYTES, MAX_WIN32_TEXT_BYTES, MemoryClipboardBackend,
    Win32ClipboardDriver, Win32ClipboardFormat, Win32DriverBackend, current_platform,
    decode_dropfiles_bytes, decode_utf16_nul_terminated, default_backend, dib_bytes_to_png,
    encode_dropfiles_bytes, encode_utf16_nul_terminated, extract_exe_names,
    has_windows_concealed_marker_with, parse_win32_dword_flag, png_bytes_to_dib,
    read_windows_snapshot_with,
};
pub use privacy::{
    ClipboardSourceTrust, DEFAULT_DENYLIST_APPS, PrivacyDecision, PrivacyPolicy,
    is_concealed_marker, is_concealed_shield_marker, is_remote_sync_marker,
};
pub use store::{
    ClipListOrder, ClipListQuery, ClipSearchCandidate, ClipSearchCandidates, ClipboardStore,
    DEFAULT_PREVIEW_MAX_CHARS, DeleteOutcome, FILE_REF_MIME, NewClipItem, PruneOutcome,
    StoredClipItem, build_preview_text, format_file_ref_preview, format_human_bytes,
    truncate_utf8_bytes,
};
pub use watcher::{
    ACTIVE_POLL_INTERVAL, AdaptivePollSchedule, CaptureOutcome, ClipboardConfig, ClipboardService,
    ClipboardWatcher, DEEP_IDLE_POLL_INTERVAL, DEFAULT_ECHO_WINDOW_MS,
    DEFAULT_IMAGE_PIXEL_ECHO_WINDOW_MS, DEFAULT_MAX_UNPINNED_ITEMS, DEFAULT_POLL_INTERVAL,
    DEFAULT_PRIVACY_SHIELD_WINDOW_MS, DEFAULT_RETENTION_DAYS, IDLE_POLL_INTERVAL,
    MAX_MERGED_TEXT_BYTES, MergeClipIssue, MergeClipIssueKind, MergedClipEntrySummary,
    MergedTextCopyOutcome, MergedTextPlan, RemoteReplaceOutcome, WARM_POLL_INTERVAL,
    is_text_entry_complete_fast, now_epoch_ms,
};
