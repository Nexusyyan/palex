//! Pure-Rust mtime-cached `~/.ssh/config` host discovery provider (`ssh `).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::SystemTime;

use async_trait::async_trait;
use palex_core::fuzzy_score_text;
use palex_plugin_api::{
    ExecuteContext, HostContext, HostEffect, IconRef, PaletteAction, PaletteBadge, PastelTone,
    PluginError, ProviderCategory, ProviderHealth, ProviderManifest, ProviderResultItem,
    QueryPolicy, RiskLevel, SearchContext, SearchProvider, TriggerRule,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

/// Canonical provider ID for [`SshHostsProvider`].
pub const SSH_HOSTS_PROVIDER_ID: &str = "builtin.ssh";

/// Maximum accepted length for a single OpenSSH `Host` alias.
const MAX_SSH_ALIAS_LEN: usize = 253;

/// Validates that `alias` is a safe OpenSSH host alias free of shell metacharacters,
/// option flags (leading `-`), whitespace, control characters, quotes, and glob patterns.
pub fn is_valid_ssh_host_alias(alias: &str) -> bool {
    let bytes = alias.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_SSH_ALIAS_LEN {
        return false;
    }
    if !bytes[0].is_ascii_alphanumeric() && bytes[0] != b'_' {
        return false;
    }
    bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Validates `alias` and returns a structured [`PluginError::InvalidInput`] on rejection.
pub fn validate_ssh_host_alias(alias: &str) -> Result<&str, PluginError> {
    let trimmed = alias.trim();
    if trimmed != alias || !is_valid_ssh_host_alias(trimmed) {
        return Err(PluginError::InvalidInput(format!(
            "invalid SSH host alias '{alias}': must start with ASCII letter/digit/underscore and contain only [A-Za-z0-9._-]"
        )));
    }
    Ok(trimmed)
}

/// Single parsed non-wildcard `Host` entry from `~/.ssh/config`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SshHostEntry {
    pub alias: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hostname: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
}

impl SshHostEntry {
    /// Formats a compact human-readable destination summary (e.g. `ubuntu@10.0.0.5:2222`).
    pub fn display_target(&self) -> String {
        let host = self.hostname.as_deref().unwrap_or(&self.alias);
        let mut out = String::new();
        if let Some(user) = self.user.as_deref()
            && !user.is_empty()
        {
            out.push_str(user);
            out.push('@');
        }
        out.push_str(host);
        if let Some(port) = self.port
            && port != 22
        {
            out.push(':');
            out.push_str(&port.to_string());
        }
        out
    }
}

/// Parses OpenSSH config text into non-wildcard [`SshHostEntry`] records.
///
/// Handles multiple aliases on a single `Host` line, `Key Value` and `Key=Value`
/// syntax, quoted values, `#` comments, skips `*` / `?` / `!` wildcard patterns,
/// and ignores `Match` blocks cleanly.
pub fn parse_ssh_config(content: &str) -> Vec<SshHostEntry> {
    let mut entries: Vec<SshHostEntry> = Vec::new();
    let mut active_indices: Vec<usize> = Vec::new();

    for raw_line in content.lines() {
        let line = strip_ssh_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }

        let Some((key, value)) = split_ssh_directive(line) else {
            continue;
        };

        if key.eq_ignore_ascii_case("Host") {
            active_indices.clear();
            for alias_raw in split_ssh_tokens(value) {
                let alias = unquote(alias_raw).trim();
                if !is_valid_ssh_host_alias(alias) {
                    continue;
                }
                if let Some(existing_pos) = entries.iter().position(|e| e.alias == alias) {
                    active_indices.push(existing_pos);
                } else {
                    entries.push(SshHostEntry {
                        alias: alias.to_string(),
                        hostname: None,
                        user: None,
                        port: None,
                    });
                    active_indices.push(entries.len() - 1);
                }
            }
            continue;
        }

        if key.eq_ignore_ascii_case("Match") {
            active_indices.clear();
            continue;
        }

        if active_indices.is_empty() {
            continue;
        }

        let cleaned_val = unquote(value.trim());
        if cleaned_val.is_empty() {
            continue;
        }

        if key.eq_ignore_ascii_case("HostName") {
            for &idx in &active_indices {
                if entries[idx].hostname.is_none() {
                    entries[idx].hostname = Some(cleaned_val.to_string());
                }
            }
        } else if key.eq_ignore_ascii_case("User") {
            for &idx in &active_indices {
                if entries[idx].user.is_none() {
                    entries[idx].user = Some(cleaned_val.to_string());
                }
            }
        } else if key.eq_ignore_ascii_case("Port")
            && let Ok(port) = cleaned_val.parse::<u16>()
        {
            for &idx in &active_indices {
                if entries[idx].port.is_none() {
                    entries[idx].port = Some(port);
                }
            }
        }
    }

    entries
}

fn strip_ssh_comment(line: &str) -> &str {
    let mut in_quotes = false;
    for (idx, ch) in line.char_indices() {
        match ch {
            '"' => in_quotes = !in_quotes,
            '#' if !in_quotes => return &line[..idx],
            _ => {}
        }
    }
    line
}

fn split_ssh_directive(line: &str) -> Option<(&str, &str)> {
    let mut split_idx = None;
    for (idx, ch) in line.char_indices() {
        if ch.is_ascii_whitespace() || ch == '=' {
            split_idx = Some(idx);
            break;
        }
    }
    let idx = split_idx?;
    let key = line[..idx].trim();
    let rest = line[idx..].trim_start();
    let value = rest.strip_prefix('=').unwrap_or(rest).trim();
    if key.is_empty() || value.is_empty() {
        return None;
    }
    Some((key, value))
}

fn split_ssh_tokens(value: &str) -> Vec<&str> {
    value.split_whitespace().collect()
}

fn unquote(val: &str) -> &str {
    val.strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(val)
}

/// Resolves the default `~/.ssh/config` path across macOS, Windows, and Linux.
pub fn default_ssh_config_path() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(|home| PathBuf::from(home).join(".ssh").join("config"))
}

#[derive(Debug, Default)]
struct CachedSshConfig {
    mtime: Option<SystemTime>,
    entries: Vec<SshHostEntry>,
}

/// Tier 1 SSH host launcher reading `~/.ssh/config` with mtime caching.
pub struct SshHostsProvider {
    manifest: ProviderManifest,
    enabled: AtomicBool,
    config_path: Option<PathBuf>,
    cache: Mutex<CachedSshConfig>,
}

impl SshHostsProvider {
    /// Creates an `SshHostsProvider` pointing to the default `~/.ssh/config`.
    pub fn new(enabled: bool) -> Self {
        Self::with_config_path(enabled, default_ssh_config_path())
    }

    /// Creates an `SshHostsProvider` with an injectable SSH config path (ideal for tests).
    pub fn with_config_path(enabled: bool, config_path: Option<PathBuf>) -> Self {
        Self {
            manifest: ProviderManifest {
                id: SSH_HOSTS_PROVIDER_ID.to_string(),
                name: "SSH Hosts".to_string(),
                description: "Launch saved ~/.ssh/config hosts in an external terminal."
                    .to_string(),
                version: env!("CARGO_PKG_VERSION").to_string(),
                triggers: vec![TriggerRule::Prefix(vec!["ssh".to_string()])],
                policy: QueryPolicy::Instant,
                timeout_ms: 150,
                permissions: vec!["filesystem:ssh_config".to_string(), "terminal".to_string()],
                settings_schema: Vec::new(),
            },
            enabled: AtomicBool::new(enabled),
            config_path,
            cache: Mutex::new(CachedSshConfig::default()),
        }
    }

    /// Enables or disables this provider at runtime.
    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Release);
    }

    /// Returns whether this provider is currently enabled.
    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Acquire)
    }

    /// Loads SSH host entries from disk, reusing the cached parse when mtime is unchanged.
    pub fn load_entries(&self) -> Vec<SshHostEntry> {
        let Some(path) = self.config_path.as_deref() else {
            return Vec::new();
        };
        load_cached_entries(path, &self.cache)
    }
}

impl Default for SshHostsProvider {
    fn default() -> Self {
        Self::new(true)
    }
}

fn load_cached_entries(path: &Path, cache: &Mutex<CachedSshConfig>) -> Vec<SshHostEntry> {
    let Ok(meta) = fs::metadata(path) else {
        if let Ok(mut guard) = cache.lock() {
            guard.mtime = None;
            guard.entries.clear();
        }
        return Vec::new();
    };
    let current_mtime = meta.modified().ok();

    if let Ok(guard) = cache.lock()
        && guard.mtime.is_some()
        && guard.mtime == current_mtime
    {
        return guard.entries.clone();
    }

    let Ok(content) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let parsed = parse_ssh_config(&content);

    if let Ok(mut guard) = cache.lock() {
        guard.mtime = current_mtime;
        guard.entries = parsed.clone();
    }
    parsed
}

#[async_trait]
impl SearchProvider for SshHostsProvider {
    fn manifest(&self) -> &ProviderManifest {
        &self.manifest
    }

    async fn search(
        &self,
        ctx: &SearchContext,
        host: &dyn HostContext,
    ) -> Result<Vec<ProviderResultItem>, PluginError> {
        if !self.is_enabled() {
            return Ok(Vec::new());
        }

        let query = if ctx.active_scope.is_some() {
            ctx.scoped_query.trim()
        } else {
            ctx.raw_query
                .trim()
                .strip_prefix("ssh")
                .or_else(|| ctx.raw_query.trim().strip_prefix("SSH"))
                .unwrap_or(ctx.scoped_query.trim())
                .trim()
        };

        let entries = self.load_entries();
        let mut results = Vec::new();

        for entry in entries {
            let target = entry.display_target();
            let (base_score, match_indices) = if query.is_empty() {
                (700u32, Vec::new())
            } else {
                let alias_match = fuzzy_score_text(query, &entry.alias);
                let target_match = fuzzy_score_text(query, &target);
                match (alias_match, target_match) {
                    (Some((a, a_idx)), Some((t, _))) => {
                        if a >= t {
                            (a, a_idx)
                        } else {
                            (t, Vec::new())
                        }
                    }
                    (Some((a, a_idx)), None) => (a, a_idx),
                    (None, Some((t, _))) => (t, Vec::new()),
                    (None, None) => continue,
                }
            };

            let frecency_id = format!("ssh:{}", entry.alias);
            let boost = host.frecency_boost(&frecency_id);
            let ssh_cmd = format!("ssh {}", entry.alias);

            results.push(ProviderResultItem {
                id: frecency_id.clone(),
                provider_id: SSH_HOSTS_PROVIDER_ID.to_string(),
                title: entry.alias.clone(),
                subtitle: format!("{target} | {ssh_cmd}"),
                category: ProviderCategory::Command,
                badge: Some(PaletteBadge {
                    label: "SSH".to_string(),
                    tone: PastelTone::Sky,
                }),
                score: base_score.saturating_add(boost),
                match_indices,
                icon: Some(IconRef::Builtin {
                    name: "server".to_string(),
                    tone: Some(PastelTone::Sky),
                }),
                actions: vec![
                    PaletteAction {
                        id: "connect".to_string(),
                        label: "Connect in Terminal".to_string(),
                        shortcut_hint: Some("Enter".to_string()),
                        is_default: true,
                        risk: RiskLevel::Normal,
                    },
                    PaletteAction {
                        id: "copy".to_string(),
                        label: "Copy SSH Command".to_string(),
                        shortcut_hint: Some("Cmd+C".to_string()),
                        is_default: false,
                        risk: RiskLevel::Normal,
                    },
                ],
                preview: None,
                payload: Some(json!({
                    "alias": entry.alias,
                    "command": ssh_cmd,
                    "frecencyId": frecency_id,
                })),
                highlight_card: false,
                risk: RiskLevel::Normal,
            });
        }

        results.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.title.cmp(&b.title)));
        if ctx.limit > 0 && results.len() > ctx.limit {
            results.truncate(ctx.limit);
        }

        Ok(results)
    }

    async fn execute(
        &self,
        ctx: &ExecuteContext,
        host: &dyn HostContext,
    ) -> Result<HostEffect, PluginError> {
        let raw_alias = ctx
            .payload
            .get("alias")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| PluginError::InvalidInput("missing SSH host alias".to_string()))?;
        let alias = validate_ssh_host_alias(raw_alias)?;
        let expected_command = format!("ssh {alias}");

        if let Some(supplied_command) = ctx
            .payload
            .get("command")
            .and_then(serde_json::Value::as_str)
            && supplied_command != expected_command
        {
            return Err(PluginError::InvalidInput(
                "SSH command payload does not match validated host alias".to_string(),
            ));
        }

        if ctx.action_id == "copy" {
            return Ok(HostEffect::CopyText {
                text: expected_command,
                record_history: true,
                message: format!("Copied ssh command for {alias}"),
            });
        }

        if let Some(fid) = ctx.payload.get("frecencyId").and_then(serde_json::Value::as_str) {
            host.record_frecency(fid);
        }

        Ok(HostEffect::LaunchExternalTerminal {
            command: Some(expected_command),
            argv: Some(vec!["ssh".to_string(), alias.to_string()]),
            cwd: None,
            message: format!("Connecting to {alias}"),
        })
    }

    async fn health(&self, _host: &dyn HostContext) -> ProviderHealth {
        if !self.is_enabled() {
            return ProviderHealth::Disabled;
        }
        let entries = self.load_entries();
        ProviderHealth::Ready {
            detail: Some(format!("{} hosts in SSH config", entries.len())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ssh_config_skipping_wildcards_and_match_blocks() {
        let sample = r#"
# Global defaults
Host *
    ServerAliveInterval 60
    User ignored_global

Host prod-api staging-api *.internal
    HostName 10.20.30.40
    User deploy
    Port 2222

Host homelab # inline comment
    HostName=192.168.1.50
    User=admin

Match host prod-*
    User override_ignored
    Port 9999
"#;

        let hosts = parse_ssh_config(sample);
        assert_eq!(hosts.len(), 3);
        assert_eq!(hosts[0].alias, "prod-api");
        assert_eq!(hosts[0].hostname.as_deref(), Some("10.20.30.40"));
        assert_eq!(hosts[0].user.as_deref(), Some("deploy"));
        assert_eq!(hosts[0].port, Some(2222));
        assert_eq!(hosts[0].display_target(), "deploy@10.20.30.40:2222");

        assert_eq!(hosts[1].alias, "staging-api");
        assert_eq!(hosts[1].port, Some(2222));

        assert_eq!(hosts[2].alias, "homelab");
        assert_eq!(hosts[2].hostname.as_deref(), Some("192.168.1.50"));
        assert_eq!(hosts[2].user.as_deref(), Some("admin"));
        assert_eq!(hosts[2].port, None);
        assert_eq!(hosts[2].display_target(), "admin@192.168.1.50");
    }

    #[test]
    fn rejects_shell_metacharacters_and_option_injection_in_ssh_aliases() {
        for valid in ["prod-api", "web_01.internal", "10.20.30.40", "_bastion", "a"] {
            assert!(
                is_valid_ssh_host_alias(valid),
                "expected valid alias '{valid}'"
            );
            assert!(validate_ssh_host_alias(valid).is_ok());
        }

        let malicious = [
            "",
            "   ",
            "-oProxyCommand=id",
            "-p",
            "host;id",
            "host&calc",
            "host&&whoami",
            "host|cat",
            "host$(whoami)",
            "host`id`",
            "host'quote",
            "host\"quote",
            "host\\slash",
            "host\nid",
            "host\rid",
            "host name",
            "host\tname",
            "host*",
            "host?",
            "!excluded",
            "host>out",
            "host<in",
            "user@host",
            "host$HOME",
        ];
        for bad in malicious {
            assert!(
                !is_valid_ssh_host_alias(bad),
                "expected malicious alias '{bad:?}' to be rejected"
            );
            assert!(validate_ssh_host_alias(bad).is_err());
        }

        let poisoned_cfg = r#"
Host good-host
    HostName 10.0.0.1

Host evil;id evil$(whoami) evil`id` -oProxyCommand=touch /tmp/pwn "quoted;rm" bad|pipe bad&bg
    HostName 10.0.0.2
"#;
        let parsed = parse_ssh_config(poisoned_cfg);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].alias, "good-host");
    }

    #[tokio::test]
    async fn execute_rejects_malicious_aliases_and_tampered_command_payloads() {
        use std::sync::Arc;
        use palex_plugin_api::{KvCache, SearchPatchEvent};

        struct DummyHost {
            kv: Arc<KvCache>,
            http: reqwest::Client,
        }

        #[async_trait]
        impl HostContext for DummyHost {
            fn kv_cache(&self) -> Arc<KvCache> {
                Arc::clone(&self.kv)
            }
            fn get_secret(&self, _p: &str, _k: &str) -> Result<Option<String>, PluginError> {
                Ok(None)
            }
            fn has_secret(&self, _p: &str, _k: &str) -> bool {
                false
            }
            fn http_client(&self) -> &reqwest::Client {
                &self.http
            }
            fn latest_clipboard_text(&self) -> Option<String> {
                None
            }
            fn copy_text(&self, _t: &str, _r: bool) -> Result<(), PluginError> {
                Ok(())
            }
            fn record_frecency(&self, _id: &str) {}
            fn frecency_boost(&self, _id: &str) -> u32 {
                0
            }
            fn emit_search_patch(&self, _patch: SearchPatchEvent) {}
        }

        let host = DummyHost {
            kv: Arc::new(KvCache::open_in_memory().expect("kv")),
            http: reqwest::Client::new(),
        };
        let provider = SshHostsProvider::with_config_path(true, None);

        // Tampered payload.command with valid alias MUST be rejected.
        let tampered = provider
            .execute(
                &ExecuteContext {
                    action_id: "connect".to_string(),
                    payload: json!({
                        "alias": "prod-api",
                        "command": "ssh prod-api; touch /tmp/pwned"
                    }),
                    confirmed: false,
                },
                &host,
            )
            .await;
        assert!(matches!(tampered, Err(PluginError::InvalidInput(_))));

        // Command without alias MUST be rejected.
        let missing_alias = provider
            .execute(
                &ExecuteContext {
                    action_id: "connect".to_string(),
                    payload: json!({
                        "command": "sh -c id"
                    }),
                    confirmed: false,
                },
                &host,
            )
            .await;
        assert!(matches!(missing_alias, Err(PluginError::InvalidInput(_))));

        // Injection payload in alias MUST be rejected for both connect and copy.
        for bad in ["prod;id", "-oProxyCommand=id", "box$(whoami)", "a`id`", "a\nb"] {
            let err = provider
                .execute(
                    &ExecuteContext {
                        action_id: "connect".to_string(),
                        payload: json!({ "alias": bad }),
                        confirmed: false,
                    },
                    &host,
                )
                .await;
            assert!(
                matches!(err, Err(PluginError::InvalidInput(_))),
                "expected injection alias '{bad:?}' to fail execute"
            );
        }

        // Valid alias produces argv-backed LaunchExternalTerminal.
        let ok = provider
            .execute(
                &ExecuteContext {
                    action_id: "connect".to_string(),
                    payload: json!({ "alias": "prod-api" }),
                    confirmed: false,
                },
                &host,
            )
            .await
            .expect("valid ssh execute");
        assert_eq!(
            ok,
            HostEffect::LaunchExternalTerminal {
                command: Some("ssh prod-api".to_string()),
                argv: Some(vec!["ssh".to_string(), "prod-api".to_string()]),
                cwd: None,
                message: "Connecting to prod-api".to_string(),
            }
        );
    }
}
