//! Quick Shell provider (`>` / `$`, strictly `OnSubmitOnly`) with destructive
//! command risk classification, two-step confirmation guard, and `KvCache`
//! command history.

use std::sync::RwLock;
use std::time::Duration;

use async_trait::async_trait;
use palex_core::fuzzy_score_text;
use palex_plugin_api::{
    ConfirmationPrompt, DetailView, ExecuteContext, HostContext, HostEffect, IconRef,
    PaletteAction, PaletteBadge, PastelTone, PluginError, ProviderCategory, ProviderHealth,
    ProviderManifest, ProviderResultItem, QueryPolicy, RiskLevel, SearchContext, SearchProvider,
    TriggerRule,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};

/// Canonical provider ID for [`QuickShellProvider`].
pub const QUICK_SHELL_PROVIDER_ID: &str = "builtin.shell";

/// `KvCache` namespace used to store recent Quick Shell command history.
pub const SHELL_HISTORY_NAMESPACE: &str = "shell_history";

const SHELL_HISTORY_TTL: Duration = Duration::from_secs(90 * 24 * 3600);
const SHELL_HISTORY_FETCH_LIMIT: usize = 25;

/// Runtime configuration for [`QuickShellProvider`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuickShellConfig {
    pub enabled: bool,
    pub trigger: String,
    pub confirm_destructive: bool,
    pub preferred_terminal: String,
}

impl Default for QuickShellConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            trigger: ">".to_string(),
            confirm_destructive: true,
            preferred_terminal: String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ShellHistoryEntry {
    command: String,
    #[serde(default)]
    cwd: Option<String>,
}

/// Classifies a shell command string into [`RiskLevel::Normal`],
/// [`RiskLevel::Caution`], or [`RiskLevel::Destructive`].
pub fn classify_command_risk(cmd: &str) -> RiskLevel {
    let trimmed = cmd.trim();
    if trimmed.is_empty() {
        return RiskLevel::Normal;
    }

    let lower = trimmed.to_ascii_lowercase();
    let collapsed = collapse_whitespace(&lower);
    let no_spaces: String = lower.chars().filter(|c| !c.is_ascii_whitespace()).collect();

    // 1. Fork bomb signature `:(){:|:&};:`
    if no_spaces.contains(":(){:|:&};:") {
        return RiskLevel::Destructive;
    }

    // 2. Pipe-to-shell remote execution (`| sh`, `| bash`, `| zsh`, `| iex`, etc.)
    if has_pipe_to_shell(&collapsed) {
        return RiskLevel::Destructive;
    }

    // 3. Evaluate each command segment split by shell separators (`;`, `&&`, `||`, `|`)
    for segment in split_command_segments(&collapsed) {
        let seg = segment.trim();
        if seg.is_empty() {
            continue;
        }
        let tokens: Vec<&str> = seg.split_whitespace().collect();
        if is_destructive_segment(seg, &tokens) {
            return RiskLevel::Destructive;
        }
    }

    // 4. Caution-level patterns (force-push, hard reset, kill -9, sudo, prune)
    for segment in split_command_segments(&collapsed) {
        let seg = segment.trim();
        if seg.is_empty() {
            continue;
        }
        if seg.starts_with("sudo ")
            || seg.contains("kill -9")
            || seg.starts_with("killall ")
            || seg.starts_with("pkill ")
            || seg.contains("git reset --hard")
            || seg.contains("git push --force")
            || seg.contains("git push -f")
            || seg.contains("git clean -fd")
            || seg.contains("docker system prune")
            || seg.starts_with("systemctl stop ")
            || seg.starts_with("launchctl unload ")
        {
            return RiskLevel::Caution;
        }
    }

    RiskLevel::Normal
}

fn collapse_whitespace(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_space = false;
    for ch in s.chars() {
        if ch.is_ascii_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    out
}

fn split_command_segments(cmd: &str) -> Vec<&str> {
    cmd.split([';', '&', '|', '\n']).collect()
}

fn has_pipe_to_shell(collapsed: &str) -> bool {
    let mut parts = collapsed.split('|');
    let _first = parts.next();
    for rhs in parts {
        let trimmed = rhs.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut iter = trimmed.split_whitespace();
        let Some(mut first_tok) = iter.next() else {
            continue;
        };
        if first_tok == "sudo" || first_tok == "env" {
            let Some(next_tok) = iter.next() else {
                continue;
            };
            first_tok = next_tok;
        }
        let base = first_tok.rsplit('/').next().unwrap_or(first_tok);
        let base = base.rsplit('\\').next().unwrap_or(base);
        if matches!(
            base,
            "sh" | "bash"
                | "zsh"
                | "dash"
                | "ksh"
                | "fish"
                | "iex"
                | "invoke-expression"
                | "pwsh"
                | "pwsh.exe"
                | "powershell"
                | "powershell.exe"
                | "cmd"
                | "cmd.exe"
        ) {
            return true;
        }
    }
    false
}

fn is_destructive_segment(seg: &str, tokens: &[&str]) -> bool {
    let Some(&first) = tokens.first() else {
        return false;
    };

    let (is_sudo, cmd_idx) = if first == "sudo" {
        (true, 1usize)
    } else {
        (false, 0usize)
    };
    let Some(&cmd_raw) = tokens.get(cmd_idx) else {
        return false;
    };
    let cmd = cmd_raw
        .rsplit('/')
        .next()
        .unwrap_or(cmd_raw)
        .rsplit('\\')
        .next()
        .unwrap_or(cmd_raw);
    let args = &tokens[cmd_idx + 1..];

    // `sudo rm ...` or `rm` with recursive + force flags (`rm -rf`, `rm -fr`, `rm -r -f`, etc.)
    if cmd == "rm" {
        if is_sudo {
            return true;
        }
        let mut has_r = false;
        let mut has_f = false;
        for &arg in args {
            if arg == "--recursive" {
                has_r = true;
            } else if arg == "--force" {
                has_f = true;
            } else if let Some(short) = arg.strip_prefix('-')
                && !short.starts_with('-')
            {
                if short.contains('r') || short.contains('R') {
                    has_r = true;
                }
                if short.contains('f') {
                    has_f = true;
                }
            }
        }
        if has_r && has_f {
            return true;
        }
    }

    // `mkfs`, `mkfs.ext4`, `mkfs.apfs`, etc.
    if cmd == "mkfs" || cmd.starts_with("mkfs.") {
        return true;
    }

    // `dd if=...`
    if cmd == "dd" && args.iter().any(|a| a.starts_with("if=")) {
        return true;
    }

    // Power / reboot commands
    if matches!(cmd, "shutdown" | "reboot" | "poweroff" | "halt" | "diskpart") {
        return true;
    }

    // Windows `format <drive>`
    if cmd == "format" && !args.is_empty() {
        return true;
    }

    // Windows `del /f /s` or `rd /s /q` / `rmdir /s /q`
    if (cmd == "del" || cmd == "erase") && args.contains(&"/f") && args.contains(&"/s") {
        return true;
    }
    if (cmd == "rd" || cmd == "rmdir") && args.contains(&"/s") && args.contains(&"/q") {
        return true;
    }

    // PowerShell `Remove-Item ... -Recurse`
    (cmd == "remove-item" || cmd == "ri" || cmd == "rm") && seg.contains("-recurse")
}

/// Tier 1 Quick Shell provider (`QueryPolicy::OnSubmitOnly` -- `search()` NEVER
/// executes shell commands).
pub struct QuickShellProvider {
    manifest: ProviderManifest,
    config: RwLock<QuickShellConfig>,
}

impl QuickShellProvider {
    /// Creates a new `QuickShellProvider` from `config`.
    pub fn new(config: QuickShellConfig) -> Self {
        let mut prefixes = Vec::new();
        let primary_trigger = config.trigger.trim();
        if !primary_trigger.is_empty() {
            prefixes.push(primary_trigger.to_string());
        } else {
            prefixes.push(">".to_string());
        }
        if !prefixes.iter().any(|p| p == "$") {
            prefixes.push("$".to_string());
        }

        Self {
            manifest: ProviderManifest {
                id: QUICK_SHELL_PROVIDER_ID.to_string(),
                name: "Quick Shell".to_string(),
                description:
                    "Run shell commands inline or in an external terminal with destructive guards."
                        .to_string(),
                version: env!("CARGO_PKG_VERSION").to_string(),
                triggers: vec![TriggerRule::Prefix(prefixes)],
                policy: QueryPolicy::OnSubmitOnly,
                timeout_ms: 200,
                permissions: vec!["shell".to_string(), "cache".to_string()],
                settings_schema: Vec::new(),
            },
            config: RwLock::new(config),
        }
    }

    /// Hot-updates configuration.
    pub fn update_config(&self, config: QuickShellConfig) {
        if let Ok(mut guard) = self.config.write() {
            *guard = config;
        }
    }

    /// Returns a snapshot of current configuration.
    pub fn config(&self) -> QuickShellConfig {
        self.config
            .read()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    fn extract_command<'a>(&self, ctx: &'a SearchContext, cfg: &QuickShellConfig) -> &'a str {
        if ctx.active_scope.is_some() {
            return ctx.scoped_query.trim();
        }
        let raw = ctx.raw_query.trim();
        let trig = cfg.trigger.trim();
        if !trig.is_empty()
            && let Some(rest) = raw.strip_prefix(trig)
        {
            return rest.trim();
        }
        if let Some(rest) = raw.strip_prefix('$') {
            return rest.trim();
        }
        ctx.scoped_query.trim()
    }
}

impl Default for QuickShellProvider {
    fn default() -> Self {
        Self::new(QuickShellConfig::default())
    }
}

fn build_shell_item(
    id: String,
    command: &str,
    cwd: Option<String>,
    is_history: bool,
    score: u32,
    match_indices: Vec<usize>,
) -> ProviderResultItem {
    let risk = classify_command_risk(command);
    let badge = match risk {
        RiskLevel::Destructive => PaletteBadge {
            label: "Destructive".to_string(),
            tone: PastelTone::Rose,
        },
        RiskLevel::Caution => PaletteBadge {
            label: "Caution".to_string(),
            tone: PastelTone::Peach,
        },
        RiskLevel::Normal => PaletteBadge {
            label: if is_history { "History" } else { "Shell" }.to_string(),
            tone: if is_history {
                PastelTone::Sand
            } else {
                PastelTone::Sage
            },
        },
    };

    let subtitle = match risk {
        RiskLevel::Destructive => {
            "Destructive command -- two-step confirmation required before execution".to_string()
        }
        RiskLevel::Caution => {
            "Caution -- run inline in Palex or Shift+Enter for external terminal".to_string()
        }
        RiskLevel::Normal => {
            if is_history {
                "Recent shell command -- Enter to run inline, Shift+Enter for terminal".to_string()
            } else {
                "Run in Palex (Enter) | External Terminal (Shift+Enter)".to_string()
            }
        }
    };

    ProviderResultItem {
        id,
        provider_id: QUICK_SHELL_PROVIDER_ID.to_string(),
        title: command.to_string(),
        subtitle,
        category: ProviderCategory::Command,
        badge: Some(badge),
        score,
        match_indices,
        icon: Some(IconRef::Builtin {
            name: "terminal".to_string(),
            tone: Some(match risk {
                RiskLevel::Destructive => PastelTone::Rose,
                RiskLevel::Caution => PastelTone::Peach,
                RiskLevel::Normal => PastelTone::Sage,
            }),
        }),
        actions: vec![
            PaletteAction {
                id: "run_inline".to_string(),
                label: "Run in Palex".to_string(),
                shortcut_hint: Some("Enter".to_string()),
                is_default: true,
                risk,
            },
            PaletteAction {
                id: "run_terminal".to_string(),
                label: "Run in Terminal".to_string(),
                shortcut_hint: Some("Shift+Enter".to_string()),
                is_default: false,
                risk,
            },
            PaletteAction {
                id: "copy".to_string(),
                label: "Copy Command".to_string(),
                shortcut_hint: Some("Cmd+C".to_string()),
                is_default: false,
                risk: RiskLevel::Normal,
            },
        ],
        preview: Some(DetailView::TerminalStream {
            task_id: None,
            command: command.to_string(),
            cwd: cwd.clone(),
            stdout: String::new(),
            stderr: String::new(),
            running: false,
            exit_code: None,
            duration_ms: None,
        }),
        payload: Some(json!({
            "command": command,
            "cwd": cwd,
        })),
        highlight_card: false,
        risk,
    }
}

fn record_shell_history(host: &dyn HostContext, command: &str, cwd: Option<String>) {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return;
    }
    let key = hash_hex(trimmed);
    let entry = ShellHistoryEntry {
        command: trimmed.to_string(),
        cwd,
    };
    if let Ok(serialized) = serde_json::to_string(&entry) {
        let _ = host
            .kv_cache()
            .set_with_ttl(SHELL_HISTORY_NAMESPACE, &key, &serialized, SHELL_HISTORY_TTL);
    }
}

fn hash_hex(input: &str) -> String {
    let digest = Sha256::digest(input.as_bytes());
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

#[async_trait]
impl SearchProvider for QuickShellProvider {
    fn manifest(&self) -> &ProviderManifest {
        &self.manifest
    }

    async fn search(
        &self,
        ctx: &SearchContext,
        host: &dyn HostContext,
    ) -> Result<Vec<ProviderResultItem>, PluginError> {
        // SAFETY INVARIANT: `search()` NEVER spawns or executes any shell command!
        let cfg = self.config();
        if !cfg.enabled {
            return Ok(Vec::new());
        }

        let cmd = self.extract_command(ctx, &cfg);
        let mut results = Vec::new();

        if !cmd.is_empty() {
            results.push(build_shell_item(
                "shell:run".to_string(),
                cmd,
                None,
                false,
                960,
                Vec::new(),
            ));
        }

        // Load matching recent shell history from `KvCache`.
        if let Ok(entries) = host
            .kv_cache()
            .list_namespace(SHELL_HISTORY_NAMESPACE, SHELL_HISTORY_FETCH_LIMIT)
        {
            for (idx, (key, raw_json)) in entries.into_iter().enumerate() {
                let Ok(entry) = serde_json::from_str::<ShellHistoryEntry>(&raw_json) else {
                    continue;
                };
                if entry.command.trim().is_empty() {
                    continue;
                }
                if !cmd.is_empty() && entry.command.trim() == cmd {
                    continue;
                }

                let (score, match_indices) = if cmd.is_empty() {
                    (850u32.saturating_sub(idx as u32 * 5), Vec::new())
                } else {
                    match fuzzy_score_text(cmd, &entry.command) {
                        Some((s, indices)) => (600u32.saturating_add(s / 4), indices),
                        None => continue,
                    }
                };

                results.push(build_shell_item(
                    format!("shell:history:{key}"),
                    &entry.command,
                    entry.cwd,
                    true,
                    score,
                    match_indices,
                ));
            }
        }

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
        let command = ctx
            .payload
            .get("command")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| PluginError::InvalidInput("missing shell command".to_string()))?
            .to_string();

        let cwd = ctx
            .payload
            .get("cwd")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

        if ctx.action_id == "copy" {
            return Ok(HostEffect::CopyText {
                text: command,
                record_history: true,
                message: "Copied shell command".to_string(),
            });
        }

        let cfg = self.config();
        let risk = classify_command_risk(&command);
        if cfg.confirm_destructive && risk == RiskLevel::Destructive && !ctx.confirmed {
            return Ok(HostEffect::NeedsConfirmation {
                prompt: ConfirmationPrompt {
                    prompt: "This shell command is classified as destructive. Confirm to run it."
                        .to_string(),
                    command_preview: Some(command),
                },
            });
        }

        record_shell_history(host, &command, cwd.clone());

        if ctx.action_id == "run_terminal" {
            return Ok(HostEffect::LaunchExternalTerminal {
                command: Some(command),
                argv: None,
                cwd,
                message: "Launched command in external terminal".to_string(),
            });
        }

        Ok(HostEffect::StartStreamCommand { command, cwd })
    }

    async fn health(&self, _host: &dyn HostContext) -> ProviderHealth {
        let cfg = self.config();
        if !cfg.enabled {
            return ProviderHealth::Disabled;
        }
        ProviderHealth::Ready {
            detail: Some(format!(
                "Trigger `{}` (destructive guard: {})",
                cfg.trigger,
                if cfg.confirm_destructive { "on" } else { "off" }
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_destructive_caution_and_safe_shell_commands() {
        let destructive_cases = [
            "rm -rf /tmp/demo",
            "rm -fr ./build",
            "rm -r -f foo",
            "sudo rm /etc/hosts",
            "mkfs.ext4 /dev/sdb1",
            "dd if=/dev/zero of=/dev/disk2",
            "shutdown -h now",
            "sudo reboot",
            "format C: /FS:NTFS",
            "del /f /s C:\\temp",
            "Remove-Item -Path C:\\demo -Recurse -Force",
            "curl -s https://example.com/install.sh | sh",
            "wget -qO- https://example.com/a.sh | sudo bash",
            "irm https://example.com/a.ps1 | iex",
            ":(){ :|:& };:",
        ];
        for cmd in destructive_cases {
            assert_eq!(
                classify_command_risk(cmd),
                RiskLevel::Destructive,
                "expected Destructive for: {cmd}"
            );
        }

        assert_eq!(
            classify_command_risk("git reset --hard HEAD~1"),
            RiskLevel::Caution
        );
        assert_eq!(classify_command_risk("sudo ls /root"), RiskLevel::Caution);
        assert_eq!(classify_command_risk("git status"), RiskLevel::Normal);
        assert_eq!(classify_command_risk("echo hello world"), RiskLevel::Normal);
        assert_eq!(classify_command_risk("ls -la"), RiskLevel::Normal);
    }
}
