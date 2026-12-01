//! OS privacy clipboard marker checks and password-manager denylist policy.

use palex_protocol::{MACOS_CONCEALED_MARKERS, WINDOWS_CONCEALED_FORMATS};
use serde::{Deserialize, Serialize};

/// Built-in password manager app names and bundle identifiers blocked by default.
pub const DEFAULT_DENYLIST_APPS: &[&str] = &[
    "1Password",
    "com.1password",
    "Bitwarden",
    "com.bitwarden",
    "KeePassXC",
    "org.keepassxc",
    "Keychain Access",
    "com.apple.keychainaccess",
    "LastPass",
    "Dashlane",
    "Enpass",
    "Secrets",
];

/// Returns true if any OS clipboard marker indicates concealed or transient content.
pub fn is_concealed_marker(marker: &str) -> bool {
    let trimmed = marker.trim();
    if trimmed.is_empty() {
        return false;
    }
    MACOS_CONCEALED_MARKERS
        .iter()
        .any(|m| m.eq_ignore_ascii_case(trimmed))
        || WINDOWS_CONCEALED_FORMATS
            .iter()
            .any(|m| m.eq_ignore_ascii_case(trimmed))
}

/// Indicates how reliably the OS clipboard backend attributed a snapshot to its origin app.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClipboardSourceTrust {
    /// Source identity was bound directly to the clipboard owner and change sequence number
    /// (or explicitly supplied by a deterministic test backend).
    #[default]
    Verified,
    /// Source identity could not be verified (for example: no clipboard owner window,
    /// inaccessible/exited owner process, or clipboard sequence changed during inspection).
    Unverified,
}

/// Outcome of inspecting clipboard metadata against a [`PrivacyPolicy`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrivacyDecision {
    /// Content may be persisted locally and eligible for future sync.
    Allow,
    /// Content carries a concealed or transient OS clipboard marker.
    BlockedConcealedMarker(String),
    /// Content originated from a denied application or bundle identifier.
    BlockedDeniedApp(String),
    /// Source application could not be verified while an application exclusion list is active.
    BlockedUnverifiedSource(String),
}

impl PrivacyDecision {
    /// Returns true if the clipboard snapshot must be ignored.
    pub fn is_blocked(&self) -> bool {
        !matches!(self, Self::Allow)
    }

    /// Returns a human-readable reason when blocked.
    pub fn reason(&self) -> Option<String> {
        match self {
            Self::Allow => None,
            Self::BlockedConcealedMarker(marker) => {
                Some(format!("blocked concealed clipboard marker: {marker}"))
            }
            Self::BlockedDeniedApp(app) => Some(format!("blocked denied source app: {app}")),
            Self::BlockedUnverifiedSource(detail) => {
                Some(format!("blocked unverified clipboard source: {detail}"))
            }
        }
    }
}

/// Privacy filter policy enforcing OS concealed markers and application denylists.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrivacyPolicy {
    include_defaults: bool,
    custom_denylist: Vec<String>,
}

impl Default for PrivacyPolicy {
    fn default() -> Self {
        Self::new()
    }
}

impl PrivacyPolicy {
    /// Creates a policy with the built-in password-manager denylist enabled.
    pub fn new() -> Self {
        Self {
            include_defaults: true,
            custom_denylist: Vec::new(),
        }
    }

    /// Returns the built-in default password-manager denylist entries.
    pub fn default_denylist() -> Vec<String> {
        DEFAULT_DENYLIST_APPS
            .iter()
            .map(|entry| (*entry).to_string())
            .collect()
    }

    /// Creates a policy with an exact caller-provided denylist (for settings UI overrides).
    pub fn with_exact_denylist<I, S>(entries: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            include_defaults: false,
            custom_denylist: normalize_denylist(entries),
        }
    }

    /// Sets additional user-configured denylist entries while keeping built-in defaults active.
    pub fn set_denylist<I, S>(&mut self, entries: I)
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.include_defaults = true;
        self.custom_denylist = normalize_denylist(entries);
    }

    /// Replaces the entire active denylist with the provided entries.
    pub fn replace_denylist<I, S>(&mut self, entries: I)
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.include_defaults = false;
        self.custom_denylist = normalize_denylist(entries);
    }

    /// Restores the built-in password-manager denylist and clears custom overrides.
    pub fn restore_defaults(&mut self) {
        self.include_defaults = true;
        self.custom_denylist.clear();
    }

    /// Adds a single application name or bundle ID to the denylist.
    pub fn add_denied_app(&mut self, entry: impl Into<String>) {
        let trimmed = entry.into().trim().to_string();
        if trimmed.is_empty() {
            return;
        }
        let already_default = self.include_defaults
            && DEFAULT_DENYLIST_APPS
                .iter()
                .any(|d| d.eq_ignore_ascii_case(&trimmed));
        let already_custom = self
            .custom_denylist
            .iter()
            .any(|c| c.eq_ignore_ascii_case(&trimmed));
        if !already_default && !already_custom {
            self.custom_denylist.push(trimmed);
        }
    }

    /// Returns the combined, deduplicated list of currently active denylist entries.
    pub fn effective_denylist(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.include_defaults {
            for entry in DEFAULT_DENYLIST_APPS {
                out.push((*entry).to_string());
            }
        }
        for entry in &self.custom_denylist {
            if !out.iter().any(|existing| existing.eq_ignore_ascii_case(entry)) {
                out.push(entry.clone());
            }
        }
        out
    }

    /// Returns true if any marker in the iterator is an OS concealed or transient marker.
    pub fn has_concealed_marker<'a, I>(&self, markers: I) -> bool
    where
        I: IntoIterator<Item = &'a str>,
    {
        markers.into_iter().any(is_concealed_marker)
    }

    /// Returns true if the given app name or bundle ID matches any active denylist rule.
    ///
    /// Matching is case-insensitive and supports both exact matches and substring matches
    /// (for example `"1Password 8"` matches `"1Password"`, and `"com.1password.1password"`
    /// matches `"com.1password"`).
    pub fn is_app_denied(&self, app_name_or_bundle_id: &str) -> bool {
        let candidate = app_name_or_bundle_id.trim();
        if candidate.is_empty() {
            return false;
        }
        let candidate_lower = candidate.to_ascii_lowercase();

        if self.include_defaults
            && DEFAULT_DENYLIST_APPS
                .iter()
                .any(|rule| matches_rule(&candidate_lower, rule))
        {
            return true;
        }

        self.custom_denylist
            .iter()
            .any(|rule| matches_rule(&candidate_lower, rule))
    }

    /// Returns true when at least one application exclusion rule is active.
    pub fn has_denied_apps(&self) -> bool {
        self.include_defaults || !self.custom_denylist.is_empty()
    }

    /// Evaluates clipboard markers and source app identity against this policy assuming
    /// verified source attribution.
    pub fn inspect(
        &self,
        markers: &[String],
        source_app: Option<&str>,
        source_bundle_id: Option<&str>,
    ) -> PrivacyDecision {
        self.inspect_with_trust(
            markers,
            source_app,
            source_bundle_id,
            ClipboardSourceTrust::Verified,
        )
    }

    /// Evaluates clipboard markers, source app identity, and attribution trustworthiness.
    ///
    /// Applies conservative privacy handling: when the clipboard source cannot be verified
    /// (`ClipboardSourceTrust::Unverified`) and any app exclusion rules are active, capture
    /// is blocked so excluded apps can never bypass the denylist.
    pub fn inspect_with_trust(
        &self,
        markers: &[String],
        source_app: Option<&str>,
        source_bundle_id: Option<&str>,
        source_trust: ClipboardSourceTrust,
    ) -> PrivacyDecision {
        for marker in markers {
            if is_concealed_marker(marker) {
                return PrivacyDecision::BlockedConcealedMarker(marker.clone());
            }
        }
        if let Some(bundle_id) = source_bundle_id
            && self.is_app_denied(bundle_id)
        {
            return PrivacyDecision::BlockedDeniedApp(bundle_id.to_string());
        }
        if let Some(app_name) = source_app
            && self.is_app_denied(app_name)
        {
            return PrivacyDecision::BlockedDeniedApp(app_name.to_string());
        }
        if source_trust == ClipboardSourceTrust::Unverified && self.has_denied_apps() {
            return PrivacyDecision::BlockedUnverifiedSource(
                "clipboard owner could not be verified while app exclusion list is active"
                    .to_string(),
            );
        }
        PrivacyDecision::Allow
    }

    /// Convenience predicate returning true when a clipboard snapshot must be ignored.
    pub fn should_ignore(
        &self,
        markers: &[String],
        source_app: Option<&str>,
        source_bundle_id: Option<&str>,
    ) -> bool {
        self.inspect(markers, source_app, source_bundle_id)
            .is_blocked()
    }
}

fn matches_rule(candidate_lower: &str, rule: &str) -> bool {
    let trimmed = rule.trim();
    if trimmed.is_empty() {
        return false;
    }
    let rule_lower = trimmed.to_ascii_lowercase();
    candidate_lower == rule_lower || candidate_lower.contains(&rule_lower)
}

fn normalize_denylist<I, S>(entries: I) -> Vec<String>
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    let mut normalized: Vec<String> = Vec::new();
    for entry in entries {
        let trimmed = entry.into().trim().to_string();
        if trimmed.is_empty() {
            continue;
        }
        if !normalized
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(&trimmed))
        {
            normalized.push(trimmed);
        }
    }
    normalized
}
