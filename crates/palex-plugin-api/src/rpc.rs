//! NDJSON JSON-RPC 2.0 wire types and external Tier 2 plugin manifest schemas.

use serde::{Deserialize, Serialize};

use crate::error::PluginError;
use crate::types::{ProviderManifest, QueryPolicy, TriggerRule};

/// JSON-RPC protocol version identifier.
pub const JSONRPC_VERSION: &str = "2.0";

/// Standard JSON-RPC 2.0 parse error code.
pub const RPC_PARSE_ERROR: i64 = -32700;

/// Standard JSON-RPC 2.0 invalid request error code.
pub const RPC_INVALID_REQUEST: i64 = -32600;

/// Standard JSON-RPC 2.0 method not found error code.
pub const RPC_METHOD_NOT_FOUND: i64 = -32601;

/// Standard JSON-RPC 2.0 invalid params error code.
pub const RPC_INVALID_PARAMS: i64 = -32602;

/// Standard JSON-RPC 2.0 internal error code.
pub const RPC_INTERNAL_ERROR: i64 = -32603;

/// Default timeout for a Tier 2 external plugin RPC call (milliseconds).
pub const DEFAULT_PLUGIN_TIMEOUT_MS: u64 = 1_500;

/// Default idle TTL before reaping a Tier 2 external plugin process (milliseconds).
pub const DEFAULT_PLUGIN_IDLE_TIMEOUT_MS: u64 = 30_000;

fn default_jsonrpc_version() -> String {
    JSONRPC_VERSION.to_string()
}

fn default_plugin_timeout_ms() -> u64 {
    DEFAULT_PLUGIN_TIMEOUT_MS
}

fn default_plugin_idle_timeout_ms() -> u64 {
    DEFAULT_PLUGIN_IDLE_TIMEOUT_MS
}

/// JSON-RPC 2.0 request or notification (when `id` is `None`) serialized as NDJSON.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RpcRequest {
    #[serde(default = "default_jsonrpc_version")]
    pub jsonrpc: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<serde_json::Value>,
    pub method: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<serde_json::Value>,
}

impl RpcRequest {
    /// Builds a JSON-RPC 2.0 request expecting a response matching `id`.
    pub fn new(id: u64, method: impl Into<String>, params: Option<serde_json::Value>) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_string(),
            id: Some(serde_json::Value::from(id)),
            method: method.into(),
            params,
        }
    }

    /// Builds a JSON-RPC 2.0 notification (no response expected).
    pub fn notification(method: impl Into<String>, params: Option<serde_json::Value>) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_string(),
            id: None,
            method: method.into(),
            params,
        }
    }
}

/// Structured JSON-RPC 2.0 error payload.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
}

impl RpcError {
    /// Constructs an [`RpcError`] without extra data.
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }
}

/// JSON-RPC 2.0 response envelope serialized as NDJSON.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RpcResponse {
    #[serde(default = "default_jsonrpc_version")]
    pub jsonrpc: String,
    #[serde(default)]
    pub id: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

impl RpcResponse {
    /// Constructs a successful JSON-RPC 2.0 response.
    pub fn ok(id: Option<serde_json::Value>, result: serde_json::Value) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_string(),
            id,
            result: Some(result),
            error: None,
        }
    }

    /// Constructs an error JSON-RPC 2.0 response.
    pub fn err(id: Option<serde_json::Value>, error: RpcError) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_string(),
            id,
            result: None,
            error: Some(error),
        }
    }

    /// Converts this response into a `Result`, mapping RPC errors into [`PluginError::Rpc`].
    pub fn into_result(self) -> Result<serde_json::Value, PluginError> {
        if let Some(err) = self.error {
            return Err(PluginError::Rpc(format!(
                "json-rpc error {}: {}",
                err.code, err.message
            )));
        }
        Ok(self.result.unwrap_or(serde_json::Value::Null))
    }
}

/// Selectable option for a [`SettingFieldKind::Select`] schema field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingOption {
    pub value: String,
    pub label: String,
}

/// Supported declarative setting input types rendered automatically in Settings UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SettingFieldKind {
    Boolean,
    String,
    Number,
    Select,
    Secret,
}

/// Declarative configuration field advertised by a provider or external plugin manifest.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingFieldSchema {
    pub key: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub kind: SettingFieldKind,
    #[serde(default)]
    pub required: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_value: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<SettingOption>,
}

/// On-disk `manifest.json` schema for a Tier 2 external process plugin.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginManifestFile {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub version: String,
    pub api_version: u32,
    pub entry: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub platforms: Vec<String>,
    #[serde(default)]
    pub triggers: Vec<TriggerRule>,
    #[serde(default)]
    pub policy: QueryPolicy,
    #[serde(default = "default_plugin_timeout_ms")]
    pub timeout_ms: u64,
    #[serde(default = "default_plugin_idle_timeout_ms")]
    pub idle_timeout_ms: u64,
    #[serde(default)]
    pub permissions: Vec<String>,
    #[serde(default)]
    pub settings_schema: Vec<SettingFieldSchema>,
}

impl PluginManifestFile {
    /// Projects this on-disk manifest file into a runtime [`ProviderManifest`].
    pub fn to_provider_manifest(&self) -> ProviderManifest {
        ProviderManifest {
            id: self.id.clone(),
            name: self.name.clone(),
            description: self.description.clone(),
            version: self.version.clone(),
            triggers: self.triggers.clone(),
            policy: self.policy,
            timeout_ms: self.timeout_ms,
            permissions: self.permissions.clone(),
            settings_schema: self.settings_schema.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rpc_request_and_response_roundtrip() {
        let req = RpcRequest::new(42, "query", Some(json!({ "text": "hello" })));
        let line = serde_json::to_string(&req).expect("serialize request");
        assert!(!line.contains('\n'));
        let decoded: RpcRequest = serde_json::from_str(&line).expect("deserialize request");
        assert_eq!(decoded, req);

        let notif = RpcRequest::notification("cancel", Some(json!({ "queryId": 42 })));
        let notif_val = serde_json::to_value(&notif).expect("notif value");
        assert!(notif_val.get("id").is_none());

        let ok = RpcResponse::ok(Some(json!(42)), json!({ "items": [] }));
        assert_eq!(ok.clone().into_result().unwrap(), json!({ "items": [] }));
        let ok_line = serde_json::to_string(&ok).unwrap();
        assert_eq!(serde_json::from_str::<RpcResponse>(&ok_line).unwrap(), ok);

        let err = RpcResponse::err(
            Some(json!(42)),
            RpcError::new(RPC_METHOD_NOT_FOUND, "unknown method"),
        );
        let mapped = err.into_result().expect_err("expected rpc error");
        assert!(matches!(mapped, PluginError::Rpc(msg) if msg.contains("-32601")));
    }

    #[test]
    fn plugin_manifest_file_deserializes_with_defaults_and_settings_schema() {
        let raw = json!({
            "id": "demo-ext",
            "name": "Demo Plugin",
            "description": "External helper",
            "version": "1.0.0",
            "apiVersion": 1,
            "entry": "./plugin.py",
            "args": ["--stdio"],
            "platforms": ["macos", "windows"],
            "triggers": [{ "prefix": ["demo"] }],
            "policy": { "debounced": { "ms": 150 } },
            "permissions": ["clipboard_read"],
            "settingsSchema": [
                {
                    "key": "mode",
                    "label": "Mode",
                    "kind": "select",
                    "required": true,
                    "defaultValue": "fast",
                    "options": [
                        { "value": "fast", "label": "Fast" },
                        { "value": "accurate", "label": "Accurate" }
                    ]
                },
                {
                    "key": "api_key",
                    "label": "API Key",
                    "kind": "secret",
                    "placeholder": "sk-..."
                }
            ]
        });

        let manifest: PluginManifestFile =
            serde_json::from_value(raw).expect("parse plugin manifest");
        assert_eq!(manifest.id, "demo-ext");
        assert_eq!(manifest.api_version, 1);
        assert_eq!(manifest.timeout_ms, DEFAULT_PLUGIN_TIMEOUT_MS);
        assert_eq!(manifest.idle_timeout_ms, DEFAULT_PLUGIN_IDLE_TIMEOUT_MS);
        assert_eq!(manifest.settings_schema.len(), 2);
        assert_eq!(manifest.settings_schema[0].kind, SettingFieldKind::Select);
        assert_eq!(manifest.settings_schema[1].kind, SettingFieldKind::Secret);

        let provider_manifest = manifest.to_provider_manifest();
        assert_eq!(provider_manifest.id, "demo-ext");
        assert_eq!(provider_manifest.settings_schema.len(), 2);
    }
}
