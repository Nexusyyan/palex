//! WebSocket sync client state machine, offline seq catch-up, and lazy blob fetcher.

pub mod blob_client;
pub mod client;
pub mod config;
pub mod cursor;
pub mod error;
pub mod lan;

pub use blob_client::{ConnectionTestReport, RelayBlobClient, UploadResult, hash_file_streaming};
pub use client::{
    RemoteDeliveryMode, RemoteEventApplier, SyncClient, SyncEvent, SyncHandle, SyncStatus,
    compute_backoff_ms,
};
pub use config::{
    AUTH_PROBE_DIGEST, DEFAULT_CONNECT_TIMEOUT_SECS, DEFAULT_HTTP_TIMEOUT_SECS,
    DEFAULT_INITIAL_BACKOFF_MS, DEFAULT_MAX_BACKOFF_MS, SyncConfig, derive_scoped_state_path,
    is_valid_sha256_hex, sha256_hex, validate_sha256_hex,
};
pub use cursor::{DEFAULT_MAX_PENDING_OPS, PendingOp, PersistedSyncState, SyncStateStore};
pub use error::SyncError;
pub use lan::{
    BLOB_CHUNK_SIZE, DEFAULT_LAN_DISCOVERY_PORT, DEFAULT_LAN_MULTICAST_ADDR, DEFAULT_LAN_PORT,
    FileOfferEntry, FileOfferPayload, LanConfig, LanDiscoverySource, LanError, LanEvent,
    LanFileFrameEvent, LanFrame, LanHandle, LanNode, LanPeerInfo, LanStatus, LocalBlobProvider,
    NoopBlobProvider,
};

use palex_protocol::{ClientFrame, DevicePlatform};

/// Builds the initial reconnect handshake frame for offline cursor catch-up.
pub fn build_hello_frame(
    device_id: impl Into<String>,
    platform: DevicePlatform,
    last_seq: u64,
) -> ClientFrame {
    ClientFrame::Hello {
        device_id: device_id.into(),
        platform,
        last_seq,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hello_frame_carries_last_seq() {
        let frame = build_hello_frame("dev-1", DevicePlatform::Macos, 42);
        assert_eq!(
            frame,
            ClientFrame::Hello {
                device_id: "dev-1".to_string(),
                platform: DevicePlatform::Macos,
                last_seq: 42,
            }
        );
    }
}
