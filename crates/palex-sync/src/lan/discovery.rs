//! Low-power UDP multicast peer discovery with HMAC group-fingerprint filtering.

use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use palex_protocol::DevicePlatform;
use serde::{Deserialize, Serialize};
use socket2::{Domain, Protocol, Socket, Type};
use tokio::net::UdpSocket;
use tokio::sync::{mpsc, watch};
use tokio::time::MissedTickBehavior;

use crate::lan::config::validate_device_id;
use crate::lan::crypto::{constant_time_eq_str, derive_group_fingerprint};
use crate::lan::error::LanError;

/// Protocol magic tag carried in UDP discovery beacons.
pub const BEACON_MAGIC: &str = "palex-lan-v1";

/// Maximum serialized UDP discovery beacon size in bytes.
pub const MAX_BEACON_BYTES: usize = 256;

/// Compact JSON discovery beacon periodically multicast on the local subnet.
///
/// Never carries the raw pairing secret; uses a truncated HMAC-SHA256 group fingerprint instead.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveryBeacon {
    pub magic: String,
    pub device_id: String,
    pub platform: DevicePlatform,
    pub tcp_port: u16,
    pub group_fp: String,
    pub ts_ms: i64,
}

/// Peer endpoint discovered via a verified UDP multicast beacon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredPeer {
    pub device_id: String,
    pub platform: DevicePlatform,
    pub address: SocketAddr,
    pub seen_at_ms: i64,
}

/// Runtime parameters for the background UDP multicast discovery task.
#[derive(Debug, Clone)]
pub(crate) struct DiscoveryTaskConfig {
    pub device_id: String,
    pub platform: DevicePlatform,
    pub tcp_port: u16,
    pub group_fp: String,
    pub bind_addr: IpAddr,
    pub discovery_port: u16,
    pub multicast_addr: Ipv4Addr,
    pub beacon_interval: Duration,
}

impl DiscoveryBeacon {
    /// Constructs a new discovery beacon carrying the HMAC group fingerprint (never the raw secret).
    pub fn new(
        device_id: impl Into<String>,
        platform: DevicePlatform,
        tcp_port: u16,
        pairing_secret: &str,
        ts_ms: i64,
    ) -> Self {
        Self {
            magic: BEACON_MAGIC.to_string(),
            device_id: device_id.into(),
            platform,
            tcp_port,
            group_fp: derive_group_fingerprint(pairing_secret),
            ts_ms,
        }
    }
}

/// Serializes `beacon` to JSON and enforces the `<= 256` byte beacon size budget.
pub fn encode_beacon(beacon: &DiscoveryBeacon) -> Result<Vec<u8>, LanError> {
    let bytes = serde_json::to_vec(beacon)
        .map_err(|err| LanError::Protocol(format!("failed to encode discovery beacon: {err}")))?;
    if bytes.len() > MAX_BEACON_BYTES {
        return Err(LanError::FrameTooLarge {
            actual: bytes.len(),
            limit: MAX_BEACON_BYTES,
        });
    }
    Ok(bytes)
}

/// Parses a UDP datagram and returns `Some(beacon)` only when magic, port, device_id, and
/// constant-time `group_fp` match and the sender is not `local_device_id`.
pub fn parse_and_filter_beacon(
    bytes: &[u8],
    expected_group_fp: &str,
    local_device_id: &str,
) -> Option<DiscoveryBeacon> {
    if bytes.is_empty() || bytes.len() > MAX_BEACON_BYTES {
        return None;
    }
    let beacon: DiscoveryBeacon = serde_json::from_slice(bytes).ok()?;
    if beacon.magic != BEACON_MAGIC {
        return None;
    }
    if beacon.tcp_port == 0 {
        return None;
    }
    if validate_device_id(&beacon.device_id).is_err() {
        return None;
    }
    if beacon.device_id == local_device_id {
        return None;
    }
    if !constant_time_eq_str(&beacon.group_fp, expected_group_fp) {
        return None;
    }
    Some(beacon)
}

/// Runs the low-power UDP multicast beacon sender and receiver until `shutdown_rx` triggers.
///
/// Socket bind or multicast join errors degrade gracefully without crashing the node, retrying
/// softly at `beacon_interval` in case the network interface comes online later.
pub(crate) async fn run_discovery_loop(
    cfg: DiscoveryTaskConfig,
    discovered_tx: mpsc::UnboundedSender<DiscoveredPeer>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let retry_interval = cfg.beacon_interval.max(Duration::from_millis(200));

    loop {
        if *shutdown_rx.borrow() {
            return;
        }

        let socket = match bind_multicast_socket(
            cfg.bind_addr,
            cfg.discovery_port,
            cfg.multicast_addr,
        ) {
            Ok(sock) => sock,
            Err(_) => {
                // Interface offline or restricted environment: sleep quietly and retry later.
                tokio::select! {
                    biased;
                    _ = wait_shutdown(&mut shutdown_rx) => return,
                    _ = tokio::time::sleep(retry_interval) => continue,
                }
            }
        };

        let target = SocketAddr::V4(SocketAddrV4::new(cfg.multicast_addr, cfg.discovery_port));
        let mut ticker = tokio::time::interval(cfg.beacon_interval);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);

        let mut recv_buf = [0u8; MAX_BEACON_BYTES + 1];

        loop {
            tokio::select! {
                biased;

                _ = wait_shutdown(&mut shutdown_rx) => {
                    return;
                }

                _ = ticker.tick() => {
                    let beacon = DiscoveryBeacon {
                        magic: BEACON_MAGIC.to_string(),
                        device_id: cfg.device_id.clone(),
                        platform: cfg.platform,
                        tcp_port: cfg.tcp_port,
                        group_fp: cfg.group_fp.clone(),
                        ts_ms: now_unix_ms(),
                    };
                    if let Ok(payload) = encode_beacon(&beacon) {
                        // Ignore transient ENETUNREACH/EHOSTUNREACH while interfaces transition.
                        let _ = socket.send_to(&payload, target).await;
                    }
                }

                recv_res = socket.recv_from(&mut recv_buf) => {
                    match recv_res {
                        Ok((len, src_addr)) => {
                            if let Some(beacon) = parse_and_filter_beacon(
                                &recv_buf[..len],
                                &cfg.group_fp,
                                &cfg.device_id,
                            ) {
                                let peer_ip = if cfg.bind_addr.is_loopback() {
                                    cfg.bind_addr
                                } else {
                                    src_addr.ip()
                                };
                                let peer_tcp_addr = SocketAddr::new(peer_ip, beacon.tcp_port);
                                let _ = discovered_tx.send(DiscoveredPeer {
                                    device_id: beacon.device_id,
                                    platform: beacon.platform,
                                    address: peer_tcp_addr,
                                    seen_at_ms: now_unix_ms(),
                                });
                            }
                        }
                        Err(_) => {
                            // Re-bind socket after a quiet pause if the OS tore down the socket.
                            break;
                        }
                    }
                }
            }
        }

        tokio::select! {
            biased;
            _ = wait_shutdown(&mut shutdown_rx) => return,
            _ = tokio::time::sleep(retry_interval) => {}
        }
    }
}

fn bind_multicast_socket(
    bind_addr: IpAddr,
    discovery_port: u16,
    multicast_addr: Ipv4Addr,
) -> std::io::Result<UdpSocket> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    socket.set_reuse_address(true)?;
    #[cfg(all(unix, not(target_os = "solaris"), not(target_os = "illumos")))]
    {
        let _ = socket.set_reuse_port(true);
    }
    socket.set_nonblocking(true)?;

    let bind_sock = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, discovery_port));
    socket.bind(&bind_sock.into())?;

    let iface = match bind_addr {
        IpAddr::V4(v4) if v4.is_loopback() => Ipv4Addr::LOCALHOST,
        _ => Ipv4Addr::UNSPECIFIED,
    };

    socket.set_multicast_ttl_v4(1)?;
    socket.set_multicast_loop_v4(true)?;

    // Join multicast on the preferred interface first; fall back symmetrically so both
    // loopback-only Unix hosts and Windows Winsock2 (which rejects 127.0.0.1 in IP_ADD_MEMBERSHIP)
    // join cleanly with multicast loopback enabled.
    if socket.join_multicast_v4(&multicast_addr, &iface).is_ok() {
        if iface.is_loopback() {
            let _ = socket.set_multicast_if_v4(&iface);
        }
    } else {
        let fallback = if iface.is_loopback() {
            Ipv4Addr::UNSPECIFIED
        } else {
            Ipv4Addr::LOCALHOST
        };
        socket.join_multicast_v4(&multicast_addr, &fallback)?;
        if fallback.is_loopback() {
            let _ = socket.set_multicast_if_v4(&fallback);
        }
    }

    let std_udp: std::net::UdpSocket = socket.into();
    UdpSocket::from_std(std_udp)
}

async fn wait_shutdown(shutdown_rx: &mut watch::Receiver<bool>) {
    if *shutdown_rx.borrow() {
        return;
    }
    while shutdown_rx.changed().await.is_ok() {
        if *shutdown_rx.borrow() {
            return;
        }
    }
}

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|dur| dur.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn beacon_encoding_is_compact_and_filters_self_and_mismatched_group() {
        let secret_a = "shared-room-secret-1111";
        let secret_b = "different-room-secret-2222";
        let fp_a = derive_group_fingerprint(secret_a);

        let beacon = DiscoveryBeacon::new(
            "mac-alpha",
            DevicePlatform::Macos,
            48787,
            secret_a,
            1_795_755_000_000,
        );
        let bytes = encode_beacon(&beacon).expect("encode beacon");
        assert!(bytes.len() <= MAX_BEACON_BYTES);
        let wire_text = std::str::from_utf8(&bytes).expect("utf8");
        assert!(!wire_text.contains(secret_a));

        // Another peer in the same group accepts the beacon.
        let accepted = parse_and_filter_beacon(&bytes, &fp_a, "win-beta").expect("accepted");
        assert_eq!(accepted.device_id, "mac-alpha");
        assert_eq!(accepted.tcp_port, 48787);

        // Same device_id ignores its own beacon.
        assert!(parse_and_filter_beacon(&bytes, &fp_a, "mac-alpha").is_none());

        // Different pairing secret group_fp ignores the beacon.
        let fp_b = derive_group_fingerprint(secret_b);
        assert!(parse_and_filter_beacon(&bytes, &fp_b, "win-beta").is_none());

        // Corrupt magic or oversized datagram is ignored.
        let mut wrong_magic = beacon.clone();
        wrong_magic.magic = "other-proto".to_string();
        let bad_bytes = serde_json::to_vec(&wrong_magic).expect("encode");
        assert!(parse_and_filter_beacon(&bad_bytes, &fp_a, "win-beta").is_none());

        let oversized = vec![b' '; MAX_BEACON_BYTES + 1];
        assert!(parse_and_filter_beacon(&oversized, &fp_a, "win-beta").is_none());
    }
}
