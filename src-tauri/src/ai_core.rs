//! Shared AI-first core: every capability is defined once here with shared
//! `clap::Args` + `serde::Deserialize` + `schemars::JsonSchema` types and exposed
//! consistently through CLI (`--json`), MCP (`palex mcp`), and GUI diagnostics.

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use palex_clipboard::{
    ClipListOrder, ClipListQuery, ClipboardStore, DEFAULT_PREVIEW_MAX_CHARS, NewClipItem,
    build_preview_text, current_platform, now_epoch_ms, sha256_hex, truncate_utf8_bytes,
};
use palex_core::{builtin_commands, evaluate_expression, fuzzy_score_text};
use palex_plugins::{DiscoveredPlugin, discover_plugins};
use palex_protocol::{ClipKind, MAX_INLINE_TEXT_BYTES};
use palex_tools::{
    baseline_rates_usd, default_ssh_config_path, evaluate_radix, evaluate_timestamp,
    evaluate_unit_conversion, parse_color, parse_currency_query, parse_ssh_config,
    render_quicklink_url,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

use crate::logging::{
    find_last_error_line, list_log_files_sorted, redact_sensitive_text, redact_settings_summary,
    tail_log_lines,
};
use crate::profile::{ResolvedProfile, resolve_profile};
use crate::settings::{
    AppSettings, HomeScreenMode, LocaleCode, QuicklinkConfig, ThemeMode, load_settings_checked,
    save_settings,
};
use crate::single_instance::{is_primary_instance_running, resolve_instance_scope_for_profile};
use crate::updater::{
    UPDATE_APPLY_RESULT_FILENAME, UpdateApplyResult, UpdateManager, diagnose_self_install_support,
    is_dir_writable_probe, is_macos_app_translocated,
};

/// Machine-readable error envelope shared by CLI `--json` and MCP tool results.
#[derive(Debug, Clone, Serialize)]
pub struct AppError {
    pub code: &'static str,
    pub message: String,
    /// Concrete next step an agent or human should take to recover.
    pub hint: String,
}

impl AppError {
    pub fn new(code: &'static str, message: impl Into<String>, hint: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            hint: hint.into(),
        }
    }

    pub fn to_json(&self) -> Value {
        json!({ "ok": false, "error": self })
    }
}

/// Canonical return type for all core AI-first operations.
pub type AppResult = Result<Value, AppError>;

/// Which surface triggered a mutation (recorded in `target: "audit"` JSONL events).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Cli,
    #[cfg(feature = "mcp")]
    Mcp,
    Gui,
}

impl Source {
    pub fn as_str(self) -> &'static str {
        match self {
            Source::Cli => "cli",
            #[cfg(feature = "mcp")]
            Source::Mcp => "mcp",
            Source::Gui => "gui",
        }
    }
}

fn default_tail_lines() -> usize {
    50
}

fn default_search_limit() -> usize {
    20
}

/// Parameters for `palex logs` / MCP `tail_logs`.
#[derive(Debug, Clone, clap::Args, Deserialize, JsonSchema)]
pub struct TailLogsArgs {
    /// Number of most recent JSONL log lines to return (1-500).
    #[arg(long, default_value_t = 50)]
    #[serde(default = "default_tail_lines")]
    pub lines: usize,
}

/// Parameters for `palex debug-bundle` / MCP `create_debug_bundle`.
#[derive(Debug, Clone, clap::Args, Deserialize, JsonSchema)]
pub struct DebugBundleArgs {
    /// Destination path for the redacted diagnostic ZIP archive.
    #[arg(long)]
    pub out: String,
}

/// Parameters for `palex search` / MCP `search_palette`.
#[derive(Debug, Clone, clap::Args, Deserialize, JsonSchema)]
pub struct SearchArgs {
    /// Search query string (evaluated across commands, smart eval, quicklinks, SSH, and clipboard).
    pub query: String,
    /// Optional tab filter: all, clipboard, pinned, commands.
    #[arg(long)]
    #[serde(default)]
    pub tab: Option<String>,
    /// Maximum number of results to return (1-100).
    #[arg(long, default_value_t = 20)]
    #[serde(default = "default_search_limit")]
    pub limit: usize,
}

/// Parameters for `palex eval` / MCP `eval_expression`.
#[derive(Debug, Clone, clap::Args, Deserialize, JsonSchema)]
pub struct EvalArgs {
    /// Expression to evaluate offline (arithmetic, currency, units, timestamp, radix, color).
    pub expression: String,
}

/// Parameters for `palex clipboard list` / MCP `list_clipboard`.
#[derive(Debug, Clone, clap::Args, Deserialize, JsonSchema)]
pub struct ClipboardListArgs {
    /// Optional substring filter over clipboard preview/text.
    #[arg(long)]
    #[serde(default)]
    pub query: Option<String>,
    /// Restrict results to pinned clipboard entries only.
    #[arg(long)]
    #[serde(default)]
    pub pinned_only: bool,
    /// Optional kind filter: text, image, file_ref.
    #[arg(long)]
    #[serde(default)]
    pub kind: Option<String>,
    /// Maximum number of entries to return (1-100).
    #[arg(long, default_value_t = 20)]
    #[serde(default = "default_search_limit")]
    pub limit: usize,
    /// Offset for pagination.
    #[arg(long, default_value_t = 0)]
    #[serde(default)]
    pub offset: usize,
}

/// Parameters for `palex clipboard add` / MCP `add_clipboard_text`.
#[derive(Debug, Clone, clap::Args, Deserialize, JsonSchema)]
pub struct ClipboardAddArgs {
    /// Plain UTF-8 text content to store in the clipboard database.
    pub text: String,
    /// Optional source app tag (e.g. "cli" or "mcp").
    #[arg(long)]
    #[serde(default)]
    pub source_app: Option<String>,
    /// Mark the inserted clipboard entry as pinned.
    #[arg(long)]
    #[serde(default)]
    pub pinned: bool,
    /// Preview the mutation without writing to storage.
    #[arg(long)]
    #[serde(default)]
    pub dry_run: bool,
}

/// Parameters for `palex clipboard pin` / MCP `toggle_pin_clip`.
#[derive(Debug, Clone, clap::Args, Deserialize, JsonSchema)]
pub struct ClipboardPinArgs {
    /// Clipboard entry ID (with or without leading `clip:` prefix).
    pub id: String,
    /// Preview the mutation without writing to storage.
    #[arg(long)]
    #[serde(default)]
    pub dry_run: bool,
}

/// Parameters for `palex clipboard delete` / MCP `delete_clip`.
#[derive(Debug, Clone, clap::Args, Deserialize, JsonSchema)]
pub struct ClipboardDeleteArgs {
    /// Clipboard entry ID (with or without leading `clip:` prefix).
    pub id: String,
    /// Must be explicitly set to true to execute this destructive deletion.
    #[arg(long)]
    #[serde(default)]
    pub confirm: bool,
    /// Preview the deletion without modifying storage.
    #[arg(long)]
    #[serde(default)]
    pub dry_run: bool,
}

/// Parameters for `palex clipboard clear-unpinned` / MCP `clear_unpinned_clips`.
#[derive(Debug, Clone, clap::Args, Deserialize, JsonSchema)]
pub struct ClipboardClearUnpinnedArgs {
    /// Must be explicitly set to true to clear all unpinned clipboard history.
    #[arg(long)]
    #[serde(default)]
    pub confirm: bool,
    /// Preview how many entries would be removed without modifying storage.
    #[arg(long)]
    #[serde(default)]
    pub dry_run: bool,
}

/// Parameters for `palex quicklinks add` / MCP `add_quicklink`.
#[derive(Debug, Clone, clap::Args, Deserialize, JsonSchema)]
pub struct QuicklinkAddArgs {
    /// Trigger keyword (1-24 ASCII letters/digits/`-`/`_`).
    pub keyword: String,
    /// Display title for the quicklink.
    pub title: String,
    /// HTTPS/HTTP URL template containing `{query}` placeholder.
    pub url_template: String,
    /// Preview the change without writing `settings.json`.
    #[arg(long)]
    #[serde(default)]
    pub dry_run: bool,
}

/// Parameters for `palex quicklinks remove` / MCP `remove_quicklink`.
#[derive(Debug, Clone, clap::Args, Deserialize, JsonSchema)]
pub struct QuicklinkRemoveArgs {
    /// Trigger keyword of the quicklink to remove.
    pub keyword: String,
    /// Must be explicitly set to true to execute this destructive removal.
    #[arg(long)]
    #[serde(default)]
    pub confirm: bool,
    /// Preview the removal without modifying `settings.json`.
    #[arg(long)]
    #[serde(default)]
    pub dry_run: bool,
}

/// Parameters for `palex settings set` / MCP `update_settings`.
#[derive(Debug, Clone, clap::Args, Deserialize, JsonSchema)]
pub struct SettingsUpdateArgs {
    /// UI theme: light, dark, or system.
    #[arg(long)]
    #[serde(default)]
    pub theme: Option<String>,
    /// UI locale: en or zh-CN.
    #[arg(long)]
    #[serde(default)]
    pub locale: Option<String>,
    /// Global activation hotkey string (e.g. "Alt+Space").
    #[arg(long)]
    #[serde(default)]
    pub hotkey: Option<String>,
    /// Empty-query home screen mode: frequent_first, apps_only, or clipboard_first.
    #[arg(long)]
    #[serde(default)]
    pub home_screen_mode: Option<String>,
    /// Toggle automatic startup update check.
    #[arg(long)]
    #[serde(default)]
    pub auto_check_updates: Option<bool>,
    /// Maximum number of unpinned clipboard items (50-5000).
    #[arg(long)]
    #[serde(default)]
    pub max_clipboard_items: Option<usize>,
    /// Clipboard retention window in days (1-365).
    #[arg(long)]
    #[serde(default)]
    pub clipboard_retention_days: Option<u32>,
    /// Preview the settings update without writing `settings.json`.
    #[arg(long)]
    #[serde(default)]
    pub dry_run: bool,
}

/// Headless AI-first application core operating cleanly inside a resolved profile directory.
pub struct PalexCore {
    profile: ResolvedProfile,
}

impl PalexCore {
    /// Opens (and creates if missing) the profile directories for headless CLI/MCP execution.
    pub fn open(cli_profile: Option<&Path>) -> Result<Self, AppError> {
        let profile = resolve_profile(cli_profile);
        fs::create_dir_all(&profile.data_dir).map_err(|err| {
            AppError::new(
                "PROFILE_UNAVAILABLE",
                format!(
                    "cannot create profile directory {}: {err}",
                    profile.data_dir.display()
                ),
                "Pass a writable directory via --profile <DIR> or PALEX_PROFILE.",
            )
        })?;
        fs::create_dir_all(&profile.log_dir).map_err(|err| {
            AppError::new(
                "PROFILE_UNAVAILABLE",
                format!(
                    "cannot create log directory {}: {err}",
                    profile.log_dir.display()
                ),
                "Verify directory permissions or pass another --profile <DIR>.",
            )
        })?;
        Ok(Self { profile })
    }

    pub fn profile(&self) -> &ResolvedProfile {
        &self.profile
    }

    pub fn log_dir(&self) -> &Path {
        &self.profile.log_dir
    }

    fn settings_path(&self) -> PathBuf {
        self.profile.data_dir.join("settings.json")
    }

    fn clipboard_db_path(&self) -> PathBuf {
        self.profile.data_dir.join("clipboard").join("clipboard.db")
    }

    fn plugins_dir(&self) -> PathBuf {
        self.profile.data_dir.join("plugins")
    }

    fn open_clipboard_store(&self) -> Result<ClipboardStore, AppError> {
        let db_path = self.clipboard_db_path();
        if let Some(parent) = db_path.parent() {
            fs::create_dir_all(parent).map_err(|err| {
                AppError::new(
                    "STORAGE_UNAVAILABLE",
                    format!("cannot create clipboard dir {}: {err}", parent.display()),
                    "Run `palex doctor --json` to inspect profile permissions.",
                )
            })?;
        }
        ClipboardStore::open(&db_path).map_err(|err| {
            AppError::new(
                "STORAGE_CORRUPT",
                format!("failed to open clipboard database {}: {err}", db_path.display()),
                "Run `palex doctor --json` or back up and recreate clipboard.db.",
            )
        })
    }

    fn load_settings_for_read(&self) -> Result<AppSettings, AppError> {
        let path = self.settings_path();
        if !path.exists() {
            return Ok(AppSettings::default().sanitized());
        }
        let raw = fs::read_to_string(&path).map_err(|err| {
            AppError::new(
                "STORAGE_READ_FAILED",
                format!("failed to read {}: {err}", path.display()),
                "Run `palex doctor --json` to check profile permissions.",
            )
        })?;
        serde_json::from_str::<AppSettings>(&raw)
            .map(AppSettings::sanitized)
            .map_err(|err| {
                AppError::new(
                    "CONFIG_INVALID",
                    format!("settings.json is invalid JSON: {err}"),
                    "Inspect or repair settings.json, or launch Palex to back it up automatically.",
                )
            })
    }

    fn list_corrupt_settings_backups(&self) -> Vec<String> {
        let Ok(rd) = fs::read_dir(&self.profile.data_dir) else {
            return Vec::new();
        };
        let mut backups: Vec<String> = rd
            .filter_map(Result::ok)
            .filter_map(|entry| entry.file_name().to_str().map(ToString::to_string))
            .filter(|name| name.starts_with("settings.json.corrupt."))
            .collect();
        backups.sort();
        backups
    }

    fn peek_last_update_apply(&self) -> Option<UpdateApplyResult> {
        let path = self.profile.data_dir.join(UPDATE_APPLY_RESULT_FILENAME);
        let raw = fs::read_to_string(&path).ok()?;
        serde_json::from_str::<UpdateApplyResult>(&raw).ok()
    }

    /// Read-only self-diagnostics (`palex doctor --json`). Fast (< 3s) with actionable hints.
    pub fn doctor(&self) -> AppResult {
        let mut checks = Vec::new();

        // 1. Profile directory writable
        let profile_writable = is_dir_writable_probe(&self.profile.data_dir);
        checks.push(json!({
            "id": "profile_writable",
            "ok": profile_writable,
            "detail": redact_sensitive_text(&self.profile.data_dir.display().to_string()),
            "hint": "Fix directory permissions or pass a writable directory via --profile <DIR>.",
        }));

        // 2. Log directory writable
        let logs_writable = is_dir_writable_probe(&self.profile.log_dir);
        checks.push(json!({
            "id": "logs_dir_writable",
            "ok": logs_writable,
            "detail": redact_sensitive_text(&self.profile.log_dir.display().to_string()),
            "hint": "Ensure the logs directory inside the active profile is writable.",
        }));

        // 3. settings.json validity (non-mutating read check)
        let settings_path = self.settings_path();
        let (settings_ok, settings_detail) = if !settings_path.exists() {
            (true, "using defaults (settings.json not created yet)".to_string())
        } else {
            match self.load_settings_for_read() {
                Ok(_) => (true, "valid JSON".to_string()),
                Err(err) => (false, err.message),
            }
        };
        checks.push(json!({
            "id": "settings_valid",
            "ok": settings_ok,
            "detail": settings_detail,
            "hint": "Repair settings.json or restore from settings.json.corrupt.<ts>.",
        }));

        // 4. Corrupt settings backups indicator
        let corrupt_backups = self.list_corrupt_settings_backups();
        checks.push(json!({
            "id": "corrupt_settings_backups",
            "ok": corrupt_backups.is_empty(),
            "detail": if corrupt_backups.is_empty() {
                "none".to_string()
            } else {
                format!("found {} backup(s): {}", corrupt_backups.len(), corrupt_backups.join(", "))
            },
            "hint": "Review settings.json.corrupt.* files to recover custom settings, then delete them.",
        }));

        // 5. Clipboard SQLite WAL health
        let db_check = self.open_clipboard_store().and_then(|store| {
            let mode = store.journal_mode().map_err(|err| {
                AppError::new("STORAGE_CORRUPT", err.to_string(), "Inspect clipboard.db.")
            })?;
            let count = store.count().map_err(|err| {
                AppError::new("STORAGE_CORRUPT", err.to_string(), "Inspect clipboard.db.")
            })?;
            Ok((mode, count))
        });
        checks.push(json!({
            "id": "clipboard_db",
            "ok": db_check.is_ok(),
            "detail": match &db_check {
                Ok((mode, count)) => format!("journal_mode={mode}, items={count}"),
                Err(err) => err.message.clone(),
            },
            "hint": "Back up and remove a corrupted clipboard.db to reinitialize storage.",
        }));

        // 6. Platform permissions / bundle placement / translocation check
        let exe_path = std::env::current_exe().ok();
        let (platform_ok, platform_detail, platform_hint) = match exe_path.as_deref() {
            Some(path) if is_macos_app_translocated(path) => (
                false,
                "running under macOS App Translocation".to_string(),
                "Move Palex.app to /Applications to enable in-app updates and stable TCC grants."
                    .to_string(),
            ),
            Some(path) => match diagnose_self_install_support(path) {
                Ok(()) => (
                    true,
                    format!("os={}, arch={}, self_update=ready", std::env::consts::OS, std::env::consts::ARCH),
                    "No action required.".to_string(),
                ),
                Err(reason) => (
                    true,
                    format!(
                        "os={}, arch={}, self_update=manual ({reason})",
                        std::env::consts::OS,
                        std::env::consts::ARCH
                    ),
                    "Use an installed release bundle for one-click in-app self-update.".to_string(),
                ),
            },
            None => (
                true,
                format!("os={}, arch={}", std::env::consts::OS, std::env::consts::ARCH),
                "No action required.".to_string(),
            ),
        };
        checks.push(json!({
            "id": "platform_and_updater",
            "ok": platform_ok,
            "detail": platform_detail,
            "hint": platform_hint,
        }));

        // 7. File search backend availability (fast, zero-subprocess check)
        #[cfg(target_os = "macos")]
        let (fs_ok, fs_detail, fs_hint) = {
            let mdfind_exists = Path::new("/usr/bin/mdfind").is_file();
            (
                mdfind_exists,
                if mdfind_exists {
                    "macOS Spotlight (/usr/bin/mdfind) available"
                } else {
                    "/usr/bin/mdfind missing"
                }
                .to_string(),
                "Spotlight indexing is required for native macOS file search.".to_string(),
            )
        };
        #[cfg(target_os = "windows")]
        let (fs_ok, fs_detail, fs_hint) = (
            true,
            "Windows Everything IPC with shallow folder fallback configured".to_string(),
            "Run Everything 1.4/1.5 for instant full-disk file search.".to_string(),
        );
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        let (fs_ok, fs_detail, fs_hint) = (
            true,
            "Shallow folder fallback configured".to_string(),
            "No action required.".to_string(),
        );
        checks.push(json!({
            "id": "file_search_backend",
            "ok": fs_ok,
            "detail": fs_detail,
            "hint": fs_hint,
        }));

        // 8. External Tier 2 plugin manifests (read-only discovery, zero subprocesses)
        let plugin_discovery = discover_plugins(&self.plugins_dir()).unwrap_or_default();
        let valid_plugins = plugin_discovery
            .iter()
            .filter(|p| matches!(p, DiscoveredPlugin::Valid(_)))
            .count();
        let invalid_plugins = plugin_discovery
            .iter()
            .filter(|p| matches!(p, DiscoveredPlugin::Invalid(_)))
            .count();
        checks.push(json!({
            "id": "external_plugins",
            "ok": invalid_plugins == 0,
            "detail": format!(
                "{valid_plugins} valid, {invalid_plugins} invalid in {}",
                redact_sensitive_text(&self.plugins_dir().display().to_string())
            ),
            "hint": "Fix invalid manifest.json files under <profile>/plugins/<id>/.",
        }));

        let healthy = checks.iter().all(|c| c["ok"] == true);
        Ok(json!({
            "healthy": healthy,
            "version": env!("CARGO_PKG_VERSION"),
            "profile": redact_sensitive_text(&self.profile.data_dir.display().to_string()),
            "isolated": self.profile.isolated,
            "checks": checks,
        }))
    }

    /// Read-only runtime state snapshot (`palex status --json`). Never includes secrets.
    pub fn status(&self) -> AppResult {
        let settings = self.load_settings_for_read()?;
        let store = self.open_clipboard_store()?;
        let total_clips = store.count().unwrap_or(0);
        let pinned_clips = store.count_pinned().unwrap_or(0);

        let scope = resolve_instance_scope_for_profile(Some(&self.profile.data_dir));
        let gui_running = is_primary_instance_running(&scope);
        let last_error = find_last_error_line(&self.profile.log_dir);
        let last_update_apply = self.peek_last_update_apply();

        Ok(json!({
            "version": env!("CARGO_PKG_VERSION"),
            "profile": redact_sensitive_text(&self.profile.data_dir.display().to_string()),
            "log_dir": redact_sensitive_text(&self.profile.log_dir.display().to_string()),
            "isolated": self.profile.isolated,
            "portable_mode": self.profile.portable,
            "config": redact_settings_summary(&settings),
            "clipboard": {
                "total_count": total_clips,
                "pinned_count": pinned_clips,
            },
            "runtime": {
                "gui_running": gui_running,
                "instance_scope": scope,
                "tray_mode": "custom_popover",
                "window_state": if gui_running { "resident_running" } else { "headless" },
            },
            "last_error": last_error,
            "last_update_apply": last_update_apply,
        }))
    }

    /// Returns parsed & redacted recent lines from daily JSONL logs.
    pub fn tail_logs(&self, req: &TailLogsArgs) -> AppResult {
        let lines = tail_log_lines(&self.profile.log_dir, req.lines);
        Ok(json!({
            "log_dir": redact_sensitive_text(&self.profile.log_dir.display().to_string()),
            "count": lines.len(),
            "lines": lines,
        }))
    }

    /// Creates a redacted diagnostic ZIP bundle (`palex debug-bundle --out <zip>`).
    pub fn create_debug_bundle(&self, req: &DebugBundleArgs, source: Source) -> AppResult {
        let trimmed = req.out.trim();
        if trimmed.is_empty() {
            return Err(AppError::new(
                "INVALID_ARGUMENT",
                "output path (--out) cannot be empty",
                "Pass a writable .zip file path, e.g. --out /tmp/palex-debug.zip.",
            ));
        }
        let out_path = PathBuf::from(trimmed);
        if let Some(parent) = out_path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|err| {
                AppError::new(
                    "IO_ERROR",
                    format!("cannot create parent directory {}: {err}", parent.display()),
                    "Choose a writable output path via --out <PATH>.",
                )
            })?;
        }

        let doctor_val = self.doctor()?;
        let status_val = self.status().unwrap_or_else(|err| err.to_json());
        let settings_val = match self.load_settings_for_read() {
            Ok(s) => redact_settings_summary(&s),
            Err(err) => err.to_json(),
        };
        let version_val = json!({
            "name": env!("CARGO_PKG_NAME"),
            "version": env!("CARGO_PKG_VERSION"),
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
            "generated_at_ms": SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0),
        });

        let file = File::create(&out_path).map_err(|err| {
            AppError::new(
                "IO_ERROR",
                format!("failed to create debug bundle {}: {err}", out_path.display()),
                "Choose a writable file path via --out <PATH>.",
            )
        })?;
        let mut zip = ZipWriter::new(file);
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        let mut entries = Vec::new();

        for (name, val) in [
            ("version.json", version_val),
            ("doctor.json", doctor_val),
            ("status.json", status_val),
            ("settings.redacted.json", settings_val),
        ] {
            zip.start_file(name, options).map_err(|err| {
                AppError::new("IO_ERROR", format!("zip write error: {err}"), "Retry debug-bundle.")
            })?;
            let encoded = serde_json::to_vec_pretty(&val).unwrap_or_default();
            zip.write_all(&encoded).map_err(|err| {
                AppError::new("IO_ERROR", format!("zip write error: {err}"), "Retry debug-bundle.")
            })?;
            entries.push(name.to_string());
        }

        for log_path in list_log_files_sorted(&self.profile.log_dir) {
            let Some(file_name) = log_path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let Ok(raw) = fs::read_to_string(&log_path) else {
                continue;
            };
            let redacted_lines: Vec<String> = raw
                .lines()
                .map(|line| {
                    serde_json::from_str::<Value>(line)
                        .map(crate::logging::redact_json_value)
                        .ok()
                        .and_then(|v| serde_json::to_string(&v).ok())
                        .unwrap_or_else(|| redact_sensitive_text(line))
                })
                .collect();
            let entry_name = format!("logs/{file_name}");
            zip.start_file(&entry_name, options).map_err(|err| {
                AppError::new("IO_ERROR", format!("zip write error: {err}"), "Retry debug-bundle.")
            })?;
            zip.write_all(redacted_lines.join("\n").as_bytes())
                .map_err(|err| {
                    AppError::new("IO_ERROR", format!("zip write error: {err}"), "Retry debug-bundle.")
                })?;
            entries.push(entry_name);
        }

        let finished = zip.finish().map_err(|err| {
            AppError::new("IO_ERROR", format!("failed to finalize zip archive: {err}"), "Retry debug-bundle.")
        })?;
        drop(finished);

        let bytes = fs::metadata(&out_path).map(|m| m.len()).unwrap_or(0);
        tracing::info!(
            target: "audit",
            source = source.as_str(),
            action = "create_debug_bundle",
            object_id = %redact_sensitive_text(&out_path.display().to_string()),
            bytes,
        );

        Ok(json!({
            "out": out_path.display().to_string(),
            "bytes": bytes,
            "entries": entries,
        }))
    }

    /// Evaluates an expression offline across arithmetic, currency baseline, units, timestamp, radix, and color.
    pub fn eval_expression(&self, req: &EvalArgs) -> AppResult {
        let expr = req.expression.trim();
        if expr.is_empty() {
            return Err(AppError::new(
                "INVALID_ARGUMENT",
                "expression cannot be empty",
                "Pass an arithmetic, currency, unit, timestamp, radix, or color expression.",
            ));
        }

        if let Some(calc) = evaluate_expression(expr) {
            return Ok(json!({
                "kind": "arithmetic",
                "input": expr,
                "formatted": calc.formatted,
                "value": calc.value,
            }));
        }

        if let Some(curr) = parse_currency_query(expr, "CNY") {
            let rates = baseline_rates_usd();
            if let (Some(&from_rate), Some(&to_rate)) =
                (rates.get(curr.from.as_str()), rates.get(curr.to.as_str()))
                && from_rate > 0.0
            {
                let result = curr.amount / from_rate * to_rate;
                return Ok(json!({
                    "kind": "currency",
                    "input": expr,
                    "amount": curr.amount,
                    "from": curr.from,
                    "to": curr.to,
                    "result": result,
                    "formatted": format!("{result:.2} {}", curr.to),
                    "source": "offline_baseline",
                }));
            }
        }

        if let Some(unit) = evaluate_unit_conversion(expr) {
            return Ok(json!({
                "kind": "unit",
                "input": expr,
                "formatted": unit.formatted_full,
                "value": unit.output_value,
                "from": unit.from_symbol,
                "to": unit.to_symbol,
            }));
        }

        if let Some(ts) = evaluate_timestamp(expr) {
            return Ok(json!({
                "kind": "timestamp",
                "input": expr,
                "title": ts.title,
                "subtitle": ts.subtitle,
                "copy_value": ts.copy_primary,
            }));
        }

        if let Some(radix) = evaluate_radix(expr) {
            return Ok(json!({
                "kind": "radix",
                "input": expr,
                "decimal": radix.dec,
                "hex": radix.hex,
                "binary": radix.bin,
                "octal": radix.oct,
            }));
        }

        if let Some(color) = parse_color(expr) {
            return Ok(json!({
                "kind": "color",
                "input": expr,
                "hex": color.hex,
                "rgb": color.rgb,
                "hsl": color.hsl,
            }));
        }

        Err(AppError::new(
            "NOT_FOUND",
            format!("unable to evaluate expression '{expr}'"),
            "Try arithmetic (e.g. '2 + 2 * 10'), currency ('100 usd to cny'), units ('16 GiB to MB'), 'now', '0xff', or '#cf4529'.",
        ))
    }

    /// Searches built-in commands, offline evaluator, quicklinks, validated SSH hosts, and clipboard history.
    pub fn search(&self, req: &SearchArgs) -> AppResult {
        let query = req.query.trim();
        let tab = req
            .tab
            .as_deref()
            .unwrap_or("all")
            .trim()
            .to_ascii_lowercase();
        let limit = req.limit.clamp(1, 100);
        let settings = self.load_settings_for_read()?;
        let mut items: Vec<Value> = Vec::new();

        if (tab == "all" || tab == "commands")
            && !query.is_empty()
            && let Ok(eval_val) = self.eval_expression(&EvalArgs {
                expression: query.to_string(),
            })
        {
            items.push(json!({
                "category": "calculator",
                "id": format!("eval:{query}"),
                "title": eval_val.get("formatted").or_else(|| eval_val.get("hex")).or_else(|| eval_val.get("copy_value")).cloned().unwrap_or(json!(query)),
                "detail": eval_val,
                "score": 10_000,
            }));
        }

        if tab == "all" || tab == "commands" {
            for cmd in builtin_commands() {
                let score = if query.is_empty() {
                    500
                } else {
                    match fuzzy_score_text(query, &cmd.title) {
                        Some((s, _)) => s,
                        None => continue,
                    }
                };
                items.push(json!({
                    "category": "command",
                    "id": cmd.id,
                    "title": cmd.title,
                    "subtitle": cmd.subtitle,
                    "score": score,
                }));
            }

            if settings.extensions.quicklinks.enabled {
                for ql in &settings.extensions.quicklinks.items {
                    let prefix = format!("{} ", ql.keyword);
                    if let Some(rest) = query.strip_prefix(&prefix) {
                        let url = render_quicklink_url(&ql.url_template, rest.trim());
                        items.push(json!({
                            "category": "quicklink",
                            "id": ql.id,
                            "title": ql.title,
                            "keyword": ql.keyword,
                            "url": url,
                            "score": 9_000,
                        }));
                    } else if query.is_empty()
                        || ql.keyword.eq_ignore_ascii_case(query)
                        || fuzzy_score_text(query, &ql.title).is_some()
                    {
                        items.push(json!({
                            "category": "quicklink",
                            "id": ql.id,
                            "title": ql.title,
                            "keyword": ql.keyword,
                            "url_template": ql.url_template,
                            "score": 650,
                        }));
                    }
                }
            }
        }

        if tab == "all" || tab == "clipboard" || tab == "pinned" {
            let store = self.open_clipboard_store()?;
            let clip_items = store
                .list(&ClipListQuery {
                    pinned_only: tab == "pinned",
                    kind: None,
                    query: (!query.is_empty()).then(|| query.to_string()),
                    limit,
                    offset: 0,
                    order: ClipListOrder::PinnedFirst,
                })
                .map_err(|err| {
                    AppError::new("STORAGE_READ_FAILED", err.to_string(), "Run `palex doctor --json`.")
                })?;
            for clip in clip_items {
                items.push(json!({
                    "category": "clipboard",
                    "id": format!("clip:{}", clip.id),
                    "clip_id": clip.id,
                    "kind": clip.kind,
                    "preview_text": clip.preview_text,
                    "pinned": clip.pinned,
                    "byte_size": clip.byte_size,
                    "created_at_ms": clip.created_at_ms,
                    "score": if clip.pinned { 800 } else { 700 },
                }));
            }
        }

        items.sort_by(|a, b| {
            let sa = a["score"].as_u64().unwrap_or(0);
            let sb = b["score"].as_u64().unwrap_or(0);
            sb.cmp(&sa)
        });
        items.truncate(limit);

        Ok(json!({
            "query": query,
            "tab": tab,
            "count": items.len(),
            "items": items,
        }))
    }

    /// Lists clipboard entries from the profile's SQLite WAL database.
    pub fn list_clipboard(&self, req: &ClipboardListArgs) -> AppResult {
        let kind = match req.kind.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            None => None,
            Some("text") => Some(ClipKind::Text),
            Some("image") => Some(ClipKind::Image),
            Some("file_ref") => Some(ClipKind::FileRef),
            Some(other) => {
                return Err(AppError::new(
                    "INVALID_ARGUMENT",
                    format!("unsupported clipboard kind '{other}'"),
                    "Use one of: text, image, file_ref.",
                ));
            }
        };

        let store = self.open_clipboard_store()?;
        let limit = req.limit.clamp(1, 100);
        let items = store
            .list(&ClipListQuery {
                pinned_only: req.pinned_only,
                kind,
                query: req.query.as_ref().map(|q| q.trim().to_string()).filter(|q| !q.is_empty()),
                limit,
                offset: req.offset,
                order: ClipListOrder::PinnedFirst,
            })
            .map_err(|err| {
                AppError::new("STORAGE_READ_FAILED", err.to_string(), "Run `palex doctor --json`.")
            })?;

        let serialized: Vec<Value> = items
            .into_iter()
            .map(|c| {
                json!({
                    "id": c.id,
                    "kind": c.kind,
                    "mime": c.mime,
                    "sha256": c.sha256,
                    "byte_size": c.byte_size,
                    "preview_text": c.preview_text,
                    "inline_text": c.inline_text,
                    "pinned": c.pinned,
                    "source_app": c.source_app,
                    "created_at_ms": c.created_at_ms,
                    "last_used_at_ms": c.last_used_at_ms,
                })
            })
            .collect();

        Ok(json!({
            "total_count": store.count().unwrap_or(serialized.len()),
            "pinned_count": store.count_pinned().unwrap_or(0),
            "count": serialized.len(),
            "items": serialized,
        }))
    }

    /// Inserts plain UTF-8 text into the profile's clipboard history database.
    pub fn add_clipboard_text(&self, req: &ClipboardAddArgs, source: Source) -> AppResult {
        if req.text.is_empty() {
            return Err(AppError::new(
                "INVALID_ARGUMENT",
                "clipboard text cannot be empty",
                "Provide non-empty UTF-8 text to store.",
            ));
        }
        let bytes = req.text.as_bytes();
        if bytes.len() > MAX_INLINE_TEXT_BYTES {
            return Err(AppError::new(
                "INVALID_ARGUMENT",
                format!(
                    "text exceeds maximum inline clipboard size ({} bytes > {} bytes)",
                    bytes.len(),
                    MAX_INLINE_TEXT_BYTES
                ),
                "Shorten the text payload to at most 64 KiB.",
            ));
        }

        let digest = sha256_hex(bytes);
        let preview = build_preview_text(&req.text, DEFAULT_PREVIEW_MAX_CHARS);
        if req.dry_run {
            return Ok(json!({
                "dry_run": true,
                "would_add": {
                    "sha256": digest,
                    "byte_size": bytes.len(),
                    "preview_text": preview,
                    "pinned": req.pinned,
                }
            }));
        }

        let settings = self.load_settings_for_read()?;
        let store = self.open_clipboard_store()?;
        let inline = truncate_utf8_bytes(&req.text, MAX_INLINE_TEXT_BYTES);
        let inserted = store
            .insert_or_bump(NewClipItem {
                id: Some(Uuid::new_v4().to_string()),
                kind: ClipKind::Text,
                mime: "text/plain".to_string(),
                sha256: digest,
                byte_size: bytes.len() as u64,
                preview_text: preview,
                inline_text: Some(inline),
                thumb_b64: None,
                blob_path: None,
                image_width: None,
                image_height: None,
                origin_device_id: settings.device_id,
                origin_platform: current_platform(),
                source_app: req
                    .source_app
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .or_else(|| Some(format!("palex-{}", source.as_str()))),
                now_ms: now_epoch_ms(),
                pinned: req.pinned,
            })
            .map_err(|err| {
                AppError::new("STORAGE_WRITE_FAILED", err.to_string(), "Run `palex doctor --json`.")
            })?;

        tracing::info!(
            target: "audit",
            source = source.as_str(),
            action = "add_clipboard_text",
            object_id = %inserted.id,
            pinned = inserted.pinned,
            byte_size = inserted.byte_size,
        );

        Ok(json!({
            "id": inserted.id,
            "sha256": inserted.sha256,
            "byte_size": inserted.byte_size,
            "preview_text": inserted.preview_text,
            "pinned": inserted.pinned,
        }))
    }

    /// Toggles pin state on an existing clipboard entry.
    pub fn toggle_pin_clip(&self, req: &ClipboardPinArgs, source: Source) -> AppResult {
        let raw_id = req.id.trim().strip_prefix("clip:").unwrap_or(req.id.trim());
        if raw_id.is_empty() {
            return Err(AppError::new(
                "INVALID_ARGUMENT",
                "clipboard entry id cannot be empty",
                "Call list_clipboard to inspect valid clipboard entry IDs.",
            ));
        }

        let store = self.open_clipboard_store()?;
        let existing = store
            .get_by_id(raw_id)
            .map_err(|err| {
                AppError::new("STORAGE_READ_FAILED", err.to_string(), "Run `palex doctor --json`.")
            })?
            .ok_or_else(|| {
                AppError::new(
                    "NOT_FOUND",
                    format!("clipboard item '{raw_id}' not found"),
                    "Call list_clipboard to see existing clipboard item IDs.",
                )
            })?;

        if req.dry_run {
            return Ok(json!({
                "dry_run": true,
                "id": existing.id,
                "current_pinned": existing.pinned,
                "would_pin": !existing.pinned,
            }));
        }

        let updated = store
            .toggle_pin(raw_id)
            .map_err(|err| {
                AppError::new("STORAGE_WRITE_FAILED", err.to_string(), "Run `palex doctor --json`.")
            })?
            .ok_or_else(|| {
                AppError::new(
                    "NOT_FOUND",
                    format!("clipboard item '{raw_id}' not found"),
                    "Call list_clipboard to see existing clipboard item IDs.",
                )
            })?;

        tracing::info!(
            target: "audit",
            source = source.as_str(),
            action = "toggle_pin_clip",
            object_id = %updated.id,
            pinned = updated.pinned,
        );

        Ok(json!({
            "id": updated.id,
            "pinned": updated.pinned,
        }))
    }

    /// Deletes a single clipboard entry (destructive; requires `confirm: true` unless `dry_run: true`).
    pub fn delete_clip(&self, req: &ClipboardDeleteArgs, source: Source) -> AppResult {
        let raw_id = req.id.trim().strip_prefix("clip:").unwrap_or(req.id.trim());
        if raw_id.is_empty() {
            return Err(AppError::new(
                "INVALID_ARGUMENT",
                "clipboard entry id cannot be empty",
                "Call list_clipboard to inspect valid clipboard entry IDs.",
            ));
        }

        let store = self.open_clipboard_store()?;
        let existing = store
            .get_by_id(raw_id)
            .map_err(|err| {
                AppError::new("STORAGE_READ_FAILED", err.to_string(), "Run `palex doctor --json`.")
            })?
            .ok_or_else(|| {
                AppError::new(
                    "NOT_FOUND",
                    format!("clipboard item '{raw_id}' not found"),
                    "Call list_clipboard to see existing clipboard item IDs.",
                )
            })?;

        if req.dry_run {
            return Ok(json!({
                "dry_run": true,
                "would_delete": existing.id,
                "preview_text": existing.preview_text,
            }));
        }

        if !req.confirm {
            return Err(AppError::new(
                "CONFIRMATION_REQUIRED",
                format!("deleting clipboard item '{raw_id}' requires explicit confirmation"),
                "Retry with --confirm (CLI) or confirm: true (MCP), or pass dry_run: true to preview.",
            ));
        }

        let deleted = store
            .delete(raw_id)
            .map_err(|err| {
                AppError::new("STORAGE_WRITE_FAILED", err.to_string(), "Run `palex doctor --json`.")
            })?
            .is_some();

        tracing::info!(
            target: "audit",
            source = source.as_str(),
            action = "delete_clip",
            object_id = raw_id,
            deleted,
        );

        Ok(json!({
            "id": raw_id,
            "deleted": deleted,
        }))
    }

    /// Clears all unpinned clipboard entries (destructive; requires `confirm: true` unless `dry_run: true`).
    pub fn clear_unpinned_clips(
        &self,
        req: &ClipboardClearUnpinnedArgs,
        source: Source,
    ) -> AppResult {
        let mut store = self.open_clipboard_store()?;
        let total = store.count().unwrap_or(0);
        let pinned = store.count_pinned().unwrap_or(0);
        let unpinned = total.saturating_sub(pinned);

        if req.dry_run {
            return Ok(json!({
                "dry_run": true,
                "would_remove_count": unpinned,
                "pinned_preserved": pinned,
            }));
        }

        if !req.confirm {
            return Err(AppError::new(
                "CONFIRMATION_REQUIRED",
                format!("clearing {unpinned} unpinned clipboard item(s) requires explicit confirmation"),
                "Retry with --confirm (CLI) or confirm: true (MCP), or pass dry_run: true to preview.",
            ));
        }

        let outcome = store.clear_unpinned().map_err(|err| {
            AppError::new("STORAGE_WRITE_FAILED", err.to_string(), "Run `palex doctor --json`.")
        })?;

        tracing::info!(
            target: "audit",
            source = source.as_str(),
            action = "clear_unpinned_clips",
            object_id = "unpinned",
            removed_count = outcome.removed_count,
        );

        Ok(json!({
            "removed_count": outcome.removed_count,
            "pinned_preserved": pinned,
        }))
    }

    /// Returns redacted non-secret settings for the active profile.
    pub fn get_settings(&self) -> AppResult {
        let settings = self.load_settings_for_read()?;
        Ok(redact_settings_summary(&settings))
    }

    /// Updates safe non-secret settings fields (`dry_run` supported).
    pub fn update_settings(&self, req: &SettingsUpdateArgs, source: Source) -> AppResult {
        let path = self.settings_path();
        let mut settings = if path.exists() {
            self.load_settings_for_read()?
        } else {
            load_settings_checked(&path).settings
        };

        let mut changed_fields: Vec<&'static str> = Vec::new();
        if let Some(theme_raw) = req.theme.as_deref().map(str::trim) {
            settings.theme = match theme_raw.to_ascii_lowercase().as_str() {
                "light" => ThemeMode::Light,
                "dark" => ThemeMode::Dark,
                "system" => ThemeMode::System,
                other => {
                    return Err(AppError::new(
                        "INVALID_ARGUMENT",
                        format!("invalid theme '{other}'"),
                        "Use one of: light, dark, system.",
                    ));
                }
            };
            changed_fields.push("theme");
        }
        if let Some(locale_raw) = req.locale.as_deref().map(str::trim) {
            settings.locale = match locale_raw {
                "en" | "EN" => LocaleCode::En,
                "zh-CN" | "zh-cn" | "zh" => LocaleCode::ZhCn,
                other => {
                    return Err(AppError::new(
                        "INVALID_ARGUMENT",
                        format!("invalid locale '{other}'"),
                        "Use one of: en, zh-CN.",
                    ));
                }
            };
            changed_fields.push("locale");
        }
        if let Some(hotkey_raw) = req.hotkey.as_deref().map(str::trim) {
            if hotkey_raw.is_empty() || hotkey_raw.len() > 64 {
                return Err(AppError::new(
                    "INVALID_ARGUMENT",
                    "hotkey must be 1-64 characters",
                    "Pass a valid shortcut such as 'Alt+Space'.",
                ));
            }
            settings.hotkey = hotkey_raw.to_string();
            changed_fields.push("hotkey");
        }
        if let Some(mode_raw) = req.home_screen_mode.as_deref().map(str::trim) {
            settings.home_screen_mode = match mode_raw.to_ascii_lowercase().as_str() {
                "frequent_first" => HomeScreenMode::FrequentFirst,
                "apps_only" => HomeScreenMode::AppsOnly,
                "clipboard_first" => HomeScreenMode::ClipboardFirst,
                other => {
                    return Err(AppError::new(
                        "INVALID_ARGUMENT",
                        format!("invalid home_screen_mode '{other}'"),
                        "Use one of: frequent_first, apps_only, clipboard_first.",
                    ));
                }
            };
            changed_fields.push("home_screen_mode");
        }
        if let Some(auto_check) = req.auto_check_updates {
            settings.auto_check_updates = auto_check;
            changed_fields.push("auto_check_updates");
        }
        if let Some(max_items) = req.max_clipboard_items {
            if !(50..=5_000).contains(&max_items) {
                return Err(AppError::new(
                    "INVALID_ARGUMENT",
                    "max_clipboard_items must be between 50 and 5000",
                    "Retry with a value in 50..=5000.",
                ));
            }
            settings.max_clipboard_items = max_items;
            changed_fields.push("max_clipboard_items");
        }
        if let Some(retention) = req.clipboard_retention_days {
            if !(1..=365).contains(&retention) {
                return Err(AppError::new(
                    "INVALID_ARGUMENT",
                    "clipboard_retention_days must be between 1 and 365",
                    "Retry with a value in 1..=365.",
                ));
            }
            settings.clipboard_retention_days = retention;
            changed_fields.push("clipboard_retention_days");
        }

        if changed_fields.is_empty() {
            return Err(AppError::new(
                "INVALID_ARGUMENT",
                "no settings fields specified to update",
                "Specify at least one field (theme, locale, hotkey, home_screen_mode, auto_check_updates, max_clipboard_items, clipboard_retention_days).",
            ));
        }

        let sanitized = settings.sanitized();
        if req.dry_run {
            return Ok(json!({
                "dry_run": true,
                "changed_fields": changed_fields,
                "would_save": redact_settings_summary(&sanitized),
            }));
        }

        save_settings(&path, &sanitized).map_err(|err| {
            AppError::new("STORAGE_WRITE_FAILED", err, "Run `palex doctor --json`.")
        })?;

        tracing::info!(
            target: "audit",
            source = source.as_str(),
            action = "update_settings",
            object_id = "settings.json",
            fields = %changed_fields.join(","),
        );

        Ok(json!({
            "changed_fields": changed_fields,
            "settings": redact_settings_summary(&sanitized),
        }))
    }

    /// Lists configured web quicklinks.
    pub fn list_quicklinks(&self) -> AppResult {
        let settings = self.load_settings_for_read()?;
        Ok(json!({
            "enabled": settings.extensions.quicklinks.enabled,
            "count": settings.extensions.quicklinks.items.len(),
            "items": settings.extensions.quicklinks.items,
        }))
    }

    /// Adds a web quicklink (`dry_run` supported).
    pub fn add_quicklink(&self, req: &QuicklinkAddArgs, source: Source) -> AppResult {
        let keyword = req.keyword.trim().to_ascii_lowercase();
        if keyword.is_empty()
            || keyword.len() > 24
            || !keyword
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return Err(AppError::new(
                "INVALID_ARGUMENT",
                "quicklink keyword must be 1-24 ASCII alphanumeric, '-', or '_' characters",
                "Retry with a clean keyword such as 'docs' or 'gh'.",
            ));
        }
        let title = req.title.trim();
        if title.is_empty() || title.chars().count() > 64 {
            return Err(AppError::new(
                "INVALID_ARGUMENT",
                "quicklink title must be 1-64 characters",
                "Provide a concise quicklink title.",
            ));
        }
        let template = req.url_template.trim();
        if !(template.starts_with("https://") || template.starts_with("http://"))
            || template.bytes().any(|b| b < 0x20 || b == 0x7f)
        {
            return Err(AppError::new(
                "INVALID_ARGUMENT",
                "quicklink url_template must start with https:// or http:// and contain no control characters",
                "Provide a URL template like 'https://docs.rs/releases/search?query={query}'.",
            ));
        }

        let path = self.settings_path();
        let mut settings = if path.exists() {
            self.load_settings_for_read()?
        } else {
            load_settings_checked(&path).settings
        };

        if settings
            .extensions
            .quicklinks
            .items
            .iter()
            .any(|item| item.keyword.eq_ignore_ascii_case(&keyword))
        {
            return Err(AppError::new(
                "ALREADY_EXISTS",
                format!("quicklink keyword '{keyword}' already exists"),
                "Call list_quicklinks to view existing keywords or remove_quicklink first.",
            ));
        }

        let entry = QuicklinkConfig {
            id: format!("quicklink-{keyword}"),
            keyword: keyword.clone(),
            title: title.to_string(),
            url_template: template.to_string(),
        };

        if req.dry_run {
            return Ok(json!({
                "dry_run": true,
                "would_add": entry,
            }));
        }

        settings.extensions.quicklinks.items.push(entry.clone());
        let sanitized = settings.sanitized();
        save_settings(&path, &sanitized).map_err(|err| {
            AppError::new("STORAGE_WRITE_FAILED", err, "Run `palex doctor --json`.")
        })?;

        tracing::info!(
            target: "audit",
            source = source.as_str(),
            action = "add_quicklink",
            object_id = %keyword,
        );

        Ok(json!({ "added": entry }))
    }

    /// Removes a web quicklink by keyword (destructive; requires `confirm: true` unless `dry_run: true`).
    pub fn remove_quicklink(&self, req: &QuicklinkRemoveArgs, source: Source) -> AppResult {
        let keyword = req.keyword.trim().to_ascii_lowercase();
        if keyword.is_empty() {
            return Err(AppError::new(
                "INVALID_ARGUMENT",
                "quicklink keyword cannot be empty",
                "Call list_quicklinks to inspect existing keywords.",
            ));
        }

        let path = self.settings_path();
        let mut settings = if path.exists() {
            self.load_settings_for_read()?
        } else {
            load_settings_checked(&path).settings
        };

        let Some(pos) = settings
            .extensions
            .quicklinks
            .items
            .iter()
            .position(|item| item.keyword.eq_ignore_ascii_case(&keyword))
        else {
            return Err(AppError::new(
                "NOT_FOUND",
                format!("quicklink '{keyword}' not found"),
                "Call list_quicklinks to see configured quicklinks.",
            ));
        };

        let target = settings.extensions.quicklinks.items[pos].clone();
        if req.dry_run {
            return Ok(json!({
                "dry_run": true,
                "would_remove": target,
            }));
        }
        if !req.confirm {
            return Err(AppError::new(
                "CONFIRMATION_REQUIRED",
                format!("removing quicklink '{keyword}' requires explicit confirmation"),
                "Retry with --confirm (CLI) or confirm: true (MCP), or pass dry_run: true to preview.",
            ));
        }

        settings.extensions.quicklinks.items.remove(pos);
        let sanitized = settings.sanitized();
        save_settings(&path, &sanitized).map_err(|err| {
            AppError::new("STORAGE_WRITE_FAILED", err, "Run `palex doctor --json`.")
        })?;

        tracing::info!(
            target: "audit",
            source = source.as_str(),
            action = "remove_quicklink",
            object_id = %keyword,
        );

        Ok(json!({ "removed": target }))
    }

    /// Lists validated SSH hosts parsed from `~/.ssh/config` (read-only).
    pub fn list_ssh_hosts(&self) -> AppResult {
        let Some(path) = default_ssh_config_path() else {
            return Ok(json!({ "hosts": [], "config_found": false }));
        };
        let Ok(content) = fs::read_to_string(&path) else {
            return Ok(json!({ "hosts": [], "config_found": false }));
        };
        let hosts = parse_ssh_config(&content);
        Ok(json!({
            "config_found": true,
            "count": hosts.len(),
            "hosts": hosts,
        }))
    }

    /// Lists built-in providers and discovered Tier 2 external plugin manifests (zero subprocesses).
    pub fn list_extensions(&self) -> AppResult {
        let settings = self.load_settings_for_read()?;
        let discovery = discover_plugins(&self.plugins_dir()).unwrap_or_default();
        let mut external: Vec<Value> = Vec::new();
        let mut invalid: Vec<Value> = Vec::new();
        for entry in discovery {
            match entry {
                DiscoveredPlugin::Valid(p) => {
                    let disabled = settings
                        .extensions
                        .disabled_plugins
                        .iter()
                        .any(|id| id.eq_ignore_ascii_case(&p.manifest.id));
                    external.push(json!({
                        "id": p.manifest.id,
                        "name": p.manifest.name,
                        "version": p.manifest.version,
                        "tier": "external",
                        "enabled": !disabled,
                    }));
                }
                DiscoveredPlugin::Invalid(inv) => {
                    invalid.push(json!({
                        "id": inv.id,
                        "error": inv.reason,
                    }));
                }
            }
        }

        Ok(json!({
            "builtins": [
                { "id": "builtin.files", "enabled": settings.extensions.file_search.enabled, "trigger": settings.extensions.file_search.trigger },
                { "id": "builtin.smart_eval", "enabled": settings.extensions.smart_eval.enabled },
                { "id": "builtin.quicklinks", "enabled": settings.extensions.quicklinks.enabled, "count": settings.extensions.quicklinks.items.len() },
                { "id": "builtin.shell", "enabled": settings.extensions.shell.enabled, "trigger": settings.extensions.shell.trigger },
                { "id": "builtin.ssh", "enabled": settings.extensions.shell.ssh_enabled, "trigger": "ssh" },
                { "id": "builtin.translator", "enabled": settings.extensions.translator.enabled, "trigger": settings.extensions.translator.trigger },
                { "id": "builtin.system_actions", "enabled": settings.extensions.system_actions_enabled },
                { "id": "builtin.dev_utils", "enabled": settings.extensions.dev_utils_enabled },
            ],
            "external": external,
            "invalid_external": invalid,
        }))
    }

    /// Queries the GitHub Releases update channel without installing (read-only network check).
    pub async fn check_updates(&self) -> AppResult {
        let manager = UpdateManager::new(
            env!("CARGO_PKG_VERSION"),
            Some(self.profile.cache_dir.clone()),
        );
        let status = manager.check_for_updates(None).await.map_err(|err| {
            AppError::new(
                "UPDATE_CHECK_FAILED",
                err,
                "Verify network connectivity or proxy settings, then retry `palex update check --json`.",
            )
        })?;
        serde_json::to_value(status).map_err(|err| {
            AppError::new("INTERNAL", err.to_string(), "Capture diagnostics with `palex debug-bundle`.")
        })
    }
}
