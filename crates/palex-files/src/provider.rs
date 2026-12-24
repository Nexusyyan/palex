//! Native Tier 1 `FileSearchProvider` implementing [`palex_plugin_api::SearchProvider`].

use std::path::Path;
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use palex_core::{IconCache, fuzzy_score_text};
use palex_plugin_api::{
    DetailView, ExecuteContext, HostContext, HostEffect, IconRef, PaletteAction, PaletteBadge,
    PastelTone, PluginError, ProviderCategory, ProviderHealth, ProviderManifest,
    ProviderResultItem, QueryPolicy, RiskLevel, SearchContext, SearchProvider, TriggerRule,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::backend::{FileEntry, FileSearchBackend, FileSearchTestResult};

/// Canonical provider identifier registered in `ProviderHub`.
pub const FILE_PROVIDER_ID: &str = "native.files";

/// Default prefix trigger activating file search scope.
pub const DEFAULT_FILE_TRIGGER: &str = "f";

/// Default maximum number of file results returned per query.
pub const DEFAULT_FILE_MAX_RESULTS: usize = 30;

/// Minimum ambient query length when `ambient_enabled` is true.
pub const FILE_AMBIENT_MIN_LEN: usize = 2;

/// Debounce interval (in ms) for Phase 2 asynchronous file search.
pub const FILE_DEBOUNCE_MS: u64 = 80;

/// Per-query provider timeout budget (in ms).
pub const FILE_TIMEOUT_MS: u64 = 200;

/// Action IDs attached to every file search result item.
pub const ACTION_OPEN: &str = "open";
pub const ACTION_REVEAL: &str = "reveal";
pub const ACTION_COPY_PATH: &str = "copy_path";
pub const ACTION_OPEN_TERMINAL: &str = "open_terminal";
pub const ACTION_SEND_TO_DEVICE: &str = "send_to_device";

/// Maximum normalized base score for file results (strictly below exact app `1000`
/// and calculator `10_000` so exact apps/calculator retain priority in ambient mode).
const FILE_MAX_BASE_SCORE: u32 = 750;
const FILE_MAX_FRECENCY_ADD: u32 = 150;
const FILE_PATH_ONLY_MAX_SCORE: u32 = 450;
const FILE_FALLBACK_METADATA_SCORE: u32 = 120;

fn default_true() -> bool {
    true
}

fn default_trigger() -> String {
    DEFAULT_FILE_TRIGGER.to_string()
}

fn default_max_results() -> usize {
    DEFAULT_FILE_MAX_RESULTS
}

/// Runtime settings controlling [`FileSearchProvider`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileSearchConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_trigger")]
    pub trigger: String,
    #[serde(default = "default_true")]
    pub ambient_enabled: bool,
    #[serde(default)]
    pub everything_instance: String,
    #[serde(default = "default_max_results")]
    pub max_results: usize,
}

impl Default for FileSearchConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            trigger: DEFAULT_FILE_TRIGGER.to_string(),
            ambient_enabled: true,
            everything_instance: String::new(),
            max_results: DEFAULT_FILE_MAX_RESULTS,
        }
    }
}

/// Tier 1 built-in file search provider wrapping an OS-specific [`FileSearchBackend`].
pub struct FileSearchProvider {
    manifest: ProviderManifest,
    config: RwLock<FileSearchConfig>,
    backend: Arc<dyn FileSearchBackend>,
    icon_cache: Option<Arc<IconCache>>,
}

impl FileSearchProvider {
    /// Creates a [`FileSearchProvider`] wired to the active platform's default backend:
    /// - Windows: [`crate::WindowsCompositeBackend`] (Everything 1.5/1.4 IPC + folder fallback)
    /// - macOS: [`crate::SpotlightBackend`] (`mdfind`)
    /// - Other platforms: [`crate::FallbackDirectoryBackend`]
    pub fn with_default_backend(
        config: FileSearchConfig,
        icon_cache: Option<Arc<IconCache>>,
    ) -> Self {
        #[cfg(target_os = "windows")]
        let backend: Arc<dyn FileSearchBackend> = Arc::new(
            crate::windows_everything::WindowsCompositeBackend::new(
                config.everything_instance.as_str(),
            ),
        );

        #[cfg(target_os = "macos")]
        let backend: Arc<dyn FileSearchBackend> =
            Arc::new(crate::macos_spotlight::SpotlightBackend::new());

        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        let backend: Arc<dyn FileSearchBackend> =
            Arc::new(crate::fallback_scan::FallbackDirectoryBackend::new());

        Self::with_backend(config, backend, icon_cache)
    }

    /// Creates a [`FileSearchProvider`] with an explicitly injected [`FileSearchBackend`].
    pub fn with_backend(
        config: FileSearchConfig,
        backend: Arc<dyn FileSearchBackend>,
        icon_cache: Option<Arc<IconCache>>,
    ) -> Self {
        backend.set_instance_name(&config.everything_instance);
        let manifest = build_manifest(&config);
        Self {
            manifest,
            config: RwLock::new(config),
            backend,
            icon_cache,
        }
    }

    /// Returns a snapshot of the live [`FileSearchConfig`].
    pub fn config(&self) -> FileSearchConfig {
        self.config
            .read()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    /// Hot-updates the provider configuration and propagates `everything_instance`
    /// to the active backend immediately.
    pub fn update_config(&self, config: FileSearchConfig) {
        self.backend.set_instance_name(&config.everything_instance);
        if let Ok(mut guard) = self.config.write() {
            *guard = config;
        }
    }

    /// Builds a fresh [`ProviderManifest`] reflecting any hot-updated configuration.
    pub fn current_manifest(&self) -> ProviderManifest {
        let cfg = self.config();
        build_manifest(&cfg)
    }

    /// Returns the underlying [`FileSearchBackend`] handle.
    pub fn backend(&self) -> &Arc<dyn FileSearchBackend> {
        &self.backend
    }

    /// Runs an active diagnostic connection test against the configured backend.
    pub async fn test_backend(&self) -> FileSearchTestResult {
        self.backend.test_connection().await
    }

    fn resolve_icon(&self, entry: &FileEntry, ext: Option<&str>, tone: PastelTone) -> IconRef {
        if entry.is_dir {
            return IconRef::Builtin {
                name: "folder".to_string(),
                tone: Some(PastelTone::Sand),
            };
        }

        if let Some(ext_str) = ext {
            if let Some(cached_path) = self
                .icon_cache
                .as_ref()
                .and_then(|cache| cache.cache_file_extension_icon(ext_str).ok().flatten())
            {
                return IconRef::CachedPath {
                    path: cached_path.to_string_lossy().into_owned(),
                };
            }
            return IconRef::ExtBadge {
                ext: ext_str.to_string(),
                tone: Some(tone),
            };
        }

        IconRef::Builtin {
            name: "file".to_string(),
            tone: Some(PastelTone::Gray),
        }
    }

    fn to_result_item(
        &self,
        entry: FileEntry,
        query: &str,
        host: &dyn HostContext,
    ) -> ProviderResultItem {
        let path_str = entry.path.to_string_lossy().into_owned();
        let item_id = format!("file:{path_str}");
        let ext = entry.extension();
        let badge_tone = badge_tone_for_entry(entry.is_dir, ext.as_deref());
        let badge = Some(build_badge(entry.is_dir, ext.as_deref(), badge_tone));

        let (base_score, match_indices) = score_file_entry(query, &entry, &path_str);
        let frecency = host.frecency_boost(&item_id).min(FILE_MAX_FRECENCY_ADD);
        let score = base_score.saturating_add(frecency);

        let subtitle = entry
            .path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .map(|parent| parent.to_string_lossy().into_owned())
            .unwrap_or_else(|| path_str.clone());

        let icon = Some(self.resolve_icon(&entry, ext.as_deref(), badge_tone));

        ProviderResultItem {
            id: item_id,
            provider_id: FILE_PROVIDER_ID.to_string(),
            title: entry.name,
            subtitle,
            category: ProviderCategory::File,
            badge,
            score,
            match_indices,
            icon,
            actions: default_file_actions(entry.is_dir),
            preview: Some(DetailView::FileMeta {
                path: path_str.clone(),
                is_dir: entry.is_dir,
                size_bytes: entry.size_bytes,
                modified_ms: entry.modified_ms,
                extension: ext,
            }),
            payload: Some(json!({
                "path": path_str,
                "isDir": entry.is_dir,
            })),
            highlight_card: false,
            risk: RiskLevel::Normal,
        }
    }
}

#[async_trait]
impl SearchProvider for FileSearchProvider {
    fn manifest(&self) -> &ProviderManifest {
        &self.manifest
    }

    async fn search(
        &self,
        ctx: &SearchContext,
        host: &dyn HostContext,
    ) -> Result<Vec<ProviderResultItem>, PluginError> {
        if ctx.cancel.is_cancelled() {
            return Err(PluginError::Cancelled);
        }

        let cfg = self.config();
        if !cfg.enabled {
            return Ok(Vec::new());
        }

        let is_scoped = ctx.active_scope.is_some();
        let query = if is_scoped {
            ctx.scoped_query.trim()
        } else {
            ctx.raw_query.trim()
        };

        if query.is_empty() {
            return Ok(Vec::new());
        }
        if !is_scoped && (!cfg.ambient_enabled || query.chars().count() < FILE_AMBIENT_MIN_LEN) {
            return Ok(Vec::new());
        }

        let config_cap = cfg.max_results.clamp(1, 200);
        let effective_limit = ctx.limit.min(config_cap);
        if effective_limit == 0 {
            return Ok(Vec::new());
        }

        let entries = self
            .backend
            .search(query, effective_limit, ctx.cancel.clone())
            .await?;

        if ctx.cancel.is_cancelled() {
            return Err(PluginError::Cancelled);
        }

        let mut items: Vec<ProviderResultItem> = entries
            .into_iter()
            .take(effective_limit)
            .map(|entry| self.to_result_item(entry, query, host))
            .collect();

        items.sort_by(|a, b| {
            b.score
                .cmp(&a.score)
                .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
                .then_with(|| a.id.cmp(&b.id))
        });
        items.truncate(effective_limit);
        Ok(items)
    }

    async fn execute(
        &self,
        ctx: &ExecuteContext,
        host: &dyn HostContext,
    ) -> Result<HostEffect, PluginError> {
        let path_str = ctx
            .payload
            .get("path")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .ok_or_else(|| {
                PluginError::InvalidInput("missing file path in execute payload".to_string())
            })?;

        let path = Path::new(path_str);
        let is_dir = ctx
            .payload
            .get("isDir")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or_else(|| path.is_dir());

        let display_name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| path_str.to_string());

        host.record_frecency(&format!("file:{path_str}"));

        match ctx.action_id.as_str() {
            "" | ACTION_OPEN => Ok(HostEffect::OpenUrlOrPath {
                target: path_str.to_string(),
                message: format!("Opened {display_name}"),
            }),
            ACTION_REVEAL => Ok(HostEffect::RevealPath {
                path: path_str.to_string(),
                message: format!("Revealed {display_name}"),
            }),
            ACTION_COPY_PATH => Ok(HostEffect::CopyText {
                text: path_str.to_string(),
                record_history: true,
                message: format!("Copied path for {display_name}"),
            }),
            ACTION_OPEN_TERMINAL => {
                let cwd = if is_dir {
                    path_str.to_string()
                } else {
                    path.parent()
                        .filter(|p| !p.as_os_str().is_empty())
                        .map(|p| p.to_string_lossy().into_owned())
                        .unwrap_or_else(|| path_str.to_string())
                };
                Ok(HostEffect::LaunchExternalTerminal {
                    command: None,
                    argv: None,
                    cwd: Some(cwd),
                    message: format!("Opened terminal at {display_name}"),
                })
            }
            other => Err(PluginError::InvalidInput(format!(
                "unsupported file action: {other}"
            ))),
        }
    }

    async fn health(&self, _host: &dyn HostContext) -> ProviderHealth {
        if !self.config().enabled {
            return ProviderHealth::Disabled;
        }
        self.backend.health().await
    }
}

fn build_manifest(config: &FileSearchConfig) -> ProviderManifest {
    let mut prefixes = Vec::new();
    let trigger = config.trigger.trim();
    if trigger.is_empty() {
        prefixes.push(DEFAULT_FILE_TRIGGER.to_string());
    } else {
        prefixes.push(trigger.to_string());
    }
    if !prefixes.iter().any(|p| p.eq_ignore_ascii_case("file")) {
        prefixes.push("file".to_string());
    }

    let mut triggers = vec![TriggerRule::Prefix(prefixes)];
    if config.ambient_enabled {
        triggers.push(TriggerRule::Ambient {
            min_len: FILE_AMBIENT_MIN_LEN,
        });
    }

    ProviderManifest {
        id: FILE_PROVIDER_ID.to_string(),
        name: "File Search".to_string(),
        description: "Search local files and folders using Everything IPC or Spotlight".to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        triggers,
        policy: QueryPolicy::Debounced {
            ms: FILE_DEBOUNCE_MS,
        },
        timeout_ms: FILE_TIMEOUT_MS,
        permissions: vec!["fs.read".to_string(), "shell.open".to_string()],
        settings_schema: Vec::new(),
    }
}

fn default_file_actions(is_dir: bool) -> Vec<PaletteAction> {
    #[cfg(target_os = "macos")]
    const REVEAL_LABEL: &str = "Reveal in Finder";
    #[cfg(target_os = "windows")]
    const REVEAL_LABEL: &str = "Reveal in Explorer";
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    const REVEAL_LABEL: &str = "Reveal in File Manager";

    #[cfg(target_os = "macos")]
    const COPY_SHORTCUT: &str = "Cmd+C";
    #[cfg(not(target_os = "macos"))]
    const COPY_SHORTCUT: &str = "Ctrl+C";

    #[cfg(target_os = "macos")]
    const SEND_SHORTCUT: &str = "Cmd+Shift+S";
    #[cfg(not(target_os = "macos"))]
    const SEND_SHORTCUT: &str = "Ctrl+Shift+S";

    let mut actions = vec![
        PaletteAction {
            id: ACTION_OPEN.to_string(),
            label: "Open".to_string(),
            shortcut_hint: Some("Enter".to_string()),
            is_default: true,
            risk: RiskLevel::Normal,
        },
        PaletteAction {
            id: ACTION_REVEAL.to_string(),
            label: REVEAL_LABEL.to_string(),
            shortcut_hint: Some("Shift+Enter".to_string()),
            is_default: false,
            risk: RiskLevel::Normal,
        },
        PaletteAction {
            id: ACTION_COPY_PATH.to_string(),
            label: "Copy Path".to_string(),
            shortcut_hint: Some(COPY_SHORTCUT.to_string()),
            is_default: false,
            risk: RiskLevel::Normal,
        },
        PaletteAction {
            id: ACTION_OPEN_TERMINAL.to_string(),
            label: "Open in Terminal".to_string(),
            shortcut_hint: Some("Alt+Enter".to_string()),
            is_default: false,
            risk: RiskLevel::Normal,
        },
    ];
    if !is_dir {
        actions.push(PaletteAction {
            id: ACTION_SEND_TO_DEVICE.to_string(),
            label: "Send to Device".to_string(),
            shortcut_hint: Some(SEND_SHORTCUT.to_string()),
            is_default: false,
            risk: RiskLevel::Normal,
        });
    }
    actions
}

fn score_file_entry(query: &str, entry: &FileEntry, path_str: &str) -> (u32, Vec<usize>) {
    if let Some((raw, indices)) = fuzzy_score_text(query, &entry.name) {
        let scaled = ((raw * 72) / 100).clamp(1, 720);
        let stem_bonus = if entry
            .path
            .file_stem()
            .and_then(|s| s.to_str())
            .is_some_and(|stem| stem.eq_ignore_ascii_case(query))
        {
            30
        } else {
            0
        };
        return (
            scaled.saturating_add(stem_bonus).min(FILE_MAX_BASE_SCORE),
            indices,
        );
    }

    if let Some((path_raw, _)) = fuzzy_score_text(query, path_str) {
        let scaled = ((path_raw * 45) / 100).clamp(1, FILE_PATH_ONLY_MAX_SCORE);
        return (scaled, Vec::new());
    }

    (FILE_FALLBACK_METADATA_SCORE, Vec::new())
}

fn badge_tone_for_entry(is_dir: bool, ext: Option<&str>) -> PastelTone {
    if is_dir {
        return PastelTone::Sand;
    }
    match ext {
        Some(
            "rs" | "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "py" | "go" | "c" | "cpp" | "cc"
            | "h" | "hpp" | "java" | "swift" | "kt" | "rb" | "sh" | "ps1" | "zig" | "css" | "html",
        ) => PastelTone::Peach,
        Some("md" | "txt" | "pdf" | "doc" | "docx" | "rtf" | "tex" | "org" | "pages") => {
            PastelTone::Sky
        }
        Some(
            "json" | "toml" | "yaml" | "yml" | "xml" | "csv" | "tsv" | "sql" | "db" | "sqlite"
            | "ini" | "env" | "xlsx" | "xls",
        ) => PastelTone::Sage,
        Some(
            "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "ico" | "icns" | "heic" | "bmp"
            | "tiff" | "psd",
        ) => PastelTone::Lilac,
        Some("mp3" | "wav" | "flac" | "m4a" | "ogg" | "mp4" | "mov" | "mkv" | "webm" | "avi") => {
            PastelTone::Rose
        }
        Some("zip" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "7z" | "rar" | "dmg" | "iso") => {
            PastelTone::Butter
        }
        Some("app" | "exe" | "msi" | "pkg" | "deb" | "lnk" | "bat" | "cmd") => PastelTone::Teal,
        _ => PastelTone::Gray,
    }
}

fn build_badge(is_dir: bool, ext: Option<&str>, tone: PastelTone) -> PaletteBadge {
    if is_dir {
        return PaletteBadge {
            label: "Folder".to_string(),
            tone,
        };
    }
    let label = match ext {
        Some(ext_str) => {
            let upper = ext_str.to_ascii_uppercase();
            if upper.chars().count() > 6 {
                upper.chars().take(6).collect()
            } else {
                upper
            }
        }
        None => "File".to_string(),
    };
    PaletteBadge { label, tone }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::Mutex;

    use palex_core::{IconCacheConfig, MAX_FUZZY_SCORE};
    use palex_plugin_api::{KvCache, SearchPatchEvent};
    use tokio_util::sync::CancellationToken;

    struct MockHost {
        kv: Arc<KvCache>,
        http: reqwest::Client,
        frecency_hits: Mutex<Vec<String>>,
        frecency_scores: Mutex<std::collections::HashMap<String, u32>>,
    }

    impl MockHost {
        fn new() -> Self {
            Self {
                kv: Arc::new(KvCache::open_in_memory().expect("in-memory kv")),
                http: reqwest::Client::new(),
                frecency_hits: Mutex::new(Vec::new()),
                frecency_scores: Mutex::new(std::collections::HashMap::new()),
            }
        }

        fn set_frecency(&self, item_id: &str, boost: u32) {
            self.frecency_scores
                .lock()
                .expect("lock scores")
                .insert(item_id.to_string(), boost);
        }

        fn recorded_frecency(&self) -> Vec<String> {
            self.frecency_hits.lock().expect("lock hits").clone()
        }
    }

    #[async_trait]
    impl HostContext for MockHost {
        fn kv_cache(&self) -> Arc<KvCache> {
            Arc::clone(&self.kv)
        }

        fn get_secret(&self, _provider_id: &str, _key: &str) -> Result<Option<String>, PluginError> {
            Ok(None)
        }

        fn has_secret(&self, _provider_id: &str, _key: &str) -> bool {
            false
        }

        fn http_client(&self) -> &reqwest::Client {
            &self.http
        }

        fn latest_clipboard_text(&self) -> Option<String> {
            None
        }

        fn copy_text(&self, _text: &str, _record_history: bool) -> Result<(), PluginError> {
            Ok(())
        }

        fn record_frecency(&self, item_id: &str) {
            self.frecency_hits
                .lock()
                .expect("lock hits")
                .push(item_id.to_string());
        }

        fn frecency_boost(&self, item_id: &str) -> u32 {
            self.frecency_scores
                .lock()
                .expect("lock scores")
                .get(item_id)
                .copied()
                .unwrap_or(0)
        }

        fn emit_search_patch(&self, _patch: SearchPatchEvent) {}
    }

    struct MockFileBackend {
        entries: Vec<FileEntry>,
        health: ProviderHealth,
        instance_updates: Mutex<Vec<String>>,
        last_limit: Mutex<Option<usize>>,
    }

    impl MockFileBackend {
        fn new(entries: Vec<FileEntry>) -> Self {
            Self {
                entries,
                health: ProviderHealth::Ready {
                    detail: Some("Mock backend".to_string()),
                },
                instance_updates: Mutex::new(Vec::new()),
                last_limit: Mutex::new(None),
            }
        }

        fn recorded_instances(&self) -> Vec<String> {
            self.instance_updates.lock().expect("lock").clone()
        }

        fn last_requested_limit(&self) -> Option<usize> {
            *self.last_limit.lock().expect("lock")
        }
    }

    #[async_trait]
    impl FileSearchBackend for MockFileBackend {
        fn name(&self) -> &str {
            "MockFileBackend"
        }

        async fn search(
            &self,
            _query: &str,
            limit: usize,
            cancel: CancellationToken,
        ) -> Result<Vec<FileEntry>, PluginError> {
            if cancel.is_cancelled() {
                return Err(PluginError::Cancelled);
            }
            *self.last_limit.lock().expect("lock") = Some(limit);
            Ok(self.entries.iter().take(limit).cloned().collect())
        }

        async fn health(&self) -> ProviderHealth {
            self.health.clone()
        }

        async fn test_connection(&self) -> FileSearchTestResult {
            FileSearchTestResult {
                ok: true,
                backend_name: self.name().to_string(),
                version: Some("1.0.0".to_string()),
                message: "Mock OK".to_string(),
                latency_ms: Some(1),
            }
        }

        fn set_instance_name(&self, instance_name: &str) {
            self.instance_updates
                .lock()
                .expect("lock")
                .push(instance_name.to_string());
        }
    }

    fn sample_entries() -> Vec<FileEntry> {
        vec![
            FileEntry {
                name: "my_quarterly_report_draft.txt".to_string(),
                path: PathBuf::from("/workspace/docs/my_quarterly_report_draft.txt"),
                is_dir: false,
                size_bytes: Some(4096),
                modified_ms: Some(1_760_000_000_000),
            },
            FileEntry {
                name: "report.pdf".to_string(),
                path: PathBuf::from("/workspace/docs/report.pdf"),
                is_dir: false,
                size_bytes: Some(2048),
                modified_ms: Some(1_760_000_001_000),
            },
            FileEntry {
                name: "reports".to_string(),
                path: PathBuf::from("/workspace/reports"),
                is_dir: true,
                size_bytes: None,
                modified_ms: Some(1_760_000_002_000),
            },
            FileEntry {
                name: "notes.rs".to_string(),
                path: PathBuf::from("/workspace/report_dir/notes.rs"),
                is_dir: false,
                size_bytes: Some(512),
                modified_ms: Some(1_760_000_003_000),
            },
        ]
    }

    #[tokio::test]
    async fn scores_highlights_normalizes_and_populates_actions_and_meta() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let icon_cache = Arc::new(
            IconCache::new(IconCacheConfig::new(tmp.path().join("icons"))).expect("icon cache"),
        );
        let backend = Arc::new(MockFileBackend::new(sample_entries()));
        let provider =
            FileSearchProvider::with_backend(FileSearchConfig::default(), backend, Some(icon_cache));
        let host = MockHost::new();

        let manifest = provider.manifest();
        assert_eq!(manifest.id, FILE_PROVIDER_ID);
        assert_eq!(manifest.policy, QueryPolicy::Debounced { ms: 80 });
        assert_eq!(manifest.timeout_ms, 200);
        assert_eq!(
            manifest.triggers,
            vec![
                TriggerRule::Prefix(vec!["f".to_string(), "file".to_string()]),
                TriggerRule::Ambient { min_len: 2 },
            ]
        );

        let ctx = SearchContext {
            query_id: 1,
            raw_query: "f report".to_string(),
            scoped_query: "report".to_string(),
            active_scope: Some("f".to_string()),
            limit: 10,
            cancel: CancellationToken::new(),
        };

        let items = provider.search(&ctx, &host).await.expect("search succeeds");
        assert_eq!(items.len(), 4);

        // Exact stem "report.pdf" must rank #1 with accurate indices [0..6] and score < exact app (1000).
        let top = &items[0];
        assert_eq!(top.title, "report.pdf");
        assert_eq!(top.subtitle, "/workspace/docs");
        assert_eq!(top.category, ProviderCategory::File);
        assert_eq!(top.match_indices, vec![0, 1, 2, 3, 4, 5]);
        assert!(top.score > 0 && top.score < MAX_FUZZY_SCORE);
        assert_eq!(
            top.badge,
            Some(PaletteBadge {
                label: "PDF".to_string(),
                tone: PastelTone::Sky,
            })
        );
        assert_eq!(
            top.preview,
            Some(DetailView::FileMeta {
                path: "/workspace/docs/report.pdf".to_string(),
                is_dir: false,
                size_bytes: Some(2048),
                modified_ms: Some(1_760_000_001_000),
                extension: Some("pdf".to_string()),
            })
        );
        assert_eq!(
            top.payload,
            Some(json!({
                "path": "/workspace/docs/report.pdf",
                "isDir": false,
            }))
        );

        let action_ids: Vec<&str> = top.actions.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(
            action_ids,
            vec![
                ACTION_OPEN,
                ACTION_REVEAL,
                ACTION_COPY_PATH,
                ACTION_OPEN_TERMINAL,
                ACTION_SEND_TO_DEVICE,
            ]
        );
        assert!(top.actions[0].is_default);
        assert_eq!(top.actions[0].shortcut_hint.as_deref(), Some("Enter"));
        assert_eq!(top.actions[1].shortcut_hint.as_deref(), Some("Shift+Enter"));
        assert_eq!(top.actions[3].shortcut_hint.as_deref(), Some("Alt+Enter"));

        // Folder item uses Builtin folder icon and Sand Folder badge.
        let folder = items.iter().find(|i| i.title == "reports").expect("folder");
        assert_eq!(
            folder.icon,
            Some(IconRef::Builtin {
                name: "folder".to_string(),
                tone: Some(PastelTone::Sand),
            })
        );
        assert_eq!(
            folder.badge,
            Some(PaletteBadge {
                label: "Folder".to_string(),
                tone: PastelTone::Sand,
            })
        );

        // Path-only match ("notes.rs" under "/workspace/report_dir") has no mismatched title indices.
        let path_match = items.iter().find(|i| i.title == "notes.rs").expect("notes");
        assert!(path_match.match_indices.is_empty());
        assert!(top.score > path_match.score);

        // Frecency boost promotes previously opened item while keeping total < MAX_FUZZY_SCORE.
        host.set_frecency("file:/workspace/docs/my_quarterly_report_draft.txt", 500);
        let boosted = provider.search(&ctx, &host).await.expect("boosted search");
        for item in &boosted {
            assert!(
                item.score < MAX_FUZZY_SCORE,
                "file score {} should remain below exact app score {}",
                item.score,
                MAX_FUZZY_SCORE
            );
        }
    }

    #[tokio::test]
    async fn executes_all_four_file_actions_and_records_frecency() {
        let backend = Arc::new(MockFileBackend::new(sample_entries()));
        let provider = FileSearchProvider::with_backend(FileSearchConfig::default(), backend, None);
        let host = MockHost::new();

        let file_payload = json!({
            "path": "/workspace/docs/report.pdf",
            "isDir": false,
        });
        let dir_payload = json!({
            "path": "/workspace/reports",
            "isDir": true,
        });

        let open_eff = provider
            .execute(
                &ExecuteContext {
                    action_id: ACTION_OPEN.to_string(),
                    payload: file_payload.clone(),
                    confirmed: false,
                },
                &host,
            )
            .await
            .expect("open effect");
        assert!(matches!(
            open_eff,
            HostEffect::OpenUrlOrPath { ref target, .. } if target == "/workspace/docs/report.pdf"
        ));

        let reveal_eff = provider
            .execute(
                &ExecuteContext {
                    action_id: ACTION_REVEAL.to_string(),
                    payload: file_payload.clone(),
                    confirmed: false,
                },
                &host,
            )
            .await
            .expect("reveal effect");
        assert!(matches!(
            reveal_eff,
            HostEffect::RevealPath { ref path, .. } if path == "/workspace/docs/report.pdf"
        ));

        let copy_eff = provider
            .execute(
                &ExecuteContext {
                    action_id: ACTION_COPY_PATH.to_string(),
                    payload: file_payload.clone(),
                    confirmed: false,
                },
                &host,
            )
            .await
            .expect("copy effect");
        assert!(matches!(
            copy_eff,
            HostEffect::CopyText {
                ref text,
                record_history: true,
                ..
            } if text == "/workspace/docs/report.pdf"
        ));

        // open_terminal on a file opens its parent directory.
        let term_file = provider
            .execute(
                &ExecuteContext {
                    action_id: ACTION_OPEN_TERMINAL.to_string(),
                    payload: file_payload,
                    confirmed: false,
                },
                &host,
            )
            .await
            .expect("terminal on file");
        assert!(matches!(
            term_file,
            HostEffect::LaunchExternalTerminal {
                command: None,
                cwd: Some(ref cwd),
                ..
            } if cwd == "/workspace/docs"
        ));

        // open_terminal on a directory opens the directory itself.
        let term_dir = provider
            .execute(
                &ExecuteContext {
                    action_id: ACTION_OPEN_TERMINAL.to_string(),
                    payload: dir_payload,
                    confirmed: false,
                },
                &host,
            )
            .await
            .expect("terminal on dir");
        assert!(matches!(
            term_dir,
            HostEffect::LaunchExternalTerminal {
                command: None,
                cwd: Some(ref cwd),
                ..
            } if cwd == "/workspace/reports"
        ));

        // Invalid action and missing payload fail cleanly.
        let bad_action = provider
            .execute(
                &ExecuteContext {
                    action_id: "delete_disk".to_string(),
                    payload: json!({ "path": "/tmp/a" }),
                    confirmed: false,
                },
                &host,
            )
            .await;
        assert!(matches!(bad_action, Err(PluginError::InvalidInput(_))));

        let missing_path = provider
            .execute(
                &ExecuteContext {
                    action_id: ACTION_OPEN.to_string(),
                    payload: json!({}),
                    confirmed: false,
                },
                &host,
            )
            .await;
        assert!(matches!(missing_path, Err(PluginError::InvalidInput(_))));

        assert_eq!(host.recorded_frecency().len(), 6);
    }

    #[tokio::test]
    async fn respects_limit_cancellation_and_hot_config_updates() {
        let backend = Arc::new(MockFileBackend::new(sample_entries()));
        let provider = FileSearchProvider::with_backend(
            FileSearchConfig::default(),
            Arc::clone(&backend) as Arc<dyn FileSearchBackend>,
            None,
        );
        let host = MockHost::new();

        // Limit enforcement via ctx.limit and config.max_results.
        let scoped_ctx = SearchContext {
            query_id: 2,
            raw_query: "f report".to_string(),
            scoped_query: "report".to_string(),
            active_scope: Some("f".to_string()),
            limit: 2,
            cancel: CancellationToken::new(),
        };
        let limited = provider
            .search(&scoped_ctx, &host)
            .await
            .expect("limited search");
        assert_eq!(limited.len(), 2);
        assert_eq!(backend.last_requested_limit(), Some(2));

        // Cancellation propagates cleanly.
        let cancel_tok = CancellationToken::new();
        cancel_tok.cancel();
        let mut cancel_ctx = scoped_ctx.clone();
        cancel_ctx.cancel = cancel_tok;
        let cancelled = provider.search(&cancel_ctx, &host).await;
        assert!(matches!(cancelled, Err(PluginError::Cancelled)));

        // Ambient query works when ambient_enabled == true and len >= 2.
        let ambient_ctx = SearchContext {
            query_id: 3,
            raw_query: "report".to_string(),
            scoped_query: "report".to_string(),
            active_scope: None,
            limit: 10,
            cancel: CancellationToken::new(),
        };
        assert!(!provider.search(&ambient_ctx, &host).await.unwrap().is_empty());

        // Single-char ambient query is ignored.
        let short_ambient = SearchContext {
            raw_query: "r".to_string(),
            scoped_query: "r".to_string(),
            ..ambient_ctx.clone()
        };
        assert!(provider.search(&short_ambient, &host).await.unwrap().is_empty());

        // Hot-update config: disable ambient, change trigger, lower max_results, set instance.
        provider.update_config(FileSearchConfig {
            enabled: true,
            trigger: "find".to_string(),
            ambient_enabled: false,
            everything_instance: "1.5a".to_string(),
            max_results: 1,
        });
        assert_eq!(backend.recorded_instances(), vec!["", "1.5a"]);
        assert!(provider.search(&ambient_ctx, &host).await.unwrap().is_empty());

        let capped_scoped = provider
            .search(&scoped_ctx, &host)
            .await
            .expect("scoped still works");
        assert_eq!(capped_scoped.len(), 1);
        assert_eq!(backend.last_requested_limit(), Some(1));

        let updated_manifest = provider.current_manifest();
        assert_eq!(
            updated_manifest.triggers,
            vec![TriggerRule::Prefix(vec![
                "find".to_string(),
                "file".to_string()
            ])]
        );

        // Hot-update config: disable provider altogether.
        provider.update_config(FileSearchConfig {
            enabled: false,
            ..provider.config()
        });
        assert!(provider.search(&scoped_ctx, &host).await.unwrap().is_empty());
        assert_eq!(provider.health(&host).await, ProviderHealth::Disabled);

        // test_backend delegates directly to backend.
        let test_res = provider.test_backend().await;
        assert!(test_res.ok);
        assert_eq!(test_res.backend_name, "MockFileBackend");
    }

    #[tokio::test]
    async fn default_backend_constructor_reports_valid_manifest_and_health() {
        let provider = FileSearchProvider::with_default_backend(FileSearchConfig::default(), None);
        let host = MockHost::new();
        assert_eq!(provider.manifest().id, FILE_PROVIDER_ID);
        assert!(!provider.backend().name().is_empty());
        let health = provider.health(&host).await;
        assert_ne!(health, ProviderHealth::Disabled);
    }
}
