//! Tier 1 cross-platform file search provider for Palex.
//!
//! Provides native file discovery without maintaining an in-RAM full-disk index:
//! - Windows: voidtools Everything 1.5 Named Pipe + Everything 1.4/1.5 `WM_COPYDATA` IPC
//!   via `everything-ipc`, with automatic quick-folder fallback when Everything is not running.
//! - macOS: asynchronous Spotlight (`mdfind -name`) with strict cancellation and child cleanup.
//! - Fallback / Tests: bounded shallow directory scan (`depth <= 3`, `max 2000` entries).

pub mod backend;
pub mod fallback_scan;
#[cfg(target_os = "macos")]
pub mod macos_spotlight;
pub mod provider;
#[cfg(target_os = "windows")]
pub mod windows_everything;

pub use backend::{FileEntry, FileSearchBackend, FileSearchTestResult};
pub use fallback_scan::{
    FALLBACK_MAX_DEPTH, FALLBACK_MAX_ENTRIES, FallbackDirectoryBackend, default_fallback_roots,
};
#[cfg(target_os = "macos")]
pub use macos_spotlight::SpotlightBackend;
pub use provider::{
    ACTION_COPY_PATH, ACTION_OPEN, ACTION_OPEN_TERMINAL, ACTION_REVEAL, ACTION_SEND_TO_DEVICE,
    DEFAULT_FILE_MAX_RESULTS, DEFAULT_FILE_TRIGGER, FILE_AMBIENT_MIN_LEN, FILE_DEBOUNCE_MS,
    FILE_PROVIDER_ID, FILE_TIMEOUT_MS, FileSearchConfig, FileSearchProvider,
};
#[cfg(target_os = "windows")]
pub use windows_everything::{EverythingIpcBackend, WindowsCompositeBackend};
