//! Secure OS Keychain / Credential Manager storage for Relay, LAN P2P, and provider secrets.
//!
//! Raw tokens, pairing keys, and provider API keys are never written to `settings.json`,
//! never logged, and never sent back over IPC.

use std::collections::BTreeMap;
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

/// Keychain account prefix for provider-scoped secrets (`provider:<provider_id>:<key>`).
pub const PROVIDER_SECRET_PREFIX: &str = "provider:";

/// Maximum length in characters for a provider identifier or secret key segment.
pub const MAX_PROVIDER_SEGMENT_LEN: usize = 64;

/// Maximum byte length for a provider-scoped secret value.
pub const MAX_PROVIDER_SECRET_LEN: usize = 4096;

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

/// Validates a provider identifier or key segment used in OS Keychain account names.
///
/// Segments must be non-empty, at most 64 characters, and contain only ASCII alphanumeric
/// characters plus `-`, `_`, or `.` (never `:`, whitespace, or control characters).
pub fn validate_provider_segment(raw: &str) -> Result<String, String> {
    if raw.is_empty() {
        return Err("provider secret identifier must not be empty".to_string());
    }
    if raw.len() > MAX_PROVIDER_SEGMENT_LEN {
        return Err(format!(
            "provider secret identifier must not exceed {MAX_PROVIDER_SEGMENT_LEN} characters"
        ));
    }
    if !raw
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(
            "provider secret identifier must contain only ASCII letters, digits, '-', '_', or '.'"
                .to_string(),
        );
    }
    Ok(raw.to_string())
}

/// Validates a provider-scoped secret value without ever echoing the secret in error messages.
pub fn validate_provider_secret(raw: &str) -> Result<String, String> {
    if raw.bytes().any(|b| b.is_ascii_control()) || raw.chars().any(char::is_control) {
        return Err("provider secret must not contain control characters".to_string());
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("provider secret must not be empty".to_string());
    }
    if trimmed.len() > MAX_PROVIDER_SECRET_LEN {
        return Err(format!(
            "provider secret must not exceed {MAX_PROVIDER_SECRET_LEN} bytes"
        ));
    }
    Ok(trimmed.to_string())
}

/// Formats and validates the isolated Keychain account name `provider:<provider_id>:<key>`.
pub fn provider_secret_account(provider_id: &str, key: &str) -> Result<String, String> {
    let clean_provider = validate_provider_segment(provider_id)?;
    let clean_key = validate_provider_segment(key)?;
    Ok(format!(
        "{PROVIDER_SECRET_PREFIX}{clean_provider}:{clean_key}"
    ))
}

/// Abstract secret storage backend for sync credentials and provider-scoped API keys.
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

    /// Retrieves a provider-scoped secret if present.
    fn get_provider_secret(&self, provider_id: &str, key: &str) -> Result<Option<String>, String>;

    /// Validates and stores a provider-scoped secret securely.
    fn set_provider_secret(&self, provider_id: &str, key: &str, value: &str) -> Result<(), String>;

    /// Removes a provider-scoped secret cleanly (idempotent if already absent).
    fn delete_provider_secret(&self, provider_id: &str, key: &str) -> Result<(), String>;

    /// Returns `true` if a non-empty provider-scoped secret is currently stored.
    fn has_provider_secret(&self, provider_id: &str, key: &str) -> Result<bool, String> {
        Ok(self.get_provider_secret(provider_id, key)?.is_some())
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

    fn get_provider_secret(&self, provider_id: &str, key: &str) -> Result<Option<String>, String> {
        let account = provider_secret_account(provider_id, key)?;
        let entry = self.entry_for(&account)?;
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
                "failed to read provider secret from OS keychain: {err}"
            )),
        }
    }

    fn set_provider_secret(&self, provider_id: &str, key: &str, value: &str) -> Result<(), String> {
        let account = provider_secret_account(provider_id, key)?;
        let cleaned = validate_provider_secret(value)?;
        let entry = self.entry_for(&account)?;
        entry
            .set_password(&cleaned)
            .map_err(|err| format!("failed to save provider secret to OS keychain: {err}"))
    }

    fn delete_provider_secret(&self, provider_id: &str, key: &str) -> Result<(), String> {
        let account = provider_secret_account(provider_id, key)?;
        let entry = self.entry_for(&account)?;
        match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(err) => Err(format!(
                "failed to remove provider secret from OS keychain: {err}"
            )),
        }
    }
}

/// In-memory [`TokenStore`] used by unit tests and isolated end-to-end tests.
#[derive(Default)]
pub struct MemoryTokenStore {
    token: Mutex<Option<String>>,
    lan_secret: Mutex<Option<String>>,
    provider_secrets: Mutex<BTreeMap<String, String>>,
}

impl fmt::Debug for MemoryTokenStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let has_token = self.has_token().unwrap_or(false);
        let has_lan_secret = self.has_lan_secret().unwrap_or(false);
        let provider_secret_count = self
            .provider_secrets
            .lock()
            .map(|guard| guard.len())
            .unwrap_or(0);
        f.debug_struct("MemoryTokenStore")
            .field("has_token", &has_token)
            .field("token", &"[REDACTED]")
            .field("has_lan_secret", &has_lan_secret)
            .field("lan_secret", &"[REDACTED]")
            .field("provider_secret_count", &provider_secret_count)
            .field("provider_secrets", &"[REDACTED]")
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
    pub fn with_credentials(token: Option<&str>, lan_secret: Option<&str>) -> Result<Self, String> {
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

    fn get_provider_secret(&self, provider_id: &str, key: &str) -> Result<Option<String>, String> {
        let account = provider_secret_account(provider_id, key)?;
        self.provider_secrets
            .lock()
            .map(|guard| guard.get(&account).cloned())
            .map_err(|_| "token store lock poisoned".to_string())
    }

    fn set_provider_secret(&self, provider_id: &str, key: &str, value: &str) -> Result<(), String> {
        let account = provider_secret_account(provider_id, key)?;
        let cleaned = validate_provider_secret(value)?;
        let mut guard = self
            .provider_secrets
            .lock()
            .map_err(|_| "token store lock poisoned".to_string())?;
        guard.insert(account, cleaned);
        Ok(())
    }

    fn delete_provider_secret(&self, provider_id: &str, key: &str) -> Result<(), String> {
        let account = provider_secret_account(provider_id, key)?;
        let mut guard = self
            .provider_secrets
            .lock()
            .map_err(|_| "token store lock poisoned".to_string())?;
        guard.remove(&account);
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
    fn provider_secrets_are_isolated_from_sync_credentials_and_each_other() {
        let store = MemoryTokenStore::with_credentials(
            Some("relay-bearer-xyz"),
            Some("lan-shared-secret-1234"),
        )
        .expect("seed sync credentials");

        assert!(
            !store
                .has_provider_secret("translator", "openai_api_key")
                .expect("absent openai key")
        );
        assert_eq!(
            store
                .get_provider_secret("translator", "openai_api_key")
                .expect("get absent openai key"),
            None
        );

        store
            .set_provider_secret("translator", "openai_api_key", "  sk-openai-test-999  ")
            .expect("set openai key");
        store
            .set_provider_secret("translator", "deepl_api_key", "deepl-auth-key-555:fx")
            .expect("set deepl key");
        store
            .set_provider_secret("custom-plugin.v1", "api_token", "plugin-secret-888")
            .expect("set plugin key");

        assert!(
            store
                .has_provider_secret("translator", "openai_api_key")
                .expect("has openai")
        );
        assert!(
            store
                .has_provider_secret("translator", "deepl_api_key")
                .expect("has deepl")
        );
        assert!(
            store
                .has_provider_secret("custom-plugin.v1", "api_token")
                .expect("has plugin")
        );
        assert_eq!(
            store
                .get_provider_secret("translator", "openai_api_key")
                .expect("get openai")
                .as_deref(),
            Some("sk-openai-test-999")
        );
        assert_eq!(
            store
                .get_provider_secret("translator", "deepl_api_key")
                .expect("get deepl")
                .as_deref(),
            Some("deepl-auth-key-555:fx")
        );
        assert_eq!(
            store
                .get_provider_secret("custom-plugin.v1", "api_token")
                .expect("get plugin")
                .as_deref(),
            Some("plugin-secret-888")
        );

        // Debug representation must redact all secret values.
        let debug = format!("{store:?}");
        assert!(debug.contains("[REDACTED]"));
        assert!(debug.contains("provider_secret_count: 3"));
        for secret in [
            "relay-bearer-xyz",
            "lan-shared-secret-1234",
            "sk-openai-test-999",
            "deepl-auth-key-555:fx",
            "plugin-secret-888",
        ] {
            assert!(!debug.contains(secret), "debug leaked secret: {debug}");
        }

        // Deleting one provider secret must never disturb other provider or sync secrets.
        store
            .delete_provider_secret("translator", "openai_api_key")
            .expect("delete openai");
        assert!(
            !store
                .has_provider_secret("translator", "openai_api_key")
                .expect("openai removed")
        );
        assert_eq!(
            store
                .get_provider_secret("translator", "deepl_api_key")
                .expect("deepl preserved")
                .as_deref(),
            Some("deepl-auth-key-555:fx")
        );
        assert_eq!(
            store
                .get_provider_secret("custom-plugin.v1", "api_token")
                .expect("plugin preserved")
                .as_deref(),
            Some("plugin-secret-888")
        );
        assert_eq!(
            store.get_token().expect("relay preserved").as_deref(),
            Some("relay-bearer-xyz")
        );
        assert_eq!(
            store.get_lan_secret().expect("lan preserved").as_deref(),
            Some("lan-shared-secret-1234")
        );
        // Deleting an already absent provider secret is idempotent.
        store
            .delete_provider_secret("translator", "openai_api_key")
            .expect("idempotent delete");

        // Deleting sync secrets must never disturb remaining provider secrets.
        store.delete_token().expect("delete relay");
        store.delete_lan_secret().expect("delete lan");
        assert!(
            store
                .has_provider_secret("translator", "deepl_api_key")
                .expect("deepl still intact")
        );
        assert!(
            store
                .has_provider_secret("custom-plugin.v1", "api_token")
                .expect("plugin still intact")
        );
    }

    #[test]
    fn validates_provider_segments_and_secrets_without_leaking() {
        assert_eq!(
            provider_secret_account("translator", "openai_api_key").expect("valid account"),
            "provider:translator:openai_api_key"
        );
        assert_eq!(
            provider_secret_account("my-ext.v2", "token_1").expect("valid dotted account"),
            "provider:my-ext.v2:token_1"
        );

        let max_segment = "a".repeat(MAX_PROVIDER_SEGMENT_LEN);
        assert_eq!(
            validate_provider_segment(&max_segment).expect("64-char segment"),
            max_segment
        );
        let too_long_segment = "z".repeat(MAX_PROVIDER_SEGMENT_LEN + 1);

        for (bad_seg, needle) in [
            ("", None),
            (" ", None),
            ("lead space", Some("lead")),
            ("provider:evil", Some("evil")),
            ("bad/slash", Some("slash")),
            ("bad\tseg", Some("seg")),
            ("non-ascii-\u{00e9}", Some("non-ascii")),
            (too_long_segment.as_str(), Some("zzzz")),
        ] {
            let err = validate_provider_segment(bad_seg).expect_err("must reject invalid segment");
            if let Some(piece) = needle {
                assert!(
                    !err.contains(piece),
                    "segment error must not echo input: {err}"
                );
            }
        }

        let max_secret = "s".repeat(MAX_PROVIDER_SECRET_LEN);
        assert_eq!(
            validate_provider_secret(&max_secret).expect("4096-byte secret"),
            max_secret
        );
        let too_long_secret = "s".repeat(MAX_PROVIDER_SECRET_LEN + 1);

        for (bad_secret, needle) in [
            ("", None),
            ("     ", None),
            ("sk-secret\nnewline", Some("sk-secret")),
            ("sk-secret\rreturn", Some("sk-secret")),
            ("sk-secret\ttab", Some("sk-secret")),
            ("sk-secret\x07bell", Some("sk-secret")),
            (too_long_secret.as_str(), Some("ssss")),
        ] {
            let err = validate_provider_secret(bad_secret).expect_err("must reject invalid secret");
            if let Some(piece) = needle {
                assert!(
                    !err.contains(piece),
                    "provider secret error must never echo secret: {err}"
                );
            }
        }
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
