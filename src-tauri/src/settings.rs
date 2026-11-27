//! Persistent desktop preferences (`settings.json`) matching the frontend IPC schema.

use std::fs;
use std::path::Path;

use palex_clipboard::{DEFAULT_MAX_UNPINNED_ITEMS, DEFAULT_RETENTION_DAYS, PrivacyPolicy};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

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

impl LocaleCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::ZhCn => "zh-CN",
        }
    }
}

/// Parses a POSIX or BCP-47 language tag (e.g. `"zh-Hans-CN"`, `"zh_CN.UTF-8"`, `"en_US"`)
/// into a supported [`LocaleCode`], ignoring non-locale sentinel values like `"C"` or `"POSIX"`.
pub fn parse_locale_tag(tag: &str) -> Option<LocaleCode> {
    let trimmed = tag.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower == "c" || lower == "posix" || lower.starts_with("c.") || lower.starts_with("posix.") {
        return None;
    }
    if lower == "zh" || lower.starts_with("zh-") || lower.starts_with("zh_") {
        return Some(LocaleCode::ZhCn);
    }
    Some(LocaleCode::En)
}

/// Detects the preferred OS locale for first-run defaults (`zh*` -> `zh-CN`, otherwise `en`).
pub fn detect_system_locale() -> LocaleCode {
    for key in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Ok(value) = std::env::var(key)
            && let Some(locale) = parse_locale_tag(&value)
        {
            return locale;
        }
    }

    #[cfg(target_os = "macos")]
    {
        if let Some(locale) = detect_macos_preferred_locale() {
            return locale;
        }
    }

    LocaleCode::En
}

#[cfg(target_os = "macos")]
fn detect_macos_preferred_locale() -> Option<LocaleCode> {
    use objc2::rc::autoreleasepool;
    use objc2_foundation::NSLocale;

    autoreleasepool(|_| {
        let langs = NSLocale::preferredLanguages();
        for idx in 0..langs.count() {
            let tag = langs.objectAtIndex(idx).to_string();
            if let Some(locale) = parse_locale_tag(&tag) {
                return Some(locale);
            }
        }
        None
    })
}

/// Generates a stable, anonymous ASCII device identifier (e.g. `mac-a1b2c3d4` / `win-a1b2c3d4`).
pub fn generate_default_device_id() -> String {
    let prefix = {
        #[cfg(target_os = "macos")]
        {
            "mac"
        }
        #[cfg(target_os = "windows")]
        {
            "win"
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            "desktop"
        }
    };
    let simple = Uuid::new_v4().simple().to_string();
    format!("{prefix}-{}", &simple[..8])
}

/// Persisted user preferences exchanged over Tauri IPC.
///
/// NOTE: `has_sync_token` is computed dynamically from the OS Keychain / `TokenStore`
/// and is NEVER persisted to `settings.json` nor trusted from client deserialization.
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
    #[serde(default)]
    pub sync_enabled: bool,
    #[serde(default)]
    pub relay_url: String,
    #[serde(default = "generate_default_device_id")]
    pub device_id: String,
    #[serde(default)]
    pub auto_copy_remote_text: bool,
    #[serde(default, skip_deserializing)]
    pub has_sync_token: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PersistedAppSettings<'a> {
    theme: ThemeMode,
    locale: LocaleCode,
    hotkey: &'a str,
    max_clipboard_items: usize,
    clipboard_retention_days: u32,
    denylist_apps: &'a [String],
    launch_at_login: bool,
    sync_enabled: bool,
    relay_url: &'a str,
    device_id: &'a str,
    auto_copy_remote_text: bool,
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
            sync_enabled: false,
            relay_url: String::new(),
            device_id: generate_default_device_id(),
            auto_copy_remote_text: false,
            has_sync_token: false,
        }
    }
}

impl AppSettings {
    /// Clamps numeric bounds, trims shortcut/relay/device fields, and deduplicates the privacy denylist.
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

        self.relay_url = self.relay_url.trim().to_string();

        let cleaned_device: String = self
            .device_id
            .trim()
            .chars()
            .filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
            .take(64)
            .collect();
        self.device_id = if cleaned_device.is_empty() {
            generate_default_device_id()
        } else {
            cleaned_device
        };

        self
    }

    /// Returns a copy stamped with the live `has_sync_token` flag from the OS Keychain.
    pub fn with_has_sync_token(mut self, has_token: bool) -> Self {
        self.has_sync_token = has_token;
        self
    }
}

/// Loads settings from `path`, auto-detecting the OS locale when no settings file exists yet.
pub fn load_settings(path: &Path) -> AppSettings {
    let Ok(raw) = fs::read_to_string(path) else {
        return AppSettings {
            locale: detect_system_locale(),
            ..AppSettings::default()
        };
    };
    serde_json::from_str::<AppSettings>(&raw)
        .unwrap_or_else(|_| AppSettings {
            locale: detect_system_locale(),
            ..AppSettings::default()
        })
        .sanitized()
}

/// Persists non-secret settings atomically via a temporary sibling file and rename.
///
/// `hasSyncToken` and any Bearer secrets are strictly excluded from the serialized JSON.
pub fn save_settings(path: &Path, settings: &AppSettings) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .map_err(|err| format!("failed to create settings directory: {err}"))?;
    }

    let persisted = PersistedAppSettings {
        theme: settings.theme,
        locale: settings.locale,
        hotkey: &settings.hotkey,
        max_clipboard_items: settings.max_clipboard_items,
        clipboard_retention_days: settings.clipboard_retention_days,
        denylist_apps: &settings.denylist_apps,
        launch_at_login: settings.launch_at_login,
        sync_enabled: settings.sync_enabled,
        relay_url: &settings.relay_url,
        device_id: &settings.device_id,
        auto_copy_remote_text: settings.auto_copy_remote_text,
    };

    let payload = serde_json::to_vec_pretty(&persisted)
        .map_err(|err| format!("failed to serialize settings: {err}"))?;
    let tmp_path = path.with_extension("json.tmp");
    fs::write(&tmp_path, payload)
        .map_err(|err| format!("failed to write temporary settings file: {err}"))?;
    fs::rename(&tmp_path, path)
        .map_err(|err| format!("failed to persist settings file: {err}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_posix_and_bcp47_locale_tags() {
        assert_eq!(parse_locale_tag("zh-Hans-CN"), Some(LocaleCode::ZhCn));
        assert_eq!(parse_locale_tag("zh_CN.UTF-8"), Some(LocaleCode::ZhCn));
        assert_eq!(parse_locale_tag("zh-Hant-TW"), Some(LocaleCode::ZhCn));
        assert_eq!(parse_locale_tag("ZH"), Some(LocaleCode::ZhCn));
        assert_eq!(parse_locale_tag("en_US.UTF-8"), Some(LocaleCode::En));
        assert_eq!(parse_locale_tag("en-GB"), Some(LocaleCode::En));
        assert_eq!(parse_locale_tag("ja-JP"), Some(LocaleCode::En));
        assert_eq!(parse_locale_tag("C"), None);
        assert_eq!(parse_locale_tag("C.UTF-8"), None);
        assert_eq!(parse_locale_tag("POSIX"), None);
        assert_eq!(parse_locale_tag("   "), None);
    }

    #[test]
    fn first_run_load_settings_uses_detected_system_locale_and_generates_device_id() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let missing = tmp.path().join("settings.json");
        let loaded = load_settings(&missing);
        assert_eq!(loaded.locale, detect_system_locale());
        assert_eq!(loaded.hotkey, DEFAULT_HOTKEY);
        assert!(!loaded.sync_enabled);
        assert!(loaded.relay_url.is_empty());
        assert!(!loaded.auto_copy_remote_text);
        assert!(!loaded.has_sync_token);
        assert!(loaded.device_id.contains('-'));
        assert!(loaded.device_id.is_ascii());
    }

    #[test]
    fn phase1_settings_json_deserializes_cleanly_with_sync_defaults() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let path = tmp.path().join("settings.json");
        let phase1_json = r#"{
            "theme": "dark",
            "locale": "zh-CN",
            "hotkey": "Alt+Space",
            "maxClipboardItems": 250,
            "clipboardRetentionDays": 14,
            "denylistApps": ["1Password"],
            "launchAtLogin": true
        }"#;
        fs::write(&path, phase1_json).expect("write phase1 json");

        let loaded = load_settings(&path);
        assert_eq!(loaded.theme, ThemeMode::Dark);
        assert_eq!(loaded.locale, LocaleCode::ZhCn);
        assert_eq!(loaded.max_clipboard_items, 250);
        assert_eq!(loaded.clipboard_retention_days, 14);
        assert!(!loaded.sync_enabled);
        assert_eq!(loaded.relay_url, "");
        assert!(!loaded.auto_copy_remote_text);
        assert!(!loaded.has_sync_token);
        assert!(!loaded.device_id.is_empty());
    }

    #[test]
    fn save_settings_never_persists_has_sync_token() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let path = tmp.path().join("settings.json");
        let settings = AppSettings {
            sync_enabled: true,
            relay_url: "https://relay.example.com".to_string(),
            device_id: "mac-1234abcd".to_string(),
            auto_copy_remote_text: true,
            has_sync_token: true,
            ..AppSettings::default()
        };

        save_settings(&path, &settings).expect("save");
        let raw = fs::read_to_string(&path).expect("read raw settings.json");
        assert!(!raw.contains("hasSyncToken"));
        assert!(!raw.contains("has_sync_token"));
        assert!(raw.contains("\"deviceId\": \"mac-1234abcd\""));
        assert!(raw.contains("\"relayUrl\": \"https://relay.example.com\""));

        let reloaded = load_settings(&path);
        assert!(!reloaded.has_sync_token);
        assert_eq!(reloaded.device_id, "mac-1234abcd");
        assert!(reloaded.sync_enabled);
        assert!(reloaded.auto_copy_remote_text);
    }
}
