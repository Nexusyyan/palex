//! Configuration and validation rules for Palex LAN P2P clipboard sync.

use std::collections::HashSet;
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use palex_protocol::DevicePlatform;
use serde::{Deserialize, Serialize};

use crate::lan::error::LanError;

/// Default TCP listener port for encrypted LAN P2P peer connections.
pub const DEFAULT_LAN_PORT: u16 = 48787;

/// Default UDP multicast discovery port for LAN peer beacons.
pub const DEFAULT_LAN_DISCOVERY_PORT: u16 = 48788;

/// Default IPv4 local-scope multicast address for LAN discovery beacons.
pub const DEFAULT_LAN_MULTICAST_ADDR: Ipv4Addr = Ipv4Addr::new(239, 255, 77, 88);

/// Default low-power UDP discovery beacon interval in seconds.
pub const DEFAULT_LAN_BEACON_INTERVAL_SECS: u64 = 5;

/// Default peer heartbeat ping interval in seconds.
pub const DEFAULT_LAN_HEARTBEAT_INTERVAL_SECS: u64 = 30;

/// Default peer inactivity timeout in seconds.
pub const DEFAULT_LAN_PEER_TIMEOUT_SECS: u64 = 75;

/// Minimum required length (in non-control characters) for a LAN pairing secret.
pub const MIN_PAIRING_SECRET_LEN: usize = 8;

/// Maximum accepted pairing secret byte length.
pub const MAX_PAIRING_SECRET_LEN: usize = 512;

/// Maximum accepted `device_id` byte length so UDP beacons remain strictly <= 256 bytes.
pub const MAX_DEVICE_ID_LEN: usize = 96;

fn default_bind_addr() -> IpAddr {
    IpAddr::V4(Ipv4Addr::UNSPECIFIED)
}

fn default_listen_port() -> u16 {
    DEFAULT_LAN_PORT
}

fn default_discovery_enabled() -> bool {
    true
}

fn default_discovery_port() -> u16 {
    DEFAULT_LAN_DISCOVERY_PORT
}

fn default_discovery_multicast_addr() -> Ipv4Addr {
    DEFAULT_LAN_MULTICAST_ADDR
}

fn default_beacon_interval() -> Duration {
    Duration::from_secs(DEFAULT_LAN_BEACON_INTERVAL_SECS)
}

fn default_heartbeat_interval() -> Duration {
    Duration::from_secs(DEFAULT_LAN_HEARTBEAT_INTERVAL_SECS)
}

fn default_peer_timeout() -> Duration {
    Duration::from_secs(DEFAULT_LAN_PEER_TIMEOUT_SECS)
}

/// Runtime configuration for a `LanNode` encrypted LAN P2P sync instance.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LanConfig {
    pub device_id: String,
    pub platform: DevicePlatform,
    pub pairing_secret: String,
    #[serde(default = "default_bind_addr")]
    pub bind_addr: IpAddr,
    #[serde(default = "default_listen_port")]
    pub listen_port: u16,
    #[serde(default = "default_discovery_enabled")]
    pub discovery_enabled: bool,
    #[serde(default = "default_discovery_port")]
    pub discovery_port: u16,
    #[serde(default = "default_discovery_multicast_addr")]
    pub discovery_multicast_addr: Ipv4Addr,
    #[serde(default = "default_beacon_interval")]
    pub beacon_interval: Duration,
    #[serde(default = "default_heartbeat_interval")]
    pub heartbeat_interval: Duration,
    #[serde(default = "default_peer_timeout")]
    pub peer_timeout: Duration,
    #[serde(default)]
    pub manual_peers: Vec<String>,
}

impl fmt::Debug for LanConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LanConfig")
            .field("device_id", &self.device_id)
            .field("platform", &self.platform)
            .field("pairing_secret", &"[REDACTED]")
            .field("bind_addr", &self.bind_addr)
            .field("listen_port", &self.listen_port)
            .field("discovery_enabled", &self.discovery_enabled)
            .field("discovery_port", &self.discovery_port)
            .field("discovery_multicast_addr", &self.discovery_multicast_addr)
            .field("beacon_interval", &self.beacon_interval)
            .field("heartbeat_interval", &self.heartbeat_interval)
            .field("peer_timeout", &self.peer_timeout)
            .field("manual_peers", &self.manual_peers)
            .finish()
    }
}

impl LanConfig {
    /// Creates a new `LanConfig` populated with standard low-power LAN defaults.
    pub fn new(
        device_id: impl Into<String>,
        platform: DevicePlatform,
        pairing_secret: impl Into<String>,
    ) -> Self {
        Self {
            device_id: device_id.into(),
            platform,
            pairing_secret: pairing_secret.into(),
            bind_addr: default_bind_addr(),
            listen_port: default_listen_port(),
            discovery_enabled: default_discovery_enabled(),
            discovery_port: default_discovery_port(),
            discovery_multicast_addr: default_discovery_multicast_addr(),
            beacon_interval: default_beacon_interval(),
            heartbeat_interval: default_heartbeat_interval(),
            peer_timeout: default_peer_timeout(),
            manual_peers: Vec::new(),
        }
    }

    /// Validates identity, pairing secret, discovery parameters, timings, and manual peer targets.
    pub fn validate(&self) -> Result<(), LanError> {
        validate_device_id(&self.device_id)?;
        validate_pairing_secret(&self.pairing_secret)?;

        if self.discovery_enabled {
            if self.discovery_port == 0 {
                return Err(LanError::InvalidConfig(
                    "discovery_port must be greater than zero when discovery is enabled"
                        .to_string(),
                ));
            }
            if !self.discovery_multicast_addr.is_multicast() {
                return Err(LanError::InvalidConfig(format!(
                    "discovery_multicast_addr '{}' is not a valid IPv4 multicast address",
                    self.discovery_multicast_addr
                )));
            }
            if self.beacon_interval.is_zero() {
                return Err(LanError::InvalidConfig(
                    "beacon_interval must be greater than zero".to_string(),
                ));
            }
        }

        if self.heartbeat_interval.is_zero() {
            return Err(LanError::InvalidConfig(
                "heartbeat_interval must be greater than zero".to_string(),
            ));
        }
        if self.peer_timeout.is_zero() {
            return Err(LanError::InvalidConfig(
                "peer_timeout must be greater than zero".to_string(),
            ));
        }
        if self.peer_timeout < self.heartbeat_interval {
            return Err(LanError::InvalidConfig(
                "peer_timeout must be >= heartbeat_interval".to_string(),
            ));
        }

        let _ = self.normalized_manual_peers()?;
        Ok(())
    }

    /// Validates, trims, and deduplicates `manual_peers` while preserving configured order.
    pub fn normalized_manual_peers(&self) -> Result<Vec<String>, LanError> {
        let mut seen = HashSet::new();
        let mut out = Vec::with_capacity(self.manual_peers.len());
        for raw in &self.manual_peers {
            let normalized = validate_manual_peer(raw)?;
            if seen.insert(normalized.clone()) {
                out.push(normalized);
            }
        }
        Ok(out)
    }
}

/// Validates a peer or local `device_id`.
pub fn validate_device_id(device_id: &str) -> Result<(), LanError> {
    let trimmed = device_id.trim();
    if trimmed.is_empty() {
        return Err(LanError::InvalidConfig(
            "device_id must not be empty".to_string(),
        ));
    }
    if device_id.len() > MAX_DEVICE_ID_LEN {
        return Err(LanError::InvalidConfig(format!(
            "device_id exceeds maximum length of {MAX_DEVICE_ID_LEN} bytes"
        )));
    }
    if device_id.chars().any(char::is_control) {
        return Err(LanError::InvalidConfig(
            "device_id must not contain control characters".to_string(),
        ));
    }
    Ok(())
}

/// Validates a LAN pairing secret without ever echoing its value in error messages.
pub fn validate_pairing_secret(secret: &str) -> Result<(), LanError> {
    if secret.chars().any(char::is_control) {
        return Err(LanError::InvalidConfig(
            "pairing_secret must not contain control characters".to_string(),
        ));
    }
    if secret.len() > MAX_PAIRING_SECRET_LEN {
        return Err(LanError::InvalidConfig(format!(
            "pairing_secret exceeds maximum length of {MAX_PAIRING_SECRET_LEN} bytes"
        )));
    }
    if secret.trim().chars().count() < MIN_PAIRING_SECRET_LEN {
        return Err(LanError::InvalidConfig(format!(
            "pairing_secret must contain at least {MIN_PAIRING_SECRET_LEN} non-control characters"
        )));
    }
    Ok(())
}

/// Trims and validates a manual peer `host:port` or `ip:port` endpoint string.
pub fn validate_manual_peer(raw: &str) -> Result<String, LanError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(LanError::InvalidConfig(
            "manual peer address must not be empty".to_string(),
        ));
    }
    if trimmed.chars().any(|ch| ch.is_control() || ch.is_whitespace()) {
        return Err(LanError::InvalidConfig(
            "manual peer address must not contain whitespace or control characters".to_string(),
        ));
    }

    if let Ok(sock_addr) = trimmed.parse::<SocketAddr>() {
        if sock_addr.port() == 0 {
            return Err(LanError::InvalidConfig(format!(
                "manual peer '{trimmed}' must specify a non-zero port"
            )));
        }
        return Ok(sock_addr.to_string());
    }

    if trimmed.contains("://") || trimmed.contains('/') || trimmed.contains('@') {
        return Err(LanError::InvalidConfig(format!(
            "manual peer '{trimmed}' must be formatted as host:port"
        )));
    }

    let Some((host, port_str)) = trimmed.rsplit_once(':') else {
        return Err(LanError::InvalidConfig(format!(
            "manual peer '{trimmed}' must include :port"
        )));
    };

    if host.is_empty() || host.contains(':') {
        return Err(LanError::InvalidConfig(format!(
            "manual peer '{trimmed}' has an invalid host"
        )));
    }
    if host.starts_with('.')
        || host.ends_with('.')
        || host.starts_with('-')
        || host.ends_with('-')
        || !host
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
    {
        return Err(LanError::InvalidConfig(format!(
            "manual peer '{trimmed}' contains invalid hostname characters"
        )));
    }

    let port: u16 = port_str.parse().map_err(|_| {
        LanError::InvalidConfig(format!("manual peer '{trimmed}' has an invalid TCP port"))
    })?;
    if port == 0 {
        return Err(LanError::InvalidConfig(format!(
            "manual peer '{trimmed}' must specify a non-zero port"
        )));
    }

    Ok(format!("{host}:{port}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_is_valid_and_debug_redacts_secret() {
        let secret = "palex-ultra-secret-pairing-key";
        let cfg = LanConfig::new("mac-studio", DevicePlatform::Macos, secret);
        assert_eq!(cfg.bind_addr, IpAddr::V4(Ipv4Addr::UNSPECIFIED));
        assert_eq!(cfg.listen_port, DEFAULT_LAN_PORT);
        assert_eq!(cfg.discovery_port, DEFAULT_LAN_DISCOVERY_PORT);
        assert_eq!(cfg.discovery_multicast_addr, DEFAULT_LAN_MULTICAST_ADDR);
        assert_eq!(cfg.beacon_interval, Duration::from_secs(5));
        assert_eq!(cfg.heartbeat_interval, Duration::from_secs(30));
        assert_eq!(cfg.peer_timeout, Duration::from_secs(75));
        assert!(cfg.validate().is_ok());

        let dbg = format!("{cfg:?}");
        assert!(dbg.contains("[REDACTED]"));
        assert!(!dbg.contains(secret));
    }

    #[test]
    fn rejects_short_or_control_char_secrets_without_leaking() {
        let cases = [
            ("", None),
            ("short77", Some("short77")),
            ("        ", None),
            ("  tiny  ", Some("tiny")),
            ("secret\nwith-newline", Some("with-newline")),
            ("secret\x07bell-key", Some("bell-key")),
            ("secret\twith-tab", Some("with-tab")),
        ];

        for (bad_secret, needle) in cases {
            let cfg = LanConfig::new("dev-a", DevicePlatform::Windows, bad_secret);
            let err = cfg.validate().expect_err("invalid secret must fail");
            assert!(matches!(err, LanError::InvalidConfig(_)));
            if let Some(leak) = needle {
                assert!(!err.to_string().contains(leak), "secret leaked: {err}");
            }
        }
    }

    #[test]
    fn validates_and_deduplicates_manual_peers() {
        let mut cfg = LanConfig::new("dev-a", DevicePlatform::Macos, "valid-secret-key");
        cfg.manual_peers = vec![
            " 192.168.1.25:48787 ".to_string(),
            "192.168.1.25:48787".to_string(),
            "[::1]:48787".to_string(),
            "mac-mini.local:49000".to_string(),
        ];

        let normalized = cfg.normalized_manual_peers().expect("valid peers");
        assert_eq!(
            normalized,
            vec![
                "192.168.1.25:48787".to_string(),
                "[::1]:48787".to_string(),
                "mac-mini.local:49000".to_string(),
            ]
        );

        let invalid = [
            "",
            "192.168.1.25",
            "192.168.1.25:0",
            "http://192.168.1.25:48787",
            "bad host:48787",
            "-bad.local:48787",
            "192.168.1.25:99999",
        ];
        for raw in invalid {
            assert!(
                validate_manual_peer(raw).is_err(),
                "expected invalid manual peer for '{raw}'"
            );
        }
    }

    #[test]
    fn validates_multicast_address_and_timing_invariants() {
        let mut cfg = LanConfig::new("dev-a", DevicePlatform::Linux, "valid-secret-key");
        cfg.discovery_multicast_addr = Ipv4Addr::new(192, 168, 1, 1);
        assert!(cfg.validate().is_err());

        cfg.discovery_enabled = false;
        assert!(cfg.validate().is_ok());

        cfg.heartbeat_interval = Duration::from_secs(20);
        cfg.peer_timeout = Duration::from_secs(10);
        assert!(cfg.validate().is_err());
    }
}
