//! Error types for the encrypted Palex LAN P2P sync subsystem.

use thiserror::Error;

use crate::error::SyncError;

/// Errors produced by LAN P2P configuration, handshake, encryption, framing, or peer I/O.
#[derive(Debug, Error)]
pub enum LanError {
    #[error("invalid LAN sync configuration: {0}")]
    InvalidConfig(String),
    #[error("LAN peer authentication failed")]
    AuthFailed,
    #[error("LAN peer rejected connection: {0}")]
    PeerRejected(String),
    #[error("LAN frame exceeds limit ({actual} > {limit} bytes)")]
    FrameTooLarge { actual: usize, limit: usize },
    #[error("LAN encryption error: {0}")]
    Crypto(String),
    #[error("LAN protocol error: {0}")]
    Protocol(String),
    #[error("invalid sha256 digest: {0}")]
    InvalidDigest(String),
    #[error("blob sha256 mismatch (expected {expected}, got {actual})")]
    DigestMismatch { expected: String, actual: String },
    #[error("blob exceeds size limit ({actual} > {limit} bytes)")]
    BlobTooLarge { actual: u64, limit: u64 },
    #[error("blob not found on connected LAN peers: {sha256}")]
    BlobNotFound { sha256: String },
    #[error("LAN operation timed out: {0}")]
    Timeout(String),
    #[error("LAN I/O error: {0}")]
    Io(String),
    #[error("LAN sync node is shut down")]
    Shutdown,
}

impl From<std::io::Error> for LanError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err.to_string())
    }
}

impl From<LanError> for SyncError {
    fn from(err: LanError) -> Self {
        match err {
            LanError::InvalidConfig(msg) => SyncError::InvalidConfig(msg),
            LanError::AuthFailed => {
                SyncError::Unauthorized("LAN peer authentication failed".to_string())
            }
            LanError::PeerRejected(msg) => SyncError::Unauthorized(msg),
            LanError::InvalidDigest(msg) => SyncError::InvalidDigest(msg),
            LanError::DigestMismatch { expected, actual } => {
                SyncError::DigestMismatch { expected, actual }
            }
            LanError::BlobTooLarge { actual, limit } => SyncError::BlobTooLarge { actual, limit },
            LanError::BlobNotFound { sha256 } => SyncError::BlobNotFound { sha256 },
            LanError::Shutdown => SyncError::Shutdown,
            LanError::Io(msg) => SyncError::Io(msg),
            LanError::FrameTooLarge { actual, limit } => SyncError::Io(format!(
                "LAN frame exceeds limit ({actual} > {limit} bytes)"
            )),
            LanError::Crypto(msg) => SyncError::Io(format!("LAN encryption error: {msg}")),
            LanError::Protocol(msg) => SyncError::Io(format!("LAN protocol error: {msg}")),
            LanError::Timeout(msg) => SyncError::Io(format!("LAN operation timed out: {msg}")),
        }
    }
}
