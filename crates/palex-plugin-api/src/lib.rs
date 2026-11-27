//! Shared provider contracts, wire DTOs, SQLite TTL key-value cache, and
//! NDJSON JSON-RPC 2.0 schemas for Palex Tier 1 and Tier 2 search providers.

pub mod error;
pub mod kv_cache;
pub mod provider;
pub mod rpc;
pub mod types;

pub use error::{PluginError, PluginResult};
pub use kv_cache::{DEFAULT_KV_MAX_ENTRIES, KvCache};
pub use provider::{ExecuteContext, HostContext, SearchContext, SearchProvider};
pub use rpc::{
    DEFAULT_PLUGIN_IDLE_TIMEOUT_MS, DEFAULT_PLUGIN_TIMEOUT_MS, JSONRPC_VERSION,
    PluginManifestFile, RPC_INTERNAL_ERROR, RPC_INVALID_PARAMS, RPC_INVALID_REQUEST,
    RPC_METHOD_NOT_FOUND, RPC_PARSE_ERROR, RpcError, RpcRequest, RpcResponse, SettingFieldKind,
    SettingFieldSchema, SettingOption,
};
pub use types::{
    ConfirmationPrompt, DetailView, HostEffect, IconRef, PaletteAction, PaletteBadge, PastelTone,
    ProviderCategory, ProviderHealth, ProviderManifest, ProviderResultItem, QueryPolicy,
    RiskLevel, ScopeBadgeDto, SearchPatchEvent, TaskStreamEvent, TriggerRule,
};
