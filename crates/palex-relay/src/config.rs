//! Configuration parsing and validation for palex-relay.

use std::fmt;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use crate::error::RelayError;

/// Default bind address matching `.env.example`.
pub const DEFAULT_BIND_ADDR: &str = "127.0.0.1:8787";

/// Default local data directory for SQLite WAL database and blobs.
pub const DEFAULT_DATA_DIR: &str = "./palex-relay-data";

/// Default disk blob quota in MiB.
pub const DEFAULT_MAX_BLOB_MB: u64 = 500;

/// Default clipboard item and orphan blob retention window in days.
pub const DEFAULT_TTL_DAYS: u64 = 7;

/// Default background TTL sweeper cadence in seconds (low idle wakeup rate).
pub const DEFAULT_SWEEP_INTERVAL_SECS: u64 = 300;

/// Default WebSocket Hello handshake timeout in seconds.
pub const DEFAULT_HELLO_TIMEOUT_SECS: u64 = 15;

/// Default per-chunk read/idle timeout for streaming blob/file uploads in seconds.
pub const DEFAULT_UPLOAD_IDLE_TIMEOUT_SECS: u64 = 30;

/// Default overall wall-clock timeout for a single streaming blob/file upload in seconds.
pub const DEFAULT_UPLOAD_TOTAL_TIMEOUT_SECS: u64 = 300;

/// Placeholder token shipped in `.env.example` that must be rejected at startup.
pub const PLACEHOLDER_TOKEN: &str = "YOUR_DEVICE_BEARER_TOKEN_HERE";

const BYTES_PER_MIB: u64 = 1024 * 1024;
const SECS_PER_DAY: u64 = 86_400;

/// Runtime configuration for a `palex-relay` instance.
#[derive(Clone, PartialEq, Eq)]
pub struct RelayConfig {
    pub bind_addr: SocketAddr,
    pub data_dir: PathBuf,
    pub bearer_token: String,
    pub max_blob_bytes: u64,
    pub ttl: Duration,
    pub sweep_interval: Duration,
    pub hello_timeout: Duration,
    pub upload_idle_timeout: Duration,
    pub upload_total_timeout: Duration,
}

impl fmt::Debug for RelayConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RelayConfig")
            .field("bind_addr", &self.bind_addr)
            .field("data_dir", &self.data_dir)
            .field("bearer_token", &"[REDACTED]")
            .field("max_blob_bytes", &self.max_blob_bytes)
            .field("ttl", &self.ttl)
            .field("sweep_interval", &self.sweep_interval)
            .field("hello_timeout", &self.hello_timeout)
            .field("upload_idle_timeout", &self.upload_idle_timeout)
            .field("upload_total_timeout", &self.upload_total_timeout)
            .finish()
    }
}

impl RelayConfig {
    /// Loads relay configuration from process environment variables.
    pub fn from_env() -> Result<Self, RelayError> {
        Self::from_lookup(|key| std::env::var(key).ok())
    }

    /// Loads relay configuration using a caller-supplied environment lookup function.
    pub fn from_lookup<F>(mut lookup: F) -> Result<Self, RelayError>
    where
        F: FnMut(&str) -> Option<String>,
    {
        let bind_raw = lookup("PALEX_RELAY_BIND")
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_BIND_ADDR.to_string());
        let bind_addr: SocketAddr = bind_raw.trim().parse().map_err(|err| {
            RelayError::Config(format!("invalid PALEX_RELAY_BIND '{bind_raw}': {err}"))
        })?;

        let data_dir = lookup("PALEX_RELAY_DATA_DIR")
            .filter(|v| !v.trim().is_empty())
            .map(|v| PathBuf::from(v.trim()))
            .unwrap_or_else(|| PathBuf::from(DEFAULT_DATA_DIR));

        let max_blob_mb = match lookup("PALEX_RELAY_MAX_BLOB_MB") {
            Some(raw) if !raw.trim().is_empty() => raw.trim().parse::<u64>().map_err(|err| {
                RelayError::Config(format!("invalid PALEX_RELAY_MAX_BLOB_MB '{raw}': {err}"))
            })?,
            _ => DEFAULT_MAX_BLOB_MB,
        };
        let max_blob_bytes = max_blob_mb.checked_mul(BYTES_PER_MIB).ok_or_else(|| {
            RelayError::Config("PALEX_RELAY_MAX_BLOB_MB overflows byte capacity".to_string())
        })?;

        let ttl_days = match lookup("PALEX_RELAY_TTL_DAYS") {
            Some(raw) if !raw.trim().is_empty() => raw.trim().parse::<u64>().map_err(|err| {
                RelayError::Config(format!("invalid PALEX_RELAY_TTL_DAYS '{raw}': {err}"))
            })?,
            _ => DEFAULT_TTL_DAYS,
        };
        let ttl_secs = ttl_days.checked_mul(SECS_PER_DAY).ok_or_else(|| {
            RelayError::Config("PALEX_RELAY_TTL_DAYS overflows duration".to_string())
        })?;

        let upload_idle_secs = match lookup("PALEX_RELAY_UPLOAD_IDLE_TIMEOUT_SECS") {
            Some(raw) if !raw.trim().is_empty() => raw.trim().parse::<u64>().map_err(|err| {
                RelayError::Config(format!(
                    "invalid PALEX_RELAY_UPLOAD_IDLE_TIMEOUT_SECS '{raw}': {err}"
                ))
            })?,
            _ => DEFAULT_UPLOAD_IDLE_TIMEOUT_SECS,
        };

        let upload_total_secs = match lookup("PALEX_RELAY_UPLOAD_TOTAL_TIMEOUT_SECS") {
            Some(raw) if !raw.trim().is_empty() => raw.trim().parse::<u64>().map_err(|err| {
                RelayError::Config(format!(
                    "invalid PALEX_RELAY_UPLOAD_TOTAL_TIMEOUT_SECS '{raw}': {err}"
                ))
            })?,
            _ => DEFAULT_UPLOAD_TOTAL_TIMEOUT_SECS,
        };

        let bearer_token = lookup("PALEX_RELAY_TOKEN").ok_or_else(|| {
            RelayError::Config("PALEX_RELAY_TOKEN environment variable is required".to_string())
        })?;

        let config = Self {
            bind_addr,
            data_dir,
            bearer_token,
            max_blob_bytes,
            ttl: Duration::from_secs(ttl_secs),
            sweep_interval: Duration::from_secs(DEFAULT_SWEEP_INTERVAL_SECS),
            hello_timeout: Duration::from_secs(DEFAULT_HELLO_TIMEOUT_SECS),
            upload_idle_timeout: Duration::from_secs(upload_idle_secs),
            upload_total_timeout: Duration::from_secs(upload_total_secs),
        };
        config.validate()?;
        Ok(config)
    }

    /// Creates a loopback test configuration bound to an ephemeral port (`127.0.0.1:0`).
    pub fn for_testing(data_dir: PathBuf, bearer_token: impl Into<String>) -> Self {
        Self {
            bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
            data_dir,
            bearer_token: bearer_token.into(),
            max_blob_bytes: DEFAULT_MAX_BLOB_MB * BYTES_PER_MIB,
            ttl: Duration::from_secs(DEFAULT_TTL_DAYS * SECS_PER_DAY),
            sweep_interval: Duration::from_secs(DEFAULT_SWEEP_INTERVAL_SECS),
            hello_timeout: Duration::from_secs(DEFAULT_HELLO_TIMEOUT_SECS),
            upload_idle_timeout: Duration::from_secs(DEFAULT_UPLOAD_IDLE_TIMEOUT_SECS),
            upload_total_timeout: Duration::from_secs(DEFAULT_UPLOAD_TOTAL_TIMEOUT_SECS),
        }
    }

    /// Validates all security and capacity invariants before starting the server.
    pub fn validate(&self) -> Result<(), RelayError> {
        if self.bearer_token.is_empty() {
            return Err(RelayError::Config(
                "PALEX_RELAY_TOKEN must not be empty".to_string(),
            ));
        }
        if self.bearer_token.bytes().any(|b| b.is_ascii_whitespace()) {
            return Err(RelayError::Config(
                "PALEX_RELAY_TOKEN must not contain ASCII whitespace".to_string(),
            ));
        }
        if self.bearer_token == PLACEHOLDER_TOKEN {
            return Err(RelayError::Config(
                "PALEX_RELAY_TOKEN must not use the example placeholder value".to_string(),
            ));
        }
        if self.max_blob_bytes == 0 {
            return Err(RelayError::Config(
                "max_blob_bytes must be greater than zero".to_string(),
            ));
        }
        if self.ttl.is_zero() {
            return Err(RelayError::Config(
                "ttl must be greater than zero".to_string(),
            ));
        }
        if self.sweep_interval.is_zero() {
            return Err(RelayError::Config(
                "sweep_interval must be greater than zero".to_string(),
            ));
        }
        if self.hello_timeout.is_zero() {
            return Err(RelayError::Config(
                "hello_timeout must be greater than zero".to_string(),
            ));
        }
        if self.upload_idle_timeout.is_zero() {
            return Err(RelayError::Config(
                "upload_idle_timeout must be greater than zero".to_string(),
            ));
        }
        if self.upload_total_timeout.is_zero() {
            return Err(RelayError::Config(
                "upload_total_timeout must be greater than zero".to_string(),
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    #[test]
    fn from_lookup_uses_defaults_with_valid_token() {
        let mut env = HashMap::new();
        env.insert("PALEX_RELAY_TOKEN", "test-secret-token-value");
        let cfg = RelayConfig::from_lookup(|k| env.get(k).map(|v| (*v).to_string()))
            .expect("valid config");

        assert_eq!(cfg.bind_addr, "127.0.0.1:8787".parse().unwrap());
        assert_eq!(cfg.data_dir, PathBuf::from("./palex-relay-data"));
        assert_eq!(cfg.max_blob_bytes, 500 * 1024 * 1024);
        assert_eq!(cfg.ttl, Duration::from_secs(7 * 86_400));
    }

    #[test]
    fn from_lookup_rejects_missing_empty_and_placeholder_token() {
        let empty: HashMap<&str, &str> = HashMap::new();
        assert!(RelayConfig::from_lookup(|k| empty.get(k).map(|v| (*v).to_string())).is_err());

        let mut blank = HashMap::new();
        blank.insert("PALEX_RELAY_TOKEN", "   ");
        assert!(RelayConfig::from_lookup(|k| blank.get(k).map(|v| (*v).to_string())).is_err());

        let mut placeholder = HashMap::new();
        placeholder.insert("PALEX_RELAY_TOKEN", PLACEHOLDER_TOKEN);
        assert!(
            RelayConfig::from_lookup(|k| placeholder.get(k).map(|v| (*v).to_string())).is_err()
        );

        for bad_ws in ["token with space", " leading", "trailing\n", "tab\there"] {
            let mut map = HashMap::new();
            map.insert("PALEX_RELAY_TOKEN", bad_ws);
            assert!(
                RelayConfig::from_lookup(|k| map.get(k).map(|v| (*v).to_string())).is_err(),
                "expected whitespace token '{bad_ws:?}' to be rejected"
            );
        }
    }

    #[test]
    fn debug_output_redacts_bearer_token() {
        let secret = "super-sensitive-relay-token-999";
        let cfg = RelayConfig::for_testing(PathBuf::from("/tmp/palex-test"), secret);
        let debug_str = format!("{cfg:?}");
        assert!(!debug_str.contains(secret));
        assert!(debug_str.contains("[REDACTED]"));
    }
}
