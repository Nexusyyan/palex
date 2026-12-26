//! Daily-rolling JSONL structured logging (`<profile>/logs/app.jsonl.YYYY-MM-DD`),
//! stderr-only human WARN+ diagnostics, 14-day retention pruning, and secret/path redaction.
//!
//! Logs are NEVER written to stdout so CLI `--json` envelopes and MCP stdio frames stay pure.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use tracing_appender::non_blocking::WorkerGuard;
use tracing_appender::rolling::{RollingFileAppender, Rotation};
use tracing_subscriber::filter::LevelFilter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, Layer, fmt};

use crate::settings::AppSettings;

/// Environment filter variable controlling JSONL log verbosity.
pub const LOG_ENV: &str = "PALEX_LOG";

/// Rolling JSONL log file prefix (`app.jsonl.YYYY-MM-DD`).
pub const LOG_FILE_PREFIX: &str = "app.jsonl";

/// Maximum number of daily rolling log files retained in `<profile>/logs/`.
pub const LOG_RETENTION_DAYS: usize = 14;

/// Initializes daily-rolling JSONL file logs + stderr-only human WARN+ logs.
///
/// Always returns an optional [`WorkerGuard`] which the caller should drop cleanly before exit
/// so buffered audit records flush to disk.
pub fn init_logging(log_dir: &Path) -> Option<WorkerGuard> {
    let _ = fs::create_dir_all(log_dir);
    prune_old_log_files(log_dir, LOG_RETENTION_DAYS);

    let file_filter = EnvFilter::try_from_env(LOG_ENV)
        .unwrap_or_else(|_| EnvFilter::new("info"));

    if let Ok(appender) = RollingFileAppender::builder()
        .rotation(Rotation::DAILY)
        .filename_prefix(LOG_FILE_PREFIX)
        .max_log_files(LOG_RETENTION_DAYS)
        .build(log_dir)
    {
        let (file_writer, guard) = tracing_appender::non_blocking(appender);
        let _ = tracing_subscriber::registry()
            .with(
                fmt::layer()
                    .json()
                    .with_writer(file_writer)
                    .with_filter(file_filter),
            )
            .with(
                fmt::layer()
                    .with_writer(std::io::stderr)
                    .with_filter(LevelFilter::WARN),
            )
            .try_init();
        Some(guard)
    } else {
        let _ = tracing_subscriber::registry()
            .with(
                fmt::layer()
                    .with_writer(std::io::stderr)
                    .with_filter(LevelFilter::WARN),
            )
            .try_init();
        None
    }
}

/// Removes oldest `app.jsonl.*` files exceeding `max_files`.
pub fn prune_old_log_files(log_dir: &Path, max_files: usize) {
    let mut files = list_log_files_sorted(log_dir);
    if files.len() <= max_files {
        return;
    }
    let excess = files.len() - max_files;
    for path in files.drain(..excess) {
        let _ = fs::remove_file(path);
    }
}

/// Lists all JSONL log files in `log_dir` sorted lexicographically (oldest date first).
pub fn list_log_files_sorted(log_dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = fs::read_dir(log_dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = rd
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_file()
                && path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|name| name.starts_with(LOG_FILE_PREFIX))
        })
        .collect();
    files.sort();
    files
}

/// Redacts common secret tokens, API keys, Bearer headers, and user home directory paths.
pub fn redact_sensitive_text(input: &str) -> String {
    let mut out = input.to_string();

    if let Some(home) = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
    {
        let home_str = home.to_string_lossy();
        if home_str.len() >= 3 {
            out = out.replace(home_str.as_ref(), "~");
        }
    }

    for marker in ["Bearer ", "bearer "] {
        while let Some(pos) = out.find(marker) {
            let start = pos + marker.len();
            let rest = &out[start..];
            if rest.starts_with("[REDACTED]") {
                break;
            }
            let end_rel = rest
                .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ',' | '}' | ';'))
                .unwrap_or(rest.len());
            if end_rel == 0 {
                break;
            }
            out.replace_range(start..start + end_rel, "[REDACTED]");
        }
    }

    for key_prefix in [
        "token=",
        "api_key=",
        "apikey=",
        "password=",
        "secret=",
        "authorization=",
    ] {
        out = redact_kv_case_insensitive(&out, key_prefix);
    }

    out
}

fn redact_kv_case_insensitive(input: &str, needle_lower: &str) -> String {
    let mut out = input.to_string();
    let mut search_from = 0usize;
    loop {
        let lower = out.to_ascii_lowercase();
        let Some(rel) = lower[search_from..].find(needle_lower) else {
            break;
        };
        let start = search_from + rel + needle_lower.len();
        if start >= out.len() {
            break;
        }
        if out[start..].starts_with("[REDACTED]") {
            search_from = start + "[REDACTED]".len();
            continue;
        }
        let end_rel = out[start..]
            .find(|c: char| c.is_whitespace() || matches!(c, '&' | '"' | '\'' | ',' | '}' | ';'))
            .unwrap_or(out.len() - start);
        if end_rel == 0 {
            search_from = start + 1;
            continue;
        }
        out.replace_range(start..start + end_rel, "[REDACTED]");
        search_from = start + "[REDACTED]".len();
    }
    out
}

/// Recursively redacts string values inside a parsed JSON log line or payload.
pub fn redact_json_value(value: Value) -> Value {
    match value {
        Value::String(s) => Value::String(redact_sensitive_text(&s)),
        Value::Array(arr) => Value::Array(arr.into_iter().map(redact_json_value).collect()),
        Value::Object(map) => {
            let mut next = serde_json::Map::with_capacity(map.len());
            for (k, v) in map {
                let lower = k.to_ascii_lowercase();
                if lower.contains("token")
                    || lower.contains("secret")
                    || lower.contains("password")
                    || lower.contains("api_key")
                    || lower.contains("apikey")
                    || lower == "authorization"
                {
                    if matches!(v, Value::Bool(_)) {
                        next.insert(k, v);
                    } else {
                        next.insert(k, Value::String("[REDACTED]".to_string()));
                    }
                } else {
                    next.insert(k, redact_json_value(v));
                }
            }
            Value::Object(next)
        }
        other => other,
    }
}

/// Produces a redacted configuration summary suitable for `status --json`, `settings get`,
/// and `debug-bundle` (never leaking credentials, tokens, or raw URL userinfo).
pub fn redact_settings_summary(settings: &AppSettings) -> Value {
    let relay_url_redacted = if settings.relay_url.trim().is_empty() {
        String::new()
    } else if let Ok(mut parsed) = url::Url::parse(&settings.relay_url) {
        let _ = parsed.set_username("");
        let _ = parsed.set_password(None);
        parsed.set_query(None);
        parsed.to_string()
    } else {
        "[REDACTED_URL]".to_string()
    };

    json!({
        "theme": settings.theme,
        "locale": settings.locale,
        "hotkey": settings.hotkey,
        "homeScreenMode": settings.home_screen_mode,
        "autoClearSearch": settings.auto_clear_search,
        "idleMemoryReclaim": settings.idle_memory_reclaim,
        "maxClipboardItems": settings.max_clipboard_items,
        "clipboardRetentionDays": settings.clipboard_retention_days,
        "denylistAppCount": settings.denylist_apps.len(),
        "launchAtLogin": settings.launch_at_login,
        "autoCheckUpdates": settings.auto_check_updates,
        "syncEnabled": settings.sync_enabled,
        "syncMode": settings.sync_mode,
        "relayUrl": relay_url_redacted,
        "deviceId": settings.device_id,
        "autoReplaceMode": settings.auto_replace_mode,
        "hasSyncToken": settings.has_sync_token,
        "hasLanSecret": settings.has_lan_secret,
        "lanPort": settings.lan_port,
        "lanDiscoveryEnabled": settings.lan_discovery_enabled,
        "lanPeerCount": settings.lan_peers.len(),
        "fileTransferEnabled": settings.file_transfer.enabled,
        "quicklinkCount": settings.extensions.quicklinks.items.len(),
        "disabledPluginCount": settings.extensions.disabled_plugins.len(),
        "translatorBackend": settings.extensions.translator.backend,
        "hasOpenaiKey": settings.extensions.translator.has_openai_key,
        "hasDeeplKey": settings.extensions.translator.has_deepl_key,
    })
}

/// Reads up to `limit` most recent lines from JSONL log files in `log_dir`, parsed & redacted.
pub fn tail_log_lines(log_dir: &Path, limit: usize) -> Vec<Value> {
    let n = limit.clamp(1, 500);
    let files = list_log_files_sorted(log_dir);
    let mut lines: Vec<Value> = Vec::new();
    for file in files.iter().rev() {
        let Ok(text) = fs::read_to_string(file) else {
            continue;
        };
        for line in text.lines().rev() {
            if lines.len() >= n {
                break;
            }
            if line.trim().is_empty() {
                continue;
            }
            let parsed = serde_json::from_str::<Value>(line)
                .map(redact_json_value)
                .unwrap_or_else(|_| json!({ "raw": redact_sensitive_text(line) }));
            lines.push(parsed);
        }
        if lines.len() >= n {
            break;
        }
    }
    lines.reverse();
    lines
}

/// Scans recent JSONL logs for the most recent `ERROR`-level event (for `status --json`).
pub fn find_last_error_line(log_dir: &Path) -> Option<Value> {
    let lines = tail_log_lines(log_dir, 200);
    lines.into_iter().rev().find(|entry| {
        entry
            .get("level")
            .and_then(Value::as_str)
            .is_some_and(|lvl| lvl.eq_ignore_ascii_case("ERROR"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_bearer_tokens_query_secrets_and_json_secret_fields() {
        let redacted = redact_sensitive_text(
            "Authorization: Bearer super-secret-token-12345 token=abc123&ok=1 password=hunter2",
        );
        assert!(!redacted.contains("super-secret-token-12345"));
        assert!(!redacted.contains("abc123"));
        assert!(!redacted.contains("hunter2"));
        assert!(redacted.contains("Bearer [REDACTED]"));
        assert!(redacted.contains("token=[REDACTED]"));
        assert!(redacted.contains("password=[REDACTED]"));

        let val = redact_json_value(json!({
            "api_key": "sk-secret",
            "hasSyncToken": true,
            "message": "failed with Bearer xyz987"
        }));
        assert_eq!(val["api_key"], "[REDACTED]");
        assert_eq!(val["hasSyncToken"], true);
        assert_eq!(val["message"], "failed with Bearer [REDACTED]");
    }

    #[test]
    fn prunes_old_log_files_keeping_newest_retention_window() {
        let dir = tempfile::tempdir().expect("tempdir");
        for day in 1..=20u32 {
            let path = dir.path().join(format!("app.jsonl.2026-01-{day:02}"));
            fs::write(path, "{}\n").expect("write log");
        }
        prune_old_log_files(dir.path(), 14);
        let remaining = list_log_files_sorted(dir.path());
        assert_eq!(remaining.len(), 14);
        assert!(remaining[0].ends_with("app.jsonl.2026-01-07"));
        assert!(remaining[13].ends_with("app.jsonl.2026-01-20"));
    }
}
