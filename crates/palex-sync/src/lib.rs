//! WebSocket sync client state machine, offline seq catch-up, and lazy blob fetcher.

use palex_protocol::{ClientFrame, DevicePlatform};

/// Builds the initial reconnect handshake frame for offline cursor catch-up.
pub fn build_hello_frame(device_id: impl Into<String>, platform: DevicePlatform, last_seq: u64) -> ClientFrame {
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
