//! Platform-agnostic launcher indexing, fuzzy ranking, inline calculator,
//! frecency weighting, and bounded 64px icon disk cache primitives.

pub mod app_provider;
pub mod calculator;
pub mod command_provider;
pub mod engine;
pub mod error;
pub mod frecency;
pub mod fuzzy;
pub mod icon_cache;
pub mod pinyin_index;

use serde::{Deserialize, Serialize};

pub use app_provider::{
    AppEntry, MAX_APP_SCAN_DEPTH, MAX_WINDOWS_SCAN_DEPTH, collect_os_app_usage,
    default_app_directories, discover_installed_apps, is_windows_uninstaller_name,
    launch_application, launch_external_terminal, launch_external_terminal_argv, open_path_or_url,
    parse_macos_app_bundle, parse_mdls_plist_usage, reveal_in_file_manager, scan_app_directories,
    scan_macos_app_bundles, scan_windows_app_entries,
};
pub use calculator::{CalcResult, evaluate_expression, format_number};
pub use command_provider::{
    BuiltinCommand, CMD_CHECK_UPDATES, CMD_CLEAR_CLIPBOARD, CMD_QUIT, CMD_REFRESH_APPS,
    CMD_SEND_FILES, CMD_SETTINGS, CMD_TOGGLE_THEME, builtin_commands,
};
pub use engine::{LauncherEngine, ScoredPaletteEntry, SearchFilter};
pub use error::CoreError;
pub use frecency::{
    FrecencyEntry, FrecencyStore, HomeSignalScales, MAX_FRECENCY_BOOST, OsAppUsage,
};
pub use fuzzy::{
    CompiledQuery, MAX_FUZZY_SCORE, MAX_TYPO_SCORE, fuzzy_score_text, fuzzy_score_text_tolerant,
};
pub use pinyin_index::build_pinyin_aliases;
pub use icon_cache::{
    DEFAULT_MAX_CACHE_BYTES, DEFAULT_MAX_CACHE_ENTRIES, IconCache, IconCacheConfig,
    IconCacheStats, MAX_ICON_EDGE_PX, bgra_dib_to_rgba,
};

/// Category of an entry displayed in the command palette.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResultCategory {
    App,
    Command,
    Clipboard,
    Calculator,
}

/// Minimal unscored palette entry descriptor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaletteEntry {
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub category: ResultCategory,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn palette_entry_constructs() {
        let entry = PaletteEntry {
            id: CMD_SETTINGS.to_string(),
            title: "Open Settings".to_string(),
            subtitle: "Palex preferences".to_string(),
            category: ResultCategory::Command,
        };
        assert_eq!(entry.category, ResultCategory::Command);
    }
}
