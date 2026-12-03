//! Secure credential storage for Relay, LAN P2P, and provider secrets.
//!
//! Raw tokens, pairing keys, and provider API keys are never written to `settings.json`,
//! never logged, and never sent back over IPC.
//!
//! Storage strategy by platform and signing mode:
//! - Windows and Apple TeamIdentifier-signed macOS builds use OS Credential Manager / Keychain
//!   wrapped in [`CachedTokenStore`] so repeated `get_settings()` calls never hammer the
//!   OS secret store (and macOS metadata existence checks avoid unlocking Keychain UI).
//! - Ad-hoc and self-signed macOS builds (which lack an Apple `TeamIdentifier`, causing legacy
//!   Login Keychain `partition_id` ACLs to fall back to a per-build `cdhash` that breaks on
//!   every update) use [`FileTokenStore`] backed by a strict `0600` file
//!   (`<data_dir>/secrets.json`) with optional one-time migration from legacy Keychain items.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use palex_sync::lan::{MAX_PAIRING_SECRET_LEN, MIN_PAIRING_SECRET_LEN};
use palex_tools::{DEEPL_API_KEY_NAME, OPENAI_API_KEY_NAME, TRANSLATOR_SECRET_NAMESPACE};
use serde::{Deserialize, Serialize};

/// Default Keychain / Credential Manager service identifier.
pub const DEFAULT_KEYRING_SERVICE: &str = "io.github.nexusyyan.palex";

/// Environment variable allowing automated tests to isolate Keychain operations.
pub const KEYRING_SERVICE_ENV: &str = "PALEX_KEYRING_SERVICE";

/// Optional override selecting the credential store backend (`"file"` or `"keyring"`).
pub const TOKEN_STORE_MODE_ENV: &str = "PALEX_TOKEN_STORE";

/// Filename for the private `0600` local credential file under `<data_dir>`.
pub const SECRETS_FILENAME: &str = "secrets.json";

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

static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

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

    #[cfg(target_os = "macos")]
    fn macos_account_exists(&self, account: &str) -> Option<bool> {
        macos_keychain_account_exists(&self.service, account)
    }
}

#[cfg(target_os = "macos")]
fn macos_keychain_account_exists(service: &str, account: &str) -> Option<bool> {
    // Query generic password attributes WITHOUT `-w` so macOS never triggers a Keychain password prompt.
    let output = std::process::Command::new("/usr/bin/security")
        .args(["find-generic-password", "-s", service, "-a", account])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if output.status.success() {
        return Some(true);
    }
    // Exit status 44 corresponds to `errSecItemNotFound`.
    if output.status.code() == Some(44) {
        return Some(false);
    }
    None
}

/// Parses `codesign -dv --verbose=2` stderr output and returns `true` when the binary
/// is ad-hoc signed or unsigned (lacking a certificate `Authority=`).
pub fn parse_codesign_is_adhoc(stderr: &str) -> bool {
    let mut has_authority = false;
    for line in stderr.lines() {
        let trimmed = line.trim();
        if trimmed.eq_ignore_ascii_case("Signature=adhoc") {
            return true;
        }
        if let Some(authority) = trimmed.strip_prefix("Authority=")
            && !authority.trim().is_empty()
        {
            has_authority = true;
        }
    }
    !has_authority
}

/// Parses `codesign -dv --verbose=2` stderr output and returns `true` only when the binary
/// carries both a certificate `Authority=` and a real Apple `TeamIdentifier=` (not `not set`).
///
/// macOS Login Keychain writes stable `teamid:<TeamID>` `partition_id` ACLs only for binaries
/// signed with an Apple-issued TeamIdentifier. Both ad-hoc and self-signed binaries have
/// `TeamIdentifier=not set`, causing `securityd` to pin `partition_id` to `cdhash:<hex>`,
/// which breaks across updates and re-prompts for Keychain access.
pub fn parse_codesign_has_stable_team_identity(stderr: &str) -> bool {
    let mut has_authority = false;
    let mut has_team_id = false;
    for line in stderr.lines() {
        let trimmed = line.trim();
        if trimmed.eq_ignore_ascii_case("Signature=adhoc") {
            return false;
        }
        if let Some(authority) = trimmed.strip_prefix("Authority=")
            && !authority.trim().is_empty()
        {
            has_authority = true;
        }
        if let Some(team_id) = trimmed.strip_prefix("TeamIdentifier=") {
            let team = team_id.trim();
            if !team.is_empty() && !team.eq_ignore_ascii_case("not set") {
                has_team_id = true;
            }
        }
    }
    has_authority && has_team_id
}

#[cfg(target_os = "macos")]
fn current_exe_has_stable_team_identity() -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let Ok(output) = std::process::Command::new("/usr/bin/codesign")
        .args(["-dv", "--verbose=2"])
        .arg(&exe)
        .stdin(std::process::Stdio::null())
        .output()
    else {
        return false;
    };
    if !output.status.success() {
        return false;
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    parse_codesign_has_stable_team_identity(&stderr)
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

    fn has_token(&self) -> Result<bool, String> {
        #[cfg(target_os = "macos")]
        if let Some(exists) = self.macos_account_exists(&self.account) {
            return Ok(exists);
        }
        Ok(self.get_token()?.is_some())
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

    fn has_lan_secret(&self) -> Result<bool, String> {
        #[cfg(target_os = "macos")]
        if let Some(exists) = self.macos_account_exists(&self.lan_account) {
            return Ok(exists);
        }
        Ok(self.get_lan_secret()?.is_some())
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

    fn has_provider_secret(&self, provider_id: &str, key: &str) -> Result<bool, String> {
        let _account = provider_secret_account(provider_id, key)?;
        #[cfg(target_os = "macos")]
        if let Some(exists) = self.macos_account_exists(&_account) {
            return Ok(exists);
        }
        Ok(self.get_provider_secret(provider_id, key)?.is_some())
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

#[derive(Debug, Clone, PartialEq, Eq)]
enum CachedEntry {
    /// Confirmed present via metadata check without unlocking or loading secret data.
    PresentUnloaded,
    /// Fully loaded secret value (`None` when confirmed absent).
    Loaded(Option<String>),
}

#[derive(Default)]
struct SecretCacheState {
    token: Option<CachedEntry>,
    lan_secret: Option<CachedEntry>,
    provider_secrets: BTreeMap<String, CachedEntry>,
}

/// Thread-safe in-memory write-through cache around any [`TokenStore`].
///
/// Prevents repeated `get_settings()` / `stamp_secret_flags()` calls from repeatedly
/// querying the OS secret store while preserving write-through durability.
pub struct CachedTokenStore<S: TokenStore> {
    inner: S,
    cache: Mutex<SecretCacheState>,
}

impl<S: TokenStore + fmt::Debug> fmt::Debug for CachedTokenStore<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CachedTokenStore")
            .field("inner", &self.inner)
            .field("cache", &"[REDACTED]")
            .finish()
    }
}

impl<S: TokenStore> CachedTokenStore<S> {
    /// Wraps `inner` with an initially empty write-through cache.
    pub fn new(inner: S) -> Self {
        Self {
            inner,
            cache: Mutex::new(SecretCacheState::default()),
        }
    }

    /// Returns a reference to the wrapped backing store (useful for diagnostics and tests).
    #[cfg(test)]
    pub fn inner(&self) -> &S {
        &self.inner
    }
}

impl<S: TokenStore> TokenStore for CachedTokenStore<S> {
    fn get_token(&self) -> Result<Option<String>, String> {
        if let Ok(guard) = self.cache.lock()
            && let Some(CachedEntry::Loaded(val)) = &guard.token
        {
            return Ok(val.clone());
        }
        let fetched = self.inner.get_token()?;
        if let Ok(mut guard) = self.cache.lock() {
            guard.token = Some(CachedEntry::Loaded(fetched.clone()));
        }
        Ok(fetched)
    }

    fn has_token(&self) -> Result<bool, String> {
        if let Ok(guard) = self.cache.lock()
            && let Some(entry) = &guard.token
        {
            return Ok(match entry {
                CachedEntry::PresentUnloaded => true,
                CachedEntry::Loaded(val) => val.is_some(),
            });
        }
        let exists = self.inner.has_token()?;
        if let Ok(mut guard) = self.cache.lock() {
            guard.token = Some(if exists {
                CachedEntry::PresentUnloaded
            } else {
                CachedEntry::Loaded(None)
            });
        }
        Ok(exists)
    }

    fn set_token(&self, token: &str) -> Result<(), String> {
        let cleaned = validate_and_trim_token(token)?;
        self.inner.set_token(&cleaned)?;
        if let Ok(mut guard) = self.cache.lock() {
            guard.token = Some(CachedEntry::Loaded(Some(cleaned)));
        }
        Ok(())
    }

    fn delete_token(&self) -> Result<(), String> {
        self.inner.delete_token()?;
        if let Ok(mut guard) = self.cache.lock() {
            guard.token = Some(CachedEntry::Loaded(None));
        }
        Ok(())
    }

    fn get_lan_secret(&self) -> Result<Option<String>, String> {
        if let Ok(guard) = self.cache.lock()
            && let Some(CachedEntry::Loaded(val)) = &guard.lan_secret
        {
            return Ok(val.clone());
        }
        let fetched = self.inner.get_lan_secret()?;
        if let Ok(mut guard) = self.cache.lock() {
            guard.lan_secret = Some(CachedEntry::Loaded(fetched.clone()));
        }
        Ok(fetched)
    }

    fn has_lan_secret(&self) -> Result<bool, String> {
        if let Ok(guard) = self.cache.lock()
            && let Some(entry) = &guard.lan_secret
        {
            return Ok(match entry {
                CachedEntry::PresentUnloaded => true,
                CachedEntry::Loaded(val) => val.is_some(),
            });
        }
        let exists = self.inner.has_lan_secret()?;
        if let Ok(mut guard) = self.cache.lock() {
            guard.lan_secret = Some(if exists {
                CachedEntry::PresentUnloaded
            } else {
                CachedEntry::Loaded(None)
            });
        }
        Ok(exists)
    }

    fn set_lan_secret(&self, secret: &str) -> Result<(), String> {
        let cleaned = validate_and_trim_lan_secret(secret)?;
        self.inner.set_lan_secret(&cleaned)?;
        if let Ok(mut guard) = self.cache.lock() {
            guard.lan_secret = Some(CachedEntry::Loaded(Some(cleaned)));
        }
        Ok(())
    }

    fn delete_lan_secret(&self) -> Result<(), String> {
        self.inner.delete_lan_secret()?;
        if let Ok(mut guard) = self.cache.lock() {
            guard.lan_secret = Some(CachedEntry::Loaded(None));
        }
        Ok(())
    }

    fn get_provider_secret(&self, provider_id: &str, key: &str) -> Result<Option<String>, String> {
        let account = provider_secret_account(provider_id, key)?;
        if let Ok(guard) = self.cache.lock()
            && let Some(CachedEntry::Loaded(val)) = guard.provider_secrets.get(&account)
        {
            return Ok(val.clone());
        }
        let fetched = self.inner.get_provider_secret(provider_id, key)?;
        if let Ok(mut guard) = self.cache.lock() {
            guard
                .provider_secrets
                .insert(account, CachedEntry::Loaded(fetched.clone()));
        }
        Ok(fetched)
    }

    fn has_provider_secret(&self, provider_id: &str, key: &str) -> Result<bool, String> {
        let account = provider_secret_account(provider_id, key)?;
        if let Ok(guard) = self.cache.lock()
            && let Some(entry) = guard.provider_secrets.get(&account)
        {
            return Ok(match entry {
                CachedEntry::PresentUnloaded => true,
                CachedEntry::Loaded(val) => val.is_some(),
            });
        }
        let exists = self.inner.has_provider_secret(provider_id, key)?;
        if let Ok(mut guard) = self.cache.lock() {
            guard.provider_secrets.insert(
                account,
                if exists {
                    CachedEntry::PresentUnloaded
                } else {
                    CachedEntry::Loaded(None)
                },
            );
        }
        Ok(exists)
    }

    fn set_provider_secret(&self, provider_id: &str, key: &str, value: &str) -> Result<(), String> {
        let account = provider_secret_account(provider_id, key)?;
        let cleaned = validate_provider_secret(value)?;
        self.inner.set_provider_secret(provider_id, key, &cleaned)?;
        if let Ok(mut guard) = self.cache.lock() {
            guard
                .provider_secrets
                .insert(account, CachedEntry::Loaded(Some(cleaned)));
        }
        Ok(())
    }

    fn delete_provider_secret(&self, provider_id: &str, key: &str) -> Result<(), String> {
        let account = provider_secret_account(provider_id, key)?;
        self.inner.delete_provider_secret(provider_id, key)?;
        if let Ok(mut guard) = self.cache.lock() {
            guard
                .provider_secrets
                .insert(account, CachedEntry::Loaded(None));
        }
        Ok(())
    }
}

fn default_secrets_file_version() -> u32 {
    1
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedSecretsFile {
    #[serde(default = "default_secrets_file_version")]
    version: u32,
    #[serde(default)]
    migrated_from_keychain: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    relay_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    lan_secret: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    provider_secrets: BTreeMap<String, String>,
}

impl Default for PersistedSecretsFile {
    fn default() -> Self {
        Self {
            version: default_secrets_file_version(),
            migrated_from_keychain: false,
            relay_token: None,
            lan_secret: None,
            provider_secrets: BTreeMap::new(),
        }
    }
}

impl PersistedSecretsFile {
    fn sanitized(mut self) -> Self {
        self.version = default_secrets_file_version();
        self.relay_token = self
            .relay_token
            .and_then(|v| validate_and_trim_token(&v).ok());
        self.lan_secret = self
            .lan_secret
            .and_then(|v| validate_and_trim_lan_secret(&v).ok());
        let mut clean_providers = BTreeMap::new();
        for (account, value) in self.provider_secrets {
            if !account.starts_with(PROVIDER_SECRET_PREFIX) {
                continue;
            }
            if let Ok(cleaned) = validate_provider_secret(&value) {
                clean_providers.insert(account, cleaned);
            }
        }
        self.provider_secrets = clean_providers;
        self
    }
}

/// Private `0600` local credential store (`<data_dir>/secrets.json`) with full in-memory caching.
///
/// Used on ad-hoc signed macOS builds so updates never trigger repeated legacy Login Keychain
/// password prompts when the ad-hoc CDHash changes.
pub struct FileTokenStore {
    path: PathBuf,
    state: Mutex<PersistedSecretsFile>,
}

impl fmt::Debug for FileTokenStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (has_token, has_lan_secret, provider_secret_count) = self
            .state
            .lock()
            .map(|guard| {
                (
                    guard.relay_token.is_some(),
                    guard.lan_secret.is_some(),
                    guard.provider_secrets.len(),
                )
            })
            .unwrap_or((false, false, 0));
        f.debug_struct("FileTokenStore")
            .field("path", &self.path)
            .field("has_token", &has_token)
            .field("has_lan_secret", &has_lan_secret)
            .field("provider_secret_count", &provider_secret_count)
            .field("secrets", &"[REDACTED]")
            .finish()
    }
}

impl FileTokenStore {
    /// Opens (or initializes empty in-memory state for) a private credential file at `path`.
    ///
    /// Does not create the file on disk until a secret is written or migration completes.
    pub fn open(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let loaded = fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str::<PersistedSecretsFile>(&raw).ok())
            .map(PersistedSecretsFile::sanitized)
            .unwrap_or_default();
        Self {
            path,
            state: Mutex::new(loaded),
        }
    }

    /// Performs an idempotent one-time migration from `legacy` when the local credential file
    /// does not yet exist and has not been marked migrated.
    ///
    /// Checks existence via `legacy.has_*()` first so absent entries never trigger plaintext
    /// reads. Persists `migratedFromKeychain: true` even if a legacy read fails (for example
    /// when a user declines a macOS Keychain prompt) so subsequent launches never re-prompt.
    pub fn migrate_once_from(&self, legacy: &dyn TokenStore) {
        if self.path.exists() {
            return;
        }
        let Ok(mut guard) = self.state.lock() else {
            return;
        };
        if guard.migrated_from_keychain {
            return;
        }

        if guard.relay_token.is_none()
            && legacy.has_token().unwrap_or(false)
            && let Ok(Some(token)) = legacy.get_token()
            && let Ok(cleaned) = validate_and_trim_token(&token)
        {
            guard.relay_token = Some(cleaned);
        }

        if guard.lan_secret.is_none()
            && legacy.has_lan_secret().unwrap_or(false)
            && let Ok(Some(secret)) = legacy.get_lan_secret()
            && let Ok(cleaned) = validate_and_trim_lan_secret(&secret)
        {
            guard.lan_secret = Some(cleaned);
        }

        for (provider_id, key) in [
            (TRANSLATOR_SECRET_NAMESPACE, OPENAI_API_KEY_NAME),
            (TRANSLATOR_SECRET_NAMESPACE, DEEPL_API_KEY_NAME),
        ] {
            let Ok(account) = provider_secret_account(provider_id, key) else {
                continue;
            };
            if !guard.provider_secrets.contains_key(&account)
                && legacy
                    .has_provider_secret(provider_id, key)
                    .unwrap_or(false)
                && let Ok(Some(value)) = legacy.get_provider_secret(provider_id, key)
                && let Ok(cleaned) = validate_provider_secret(&value)
            {
                guard.provider_secrets.insert(account, cleaned);
            }
        }

        guard.migrated_from_keychain = true;
        let _ = write_secrets_file_atomic(&self.path, &guard);
    }

    fn persist_locked(&self, state: &PersistedSecretsFile) -> Result<(), String> {
        write_secrets_file_atomic(&self.path, state)
    }
}

fn write_secrets_file_atomic(path: &Path, state: &PersistedSecretsFile) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .map_err(|err| format!("failed to create credential store directory: {err}"))?;
    }

    let payload = serde_json::to_vec_pretty(state)
        .map_err(|err| format!("failed to serialize credential store: {err}"))?;
    let seq = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(SECRETS_FILENAME);
    let tmp_path = path.with_file_name(format!("{file_name}.tmp.{}.{seq}", std::process::id()));

    let mut open_opts = fs::OpenOptions::new();
    open_opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open_opts.mode(0o600);
    }

    let write_result = (|| -> Result<(), String> {
        let mut file = open_opts
            .open(&tmp_path)
            .map_err(|err| format!("failed to create temporary credential file: {err}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600));
        }
        file.write_all(&payload)
            .map_err(|err| format!("failed to write temporary credential file: {err}"))?;
        file.sync_all()
            .map_err(|err| format!("failed to flush temporary credential file: {err}"))?;
        drop(file);
        fs::rename(&tmp_path, path)
            .map_err(|err| format!("failed to persist credential file: {err}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
        }
        Ok(())
    })();

    if write_result.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    write_result
}

impl TokenStore for FileTokenStore {
    fn get_token(&self) -> Result<Option<String>, String> {
        self.state
            .lock()
            .map(|guard| guard.relay_token.clone())
            .map_err(|_| "credential store lock poisoned".to_string())
    }

    fn has_token(&self) -> Result<bool, String> {
        self.state
            .lock()
            .map(|guard| guard.relay_token.is_some())
            .map_err(|_| "credential store lock poisoned".to_string())
    }

    fn set_token(&self, token: &str) -> Result<(), String> {
        let cleaned = validate_and_trim_token(token)?;
        let mut guard = self
            .state
            .lock()
            .map_err(|_| "credential store lock poisoned".to_string())?;
        let mut next = guard.clone();
        next.relay_token = Some(cleaned);
        self.persist_locked(&next)?;
        *guard = next;
        Ok(())
    }

    fn delete_token(&self) -> Result<(), String> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| "credential store lock poisoned".to_string())?;
        if guard.relay_token.is_none() {
            return Ok(());
        }
        let mut next = guard.clone();
        next.relay_token = None;
        self.persist_locked(&next)?;
        *guard = next;
        Ok(())
    }

    fn get_lan_secret(&self) -> Result<Option<String>, String> {
        self.state
            .lock()
            .map(|guard| guard.lan_secret.clone())
            .map_err(|_| "credential store lock poisoned".to_string())
    }

    fn has_lan_secret(&self) -> Result<bool, String> {
        self.state
            .lock()
            .map(|guard| guard.lan_secret.is_some())
            .map_err(|_| "credential store lock poisoned".to_string())
    }

    fn set_lan_secret(&self, secret: &str) -> Result<(), String> {
        let cleaned = validate_and_trim_lan_secret(secret)?;
        let mut guard = self
            .state
            .lock()
            .map_err(|_| "credential store lock poisoned".to_string())?;
        let mut next = guard.clone();
        next.lan_secret = Some(cleaned);
        self.persist_locked(&next)?;
        *guard = next;
        Ok(())
    }

    fn delete_lan_secret(&self) -> Result<(), String> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| "credential store lock poisoned".to_string())?;
        if guard.lan_secret.is_none() {
            return Ok(());
        }
        let mut next = guard.clone();
        next.lan_secret = None;
        self.persist_locked(&next)?;
        *guard = next;
        Ok(())
    }

    fn get_provider_secret(&self, provider_id: &str, key: &str) -> Result<Option<String>, String> {
        let account = provider_secret_account(provider_id, key)?;
        self.state
            .lock()
            .map(|guard| guard.provider_secrets.get(&account).cloned())
            .map_err(|_| "credential store lock poisoned".to_string())
    }

    fn has_provider_secret(&self, provider_id: &str, key: &str) -> Result<bool, String> {
        let account = provider_secret_account(provider_id, key)?;
        self.state
            .lock()
            .map(|guard| guard.provider_secrets.contains_key(&account))
            .map_err(|_| "credential store lock poisoned".to_string())
    }

    fn set_provider_secret(&self, provider_id: &str, key: &str, value: &str) -> Result<(), String> {
        let account = provider_secret_account(provider_id, key)?;
        let cleaned = validate_provider_secret(value)?;
        let mut guard = self
            .state
            .lock()
            .map_err(|_| "credential store lock poisoned".to_string())?;
        let mut next = guard.clone();
        next.provider_secrets.insert(account, cleaned);
        self.persist_locked(&next)?;
        *guard = next;
        Ok(())
    }

    fn delete_provider_secret(&self, provider_id: &str, key: &str) -> Result<(), String> {
        let account = provider_secret_account(provider_id, key)?;
        let mut guard = self
            .state
            .lock()
            .map_err(|_| "credential store lock poisoned".to_string())?;
        if !guard.provider_secrets.contains_key(&account) {
            return Ok(());
        }
        let mut next = guard.clone();
        next.provider_secrets.remove(&account);
        self.persist_locked(&next)?;
        *guard = next;
        Ok(())
    }
}

/// Builds the default desktop [`TokenStore`] for the active platform and signing identity.
///
/// - Respects `PALEX_TOKEN_STORE=file|keyring` if explicitly set.
/// - On macOS builds without an Apple `TeamIdentifier` (ad-hoc or self-signed, or whenever
///   `PALEX_DATA_DIR` is set), uses a strict `0600` [`FileTokenStore`] at
///   `<data_dir>/secrets.json` and runs a one-time migration from legacy Keychain items on
///   non-isolated installs.
/// - On Windows and Apple TeamIdentifier-signed macOS builds, wraps [`KeyringTokenStore`] in
///   [`CachedTokenStore`] to avoid redundant OS credential lookups.
pub fn create_desktop_token_store(data_dir: &Path) -> std::sync::Arc<dyn TokenStore> {
    let forced_mode = std::env::var(TOKEN_STORE_MODE_ENV)
        .ok()
        .map(|v| v.trim().to_ascii_lowercase());
    let is_isolated_data_dir = std::env::var(crate::autostart::ISOLATION_DATA_DIR_ENV)
        .ok()
        .is_some_and(|v| !v.trim().is_empty());

    let use_file_store = match forced_mode.as_deref() {
        Some("file") => true,
        Some("keyring") => false,
        _ => {
            #[cfg(target_os = "macos")]
            {
                is_isolated_data_dir || !current_exe_has_stable_team_identity()
            }
            #[cfg(not(target_os = "macos"))]
            {
                let _ = is_isolated_data_dir;
                false
            }
        }
    };

    if use_file_store {
        let secrets_path = data_dir.join(SECRETS_FILENAME);
        let file_store = FileTokenStore::open(&secrets_path);
        #[cfg(target_os = "macos")]
        if !is_isolated_data_dir && forced_mode.as_deref() != Some("file") {
            let legacy_keyring = KeyringTokenStore::from_env();
            file_store.migrate_once_from(&legacy_keyring);
        }
        return std::sync::Arc::new(file_store);
    }

    std::sync::Arc::new(CachedTokenStore::new(KeyringTokenStore::from_env()))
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

    #[test]
    fn parse_codesign_detects_adhoc_unsigned_and_certificate_signed_binaries() {
        let adhoc = "Executable=/Applications/Palex.app/Contents/MacOS/palex\n\
                     Identifier=io.github.nexusyyan.palex\n\
                     Signature=adhoc\n\
                     TeamIdentifier=not set\n";
        assert!(parse_codesign_is_adhoc(adhoc));
        assert!(!parse_codesign_has_stable_team_identity(adhoc));

        let unsigned = "/tmp/palex: code object is not signed at all\n";
        assert!(parse_codesign_is_adhoc(unsigned));
        assert!(parse_codesign_is_adhoc(""));
        assert!(!parse_codesign_has_stable_team_identity(unsigned));
        assert!(!parse_codesign_has_stable_team_identity(""));

        let self_signed = "Executable=/Applications/Palex.app/Contents/MacOS/palex\n\
                           Identifier=io.github.nexusyyan.palex\n\
                           Signature size=2448\n\
                           Authority=Example Open Source\n\
                           TeamIdentifier=not set\n";
        assert!(!parse_codesign_is_adhoc(self_signed));
        assert!(!parse_codesign_has_stable_team_identity(self_signed));

        let dev_id = "Executable=/Applications/Palex.app/Contents/MacOS/palex\n\
                      Signature size=8942\n\
                      Authority=Developer ID Application: Example Corp (TEAM123456)\n\
                      TeamIdentifier=TEAM123456\n";
        assert!(!parse_codesign_is_adhoc(dev_id));
        assert!(parse_codesign_has_stable_team_identity(dev_id));

        let apple_dev = "Signature size=4780\n\
                         Authority=Apple Development: Example Dev (DEV1234567)\n\
                         TeamIdentifier=TEAM987654\n";
        assert!(!parse_codesign_is_adhoc(apple_dev));
        assert!(parse_codesign_has_stable_team_identity(apple_dev));

        let apple_system = "Signature size=4202\n\
                            Authority=macOS Software Signing\n\
                            TeamIdentifier=not set\n";
        assert!(!parse_codesign_is_adhoc(apple_system));
        assert!(!parse_codesign_has_stable_team_identity(apple_system));

        let team_only = "TeamIdentifier=TEAM123456\n";
        assert!(!parse_codesign_has_stable_team_identity(team_only));

        let adhoc_with_team = "Signature=adhoc\n\
                               Authority=Example\n\
                               TeamIdentifier=TEAM123456\n";
        assert!(!parse_codesign_has_stable_team_identity(adhoc_with_team));
    }

    struct SpyTokenStore {
        inner: MemoryTokenStore,
        fail_reads: bool,
        has_token_calls: AtomicU64,
        get_token_calls: AtomicU64,
        has_lan_calls: AtomicU64,
        get_lan_calls: AtomicU64,
        has_provider_calls: AtomicU64,
        get_provider_calls: AtomicU64,
    }

    impl SpyTokenStore {
        fn new(inner: MemoryTokenStore, fail_reads: bool) -> Self {
            Self {
                inner,
                fail_reads,
                has_token_calls: AtomicU64::new(0),
                get_token_calls: AtomicU64::new(0),
                has_lan_calls: AtomicU64::new(0),
                get_lan_calls: AtomicU64::new(0),
                has_provider_calls: AtomicU64::new(0),
                get_provider_calls: AtomicU64::new(0),
            }
        }
    }

    impl TokenStore for SpyTokenStore {
        fn get_token(&self) -> Result<Option<String>, String> {
            self.get_token_calls.fetch_add(1, Ordering::Relaxed);
            if self.fail_reads {
                return Err("user denied keychain access".to_string());
            }
            self.inner.get_token()
        }

        fn has_token(&self) -> Result<bool, String> {
            self.has_token_calls.fetch_add(1, Ordering::Relaxed);
            self.inner.has_token()
        }

        fn set_token(&self, token: &str) -> Result<(), String> {
            self.inner.set_token(token)
        }

        fn delete_token(&self) -> Result<(), String> {
            self.inner.delete_token()
        }

        fn get_lan_secret(&self) -> Result<Option<String>, String> {
            self.get_lan_calls.fetch_add(1, Ordering::Relaxed);
            if self.fail_reads {
                return Err("user denied keychain access".to_string());
            }
            self.inner.get_lan_secret()
        }

        fn has_lan_secret(&self) -> Result<bool, String> {
            self.has_lan_calls.fetch_add(1, Ordering::Relaxed);
            self.inner.has_lan_secret()
        }

        fn set_lan_secret(&self, secret: &str) -> Result<(), String> {
            self.inner.set_lan_secret(secret)
        }

        fn delete_lan_secret(&self) -> Result<(), String> {
            self.inner.delete_lan_secret()
        }

        fn get_provider_secret(
            &self,
            provider_id: &str,
            key: &str,
        ) -> Result<Option<String>, String> {
            self.get_provider_calls.fetch_add(1, Ordering::Relaxed);
            if self.fail_reads {
                return Err("user denied keychain access".to_string());
            }
            self.inner.get_provider_secret(provider_id, key)
        }

        fn has_provider_secret(&self, provider_id: &str, key: &str) -> Result<bool, String> {
            self.has_provider_calls.fetch_add(1, Ordering::Relaxed);
            self.inner.has_provider_secret(provider_id, key)
        }

        fn set_provider_secret(
            &self,
            provider_id: &str,
            key: &str,
            value: &str,
        ) -> Result<(), String> {
            self.inner.set_provider_secret(provider_id, key, value)
        }

        fn delete_provider_secret(&self, provider_id: &str, key: &str) -> Result<(), String> {
            self.inner.delete_provider_secret(provider_id, key)
        }
    }

    #[test]
    fn cached_token_store_serves_repeated_checks_from_ram_without_reading_plaintext() {
        let backing = MemoryTokenStore::with_credentials(
            Some("relay-cached-token-1"),
            Some("lan-cached-secret-99"),
        )
        .expect("seed");
        backing
            .set_provider_secret("translator", "openai_api_key", "sk-cached-openai")
            .expect("seed openai");

        let cached = CachedTokenStore::new(SpyTokenStore::new(backing, false));

        // Repeated has_* checks hit the backing store only once and trigger zero plaintext gets.
        for _ in 0..5 {
            assert!(cached.has_token().expect("has token"));
            assert!(cached.has_lan_secret().expect("has lan"));
            assert!(
                cached
                    .has_provider_secret("translator", "openai_api_key")
                    .expect("has openai")
            );
            assert!(
                !cached
                    .has_provider_secret("translator", "deepl_api_key")
                    .expect("has deepl")
            );
        }
        assert_eq!(cached.inner().has_token_calls.load(Ordering::Relaxed), 1);
        assert_eq!(cached.inner().get_token_calls.load(Ordering::Relaxed), 0);
        assert_eq!(cached.inner().has_lan_calls.load(Ordering::Relaxed), 1);
        assert_eq!(cached.inner().get_lan_calls.load(Ordering::Relaxed), 0);
        assert_eq!(cached.inner().has_provider_calls.load(Ordering::Relaxed), 2);
        assert_eq!(cached.inner().get_provider_calls.load(Ordering::Relaxed), 0);

        // Absent deepl key was cached as Loaded(None), so get_provider_secret needs 0 reads.
        assert_eq!(
            cached
                .get_provider_secret("translator", "deepl_api_key")
                .expect("absent deepl"),
            None
        );
        assert_eq!(cached.inner().get_provider_calls.load(Ordering::Relaxed), 0);

        // Present entries load plaintext exactly once, then serve subsequent reads from RAM.
        for _ in 0..4 {
            assert_eq!(
                cached.get_token().expect("get token").as_deref(),
                Some("relay-cached-token-1")
            );
            assert_eq!(
                cached.get_lan_secret().expect("get lan").as_deref(),
                Some("lan-cached-secret-99")
            );
            assert_eq!(
                cached
                    .get_provider_secret("translator", "openai_api_key")
                    .expect("get openai")
                    .as_deref(),
                Some("sk-cached-openai")
            );
        }
        assert_eq!(cached.inner().get_token_calls.load(Ordering::Relaxed), 1);
        assert_eq!(cached.inner().get_lan_calls.load(Ordering::Relaxed), 1);
        assert_eq!(cached.inner().get_provider_calls.load(Ordering::Relaxed), 1);

        // Writes and deletes update the cache immediately with zero extra reads.
        cached.set_token("relay-rotated-token-2").expect("rotate");
        assert_eq!(
            cached.get_token().expect("rotated").as_deref(),
            Some("relay-rotated-token-2")
        );
        assert_eq!(cached.inner().get_token_calls.load(Ordering::Relaxed), 1);

        cached.delete_lan_secret().expect("delete lan");
        assert!(!cached.has_lan_secret().expect("deleted lan"));
        assert_eq!(cached.get_lan_secret().expect("deleted lan get"), None);
        assert_eq!(cached.inner().get_lan_calls.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn file_token_store_persists_with_0600_mode_redacts_debug_and_roundtrips() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(SECRETS_FILENAME);
        let store = FileTokenStore::open(&path);

        // Opening an empty store does not eagerly create the file on disk.
        assert!(!path.exists());
        assert!(!store.has_token().expect("has_token"));
        assert!(!store.has_lan_secret().expect("has_lan_secret"));

        store
            .set_token("  relay-file-token-42  ")
            .expect("save token");
        store
            .set_lan_secret("  lan-file-secret-99  ")
            .expect("save lan");
        store
            .set_provider_secret("translator", "openai_api_key", "sk-file-openai-77")
            .expect("save openai");
        assert!(path.exists());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).expect("meta").permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "secrets.json must be strictly 0600");
        }

        let debug = format!("{store:?}");
        assert!(debug.contains("[REDACTED]"));
        assert!(!debug.contains("relay-file-token-42"));
        assert!(!debug.contains("lan-file-secret-99"));
        assert!(!debug.contains("sk-file-openai-77"));

        // Reopen from disk and verify exact roundtrip + isolation.
        let reopened = FileTokenStore::open(&path);
        assert_eq!(
            reopened.get_token().expect("reopen token").as_deref(),
            Some("relay-file-token-42")
        );
        assert_eq!(
            reopened.get_lan_secret().expect("reopen lan").as_deref(),
            Some("lan-file-secret-99")
        );
        assert_eq!(
            reopened
                .get_provider_secret("translator", "openai_api_key")
                .expect("reopen openai")
                .as_deref(),
            Some("sk-file-openai-77")
        );

        reopened.delete_token().expect("delete token");
        let after_delete = FileTokenStore::open(&path);
        assert_eq!(after_delete.get_token().expect("deleted"), None);
        assert_eq!(
            after_delete.get_lan_secret().expect("lan intact").as_deref(),
            Some("lan-file-secret-99")
        );
    }

    #[test]
    fn file_token_store_migrates_legacy_keychain_once_even_when_denied() {
        // Case 1: Only lan_secret exists in legacy store -> only lan_secret is read, then never again.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(SECRETS_FILENAME);
        let legacy = SpyTokenStore::new(
            MemoryTokenStore::with_lan_secret("migrated-lan-key-1234").expect("seed"),
            false,
        );

        let store = FileTokenStore::open(&path);
        store.migrate_once_from(&legacy);
        assert!(path.exists());
        assert_eq!(legacy.get_token_calls.load(Ordering::Relaxed), 0);
        assert_eq!(legacy.get_lan_calls.load(Ordering::Relaxed), 1);
        assert_eq!(legacy.get_provider_calls.load(Ordering::Relaxed), 0);
        assert_eq!(
            store.get_lan_secret().expect("migrated lan").as_deref(),
            Some("migrated-lan-key-1234")
        );

        // Reopening and invoking migrate_once_from again touches legacy store 0 times.
        let reopened = FileTokenStore::open(&path);
        reopened.migrate_once_from(&legacy);
        assert_eq!(legacy.has_lan_calls.load(Ordering::Relaxed), 1);
        assert_eq!(legacy.get_lan_calls.load(Ordering::Relaxed), 1);

        // Case 2: User denies the one-time prompt -> still writes marker so next launch never re-prompts.
        let dir2 = tempfile::tempdir().expect("tempdir 2");
        let path2 = dir2.path().join(SECRETS_FILENAME);
        let denied_legacy = SpyTokenStore::new(
            MemoryTokenStore::with_lan_secret("denied-lan-key-5678").expect("seed"),
            true,
        );
        let store2 = FileTokenStore::open(&path2);
        store2.migrate_once_from(&denied_legacy);
        assert!(path2.exists());
        assert_eq!(denied_legacy.get_lan_calls.load(Ordering::Relaxed), 1);
        assert_eq!(store2.get_lan_secret().expect("empty after deny"), None);

        let reopened2 = FileTokenStore::open(&path2);
        reopened2.migrate_once_from(&denied_legacy);
        assert_eq!(denied_legacy.get_lan_calls.load(Ordering::Relaxed), 1);
    }
}
