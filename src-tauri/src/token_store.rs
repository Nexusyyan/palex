//! Secure OS Keychain / Credential Manager storage for Relay and LAN P2P sync secrets.
//!
//! Raw tokens and pairing keys are never written to `settings.json`, never logged, and never
//! sent back over IPC.

use std::fmt;
use std::sync::Mutex;

use palex_sync::lan::{MAX_PAIRING_SECRET_LEN, MIN_PAIRING_SECRET_LEN};

/// Default Keychain / Credential Manager service identifier.
pub const DEFAULT_KEYRING_SERVICE: &str = "io.github.nexusyyan.palex";

/// Environment variable allowing automated tests to isolate Keychain operations.
pub const KEYRING_SERVICE_ENV: &str = "PALEX_KEYRING_SERVICE";

/// Account name used inside the OS Keychain / Credential Manager for the Relay Bearer token.
pub const RELAY_TOKEN_ACCOUNT: &str = "relay-bearer-token";

/// Account name used inside the OS Keychain / Credential Manager for the LAN P2P pairing secret.
pub const LAN_SECRET_ACCOUNT: &str = "lan-p2p-secret";

/// Trims and validates a relay Bearer token without echoing secrets into error messages.
pub fn validate_and_trim_token(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("sync token must not be empty".to_string());
    }
    if trimmed
        .bytes()
        .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
    {
        return Err("sync token must not contain whitespace or control characters".to_string());
    }
    Ok(trimmed.to_string())
}

/// Trims and validates a LAN P2P pairing secret without ever echoing secrets in error messages.
pub fn validate_and_trim_lan_secret(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.bytes().any(|b| b.is_ascii_control()) || trimmed.chars().any(char::is_control) {
        return Err("LAN pairing key must not contain control characters".to_string());
    }
    if trimmed.chars().count() < MIN_PAIRING_SECRET_LEN {
        return Err(format!(
            "LAN pairing key must be at least {MIN_PAIRING_SECRET_LEN} characters"
        ));
    }
    if trimmed.len() > MAX_PAIRING_SECRET_LEN {
        return Err(format!(
            "LAN pairing key must not exceed {MAX_PAIRING_SECRET_LEN} bytes"
        ));
    }
    Ok(trimmed.to_string())
}

/// Abstract secret storage backend for dual independent sync credentials (Relay token & LAN key).
pub trait TokenStore: Send + Sync {
    /// Retrieves the stored Relay Bearer token if present.
    fn get_token(&self) -> Result<Option<String>, String>;

    /// Validates and stores a Relay Bearer token securely.
    fn set_token(&self, token: &str) -> Result<(), String>;

    /// Removes any stored Relay Bearer token cleanly (idempotent if already absent).
    fn delete_token(&self) -> Result<(), String>;

    /// Returns `true` if a non-empty Relay Bearer token is currently stored.
    fn has_token(&self) -> Result<bool, String> {
        Ok(self.get_token()?.is_some())
    }

    /// Retrieves the stored LAN P2P pairing secret if present.
    fn get_lan_secret(&self) -> Result<Option<String>, String>;

    /// Validates and stores a LAN P2P pairing secret securely.
    fn set_lan_secret(&self, secret: &str) -> Result<(), String>;

    /// Removes any stored LAN P2P pairing secret cleanly (idempotent if already absent).
    fn delete_lan_secret(&self) -> Result<(), String>;

    /// Returns `true` if a non-empty LAN P2P pairing secret is currently stored.
    fn has_lan_secret(&self) -> Result<bool, String> {
        Ok(self.get_lan_secret()?.is_some())
    }
}

/// OS-native Keychain (macOS) / Credential Manager (Windows) store backed by `keyring`.
pub struct KeyringTokenStore {
    service: String,
    account: String,
    lan_account: String,
}

impl fmt::Debug for KeyringTokenStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeyringTokenStore")
            .field("service", &self.service)
            .field("account", &self.account)
            .field("lan_account", &self.lan_account)
            .finish()
    }
}

impl KeyringTokenStore {
    /// Creates a store targeting `service`, Relay `account`, and the default LAN secret account.
    pub fn new(service: impl Into<String>, account: impl Into<String>) -> Self {
        Self {
            service: service.into(),
            account: account.into(),
            lan_account: LAN_SECRET_ACCOUNT.to_string(),
        }
    }

    /// Creates a store using `PALEX_KEYRING_SERVICE` if set and non-empty, otherwise the default service.
    pub fn from_env() -> Self {
        let service = std::env::var(KEYRING_SERVICE_ENV)
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| DEFAULT_KEYRING_SERVICE.to_string());
        Self::new(service, RELAY_TOKEN_ACCOUNT)
    }

    /// Returns the configured Keychain service identifier.
    pub fn service(&self) -> &str {
        &self.service
    }

    fn entry_for(&self, account: &str) -> Result<keyring::Entry, String> {
        keyring::Entry::new(&self.service, account)
            .map_err(|err| format!("failed to initialize OS keychain entry: {err}"))
    }
}

impl TokenStore for KeyringTokenStore {
    fn get_token(&self) -> Result<Option<String>, String> {
        let entry = self.entry_for(&self.account)?;
        match entry.get_password() {
            Ok(secret) => {
                let trimmed = secret.trim();
                if trimmed.is_empty() {
                    Ok(None)
                } else {
                    Ok(Some(trimmed.to_string()))
                }
            }
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(err) => Err(format!("failed to read sync token from OS keychain: {err}")),
        }
    }

    fn set_token(&self, token: &str) -> Result<(), String> {
        let cleaned = validate_and_trim_token(token)?;
        let entry = self.entry_for(&self.account)?;
        entry
            .set_password(&cleaned)
            .map_err(|err| format!("failed to save sync token to OS keychain: {err}"))
    }

    fn delete_token(&self) -> Result<(), String> {
        let entry = self.entry_for(&self.account)?;
        match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(err) => Err(format!(
                "failed to remove sync token from OS keychain: {err}"
            )),
        }
    }

    fn get_lan_secret(&self) -> Result<Option<String>, String> {
        let entry = self.entry_for(&self.lan_account)?;
        match entry.get_password() {
            Ok(secret) => {
                let trimmed = secret.trim();
                if trimmed.is_empty() {
                    Ok(None)
                } else {
                    Ok(Some(trimmed.to_string()))
                }
            }
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(err) => Err(format!(
                "failed to read LAN pairing key from OS keychain: {err}"
            )),
        }
    }

    fn set_lan_secret(&self, secret: &str) -> Result<(), String> {
        let cleaned = validate_and_trim_lan_secret(secret)?;
        let entry = self.entry_for(&self.lan_account)?;
        entry
            .set_password(&cleaned)
            .map_err(|err| format!("failed to save LAN pairing key to OS keychain: {err}"))
    }

    fn delete_lan_secret(&self) -> Result<(), String> {
        let entry = self.entry_for(&self.lan_account)?;
        match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(err) => Err(format!(
                "failed to remove LAN pairing key from OS keychain: {err}"
            )),
        }
    }
}

/// In-memory [`TokenStore`] used by unit tests and isolated end-to-end tests.
#[derive(Default)]
pub struct MemoryTokenStore {
    token: Mutex<Option<String>>,
    lan_secret: Mutex<Option<String>>,
}

impl fmt::Debug for MemoryTokenStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let has_token = self.has_token().unwrap_or(false);
        let has_lan_secret = self.has_lan_secret().unwrap_or(false);
        f.debug_struct("MemoryTokenStore")
            .field("has_token", &has_token)
            .field("token", &"[REDACTED]")
            .field("has_lan_secret", &has_lan_secret)
            .field("lan_secret", &"[REDACTED]")
            .finish()
    }
}

impl MemoryTokenStore {
    /// Creates an empty in-memory token store.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates an in-memory store pre-populated with a validated Relay Bearer token.
    pub fn with_token(token: impl AsRef<str>) -> Result<Self, String> {
        let store = Self::new();
        store.set_token(token.as_ref())?;
        Ok(store)
    }

    /// Creates an in-memory store pre-populated with a validated LAN P2P pairing secret.
    pub fn with_lan_secret(secret: impl AsRef<str>) -> Result<Self, String> {
        let store = Self::new();
        store.set_lan_secret(secret.as_ref())?;
        Ok(store)
    }

    /// Creates an in-memory store pre-populated with optional Relay token and LAN secret.
    pub fn with_credentials(
        token: Option<&str>,
        lan_secret: Option<&str>,
    ) -> Result<Self, String> {
        let store = Self::new();
        if let Some(tok) = token {
            store.set_token(tok)?;
        }
        if let Some(secret) = lan_secret {
            store.set_lan_secret(secret)?;
        }
        Ok(store)
    }
}

impl TokenStore for MemoryTokenStore {
    fn get_token(&self) -> Result<Option<String>, String> {
        self.token
            .lock()
            .map(|guard| guard.clone())
            .map_err(|_| "token store lock poisoned".to_string())
    }

    fn set_token(&self, token: &str) -> Result<(), String> {
        let cleaned = validate_and_trim_token(token)?;
        let mut guard = self
            .token
            .lock()
            .map_err(|_| "token store lock poisoned".to_string())?;
        *guard = Some(cleaned);
        Ok(())
    }

    fn delete_token(&self) -> Result<(), String> {
        let mut guard = self
            .token
            .lock()
            .map_err(|_| "token store lock poisoned".to_string())?;
        *guard = None;
        Ok(())
    }

    fn get_lan_secret(&self) -> Result<Option<String>, String> {
        self.lan_secret
            .lock()
            .map(|guard| guard.clone())
            .map_err(|_| "token store lock poisoned".to_string())
    }

    fn set_lan_secret(&self, secret: &str) -> Result<(), String> {
        let cleaned = validate_and_trim_lan_secret(secret)?;
        let mut guard = self
            .lan_secret
            .lock()
            .map_err(|_| "token store lock poisoned".to_string())?;
        *guard = Some(cleaned);
        Ok(())
    }

    fn delete_lan_secret(&self) -> Result<(), String> {
        let mut guard = self
            .lan_secret
            .lock()
            .map_err(|_| "token store lock poisoned".to_string())?;
        *guard = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_token_store_roundtrips_independent_secrets_and_redacts_debug() {
        let store = MemoryTokenStore::new();
        assert!(!store.has_token().expect("has_token"));
        assert!(!store.has_lan_secret().expect("has_lan_secret"));
        assert_eq!(store.get_token().expect("get_token"), None);
        assert_eq!(store.get_lan_secret().expect("get_lan_secret"), None);

        store
            .set_token("  palex-secret-token-42  ")
            .expect("set valid token");
        store
            .set_lan_secret("  palex-lan-pairing-key-99  ")
            .expect("set valid lan secret");

        assert!(store.has_token().expect("has_token"));
        assert!(store.has_lan_secret().expect("has_lan_secret"));
        assert_eq!(
            store.get_token().expect("get_token").as_deref(),
            Some("palex-secret-token-42")
        );
        assert_eq!(
            store.get_lan_secret().expect("get_lan_secret").as_deref(),
            Some("palex-lan-pairing-key-99")
        );

        let debug = format!("{store:?}");
        assert!(debug.contains("[REDACTED]"));
        assert!(!debug.contains("palex-secret-token-42"));
        assert!(!debug.contains("palex-lan-pairing-key-99"));

        // Deleting relay token must NEVER affect LAN secret.
        store.delete_token().expect("delete token");
        assert!(!store.has_token().expect("has_token"));
        assert!(store.has_lan_secret().expect("lan secret preserved"));
        assert_eq!(
            store.get_lan_secret().expect("get_lan_secret").as_deref(),
            Some("palex-lan-pairing-key-99")
        );
        // Deleting an already absent token is idempotent.
        store.delete_token().expect("delete token again");

        // Re-setting relay token and deleting LAN secret must NEVER affect relay token.
        store
            .set_token("palex-relay-preserved-77")
            .expect("restore token");
        store.delete_lan_secret().expect("delete lan secret");
        assert!(!store.has_lan_secret().expect("lan secret removed"));
        assert!(store.has_token().expect("relay token preserved"));
        assert_eq!(
            store.get_token().expect("get_token").as_deref(),
            Some("palex-relay-preserved-77")
        );
        // Deleting an already absent LAN secret is idempotent.
        store.delete_lan_secret().expect("delete lan secret again");
    }

    #[test]
    fn rejects_empty_whitespace_and_control_tokens_without_leaking() {
        for bad in ["", "   ", "bad token", "bad\ttoken", "bad\r\ntoken"] {
            let err = validate_and_trim_token(bad).expect_err("must reject invalid token");
            assert!(!err.contains("bad"));
            assert!(!err.contains("token-value"));
        }
    }

    #[test]
    fn validates_lan_secret_length_and_control_chars_without_leaking() {
        assert_eq!(
            validate_and_trim_lan_secret("  palex-a1b2-c3d4  ").expect("valid key"),
            "palex-a1b2-c3d4"
        );
        assert_eq!(
            validate_and_trim_lan_secret("  warm studio key phrase  ").expect("valid passphrase"),
            "warm studio key phrase"
        );

        let too_long = "k".repeat(MAX_PAIRING_SECRET_LEN + 1);
        for (bad, needle) in [
            ("", None),
            ("       ", None),
            ("short77", Some("short77")),
            ("  tiny  ", Some("tiny")),
            ("secret\nnewline", Some("newline")),
            ("secret\rreturn", Some("return")),
            ("secret\ttabkey", Some("tabkey")),
            ("secret\x07bellkey", Some("bellkey")),
            (too_long.as_str(), Some("kkkk")),
        ] {
            let err = validate_and_trim_lan_secret(bad).expect_err("must reject invalid lan key");
            if let Some(secret_piece) = needle {
                assert!(
                    !err.contains(secret_piece),
                    "error must never echo secret: {err}"
                );
            }
        }
    }
}
