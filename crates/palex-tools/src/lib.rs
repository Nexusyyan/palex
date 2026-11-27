//! Tier 1 built-in everyday search providers for Palex:
//! - [`SmartEvalProvider`]: Currency (offline baseline + SWR), Units, Timestamps/Timezones, Radix, Colors, and optional Arithmetic.
//! - [`QuicklinksProvider`]: Customizable `{query}` web search quicklinks.
//! - [`QuickShellProvider`] + [`StreamTaskManager`]: `OnSubmitOnly` shell runner with destructive guards and bounded streaming output.
//! - [`SshHostsProvider`]: Pure-Rust mtime-cached `~/.ssh/config` launcher.
//! - [`TranslatorProvider`]: Privacy-first (`ambient = false`) Free / OpenAI-compatible / DeepL translator with 7-day cache.
//! - [`SystemActionsProvider`]: Cross-platform OS system actions and zero-packet local LAN IP lookup.
//! - [`DevUtilsProvider`]: 100% offline `uuid`, `b64`, `url`, `jwt`, `sha256`, `json`, and concealed CSPRNG `pw`.

pub mod dev_utils;
pub mod quicklinks;
pub mod shell;
pub mod smart_eval;
pub mod ssh;
pub mod system_actions;
pub mod task_manager;
pub mod translator;

pub use dev_utils::{
    DEFAULT_PASSWORD_LEN, DEV_UTILS_PROVIDER_ID, DecodedJwt, DevUtilsProvider, MAX_PASSWORD_LEN,
    MIN_PASSWORD_LEN, decode_jwt_offline, generate_password, sha256_hex, try_decode_base64_utf8,
    try_url_decode,
};
pub use quicklinks::{
    QUICKLINKS_PROVIDER_ID, QuicklinkSpec, QuicklinksConfig, QuicklinksProvider,
    default_quicklinks, render_quicklink_url,
};
pub use shell::{
    QUICK_SHELL_PROVIDER_ID, QuickShellConfig, QuickShellProvider, SHELL_HISTORY_NAMESPACE,
    classify_command_risk,
};
pub use smart_eval::{
    CURRENCY_CACHE_KEY, CURRENCY_CACHE_NAMESPACE, CURRENCY_CACHE_TTL, CachedCurrencyRates,
    ColorEval, CurrencyConversion, CurrencyQuery, CurrencyRefreshResult,
    DEFAULT_FALLBACK_RATES_URL, DEFAULT_PRIMARY_RATES_URL, RadixEval, SMART_EVAL_PROVIDER_ID,
    SearchPatchSink, SmartEvalConfig, SmartEvalProvider, TimestampEval, UnitConversion,
    baseline_rates_usd, civil_from_days, days_from_civil, evaluate_radix, evaluate_timestamp,
    evaluate_timestamp_at, evaluate_unit_conversion, format_iso8601, lookup_timezone, parse_color,
    parse_currency_query,
};
pub use ssh::{
    SSH_HOSTS_PROVIDER_ID, SshHostEntry, SshHostsProvider, default_ssh_config_path,
    parse_ssh_config,
};
pub use system_actions::{
    ACTION_COPY_LAN_IP, ACTION_EMPTY_TRASH, ACTION_LOCK_SCREEN, ACTION_RESTART_SHELL_UI,
    ACTION_SLEEP, ACTION_TOGGLE_APPEARANCE, OsSystemActionRunner, SYSTEM_ACTIONS_PROVIDER_ID,
    SystemActionRunner, SystemActionsProvider, detect_local_lan_ip,
};
pub use task_manager::{
    DEFAULT_MAX_OUTPUT_BYTES, DEFAULT_TASK_TIMEOUT, StreamTaskConfig, StreamTaskManager,
};
pub use translator::{
    DEEPL_API_KEY_NAME, DEFAULT_DEEPL_FREE_URL, DEFAULT_DEEPL_PRO_URL, DEFAULT_FREE_TRANSLATE_URL,
    DEFAULT_OPENAI_BASE_URL, DEFAULT_OPENAI_MODEL, OPENAI_API_KEY_NAME, ParsedTranslationQuery,
    TRANSLATION_CACHE_NAMESPACE, TRANSLATOR_PROVIDER_ID, TRANSLATOR_SECRET_NAMESPACE,
    TranslatorBackendKind, TranslatorConfig, TranslatorProvider, is_local_endpoint,
    normalize_lang_code, parse_translation_query,
};
