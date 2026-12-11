//! Configuration, URL normalization, digest validation, and TLS initialization.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Once;

use http::HeaderValue;
use palex_protocol::{DEFAULT_WS_HEARTBEAT_SECS, DevicePlatform};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use url::Url;

use crate::error::SyncError;

/// Default initial reconnect backoff in milliseconds.
pub const DEFAULT_INITIAL_BACKOFF_MS: u64 = 1_000;

/// Default maximum reconnect backoff in milliseconds.
pub const DEFAULT_MAX_BACKOFF_MS: u64 = 30_000;

/// Default WebSocket / HTTP connect timeout in seconds.
pub const DEFAULT_CONNECT_TIMEOUT_SECS: u64 = 10;

/// Default HTTP request timeout in seconds.
pub const DEFAULT_HTTP_TIMEOUT_SECS: u64 = 30;

/// Zero SHA-256 probe digest used to verify Bearer auth via `HEAD /v1/blobs/{sha256}`.
pub const AUTH_PROBE_DIGEST: &str =
    "0000000000000000000000000000000000000000000000000000000000000000";

static RUSTLS_PROVIDER_INIT: Once = Once::new();

/// Ensures a process-wide rustls CryptoProvider (`ring`) is installed before TLS handshakes.
pub(crate) fn ensure_rustls_crypto_provider() {
    RUSTLS_PROVIDER_INIT.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

fn default_heartbeat_secs() -> u64 {
    DEFAULT_WS_HEARTBEAT_SECS
}

fn default_initial_backoff_ms() -> u64 {
    DEFAULT_INITIAL_BACKOFF_MS
}

fn default_max_backoff_ms() -> u64 {
    DEFAULT_MAX_BACKOFF_MS
}

fn default_connect_timeout_secs() -> u64 {
    DEFAULT_CONNECT_TIMEOUT_SECS
}

fn default_http_timeout_secs() -> u64 {
    DEFAULT_HTTP_TIMEOUT_SECS
}

/// Runtime configuration for connecting to a Palex private relay.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncConfig {
    pub relay_url: String,
    pub token: String,
    pub device_id: String,
    pub platform: DevicePlatform,
    #[serde(default = "default_heartbeat_secs")]
    pub heartbeat_secs: u64,
    #[serde(default = "default_initial_backoff_ms")]
    pub initial_backoff_ms: u64,
    #[serde(default = "default_max_backoff_ms")]
    pub max_backoff_ms: u64,
    #[serde(default = "default_connect_timeout_secs")]
    pub connect_timeout_secs: u64,
    #[serde(default = "default_http_timeout_secs")]
    pub http_timeout_secs: u64,
    #[serde(default)]
    pub state_path: Option<PathBuf>,
}

impl fmt::Debug for SyncConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SyncConfig")
            .field("relay_url", &self.relay_url)
            .field("token", &"[REDACTED]")
            .field("device_id", &self.device_id)
            .field("platform", &self.platform)
            .field("heartbeat_secs", &self.heartbeat_secs)
            .field("initial_backoff_ms", &self.initial_backoff_ms)
            .field("max_backoff_ms", &self.max_backoff_ms)
            .field("connect_timeout_secs", &self.connect_timeout_secs)
            .field("http_timeout_secs", &self.http_timeout_secs)
            .field("state_path", &self.state_path)
            .finish()
    }
}

impl SyncConfig {
    /// Creates a new configuration using standard heartbeat, backoff, and timeout defaults.
    pub fn new(
        relay_url: impl Into<String>,
        token: impl Into<String>,
        device_id: impl Into<String>,
        platform: DevicePlatform,
    ) -> Self {
        Self {
            relay_url: relay_url.into(),
            token: token.into(),
            device_id: device_id.into(),
            platform,
            heartbeat_secs: DEFAULT_WS_HEARTBEAT_SECS,
            initial_backoff_ms: DEFAULT_INITIAL_BACKOFF_MS,
            max_backoff_ms: DEFAULT_MAX_BACKOFF_MS,
            connect_timeout_secs: DEFAULT_CONNECT_TIMEOUT_SECS,
            http_timeout_secs: DEFAULT_HTTP_TIMEOUT_SECS,
            state_path: None,
        }
    }

    /// Validates relay URL, device identity, header safety, and timing bounds.
    pub fn validate(&self) -> Result<(), SyncError> {
        let _ = self.parse_base_url()?;
        if self.device_id.trim().is_empty() {
            return Err(SyncError::InvalidConfig(
                "device_id must not be empty".to_string(),
            ));
        }
        let _ = self.authorization_header_value()?;
        if self.heartbeat_secs == 0 {
            return Err(SyncError::InvalidConfig(
                "heartbeat_secs must be greater than zero".to_string(),
            ));
        }
        if self.initial_backoff_ms == 0 {
            return Err(SyncError::InvalidConfig(
                "initial_backoff_ms must be greater than zero".to_string(),
            ));
        }
        if self.max_backoff_ms < self.initial_backoff_ms {
            return Err(SyncError::InvalidConfig(
                "max_backoff_ms must be >= initial_backoff_ms".to_string(),
            ));
        }
        if self.connect_timeout_secs == 0 {
            return Err(SyncError::InvalidConfig(
                "connect_timeout_secs must be greater than zero".to_string(),
            ));
        }
        if self.http_timeout_secs == 0 {
            return Err(SyncError::InvalidConfig(
                "http_timeout_secs must be greater than zero".to_string(),
            ));
        }
        Ok(())
    }

    /// Derives the normalized HTTP(S) base URL with trailing slashes removed.
    pub fn normalized_http_base(&self) -> Result<String, SyncError> {
        let (mut parsed, is_tls) = self.parse_base_url()?;
        let scheme = if is_tls { "https" } else { "http" };
        parsed
            .set_scheme(scheme)
            .map_err(|_| SyncError::InvalidConfig("failed to normalize HTTP scheme".to_string()))?;
        Ok(parsed.as_str().trim_end_matches('/').to_string())
    }

    /// Derives the normalized WS(S) base URL with trailing slashes removed.
    pub fn normalized_ws_base(&self) -> Result<String, SyncError> {
        let (mut parsed, is_tls) = self.parse_base_url()?;
        let scheme = if is_tls { "wss" } else { "ws" };
        parsed
            .set_scheme(scheme)
            .map_err(|_| SyncError::InvalidConfig("failed to normalize WS scheme".to_string()))?;
        Ok(parsed.as_str().trim_end_matches('/').to_string())
    }

    /// Derives the WebSocket sync endpoint URL (`{ws_base}/v1/ws`).
    pub fn ws_url(&self) -> Result<String, SyncError> {
        Ok(format!("{}/v1/ws", self.normalized_ws_base()?))
    }

    /// Derives the unauthenticated health endpoint URL (`{http_base}/health`).
    pub fn health_url(&self) -> Result<String, SyncError> {
        Ok(format!("{}/health", self.normalized_http_base()?))
    }

    /// Derives the content-addressed blob endpoint URL (`{http_base}/v1/blobs/{sha256}`).
    pub fn blob_url(&self, sha256: &str) -> Result<String, SyncError> {
        validate_sha256_hex(sha256)?;
        Ok(format!("{}/v1/blobs/{sha256}", self.normalized_http_base()?))
    }

    /// Derives the content-addressed relay file endpoint URL (`{http_base}/v1/files/{sha256}`).
    pub fn file_url(&self, sha256: &str) -> Result<String, SyncError> {
        validate_sha256_hex(sha256)?;
        Ok(format!("{}/v1/files/{sha256}", self.normalized_http_base()?))
    }

    /// Computes a deterministic 64-char hex namespace digest isolating persisted sync state
    /// (cursor + outbound queue) by normalized Relay URL and sync identity (`device_id`,
    /// `platform`, and SHA-256 of the Bearer token). Raw tokens are never exposed.
    pub fn sync_namespace(&self) -> Result<String, SyncError> {
        self.validate()?;
        let normalized_base = self.normalized_http_base()?;
        let token_hash = sha256_hex(self.token.as_bytes());
        let platform = match self.platform {
            DevicePlatform::Macos => "macos",
            DevicePlatform::Windows => "windows",
            DevicePlatform::Ios => "ios",
            DevicePlatform::Linux => "linux",
        };
        let material = format!(
            "palex-relay-ns-v1\0{normalized_base}\0{}\0{platform}\0{token_hash}",
            self.device_id.trim()
        );
        Ok(sha256_hex(material.as_bytes()))
    }

    /// Derives a deterministic isolated state file path for this Relay target and identity.
    pub fn scoped_state_path(&self, base_path: &Path) -> Result<PathBuf, SyncError> {
        let namespace = self.sync_namespace()?;
        Ok(derive_scoped_state_path(base_path, &namespace))
    }

    /// Builds a sensitive `Authorization: Bearer <token>` header without leaking the token on error.
    pub(crate) fn authorization_header_value(&self) -> Result<HeaderValue, SyncError> {
        if self.token.is_empty() {
            return Err(SyncError::InvalidConfig(
                "token must not be empty".to_string(),
            ));
        }
        if self.token.bytes().any(|byte| byte.is_ascii_whitespace()) {
            return Err(SyncError::InvalidConfig(
                "token must not contain whitespace characters".to_string(),
            ));
        }
        let mut header_val = HeaderValue::from_str(&format!("Bearer {}", self.token)).map_err(
            |_| {
                SyncError::InvalidConfig(
                    "token contains invalid HTTP header characters".to_string(),
                )
            },
        )?;
        header_val.set_sensitive(true);
        Ok(header_val)
    }

    fn parse_base_url(&self) -> Result<(Url, bool), SyncError> {
        let trimmed = self.relay_url.trim();
        if trimmed.is_empty() {
            return Err(SyncError::InvalidConfig(
                "relay_url must not be empty".to_string(),
            ));
        }

        let mut parsed = Url::parse(trimmed).map_err(|err| {
            SyncError::InvalidConfig(format!("invalid relay_url syntax: {err}"))
        })?;

        let is_tls = match parsed.scheme() {
            "http" | "ws" => false,
            "https" | "wss" => true,
            other => {
                return Err(SyncError::InvalidConfig(format!(
                    "unsupported relay_url scheme '{other}' (expected http, https, ws, or wss)"
                )));
            }
        };

        if !parsed.has_host() {
            return Err(SyncError::InvalidConfig(
                "relay_url must include a valid host".to_string(),
            ));
        }
        if !parsed.username().is_empty() || parsed.password().is_some() {
            return Err(SyncError::InvalidConfig(
                "relay_url must not contain embedded credentials".to_string(),
            ));
        }
        if parsed.query().is_some() || parsed.fragment().is_some() {
            return Err(SyncError::InvalidConfig(
                "relay_url must not contain query parameters or fragments".to_string(),
            ));
        }

        let mut clean_path = parsed.path().trim_end_matches('/').to_string();
        if clean_path.ends_with("/v1/ws") {
            clean_path.truncate(clean_path.len() - "/v1/ws".len());
        }
        let clean_path = clean_path.trim_end_matches('/');
        parsed.set_path(clean_path);

        Ok((parsed, is_tls))
    }
}

/// Returns `true` if `digest` is strictly 64 lowercase ASCII hex characters (`[0-9a-f]{64}`).
pub fn is_valid_sha256_hex(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// Validates a content-addressed SHA-256 hex digest.
pub fn validate_sha256_hex(digest: &str) -> Result<(), SyncError> {
    if is_valid_sha256_hex(digest) {
        Ok(())
    } else {
        Err(SyncError::InvalidDigest(
            "expected 64 lowercase hexadecimal characters".to_string(),
        ))
    }
}

/// Derives a deterministic file path isolated to `namespace` from a base file or directory path.
///
/// - If `base_path` ends with `.json`, returns `<parent>/<stem>.<ns32>.json`.
/// - Otherwise treats `base_path` as a directory and returns `<base_path>/relay-<ns32>.json`.
pub fn derive_scoped_state_path(base_path: &Path, namespace: &str) -> PathBuf {
    let digest = if is_valid_sha256_hex(namespace) {
        namespace.to_string()
    } else {
        sha256_hex(namespace.as_bytes())
    };
    let short_ns = &digest[..32];
    let is_json_file = base_path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("json"));
    if is_json_file {
        let stem = base_path
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("sync-state");
        base_path.with_file_name(format!("{stem}.{short_ns}.json"))
    } else {
        base_path.join(format!("relay-{short_ns}.json"))
    }
}

/// Computes the lowercase hex-encoded SHA-256 digest of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    encode_lower_hex(&digest)
}

/// Encodes raw bytes into lowercase ASCII hexadecimal characters.
pub(crate) fn encode_lower_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_all_supported_schemes_and_strips_slashes() {
        let cases = [
            (
                "http://127.0.0.1:8787/",
                "ws://127.0.0.1:8787/v1/ws",
                "http://127.0.0.1:8787/health",
                "http://127.0.0.1:8787/v1/blobs/",
            ),
            (
                "https://relay.example.com///",
                "wss://relay.example.com/v1/ws",
                "https://relay.example.com/health",
                "https://relay.example.com/v1/blobs/",
            ),
            (
                "ws://198.51.100.9:8080/v1/ws",
                "ws://198.51.100.9:8080/v1/ws",
                "http://198.51.100.9:8080/health",
                "http://198.51.100.9:8080/v1/blobs/",
            ),
            (
                "wss://relay.example.com:8443/subpath/",
                "wss://relay.example.com:8443/subpath/v1/ws",
                "https://relay.example.com:8443/subpath/health",
                "https://relay.example.com:8443/subpath/v1/blobs/",
            ),
        ];

        for (input, expected_ws, expected_health, expected_blob_prefix) in cases {
            let cfg = SyncConfig::new(input, "secret-token", "dev-1", DevicePlatform::Macos);
            assert_eq!(cfg.ws_url().expect("ws_url"), expected_ws);
            assert_eq!(cfg.health_url().expect("health_url"), expected_health);
            assert_eq!(
                cfg.blob_url(AUTH_PROBE_DIGEST).expect("blob_url"),
                format!("{expected_blob_prefix}{AUTH_PROBE_DIGEST}")
            );
        }
    }

    #[test]
    fn rejects_invalid_schemes_hosts_and_url_credentials() {
        let invalid_urls = [
            "",
            "relay.example.com",
            "ftp://relay.example.com",
            "file:///tmp/relay",
            "https://",
            "https://user:pass@relay.example.com",
            "https://relay.example.com?token=leak",
            "https://relay.example.com#frag",
        ];

        for raw in invalid_urls {
            let cfg = SyncConfig::new(raw, "tok", "dev-1", DevicePlatform::Windows);
            assert!(
                matches!(cfg.validate(), Err(SyncError::InvalidConfig(_))),
                "expected invalid config for '{raw}'"
            );
        }
    }

    #[test]
    fn debug_redacts_token_completely() {
        let secret = "super-secret-bearer-token-9999";
        let cfg = SyncConfig::new(
            "https://relay.example.com",
            secret,
            "mac-studio",
            DevicePlatform::Macos,
        );
        let debug_str = format!("{cfg:?}");
        assert!(debug_str.contains("[REDACTED]"));
        assert!(!debug_str.contains(secret));
    }

    #[test]
    fn rejects_empty_whitespace_and_invalid_header_tokens_without_leaking() {
        let bad_tokens = [
            ("", ""),
            ("   ", ""),
            ("secret with spaces", "secret"),
            ("secret\ttab", "secret"),
            (" leading-secret", "leading-secret"),
            ("trailing-secret ", "trailing-secret"),
            ("leak-me-not\r\nX-Injected: 1", "leak-me-not"),
            ("ctrl\x07secret", "ctrl"),
        ];

        for (bad_token, needle) in bad_tokens {
            let cfg = SyncConfig::new(
                "https://relay.example.com",
                bad_token,
                "dev-1",
                DevicePlatform::Macos,
            );
            let err = cfg
                .validate()
                .expect_err("empty, whitespace, or control-char token must fail");
            assert!(matches!(err, SyncError::InvalidConfig(_)));
            let msg = err.to_string();
            if !needle.is_empty() {
                assert!(!msg.contains(needle), "token leaked in error: {msg}");
            }
            assert!(!msg.contains("X-Injected"));
        }
    }

    #[test]
    fn validates_strict_64_lowercase_hex_sha256() {
        let digest = sha256_hex(b"palex-blob");
        assert!(is_valid_sha256_hex(&digest));
        assert!(!is_valid_sha256_hex(&digest.to_uppercase()));
        assert!(!is_valid_sha256_hex("deadbeef"));
        assert!(!is_valid_sha256_hex(&format!("../{}", &digest[3..])));
    }

    #[test]
    fn sync_namespace_normalizes_urls_and_isolates_server_and_identity() {
        let secret_a = "super-secret-token-alpha";
        let secret_b = "super-secret-token-beta";

        let base_a1 = SyncConfig::new(
            "http://127.0.0.1:8787/",
            secret_a,
            "dev-1",
            DevicePlatform::Windows,
        );
        let base_a2 = SyncConfig::new(
            "ws://127.0.0.1:8787/v1/ws",
            secret_a,
            "dev-1",
            DevicePlatform::Windows,
        );
        let different_server = SyncConfig::new(
            "http://127.0.0.1:8788",
            secret_a,
            "dev-1",
            DevicePlatform::Windows,
        );
        let different_device = SyncConfig::new(
            "http://127.0.0.1:8787",
            secret_a,
            "dev-2",
            DevicePlatform::Windows,
        );
        let different_token = SyncConfig::new(
            "http://127.0.0.1:8787",
            secret_b,
            "dev-1",
            DevicePlatform::Windows,
        );

        let ns_a1 = base_a1.sync_namespace().expect("ns a1");
        let ns_a2 = base_a2.sync_namespace().expect("ns a2");
        let ns_srv = different_server.sync_namespace().expect("ns srv");
        let ns_dev = different_device.sync_namespace().expect("ns dev");
        let ns_tok = different_token.sync_namespace().expect("ns tok");

        assert_eq!(ns_a1, ns_a2);
        assert_ne!(ns_a1, ns_srv);
        assert_ne!(ns_a1, ns_dev);
        assert_ne!(ns_a1, ns_tok);
        assert!(!ns_a1.contains(secret_a));

        let json_base = PathBuf::from("data/sync-state.json");
        let scoped_json_a = base_a1.scoped_state_path(&json_base).expect("scoped json a");
        let scoped_json_b = different_server
            .scoped_state_path(&json_base)
            .expect("scoped json b");
        assert_ne!(scoped_json_a, scoped_json_b);
        assert!(scoped_json_a.to_string_lossy().ends_with(".json"));
        assert!(!scoped_json_a.to_string_lossy().contains(secret_a));

        let dir_base = PathBuf::from("data/sync-states");
        let scoped_dir_a = base_a1.scoped_state_path(&dir_base).expect("scoped dir a");
        let scoped_dir_b = different_server
            .scoped_state_path(&dir_base)
            .expect("scoped dir b");
        assert_ne!(scoped_dir_a, scoped_dir_b);
        assert_eq!(scoped_dir_a.parent(), Some(dir_base.as_path()));
    }
}
