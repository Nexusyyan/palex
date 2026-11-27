//! Secure OS Keychain / Credential Manager storage for the relay Bearer token.
//!
//! Raw tokens are never written to `settings.json`, never logged, and never sent back over IPC.

use std::fmt;
use std::sync::Mutex;

/// Default Keychain / Credential Manager service identifier.
pub const DEFAULT_KEYRING_SERVICE: &str = "io.github.nexusyyan.palex";

/// Environment variable allowing automated tests to isolate Keychain operations.
pub const KEYRING_SERVICE_ENV: &str = "PALEX_KEYRING_SERVICE";

/// Account name used inside the OS Keychain / Credential Manager service.
pub const RELAY_TOKEN_ACCOUNT: &str = "relay-bearer-token";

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

/// Abstract secret storage backend for the relay Bearer token.
pub trait TokenStore: Send + Sync {
    /// Retrieves the stored Bearer token if present.
    fn get_token(&self) -> Result<Option<String>, String>;

    /// Validates and stores a Bearer token securely.
    fn set_token(&self, token: &str) -> Result<(), String>;

    /// Removes any stored Bearer token cleanly (idempotent if already absent).
    fn delete_token(&self) -> Result<(), String>;

    /// Returns `true` if a non-empty token is currently stored.
    fn has_token(&self) -> Result<bool, String> {
        Ok(self.get_token()?.is_some())
    }
}

/// OS-native Keychain (macOS) / Credential Manager (Windows) token store backed by `keyring`.
pub struct KeyringTokenStore {
    service: String,
    account: String,
}

impl fmt::Debug for KeyringTokenStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeyringTokenStore")
            .field("service", &self.service)
            .field("account", &self.account)
            .finish()
    }
}

impl KeyringTokenStore {
    /// Creates a store targeting `service` and `account`.
    pub fn new(service: impl Into<String>, account: impl Into<String>) -> Self {
        Self {
            service: service.into(),
            account: account.into(),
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

    fn entry(&self) -> Result<keyring::Entry, String> {
        keyring::Entry::new(&self.service, &self.account)
            .map_err(|err| format!("failed to initialize OS keychain entry: {err}"))
    }
}

impl TokenStore for KeyringTokenStore {
    fn get_token(&self) -> Result<Option<String>, String> {
        let entry = self.entry()?;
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
        let entry = self.entry()?;
        entry
            .set_password(&cleaned)
            .map_err(|err| format!("failed to save sync token to OS keychain: {err}"))
    }

    fn delete_token(&self) -> Result<(), String> {
        let entry = self.entry()?;
        match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(err) => Err(format!(
                "failed to remove sync token from OS keychain: {err}"
            )),
        }
    }
}

/// In-memory [`TokenStore`] used by unit tests and isolated end-to-end tests.
#[derive(Default)]
pub struct MemoryTokenStore {
    token: Mutex<Option<String>>,
}

impl fmt::Debug for MemoryTokenStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let has_token = self.has_token().unwrap_or(false);
        f.debug_struct("MemoryTokenStore")
            .field("has_token", &has_token)
            .field("token", &"[REDACTED]")
            .finish()
    }
}

impl MemoryTokenStore {
    /// Creates an empty in-memory token store.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates an in-memory token store pre-populated with a validated token.
    pub fn with_token(token: impl AsRef<str>) -> Result<Self, String> {
        let store = Self::new();
        store.set_token(token.as_ref())?;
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_token_store_roundtrips_and_redacts_debug() {
        let store = MemoryTokenStore::new();
        assert!(!store.has_token().expect("has_token"));
        assert_eq!(store.get_token().expect("get_token"), None);

        store
            .set_token("  palex-secret-token-42  ")
            .expect("set valid token");
        assert!(store.has_token().expect("has_token"));
        assert_eq!(
            store.get_token().expect("get_token").as_deref(),
            Some("palex-secret-token-42")
        );

        let debug = format!("{store:?}");
        assert!(debug.contains("[REDACTED]"));
        assert!(!debug.contains("palex-secret-token-42"));

        store.delete_token().expect("delete");
        assert!(!store.has_token().expect("has_token"));
        // Deleting an already absent token is idempotent.
        store.delete_token().expect("delete again");
    }

    #[test]
    fn rejects_empty_whitespace_and_control_tokens_without_leaking() {
        for bad in ["", "   ", "bad token", "bad\ttoken", "bad\r\ntoken"] {
            let err = validate_and_trim_token(bad).expect_err("must reject invalid token");
            assert!(!err.contains("bad"));
            assert!(!err.contains("token-value"));
        }
    }
}
