//! Lightweight private relay server binary for NetBird mesh clipboard sync.

use palex_protocol::DEFAULT_WS_HEARTBEAT_SECS;

fn main() {
    println!(
        "palex-relay v{} (ws heartbeat {}s) -- Phase 2 server implementation pending",
        env!("CARGO_PKG_VERSION"),
        DEFAULT_WS_HEARTBEAT_SECS
    );
}
