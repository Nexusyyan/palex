//! Persistent desktop preferences (`settings.json`) matching the frontend IPC schema.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use palex_clipboard::{DEFAULT_MAX_UNPINNED_ITEMS, DEFAULT_RETENTION_DAYS, PrivacyPolicy};
use palex_sync::DEFAULT_LAN_PORT;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Default global activation shortcut for summoning the command palette.
pub const DEFAULT_HOTKEY: &str = "Alt+Space";

/// Maximum number of manual LAN peer entries persisted in `settings.json`.
pub const MAX_LAN_PEERS: usize = 64;

/// Maximum number of configured web quicklinks persisted in `settings.json`.
pub const MAX_QUICKLINKS: usize = 128;

/// Maximum number of disabled plugin IDs persisted in `settings.json`.
pub const MAX_DISABLED_PLUGINS: usize = 128;

/// Default maximum image size (MiB) eligible for background auto-replace onto the OS clipboard.
pub const DEFAULT_AUTO_REPLACE_MAX_IMAGE_MB: u32 = 4;

/// Minimum configurable image auto-replace cap (MiB).
pub const MIN_AUTO_REPLACE_MAX_IMAGE_MB: u32 = 1;

/// Maximum configurable image auto-replace cap (MiB), aligned with `MAX_BLOB_BYTES`.
pub const MAX_AUTO_REPLACE_MAX_IMAGE_MB: u32 = 20;

/// Default maximum clipboard file size (MiB) eligible for automatic background pull.
pub const DEFAULT_CLIPBOARD_AUTO_PULL_MAX_MB: u32 = 50;

/// Maximum configurable clipboard auto-pull threshold (MiB).
pub const MAX_CLIPBOARD_AUTO_PULL_MAX_MB: u32 = 500;

/// Active cross-device sync transport mode matching `src/types/ipc.ts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncMode {
    #[default]
    Relay,
    LanP2p,
}

/// Seamless OS clipboard replacement mode for incoming remote clips matching `src/types/ipc.ts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutoReplaceClipboardMode {
    /// Never modify the local OS clipboard automatically; remote items enter history only.
    Off,
    /// Seamlessly replace the local OS clipboard for incoming remote text clips only.
    TextOnly,
    /// Seamlessly replace the local OS clipboard for incoming remote text and thresholded images.
    #[default]
    TextAndImages,
}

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

/// Ordering strategy for the empty-query `All` home screen matching `src/types/ipc.ts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HomeScreenMode {
    /// Show top frequently used applications first, followed by pinned and recent clipboard items.
    #[default]
    FrequentFirst,
    /// Show applications only on the empty home screen, sorted by launch frequency.
    AppsOnly,
    /// Show pinned and recent clipboard entries before applications (classic layout).
    ClipboardFirst,
}

/// Delay policy for clearing previous search input when reopening the Command Palette.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum AutoClearSearchMode {
    #[default]
    #[serde(rename = "immediately")]
    Immediately,
    #[serde(rename = "after_30s")]
    After30s,
    #[serde(rename = "after_1m")]
    After1m,
    #[serde(rename = "after_5m")]
    After5m,
    #[serde(rename = "never")]
    Never,
}

impl AutoClearSearchMode {
    /// Returns the elapsed hide duration after which reopening resets the search bar,
    /// or `None` when previous input should always be preserved.
    pub fn threshold(self) -> Option<Duration> {
        match self {
            Self::Immediately => Some(Duration::ZERO),
            Self::After30s => Some(Duration::from_secs(30)),
            Self::After1m => Some(Duration::from_secs(60)),
            Self::After5m => Some(Duration::from_secs(300)),
            Self::Never => None,
        }
    }

    /// Evaluates whether a palette reopened after `elapsed` hidden time should reset to blank.
    pub fn should_clear_after(self, elapsed: Duration) -> bool {
        self.threshold().is_some_and(|limit| elapsed >= limit)
    }
}

/// Idle delay before destroying hidden WebView windows (`palette` / `tray-popup`) to reclaim RAM.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum IdleMemoryReclaimMode {
    #[serde(rename = "after_5m")]
    After5m,
    #[default]
    #[serde(rename = "after_15m")]
    After15m,
    #[serde(rename = "after_30m")]
    After30m,
    #[serde(rename = "never")]
    Never,
}

impl IdleMemoryReclaimMode {
    /// Returns the hidden-idle duration after which the primary palette WebView is destroyed,
    /// or `None` when WebViews should remain warm permanently.
    pub fn threshold(self) -> Option<Duration> {
        match self {
            Self::After5m => Some(Duration::from_secs(5 * 60)),
            Self::After15m => Some(Duration::from_secs(15 * 60)),
            Self::After30m => Some(Duration::from_secs(30 * 60)),
            Self::Never => None,
        }
    }

    /// Returns the hidden-idle duration for the auxiliary tray popover WebView
    /// (capped at 60s when reclamation is enabled so the popover never lingers).
    pub fn tray_threshold(self) -> Option<Duration> {
        self.threshold().map(|d| d.min(Duration::from_secs(60)))
    }
}

/// Translation backend mode matching `src/types/ipc.ts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TranslatorBackend {
    #[default]
    Free,
    #[serde(rename = "openai_compatible", alias = "open_ai_compatible")]
    OpenAiCompatible,
    #[serde(rename = "deepl", alias = "deep_l")]
    DeepL,
}

/// Native file search provider settings (`palex-files`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileSearchSettings {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_file_search_trigger")]
    pub trigger: String,
    #[serde(default = "default_true")]
    pub ambient_enabled: bool,
    #[serde(default)]
    pub everything_instance: String,
    #[serde(default = "default_file_search_max_results")]
    pub max_results: usize,
}

impl Default for FileSearchSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            trigger: default_file_search_trigger(),
            ambient_enabled: true,
            everything_instance: String::new(),
            max_results: default_file_search_max_results(),
        }
    }
}

impl FileSearchSettings {
    pub fn sanitized(mut self) -> Self {
        let trimmed_trigger = self.trigger.trim();
        self.trigger = if trimmed_trigger.is_empty() {
            default_file_search_trigger()
        } else {
            trimmed_trigger.to_string()
        };
        self.everything_instance = self.everything_instance.trim().to_string();
        self.max_results = self.max_results.clamp(5, 100);
        self
    }
}

/// Smart evaluator and currency conversion settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SmartEvalSettings {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_currency")]
    pub default_currency: String,
    #[serde(default = "default_true")]
    pub currency_auto_refresh: bool,
}

impl Default for SmartEvalSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            default_currency: default_currency(),
            currency_auto_refresh: true,
        }
    }
}

impl SmartEvalSettings {
    pub fn sanitized(mut self) -> Self {
        let cleaned: String = self
            .default_currency
            .trim()
            .chars()
            .filter(char::is_ascii_alphabetic)
            .map(|ch| ch.to_ascii_uppercase())
            .take(3)
            .collect();
        self.default_currency = if cleaned.len() == 3 {
            cleaned
        } else {
            default_currency()
        };
        self
    }
}

/// Translator provider settings.
///
/// NOTE: `has_openai_key` and `has_deepl_key` are computed dynamically from OS Keychain
/// (`TokenStore`) and are NEVER persisted to `settings.json` nor trusted on deserialization.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TranslatorSettings {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_translator_trigger")]
    pub trigger: String,
    #[serde(default)]
    pub backend: TranslatorBackend,
    #[serde(default = "default_translator_target_lang")]
    pub default_target_lang: String,
    #[serde(default = "default_openai_base_url")]
    pub openai_base_url: String,
    #[serde(default = "default_openai_model")]
    pub openai_model: String,
    #[serde(default)]
    pub deepl_pro: bool,
    #[serde(default, skip_deserializing)]
    pub has_openai_key: bool,
    #[serde(default, skip_deserializing)]
    pub has_deepl_key: bool,
}

impl Default for TranslatorSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            trigger: default_translator_trigger(),
            backend: TranslatorBackend::Free,
            default_target_lang: default_translator_target_lang(),
            openai_base_url: default_openai_base_url(),
            openai_model: default_openai_model(),
            deepl_pro: false,
            has_openai_key: false,
            has_deepl_key: false,
        }
    }
}

impl TranslatorSettings {
    pub fn sanitized(mut self) -> Self {
        let trimmed_trigger = self.trigger.trim();
        self.trigger = if trimmed_trigger.is_empty() {
            default_translator_trigger()
        } else {
            trimmed_trigger.to_string()
        };

        let trimmed_lang = self.default_target_lang.trim();
        self.default_target_lang = if trimmed_lang.is_empty() {
            default_translator_target_lang()
        } else {
            trimmed_lang.to_string()
        };

        let trimmed_url = self.openai_base_url.trim().trim_end_matches('/');
        self.openai_base_url = if trimmed_url.is_empty() {
            default_openai_base_url()
        } else {
            trimmed_url.to_string()
        };

        let trimmed_model = self.openai_model.trim();
        self.openai_model = if trimmed_model.is_empty() {
            default_openai_model()
        } else {
            trimmed_model.to_string()
        };

        self
    }
}

/// Quick shell and SSH host provider settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShellSettings {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_shell_trigger")]
    pub trigger: String,
    #[serde(default = "default_true")]
    pub confirm_destructive: bool,
    #[serde(default)]
    pub preferred_terminal: String,
    #[serde(default = "default_true")]
    pub ssh_enabled: bool,
}

impl Default for ShellSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            trigger: default_shell_trigger(),
            confirm_destructive: true,
            preferred_terminal: String::new(),
            ssh_enabled: true,
        }
    }
}

impl ShellSettings {
    pub fn sanitized(mut self) -> Self {
        let trimmed_trigger = self.trigger.trim();
        self.trigger = if trimmed_trigger.is_empty() {
            default_shell_trigger()
        } else {
            trimmed_trigger.to_string()
        };
        self.preferred_terminal = self.preferred_terminal.trim().to_string();
        self
    }
}

/// Individual web quicklink configuration (`{query}` URL template).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuicklinkConfig {
    pub id: String,
    pub keyword: String,
    pub title: String,
    pub url_template: String,
}

/// Web quicklinks provider settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuicklinksSettings {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_quicklinks")]
    pub items: Vec<QuicklinkConfig>,
}

impl Default for QuicklinksSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            items: default_quicklinks(),
        }
    }
}

impl QuicklinksSettings {
    pub fn sanitized(mut self) -> Self {
        let mut deduped: Vec<QuicklinkConfig> =
            Vec::with_capacity(self.items.len().min(MAX_QUICKLINKS));
        for item in self.items {
            if deduped.len() >= MAX_QUICKLINKS {
                break;
            }
            let keyword = item.keyword.trim().to_ascii_lowercase();
            let url_template = item.url_template.trim().to_string();
            if keyword.is_empty() || url_template.is_empty() {
                continue;
            }
            if deduped
                .iter()
                .any(|existing| existing.keyword.eq_ignore_ascii_case(&keyword))
            {
                continue;
            }
            let raw_id = item.id.trim();
            let id = if raw_id.is_empty() {
                format!("quicklink-{keyword}")
            } else {
                raw_id.to_string()
            };
            let raw_title = item.title.trim();
            let title = if raw_title.is_empty() {
                keyword.clone()
            } else {
                raw_title.to_string()
            };
            deduped.push(QuicklinkConfig {
                id,
                keyword,
                title,
                url_template,
            });
        }
        self.items = deduped;
        self
    }
}

/// Cross-device quick file transfer and clipboard file-reference preferences.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileTransferSettings {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub receive_dir: String,
    #[serde(default = "default_true")]
    pub clipboard_file_sync_enabled: bool,
    #[serde(default = "default_clipboard_auto_pull_max_mb")]
    pub clipboard_auto_pull_max_mb: u32,
    #[serde(default = "default_true")]
    pub auto_accept_from_paired: bool,
    #[serde(default)]
    pub modify_clipboard_on_receive: bool,
}

impl Default for FileTransferSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            receive_dir: String::new(),
            clipboard_file_sync_enabled: true,
            clipboard_auto_pull_max_mb: DEFAULT_CLIPBOARD_AUTO_PULL_MAX_MB,
            auto_accept_from_paired: true,
            modify_clipboard_on_receive: false,
        }
    }
}

impl FileTransferSettings {
    pub fn sanitized(mut self) -> Self {
        self.receive_dir = self.receive_dir.trim().to_string();
        self.clipboard_auto_pull_max_mb = self
            .clipboard_auto_pull_max_mb
            .min(MAX_CLIPBOARD_AUTO_PULL_MAX_MB);
        self
    }
}

/// Combined Tier 1 built-in providers and Tier 2 external plugin settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionsSettings {
    #[serde(default)]
    pub file_search: FileSearchSettings,
    #[serde(default)]
    pub smart_eval: SmartEvalSettings,
    #[serde(default)]
    pub translator: TranslatorSettings,
    #[serde(default)]
    pub shell: ShellSettings,
    #[serde(default)]
    pub quicklinks: QuicklinksSettings,
    #[serde(default = "default_true")]
    pub system_actions_enabled: bool,
    #[serde(default = "default_true")]
    pub dev_utils_enabled: bool,
    #[serde(default)]
    pub disabled_plugins: Vec<String>,
    #[serde(default)]
    pub plugin_configs: BTreeMap<String, serde_json::Value>,
}

impl Default for ExtensionsSettings {
    fn default() -> Self {
        Self {
            file_search: FileSearchSettings::default(),
            smart_eval: SmartEvalSettings::default(),
            translator: TranslatorSettings::default(),
            shell: ShellSettings::default(),
            quicklinks: QuicklinksSettings::default(),
            system_actions_enabled: true,
            dev_utils_enabled: true,
            disabled_plugins: Vec::new(),
            plugin_configs: BTreeMap::new(),
        }
    }
}

impl ExtensionsSettings {
    pub fn sanitized(mut self) -> Self {
        self.file_search = self.file_search.sanitized();
        self.smart_eval = self.smart_eval.sanitized();
        self.translator = self.translator.sanitized();
        self.shell = self.shell.sanitized();
        self.quicklinks = self.quicklinks.sanitized();

        let mut deduped_plugins =
            Vec::with_capacity(self.disabled_plugins.len().min(MAX_DISABLED_PLUGINS));
        for plugin_id in self.disabled_plugins {
            if deduped_plugins.len() >= MAX_DISABLED_PLUGINS {
                break;
            }
            let trimmed = plugin_id.trim();
            if trimmed.is_empty() {
                continue;
            }
            if !deduped_plugins
                .iter()
                .any(|existing: &String| existing.eq_ignore_ascii_case(trimmed))
            {
                deduped_plugins.push(trimmed.to_string());
            }
        }
        self.disabled_plugins = deduped_plugins;

        let mut cleaned_configs = BTreeMap::new();
        for (plugin_id, value) in self.plugin_configs {
            let trimmed = plugin_id.trim();
            if trimmed.is_empty() {
                continue;
            }
            cleaned_configs.insert(trimmed.to_string(), value);
        }
        self.plugin_configs = cleaned_configs;

        self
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
/// NOTE: `has_sync_token`, `has_lan_secret`, `extensions.translator.has_openai_key`, and
/// `extensions.translator.has_deepl_key` are computed dynamically from the OS Keychain /
/// `TokenStore` and are NEVER persisted to `settings.json` nor trusted from client deserialization.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppSettings {
    #[serde(default)]
    pub theme: ThemeMode,
    #[serde(default)]
    pub locale: LocaleCode,
    #[serde(default = "default_hotkey")]
    pub hotkey: String,
    #[serde(default)]
    pub home_screen_mode: HomeScreenMode,
    #[serde(default)]
    pub auto_clear_search: AutoClearSearchMode,
    #[serde(default)]
    pub idle_memory_reclaim: IdleMemoryReclaimMode,
    #[serde(default = "default_max_clipboard_items")]
    pub max_clipboard_items: usize,
    #[serde(default = "default_retention_days")]
    pub clipboard_retention_days: u32,
    #[serde(default = "default_denylist_apps")]
    pub denylist_apps: Vec<String>,
    #[serde(default)]
    pub launch_at_login: bool,
    #[serde(default = "default_true")]
    pub auto_check_updates: bool,
    #[serde(default)]
    pub sync_enabled: bool,
    #[serde(default)]
    pub sync_mode: SyncMode,
    #[serde(default)]
    pub relay_url: String,
    #[serde(default = "generate_default_device_id")]
    pub device_id: String,
    #[serde(default = "default_true")]
    pub auto_copy_remote_text: bool,
    #[serde(default)]
    pub auto_replace_mode: AutoReplaceClipboardMode,
    #[serde(default = "default_auto_replace_max_image_mb")]
    pub auto_replace_max_image_mb: u32,
    #[serde(default)]
    pub auto_replace_catchup: bool,
    #[serde(default, skip_deserializing)]
    pub has_sync_token: bool,
    #[serde(default = "default_lan_port")]
    pub lan_port: u16,
    #[serde(default = "default_lan_discovery_enabled")]
    pub lan_discovery_enabled: bool,
    #[serde(default)]
    pub lan_peers: Vec<String>,
    #[serde(default, skip_deserializing)]
    pub has_lan_secret: bool,
    #[serde(default)]
    pub file_transfer: FileTransferSettings,
    #[serde(default)]
    pub extensions: ExtensionsSettings,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PersistedTranslatorSettings<'a> {
    enabled: bool,
    trigger: &'a str,
    backend: TranslatorBackend,
    default_target_lang: &'a str,
    openai_base_url: &'a str,
    openai_model: &'a str,
    deepl_pro: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PersistedExtensionsSettings<'a> {
    file_search: &'a FileSearchSettings,
    smart_eval: &'a SmartEvalSettings,
    translator: PersistedTranslatorSettings<'a>,
    shell: &'a ShellSettings,
    quicklinks: &'a QuicklinksSettings,
    system_actions_enabled: bool,
    dev_utils_enabled: bool,
    disabled_plugins: &'a [String],
    plugin_configs: &'a BTreeMap<String, serde_json::Value>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PersistedAppSettings<'a> {
    theme: ThemeMode,
    locale: LocaleCode,
    hotkey: &'a str,
    home_screen_mode: HomeScreenMode,
    auto_clear_search: AutoClearSearchMode,
    idle_memory_reclaim: IdleMemoryReclaimMode,
    max_clipboard_items: usize,
    clipboard_retention_days: u32,
    denylist_apps: &'a [String],
    launch_at_login: bool,
    auto_check_updates: bool,
    sync_enabled: bool,
    sync_mode: SyncMode,
    relay_url: &'a str,
    device_id: &'a str,
    auto_copy_remote_text: bool,
    auto_replace_mode: AutoReplaceClipboardMode,
    auto_replace_max_image_mb: u32,
    auto_replace_catchup: bool,
    lan_port: u16,
    lan_discovery_enabled: bool,
    lan_peers: &'a [String],
    file_transfer: &'a FileTransferSettings,
    extensions: PersistedExtensionsSettings<'a>,
}

fn default_true() -> bool {
    true
}

fn default_auto_replace_max_image_mb() -> u32 {
    DEFAULT_AUTO_REPLACE_MAX_IMAGE_MB
}

fn default_clipboard_auto_pull_max_mb() -> u32 {
    DEFAULT_CLIPBOARD_AUTO_PULL_MAX_MB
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

fn default_lan_port() -> u16 {
    DEFAULT_LAN_PORT
}

fn default_lan_discovery_enabled() -> bool {
    true
}

fn default_file_search_trigger() -> String {
    "f".to_string()
}

fn default_file_search_max_results() -> usize {
    30
}

fn default_currency() -> String {
    "CNY".to_string()
}

fn default_translator_trigger() -> String {
    "tr".to_string()
}

fn default_translator_target_lang() -> String {
    "zh-CN".to_string()
}

fn default_openai_base_url() -> String {
    "https://api.openai.com/v1".to_string()
}

fn default_openai_model() -> String {
    "gpt-4o-mini".to_string()
}

fn default_shell_trigger() -> String {
    ">".to_string()
}

/// Returns the default built-in web quicklinks.
pub fn default_quicklinks() -> Vec<QuicklinkConfig> {
    vec![
        QuicklinkConfig {
            id: "google".to_string(),
            keyword: "g".to_string(),
            title: "Google".to_string(),
            url_template: "https://www.google.com/search?q={query}".to_string(),
        },
        QuicklinkConfig {
            id: "github".to_string(),
            keyword: "gh".to_string(),
            title: "GitHub".to_string(),
            url_template: "https://github.com/search?q={query}".to_string(),
        },
        QuicklinkConfig {
            id: "duckduckgo".to_string(),
            keyword: "ddg".to_string(),
            title: "DuckDuckGo".to_string(),
            url_template: "https://duckduckgo.com/?q={query}".to_string(),
        },
        QuicklinkConfig {
            id: "wikipedia".to_string(),
            keyword: "wiki".to_string(),
            title: "Wikipedia".to_string(),
            url_template: "https://en.wikipedia.org/wiki/Special:Search?search={query}".to_string(),
        },
        QuicklinkConfig {
            id: "mdn".to_string(),
            keyword: "mdn".to_string(),
            title: "MDN".to_string(),
            url_template: "https://developer.mozilla.org/en-US/search?q={query}".to_string(),
        },
        QuicklinkConfig {
            id: "crates".to_string(),
            keyword: "crates".to_string(),
            title: "Crates.io".to_string(),
            url_template: "https://crates.io/search?q={query}".to_string(),
        },
        QuicklinkConfig {
            id: "youtube".to_string(),
            keyword: "yt".to_string(),
            title: "YouTube".to_string(),
            url_template: "https://www.youtube.com/results?search_query={query}".to_string(),
        },
    ]
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            theme: ThemeMode::Light,
            locale: LocaleCode::En,
            hotkey: default_hotkey(),
            home_screen_mode: HomeScreenMode::FrequentFirst,
            auto_clear_search: AutoClearSearchMode::Immediately,
            idle_memory_reclaim: IdleMemoryReclaimMode::After15m,
            max_clipboard_items: default_max_clipboard_items(),
            clipboard_retention_days: default_retention_days(),
            denylist_apps: default_denylist_apps(),
            launch_at_login: false,
            auto_check_updates: true,
            sync_enabled: false,
            sync_mode: SyncMode::Relay,
            relay_url: String::new(),
            device_id: generate_default_device_id(),
            auto_copy_remote_text: true,
            auto_replace_mode: AutoReplaceClipboardMode::TextAndImages,
            auto_replace_max_image_mb: default_auto_replace_max_image_mb(),
            auto_replace_catchup: false,
            has_sync_token: false,
            lan_port: default_lan_port(),
            lan_discovery_enabled: default_lan_discovery_enabled(),
            lan_peers: Vec::new(),
            has_lan_secret: false,
            file_transfer: FileTransferSettings::default(),
            extensions: ExtensionsSettings::default(),
        }
    }
}

impl AppSettings {
    /// Clamps numeric bounds, trims shortcut/relay/device/LAN/extension fields, and deduplicates lists.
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

        // Allow 0 for ephemeral OS-assigned port in tests; clamp privileged ports 1..1024 up to 1024.
        if self.lan_port > 0 && self.lan_port < 1024 {
            self.lan_port = 1024;
        }

        let mut deduped_peers = Vec::with_capacity(self.lan_peers.len().min(MAX_LAN_PEERS));
        for peer in self.lan_peers {
            if deduped_peers.len() >= MAX_LAN_PEERS {
                break;
            }
            let trimmed = peer.trim();
            if trimmed.is_empty() {
                continue;
            }
            if !deduped_peers
                .iter()
                .any(|existing: &String| existing.eq_ignore_ascii_case(trimmed))
            {
                deduped_peers.push(trimmed.to_string());
            }
        }
        self.lan_peers = deduped_peers;

        self.auto_replace_max_image_mb = self
            .auto_replace_max_image_mb
            .clamp(MIN_AUTO_REPLACE_MAX_IMAGE_MB, MAX_AUTO_REPLACE_MAX_IMAGE_MB);
        self.auto_copy_remote_text = self.auto_replace_mode != AutoReplaceClipboardMode::Off;

        self.file_transfer = self.file_transfer.sanitized();
        self.extensions = self.extensions.sanitized();

        self
    }

    /// Returns a copy stamped with the live `has_sync_token` flag from the OS Keychain.
    pub fn with_has_sync_token(mut self, has_token: bool) -> Self {
        self.has_sync_token = has_token;
        self
    }

    /// Returns a copy stamped with the live `has_lan_secret` flag from the OS Keychain.
    pub fn with_has_lan_secret(mut self, has_secret: bool) -> Self {
        self.has_lan_secret = has_secret;
        self
    }

    /// Returns a copy stamped with both live OS Keychain sync credential flags.
    pub fn with_secret_flags(mut self, has_sync_token: bool, has_lan_secret: bool) -> Self {
        self.has_sync_token = has_sync_token;
        self.has_lan_secret = has_lan_secret;
        self
    }

    /// Returns a copy stamped with live OS Keychain translator API key flags.
    pub fn with_translator_secret_flags(
        mut self,
        has_openai_key: bool,
        has_deepl_key: bool,
    ) -> Self {
        self.extensions.translator.has_openai_key = has_openai_key;
        self.extensions.translator.has_deepl_key = has_deepl_key;
        self
    }
}

/// Result of loading `settings.json` safely without silently overwriting corrupt files.
#[derive(Debug, Clone)]
pub struct SettingsLoadOutcome {
    pub settings: AppSettings,
    /// `true` when `settings.json` did not exist yet or was valid JSON missing a `deviceId`.
    /// Always `false` when the existing file failed to read or parse as JSON.
    pub needs_initial_save: bool,
    /// Path where a corrupt `settings.json` was preserved (`settings.json.corrupt.<ts>`).
    pub corrupt_backup_path: Option<PathBuf>,
    /// Underlying read/parse error when falling back to defaults.
    pub error: Option<String>,
}

fn backup_corrupt_settings(path: &Path) -> Result<PathBuf, String> {
    let ts_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let base_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("settings.json");

    let mut candidate = path.with_file_name(format!("{base_name}.corrupt.{ts_ms}"));
    let mut suffix = 1u32;
    while candidate.exists() && suffix < 1000 {
        candidate = path.with_file_name(format!("{base_name}.corrupt.{ts_ms}.{suffix}"));
        suffix += 1;
    }

    if fs::rename(path, &candidate).is_ok() {
        return Ok(candidate);
    }
    fs::copy(path, &candidate)
        .map_err(|err| format!("failed to back up corrupt settings file: {err}"))?;
    Ok(candidate)
}

/// Loads settings from `path`, auto-detecting the OS locale when no settings file exists yet.
///
/// If an existing `settings.json` is corrupt (invalid JSON or unreadable), preserves the original
/// bytes in `settings.json.corrupt.<ts>`, emits a warning to stderr, and returns defaults with
/// `needs_initial_save = false` so startup never silently overwrites user data.
///
/// Seamlessly migrates legacy `settings.json` files that predate `autoReplaceMode`:
/// - Legacy `"autoCopyRemoteText": true` upgrades to `AutoReplaceClipboardMode::TextAndImages`.
/// - Legacy `"autoCopyRemoteText": false` preserves `AutoReplaceClipboardMode::Off`.
/// - Brand-new or Phase 1 configs without either key default to `TextAndImages`.
pub fn load_settings_checked(path: &Path) -> SettingsLoadOutcome {
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return SettingsLoadOutcome {
                settings: AppSettings {
                    locale: detect_system_locale(),
                    ..AppSettings::default()
                }
                .sanitized(),
                needs_initial_save: true,
                corrupt_backup_path: None,
                error: None,
            };
        }
        Err(err) => {
            let msg = format!("failed to read {}: {err}", path.display());
            eprintln!("[palex] warning: {msg}; using defaults without overwriting file");
            return SettingsLoadOutcome {
                settings: AppSettings {
                    locale: detect_system_locale(),
                    ..AppSettings::default()
                }
                .sanitized(),
                needs_initial_save: false,
                corrupt_backup_path: None,
                error: Some(msg),
            };
        }
    };

    let raw_value = match serde_json::from_str::<serde_json::Value>(&raw) {
        Ok(v) => v,
        Err(err) => {
            let backup_res = backup_corrupt_settings(path);
            let backup_path = match &backup_res {
                Ok(p) => {
                    eprintln!(
                        "[palex] warning: corrupt settings file {} ({err}); backed up to {} and loaded defaults",
                        path.display(),
                        p.display()
                    );
                    Some(p.clone())
                }
                Err(backup_err) => {
                    eprintln!(
                        "[palex] warning: corrupt settings file {} ({err}); backup failed ({backup_err}); loaded defaults without overwriting",
                        path.display()
                    );
                    None
                }
            };
            return SettingsLoadOutcome {
                settings: AppSettings {
                    locale: detect_system_locale(),
                    ..AppSettings::default()
                }
                .sanitized(),
                needs_initial_save: false,
                corrupt_backup_path: backup_path,
                error: Some(format!("invalid JSON in {}: {err}", path.display())),
            };
        }
    };

    let mut parsed = match serde_json::from_value::<AppSettings>(raw_value.clone()) {
        Ok(s) => s,
        Err(err) => {
            let backup_res = backup_corrupt_settings(path);
            let backup_path = match &backup_res {
                Ok(p) => {
                    eprintln!(
                        "[palex] warning: incompatible settings schema in {} ({err}); backed up to {} and loaded defaults",
                        path.display(),
                        p.display()
                    );
                    Some(p.clone())
                }
                Err(backup_err) => {
                    eprintln!(
                        "[palex] warning: incompatible settings schema in {} ({err}); backup failed ({backup_err}); loaded defaults without overwriting",
                        path.display()
                    );
                    None
                }
            };
            return SettingsLoadOutcome {
                settings: AppSettings {
                    locale: detect_system_locale(),
                    ..AppSettings::default()
                }
                .sanitized(),
                needs_initial_save: false,
                corrupt_backup_path: backup_path,
                error: Some(format!("invalid settings schema in {}: {err}", path.display())),
            };
        }
    };

    let missing_device_id = raw_value
        .get("deviceId")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().is_empty())
        .unwrap_or(true);

    if let Some(obj) = raw_value.as_object()
        && !obj.contains_key("autoReplaceMode")
        && let Some(legacy_auto_copy) = obj.get("autoCopyRemoteText").and_then(|v| v.as_bool())
    {
        parsed.auto_replace_mode = if legacy_auto_copy {
            AutoReplaceClipboardMode::TextAndImages
        } else {
            AutoReplaceClipboardMode::Off
        };
    }

    SettingsLoadOutcome {
        settings: parsed.sanitized(),
        needs_initial_save: missing_device_id,
        corrupt_backup_path: None,
        error: None,
    }
}

/// Loads settings from `path`, delegating to [`load_settings_checked`].
pub fn load_settings(path: &Path) -> AppSettings {
    load_settings_checked(path).settings
}

/// Persists non-secret settings atomically via a temporary sibling file and rename.
///
/// `hasSyncToken`, `hasLanSecret`, `hasOpenaiKey`, `hasDeeplKey`, and any raw Keychain secrets
/// are strictly excluded.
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
        home_screen_mode: settings.home_screen_mode,
        auto_clear_search: settings.auto_clear_search,
        idle_memory_reclaim: settings.idle_memory_reclaim,
        max_clipboard_items: settings.max_clipboard_items,
        clipboard_retention_days: settings.clipboard_retention_days,
        denylist_apps: &settings.denylist_apps,
        launch_at_login: settings.launch_at_login,
        auto_check_updates: settings.auto_check_updates,
        sync_enabled: settings.sync_enabled,
        sync_mode: settings.sync_mode,
        relay_url: &settings.relay_url,
        device_id: &settings.device_id,
        auto_copy_remote_text: settings.auto_replace_mode != AutoReplaceClipboardMode::Off,
        auto_replace_mode: settings.auto_replace_mode,
        auto_replace_max_image_mb: settings.auto_replace_max_image_mb,
        auto_replace_catchup: settings.auto_replace_catchup,
        lan_port: settings.lan_port,
        lan_discovery_enabled: settings.lan_discovery_enabled,
        lan_peers: &settings.lan_peers,
        file_transfer: &settings.file_transfer,
        extensions: PersistedExtensionsSettings {
            file_search: &settings.extensions.file_search,
            smart_eval: &settings.extensions.smart_eval,
            translator: PersistedTranslatorSettings {
                enabled: settings.extensions.translator.enabled,
                trigger: &settings.extensions.translator.trigger,
                backend: settings.extensions.translator.backend,
                default_target_lang: &settings.extensions.translator.default_target_lang,
                openai_base_url: &settings.extensions.translator.openai_base_url,
                openai_model: &settings.extensions.translator.openai_model,
                deepl_pro: settings.extensions.translator.deepl_pro,
            },
            shell: &settings.extensions.shell,
            quicklinks: &settings.extensions.quicklinks,
            system_actions_enabled: settings.extensions.system_actions_enabled,
            dev_utils_enabled: settings.extensions.dev_utils_enabled,
            disabled_plugins: &settings.extensions.disabled_plugins,
            plugin_configs: &settings.extensions.plugin_configs,
        },
    };

    let payload = serde_json::to_vec_pretty(&persisted)
        .map_err(|err| format!("failed to serialize settings: {err}"))?;
    let tmp_path = path.with_extension("json.tmp");
    fs::write(&tmp_path, payload)
        .map_err(|err| format!("failed to write temporary settings file: {err}"))?;
    fs::rename(&tmp_path, path).map_err(|err| format!("failed to persist settings file: {err}"))?;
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
    fn first_run_load_settings_uses_detected_system_locale_and_extensions_defaults() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let missing = tmp.path().join("settings.json");
        let loaded = load_settings(&missing);
        assert_eq!(loaded.locale, detect_system_locale());
        assert_eq!(loaded.hotkey, DEFAULT_HOTKEY);
        assert_eq!(loaded.auto_clear_search, AutoClearSearchMode::Immediately);
        assert!(!loaded.sync_enabled);
        assert_eq!(loaded.sync_mode, SyncMode::Relay);
        assert!(loaded.relay_url.is_empty());
        assert!(loaded.auto_copy_remote_text);
        assert_eq!(
            loaded.auto_replace_mode,
            AutoReplaceClipboardMode::TextAndImages
        );
        assert_eq!(
            loaded.auto_replace_max_image_mb,
            DEFAULT_AUTO_REPLACE_MAX_IMAGE_MB
        );
        assert!(!loaded.auto_replace_catchup);
        assert!(!loaded.has_sync_token);
        assert_eq!(loaded.lan_port, DEFAULT_LAN_PORT);
        assert!(loaded.lan_discovery_enabled);
        assert!(loaded.lan_peers.is_empty());
        assert!(!loaded.has_lan_secret);
        assert!(loaded.device_id.contains('-'));
        assert!(loaded.device_id.is_ascii());

        let ext = &loaded.extensions;
        assert!(ext.file_search.enabled);
        assert_eq!(ext.file_search.trigger, "f");
        assert!(ext.file_search.ambient_enabled);
        assert!(ext.file_search.everything_instance.is_empty());
        assert_eq!(ext.file_search.max_results, 30);

        assert!(ext.smart_eval.enabled);
        assert_eq!(ext.smart_eval.default_currency, "CNY");
        assert!(ext.smart_eval.currency_auto_refresh);

        assert!(ext.translator.enabled);
        assert_eq!(ext.translator.trigger, "tr");
        assert_eq!(ext.translator.backend, TranslatorBackend::Free);
        assert_eq!(ext.translator.default_target_lang, "zh-CN");
        assert_eq!(ext.translator.openai_base_url, "https://api.openai.com/v1");
        assert_eq!(ext.translator.openai_model, "gpt-4o-mini");
        assert!(!ext.translator.deepl_pro);
        assert!(!ext.translator.has_openai_key);
        assert!(!ext.translator.has_deepl_key);

        assert!(ext.shell.enabled);
        assert_eq!(ext.shell.trigger, ">");
        assert!(ext.shell.confirm_destructive);
        assert!(ext.shell.preferred_terminal.is_empty());
        assert!(ext.shell.ssh_enabled);

        assert!(ext.quicklinks.enabled);
        assert_eq!(ext.quicklinks.items.len(), 7);
        assert_eq!(ext.quicklinks.items[0].keyword, "g");
        assert_eq!(ext.quicklinks.items[6].keyword, "yt");

        assert!(ext.system_actions_enabled);
        assert!(ext.dev_utils_enabled);
        assert!(ext.disabled_plugins.is_empty());
        assert!(ext.plugin_configs.is_empty());
    }

    #[test]
    fn phase1_phase2_and_phase3_settings_json_deserialize_cleanly_with_extensions_defaults() {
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
        assert_eq!(loaded.sync_mode, SyncMode::Relay);
        assert_eq!(loaded.relay_url, "");
        assert!(loaded.auto_copy_remote_text);
        assert_eq!(
            loaded.auto_replace_mode,
            AutoReplaceClipboardMode::TextAndImages
        );
        assert_eq!(
            loaded.auto_replace_max_image_mb,
            DEFAULT_AUTO_REPLACE_MAX_IMAGE_MB
        );
        assert!(!loaded.auto_replace_catchup);
        assert!(!loaded.has_sync_token);
        assert_eq!(loaded.lan_port, DEFAULT_LAN_PORT);
        assert!(loaded.lan_discovery_enabled);
        assert!(loaded.lan_peers.is_empty());
        assert!(!loaded.has_lan_secret);
        assert!(!loaded.device_id.is_empty());
        assert_eq!(loaded.extensions, ExtensionsSettings::default());

        let phase2_json = r#"{
            "theme": "light",
            "locale": "en",
            "hotkey": "Alt+Space",
            "maxClipboardItems": 500,
            "clipboardRetentionDays": 30,
            "denylistApps": ["1Password"],
            "launchAtLogin": false,
            "syncEnabled": true,
            "relayUrl": "https://relay.example.com",
            "deviceId": "mac-phase2id",
            "autoCopyRemoteText": true,
            "hasSyncToken": true,
            "hasLanSecret": true
        }"#;
        fs::write(&path, phase2_json).expect("write phase2 json");

        let loaded_p2 = load_settings(&path);
        assert!(loaded_p2.sync_enabled);
        assert_eq!(loaded_p2.sync_mode, SyncMode::Relay);
        assert_eq!(loaded_p2.relay_url, "https://relay.example.com");
        assert_eq!(loaded_p2.device_id, "mac-phase2id");
        assert!(loaded_p2.auto_copy_remote_text);
        assert_eq!(
            loaded_p2.auto_replace_mode,
            AutoReplaceClipboardMode::TextAndImages
        );
        assert_eq!(loaded_p2.lan_port, DEFAULT_LAN_PORT);
        assert!(loaded_p2.lan_discovery_enabled);
        assert!(loaded_p2.lan_peers.is_empty());
        assert_eq!(loaded_p2.extensions, ExtensionsSettings::default());
        // skip_deserializing guarantees client-supplied or forged flags are never trusted.
        assert!(!loaded_p2.has_sync_token);
        assert!(!loaded_p2.has_lan_secret);

        let phase3_json = r#"{
            "theme": "system",
            "locale": "en",
            "hotkey": "Alt+Space",
            "maxClipboardItems": 500,
            "clipboardRetentionDays": 30,
            "denylistApps": ["1Password"],
            "launchAtLogin": false,
            "syncEnabled": true,
            "syncMode": "lan_p2p",
            "relayUrl": "",
            "deviceId": "win-phase3id",
            "autoCopyRemoteText": false,
            "lanPort": 48787,
            "lanDiscoveryEnabled": true,
            "lanPeers": ["192.168.1.5:48787"]
        }"#;
        fs::write(&path, phase3_json).expect("write phase3 json");

        let loaded_p3 = load_settings(&path);
        assert_eq!(loaded_p3.sync_mode, SyncMode::LanP2p);
        assert_eq!(loaded_p3.device_id, "win-phase3id");
        assert!(!loaded_p3.auto_copy_remote_text);
        assert_eq!(loaded_p3.auto_replace_mode, AutoReplaceClipboardMode::Off);
        assert_eq!(loaded_p3.extensions, ExtensionsSettings::default());

        // Forged translator secret flags in settings.json must also be ignored on load.
        let forged_ext_json = r#"{
            "extensions": {
                "translator": {
                    "backend": "openai_compatible",
                    "hasOpenaiKey": true,
                    "hasDeeplKey": true
                }
            }
        }"#;
        fs::write(&path, forged_ext_json).expect("write forged ext json");
        let loaded_forged = load_settings(&path);
        assert_eq!(
            loaded_forged.extensions.translator.backend,
            TranslatorBackend::OpenAiCompatible
        );
        assert!(!loaded_forged.extensions.translator.has_openai_key);
        assert!(!loaded_forged.extensions.translator.has_deepl_key);
    }

    #[test]
    fn translator_backend_wire_format_matches_frontend_contract() {
        assert_eq!(
            serde_json::to_string(&TranslatorBackend::Free).expect("free"),
            "\"free\""
        );
        assert_eq!(
            serde_json::to_string(&TranslatorBackend::OpenAiCompatible).expect("openai"),
            "\"openai_compatible\""
        );
        assert_eq!(
            serde_json::to_string(&TranslatorBackend::DeepL).expect("deepl"),
            "\"deepl\""
        );

        assert_eq!(
            serde_json::from_str::<TranslatorBackend>("\"openai_compatible\"").expect("de openai"),
            TranslatorBackend::OpenAiCompatible
        );
        assert_eq!(
            serde_json::from_str::<TranslatorBackend>("\"deepl\"").expect("de deepl"),
            TranslatorBackend::DeepL
        );
    }

    #[test]
    fn save_settings_never_persists_secret_flags_and_persists_extensions_fields() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let path = tmp.path().join("settings.json");

        let mut plugin_configs = BTreeMap::new();
        plugin_configs.insert(
            "demo-plugin".to_string(),
            serde_json::json!({ "endpoint": "https://example.invalid", "limit": 10 }),
        );

        let settings = AppSettings {
            sync_enabled: true,
            sync_mode: SyncMode::LanP2p,
            relay_url: "https://relay.example.com".to_string(),
            device_id: "mac-1234abcd".to_string(),
            auto_copy_remote_text: true,
            has_sync_token: true,
            lan_port: 49001,
            lan_discovery_enabled: false,
            lan_peers: vec!["192.168.1.25:48787".to_string()],
            has_lan_secret: true,
            extensions: ExtensionsSettings {
                file_search: FileSearchSettings {
                    enabled: true,
                    trigger: "file".to_string(),
                    ambient_enabled: false,
                    everything_instance: "1.5a".to_string(),
                    max_results: 45,
                },
                smart_eval: SmartEvalSettings {
                    enabled: true,
                    default_currency: "USD".to_string(),
                    currency_auto_refresh: false,
                },
                translator: TranslatorSettings {
                    enabled: true,
                    trigger: "fy".to_string(),
                    backend: TranslatorBackend::DeepL,
                    default_target_lang: "en".to_string(),
                    openai_base_url: "http://127.0.0.1:11434/v1".to_string(),
                    openai_model: "qwen2.5:7b".to_string(),
                    deepl_pro: true,
                    has_openai_key: true,
                    has_deepl_key: true,
                },
                shell: ShellSettings {
                    enabled: true,
                    trigger: "$".to_string(),
                    confirm_destructive: true,
                    preferred_terminal: "Ghostty".to_string(),
                    ssh_enabled: false,
                },
                quicklinks: QuicklinksSettings {
                    enabled: true,
                    items: vec![QuicklinkConfig {
                        id: "docs".to_string(),
                        keyword: "rs".to_string(),
                        title: "docs.rs".to_string(),
                        url_template: "https://docs.rs/releases/search?query={query}".to_string(),
                    }],
                },
                system_actions_enabled: false,
                dev_utils_enabled: true,
                disabled_plugins: vec!["slow-plugin".to_string()],
                plugin_configs,
            },
            ..AppSettings::default()
        }
        .with_translator_secret_flags(true, true);

        assert!(settings.extensions.translator.has_openai_key);
        assert!(settings.extensions.translator.has_deepl_key);

        save_settings(&path, &settings).expect("save");
        let raw = fs::read_to_string(&path).expect("read raw settings.json");
        assert!(!raw.contains("hasSyncToken"));
        assert!(!raw.contains("has_sync_token"));
        assert!(!raw.contains("hasLanSecret"));
        assert!(!raw.contains("has_lan_secret"));
        assert!(!raw.contains("hasOpenaiKey"));
        assert!(!raw.contains("has_openai_key"));
        assert!(!raw.contains("hasDeeplKey"));
        assert!(!raw.contains("has_deepl_key"));
        assert!(raw.contains("\"deviceId\": \"mac-1234abcd\""));
        assert!(raw.contains("\"relayUrl\": \"https://relay.example.com\""));
        assert!(raw.contains("\"syncMode\": \"lan_p2p\""));
        assert!(raw.contains("\"lanPort\": 49001"));
        assert!(raw.contains("\"lanDiscoveryEnabled\": false"));
        assert!(raw.contains("192.168.1.25:48787"));
        assert!(raw.contains("\"everythingInstance\": \"1.5a\""));
        assert!(raw.contains("\"backend\": \"deepl\""));
        assert!(raw.contains("\"deeplPro\": true"));
        assert!(raw.contains("\"preferredTerminal\": \"Ghostty\""));
        assert!(raw.contains("\"systemActionsEnabled\": false"));
        assert!(raw.contains("\"disabledPlugins\""));
        assert!(raw.contains("\"pluginConfigs\""));

        let reloaded = load_settings(&path);
        assert!(!reloaded.has_sync_token);
        assert!(!reloaded.has_lan_secret);
        assert!(!reloaded.extensions.translator.has_openai_key);
        assert!(!reloaded.extensions.translator.has_deepl_key);
        assert_eq!(reloaded.device_id, "mac-1234abcd");
        assert!(reloaded.sync_enabled);
        assert_eq!(reloaded.sync_mode, SyncMode::LanP2p);
        assert!(reloaded.auto_copy_remote_text);
        assert_eq!(reloaded.lan_port, 49001);
        assert!(!reloaded.lan_discovery_enabled);
        assert_eq!(reloaded.lan_peers, vec!["192.168.1.25:48787".to_string()]);
        assert_eq!(reloaded.extensions.file_search.trigger, "file");
        assert_eq!(reloaded.extensions.file_search.max_results, 45);
        assert_eq!(reloaded.extensions.smart_eval.default_currency, "USD");
        assert_eq!(
            reloaded.extensions.translator.backend,
            TranslatorBackend::DeepL
        );
        assert!(reloaded.extensions.translator.deepl_pro);
        assert_eq!(reloaded.extensions.shell.preferred_terminal, "Ghostty");
        assert!(!reloaded.extensions.shell.ssh_enabled);
        assert_eq!(reloaded.extensions.quicklinks.items.len(), 1);
        assert_eq!(reloaded.extensions.quicklinks.items[0].keyword, "rs");
        assert!(!reloaded.extensions.system_actions_enabled);
        assert_eq!(reloaded.extensions.disabled_plugins, vec!["slow-plugin"]);
        assert_eq!(
            reloaded.extensions.plugin_configs["demo-plugin"]["limit"],
            serde_json::json!(10)
        );
    }

    #[test]
    fn sanitized_clamps_lan_port_and_deduplicates_and_caps_lan_peers() {
        let low_port = AppSettings {
            lan_port: 80,
            ..AppSettings::default()
        }
        .sanitized();
        assert_eq!(low_port.lan_port, 1024);

        let ephemeral = AppSettings {
            lan_port: 0,
            ..AppSettings::default()
        }
        .sanitized();
        assert_eq!(ephemeral.lan_port, 0);

        let mut peers = vec![
            "  192.168.1.10:48787  ".to_string(),
            "192.168.1.10:48787".to_string(),
            "".to_string(),
            "   ".to_string(),
            "Mac-Mini.local:48787".to_string(),
            "mac-mini.local:48787".to_string(),
        ];
        for i in 0..80 {
            peers.push(format!("10.0.0.{i}:48787"));
        }

        let cleaned = AppSettings {
            lan_peers: peers,
            ..AppSettings::default()
        }
        .sanitized();
        assert_eq!(cleaned.lan_peers.len(), MAX_LAN_PEERS);
        assert_eq!(cleaned.lan_peers[0], "192.168.1.10:48787");
        assert_eq!(cleaned.lan_peers[1], "Mac-Mini.local:48787");
    }

    #[test]
    fn sanitized_cleans_extensions_triggers_bounds_and_deduplicates_lists() {
        let mut plugin_configs = BTreeMap::new();
        plugin_configs.insert("   ".to_string(), serde_json::json!({ "drop": true }));
        plugin_configs.insert(
            "  my-plugin  ".to_string(),
            serde_json::json!({ "enabled": true }),
        );

        let dirty = AppSettings {
            extensions: ExtensionsSettings {
                file_search: FileSearchSettings {
                    enabled: true,
                    trigger: "   ".to_string(),
                    ambient_enabled: true,
                    everything_instance: "  1.5a  ".to_string(),
                    max_results: 999,
                },
                smart_eval: SmartEvalSettings {
                    enabled: true,
                    default_currency: "  jpy ".to_string(),
                    currency_auto_refresh: true,
                },
                translator: TranslatorSettings {
                    enabled: true,
                    trigger: "  fy  ".to_string(),
                    backend: TranslatorBackend::OpenAiCompatible,
                    default_target_lang: " ".to_string(),
                    openai_base_url: "  https://api.example.com/v1/// ".to_string(),
                    openai_model: "".to_string(),
                    deepl_pro: false,
                    has_openai_key: false,
                    has_deepl_key: false,
                },
                shell: ShellSettings {
                    enabled: true,
                    trigger: "".to_string(),
                    confirm_destructive: true,
                    preferred_terminal: "  iTerm2  ".to_string(),
                    ssh_enabled: true,
                },
                quicklinks: QuicklinksSettings {
                    enabled: true,
                    items: vec![
                        QuicklinkConfig {
                            id: " ".to_string(),
                            keyword: "  GH ".to_string(),
                            title: " ".to_string(),
                            url_template: "  https://github.com/search?q={query}  ".to_string(),
                        },
                        QuicklinkConfig {
                            id: "dup".to_string(),
                            keyword: "gh".to_string(),
                            title: "Duplicate".to_string(),
                            url_template: "https://duplicate.invalid/{query}".to_string(),
                        },
                        QuicklinkConfig {
                            id: "missing-url".to_string(),
                            keyword: "bad".to_string(),
                            title: "Bad".to_string(),
                            url_template: "   ".to_string(),
                        },
                    ],
                },
                system_actions_enabled: true,
                dev_utils_enabled: true,
                disabled_plugins: vec![
                    "  Plugin-A  ".to_string(),
                    "plugin-a".to_string(),
                    "".to_string(),
                    "plugin-b".to_string(),
                ],
                plugin_configs,
            },
            ..AppSettings::default()
        }
        .sanitized();

        assert_eq!(dirty.extensions.file_search.trigger, "f");
        assert_eq!(dirty.extensions.file_search.everything_instance, "1.5a");
        assert_eq!(dirty.extensions.file_search.max_results, 100);
        assert_eq!(dirty.extensions.smart_eval.default_currency, "JPY");
        assert_eq!(dirty.extensions.translator.trigger, "fy");
        assert_eq!(dirty.extensions.translator.default_target_lang, "zh-CN");
        assert_eq!(
            dirty.extensions.translator.openai_base_url,
            "https://api.example.com/v1"
        );
        assert_eq!(dirty.extensions.translator.openai_model, "gpt-4o-mini");
        assert_eq!(dirty.extensions.shell.trigger, ">");
        assert_eq!(dirty.extensions.shell.preferred_terminal, "iTerm2");
        assert_eq!(dirty.extensions.quicklinks.items.len(), 1);
        assert_eq!(dirty.extensions.quicklinks.items[0].id, "quicklink-gh");
        assert_eq!(dirty.extensions.quicklinks.items[0].keyword, "gh");
        assert_eq!(dirty.extensions.quicklinks.items[0].title, "gh");
        assert_eq!(
            dirty.extensions.quicklinks.items[0].url_template,
            "https://github.com/search?q={query}"
        );
        assert_eq!(
            dirty.extensions.disabled_plugins,
            vec!["Plugin-A".to_string(), "plugin-b".to_string()]
        );
        assert_eq!(dirty.extensions.plugin_configs.len(), 1);
        assert!(dirty.extensions.plugin_configs.contains_key("my-plugin"));

        let low_results = AppSettings {
            extensions: ExtensionsSettings {
                file_search: FileSearchSettings {
                    max_results: 1,
                    ..FileSearchSettings::default()
                },
                smart_eval: SmartEvalSettings {
                    default_currency: "12".to_string(),
                    ..SmartEvalSettings::default()
                },
                ..ExtensionsSettings::default()
            },
            ..AppSettings::default()
        }
        .sanitized();
        assert_eq!(low_results.extensions.file_search.max_results, 5);
        assert_eq!(low_results.extensions.smart_eval.default_currency, "CNY");
    }

    #[test]
    fn auto_clear_search_mode_wire_format_and_thresholds() {
        let cases = [
            (AutoClearSearchMode::Immediately, "\"immediately\""),
            (AutoClearSearchMode::After30s, "\"after_30s\""),
            (AutoClearSearchMode::After1m, "\"after_1m\""),
            (AutoClearSearchMode::After5m, "\"after_5m\""),
            (AutoClearSearchMode::Never, "\"never\""),
        ];
        for (mode, expected) in cases {
            assert_eq!(serde_json::to_string(&mode).expect("serialize"), expected);
            assert_eq!(
                serde_json::from_str::<AutoClearSearchMode>(expected).expect("deserialize"),
                mode
            );
        }

        assert!(AutoClearSearchMode::Immediately.should_clear_after(Duration::ZERO));
        assert!(!AutoClearSearchMode::After30s.should_clear_after(Duration::from_secs(29)));
        assert!(AutoClearSearchMode::After30s.should_clear_after(Duration::from_secs(30)));
        assert!(!AutoClearSearchMode::After1m.should_clear_after(Duration::from_secs(59)));
        assert!(AutoClearSearchMode::After1m.should_clear_after(Duration::from_secs(60)));
        assert!(!AutoClearSearchMode::After5m.should_clear_after(Duration::from_secs(299)));
        assert!(AutoClearSearchMode::After5m.should_clear_after(Duration::from_secs(300)));
        assert!(!AutoClearSearchMode::Never.should_clear_after(Duration::from_secs(86_400)));

        // Legacy settings.json without autoClearSearch defaults cleanly to Immediately.
        let tmp = tempfile::tempdir().expect("tempdir");
        let path = tmp.path().join("settings.json");
        fs::write(&path, r#"{"theme":"light"}"#).expect("write legacy");
        assert_eq!(
            load_settings(&path).auto_clear_search,
            AutoClearSearchMode::Immediately
        );

        let updated = AppSettings {
            auto_clear_search: AutoClearSearchMode::After1m,
            ..AppSettings::default()
        };
        save_settings(&path, &updated).expect("save auto_clear_search");
        let raw = fs::read_to_string(&path).expect("read");
        assert!(raw.contains("\"autoClearSearch\": \"after_1m\""));
        assert_eq!(
            load_settings(&path).auto_clear_search,
            AutoClearSearchMode::After1m
        );
    }

    #[test]
    fn home_screen_mode_wire_format_and_legacy_fallback() {
        let cases = [
            (HomeScreenMode::FrequentFirst, "\"frequent_first\""),
            (HomeScreenMode::AppsOnly, "\"apps_only\""),
            (HomeScreenMode::ClipboardFirst, "\"clipboard_first\""),
        ];
        for (mode, expected_json) in cases {
            let encoded = serde_json::to_string(&mode).expect("serialize mode");
            assert_eq!(encoded, expected_json);
            let decoded: HomeScreenMode = serde_json::from_str(&encoded).expect("deserialize mode");
            assert_eq!(decoded, mode);
        }

        // Legacy settings.json without homeScreenMode defaults cleanly to FrequentFirst.
        let tmp = tempfile::tempdir().expect("tempdir");
        let path = tmp.path().join("settings.json");
        fs::write(&path, r#"{"theme":"light"}"#).expect("write legacy");
        assert_eq!(
            load_settings(&path).home_screen_mode,
            HomeScreenMode::FrequentFirst
        );

        let updated = AppSettings {
            home_screen_mode: HomeScreenMode::AppsOnly,
            ..AppSettings::default()
        };
        save_settings(&path, &updated).expect("save home_screen_mode");
        let raw = fs::read_to_string(&path).expect("read");
        assert!(raw.contains("\"homeScreenMode\": \"apps_only\""));
        assert_eq!(
            load_settings(&path).home_screen_mode,
            HomeScreenMode::AppsOnly
        );
    }

    #[test]
    fn auto_replace_clipboard_mode_migration_clamping_and_persistence() {
        let defaults = AppSettings::default();
        assert_eq!(
            defaults.auto_replace_mode,
            AutoReplaceClipboardMode::TextAndImages
        );
        assert_eq!(
            defaults.auto_replace_max_image_mb,
            DEFAULT_AUTO_REPLACE_MAX_IMAGE_MB
        );
        assert!(!defaults.auto_replace_catchup);
        assert!(defaults.auto_copy_remote_text);

        let tmp = tempfile::tempdir().expect("tempdir");
        let path = tmp.path().join("settings.json");

        // Fresh/minimal JSON without either field defaults to TextAndImages.
        fs::write(&path, r#"{"theme":"dark"}"#).expect("write minimal");
        let fresh = load_settings(&path);
        assert_eq!(
            fresh.auto_replace_mode,
            AutoReplaceClipboardMode::TextAndImages
        );
        assert!(fresh.auto_copy_remote_text);

        // Legacy settings.json with autoCopyRemoteText=true upgrades to TextAndImages.
        fs::write(&path, r#"{"autoCopyRemoteText":true}"#).expect("write legacy true");
        let migrated_true = load_settings(&path);
        assert_eq!(
            migrated_true.auto_replace_mode,
            AutoReplaceClipboardMode::TextAndImages
        );
        assert!(migrated_true.auto_copy_remote_text);

        // Legacy settings.json with autoCopyRemoteText=false migrates to Off.
        fs::write(&path, r#"{"autoCopyRemoteText":false}"#).expect("write legacy false");
        let migrated_false = load_settings(&path);
        assert_eq!(migrated_false.auto_replace_mode, AutoReplaceClipboardMode::Off);
        assert!(!migrated_false.auto_copy_remote_text);

        // Bounds clamping and synced legacy flag in sanitized().
        let low = AppSettings {
            auto_replace_mode: AutoReplaceClipboardMode::Off,
            auto_copy_remote_text: true,
            auto_replace_max_image_mb: 0,
            ..AppSettings::default()
        }
        .sanitized();
        assert_eq!(low.auto_replace_max_image_mb, MIN_AUTO_REPLACE_MAX_IMAGE_MB);
        assert!(!low.auto_copy_remote_text);

        let high = AppSettings {
            auto_replace_mode: AutoReplaceClipboardMode::TextAndImages,
            auto_copy_remote_text: false,
            auto_replace_max_image_mb: 99,
            auto_replace_catchup: true,
            ..AppSettings::default()
        }
        .sanitized();
        assert_eq!(high.auto_replace_max_image_mb, MAX_AUTO_REPLACE_MAX_IMAGE_MB);
        assert!(high.auto_copy_remote_text);
        assert!(high.auto_replace_catchup);

        // Persistence round-trip writes camelCase keys and reloads identically.
        save_settings(&path, &high).expect("save auto_replace settings");
        let raw = fs::read_to_string(&path).expect("read settings.json");
        assert!(raw.contains("\"autoReplaceMode\": \"text_and_images\""));
        assert!(raw.contains("\"autoReplaceMaxImageMb\": 20"));
        assert!(raw.contains("\"autoReplaceCatchup\": true"));
        let reloaded = load_settings(&path);
        assert_eq!(
            reloaded.auto_replace_mode,
            AutoReplaceClipboardMode::TextAndImages
        );
        assert_eq!(reloaded.auto_replace_max_image_mb, 20);
        assert!(reloaded.auto_replace_catchup);
    }

    #[test]
    fn idle_memory_reclaim_mode_wire_format_thresholds_and_persistence() {
        assert_eq!(IdleMemoryReclaimMode::default(), IdleMemoryReclaimMode::After15m);
        assert_eq!(
            IdleMemoryReclaimMode::After5m.threshold(),
            Some(Duration::from_secs(300))
        );
        assert_eq!(
            IdleMemoryReclaimMode::After15m.threshold(),
            Some(Duration::from_secs(900))
        );
        assert_eq!(
            IdleMemoryReclaimMode::After30m.threshold(),
            Some(Duration::from_secs(1800))
        );
        assert_eq!(IdleMemoryReclaimMode::Never.threshold(), None);
        assert_eq!(
            IdleMemoryReclaimMode::After15m.tray_threshold(),
            Some(Duration::from_secs(60))
        );
        assert_eq!(IdleMemoryReclaimMode::Never.tray_threshold(), None);

        let tmp = tempfile::tempdir().expect("tempdir");
        let path = tmp.path().join("settings.json");

        // Legacy settings.json without idleMemoryReclaim defaults to After15m.
        fs::write(&path, r#"{"theme":"light"}"#).expect("write legacy");
        assert_eq!(
            load_settings(&path).idle_memory_reclaim,
            IdleMemoryReclaimMode::After15m
        );

        let updated = AppSettings {
            idle_memory_reclaim: IdleMemoryReclaimMode::After5m,
            ..AppSettings::default()
        };
        save_settings(&path, &updated).expect("save idle_memory_reclaim");
        let raw = fs::read_to_string(&path).expect("read");
        assert!(raw.contains("\"idleMemoryReclaim\": \"after_5m\""));
        assert_eq!(
            load_settings(&path).idle_memory_reclaim,
            IdleMemoryReclaimMode::After5m
        );
    }

    #[test]
    fn corrupt_settings_json_is_backed_up_and_not_silently_overwritten() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let path = tmp.path().join("settings.json");
        let corrupt_payload = "{ \"theme\": \"dark\", broken_json_here ";
        fs::write(&path, corrupt_payload).expect("write corrupt settings");

        let outcome = load_settings_checked(&path);
        assert!(!outcome.needs_initial_save);
        assert!(outcome.error.is_some());
        let backup_path = outcome
            .corrupt_backup_path
            .expect("corrupt settings must produce a backup path");
        assert!(backup_path.exists());
        assert!(
            backup_path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("settings.json.corrupt."))
        );
        assert_eq!(
            fs::read_to_string(&backup_path).expect("read backup"),
            corrupt_payload
        );
        assert!(
            !path.exists(),
            "original corrupt settings.json should be moved aside, not silently overwritten"
        );
        assert_eq!(outcome.settings.hotkey, DEFAULT_HOTKEY);

        // Schema-incompatible valid JSON (e.g. wrong type for maxClipboardItems) is also backed up.
        let bad_schema = r#"{ "maxClipboardItems": "not-a-number" }"#;
        fs::write(&path, bad_schema).expect("write bad schema");
        let schema_outcome = load_settings_checked(&path);
        assert!(!schema_outcome.needs_initial_save);
        assert!(schema_outcome.error.is_some());
        let schema_backup = schema_outcome
            .corrupt_backup_path
            .expect("schema-corrupt settings must produce a backup");
        assert_eq!(
            fs::read_to_string(&schema_backup).expect("read schema backup"),
            bad_schema
        );
    }
}
