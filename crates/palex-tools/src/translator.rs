//! Dual-mode translator provider (`tr ` / `fy `, strictly non-ambient for privacy)
//! supporting keyless MyMemory Free API, OpenAI-compatible chat completions
//! (including local Ollama), and DeepL Free/Pro with 7-day `KvCache` memoization.

use std::sync::RwLock;
use std::time::Duration;

use async_trait::async_trait;
use palex_plugin_api::{
    DetailView, ExecuteContext, HostContext, HostEffect, IconRef, PaletteAction, PaletteBadge,
    PastelTone, PluginError, ProviderCategory, ProviderHealth, ProviderManifest,
    ProviderResultItem, QueryPolicy, RiskLevel, SearchContext, SearchProvider, TriggerRule,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};

/// Canonical provider ID for [`TranslatorProvider`].
pub const TRANSLATOR_PROVIDER_ID: &str = "builtin.translator";

/// `KvCache` namespace used to memoize translations for 7 days.
pub const TRANSLATION_CACHE_NAMESPACE: &str = "translations";

/// Secret namespace passed to `HostContext::get_secret` / `has_secret`.
pub const TRANSLATOR_SECRET_NAMESPACE: &str = "translator";

/// Keychain secret key for OpenAI-compatible API keys.
pub const OPENAI_API_KEY_NAME: &str = "openai_api_key";

/// Keychain secret key for DeepL API keys.
pub const DEEPL_API_KEY_NAME: &str = "deepl_api_key";

/// Default MyMemory Free endpoint.
pub const DEFAULT_FREE_TRANSLATE_URL: &str = "https://api.mymemory.translated.net/get";

/// Default OpenAI-compatible base URL.
pub const DEFAULT_OPENAI_BASE_URL: &str = "https://api.openai.com/v1";

/// Default OpenAI-compatible model name.
pub const DEFAULT_OPENAI_MODEL: &str = "gpt-4o-mini";

/// Default DeepL Free API endpoint.
pub const DEFAULT_DEEPL_FREE_URL: &str = "https://api-free.deepl.com/v2/translate";

/// Default DeepL Pro API endpoint.
pub const DEFAULT_DEEPL_PRO_URL: &str = "https://api.deepl.com/v2/translate";

const TRANSLATION_CACHE_TTL: Duration = Duration::from_secs(7 * 24 * 3600);
const TRANSLATION_HTTP_TIMEOUT: Duration = Duration::from_secs(8);

/// Supported translation backend kinds matching `src-tauri/src/settings.rs` and `src/types/ipc.ts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TranslatorBackendKind {
    #[default]
    Free,
    #[serde(rename = "openai_compatible", alias = "open_ai_compatible")]
    OpenAiCompatible,
    #[serde(rename = "deepl", alias = "deep_l")]
    DeepL,
}

impl TranslatorBackendKind {
    fn cache_key_prefix(self) -> &'static str {
        match self {
            Self::Free => "free",
            Self::OpenAiCompatible => "openai",
            Self::DeepL => "deepl",
        }
    }

    fn display_label(self) -> &'static str {
        match self {
            Self::Free => "MyMemory Free",
            Self::OpenAiCompatible => "OpenAI-Compatible",
            Self::DeepL => "DeepL",
        }
    }
}

/// Runtime configuration for [`TranslatorProvider`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TranslatorConfig {
    pub enabled: bool,
    pub trigger: String,
    pub backend: TranslatorBackendKind,
    pub default_target_lang: String,
    pub openai_base_url: String,
    pub openai_model: String,
    pub deepl_pro: bool,
    /// Injectable endpoint overrides for local mock HTTP tests.
    pub free_endpoint_url: String,
    pub deepl_free_endpoint_url: String,
    pub deepl_pro_endpoint_url: String,
}

impl Default for TranslatorConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            trigger: "tr".to_string(),
            backend: TranslatorBackendKind::Free,
            default_target_lang: "zh-CN".to_string(),
            openai_base_url: DEFAULT_OPENAI_BASE_URL.to_string(),
            openai_model: DEFAULT_OPENAI_MODEL.to_string(),
            deepl_pro: false,
            free_endpoint_url: DEFAULT_FREE_TRANSLATE_URL.to_string(),
            deepl_free_endpoint_url: DEFAULT_DEEPL_FREE_URL.to_string(),
            deepl_pro_endpoint_url: DEFAULT_DEEPL_PRO_URL.to_string(),
        }
    }
}

/// Parsed translation request with optional explicit source/target overrides.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedTranslationQuery {
    pub source_lang: String,
    pub source_explicit: bool,
    pub target_lang: String,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CachedTranslation {
    source_lang: String,
    target_lang: String,
    translated_text: String,
    provider_label: String,
}

/// Parses optional language directives after `tr ` / `fy `:
/// - `hello` -> auto CJK <-> EN
/// - `->ja hello` -> auto source to Japanese
/// - `en:fr hello` -> English to French
/// - `zh hello` -> auto source to Simplified Chinese
pub fn parse_translation_query(
    input: &str,
    default_target_lang: &str,
) -> Option<ParsedTranslationQuery> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }

    let default_dst = normalize_lang_code(default_target_lang)
        .unwrap_or("zh-CN")
        .to_string();

    if let Some((first, rest)) = split_first_token(trimmed) {
        let rest_trimmed = rest.trim();
        if !rest_trimmed.is_empty() {
            // Pattern A: `->ja hello`
            if let Some(target_raw) = first.strip_prefix("->")
                && let Some(target_norm) = normalize_lang_code(target_raw)
            {
                let inferred_src = detect_source_lang(rest_trimmed, target_norm);
                return Some(ParsedTranslationQuery {
                    source_lang: inferred_src.to_string(),
                    source_explicit: false,
                    target_lang: target_norm.to_string(),
                    text: rest_trimmed.to_string(),
                });
            }

            // Pattern B: `en:fr hello` or `en->fr hello`
            if let Some((src_raw, dst_raw)) = first
                .split_once(':')
                .or_else(|| first.split_once("->"))
                && let (Some(src_norm), Some(dst_norm)) =
                    (normalize_lang_code(src_raw), normalize_lang_code(dst_raw))
            {
                return Some(ParsedTranslationQuery {
                    source_lang: src_norm.to_string(),
                    source_explicit: true,
                    target_lang: dst_norm.to_string(),
                    text: rest_trimmed.to_string(),
                });
            }

            // Pattern C: `zh hello` / `ja good morning`
            if let Some(target_norm) = normalize_lang_code(first) {
                let inferred_src = detect_source_lang(rest_trimmed, target_norm);
                return Some(ParsedTranslationQuery {
                    source_lang: inferred_src.to_string(),
                    source_explicit: false,
                    target_lang: target_norm.to_string(),
                    text: rest_trimmed.to_string(),
                });
            }
        }
    }

    // Default auto CJK <-> EN routing
    let has_cjk = contains_cjk(trimmed);
    let (src, dst) = if has_cjk && default_dst.to_ascii_lowercase().starts_with("zh") {
        ("zh-CN".to_string(), "en".to_string())
    } else if has_cjk {
        ("zh-CN".to_string(), default_dst)
    } else if contains_kana(trimmed) {
        ("ja".to_string(), default_dst)
    } else if contains_hangul(trimmed) {
        ("ko".to_string(), default_dst)
    } else if default_dst.eq_ignore_ascii_case("en") {
        ("en".to_string(), "zh-CN".to_string())
    } else {
        ("en".to_string(), default_dst)
    };

    Some(ParsedTranslationQuery {
        source_lang: src,
        source_explicit: false,
        target_lang: dst,
        text: trimmed.to_string(),
    })
}

fn split_first_token(s: &str) -> Option<(&str, &str)> {
    let idx = s.find(char::is_whitespace)?;
    Some((&s[..idx], &s[idx..]))
}

fn detect_source_lang(text: &str, target: &str) -> &'static str {
    if contains_kana(text) {
        "ja"
    } else if contains_hangul(text) {
        "ko"
    } else if contains_cjk(text) || target.eq_ignore_ascii_case("en") {
        "zh-CN"
    } else {
        "en"
    }
}

fn contains_cjk(s: &str) -> bool {
    s.chars().any(|c| {
        matches!(
            c as u32,
            0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF
        )
    })
}

fn contains_kana(s: &str) -> bool {
    s.chars().any(|c| matches!(c as u32, 0x3040..=0x30FF))
}

fn contains_hangul(s: &str) -> bool {
    s.chars().any(|c| matches!(c as u32, 0xAC00..=0xD7AF))
}

/// Normalizes common language shortcodes into canonical BCP-47 tags.
pub fn normalize_lang_code(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "en" | "en-us" | "en-gb" => Some("en"),
        "zh" | "zh-cn" | "zh-hans" | "cn" => Some("zh-CN"),
        "zh-tw" | "zh-hant" | "tw" => Some("zh-TW"),
        "ja" | "jp" => Some("ja"),
        "ko" | "kr" => Some("ko"),
        "fr" => Some("fr"),
        "de" => Some("de"),
        "es" => Some("es"),
        "it" => Some("it"),
        "pt" | "pt-br" => Some("pt"),
        "ru" => Some("ru"),
        "ar" => Some("ar"),
        "nl" => Some("nl"),
        "pl" => Some("pl"),
        "sv" => Some("sv"),
        "vi" => Some("vi"),
        "th" => Some("th"),
        "id" => Some("id"),
        "tr" => Some("tr"),
        _ => None,
    }
}

fn to_deepl_target_lang(code: &str) -> &'static str {
    match code.to_ascii_lowercase().as_str() {
        "zh-cn" | "zh" | "zh-hans" => "ZH-HANS",
        "zh-tw" | "zh-hant" => "ZH-HANT",
        "en" => "EN-US",
        "ja" => "JA",
        "ko" => "KO",
        "fr" => "FR",
        "de" => "DE",
        "es" => "ES",
        "it" => "IT",
        "pt" => "PT-BR",
        "ru" => "RU",
        "ar" => "AR",
        "nl" => "NL",
        "pl" => "PL",
        "sv" => "SV",
        "id" => "ID",
        "tr" => "TR",
        _ => "EN-US",
    }
}

fn to_deepl_source_lang(code: &str) -> Option<&'static str> {
    match code.to_ascii_lowercase().as_str() {
        "zh-cn" | "zh-tw" | "zh" => Some("ZH"),
        "en" => Some("EN"),
        "ja" => Some("JA"),
        "ko" => Some("KO"),
        "fr" => Some("FR"),
        "de" => Some("DE"),
        "es" => Some("ES"),
        "it" => Some("IT"),
        "pt" => Some("PT"),
        "ru" => Some("RU"),
        "ar" => Some("AR"),
        "nl" => Some("NL"),
        "pl" => Some("PL"),
        "sv" => Some("SV"),
        "id" => Some("ID"),
        "tr" => Some("TR"),
        _ => None,
    }
}

/// Returns `true` when `url_str` targets loopback (`localhost`, `127.0.0.1`, or `::1`),
/// allowing keyless local LLM servers such as Ollama.
pub fn is_local_endpoint(url_str: &str) -> bool {
    let Ok(parsed) = url::Url::parse(url_str) else {
        return false;
    };
    match parsed.host_str() {
        Some(host) => {
            host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host == "[::1]" || host == "::1"
        }
        None => false,
    }
}

/// Tier 1 Privacy-First Translator Provider (`Prefix([trigger, "fy"])`,
/// `QueryPolicy::Debounced { ms: 300 }`, NEVER ambient).
pub struct TranslatorProvider {
    manifest: ProviderManifest,
    config: RwLock<TranslatorConfig>,
}

impl TranslatorProvider {
    /// Creates a new `TranslatorProvider` from `config`.
    pub fn new(config: TranslatorConfig) -> Self {
        let mut prefixes = Vec::new();
        let primary = config.trigger.trim();
        if !primary.is_empty() {
            prefixes.push(primary.to_string());
        } else {
            prefixes.push("tr".to_string());
        }
        if !prefixes.iter().any(|p| p.eq_ignore_ascii_case("fy")) {
            prefixes.push("fy".to_string());
        }

        Self {
            manifest: ProviderManifest {
                id: TRANSLATOR_PROVIDER_ID.to_string(),
                name: "Translator".to_string(),
                description:
                    "Privacy-first translation via MyMemory Free, OpenAI-compatible, or DeepL."
                        .to_string(),
                version: env!("CARGO_PKG_VERSION").to_string(),
                // Privacy invariant: strictly Prefix-triggered, NEVER Ambient.
                triggers: vec![TriggerRule::Prefix(prefixes)],
                policy: QueryPolicy::Debounced { ms: 300 },
                timeout_ms: 4_000,
                permissions: vec![
                    "network:translate".to_string(),
                    "secrets:translator".to_string(),
                    "cache".to_string(),
                ],
                settings_schema: Vec::new(),
            },
            config: RwLock::new(config),
        }
    }

    /// Hot-updates provider settings.
    pub fn update_config(&self, config: TranslatorConfig) {
        if let Ok(mut guard) = self.config.write() {
            *guard = config;
        }
    }

    /// Returns a snapshot of current configuration.
    pub fn config(&self) -> TranslatorConfig {
        self.config
            .read()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    fn extract_scoped_text<'a>(&self, ctx: &'a SearchContext, cfg: &TranslatorConfig) -> Option<&'a str> {
        if ctx.active_scope.is_some() {
            return Some(ctx.scoped_query.trim());
        }
        let raw = ctx.raw_query.trim();
        let trig = cfg.trigger.trim();
        if !trig.is_empty()
            && let Some(rest) = strip_prefix_word_ci(raw, trig)
        {
            return Some(rest);
        }
        if let Some(rest) = strip_prefix_word_ci(raw, "fy") {
            return Some(rest);
        }
        // Privacy guardrail: never translate ambient queries without explicit trigger!
        None
    }
}

impl Default for TranslatorProvider {
    fn default() -> Self {
        Self::new(TranslatorConfig::default())
    }
}

fn strip_prefix_word_ci<'a>(raw: &'a str, prefix: &str) -> Option<&'a str> {
    if raw.len() < prefix.len() {
        return None;
    }
    let head = raw.get(..prefix.len())?;
    if !head.eq_ignore_ascii_case(prefix) {
        return None;
    }
    let tail = &raw[prefix.len()..];
    if tail.is_empty() {
        return Some("");
    }
    if tail.starts_with(char::is_whitespace) {
        return Some(tail.trim());
    }
    None
}

enum TranslateError {
    MissingKey(String),
    RateLimited(String),
    Transport(String),
}

impl TranslateError {
    fn message(&self) -> &str {
        match self {
            Self::MissingKey(m) | Self::RateLimited(m) | Self::Transport(m) => m,
        }
    }

    fn badge_label(&self) -> &'static str {
        match self {
            Self::MissingKey(_) => "API Key",
            Self::RateLimited(_) => "Rate Limit",
            Self::Transport(_) => "Offline",
        }
    }
}

async fn translate_with_backend(
    cfg: &TranslatorConfig,
    parsed: &ParsedTranslationQuery,
    host: &dyn HostContext,
) -> Result<(String, String, String), TranslateError> {
    match cfg.backend {
        TranslatorBackendKind::Free => translate_mymemory(cfg, parsed, host.http_client()).await,
        TranslatorBackendKind::OpenAiCompatible => {
            translate_openai_compatible(cfg, parsed, host).await
        }
        TranslatorBackendKind::DeepL => translate_deepl(cfg, parsed, host).await,
    }
}

async fn translate_mymemory(
    cfg: &TranslatorConfig,
    parsed: &ParsedTranslationQuery,
    client: &reqwest::Client,
) -> Result<(String, String, String), TranslateError> {
    let mut url = url::Url::parse(&cfg.free_endpoint_url)
        .map_err(|e| TranslateError::Transport(format!("invalid free endpoint URL: {e}")))?;
    let langpair = format!("{}|{}", parsed.source_lang, parsed.target_lang);
    url.query_pairs_mut()
        .append_pair("q", &parsed.text)
        .append_pair("langpair", &langpair);

    let resp = client
        .get(url)
        .timeout(TRANSLATION_HTTP_TIMEOUT)
        .send()
        .await
        .map_err(|e| TranslateError::Transport(format!("MyMemory request failed: {e}")))?;

    let status = resp.status();
    if status.as_u16() == 429 {
        return Err(TranslateError::RateLimited(
            "MyMemory free rate limit reached. Configure OpenAI-compatible or DeepL in Settings."
                .to_string(),
        ));
    }
    if !status.is_success() {
        return Err(TranslateError::Transport(format!(
            "MyMemory returned HTTP {}",
            status.as_u16()
        )));
    }

    let body: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| TranslateError::Transport(format!("invalid MyMemory JSON: {e}")))?;

    let resp_status = body
        .get("responseStatus")
        .and_then(|v| {
            v.as_i64()
                .or_else(|| v.as_str().and_then(|s| s.parse::<i64>().ok()))
        })
        .unwrap_or(200);

    if resp_status == 429 {
        return Err(TranslateError::RateLimited(
            "MyMemory free daily quota reached. Configure an API key in Settings.".to_string(),
        ));
    }

    let translated = body
        .get("responseData")
        .and_then(|d| d.get("translatedText"))
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .unwrap_or_default();

    if translated.is_empty() {
        let details = body
            .get("responseDetails")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("empty translation response");
        return Err(TranslateError::Transport(details.to_string()));
    }

    if translated.to_ascii_uppercase().contains("MYMEMORY WARNING") {
        return Err(TranslateError::RateLimited(
            "MyMemory free quota warning. Configure OpenAI-compatible or DeepL in Settings."
                .to_string(),
        ));
    }

    Ok((
        parsed.source_lang.clone(),
        translated.to_string(),
        TranslatorBackendKind::Free.display_label().to_string(),
    ))
}

async fn translate_openai_compatible(
    cfg: &TranslatorConfig,
    parsed: &ParsedTranslationQuery,
    host: &dyn HostContext,
) -> Result<(String, String, String), TranslateError> {
    let api_key = host
        .get_secret(TRANSLATOR_SECRET_NAMESPACE, OPENAI_API_KEY_NAME)
        .map_err(|e| TranslateError::MissingKey(format!("keychain read failed: {e}")))?
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let local = is_local_endpoint(&cfg.openai_base_url);
    if api_key.is_none() && !local {
        return Err(TranslateError::MissingKey(
            "OpenAI-compatible API key is not set. Add it in Settings -> Extensions.".to_string(),
        ));
    }

    let base = cfg.openai_base_url.trim().trim_end_matches('/');
    let endpoint = format!("{base}/chat/completions");
    let system_prompt = format!(
        "You are a concise translator. Translate the user text into {}. Return ONLY the translated text with no quotes or explanation.",
        parsed.target_lang
    );

    let payload = json!({
        "model": cfg.openai_model,
        "temperature": 0.1,
        "messages": [
            { "role": "system", "content": system_prompt },
            { "role": "user", "content": parsed.text }
        ]
    });

    let mut req = host
        .http_client()
        .post(&endpoint)
        .timeout(TRANSLATION_HTTP_TIMEOUT)
        .json(&payload);

    if let Some(key) = api_key {
        req = req.bearer_auth(key);
    }

    let resp = req
        .send()
        .await
        .map_err(|e| TranslateError::Transport(format!("OpenAI-compatible request failed: {e}")))?;

    let status = resp.status();
    if status.as_u16() == 401 || status.as_u16() == 403 {
        return Err(TranslateError::MissingKey(
            "OpenAI-compatible API key was rejected. Check Settings -> Extensions.".to_string(),
        ));
    }
    if status.as_u16() == 429 {
        return Err(TranslateError::RateLimited(
            "OpenAI-compatible endpoint rate limited (HTTP 429).".to_string(),
        ));
    }
    if !status.is_success() {
        return Err(TranslateError::Transport(format!(
            "OpenAI-compatible endpoint returned HTTP {}",
            status.as_u16()
        )));
    }

    let body: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| TranslateError::Transport(format!("invalid chat completion JSON: {e}")))?;

    let translated = body
        .get("choices")
        .and_then(serde_json::Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(|choice| choice.get("message"))
        .and_then(|msg| msg.get("content"))
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            TranslateError::Transport("missing choices[0].message.content".to_string())
        })?;

    let label = if local {
        format!("Local LLM ({})", cfg.openai_model)
    } else {
        format!("OpenAI ({})", cfg.openai_model)
    };

    Ok((parsed.source_lang.clone(), translated.to_string(), label))
}

async fn translate_deepl(
    cfg: &TranslatorConfig,
    parsed: &ParsedTranslationQuery,
    host: &dyn HostContext,
) -> Result<(String, String, String), TranslateError> {
    let api_key = host
        .get_secret(TRANSLATOR_SECRET_NAMESPACE, DEEPL_API_KEY_NAME)
        .map_err(|e| TranslateError::MissingKey(format!("keychain read failed: {e}")))?
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            TranslateError::MissingKey(
                "DeepL API key is not set. Add it in Settings -> Extensions.".to_string(),
            )
        })?;

    let endpoint = if cfg.deepl_pro {
        &cfg.deepl_pro_endpoint_url
    } else {
        &cfg.deepl_free_endpoint_url
    };

    let mut body_map = serde_json::Map::new();
    body_map.insert("text".to_string(), json!([parsed.text]));
    body_map.insert(
        "target_lang".to_string(),
        json!(to_deepl_target_lang(&parsed.target_lang)),
    );
    if parsed.source_explicit
        && let Some(src_code) = to_deepl_source_lang(&parsed.source_lang)
    {
        body_map.insert("source_lang".to_string(), json!(src_code));
    }

    let resp = host
        .http_client()
        .post(endpoint)
        .timeout(TRANSLATION_HTTP_TIMEOUT)
        .header("Authorization", format!("DeepL-Auth-Key {api_key}"))
        .json(&serde_json::Value::Object(body_map))
        .send()
        .await
        .map_err(|e| TranslateError::Transport(format!("DeepL request failed: {e}")))?;

    let status = resp.status();
    if status.as_u16() == 401 || status.as_u16() == 403 {
        return Err(TranslateError::MissingKey(
            "DeepL API key was rejected. Check Settings -> Extensions.".to_string(),
        ));
    }
    if status.as_u16() == 429 || status.as_u16() == 456 {
        return Err(TranslateError::RateLimited(
            "DeepL quota or rate limit exceeded.".to_string(),
        ));
    }
    if !status.is_success() {
        return Err(TranslateError::Transport(format!(
            "DeepL returned HTTP {}",
            status.as_u16()
        )));
    }

    let body: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| TranslateError::Transport(format!("invalid DeepL JSON: {e}")))?;

    let first = body
        .get("translations")
        .and_then(serde_json::Value::as_array)
        .and_then(|arr| arr.first())
        .ok_or_else(|| TranslateError::Transport("missing DeepL translations array".to_string()))?;

    let translated = first
        .get("text")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| TranslateError::Transport("empty DeepL translation text".to_string()))?;

    let detected_src = first
        .get("detected_source_language")
        .and_then(serde_json::Value::as_str)
        .and_then(normalize_lang_code)
        .unwrap_or(&parsed.source_lang)
        .to_string();

    let label = if cfg.deepl_pro {
        "DeepL Pro".to_string()
    } else {
        "DeepL Free".to_string()
    };

    Ok((detected_src, translated.to_string(), label))
}

fn cache_key(cfg: &TranslatorConfig, parsed: &ParsedTranslationQuery) -> String {
    let mut hasher = Sha256::new();
    hasher.update(parsed.text.as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    format!(
        "{}:{}:{}:{hex}",
        cfg.backend.cache_key_prefix(),
        parsed.source_lang.to_ascii_lowercase(),
        parsed.target_lang.to_ascii_lowercase()
    )
}

fn build_translation_item(
    parsed: &ParsedTranslationQuery,
    source_lang: String,
    translated_text: String,
    provider_label: String,
    cached: bool,
) -> ProviderResultItem {
    let cache_note = if cached {
        Some("Served from 7-day local cache".to_string())
    } else {
        None
    };

    ProviderResultItem {
        id: format!("translator:{}:{}", parsed.target_lang, translated_text),
        provider_id: TRANSLATOR_PROVIDER_ID.to_string(),
        title: translated_text.clone(),
        subtitle: format!(
            "{source_lang} -> {} | {provider_label}{}",
            parsed.target_lang,
            if cached { " (cached)" } else { "" }
        ),
        category: ProviderCategory::Plugin,
        badge: Some(PaletteBadge {
            label: format!("{} -> {}", source_lang, parsed.target_lang),
            tone: PastelTone::Lilac,
        }),
        score: 950,
        match_indices: Vec::new(),
        icon: Some(IconRef::Builtin {
            name: "languages".to_string(),
            tone: Some(PastelTone::Lilac),
        }),
        actions: vec![
            PaletteAction {
                id: "copy".to_string(),
                label: "Copy Translation".to_string(),
                shortcut_hint: Some("Enter".to_string()),
                is_default: true,
                risk: RiskLevel::Normal,
            },
            PaletteAction {
                id: "copy_both".to_string(),
                label: "Copy Source & Translation".to_string(),
                shortcut_hint: Some("Shift+Enter".to_string()),
                is_default: false,
                risk: RiskLevel::Normal,
            },
        ],
        preview: Some(DetailView::Translation {
            source_lang,
            target_lang: parsed.target_lang.clone(),
            source_text: parsed.text.clone(),
            translated_text: translated_text.clone(),
            provider_label,
            cached,
            note: cache_note,
        }),
        payload: Some(json!({
            "translatedText": translated_text,
            "sourceText": parsed.text,
        })),
        highlight_card: false,
        risk: RiskLevel::Normal,
    }
}

fn build_degraded_item(
    cfg: &TranslatorConfig,
    parsed: &ParsedTranslationQuery,
    err: &TranslateError,
) -> ProviderResultItem {
    ProviderResultItem {
        id: "translator:degraded".to_string(),
        provider_id: TRANSLATOR_PROVIDER_ID.to_string(),
        title: "Translation Unavailable -- Configure in Settings".to_string(),
        subtitle: err.message().to_string(),
        category: ProviderCategory::Plugin,
        badge: Some(PaletteBadge {
            label: err.badge_label().to_string(),
            tone: PastelTone::Peach,
        }),
        score: 900,
        match_indices: Vec::new(),
        icon: Some(IconRef::Builtin {
            name: "languages".to_string(),
            tone: Some(PastelTone::Peach),
        }),
        actions: vec![PaletteAction {
            id: "open_settings".to_string(),
            label: "Open Extensions Settings".to_string(),
            shortcut_hint: Some("Enter".to_string()),
            is_default: true,
            risk: RiskLevel::Normal,
        }],
        preview: Some(DetailView::Translation {
            source_lang: parsed.source_lang.clone(),
            target_lang: parsed.target_lang.clone(),
            source_text: parsed.text.clone(),
            translated_text: String::new(),
            provider_label: cfg.backend.display_label().to_string(),
            cached: false,
            note: Some(err.message().to_string()),
        }),
        payload: Some(json!({ "action": "open_settings" })),
        highlight_card: false,
        risk: RiskLevel::Normal,
    }
}

#[async_trait]
impl SearchProvider for TranslatorProvider {
    fn manifest(&self) -> &ProviderManifest {
        &self.manifest
    }

    async fn search(
        &self,
        ctx: &SearchContext,
        host: &dyn HostContext,
    ) -> Result<Vec<ProviderResultItem>, PluginError> {
        let cfg = self.config();
        if !cfg.enabled {
            return Ok(Vec::new());
        }

        let Some(scoped_text) = self.extract_scoped_text(ctx, &cfg) else {
            return Ok(Vec::new());
        };
        if scoped_text.is_empty() {
            return Ok(Vec::new());
        }

        let Some(parsed) = parse_translation_query(scoped_text, &cfg.default_target_lang) else {
            return Ok(Vec::new());
        };

        // 1. Check 7-day `KvCache` first.
        let key = cache_key(&cfg, &parsed);
        if let Ok(Some(cached_json)) = host
            .kv_cache()
            .get_fresh(TRANSLATION_CACHE_NAMESPACE, &key)
            && let Ok(cached) = serde_json::from_str::<CachedTranslation>(&cached_json)
        {
            return Ok(vec![build_translation_item(
                &parsed,
                cached.source_lang,
                cached.translated_text,
                cached.provider_label,
                true,
            )]);
        }

        // 2. Call active backend while respecting `ctx.cancel`.
        let translated_res = tokio::select! {
            biased;
            _ = ctx.cancel.cancelled() => return Err(PluginError::Cancelled),
            res = translate_with_backend(&cfg, &parsed, host) => res,
        };

        match translated_res {
            Ok((source_lang, translated_text, provider_label)) => {
                let entry = CachedTranslation {
                    source_lang: source_lang.clone(),
                    target_lang: parsed.target_lang.clone(),
                    translated_text: translated_text.clone(),
                    provider_label: provider_label.clone(),
                };
                if let Ok(serialized) = serde_json::to_string(&entry) {
                    let _ = host.kv_cache().set_with_ttl(
                        TRANSLATION_CACHE_NAMESPACE,
                        &key,
                        &serialized,
                        TRANSLATION_CACHE_TTL,
                    );
                }
                Ok(vec![build_translation_item(
                    &parsed,
                    source_lang,
                    translated_text,
                    provider_label,
                    false,
                )])
            }
            Err(err) => Ok(vec![build_degraded_item(&cfg, &parsed, &err)]),
        }
    }

    async fn execute(
        &self,
        ctx: &ExecuteContext,
        _host: &dyn HostContext,
    ) -> Result<HostEffect, PluginError> {
        if ctx.action_id == "open_settings"
            || ctx
                .payload
                .get("action")
                .and_then(serde_json::Value::as_str)
                == Some("open_settings")
        {
            return Ok(HostEffect::OpenSettings {
                section: Some("extensions".to_string()),
            });
        }

        let translated = ctx
            .payload
            .get("translatedText")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| PluginError::InvalidInput("missing translation payload".to_string()))?;

        if ctx.action_id == "copy_both" {
            let source = ctx
                .payload
                .get("sourceText")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default();
            return Ok(HostEffect::CopyText {
                text: format!("{source}\n{translated}"),
                record_history: true,
                message: "Copied source and translation".to_string(),
            });
        }

        Ok(HostEffect::CopyText {
            text: translated.to_string(),
            record_history: true,
            message: "Copied translation".to_string(),
        })
    }

    async fn health(&self, host: &dyn HostContext) -> ProviderHealth {
        let cfg = self.config();
        if !cfg.enabled {
            return ProviderHealth::Disabled;
        }
        match cfg.backend {
            TranslatorBackendKind::Free => ProviderHealth::Ready {
                detail: Some("MyMemory Free API (explicit trigger only)".to_string()),
            },
            TranslatorBackendKind::OpenAiCompatible => {
                if is_local_endpoint(&cfg.openai_base_url)
                    || host.has_secret(TRANSLATOR_SECRET_NAMESPACE, OPENAI_API_KEY_NAME)
                {
                    ProviderHealth::Ready {
                        detail: Some(format!("OpenAI-compatible ({})", cfg.openai_model)),
                    }
                } else {
                    ProviderHealth::Degraded {
                        reason: "OpenAI-compatible API key not configured".to_string(),
                    }
                }
            }
            TranslatorBackendKind::DeepL => {
                if host.has_secret(TRANSLATOR_SECRET_NAMESPACE, DEEPL_API_KEY_NAME) {
                    ProviderHealth::Ready {
                        detail: Some(if cfg.deepl_pro {
                            "DeepL Pro".to_string()
                        } else {
                            "DeepL Free".to_string()
                        }),
                    }
                } else {
                    ProviderHealth::Degraded {
                        reason: "DeepL API key not configured".to_string(),
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_translation_language_directives_and_auto_cjk_flip() {
        let auto_en = parse_translation_query("hello world", "zh-CN").expect("auto en");
        assert_eq!(auto_en.source_lang, "en");
        assert_eq!(auto_en.target_lang, "zh-CN");
        assert_eq!(auto_en.text, "hello world");

        // "\u{4F60}\u{597D}" = Chinese greeting ("nihao").
        let auto_zh = parse_translation_query("\u{4F60}\u{597D}", "zh-CN").expect("auto zh");
        assert_eq!(auto_zh.source_lang, "zh-CN");
        assert_eq!(auto_zh.target_lang, "en");

        let arrow = parse_translation_query("->ja good morning", "zh-CN").expect("arrow ja");
        assert_eq!(arrow.source_lang, "en");
        assert_eq!(arrow.target_lang, "ja");
        assert_eq!(arrow.text, "good morning");

        let pair = parse_translation_query("en:fr thank you", "zh-CN").expect("en:fr");
        assert_eq!(pair.source_lang, "en");
        assert!(pair.source_explicit);
        assert_eq!(pair.target_lang, "fr");
        assert_eq!(pair.text, "thank you");

        let prefix_lang = parse_translation_query("zh hello", "en").expect("zh prefix");
        assert_eq!(prefix_lang.target_lang, "zh-CN");
        assert_eq!(prefix_lang.text, "hello");
    }

    #[test]
    fn manifest_never_declares_ambient_trigger_for_privacy() {
        let provider = TranslatorProvider::default();
        assert!(
            provider
                .manifest()
                .triggers
                .iter()
                .all(|t| !matches!(t, TriggerRule::Ambient { .. }))
        );
        assert_eq!(provider.manifest().policy, QueryPolicy::Debounced { ms: 300 });
    }

    #[test]
    fn detects_local_ollama_endpoints() {
        assert!(is_local_endpoint("http://127.0.0.1:11434/v1"));
        assert!(is_local_endpoint("http://localhost:11434/v1"));
        assert!(!is_local_endpoint("https://api.openai.com/v1"));
    }
}
