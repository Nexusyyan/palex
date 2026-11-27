//! Error types returned by `palex-core` services.

use thiserror::Error;

/// Unified error type for launcher indexing, caching, persistence, and launching.
#[derive(Debug, Error)]
pub enum CoreError {
    /// Underlying filesystem or process I/O error.
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    /// JSON serialization or deserialization error.
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    /// Apple property list (`Info.plist`) parsing error.
    #[error("plist error: {0}")]
    Plist(#[from] plist::Error),
    /// Icon extraction, decoding, resizing, or encoding error.
    #[error("icon error: {0}")]
    Icon(String),
    /// Application launch error.
    #[error("launch error: {0}")]
    Launch(String),
    /// Invalid or missing filesystem path.
    #[error("invalid path: {0}")]
    InvalidPath(String),
}
