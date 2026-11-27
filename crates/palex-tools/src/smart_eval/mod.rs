//! Unified instant Smart Evaluator combining currency (offline baseline +
//! stale-while-revalidate live rates), unit conversion, timestamp/timezone,
//! radix bases, CSS colors, and optional inline arithmetic.

pub mod currency;
pub mod radix_color;
pub mod timestamp;
pub mod units;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use async_trait::async_trait;
use palex_plugin_api::{
    ExecuteContext, HostContext, HostEffect, IconRef, PaletteAction, PaletteBadge, PastelTone,
    PluginError, ProviderCategory, ProviderHealth, ProviderManifest, ProviderResultItem,
    QueryPolicy, RiskLevel, SearchContext, SearchPatchEvent, SearchProvider, TriggerRule,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

pub use currency::{
    CURRENCY_CACHE_KEY, CURRENCY_CACHE_NAMESPACE, CURRENCY_CACHE_TTL, CachedCurrencyRates,
    CurrencyConversion, CurrencyQuery, CurrencyRefreshResult, DEFAULT_FALLBACK_RATES_URL,
    DEFAULT_PRIMARY_RATES_URL, baseline_rates_usd, parse_currency_query,
};
pub use radix_color::{ColorEval, RadixEval, evaluate_radix, parse_color};
pub use timestamp::{
    TimestampEval, civil_from_days, days_from_civil, evaluate_timestamp, evaluate_timestamp_at,
    format_iso8601, lookup_timezone,
};
pub use units::{UnitConversion, evaluate_unit_conversion};

/// Canonical provider ID for [`SmartEvalProvider`].
pub const SMART_EVAL_PROVIDER_ID: &str = "builtin.smart_eval";

/// Callback invoked when a background SWR currency refresh completes with an
/// updated [`SearchPatchEvent`].
pub type SearchPatchSink = Arc<dyn Fn(SearchPatchEvent) + Send + Sync>;

/// Runtime configuration for [`SmartEvalProvider`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SmartEvalConfig {
    pub enabled: bool,
    pub default_currency: String,
    pub currency_auto_refresh: bool,
    /// When `false` (default), skips pure arithmetic evaluation so `LauncherEngine`
    /// never shows duplicate calculator rows. Set `true` when running standalone.
    pub include_arithmetic: bool,
    pub primary_rates_url: String,
    pub fallback_rates_url: String,
}

impl Default for SmartEvalConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            default_currency: "CNY".to_string(),
            currency_auto_refresh: true,
            include_arithmetic: false,
            primary_rates_url: DEFAULT_PRIMARY_RATES_URL.to_string(),
            fallback_rates_url: DEFAULT_FALLBACK_RATES_URL.to_string(),
        }
    }
}

/// Tier 1 built-in instant evaluator for currency, units, timestamps, radix,
/// colors, and optional arithmetic.
pub struct SmartEvalProvider {
    manifest: ProviderManifest,
    config: RwLock<SmartEvalConfig>,
    refresh_in_flight: Arc<AtomicBool>,
    patch_sink: RwLock<Option<SearchPatchSink>>,
    pending_patches: Arc<Mutex<Vec<SearchPatchEvent>>>,
}

impl SmartEvalProvider {
    /// Creates a new `SmartEvalProvider` with the provided configuration.
    pub fn new(config: SmartEvalConfig) -> Self {
        Self {
            manifest: ProviderManifest {
                id: SMART_EVAL_PROVIDER_ID.to_string(),
                name: "Smart Eval".to_string(),
                description:
                    "Instant currency, unit, timestamp, timezone, radix, and color conversions."
                        .to_string(),
                version: env!("CARGO_PKG_VERSION").to_string(),
                triggers: vec![TriggerRule::IntentMatcher],
                policy: QueryPolicy::Instant,
                timeout_ms: 200,
                permissions: vec!["network:currency".to_string(), "cache".to_string()],
                settings_schema: Vec::new(),
            },
            config: RwLock::new(config),
            refresh_in_flight: Arc::new(AtomicBool::new(false)),
            patch_sink: RwLock::new(None),
            pending_patches: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Attaches an async search-patch callback invoked directly when background
    /// SWR currency fetches finish.
    pub fn with_patch_sink(self, sink: SearchPatchSink) -> Self {
        self.set_patch_sink(Some(sink));
        self
    }

    /// Updates or clears the async search-patch callback.
    pub fn set_patch_sink(&self, sink: Option<SearchPatchSink>) {
        if let Ok(mut guard) = self.patch_sink.write() {
            *guard = sink;
        }
    }

    /// Hot-updates provider configuration without recreating the provider.
    pub fn update_config(&self, config: SmartEvalConfig) {
        if let Ok(mut guard) = self.config.write() {
            *guard = config;
        }
    }

    /// Returns a snapshot of the current configuration.
    pub fn config(&self) -> SmartEvalConfig {
        self.config
            .read()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    /// Flushes any background patches queued when no external `patch_sink` was attached
    /// by forwarding them to `host.emit_search_patch(...)`.
    pub fn flush_pending_patches(&self, host: &dyn HostContext) {
        let drained = match self.pending_patches.lock() {
            Ok(mut guard) => std::mem::take(&mut *guard),
            Err(_) => Vec::new(),
        };
        for patch in drained {
            host.emit_search_patch(patch);
        }
    }

    /// Performs an explicit live exchange-rate refresh, persists it to `KvCache`
    /// with a 12-hour TTL, and returns a Settings-friendly [`CurrencyRefreshResult`].
    pub async fn refresh_currency_rates(&self, host: &dyn HostContext) -> CurrencyRefreshResult {
        let cfg = self.config();
        match currency::fetch_live_rates(
            host.http_client(),
            &cfg.primary_rates_url,
            &cfg.fallback_rates_url,
        )
        .await
        {
            Ok(snapshot) => {
                let currency_count = snapshot.rates.len();
                let updated_at_ms = Some(snapshot.updated_at_ms);
                let source = snapshot.source.clone();
                match serde_json::to_string(&snapshot) {
                    Ok(serialized) => {
                        if let Err(err) = host.kv_cache().set_with_ttl(
                            CURRENCY_CACHE_NAMESPACE,
                            CURRENCY_CACHE_KEY,
                            &serialized,
                            CURRENCY_CACHE_TTL,
                        ) {
                            return CurrencyRefreshResult {
                                ok: false,
                                source,
                                currency_count,
                                updated_at_ms,
                                message: format!("Fetched rates but failed to cache: {err}"),
                            };
                        }
                        CurrencyRefreshResult {
                            ok: true,
                            source: source.clone(),
                            currency_count,
                            updated_at_ms,
                            message: format!(
                                "Updated {currency_count} currency rates from {source}"
                            ),
                        }
                    }
                    Err(err) => CurrencyRefreshResult {
                        ok: false,
                        source,
                        currency_count: 0,
                        updated_at_ms: None,
                        message: format!("Failed to serialize currency rates: {err}"),
                    },
                }
            }
            Err(err) => CurrencyRefreshResult {
                ok: false,
                source: "offline".to_string(),
                currency_count: baseline_rates_usd().len(),
                updated_at_ms: None,
                message: format!("Currency refresh failed ({err}); using cached/baseline rates"),
            },
        }
    }

    /// Refreshes currency rates synchronously and immediately emits an updated
    /// [`SearchPatchEvent`] via `host.emit_search_patch(...)` when `ctx` parses as currency.
    pub async fn refresh_currency_for_query(
        &self,
        ctx: &SearchContext,
        host: &dyn HostContext,
    ) -> CurrencyRefreshResult {
        let res = self.refresh_currency_rates(host).await;
        if res.ok {
            let cfg = self.config();
            if let Some(query) = parse_currency_query(&ctx.raw_query, &cfg.default_currency)
                && let Ok(Some((raw_json, is_stale))) = host
                    .kv_cache()
                    .get_stale_ok(CURRENCY_CACHE_NAMESPACE, CURRENCY_CACHE_KEY)
                && let Ok(snapshot) = serde_json::from_str::<CachedCurrencyRates>(&raw_json)
                && let Some(conv) = currency::evaluate_conversion(&query, Some((&snapshot, is_stale)))
            {
                let item = currency::build_currency_item(SMART_EVAL_PROVIDER_ID, &conv, false);
                host.emit_search_patch(SearchPatchEvent {
                    query_id: ctx.query_id,
                    provider_id: SMART_EVAL_PROVIDER_ID.to_string(),
                    items: vec![item],
                    done: true,
                    error: None,
                });
            }
        }
        res
    }

    fn spawn_background_currency_refresh(
        &self,
        query: CurrencyQuery,
        query_id: u64,
        cfg: SmartEvalConfig,
        host: &dyn HostContext,
    ) -> bool {
        if self
            .refresh_in_flight
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return false;
        }

        let client = host.http_client().clone();
        let kv = host.kv_cache();
        let in_flight = Arc::clone(&self.refresh_in_flight);
        let patch_sink = self.patch_sink.read().ok().and_then(|g| g.clone());
        let pending_patches = Arc::clone(&self.pending_patches);

        tokio::spawn(async move {
            let fetched = currency::fetch_live_rates(
                &client,
                &cfg.primary_rates_url,
                &cfg.fallback_rates_url,
            )
            .await;

            if let Ok(snapshot) = fetched {
                if let Ok(serialized) = serde_json::to_string(&snapshot) {
                    let _ = kv.set_with_ttl(
                        CURRENCY_CACHE_NAMESPACE,
                        CURRENCY_CACHE_KEY,
                        &serialized,
                        CURRENCY_CACHE_TTL,
                    );
                }
                if let Some(conv) = currency::evaluate_conversion(&query, Some((&snapshot, false)))
                {
                    let item = currency::build_currency_item(SMART_EVAL_PROVIDER_ID, &conv, false);
                    let patch = SearchPatchEvent {
                        query_id,
                        provider_id: SMART_EVAL_PROVIDER_ID.to_string(),
                        items: vec![item],
                        done: true,
                        error: None,
                    };
                    if let Some(sink) = patch_sink {
                        sink(patch);
                    } else if let Ok(mut guard) = pending_patches.lock() {
                        if guard.len() >= 16 {
                            guard.remove(0);
                        }
                        guard.push(patch);
                    }
                }
            }

            in_flight.store(false, Ordering::Release);
        });

        true
    }
}

impl Default for SmartEvalProvider {
    fn default() -> Self {
        Self::new(SmartEvalConfig::default())
    }
}

#[async_trait]
impl SearchProvider for SmartEvalProvider {
    fn manifest(&self) -> &ProviderManifest {
        &self.manifest
    }

    async fn search(
        &self,
        ctx: &SearchContext,
        host: &dyn HostContext,
    ) -> Result<Vec<ProviderResultItem>, PluginError> {
        self.flush_pending_patches(host);

        let cfg = self.config();
        if !cfg.enabled {
            return Ok(Vec::new());
        }

        let query_text = ctx.raw_query.trim();
        if query_text.is_empty() {
            return Ok(Vec::new());
        }

        let mut results = Vec::new();

        // 1. CSS color swatch (`#RGB`, `#RRGGBB`, `rgb(...)`)
        if let Some(color) = parse_color(query_text) {
            results.push(radix_color::build_color_item(SMART_EVAL_PROVIDER_ID, &color));
            return Ok(results);
        }

        // 2. Radix literals / base conversion (`0x...`, `0b...`, `0o...`, `255 to hex`)
        if let Some(radix) = evaluate_radix(query_text) {
            results.push(radix_color::build_radix_item(SMART_EVAL_PROVIDER_ID, &radix));
            return Ok(results);
        }

        // 3. Currency conversion with 0ms cache/baseline + non-blocking SWR refresh
        if let Some(currency_query) = parse_currency_query(query_text, &cfg.default_currency) {
            let cached_entry = host
                .kv_cache()
                .get_stale_ok(CURRENCY_CACHE_NAMESPACE, CURRENCY_CACHE_KEY)
                .ok()
                .flatten()
                .and_then(|(raw, is_stale)| {
                    serde_json::from_str::<CachedCurrencyRates>(&raw)
                        .ok()
                        .map(|snap| (snap, is_stale))
                });

            let needs_refresh = match &cached_entry {
                None => true,
                Some((_, is_stale)) => *is_stale,
            };

            let refreshing = if needs_refresh && cfg.currency_auto_refresh {
                self.spawn_background_currency_refresh(
                    currency_query.clone(),
                    ctx.query_id,
                    cfg.clone(),
                    host,
                )
            } else {
                false
            };

            let cached_ref = cached_entry
                .as_ref()
                .map(|(snap, is_stale)| (snap, *is_stale));
            if let Some(conv) = currency::evaluate_conversion(&currency_query, cached_ref) {
                results.push(currency::build_currency_item(
                    SMART_EVAL_PROVIDER_ID,
                    &conv,
                    refreshing,
                ));
                return Ok(results);
            }
        }

        // 4. Unit conversion (data, length, weight, temperature, CSS)
        if let Some(unit_conv) = evaluate_unit_conversion(query_text) {
            results.push(units::build_unit_item(SMART_EVAL_PROVIDER_ID, &unit_conv));
            return Ok(results);
        }

        // 5. Timestamp / ISO-8601 / Timezone conversion
        if let Some(ts_eval) = evaluate_timestamp(query_text) {
            results.push(timestamp::build_timestamp_item(
                SMART_EVAL_PROVIDER_ID,
                &ts_eval,
            ));
            return Ok(results);
        }

        // 6. Optional standalone arithmetic (disabled by default when LauncherEngine scores it)
        if cfg.include_arithmetic
            && let Some(calc) = palex_core::evaluate_expression(query_text)
        {
            results.push(build_arithmetic_item(SMART_EVAL_PROVIDER_ID, &calc));
        }

        Ok(results)
    }

    async fn execute(
        &self,
        ctx: &ExecuteContext,
        _host: &dyn HostContext,
    ) -> Result<HostEffect, PluginError> {
        let text = match ctx.action_id.as_str() {
            "copy_formatted" => ctx
                .payload
                .get("formattedText")
                .or_else(|| ctx.payload.get("copyText"))
                .and_then(serde_json::Value::as_str),
            "copy_hex" => ctx
                .payload
                .get("hex")
                .or_else(|| ctx.payload.get("copyText"))
                .and_then(serde_json::Value::as_str),
            "copy_rgb" => ctx.payload.get("rgb").and_then(serde_json::Value::as_str),
            "copy_hsl" => ctx.payload.get("hsl").and_then(serde_json::Value::as_str),
            _ => ctx
                .payload
                .get("copyText")
                .and_then(serde_json::Value::as_str),
        }
        .ok_or_else(|| PluginError::InvalidInput("missing Smart Eval copy payload".to_string()))?;

        Ok(HostEffect::CopyText {
            text: text.to_string(),
            record_history: true,
            message: format!("Copied {text}"),
        })
    }

    async fn health(&self, host: &dyn HostContext) -> ProviderHealth {
        let cfg = self.config();
        if !cfg.enabled {
            return ProviderHealth::Disabled;
        }
        let detail = match host
            .kv_cache()
            .get_stale_ok(CURRENCY_CACHE_NAMESPACE, CURRENCY_CACHE_KEY)
        {
            Ok(Some((raw, is_stale))) => {
                if let Ok(snap) = serde_json::from_str::<CachedCurrencyRates>(&raw) {
                    if is_stale {
                        format!(
                            "Cached {} FX rates from {} (stale; refreshes on query)",
                            snap.rates.len(),
                            snap.source
                        )
                    } else {
                        format!(
                            "Cached {} live FX rates from {}",
                            snap.rates.len(),
                            snap.source
                        )
                    }
                } else {
                    "Using bundled offline FX baseline".to_string()
                }
            }
            _ => format!(
                "Ready ({} offline baseline FX currencies)",
                baseline_rates_usd().len()
            ),
        };
        ProviderHealth::Ready {
            detail: Some(detail),
        }
    }
}

fn build_arithmetic_item(provider_id: &str, calc: &palex_core::CalcResult) -> ProviderResultItem {
    ProviderResultItem {
        id: format!("smart_eval:calc:{}", calc.formatted),
        provider_id: provider_id.to_string(),
        title: calc.formatted.clone(),
        subtitle: format!("= {}", calc.expression),
        category: ProviderCategory::Calculator,
        badge: Some(PaletteBadge {
            label: "Calc".to_string(),
            tone: PastelTone::Butter,
        }),
        score: 980,
        match_indices: Vec::new(),
        icon: Some(IconRef::Builtin {
            name: "calculator".to_string(),
            tone: Some(PastelTone::Butter),
        }),
        actions: vec![PaletteAction {
            id: "copy_value".to_string(),
            label: "Copy Result".to_string(),
            shortcut_hint: Some("Enter".to_string()),
            is_default: true,
            risk: RiskLevel::Normal,
        }],
        preview: None,
        payload: Some(json!({
            "copyText": calc.formatted,
            "formattedText": format!("{} = {}", calc.expression, calc.formatted),
        })),
        highlight_card: true,
        risk: RiskLevel::Normal,
    }
}
