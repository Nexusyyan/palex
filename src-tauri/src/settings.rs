//! Persistent desktop preferences (`settings.json`) matching the frontend IPC schema.

use std::fs;
use std::path::Path;

use palex_clipboard::{DEFAULT_MAX_UNPINNED_ITEMS, DEFAULT_RETENTION_DAYS, PrivacyPolicy};
use serde::{Deserialize, Serialize};

/// Default global activation shortcut for summoning the command palette.
pub const DEFAULT_HOTKEY: &str = "Alt+Space";

/// Supported color themes matching `src/types/ipc.ts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    #[default]
    Light,
    Dark,
    System,
}

impl ThemeMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Dark => "dark",
            Self::System => "system",
        }
    }
}

/// Supported UI locales matching `src/types/ipc.ts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum LocaleCode {
    #[default]
    #[serde(rename = "en")]
    En,
    #[serde(rename = "zh-CN")]
    ZhCn,
}

/// Persisted user preferences exchanged over Tauri IPC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppSettings {
    #[serde(default)]
    pub theme: ThemeMode,
    #[serde(default)]
    pub locale: LocaleCode,
    #[serde(default = "default_hotkey")]
    pub hotkey: String,
    #[serde(default = "default_max_clipboard_items")]
    pub max_clipboard_items: usize,
    #[serde(default = "default_retention_days")]
    pub clipboard_retention_days: u32,
    #[serde(default = "default_denylist_apps")]
    pub denylist_apps: Vec<String>,
    #[serde(default)]
    pub launch_at_login: bool,
}

fn default_hotkey() -> String {
    DEFAULT_HOTKEY.to_string()
}

fn default_max_clipboard_items() -> usize {
    DEFAULT_MAX_UNPINNED_ITEMS
}

fn default_retention_days() -> u32 {
    DEFAULT_RETENTION_DAYS
}

fn default_denylist_apps() -> Vec<String> {
    PrivacyPolicy::default_denylist()
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            theme: ThemeMode::Light,
            locale: LocaleCode::En,
            hotkey: default_hotkey(),
            max_clipboard_items: default_max_clipboard_items(),
            clipboard_retention_days: default_retention_days(),
            denylist_apps: default_denylist_apps(),
            launch_at_login: false,
        }
    }
}

impl AppSettings {
    /// Clamps numeric bounds, trims shortcut text, and deduplicates the privacy denylist.
    pub fn sanitized(mut self) -> Self {
        let trimmed_hotkey = self.hotkey.trim();
        self.hotkey = if trimmed_hotkey.is_empty() {
            default_hotkey()
        } else {
            trimmed_hotkey.to_string()
        };

        self.max_clipboard_items = self.max_clipboard_items.clamp(50, 5_000);
        self.clipboard_retention_days = self.clipboard_retention_days.clamp(1, 365);

        let mut deduped = Vec::with_capacity(self.denylist_apps.len());
        for entry in self.denylist_apps {
            let trimmed = entry.trim();
            if trimmed.is_empty() {
                continue;
            }
            if !deduped
                .iter()
                .any(|existing: &String| existing.eq_ignore_ascii_case(trimmed))
            {
                deduped.push(trimmed.to_string());
            }
        }
        self.denylist_apps = deduped;
        self
    }
}

/// Loads settings from `path`, falling back cleanly to defaults when absent or unreadable.
pub fn load_settings(path: &Path) -> AppSettings {
    let Ok(raw) = fs::read_to_string(path) else {
        return AppSettings::default();
    };
    serde_json::from_str::<AppSettings>(&raw)
        .unwrap_or_default()
        .sanitized()
}

/// Persists settings atomically via a temporary sibling file and rename.
pub fn save_settings(path: &Path, settings: &AppSettings) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .map_err(|err| format!("failed to create settings directory: {err}"))?;
    }

    let payload = serde_json::to_vec_pretty(settings)
        .map_err(|err| format!("failed to serialize settings: {err}"))?;
    let tmp_path = path.with_extension("json.tmp");
    fs::write(&tmp_path, payload)
        .map_err(|err| format!("failed to write temporary settings file: {err}"))?;
    fs::rename(&tmp_path, path)
        .map_err(|err| format!("failed to persist settings file: {err}"))?;
    Ok(())
}
