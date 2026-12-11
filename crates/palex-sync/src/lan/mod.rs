//! Encrypted, mutually authenticated LAN P2P clipboard sync engine.

pub mod config;
pub mod crypto;
pub mod discovery;
pub mod error;
pub mod node;
pub mod protocol;
pub mod transport;

pub use config::{
    DEFAULT_LAN_BEACON_INTERVAL_SECS, DEFAULT_LAN_DISCOVERY_PORT,
    DEFAULT_LAN_HEARTBEAT_INTERVAL_SECS, DEFAULT_LAN_MULTICAST_ADDR, DEFAULT_LAN_PEER_TIMEOUT_SECS,
    DEFAULT_LAN_PORT, LanConfig, MAX_DEVICE_ID_LEN, MAX_PAIRING_SECRET_LEN, MIN_PAIRING_SECRET_LEN,
    validate_device_id, validate_manual_peer, validate_pairing_secret,
};
pub use crypto::{
    AEAD_TAG_BYTES, CipherState, GROUP_FINGERPRINT_HEX_LEN, LAN_PROTOCOL_VERSION,
    MAX_LAN_FRAME_BYTES, MAX_LAN_PLAINTEXT_BYTES, SessionKeys, compute_handshake_mac,
    derive_group_fingerprint, derive_session_keys, verify_handshake_mac,
};
pub use discovery::{
    BEACON_MAGIC, DiscoveredPeer, DiscoveryBeacon, MAX_BEACON_BYTES, encode_beacon,
    parse_and_filter_beacon,
};
pub use error::LanError;
pub use node::{
    LanDiscoverySource, LanEvent, LanFileFrameEvent, LanHandle, LanNode, LanPeerInfo, LanStatus,
    LocalBlobProvider, NoopBlobProvider,
};
pub use protocol::{
    BLOB_CHUNK_SIZE, ClientAuth, ClientHello, FileOfferEntry, FileOfferPayload, LanFrame,
    MAX_HANDSHAKE_FRAME_BYTES, ServerAuthResult, ServerHello,
};
pub use transport::{
    DEFAULT_HANDSHAKE_TIMEOUT, EncryptedReader, EncryptedStream, EncryptedWriter, PeerIdentity,
    handshake_client, handshake_server,
};
