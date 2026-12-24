//! Central provider hub bridging `DesktopState` services (`KvCache`, `TokenStore`,
//! `ClipboardService`, `LauncherEngine` frecency, `reqwest::Client`, `DesktopEventSink`)
//! to all Tier 1 built-in providers and Tier 2 external process plugins.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use palex_clipboard::{ClipListOrder, ClipListQuery, ClipboardService};
use palex_core::{
    IconCache, IconCacheConfig, LauncherEngine, fuzzy_score_text, launch_external_terminal,
    launch_external_terminal_argv, open_path_or_url, reveal_in_file_manager,
};
use palex_files::{
    ACTION_COPY_PATH, FILE_AMBIENT_MIN_LEN, FILE_PROVIDER_ID, FileSearchBackend, FileSearchConfig,
    FileSearchProvider, FileSearchTestResult,
};
use palex_plugin_api::{
    DetailView, ExecuteContext, HostContext, HostEffect, IconRef, KvCache, PaletteAction,
    PaletteBadge, PastelTone, PluginError, ProviderCategory, ProviderHealth, ProviderResultItem,
    QueryPolicy, RiskLevel, ScopeBadgeDto, SearchContext, SearchPatchEvent, SearchProvider,
    SettingFieldSchema, TaskStreamEvent, TriggerRule,
};
use palex_plugins::{ExternalPluginSummary, PluginManager, format_trigger_labels};
use palex_protocol::ClipKind;
use palex_tools::{
    CurrencyRefreshResult, DEV_UTILS_PROVIDER_ID, DevUtilsProvider, QUICK_SHELL_PROVIDER_ID,
    QUICKLINKS_PROVIDER_ID, QuickShellConfig, QuickShellProvider, QuicklinkSpec, QuicklinksConfig,
    QuicklinksProvider, SMART_EVAL_PROVIDER_ID, SSH_HOSTS_PROVIDER_ID, SYSTEM_ACTIONS_PROVIDER_ID,
    SmartEvalConfig, SmartEvalProvider, SshHostsProvider, StreamTaskConfig, StreamTaskManager,
    SystemActionsProvider, TRANSLATOR_PROVIDER_ID, TranslatorBackendKind, TranslatorConfig,
    TranslatorProvider,
};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::settings::{ExtensionsSettings, QuicklinkConfig, TranslatorBackend};
use crate::state::{ExecuteMode, ExecuteOutcome, ExecutePaletteItemResponse, PaletteTab};
use crate::sync_manager::DesktopEventSink;
use crate::token_store::TokenStore;

/// HTTP client timeout budget shared across providers.
const PROVIDER_HTTP_TIMEOUT: Duration = Duration::from_secs(8);

/// HTTP client TCP/TLS connect timeout shared across providers.
const PROVIDER_HTTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// Minimum timeout budget for explicit scoped macOS Spotlight (`mdfind`) searches.
const SPOTLIGHT_SCOPED_TIMEOUT_MS: u64 = 1_500;

/// Extension tier matching `ExtensionTier` in `src/types/ipc.ts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExtensionTier {
    Builtin,
    External,
}

/// Extension health state matching `ExtensionHealthState` in `src/types/ipc.ts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExtensionHealthState {
    Ready,
    Degraded,
    Unavailable,
    Disabled,
}

/// CamelCase extension summary DTO matching `ExtensionSummaryDto` in `src/types/ipc.ts`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionSummaryDto {
    pub id: String,
    pub name: String,
    pub description: String,
    pub version: String,
    pub tier: ExtensionTier,
    pub enabled: bool,
    pub triggers: Vec<String>,
    pub health: ExtensionHealthState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health_message: Option<String>,
    pub permissions: Vec<String>,
    pub settings_schema: Vec<SettingFieldSchema>,
}

/// Response DTO for `cancel_stream_task` matching `CancelStreamTaskResponse` in `src/types/ipc.ts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CancelStreamTaskResponse {
    pub cancelled: bool,
}

/// Response DTO for `save_provider_secret` matching `SaveProviderSecretResponse` in `src/types/ipc.ts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveProviderSecretResponse {
    pub saved: bool,
}

/// Response DTO for `clear_provider_secret` matching `ClearProviderSecretResponse` in `src/types/ipc.ts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClearProviderSecretResponse {
    pub saved: bool,
}

/// Diagnostic file search backend test DTO matching `FileSearchTestDto` in `src/types/ipc.ts`.
pub type FileSearchTestDto = FileSearchTestResult;

/// Currency rates refresh result DTO matching `CurrencyRatesRefreshDto` in `src/types/ipc.ts`.
pub type CurrencyRatesRefreshDto = CurrencyRefreshResult;

/// Canonical provider ID for the dynamic extension/plugin shortcut command catalog.
pub const SHORTCUT_CATALOG_PROVIDER_ID: &str = "builtin.shortcuts";

/// Output of Phase 1 provider search and Phase 2 async scheduling.
#[derive(Debug, Clone)]
pub struct ProviderSearchBatch {
    pub query_id: u64,
    pub active_scope: Option<ScopeBadgeDto>,
    pub exclusive_scope: bool,
    pub items: Vec<ProviderResultItem>,
    pub pending_providers: Vec<String>,
    pub command_count: usize,
}

#[derive(Debug, Clone)]
struct ResolvedScope {
    badge: ScopeBadgeDto,
    target_provider_id: String,
    provider_scope_token: String,
    scoped_query: String,
    exclusive: bool,
}

/// Host services implementation bridged into every Tier 1 and Tier 2 `SearchProvider`.
pub struct DesktopHostContext {
    kv_cache: Arc<KvCache>,
    token_store: Arc<dyn TokenStore>,
    http_client: reqwest::Client,
    clipboard: Arc<ClipboardService>,
    launcher: Arc<Mutex<LauncherEngine>>,
    event_sink: Arc<RwLock<Arc<dyn DesktopEventSink>>>,
    latest_query_id: Arc<AtomicU64>,
}

impl DesktopHostContext {
    fn new(
        kv_cache: Arc<KvCache>,
        token_store: Arc<dyn TokenStore>,
        clipboard: Arc<ClipboardService>,
        launcher: Arc<Mutex<LauncherEngine>>,
        event_sink: Arc<RwLock<Arc<dyn DesktopEventSink>>>,
        latest_query_id: Arc<AtomicU64>,
    ) -> Self {
        let http_client = reqwest::Client::builder()
            .connect_timeout(PROVIDER_HTTP_CONNECT_TIMEOUT)
            .timeout(PROVIDER_HTTP_TIMEOUT)
            .user_agent(concat!("palex/", env!("CARGO_PKG_VERSION")))
            .build()
            .or_else(|err| {
                eprintln!(
                    "[palex] warning: primary provider HTTP client build failed ({err}); falling back to no_proxy client with timeouts"
                );
                reqwest::Client::builder()
                    .no_proxy()
                    .connect_timeout(PROVIDER_HTTP_CONNECT_TIMEOUT)
                    .timeout(PROVIDER_HTTP_TIMEOUT)
                    .build()
            })
            .expect("minimal timeout-bounded reqwest client must build");

        Self {
            kv_cache,
            token_store,
            http_client,
            clipboard,
            launcher,
            event_sink,
            latest_query_id,
        }
    }

    fn emit_task_stream(&self, event: TaskStreamEvent) {
        if let Ok(guard) = self.event_sink.read() {
            guard.emit_task_stream(&event);
        }
    }
}

#[async_trait]
impl HostContext for DesktopHostContext {
    fn kv_cache(&self) -> Arc<KvCache> {
        Arc::clone(&self.kv_cache)
    }

    fn get_secret(&self, provider_id: &str, key: &str) -> Result<Option<String>, PluginError> {
        self.token_store
            .get_provider_secret(provider_id, key)
            .map_err(PluginError::Secret)
    }

    fn has_secret(&self, provider_id: &str, key: &str) -> bool {
        self.token_store
            .has_provider_secret(provider_id, key)
            .unwrap_or(false)
    }

    fn http_client(&self) -> &reqwest::Client {
        &self.http_client
    }

    fn latest_clipboard_text(&self) -> Option<String> {
        let query = ClipListQuery {
            pinned_only: false,
            kind: Some(ClipKind::Text),
            query: None,
            limit: 1,
            offset: 0,
            order: ClipListOrder::Chronological,
        };
        self.clipboard
            .list_items(&query)
            .ok()?
            .into_iter()
            .next()
            .and_then(|item| item.inline_text.or(Some(item.preview_text)))
            .filter(|text| !text.trim().is_empty())
    }

    fn copy_text(&self, text: &str, record_history: bool) -> Result<(), PluginError> {
        // When `record_history` is `false` (for example generated CSPRNG passwords),
        // arm EchoGuard before writing to the OS clipboard so the watcher never records
        // or syncs the secret value.
        let suppress_echo = !record_history;
        self.clipboard
            .copy_plain_text(text, suppress_echo)
            .map_err(|err| PluginError::Clipboard(err.to_string()))
    }

    fn record_frecency(&self, item_id: &str) {
        if let Ok(mut engine) = self.launcher.lock() {
            let _ = engine.record_launch(item_id);
        }
    }

    fn frecency_boost(&self, item_id: &str) -> u32 {
        self.launcher
            .lock()
            .map(|engine| engine.frecency().score_boost(item_id))
            .unwrap_or(0)
    }

    fn emit_search_patch(&self, patch: SearchPatchEvent) {
        let latest = self.latest_query_id.load(Ordering::Acquire);
        if patch.query_id > 0 && latest > 0 && patch.query_id < latest {
            return;
        }
        if let Ok(guard) = self.event_sink.read() {
            guard.emit_search_patch(&patch);
        }
    }
}

/// Central coordinator managing Tier 1 built-in providers, streaming shell tasks,
/// and Tier 2 external process plugins.
pub struct ProviderHub {
    runtime_handle: tokio::runtime::Handle,
    host: Arc<DesktopHostContext>,
    icon_cache: Option<Arc<IconCache>>,
    extensions_settings: RwLock<ExtensionsSettings>,
    file_search: RwLock<Arc<FileSearchProvider>>,
    smart_eval: Arc<SmartEvalProvider>,
    quicklinks: Arc<QuicklinksProvider>,
    shell: Arc<QuickShellProvider>,
    ssh: Arc<SshHostsProvider>,
    translator: Arc<TranslatorProvider>,
    system_actions: Arc<SystemActionsProvider>,
    dev_utils: Arc<DevUtilsProvider>,
    stream_tasks: StreamTaskManager,
    plugin_manager: Arc<PluginManager>,
    plugins_loaded: AtomicBool,
    latest_query_id: Arc<AtomicU64>,
    active_query_tokens: Mutex<HashMap<u64, CancellationToken>>,
}

impl ProviderHub {
    /// Creates a `ProviderHub` wired to all Tier 1 built-in providers and Tier 2 `PluginManager`.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        cache_dir: Option<&Path>,
        plugins_dir: PathBuf,
        initial_settings: &ExtensionsSettings,
        clipboard: Arc<ClipboardService>,
        launcher: Arc<Mutex<LauncherEngine>>,
        token_store: Arc<dyn TokenStore>,
        event_sink: Arc<RwLock<Arc<dyn DesktopEventSink>>>,
        runtime_handle: tokio::runtime::Handle,
    ) -> Self {
        let kv_cache = match cache_dir {
            Some(dir) => KvCache::open_file(dir.join("providers.sqlite"))
                .or_else(|_| KvCache::open_in_memory())
                .expect("failed to initialize provider KvCache"),
            None => KvCache::open_in_memory().expect("failed to initialize in-memory KvCache"),
        };
        let kv_cache = Arc::new(kv_cache);

        let icon_cache = cache_dir
            .and_then(|dir| IconCache::new(IconCacheConfig::new(dir.join("icons"))).ok())
            .map(Arc::new);

        let latest_query_id = Arc::new(AtomicU64::new(0));
        let host = Arc::new(DesktopHostContext::new(
            Arc::clone(&kv_cache),
            token_store,
            clipboard,
            launcher,
            event_sink,
            Arc::clone(&latest_query_id),
        ));

        let file_cfg = to_file_search_config(initial_settings);
        let file_search = Arc::new(FileSearchProvider::with_default_backend(
            file_cfg,
            icon_cache.clone(),
        ));

        let smart_eval_cfg = SmartEvalConfig {
            enabled: initial_settings.smart_eval.enabled,
            default_currency: initial_settings.smart_eval.default_currency.clone(),
            currency_auto_refresh: initial_settings.smart_eval.currency_auto_refresh,
            include_arithmetic: false,
            ..SmartEvalConfig::default()
        };
        let host_for_eval_sink = Arc::clone(&host);
        let smart_eval = Arc::new(SmartEvalProvider::new(smart_eval_cfg));
        smart_eval.set_patch_sink(Some(Arc::new(move |patch| {
            host_for_eval_sink.emit_search_patch(patch);
        })));

        let quicklinks = Arc::new(QuicklinksProvider::new(to_quicklinks_config(
            initial_settings,
        )));
        let shell = Arc::new(QuickShellProvider::new(to_shell_config(initial_settings)));
        let ssh = Arc::new(SshHostsProvider::new(initial_settings.shell.ssh_enabled));
        let translator = Arc::new(TranslatorProvider::new(to_translator_config(
            initial_settings,
            None,
        )));
        let system_actions = Arc::new(SystemActionsProvider::new(
            initial_settings.system_actions_enabled,
        ));
        let dev_utils = Arc::new(DevUtilsProvider::new(initial_settings.dev_utils_enabled));
        let stream_tasks = StreamTaskManager::new(StreamTaskConfig::default());
        let plugin_manager = Arc::new(PluginManager::new(plugins_dir));

        Self {
            runtime_handle,
            host,
            icon_cache,
            extensions_settings: RwLock::new(initial_settings.clone()),
            file_search: RwLock::new(file_search),
            smart_eval,
            quicklinks,
            shell,
            ssh,
            translator,
            system_actions,
            dev_utils,
            stream_tasks,
            plugin_manager,
            plugins_loaded: AtomicBool::new(false),
            latest_query_id,
            active_query_tokens: Mutex::new(HashMap::new()),
        }
    }

    /// Returns a reference to the shared `HostContext` bridge.
    pub fn host_context(&self) -> Arc<DesktopHostContext> {
        Arc::clone(&self.host)
    }

    /// Returns the shared `PluginManager` managing `<data_dir>/plugins`.
    pub fn plugin_manager(&self) -> Arc<PluginManager> {
        Arc::clone(&self.plugin_manager)
    }

    /// Returns a reference to the `SmartEvalProvider` (for testing or direct rate overrides).
    pub fn smart_eval(&self) -> Arc<SmartEvalProvider> {
        Arc::clone(&self.smart_eval)
    }

    /// Returns a reference to the `TranslatorProvider` (for testing endpoint overrides).
    pub fn translator(&self) -> Arc<TranslatorProvider> {
        Arc::clone(&self.translator)
    }

    /// Replaces the active `FileSearchBackend` while preserving current settings and icon cache
    /// (intended for deterministic E2E tests).
    pub fn replace_file_search_backend(&self, backend: Arc<dyn FileSearchBackend>) {
        let cfg = self.current_file_search().config();
        let next = Arc::new(FileSearchProvider::with_backend(
            cfg,
            backend,
            self.icon_cache.clone(),
        ));
        if let Ok(mut guard) = self.file_search.write() {
            *guard = next;
        }
    }

    /// Schedules initial manifest discovery of `<data_dir>/plugins` without blocking startup
    /// and without spawning any external plugin child processes.
    pub fn schedule_initial_plugin_discovery(self: &Arc<Self>) {
        let hub = Arc::clone(self);
        self.runtime_handle.spawn(async move {
            let _ = hub.ensure_plugins_loaded().await;
        });
    }

    fn current_file_search(&self) -> Arc<FileSearchProvider> {
        self.file_search
            .read()
            .map(|guard| Arc::clone(&guard))
            .unwrap_or_else(|poisoned| Arc::clone(&poisoned.into_inner()))
    }

    fn snapshot_settings(&self) -> ExtensionsSettings {
        self.extensions_settings
            .read()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    /// Hot-reconciles all Tier 1 provider configurations immediately and schedules
    /// Tier 2 plugin reload if disabled plugins or plugin configs changed.
    pub fn reconcile_settings_sync(self: &Arc<Self>, ext: &ExtensionsSettings) {
        let plugins_changed = self.apply_tier1_settings(ext);
        if plugins_changed || !self.plugins_loaded.load(Ordering::Acquire) {
            let hub = Arc::clone(self);
            let disabled = ext.disabled_plugins.clone();
            let configs = ext.plugin_configs.clone();
            self.runtime_handle.spawn(async move {
                let _ = hub.plugin_manager.reload(&disabled, &configs).await;
                hub.plugins_loaded.store(true, Ordering::Release);
            });
        }
    }

    /// Hot-reconciles all Tier 1 provider configurations and awaits Tier 2 plugin reload
    /// when plugin enablement or per-plugin configs changed.
    pub async fn reconcile_settings_async(&self, ext: &ExtensionsSettings) {
        let plugins_changed = self.apply_tier1_settings(ext);
        if plugins_changed || !self.plugins_loaded.load(Ordering::Acquire) {
            let _ = self
                .plugin_manager
                .reload(&ext.disabled_plugins, &ext.plugin_configs)
                .await;
            self.plugins_loaded.store(true, Ordering::Release);
        }
    }

    fn apply_tier1_settings(&self, ext: &ExtensionsSettings) -> bool {
        let plugins_changed = {
            let mut guard = self
                .extensions_settings
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let changed = guard.disabled_plugins != ext.disabled_plugins
                || guard.plugin_configs != ext.plugin_configs;
            *guard = ext.clone();
            changed
        };

        self.current_file_search()
            .update_config(to_file_search_config(ext));

        let prev_eval = self.smart_eval.config();
        self.smart_eval.update_config(SmartEvalConfig {
            enabled: ext.smart_eval.enabled,
            default_currency: ext.smart_eval.default_currency.clone(),
            currency_auto_refresh: ext.smart_eval.currency_auto_refresh,
            include_arithmetic: false,
            primary_rates_url: prev_eval.primary_rates_url,
            fallback_rates_url: prev_eval.fallback_rates_url,
        });

        let prev_tr = self.translator.config();
        self.translator
            .update_config(to_translator_config(ext, Some(&prev_tr)));

        self.shell.update_config(to_shell_config(ext));
        self.ssh.set_enabled(ext.shell.ssh_enabled);
        self.quicklinks.update_config(to_quicklinks_config(ext));
        self.system_actions.set_enabled(ext.system_actions_enabled);
        self.dev_utils.set_enabled(ext.dev_utils_enabled);

        plugins_changed
    }

    async fn ensure_plugins_loaded(&self) -> Result<(), PluginError> {
        if self.plugins_loaded.load(Ordering::Acquire) {
            return Ok(());
        }
        let ext = self.snapshot_settings();
        self.plugin_manager
            .reload(&ext.disabled_plugins, &ext.plugin_configs)
            .await?;
        self.plugins_loaded.store(true, Ordering::Release);
        Ok(())
    }

    fn allocate_query_and_cancel_prior(&self, requested_query_id: Option<u64>) -> (u64, CancellationToken) {
        let query_id = match requested_query_id {
            Some(id) if id > 0 => {
                self.latest_query_id.fetch_max(id, Ordering::AcqRel);
                id
            }
            _ => self.latest_query_id.fetch_add(1, Ordering::AcqRel) + 1,
        };

        let token = CancellationToken::new();
        if let Ok(mut map) = self.active_query_tokens.lock() {
            for (_, prior) in map.drain() {
                prior.cancel();
            }
            map.insert(query_id, token.clone());
        }
        (query_id, token)
    }

    fn cancel_all_in_flight_searches(&self) {
        if let Ok(mut map) = self.active_query_tokens.lock() {
            for (_, token) in map.drain() {
                token.cancel();
            }
        }
    }

    /// Runs Phase 1 instant providers and spawns Phase 2 concurrent async providers asynchronously.
    pub async fn search_async(
        &self,
        raw_query: &str,
        tab: PaletteTab,
        limit: usize,
        requested_query_id: Option<u64>,
        explicit_scope: Option<&str>,
    ) -> ProviderSearchBatch {
        let (query_id, cancel) = self.allocate_query_and_cancel_prior(requested_query_id);

        let _ = self.ensure_plugins_loaded().await;
        let ext = self.snapshot_settings();
        let trimmed = raw_query.trim();
        let external_summaries = self.plugin_manager.summaries();
        let command_count = count_shortcut_commands(&ext, &external_summaries);

        if tab == PaletteTab::Commands {
            let items = search_shortcut_commands(&ext, &external_summaries, trimmed, limit);
            return ProviderSearchBatch {
                query_id,
                active_scope: None,
                exclusive_scope: true,
                items,
                pending_providers: Vec::new(),
                command_count,
            };
        }

        if tab != PaletteTab::All {
            return ProviderSearchBatch {
                query_id,
                active_scope: None,
                exclusive_scope: false,
                items: Vec::new(),
                pending_providers: Vec::new(),
                command_count,
            };
        }

        let external_providers = self.plugin_manager.providers();

        if let Some(resolved) =
            resolve_scope(raw_query, explicit_scope, &ext, &external_providers)
        {
            let ctx = SearchContext {
                query_id,
                raw_query: raw_query.to_string(),
                scoped_query: resolved.scoped_query.clone(),
                active_scope: Some(resolved.provider_scope_token.clone()),
                limit,
                cancel: cancel.clone(),
            };

            let mut phase1_items = Vec::new();
            let mut pending_providers = Vec::new();

            if let Some((provider, is_phase2, debounce_ms, timeout_ms)) =
                self.lookup_scoped_provider(&resolved.target_provider_id, &external_providers)
            {
                if is_phase2 {
                    let should_dispatch = match resolved.target_provider_id.as_str() {
                        FILE_PROVIDER_ID | TRANSLATOR_PROVIDER_ID => {
                            !resolved.scoped_query.trim().is_empty()
                        }
                        _ => true,
                    };
                    if should_dispatch {
                        let pid = provider.manifest().id.clone();
                        let effective_timeout = if pid == FILE_PROVIDER_ID
                            && self.current_file_search().backend().name().contains("Spotlight")
                        {
                            timeout_ms.max(SPOTLIGHT_SCOPED_TIMEOUT_MS)
                        } else {
                            timeout_ms
                        };
                        pending_providers.push(pid);
                        self.spawn_phase2_provider(
                            provider,
                            ctx,
                            debounce_ms,
                            effective_timeout,
                            cancel,
                        );
                    }
                } else if let Ok(items) = provider.search(&ctx, &*self.host).await {
                    phase1_items.extend(items);
                }
            }

            return ProviderSearchBatch {
                query_id,
                active_scope: Some(resolved.badge),
                exclusive_scope: resolved.exclusive,
                items: phase1_items,
                pending_providers,
                command_count,
            };
        }

        if trimmed.is_empty() {
            return ProviderSearchBatch {
                query_id,
                active_scope: None,
                exclusive_scope: false,
                items: Vec::new(),
                pending_providers: Vec::new(),
                command_count,
            };
        }

        let ctx = SearchContext {
            query_id,
            raw_query: raw_query.to_string(),
            scoped_query: trimmed.to_string(),
            active_scope: None,
            limit,
            cancel: cancel.clone(),
        };

        // Phase 1 fast local ambient & intent providers.
        let mut phase1_items = Vec::new();
        if ext.smart_eval.enabled
            && let Ok(items) = self.smart_eval.search(&ctx, &*self.host).await
        {
            phase1_items.extend(items);
        }
        if ext.quicklinks.enabled
            && let Ok(items) = self.quicklinks.search(&ctx, &*self.host).await
        {
            phase1_items.extend(items);
        }
        if ext.system_actions_enabled
            && let Ok(items) = self.system_actions.search(&ctx, &*self.host).await
        {
            phase1_items.extend(items);
        }

        // Phase 2 concurrent async ambient providers (FileSearch if ambient enabled + Tier 2 plugins).
        // NOTE: Translator, QuickShell, and SSH NEVER participate in ambient queries.
        let mut pending_providers = Vec::new();
        let char_len = trimmed.chars().count();

        if ext.file_search.enabled && ext.file_search.ambient_enabled && char_len >= FILE_AMBIENT_MIN_LEN {
            let file_provider = self.current_file_search();
            let manifest = file_provider.current_manifest();
            let debounce_ms = match manifest.policy {
                QueryPolicy::Debounced { ms } => ms,
                QueryPolicy::Instant | QueryPolicy::OnSubmitOnly => 0,
            };
            pending_providers.push(manifest.id.clone());
            self.spawn_phase2_provider(
                file_provider,
                ctx.clone(),
                debounce_ms,
                manifest.timeout_ms,
                cancel.clone(),
            );
        }

        for plugin in external_providers {
            let (plugin_id, debounce_ms, timeout_ms) = {
                let manifest = plugin.manifest();
                let participates = manifest.triggers.iter().any(|rule| match rule {
                    TriggerRule::IntentMatcher => true,
                    TriggerRule::Ambient { min_len } => char_len >= *min_len,
                    TriggerRule::Prefix(_) => false,
                });
                if !participates {
                    continue;
                }
                let debounce_ms = match manifest.policy {
                    QueryPolicy::Debounced { ms } => ms,
                    QueryPolicy::Instant | QueryPolicy::OnSubmitOnly => 0,
                };
                (manifest.id.clone(), debounce_ms, manifest.timeout_ms)
            };
            pending_providers.push(plugin_id);
            self.spawn_phase2_provider(
                plugin,
                ctx.clone(),
                debounce_ms,
                timeout_ms,
                cancel.clone(),
            );
        }

        ProviderSearchBatch {
            query_id,
            active_scope: None,
            exclusive_scope: false,
            items: phase1_items,
            pending_providers,
            command_count,
        }
    }

    /// Synchronous wrapper around [`Self::search_async`] for backward-compatible sync callers.
    pub fn search_blocking(
        &self,
        raw_query: &str,
        tab: PaletteTab,
        limit: usize,
        requested_query_id: Option<u64>,
        explicit_scope: Option<&str>,
    ) -> ProviderSearchBatch {
        if tokio::runtime::Handle::try_current().is_ok() {
            tokio::task::block_in_place(|| {
                self.runtime_handle.block_on(self.search_async(
                    raw_query,
                    tab,
                    limit,
                    requested_query_id,
                    explicit_scope,
                ))
            })
        } else {
            self.runtime_handle.block_on(self.search_async(
                raw_query,
                tab,
                limit,
                requested_query_id,
                explicit_scope,
            ))
        }
    }

    fn lookup_scoped_provider(
        &self,
        target_id: &str,
        external_providers: &[Arc<dyn SearchProvider>],
    ) -> Option<(Arc<dyn SearchProvider>, bool, u64, u64)> {
        match target_id {
            FILE_PROVIDER_ID => {
                let provider = self.current_file_search();
                let manifest = provider.current_manifest();
                let debounce_ms = match manifest.policy {
                    QueryPolicy::Debounced { ms } => ms,
                    QueryPolicy::Instant | QueryPolicy::OnSubmitOnly => 0,
                };
                Some((provider, true, debounce_ms, manifest.timeout_ms))
            }
            TRANSLATOR_PROVIDER_ID => {
                let manifest = self.translator.manifest();
                let debounce_ms = match manifest.policy {
                    QueryPolicy::Debounced { ms } => ms,
                    QueryPolicy::Instant | QueryPolicy::OnSubmitOnly => 0,
                };
                Some((
                    Arc::clone(&self.translator) as Arc<dyn SearchProvider>,
                    true,
                    debounce_ms,
                    manifest.timeout_ms,
                ))
            }
            QUICK_SHELL_PROVIDER_ID => Some((
                Arc::clone(&self.shell) as Arc<dyn SearchProvider>,
                false,
                0,
                self.shell.manifest().timeout_ms,
            )),
            SSH_HOSTS_PROVIDER_ID => Some((
                Arc::clone(&self.ssh) as Arc<dyn SearchProvider>,
                false,
                0,
                self.ssh.manifest().timeout_ms,
            )),
            QUICKLINKS_PROVIDER_ID => Some((
                Arc::clone(&self.quicklinks) as Arc<dyn SearchProvider>,
                false,
                0,
                self.quicklinks.manifest().timeout_ms,
            )),
            DEV_UTILS_PROVIDER_ID => Some((
                Arc::clone(&self.dev_utils) as Arc<dyn SearchProvider>,
                false,
                0,
                self.dev_utils.manifest().timeout_ms,
            )),
            SMART_EVAL_PROVIDER_ID => Some((
                Arc::clone(&self.smart_eval) as Arc<dyn SearchProvider>,
                false,
                0,
                self.smart_eval.manifest().timeout_ms,
            )),
            SYSTEM_ACTIONS_PROVIDER_ID => Some((
                Arc::clone(&self.system_actions) as Arc<dyn SearchProvider>,
                false,
                0,
                self.system_actions.manifest().timeout_ms,
            )),
            other => external_providers
                .iter()
                .find(|p| p.manifest().id == other)
                .map(|plugin| {
                    let manifest = plugin.manifest();
                    let debounce_ms = match manifest.policy {
                        QueryPolicy::Debounced { ms } => ms,
                        QueryPolicy::Instant | QueryPolicy::OnSubmitOnly => 0,
                    };
                    (Arc::clone(plugin), true, debounce_ms, manifest.timeout_ms)
                }),
        }
    }

    fn spawn_phase2_provider(
        &self,
        provider: Arc<dyn SearchProvider>,
        mut ctx: SearchContext,
        debounce_ms: u64,
        timeout_ms: u64,
        parent_cancel: CancellationToken,
    ) {
        let provider_id = provider.manifest().id.clone();
        let query_id = ctx.query_id;
        let host = Arc::clone(&self.host);
        let child_cancel = parent_cancel.child_token();
        ctx.cancel = child_cancel.clone();

        self.runtime_handle.spawn(async move {
            if debounce_ms > 0 {
                tokio::select! {
                    biased;
                    _ = parent_cancel.cancelled() => return,
                    _ = tokio::time::sleep(Duration::from_millis(debounce_ms)) => {}
                }
            }
            if parent_cancel.is_cancelled() {
                return;
            }

            let timeout = Duration::from_millis(timeout_ms.max(50));
            let search_fut = provider.search(&ctx, &*host);
            tokio::pin!(search_fut);

            let outcome = tokio::select! {
                biased;
                res = tokio::time::timeout(timeout, &mut search_fut) => res,
                _ = parent_cancel.cancelled() => {
                    // `child_cancel` is already cancelled as a child of `parent_cancel`.
                    // Allow a brief cooperative window so providers (Spotlight `mdfind` or
                    // Tier 2 JSON-RPC plugins) observe `ctx.cancel` and clean up gracefully.
                    let _ = tokio::time::timeout(Duration::from_millis(150), &mut search_fut).await;
                    return;
                }
            };

            if parent_cancel.is_cancelled() {
                return;
            }

            let patch = match outcome {
                Ok(Ok(items)) => SearchPatchEvent {
                    query_id,
                    provider_id,
                    items,
                    done: true,
                    error: None,
                },
                Ok(Err(PluginError::Cancelled)) => return,
                Ok(Err(err)) => SearchPatchEvent {
                    query_id,
                    provider_id,
                    items: Vec::new(),
                    done: true,
                    error: Some(err.to_string()),
                },
                Err(_) => {
                    child_cancel.cancel();
                    SearchPatchEvent {
                        query_id,
                        provider_id,
                        items: Vec::new(),
                        done: true,
                        error: Some(format!(
                            "provider timed out after {} ms",
                            timeout.as_millis()
                        )),
                    }
                }
            };

            host.emit_search_patch(patch);
        });
    }

    /// Infers a provider ID from an item ID when a caller omits `providerId`.
    pub fn infer_provider_id(item_id: &str) -> Option<&'static str> {
        if item_id.starts_with("file:") {
            Some(FILE_PROVIDER_ID)
        } else if item_id.starts_with("smart_eval:") {
            Some(SMART_EVAL_PROVIDER_ID)
        } else if item_id.starts_with("quicklink:") {
            Some(QUICKLINKS_PROVIDER_ID)
        } else if item_id.starts_with("shell:") {
            Some(QUICK_SHELL_PROVIDER_ID)
        } else if item_id.starts_with("ssh:") {
            Some(SSH_HOSTS_PROVIDER_ID)
        } else if item_id.starts_with("translator:") {
            Some(TRANSLATOR_PROVIDER_ID)
        } else if item_id.starts_with("sys.") {
            Some(SYSTEM_ACTIONS_PROVIDER_ID)
        } else if item_id.starts_with("dev:") {
            Some(DEV_UTILS_PROVIDER_ID)
        } else if item_id.starts_with("shortcut:") {
            Some(SHORTCUT_CATALOG_PROVIDER_ID)
        } else {
            None
        }
    }

    /// Executes an action on a Tier 1 or Tier 2 provider and applies its returned [`HostEffect`].
    pub async fn execute_item(
        &self,
        provider_id: &str,
        item_id: &str,
        mode: ExecuteMode,
        action_id: Option<&str>,
        payload: Option<serde_json::Value>,
        confirmed: bool,
    ) -> Result<ExecuteOutcome, String> {
        let _ = self.ensure_plugins_loaded().await;
        let canonical_id = normalize_provider_alias(provider_id);

        if canonical_id == SHORTCUT_CATALOG_PROVIDER_ID {
            let effective_payload = payload.unwrap_or_else(|| serde_json::json!({}));
            let effective_action = normalize_action_id(canonical_id, mode, action_id);
            let effect = execute_shortcut_catalog_item(&effective_action, &effective_payload);
            return self.apply_host_effect(effect);
        }

        let provider = self
            .resolve_provider(canonical_id)
            .ok_or_else(|| format!("unknown extension provider: {provider_id}"))?;

        let effective_action = normalize_action_id(canonical_id, mode, action_id);
        let mut effective_payload = payload.unwrap_or_else(|| serde_json::json!({}));

        // Fallback convenience: if a caller executes a `file:<path>` item without an explicit
        // payload object, synthesize `{ "path": "<path>" }` from the item ID.
        if canonical_id == FILE_PROVIDER_ID
            && effective_payload.get("path").is_none()
            && let Some(raw_path) = item_id.strip_prefix("file:")
            && let Some(obj) = effective_payload.as_object_mut()
        {
            obj.insert(
                "path".to_string(),
                serde_json::Value::String(raw_path.to_string()),
            );
        }

        let ctx = ExecuteContext {
            action_id: effective_action,
            payload: effective_payload,
            confirmed,
        };

        let effect = provider
            .execute(&ctx, &*self.host)
            .await
            .map_err(|err| err.to_string())?;

        self.apply_host_effect(effect)
    }

    fn resolve_provider(&self, canonical_id: &str) -> Option<Arc<dyn SearchProvider>> {
        match canonical_id {
            FILE_PROVIDER_ID => Some(self.current_file_search() as Arc<dyn SearchProvider>),
            SMART_EVAL_PROVIDER_ID => Some(Arc::clone(&self.smart_eval) as Arc<dyn SearchProvider>),
            QUICKLINKS_PROVIDER_ID => Some(Arc::clone(&self.quicklinks) as Arc<dyn SearchProvider>),
            QUICK_SHELL_PROVIDER_ID => Some(Arc::clone(&self.shell) as Arc<dyn SearchProvider>),
            SSH_HOSTS_PROVIDER_ID => Some(Arc::clone(&self.ssh) as Arc<dyn SearchProvider>),
            TRANSLATOR_PROVIDER_ID => Some(Arc::clone(&self.translator) as Arc<dyn SearchProvider>),
            SYSTEM_ACTIONS_PROVIDER_ID => {
                Some(Arc::clone(&self.system_actions) as Arc<dyn SearchProvider>)
            }
            DEV_UTILS_PROVIDER_ID => Some(Arc::clone(&self.dev_utils) as Arc<dyn SearchProvider>),
            other => self
                .plugin_manager
                .get_provider(other)
                .map(|p| p as Arc<dyn SearchProvider>),
        }
    }

    fn apply_host_effect(&self, effect: HostEffect) -> Result<ExecuteOutcome, String> {
        match effect {
            HostEffect::CopyText {
                text,
                record_history,
                message,
            } => {
                self.host
                    .copy_text(&text, record_history)
                    .map_err(|err| format!("failed to copy text to clipboard: {err}"))?;
                Ok(ExecuteOutcome {
                    response: ExecutePaletteItemResponse {
                        action: "copied_text".to_string(),
                        message,
                        keep_open: false,
                        detail: None,
                        task_id: None,
                        replace_query: None,
                        needs_confirmation: None,
                    },
                    hide_palette: false,
                    open_settings: false,
                    open_settings_section: None,
                    emit_clipboard_updated: false,
                    emit_settings_updated: None,
                    request_quit: false,
                })
            }

            HostEffect::HidePalette { action, message } => Ok(ExecuteOutcome {
                response: ExecutePaletteItemResponse {
                    action,
                    message,
                    keep_open: false,
                    detail: None,
                    task_id: None,
                    replace_query: None,
                    needs_confirmation: None,
                },
                hide_palette: true,
                open_settings: false,
                open_settings_section: None,
                emit_clipboard_updated: false,
                emit_settings_updated: None,
                request_quit: false,
            }),

            HostEffect::OpenSettings { section } => {
                let message = section
                    .clone()
                    .unwrap_or_else(|| "open_settings".to_string());
                Ok(ExecuteOutcome {
                    response: ExecutePaletteItemResponse {
                        action: "open_settings".to_string(),
                        message,
                        keep_open: false,
                        detail: None,
                        task_id: None,
                        replace_query: None,
                        needs_confirmation: None,
                    },
                    hide_palette: true,
                    open_settings: true,
                    open_settings_section: section,
                    emit_clipboard_updated: false,
                    emit_settings_updated: None,
                    request_quit: false,
                })
            }

            HostEffect::Toast { action, message } => Ok(ExecuteOutcome {
                response: ExecutePaletteItemResponse {
                    action,
                    message,
                    keep_open: true,
                    detail: None,
                    task_id: None,
                    replace_query: None,
                    needs_confirmation: None,
                },
                hide_palette: false,
                open_settings: false,
                open_settings_section: None,
                emit_clipboard_updated: false,
                emit_settings_updated: None,
                request_quit: false,
            }),

            HostEffect::KeepOpenDetail {
                action,
                message,
                detail,
            } => Ok(ExecuteOutcome {
                response: ExecutePaletteItemResponse {
                    action,
                    message,
                    keep_open: true,
                    detail: Some(detail),
                    task_id: None,
                    replace_query: None,
                    needs_confirmation: None,
                },
                hide_palette: false,
                open_settings: false,
                open_settings_section: None,
                emit_clipboard_updated: false,
                emit_settings_updated: None,
                request_quit: false,
            }),

            HostEffect::StartStreamCommand { command, cwd } => {
                let host = Arc::clone(&self.host);
                let task_id = {
                    let _enter = self.runtime_handle.enter();
                    self.stream_tasks
                        .start_command(command.clone(), cwd.clone(), move |evt| {
                            host.emit_task_stream(evt);
                        })
                        .map_err(|err| format!("failed to start shell command: {err}"))?
                };
                let detail = DetailView::TerminalStream {
                    task_id: Some(task_id.clone()),
                    command: command.clone(),
                    cwd,
                    stdout: String::new(),
                    stderr: String::new(),
                    running: true,
                    exit_code: None,
                    duration_ms: None,
                };
                Ok(ExecuteOutcome {
                    response: ExecutePaletteItemResponse {
                        action: "started_stream_task".to_string(),
                        message: format!("Running `{command}`"),
                        keep_open: true,
                        detail: Some(detail),
                        task_id: Some(task_id),
                        replace_query: None,
                        needs_confirmation: None,
                    },
                    hide_palette: false,
                    open_settings: false,
                    open_settings_section: None,
                    emit_clipboard_updated: false,
                    emit_settings_updated: None,
                    request_quit: false,
                })
            }

            HostEffect::ReplaceInput { query, message } => Ok(ExecuteOutcome {
                response: ExecutePaletteItemResponse {
                    action: "replace_input".to_string(),
                    message,
                    keep_open: true,
                    detail: None,
                    task_id: None,
                    replace_query: Some(query),
                    needs_confirmation: None,
                },
                hide_palette: false,
                open_settings: false,
                open_settings_section: None,
                emit_clipboard_updated: false,
                emit_settings_updated: None,
                request_quit: false,
            }),

            HostEffect::LaunchExternalTerminal {
                command,
                argv,
                cwd,
                message,
            } => {
                let preferred = self.snapshot_settings().shell.preferred_terminal;
                let preferred_ref = (!preferred.trim().is_empty()).then_some(preferred.as_str());
                let cwd_ref = cwd.as_deref().map(Path::new);
                let launch_res = match argv.as_deref() {
                    Some([program, rest @ ..]) => {
                        let arg_refs: Vec<&str> = rest.iter().map(String::as_str).collect();
                        launch_external_terminal_argv(program, &arg_refs, cwd_ref, preferred_ref)
                    }
                    _ => launch_external_terminal(command.as_deref(), cwd_ref, preferred_ref),
                };
                launch_res.map_err(|err| format!("failed to launch external terminal: {err}"))?;
                Ok(ExecuteOutcome {
                    response: ExecutePaletteItemResponse {
                        action: "launched_terminal".to_string(),
                        message,
                        keep_open: false,
                        detail: None,
                        task_id: None,
                        replace_query: None,
                        needs_confirmation: None,
                    },
                    hide_palette: true,
                    open_settings: false,
                    open_settings_section: None,
                    emit_clipboard_updated: false,
                    emit_settings_updated: None,
                    request_quit: false,
                })
            }

            HostEffect::NeedsConfirmation { prompt } => Ok(ExecuteOutcome {
                response: ExecutePaletteItemResponse {
                    action: "needs_confirmation".to_string(),
                    message: prompt.prompt.clone(),
                    keep_open: true,
                    detail: None,
                    task_id: None,
                    replace_query: None,
                    needs_confirmation: Some(prompt),
                },
                hide_palette: false,
                open_settings: false,
                open_settings_section: None,
                emit_clipboard_updated: false,
                emit_settings_updated: None,
                request_quit: false,
            }),

            HostEffect::OpenUrlOrPath { target, message } => {
                open_path_or_url(&target)
                    .map_err(|err| format!("failed to open target: {err}"))?;
                Ok(ExecuteOutcome {
                    response: ExecutePaletteItemResponse {
                        action: "opened_target".to_string(),
                        message,
                        keep_open: false,
                        detail: None,
                        task_id: None,
                        replace_query: None,
                        needs_confirmation: None,
                    },
                    hide_palette: true,
                    open_settings: false,
                    open_settings_section: None,
                    emit_clipboard_updated: false,
                    emit_settings_updated: None,
                    request_quit: false,
                })
            }

            HostEffect::RevealPath { path, message } => {
                reveal_in_file_manager(Path::new(&path))
                    .map_err(|err| format!("failed to reveal path: {err}"))?;
                Ok(ExecuteOutcome {
                    response: ExecutePaletteItemResponse {
                        action: "revealed_path".to_string(),
                        message,
                        keep_open: false,
                        detail: None,
                        task_id: None,
                        replace_query: None,
                        needs_confirmation: None,
                    },
                    hide_palette: true,
                    open_settings: false,
                    open_settings_section: None,
                    emit_clipboard_updated: false,
                    emit_settings_updated: None,
                    request_quit: false,
                })
            }
        }
    }

    /// Cancels an active streaming shell task cleanly, killing its child process tree.
    pub async fn cancel_stream_task(&self, task_id: &str) -> CancelStreamTaskResponse {
        let cancelled = self.stream_tasks.cancel_task(task_id).await;
        CancelStreamTaskResponse { cancelled }
    }

    /// Returns diagnostic summaries for all Tier 1 built-in providers and Tier 2 external plugins.
    pub async fn list_extensions(&self) -> Result<Vec<ExtensionSummaryDto>, String> {
        let _ = self.ensure_plugins_loaded().await;
        self.build_extension_summaries().await
    }

    /// Reloads Tier 2 external plugins from `<data_dir>/plugins` and returns updated summaries.
    pub async fn refresh_extensions(&self) -> Result<Vec<ExtensionSummaryDto>, String> {
        let ext = self.snapshot_settings();
        self.plugin_manager
            .reload(&ext.disabled_plugins, &ext.plugin_configs)
            .await
            .map_err(|err| format!("failed to reload external plugins: {err}"))?;
        self.plugins_loaded.store(true, Ordering::Release);
        self.build_extension_summaries().await
    }

    async fn build_extension_summaries(&self) -> Result<Vec<ExtensionSummaryDto>, String> {
        let ext = self.snapshot_settings();
        let file_provider = self.current_file_search();
        let file_manifest = file_provider.current_manifest();
        let (file_health, file_msg) = map_health(file_provider.health(&*self.host).await);

        let eval_manifest = self.smart_eval.manifest();
        let (eval_health, eval_msg) = map_health(self.smart_eval.health(&*self.host).await);

        let tr_manifest = self.translator.manifest();
        let (tr_health, tr_msg) = map_health(self.translator.health(&*self.host).await);
        let mut tr_triggers = vec![ext.translator.trigger.clone()];
        if !tr_triggers.iter().any(|t| t.eq_ignore_ascii_case("fy")) {
            tr_triggers.push("fy".to_string());
        }

        let shell_manifest = self.shell.manifest();
        let (shell_health, shell_msg) = map_health(self.shell.health(&*self.host).await);
        let mut shell_triggers = vec![ext.shell.trigger.clone()];
        if !shell_triggers.iter().any(|t| t == "$") {
            shell_triggers.push("$".to_string());
        }

        let ssh_manifest = self.ssh.manifest();
        let (ssh_health, ssh_msg) = map_health(self.ssh.health(&*self.host).await);

        let ql_manifest = self.quicklinks.manifest();
        let (ql_health, ql_msg) = map_health(self.quicklinks.health(&*self.host).await);
        let ql_triggers: Vec<String> = ext
            .quicklinks
            .items
            .iter()
            .map(|item| item.keyword.clone())
            .collect();

        let sys_manifest = self.system_actions.manifest();
        let (sys_health, sys_msg) = map_health(self.system_actions.health(&*self.host).await);

        let dev_manifest = self.dev_utils.manifest();
        let (dev_health, dev_msg) = map_health(self.dev_utils.health(&*self.host).await);

        let mut summaries = vec![
            ExtensionSummaryDto {
                id: "file_search".to_string(),
                name: file_manifest.name,
                description: file_manifest.description,
                version: file_manifest.version,
                tier: ExtensionTier::Builtin,
                enabled: ext.file_search.enabled,
                triggers: format_trigger_labels(&file_manifest.triggers),
                health: file_health,
                health_message: file_msg,
                permissions: file_manifest.permissions,
                settings_schema: file_manifest.settings_schema,
            },
            ExtensionSummaryDto {
                id: "smart_eval".to_string(),
                name: eval_manifest.name.clone(),
                description: eval_manifest.description.clone(),
                version: eval_manifest.version.clone(),
                tier: ExtensionTier::Builtin,
                enabled: ext.smart_eval.enabled,
                triggers: vec!["=".to_string(), "$".to_string(), "#".to_string()],
                health: eval_health,
                health_message: eval_msg,
                permissions: eval_manifest.permissions.clone(),
                settings_schema: eval_manifest.settings_schema.clone(),
            },
            ExtensionSummaryDto {
                id: "translator".to_string(),
                name: tr_manifest.name.clone(),
                description: tr_manifest.description.clone(),
                version: tr_manifest.version.clone(),
                tier: ExtensionTier::Builtin,
                enabled: ext.translator.enabled,
                triggers: tr_triggers,
                health: tr_health,
                health_message: tr_msg,
                permissions: tr_manifest.permissions.clone(),
                settings_schema: tr_manifest.settings_schema.clone(),
            },
            ExtensionSummaryDto {
                id: "shell".to_string(),
                name: shell_manifest.name.clone(),
                description: shell_manifest.description.clone(),
                version: shell_manifest.version.clone(),
                tier: ExtensionTier::Builtin,
                enabled: ext.shell.enabled,
                triggers: shell_triggers,
                health: shell_health,
                health_message: shell_msg,
                permissions: shell_manifest.permissions.clone(),
                settings_schema: shell_manifest.settings_schema.clone(),
            },
            ExtensionSummaryDto {
                id: "ssh".to_string(),
                name: ssh_manifest.name.clone(),
                description: ssh_manifest.description.clone(),
                version: ssh_manifest.version.clone(),
                tier: ExtensionTier::Builtin,
                enabled: ext.shell.ssh_enabled,
                triggers: vec!["ssh".to_string()],
                health: ssh_health,
                health_message: ssh_msg,
                permissions: ssh_manifest.permissions.clone(),
                settings_schema: ssh_manifest.settings_schema.clone(),
            },
            ExtensionSummaryDto {
                id: "quicklinks".to_string(),
                name: ql_manifest.name.clone(),
                description: ql_manifest.description.clone(),
                version: ql_manifest.version.clone(),
                tier: ExtensionTier::Builtin,
                enabled: ext.quicklinks.enabled,
                triggers: ql_triggers,
                health: ql_health,
                health_message: ql_msg,
                permissions: ql_manifest.permissions.clone(),
                settings_schema: ql_manifest.settings_schema.clone(),
            },
            ExtensionSummaryDto {
                id: "system_actions".to_string(),
                name: sys_manifest.name.clone(),
                description: sys_manifest.description.clone(),
                version: sys_manifest.version.clone(),
                tier: ExtensionTier::Builtin,
                enabled: ext.system_actions_enabled,
                triggers: format_trigger_labels(&sys_manifest.triggers),
                health: sys_health,
                health_message: sys_msg,
                permissions: sys_manifest.permissions.clone(),
                settings_schema: sys_manifest.settings_schema.clone(),
            },
            ExtensionSummaryDto {
                id: "dev_utils".to_string(),
                name: dev_manifest.name.clone(),
                description: dev_manifest.description.clone(),
                version: dev_manifest.version.clone(),
                tier: ExtensionTier::Builtin,
                enabled: ext.dev_utils_enabled,
                triggers: format_trigger_labels(&dev_manifest.triggers),
                health: dev_health,
                health_message: dev_msg,
                permissions: dev_manifest.permissions.clone(),
                settings_schema: dev_manifest.settings_schema.clone(),
            },
        ];

        for plugin in self.plugin_manager.summaries() {
            let (health, health_message) = map_health(plugin.health);
            summaries.push(ExtensionSummaryDto {
                id: plugin.id,
                name: plugin.name,
                description: plugin.description,
                version: plugin.version,
                tier: ExtensionTier::External,
                enabled: plugin.enabled,
                triggers: plugin.trigger_labels,
                health,
                health_message,
                permissions: plugin.permissions,
                settings_schema: plugin.settings_schema,
            });
        }

        Ok(summaries)
    }

    /// Runs an active diagnostic check against the configured file search backend.
    pub async fn test_file_search_backend(&self) -> FileSearchTestDto {
        let file_provider = self.current_file_search();
        if !file_provider.config().enabled {
            return FileSearchTestDto {
                ok: false,
                backend_name: file_provider.backend().name().to_string(),
                version: None,
                message: "File search provider is currently disabled.".to_string(),
                latency_ms: None,
            };
        }
        file_provider.test_backend().await
    }

    /// Fetches fresh live currency exchange rates and caches them in SQLite `KvCache`.
    pub async fn refresh_currency_rates(&self) -> CurrencyRatesRefreshDto {
        self.smart_eval.refresh_currency_rates(&*self.host).await
    }

    /// Cleanly terminates all active search tasks, streaming shell processes, and external plugins.
    pub async fn shutdown_async(&self) {
        self.cancel_all_in_flight_searches();
        self.stream_tasks.shutdown_all().await;
        self.plugin_manager.shutdown_all().await;
        self.current_file_search().shutdown().await;
        self.smart_eval.shutdown().await;
        self.quicklinks.shutdown().await;
        self.shell.shutdown().await;
        self.ssh.shutdown().await;
        self.translator.shutdown().await;
        self.system_actions.shutdown().await;
        self.dev_utils.shutdown().await;
    }

    /// Synchronous shutdown entry point safe for `RunEvent::Exit` and blocking callers.
    pub fn shutdown_blocking(self: &Arc<Self>) {
        self.cancel_all_in_flight_searches();
        if tokio::runtime::Handle::try_current().is_err() {
            let _ = self.runtime_handle.block_on(tokio::time::timeout(
                Duration::from_secs(2),
                self.shutdown_async(),
            ));
        } else {
            let hub = Arc::clone(self);
            self.runtime_handle.spawn(async move {
                hub.shutdown_async().await;
            });
        }
    }
}

fn to_file_search_config(ext: &ExtensionsSettings) -> FileSearchConfig {
    FileSearchConfig {
        enabled: ext.file_search.enabled,
        trigger: ext.file_search.trigger.clone(),
        ambient_enabled: ext.file_search.ambient_enabled,
        everything_instance: ext.file_search.everything_instance.clone(),
        max_results: ext.file_search.max_results,
    }
}

fn to_quicklinks_config(ext: &ExtensionsSettings) -> QuicklinksConfig {
    QuicklinksConfig {
        enabled: ext.quicklinks.enabled,
        items: ext
            .quicklinks
            .items
            .iter()
            .map(quicklink_config_to_spec)
            .collect(),
    }
}

fn quicklink_config_to_spec(cfg: &QuicklinkConfig) -> QuicklinkSpec {
    QuicklinkSpec {
        id: cfg.id.clone(),
        keyword: cfg.keyword.clone(),
        title: cfg.title.clone(),
        url_template: cfg.url_template.clone(),
    }
}

fn to_shell_config(ext: &ExtensionsSettings) -> QuickShellConfig {
    QuickShellConfig {
        enabled: ext.shell.enabled,
        trigger: ext.shell.trigger.clone(),
        confirm_destructive: ext.shell.confirm_destructive,
        preferred_terminal: ext.shell.preferred_terminal.clone(),
    }
}

fn to_translator_config(
    ext: &ExtensionsSettings,
    existing: Option<&TranslatorConfig>,
) -> TranslatorConfig {
    let base = existing.cloned().unwrap_or_default();
    let backend = match ext.translator.backend {
        TranslatorBackend::Free => TranslatorBackendKind::Free,
        TranslatorBackend::OpenAiCompatible => TranslatorBackendKind::OpenAiCompatible,
        TranslatorBackend::DeepL => TranslatorBackendKind::DeepL,
    };
    TranslatorConfig {
        enabled: ext.translator.enabled,
        trigger: ext.translator.trigger.clone(),
        backend,
        default_target_lang: ext.translator.default_target_lang.clone(),
        openai_base_url: ext.translator.openai_base_url.clone(),
        openai_model: ext.translator.openai_model.clone(),
        deepl_pro: ext.translator.deepl_pro,
        free_endpoint_url: base.free_endpoint_url,
        deepl_free_endpoint_url: base.deepl_free_endpoint_url,
        deepl_pro_endpoint_url: base.deepl_pro_endpoint_url,
    }
}

fn map_health(health: ProviderHealth) -> (ExtensionHealthState, Option<String>) {
    match health {
        ProviderHealth::Ready { detail } => (ExtensionHealthState::Ready, detail),
        ProviderHealth::Degraded { reason } => (ExtensionHealthState::Degraded, Some(reason)),
        ProviderHealth::Unavailable { reason } => (ExtensionHealthState::Unavailable, Some(reason)),
        ProviderHealth::Disabled => (ExtensionHealthState::Disabled, Some("Disabled".to_string())),
    }
}

fn normalize_provider_alias(provider_id: &str) -> &str {
    match provider_id.trim() {
        "file_search" | "files" | FILE_PROVIDER_ID => FILE_PROVIDER_ID,
        "smart_eval" | SMART_EVAL_PROVIDER_ID => SMART_EVAL_PROVIDER_ID,
        "quicklinks" | QUICKLINKS_PROVIDER_ID => QUICKLINKS_PROVIDER_ID,
        "shell" | QUICK_SHELL_PROVIDER_ID => QUICK_SHELL_PROVIDER_ID,
        "ssh" | SSH_HOSTS_PROVIDER_ID => SSH_HOSTS_PROVIDER_ID,
        "translator" | TRANSLATOR_PROVIDER_ID => TRANSLATOR_PROVIDER_ID,
        "system_actions" | "system" | SYSTEM_ACTIONS_PROVIDER_ID => SYSTEM_ACTIONS_PROVIDER_ID,
        "dev_utils" | DEV_UTILS_PROVIDER_ID => DEV_UTILS_PROVIDER_ID,
        "shortcuts" | SHORTCUT_CATALOG_PROVIDER_ID => SHORTCUT_CATALOG_PROVIDER_ID,
        other => other,
    }
}

fn normalize_action_id(
    canonical_provider_id: &str,
    mode: ExecuteMode,
    action_id: Option<&str>,
) -> String {
    let raw = action_id.map(str::trim).unwrap_or_default();
    if raw.is_empty() {
        if mode == ExecuteMode::CopyPlain {
            return match canonical_provider_id {
                FILE_PROVIDER_ID => ACTION_COPY_PATH.to_string(),
                QUICKLINKS_PROVIDER_ID => "copy_url".to_string(),
                QUICK_SHELL_PROVIDER_ID
                | SSH_HOSTS_PROVIDER_ID
                | TRANSLATOR_PROVIDER_ID
                | DEV_UTILS_PROVIDER_ID
                | SHORTCUT_CATALOG_PROVIDER_ID => "copy".to_string(),
                _ => String::new(),
            };
        }
        return String::new();
    }

    match canonical_provider_id {
        QUICK_SHELL_PROVIDER_ID => match raw {
            "open_terminal" => "run_terminal".to_string(),
            "run" => "run_inline".to_string(),
            other => other.to_string(),
        },
        QUICKLINKS_PROVIDER_ID => match raw {
            "open_url" => "open".to_string(),
            "copy" => "copy_url".to_string(),
            other => other.to_string(),
        },
        SSH_HOSTS_PROVIDER_ID => match raw {
            "open_terminal" => "connect".to_string(),
            other => other.to_string(),
        },
        _ => raw.to_string(),
    }
}

fn is_dev_utils_keyword(token: &str) -> bool {
    matches!(token, "uuid" | "b64" | "url" | "jwt" | "sha256" | "json" | "pw")
}

fn resolve_scope(
    raw_query: &str,
    explicit_scope: Option<&str>,
    ext: &ExtensionsSettings,
    external_providers: &[Arc<dyn SearchProvider>],
) -> Option<ResolvedScope> {
    if let Some(scope_raw) = explicit_scope.map(str::trim).filter(|s| !s.is_empty()) {
        return resolve_explicit_scope(scope_raw, raw_query.trim(), ext, external_providers);
    }
    resolve_prefix_scope(raw_query, ext, external_providers)
}

fn resolve_explicit_scope(
    scope: &str,
    scoped_query: &str,
    ext: &ExtensionsSettings,
    external_providers: &[Arc<dyn SearchProvider>],
) -> Option<ResolvedScope> {
    let lower = scope.to_ascii_lowercase();

    if ext.file_search.enabled
        && (lower == "file_search"
            || lower == FILE_PROVIDER_ID
            || lower == "file"
            || lower.eq_ignore_ascii_case(ext.file_search.trigger.trim()))
    {
        let trigger = ext.file_search.trigger.clone();
        return Some(ResolvedScope {
            badge: ScopeBadgeDto {
                id: "file_search".to_string(),
                trigger: trigger.clone(),
                label: "Files".to_string(),
                tone: PastelTone::Teal,
            },
            target_provider_id: FILE_PROVIDER_ID.to_string(),
            provider_scope_token: trigger,
            scoped_query: scoped_query.to_string(),
            exclusive: true,
        });
    }

    if ext.translator.enabled
        && (lower == "translator"
            || lower == TRANSLATOR_PROVIDER_ID
            || lower == "fy"
            || lower.eq_ignore_ascii_case(ext.translator.trigger.trim()))
    {
        let trigger = ext.translator.trigger.clone();
        return Some(ResolvedScope {
            badge: ScopeBadgeDto {
                id: "translator".to_string(),
                trigger: trigger.clone(),
                label: "Translate".to_string(),
                tone: PastelTone::Lilac,
            },
            target_provider_id: TRANSLATOR_PROVIDER_ID.to_string(),
            provider_scope_token: trigger,
            scoped_query: scoped_query.to_string(),
            exclusive: true,
        });
    }

    if ext.shell.enabled
        && (lower == "shell"
            || lower == QUICK_SHELL_PROVIDER_ID
            || lower == "$"
            || lower.eq_ignore_ascii_case(ext.shell.trigger.trim()))
    {
        let trigger = ext.shell.trigger.clone();
        return Some(ResolvedScope {
            badge: ScopeBadgeDto {
                id: "shell".to_string(),
                trigger: trigger.clone(),
                label: "Shell".to_string(),
                tone: PastelTone::Peach,
            },
            target_provider_id: QUICK_SHELL_PROVIDER_ID.to_string(),
            provider_scope_token: trigger,
            scoped_query: scoped_query.to_string(),
            exclusive: true,
        });
    }

    if ext.shell.ssh_enabled && (lower == "ssh" || lower == SSH_HOSTS_PROVIDER_ID) {
        return Some(ResolvedScope {
            badge: ScopeBadgeDto {
                id: "ssh".to_string(),
                trigger: "ssh".to_string(),
                label: "SSH".to_string(),
                tone: PastelTone::Sky,
            },
            target_provider_id: SSH_HOSTS_PROVIDER_ID.to_string(),
            provider_scope_token: "ssh".to_string(),
            scoped_query: scoped_query.to_string(),
            exclusive: true,
        });
    }

    if ext.quicklinks.enabled
        && let Some(kw) = lower.strip_prefix("quicklink:")
        && let Some(ql) = ext
            .quicklinks
            .items
            .iter()
            .find(|item| item.keyword.eq_ignore_ascii_case(kw))
    {
        return Some(ResolvedScope {
            badge: ScopeBadgeDto {
                id: format!("quicklink:{}", ql.keyword),
                trigger: ql.keyword.clone(),
                label: ql.title.clone(),
                tone: PastelTone::Sky,
            },
            target_provider_id: QUICKLINKS_PROVIDER_ID.to_string(),
            provider_scope_token: ql.keyword.clone(),
            scoped_query: scoped_query.to_string(),
            exclusive: true,
        });
    }

    if ext.dev_utils_enabled {
        let dev_kw = lower
            .strip_prefix("dev_utils:")
            .or_else(|| is_dev_utils_keyword(&lower).then_some(lower.as_str()));
        if let Some(kw) = dev_kw
            && is_dev_utils_keyword(kw)
        {
            return Some(ResolvedScope {
                badge: ScopeBadgeDto {
                    id: format!("dev_utils:{kw}"),
                    trigger: kw.to_string(),
                    label: kw.to_ascii_uppercase(),
                    tone: PastelTone::Teal,
                },
                target_provider_id: DEV_UTILS_PROVIDER_ID.to_string(),
                provider_scope_token: kw.to_string(),
                scoped_query: scoped_query.to_string(),
                exclusive: true,
            });
        }
        if lower == "dev_utils" || lower == DEV_UTILS_PROVIDER_ID {
            let (kw, rest) = match scoped_query.split_once(char::is_whitespace) {
                Some((k, r)) => (k.to_ascii_lowercase(), r.trim().to_string()),
                None => (scoped_query.to_ascii_lowercase(), String::new()),
            };
            if is_dev_utils_keyword(&kw) {
                return Some(ResolvedScope {
                    badge: ScopeBadgeDto {
                        id: format!("dev_utils:{kw}"),
                        trigger: kw.clone(),
                        label: kw.to_ascii_uppercase(),
                        tone: PastelTone::Teal,
                    },
                    target_provider_id: DEV_UTILS_PROVIDER_ID.to_string(),
                    provider_scope_token: kw,
                    scoped_query: rest,
                    exclusive: true,
                });
            }
        }
    }

    for plugin in external_providers {
        let manifest = plugin.manifest();
        if manifest.id.eq_ignore_ascii_case(scope) {
            let first_prefix = first_prefix_trigger(&manifest.triggers)
                .unwrap_or_else(|| manifest.id.clone());
            return Some(ResolvedScope {
                badge: ScopeBadgeDto {
                    id: manifest.id.clone(),
                    trigger: first_prefix.clone(),
                    label: manifest.name.clone(),
                    tone: PastelTone::Lilac,
                },
                target_provider_id: manifest.id.clone(),
                provider_scope_token: first_prefix,
                scoped_query: scoped_query.to_string(),
                exclusive: true,
            });
        }
        if let Some(matched_prefix) = matching_prefix_trigger(&manifest.triggers, &lower) {
            return Some(ResolvedScope {
                badge: ScopeBadgeDto {
                    id: manifest.id.clone(),
                    trigger: matched_prefix.clone(),
                    label: manifest.name.clone(),
                    tone: PastelTone::Lilac,
                },
                target_provider_id: manifest.id.clone(),
                provider_scope_token: matched_prefix,
                scoped_query: scoped_query.to_string(),
                exclusive: true,
            });
        }
    }

    None
}

fn resolve_prefix_scope(
    raw_query: &str,
    ext: &ExtensionsSettings,
    external_providers: &[Arc<dyn SearchProvider>],
) -> Option<ResolvedScope> {
    let trimmed_start = raw_query.trim_start();
    if trimmed_start.is_empty() {
        return None;
    }

    // 1. Explicit `<prefix><whitespace><rest>` triggers (including trailing space like `"f "`).
    if let Some((trigger_raw, rest_raw)) = trimmed_start.split_once(char::is_whitespace) {
        let token = trigger_raw.to_ascii_lowercase();
        let rest = rest_raw.trim().to_string();

        if ext.file_search.enabled
            && (token == ext.file_search.trigger.trim().to_ascii_lowercase() || token == "file")
        {
            return Some(ResolvedScope {
                badge: ScopeBadgeDto {
                    id: "file_search".to_string(),
                    trigger: trigger_raw.to_string(),
                    label: "Files".to_string(),
                    tone: PastelTone::Teal,
                },
                target_provider_id: FILE_PROVIDER_ID.to_string(),
                provider_scope_token: trigger_raw.to_string(),
                scoped_query: rest,
                exclusive: true,
            });
        }

        if ext.translator.enabled
            && (token == ext.translator.trigger.trim().to_ascii_lowercase() || token == "fy")
        {
            return Some(ResolvedScope {
                badge: ScopeBadgeDto {
                    id: "translator".to_string(),
                    trigger: trigger_raw.to_string(),
                    label: "Translate".to_string(),
                    tone: PastelTone::Lilac,
                },
                target_provider_id: TRANSLATOR_PROVIDER_ID.to_string(),
                provider_scope_token: trigger_raw.to_string(),
                scoped_query: rest,
                exclusive: true,
            });
        }

        if ext.shell.enabled
            && (token == ext.shell.trigger.trim().to_ascii_lowercase() || token == "$")
        {
            return Some(ResolvedScope {
                badge: ScopeBadgeDto {
                    id: "shell".to_string(),
                    trigger: trigger_raw.to_string(),
                    label: "Shell".to_string(),
                    tone: PastelTone::Peach,
                },
                target_provider_id: QUICK_SHELL_PROVIDER_ID.to_string(),
                provider_scope_token: trigger_raw.to_string(),
                scoped_query: rest,
                exclusive: true,
            });
        }

        if ext.shell.ssh_enabled && token == "ssh" {
            return Some(ResolvedScope {
                badge: ScopeBadgeDto {
                    id: "ssh".to_string(),
                    trigger: "ssh".to_string(),
                    label: "SSH".to_string(),
                    tone: PastelTone::Sky,
                },
                target_provider_id: SSH_HOSTS_PROVIDER_ID.to_string(),
                provider_scope_token: "ssh".to_string(),
                scoped_query: rest,
                exclusive: true,
            });
        }

        if ext.dev_utils_enabled && is_dev_utils_keyword(&token) {
            return Some(ResolvedScope {
                badge: ScopeBadgeDto {
                    id: format!("dev_utils:{token}"),
                    trigger: token.clone(),
                    label: token.to_ascii_uppercase(),
                    tone: PastelTone::Teal,
                },
                target_provider_id: DEV_UTILS_PROVIDER_ID.to_string(),
                provider_scope_token: token,
                scoped_query: rest,
                exclusive: true,
            });
        }

        if ext.quicklinks.enabled
            && let Some(ql) = ext
                .quicklinks
                .items
                .iter()
                .find(|item| item.keyword.eq_ignore_ascii_case(&token))
        {
            return Some(ResolvedScope {
                badge: ScopeBadgeDto {
                    id: format!("quicklink:{}", ql.keyword),
                    trigger: ql.keyword.clone(),
                    label: ql.title.clone(),
                    tone: PastelTone::Sky,
                },
                target_provider_id: QUICKLINKS_PROVIDER_ID.to_string(),
                provider_scope_token: ql.keyword.clone(),
                scoped_query: rest,
                exclusive: true,
            });
        }

        for plugin in external_providers {
            let manifest = plugin.manifest();
            if let Some(matched_prefix) = matching_prefix_trigger(&manifest.triggers, &token) {
                return Some(ResolvedScope {
                    badge: ScopeBadgeDto {
                        id: manifest.id.clone(),
                        trigger: matched_prefix.clone(),
                        label: manifest.name.clone(),
                        tone: PastelTone::Lilac,
                    },
                    target_provider_id: manifest.id.clone(),
                    provider_scope_token: matched_prefix,
                    scoped_query: rest,
                    exclusive: true,
                });
            }
        }

        return None;
    }

    // 2. Zero-argument / punctuation shorthand triggers without whitespace.
    let trimmed = trimmed_start.trim();
    let lower = trimmed.to_ascii_lowercase();

    if ext.shell.enabled {
        let shell_trig = ext.shell.trigger.trim();
        let is_punct_trigger =
            !shell_trig.is_empty() && shell_trig.chars().all(|c| !c.is_alphanumeric());
        if is_punct_trigger && let Some(rest) = trimmed.strip_prefix(shell_trig) {
            return Some(ResolvedScope {
                badge: ScopeBadgeDto {
                    id: "shell".to_string(),
                    trigger: shell_trig.to_string(),
                    label: "Shell".to_string(),
                    tone: PastelTone::Peach,
                },
                target_provider_id: QUICK_SHELL_PROVIDER_ID.to_string(),
                provider_scope_token: shell_trig.to_string(),
                scoped_query: rest.trim().to_string(),
                exclusive: true,
            });
        }
        if trimmed == "$" {
            return Some(ResolvedScope {
                badge: ScopeBadgeDto {
                    id: "shell".to_string(),
                    trigger: "$".to_string(),
                    label: "Shell".to_string(),
                    tone: PastelTone::Peach,
                },
                target_provider_id: QUICK_SHELL_PROVIDER_ID.to_string(),
                provider_scope_token: "$".to_string(),
                scoped_query: String::new(),
                exclusive: true,
            });
        }
    }

    if ext.shell.ssh_enabled && lower == "ssh" {
        return Some(ResolvedScope {
            badge: ScopeBadgeDto {
                id: "ssh".to_string(),
                trigger: "ssh".to_string(),
                label: "SSH".to_string(),
                tone: PastelTone::Sky,
            },
            target_provider_id: SSH_HOSTS_PROVIDER_ID.to_string(),
            provider_scope_token: "ssh".to_string(),
            scoped_query: String::new(),
            exclusive: true,
        });
    }

    if ext.dev_utils_enabled && is_dev_utils_keyword(&lower) {
        return Some(ResolvedScope {
            badge: ScopeBadgeDto {
                id: format!("dev_utils:{lower}"),
                trigger: lower.clone(),
                label: lower.to_ascii_uppercase(),
                tone: PastelTone::Teal,
            },
            target_provider_id: DEV_UTILS_PROVIDER_ID.to_string(),
            provider_scope_token: lower,
            scoped_query: String::new(),
            exclusive: true,
        });
    }

    None
}

fn first_prefix_trigger(rules: &[TriggerRule]) -> Option<String> {
    rules.iter().find_map(|rule| match rule {
        TriggerRule::Prefix(prefixes) => prefixes.first().cloned(),
        TriggerRule::IntentMatcher | TriggerRule::Ambient { .. } => None,
    })
}

fn matching_prefix_trigger(rules: &[TriggerRule], token_lower: &str) -> Option<String> {
    rules.iter().find_map(|rule| match rule {
        TriggerRule::Prefix(prefixes) => prefixes
            .iter()
            .find(|p| p.trim().eq_ignore_ascii_case(token_lower))
            .cloned(),
        TriggerRule::IntentMatcher | TriggerRule::Ambient { .. } => None,
    })
}

struct ShortcutEntrySpec {
    id: String,
    shortcut_key: Option<String>,
    title: String,
    subtitle: String,
    trigger: String,
    aliases: Vec<String>,
    replace_query: Option<String>,
    source_label: String,
    source_kind: &'static str,
    icon_name: &'static str,
    tone: PastelTone,
    examples: Vec<String>,
    detail_note: String,
    keywords: Vec<String>,
    base_score: u32,
}

fn build_shortcut_catalog(
    ext: &ExtensionsSettings,
    external_plugins: &[ExternalPluginSummary],
) -> Vec<ShortcutEntrySpec> {
    let mut entries = Vec::new();

    if ext.file_search.enabled {
        let trig = ext.file_search.trigger.trim();
        let trig = if trig.is_empty() { "f" } else { trig };
        let mut aliases = Vec::new();
        if !trig.eq_ignore_ascii_case("file") {
            aliases.push("file".to_string());
        }
        entries.push(ShortcutEntrySpec {
            id: "shortcut:file_search".to_string(),
            shortcut_key: Some("fileSearch".to_string()),
            title: "File Search".to_string(),
            subtitle: format!("Type `{trig} <name>` or `file <name>` to search local files"),
            trigger: format!("{trig} "),
            aliases,
            replace_query: Some(format!("{trig} ")),
            source_label: "Built-in".to_string(),
            source_kind: "builtin",
            icon_name: "folder",
            tone: PastelTone::Teal,
            examples: vec![
                format!("{trig} report"),
                format!("{trig} DESIGN.md"),
                "file Cargo.toml".to_string(),
            ],
            detail_note: "Searches local files via Everything IPC (Windows) or Spotlight (macOS) with zero RAM index.".to_string(),
            keywords: vec![
                trig.to_string(),
                "file".to_string(),
                "files".to_string(),
                "folder".to_string(),
                "everything".to_string(),
                "spotlight".to_string(),
                "\u{6587}\u{4EF6}".to_string(),
                "\u{6587}\u{4EF6}\u{641C}\u{7D22}".to_string(),
                "\u{641C}\u{7D22}\u{6587}\u{4EF6}".to_string(),
            ],
            base_score: 980,
        });
    }

    if ext.translator.enabled {
        let trig = ext.translator.trigger.trim();
        let trig = if trig.is_empty() { "tr" } else { trig };
        let mut aliases = Vec::new();
        if !trig.eq_ignore_ascii_case("fy") {
            aliases.push("fy".to_string());
        }
        entries.push(ShortcutEntrySpec {
            id: "shortcut:translator".to_string(),
            shortcut_key: Some("translator".to_string()),
            title: "Translator".to_string(),
            subtitle: format!("Type `{trig} <text>` or `fy <text>` (supports `->ja`, `en:fr`)"),
            trigger: format!("{trig} "),
            aliases,
            replace_query: Some(format!("{trig} ")),
            source_label: "Built-in".to_string(),
            source_kind: "builtin",
            icon_name: "languages",
            tone: PastelTone::Lilac,
            examples: vec![
                format!("{trig} hello world"),
                format!("{trig} ->ja good morning"),
                "fy en:zh-CN warm paper".to_string(),
            ],
            detail_note: "Privacy-first prefix-only translation with 7-day local SQLite cache.".to_string(),
            keywords: vec![
                trig.to_string(),
                "fy".to_string(),
                "translate".to_string(),
                "translator".to_string(),
                "language".to_string(),
                "deepl".to_string(),
                "\u{7FFB}\u{8BD1}".to_string(),
                "\u{8BED}\u{8A00}".to_string(),
            ],
            base_score: 970,
        });
    }

    if ext.shell.enabled {
        let trig = ext.shell.trigger.trim();
        let trig = if trig.is_empty() { ">" } else { trig };
        let mut aliases = Vec::new();
        if trig != "$" {
            aliases.push("$".to_string());
        }
        entries.push(ShortcutEntrySpec {
            id: "shortcut:shell".to_string(),
            shortcut_key: Some("shell".to_string()),
            title: "Quick Shell".to_string(),
            subtitle: format!("Type `{trig} <command>` or `$ <command>` and press Enter to run"),
            trigger: format!("{trig} "),
            aliases,
            replace_query: Some(format!("{trig} ")),
            source_label: "Built-in".to_string(),
            source_kind: "builtin",
            icon_name: "terminal",
            tone: PastelTone::Peach,
            examples: vec![
                format!("{trig} git status"),
                "$ uname -a".to_string(),
                format!("{trig} cargo test"),
            ],
            detail_note: "Runs on submit only with bounded inline streaming output and destructive command guards.".to_string(),
            keywords: vec![
                trig.to_string(),
                "$".to_string(),
                "shell".to_string(),
                "terminal".to_string(),
                "cmd".to_string(),
                "command".to_string(),
                "pwsh".to_string(),
                "bash".to_string(),
                "\u{7EC8}\u{7AEF}".to_string(),
                "\u{547D}\u{4EE4}\u{884C}".to_string(),
                "\u{811A}\u{672C}".to_string(),
            ],
            base_score: 960,
        });
    }

    if ext.shell.ssh_enabled {
        entries.push(ShortcutEntrySpec {
            id: "shortcut:ssh".to_string(),
            shortcut_key: Some("ssh".to_string()),
            title: "SSH Hosts".to_string(),
            subtitle: "Type `ssh <host>` to connect saved ~/.ssh/config hosts".to_string(),
            trigger: "ssh ".to_string(),
            aliases: Vec::new(),
            replace_query: Some("ssh ".to_string()),
            source_label: "Built-in".to_string(),
            source_kind: "builtin",
            icon_name: "server",
            tone: PastelTone::Sky,
            examples: vec!["ssh ".to_string(), "ssh prod".to_string()],
            detail_note: "Lazily parses ~/.ssh/config and opens the selected host in your external terminal.".to_string(),
            keywords: vec![
                "ssh".to_string(),
                "host".to_string(),
                "server".to_string(),
                "remote".to_string(),
                "\u{4E3B}\u{673A}".to_string(),
                "\u{670D}\u{52A1}\u{5668}".to_string(),
                "\u{8FDC}\u{7A0B}".to_string(),
            ],
            base_score: 950,
        });
    }

    if ext.smart_eval.enabled {
        let target = if ext.smart_eval.default_currency.trim().is_empty() {
            "CNY"
        } else {
            ext.smart_eval.default_currency.trim()
        };
        let sample_fx = if target.eq_ignore_ascii_case("USD") {
            "100 USD to CNY".to_string()
        } else {
            format!("100 USD to {target}")
        };
        entries.push(ShortcutEntrySpec {
            id: "shortcut:smart_eval:currency".to_string(),
            shortcut_key: Some("smartEvalCurrency".to_string()),
            title: "Currency Converter".to_string(),
            subtitle: "Try 3600 TRY, 100 AUD, $49.99, or 500 jpy for live FX rates".to_string(),
            trigger: "100 USD".to_string(),
            aliases: vec!["TRY / AUD / EUR".to_string(), "$ / JPY / CNY".to_string()],
            replace_query: Some(sample_fx),
            source_label: "Smart Eval".to_string(),
            source_kind: "builtin",
            icon_name: "currency",
            tone: PastelTone::Butter,
            examples: vec![
                "3600 TRY".to_string(),
                "100 AUD".to_string(),
                "$49.99 to cny".to_string(),
                "500 jpy".to_string(),
            ],
            detail_note: format!(
                "Converts 36+ currencies offline-first with 12h live rate cache. Default target: {target}. Supports ISO-4217 codes (TRY, AUD, USD, CNY, EUR, JPY), symbols, and localized currency names."
            ),
            keywords: vec![
                "currency".to_string(),
                "fx".to_string(),
                "exchange".to_string(),
                "rate".to_string(),
                "usd".to_string(),
                "cny".to_string(),
                "rmb".to_string(),
                "eur".to_string(),
                "jpy".to_string(),
                "gbp".to_string(),
                "aud".to_string(),
                "try".to_string(),
                "\u{6C47}\u{7387}".to_string(),
                "\u{8D27}\u{5E01}".to_string(),
                "\u{91CC}\u{62C9}".to_string(),
                "\u{571F}\u{8033}\u{5176}\u{91CC}\u{62C9}".to_string(),
                "\u{6FB3}\u{5143}".to_string(),
                "\u{6FB3}\u{5E01}".to_string(),
                "\u{7F8E}\u{5143}".to_string(),
                "\u{65E5}\u{5143}".to_string(),
                "\u{6B27}\u{5143}".to_string(),
                "\u{4EBA}\u{6C11}\u{5E01}".to_string(),
            ],
            base_score: 940,
        });

        entries.push(ShortcutEntrySpec {
            id: "shortcut:smart_eval:tools".to_string(),
            shortcut_key: Some("smartEvalTools".to_string()),
            title: "Units, Color, Radix & Time".to_string(),
            subtitle: "Try `512 mb to gib`, `#cf4529`, `0xff`, `now`, or `48 * 12`".to_string(),
            trigger: "#hex / now".to_string(),
            aliases: vec!["10 gb to mib".to_string(), "0xff".to_string()],
            replace_query: Some("512 MB to GiB".to_string()),
            source_label: "Smart Eval".to_string(),
            source_kind: "builtin",
            icon_name: "calculator",
            tone: PastelTone::Butter,
            examples: vec![
                "512 MB to GiB".to_string(),
                "24px to rem".to_string(),
                "#cf4529".to_string(),
                "0xff".to_string(),
                "now".to_string(),
            ],
            detail_note: "Instant offline unit conversions (data, length, weight, temp, CSS), color swatch previews, radix bases, and Unix/ISO timestamps.".to_string(),
            keywords: vec![
                "unit".to_string(),
                "units".to_string(),
                "calc".to_string(),
                "calculator".to_string(),
                "color".to_string(),
                "hex".to_string(),
                "rgb".to_string(),
                "radix".to_string(),
                "0x".to_string(),
                "now".to_string(),
                "utc".to_string(),
                "timestamp".to_string(),
                "\u{5355}\u{4F4D}".to_string(),
                "\u{6362}\u{7B97}".to_string(),
                "\u{8BA1}\u{7B97}".to_string(),
                "\u{989C}\u{8272}".to_string(),
                "\u{8272}\u{677F}".to_string(),
                "\u{65F6}\u{95F4}\u{6233}".to_string(),
                "\u{8FDB}\u{5236}".to_string(),
            ],
            base_score: 930,
        });
    }

    if ext.dev_utils_enabled {
        struct DevShortcutSpec {
            kw: &'static str,
            skey: &'static str,
            title: &'static str,
            subtitle: &'static str,
            trig: &'static str,
            replace: &'static str,
            tone: PastelTone,
            examples: &'static [&'static str],
            extra_kws: &'static [&'static str],
        }

        let dev_specs: &[DevShortcutSpec] = &[
            DevShortcutSpec {
                kw: "uuid",
                skey: "devUuid",
                title: "UUID Generator",
                subtitle: "Type `uuid` to generate random UUID v4 and time-ordered UUID v7",
                trig: "uuid",
                replace: "uuid",
                tone: PastelTone::Teal,
                examples: &["uuid"],
                extra_kws: &["uuid", "guid", "v4", "v7", "id", "\u{751F}\u{6210}"],
            },
            DevShortcutSpec {
                kw: "pw",
                skey: "devPassword",
                title: "Password Generator",
                subtitle: "Type `pw [length]` for a concealed CSPRNG password (excluded from history)",
                trig: "pw",
                replace: "pw",
                tone: PastelTone::Rose,
                examples: &["pw", "pw 24"],
                extra_kws: &[
                    "pw",
                    "password",
                    "secret",
                    "pass",
                    "csprng",
                    "\u{5BC6}\u{7801}",
                    "\u{5B89}\u{5168}\u{5BC6}\u{7801}",
                ],
            },
            DevShortcutSpec {
                kw: "b64",
                skey: "devBase64",
                title: "Base64 Encode / Decode",
                subtitle: "Type `b64 [text]` (defaults to latest clipboard text when omitted)",
                trig: "b64",
                replace: "b64 ",
                tone: PastelTone::Teal,
                examples: &["b64 hello", "b64"],
                extra_kws: &["b64", "base64", "encode", "decode", "\u{7F16}\u{7801}", "\u{89E3}\u{7801}"],
            },
            DevShortcutSpec {
                kw: "url",
                skey: "devUrl",
                title: "URL Encode / Decode",
                subtitle: "Type `url [text]` (defaults to latest clipboard text when omitted)",
                trig: "url",
                replace: "url ",
                tone: PastelTone::Sky,
                examples: &["url hello world", "url"],
                extra_kws: &["url", "uri", "percent", "encode", "decode", "\u{94FE}\u{63A5}", "\u{7F16}\u{7801}"],
            },
            DevShortcutSpec {
                kw: "jwt",
                skey: "devJwt",
                title: "JWT Inspector (Offline)",
                subtitle: "Type `jwt [token]` to decode JWT header, payload, and exp offline",
                trig: "jwt",
                replace: "jwt",
                tone: PastelTone::Lilac,
                examples: &["jwt", "jwt eyJ..."],
                extra_kws: &["jwt", "token", "decode", "claims", "\u{4EE4}\u{724C}", "\u{89E3}\u{6790}"],
            },
            DevShortcutSpec {
                kw: "sha256",
                skey: "devSha256",
                title: "SHA-256 Hash",
                subtitle: "Type `sha256 [text]` to compute hex digest offline",
                trig: "sha256",
                replace: "sha256 ",
                tone: PastelTone::Lilac,
                examples: &["sha256 hello", "sha256"],
                extra_kws: &["sha256", "hash", "digest", "checksum", "\u{54C8}\u{5E0C}", "\u{6458}\u{8981}"],
            },
            DevShortcutSpec {
                kw: "json",
                skey: "devJson",
                title: "JSON Format & Minify",
                subtitle: "Type `json [payload]` to pretty-print or minify JSON offline",
                trig: "json",
                replace: "json",
                tone: PastelTone::Sage,
                examples: &["json", "json {\"a\":1}"],
                extra_kws: &["json", "format", "pretty", "minify", "\u{683C}\u{5F0F}\u{5316}"],
            },
        ];

        for (idx, item) in dev_specs.iter().enumerate() {
            let mut keywords: Vec<String> =
                item.extra_kws.iter().map(|s| (*s).to_string()).collect();
            keywords.push("dev".to_string());
            keywords.push("utils".to_string());
            keywords.push("\u{5F00}\u{53D1}\u{8005}".to_string());
            entries.push(ShortcutEntrySpec {
                id: format!("shortcut:dev:{}", item.kw),
                shortcut_key: Some(item.skey.to_string()),
                title: item.title.to_string(),
                subtitle: item.subtitle.to_string(),
                trigger: item.trig.to_string(),
                aliases: Vec::new(),
                replace_query: Some(item.replace.to_string()),
                source_label: "Dev Utils".to_string(),
                source_kind: "dev",
                icon_name: "code",
                tone: item.tone,
                examples: item.examples.iter().map(|s| (*s).to_string()).collect(),
                detail_note: "100% offline utility. When no argument is provided, text tools automatically inspect your latest clipboard entry.".to_string(),
                keywords,
                base_score: 880u32.saturating_sub(idx as u32 * 5),
            });
        }
    }

    if ext.system_actions_enabled {
        entries.push(ShortcutEntrySpec {
            id: "shortcut:system_actions".to_string(),
            shortcut_key: Some("systemActions".to_string()),
            title: "System Actions".to_string(),
            subtitle: "Type `lock`, `sleep`, `trash`, `dark`, `lan ip`, or `restart`".to_string(),
            trigger: "lock / ip".to_string(),
            aliases: vec![
                "sleep".to_string(),
                "trash".to_string(),
                "lan ip".to_string(),
                "restart".to_string(),
            ],
            replace_query: Some("lock".to_string()),
            source_label: "System".to_string(),
            source_kind: "system",
            icon_name: "power",
            tone: PastelTone::Gray,
            examples: vec![
                "lock".to_string(),
                "sleep".to_string(),
                "empty trash".to_string(),
                "copy lan ip".to_string(),
                "toggle appearance".to_string(),
                "restart".to_string(),
            ],
            detail_note: "Built-in OS actions triggered by ambient keywords in the All tab (Empty Trash requires confirmation).".to_string(),
            keywords: vec![
                "system".to_string(),
                "lock".to_string(),
                "sleep".to_string(),
                "trash".to_string(),
                "recycle".to_string(),
                "ip".to_string(),
                "lan".to_string(),
                "dark".to_string(),
                "light".to_string(),
                "appearance".to_string(),
                "restart".to_string(),
                "explorer".to_string(),
                "finder".to_string(),
                "\u{7CFB}\u{7EDF}".to_string(),
                "\u{9501}\u{5C4F}".to_string(),
                "\u{4F11}\u{7720}".to_string(),
                "\u{56DE}\u{6536}\u{7AD9}".to_string(),
                "\u{5E9F}\u{7EB8}\u{7BD3}".to_string(),
                "\u{91CD}\u{542F}".to_string(),
            ],
            base_score: 840,
        });
    }

    if ext.quicklinks.enabled {
        for (idx, ql) in ext.quicklinks.items.iter().enumerate() {
            let kw = ql.keyword.trim();
            if kw.is_empty() {
                continue;
            }
            entries.push(ShortcutEntrySpec {
                id: format!("shortcut:quicklink:{kw}"),
                shortcut_key: None,
                title: ql.title.clone(),
                subtitle: format!("Type `{kw} <query>` -> {}", ql.url_template),
                trigger: format!("{kw} "),
                aliases: Vec::new(),
                replace_query: Some(format!("{kw} ")),
                source_label: "Quicklink".to_string(),
                source_kind: "quicklink",
                icon_name: "globe",
                tone: PastelTone::Sky,
                examples: vec![format!("{kw} rust"), format!("{kw} tauri")],
                detail_note: format!("Web Quicklink template:\n{}", ql.url_template),
                keywords: vec![
                    kw.to_string(),
                    ql.title.clone(),
                    ql.url_template.clone(),
                    "quicklink".to_string(),
                    "web".to_string(),
                    "search".to_string(),
                    "\u{7F51}\u{9875}".to_string(),
                    "\u{5FEB}\u{6377}\u{641C}\u{7D22}".to_string(),
                ],
                base_score: 790u32.saturating_sub(idx as u32 * 4),
            });
        }
    }

    for (idx, plugin) in external_plugins.iter().filter(|p| p.enabled).enumerate() {
        let mut prefixes: Vec<String> = Vec::new();
        for rule in &plugin.triggers {
            if let TriggerRule::Prefix(list) = rule {
                for p in list {
                    let trimmed = p.trim();
                    if !trimmed.is_empty() && !prefixes.iter().any(|existing| existing == trimmed) {
                        prefixes.push(trimmed.to_string());
                    }
                }
            }
        }

        let (trigger, aliases, replace_query, examples) = if let Some(first) = prefixes.first() {
            let rest = prefixes.iter().skip(1).cloned().collect::<Vec<_>>();
            (
                format!("{first} "),
                rest,
                Some(format!("{first} ")),
                vec![format!("{first} <query>")],
            )
        } else {
            let label = plugin
                .trigger_labels
                .first()
                .cloned()
                .unwrap_or_else(|| "auto".to_string());
            (label, Vec::new(), None, Vec::new())
        };

        let mut keywords = vec![
            plugin.name.clone(),
            plugin.id.clone(),
            plugin.description.clone(),
            "plugin".to_string(),
            "extension".to_string(),
            "\u{63D2}\u{4EF6}".to_string(),
            "\u{6269}\u{5C55}".to_string(),
        ];
        keywords.extend(plugin.trigger_labels.iter().cloned());
        keywords.extend(prefixes.iter().cloned());

        entries.push(ShortcutEntrySpec {
            id: format!("shortcut:plugin:{}", plugin.id),
            shortcut_key: None,
            title: plugin.name.clone(),
            subtitle: if plugin.description.trim().is_empty() {
                format!("External plugin v{}", plugin.version)
            } else {
                plugin.description.clone()
            },
            trigger,
            aliases,
            replace_query,
            source_label: "Plugin".to_string(),
            source_kind: "plugin",
            icon_name: "puzzle",
            tone: PastelTone::Lilac,
            examples,
            detail_note: format!(
                "External Tier 2 plugin ({} v{}). Spawns lazily on trigger and reaps when idle.",
                plugin.id, plugin.version
            ),
            keywords,
            base_score: 740u32.saturating_sub(idx as u32 * 4),
        });
    }

    entries
}

fn count_shortcut_commands(
    ext: &ExtensionsSettings,
    external_plugins: &[ExternalPluginSummary],
) -> usize {
    build_shortcut_catalog(ext, external_plugins).len()
}

fn search_shortcut_commands(
    ext: &ExtensionsSettings,
    external_plugins: &[ExternalPluginSummary],
    query: &str,
    limit: usize,
) -> Vec<ProviderResultItem> {
    let entries = build_shortcut_catalog(ext, external_plugins);
    let mut results = Vec::new();

    for spec in entries {
        let (score, match_indices) = if query.is_empty() {
            (spec.base_score, Vec::new())
        } else {
            let title_match = fuzzy_score_text(query, &spec.title);
            let trigger_match = fuzzy_score_text(query, spec.trigger.trim());
            let sub_match = fuzzy_score_text(query, &spec.subtitle);
            let kw_match = spec
                .keywords
                .iter()
                .filter_map(|kw| fuzzy_score_text(query, kw).map(|(s, _)| s))
                .max();
            let exact_trigger = spec.trigger.trim().eq_ignore_ascii_case(query)
                || spec.aliases.iter().any(|a| a.eq_ignore_ascii_case(query));

            let best_score = [
                exact_trigger.then_some(1200u32),
                trigger_match.as_ref().map(|(s, _)| s.saturating_add(160)),
                title_match.as_ref().map(|(s, _)| s.saturating_add(120)),
                kw_match.map(|s| s.saturating_add(80)),
                sub_match.as_ref().map(|(s, _)| s.saturating_add(20)),
            ]
            .into_iter()
            .flatten()
            .max();

            let Some(score) = best_score else {
                continue;
            };
            let indices = title_match.map(|(_, idx)| idx).unwrap_or_default();
            (score, indices)
        };

        let mut detail_lines = Vec::new();
        detail_lines.push(format!("Trigger: {}", spec.trigger.trim()));
        if !spec.aliases.is_empty() {
            detail_lines.push(format!("Aliases: {}", spec.aliases.join(", ")));
        }
        if !spec.examples.is_empty() {
            detail_lines.push(String::new());
            detail_lines.push("Examples:".to_string());
            for ex in &spec.examples {
                detail_lines.push(format!("  {ex}"));
            }
        }
        if !spec.detail_note.is_empty() {
            detail_lines.push(String::new());
            detail_lines.push(spec.detail_note.clone());
        }

        let trigger_copy = spec
            .replace_query
            .clone()
            .unwrap_or_else(|| spec.trigger.clone());

        let mut detail_badges = vec![
            PaletteBadge {
                label: spec.trigger.trim().to_string(),
                tone: spec.tone,
            },
            PaletteBadge {
                label: spec.source_label.clone(),
                tone: PastelTone::Sand,
            },
        ];
        for alias in spec.aliases.iter().take(2) {
            detail_badges.push(PaletteBadge {
                label: alias.clone(),
                tone: PastelTone::Gray,
            });
        }

        let default_label = if spec.replace_query.is_some() {
            "Use Command"
        } else {
            "Configure Extension"
        };

        results.push(ProviderResultItem {
            id: spec.id,
            provider_id: SHORTCUT_CATALOG_PROVIDER_ID.to_string(),
            title: spec.title.clone(),
            subtitle: spec.subtitle.clone(),
            category: ProviderCategory::Command,
            badge: Some(PaletteBadge {
                label: spec.source_label,
                tone: spec.tone,
            }),
            score,
            match_indices,
            icon: Some(IconRef::Builtin {
                name: spec.icon_name.to_string(),
                tone: Some(spec.tone),
            }),
            actions: vec![
                PaletteAction {
                    id: "apply".to_string(),
                    label: default_label.to_string(),
                    shortcut_hint: Some("Enter".to_string()),
                    is_default: true,
                    risk: RiskLevel::Normal,
                },
                PaletteAction {
                    id: "open_settings".to_string(),
                    label: "Configure".to_string(),
                    shortcut_hint: Some("Shift+Enter".to_string()),
                    is_default: false,
                    risk: RiskLevel::Normal,
                },
                PaletteAction {
                    id: "copy".to_string(),
                    label: "Copy Trigger".to_string(),
                    shortcut_hint: Some("Cmd+C".to_string()),
                    is_default: false,
                    risk: RiskLevel::Normal,
                },
            ],
            preview: Some(DetailView::RichText {
                title: spec.title,
                subtitle: Some(spec.subtitle),
                body: detail_lines.join("\n"),
                mono: true,
                badges: detail_badges,
            }),
            payload: Some(serde_json::json!({
                "shortcutKey": spec.shortcut_key,
                "trigger": spec.trigger.trim(),
                "aliases": spec.aliases,
                "examples": spec.examples,
                "replaceQuery": spec.replace_query,
                "triggerCopy": trigger_copy.trim(),
                "sourceKind": spec.source_kind,
            })),
            highlight_card: false,
            risk: RiskLevel::Normal,
        });
    }

    results.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
    });
    if limit > 0 && results.len() > limit {
        results.truncate(limit);
    }
    results
}

fn execute_shortcut_catalog_item(action_id: &str, payload: &serde_json::Value) -> HostEffect {
    if action_id == "copy" {
        let text = payload
            .get("triggerCopy")
            .or_else(|| payload.get("trigger"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string();
        return HostEffect::CopyText {
            text: text.clone(),
            record_history: true,
            message: format!("Copied `{text}`"),
        };
    }

    if action_id == "open_settings" {
        return HostEffect::OpenSettings {
            section: Some("extensions".to_string()),
        };
    }

    if let Some(query) = payload
        .get("replaceQuery")
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())
    {
        return HostEffect::ReplaceInput {
            query: query.to_string(),
            message: String::new(),
        };
    }

    HostEffect::OpenSettings {
        section: Some("extensions".to_string()),
    }
}
