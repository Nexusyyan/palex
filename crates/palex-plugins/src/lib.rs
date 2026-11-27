//! Tier 2 external process plugin engine for Palex.
//!
//! Discovers `<plugins_dir>/*/manifest.json` without spawning any subprocesses,
//! lazily launches NDJSON JSON-RPC 2.0 stdio child processes on demand, automatically
//! reaps idle processes after `idle_timeout_ms`, and protects the host with a
//! consecutive-failure circuit breaker.

pub mod manager;
pub mod manifest;
pub mod process;

pub use manager::{ExternalPluginSummary, PluginManager};
pub use manifest::{
    DiscoveredPlugin, InvalidPluginRecord, MAX_DISCOVERED_PLUGINS, MAX_IDLE_TIMEOUT_MS,
    MAX_MANIFEST_BYTES, MAX_PLUGIN_ID_LEN, MAX_TIMEOUT_MS, MIN_IDLE_TIMEOUT_MS, MIN_TIMEOUT_MS,
    SUPPORTED_API_VERSION, ValidatedPluginManifest, current_platform, discover_plugins,
    format_trigger_labels, is_valid_plugin_id, validate_manifest,
};
pub use process::{
    CIRCUIT_BREAKER_THRESHOLD, ExternalPluginProvider, MAX_RESPONSE_LINE_BYTES, SHUTDOWN_GRACE_MS,
};
