//! Provider execution contexts and asynchronous `SearchProvider` / `HostContext` traits.

use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::error::PluginError;
use crate::kv_cache::KvCache;
use crate::types::{
    HostEffect, ProviderHealth, ProviderManifest, ProviderResultItem, SearchPatchEvent,
};

/// Context passed into [`SearchProvider::search`] for each user query.
#[derive(Debug, Clone)]
pub struct SearchContext {
    pub query_id: u64,
    pub raw_query: String,
    pub scoped_query: String,
    pub active_scope: Option<String>,
    pub limit: usize,
    pub cancel: CancellationToken,
}

/// Context passed into [`SearchProvider::execute`] when a user invokes an action.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecuteContext {
    pub action_id: String,
    #[serde(default)]
    pub payload: serde_json::Value,
    #[serde(default)]
    pub confirmed: bool,
}

/// Host services exposed to providers (SQLite cache, OS keychain secrets,
/// shared rustls HTTP client, clipboard access, frecency, and patch streaming).
#[async_trait]
pub trait HostContext: Send + Sync {
    /// Returns the shared SQLite WAL key-value cache.
    fn kv_cache(&self) -> Arc<KvCache>;

    /// Looks up a secret scoped to `(provider_id, key)` from OS Keychain / Credential Manager.
    fn get_secret(&self, provider_id: &str, key: &str) -> Result<Option<String>, PluginError>;

    /// Returns `true` if a secret is stored for `(provider_id, key)`.
    fn has_secret(&self, provider_id: &str, key: &str) -> bool;

    /// Returns the shared `rustls` HTTP client configured with bounded timeouts.
    fn http_client(&self) -> &reqwest::Client;

    /// Returns the latest non-concealed text item from clipboard history, if any.
    fn latest_clipboard_text(&self) -> Option<String>;

    /// Copies `text` to the OS clipboard; when `record_history` is `false`,
    /// conceals the entry from clipboard history and cross-device sync.
    fn copy_text(&self, text: &str, record_history: bool) -> Result<(), PluginError>;

    /// Records a selection event for frecency ranking.
    fn record_frecency(&self, item_id: &str);

    /// Computes the current frecency score boost for `item_id`.
    fn frecency_boost(&self, item_id: &str) -> u32;

    /// Emits an incremental Phase 2 search patch to the frontend.
    fn emit_search_patch(&self, patch: SearchPatchEvent);
}

/// Unified asynchronous contract implemented by all Tier 1 and Tier 2 providers.
#[async_trait]
pub trait SearchProvider: Send + Sync {
    /// Returns static manifest metadata describing triggers, policy, and settings schema.
    fn manifest(&self) -> &ProviderManifest;

    /// Evaluates a query and returns scored result items.
    async fn search(
        &self,
        ctx: &SearchContext,
        host: &dyn HostContext,
    ) -> Result<Vec<ProviderResultItem>, PluginError>;

    /// Executes an action on a result item and returns the declarative [`HostEffect`].
    async fn execute(
        &self,
        ctx: &ExecuteContext,
        host: &dyn HostContext,
    ) -> Result<HostEffect, PluginError>;

    /// Reports current operational health for Settings diagnostics.
    async fn health(&self, host: &dyn HostContext) -> ProviderHealth;

    /// Releases any held resources (such as child processes) during host shutdown.
    async fn shutdown(&self) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{PastelTone, ProviderCategory, QueryPolicy, RiskLevel, TriggerRule};
    use serde_json::json;

    struct DummyHost {
        kv: Arc<KvCache>,
        http: reqwest::Client,
    }

    #[async_trait]
    impl HostContext for DummyHost {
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
            Some("clip-sample".to_string())
        }

        fn copy_text(&self, _text: &str, _record_history: bool) -> Result<(), PluginError> {
            Ok(())
        }

        fn record_frecency(&self, _item_id: &str) {}

        fn frecency_boost(&self, _item_id: &str) -> u32 {
            0
        }

        fn emit_search_patch(&self, _patch: SearchPatchEvent) {}
    }

    struct EchoProvider {
        manifest: ProviderManifest,
    }

    #[async_trait]
    impl SearchProvider for EchoProvider {
        fn manifest(&self) -> &ProviderManifest {
            &self.manifest
        }

        async fn search(
            &self,
            ctx: &SearchContext,
            _host: &dyn HostContext,
        ) -> Result<Vec<ProviderResultItem>, PluginError> {
            Ok(vec![ProviderResultItem {
                id: format!("echo:{}", ctx.scoped_query),
                provider_id: self.manifest.id.clone(),
                title: ctx.scoped_query.clone(),
                subtitle: "Echo".to_string(),
                category: ProviderCategory::Plugin,
                badge: Some(crate::types::PaletteBadge {
                    label: "Echo".to_string(),
                    tone: PastelTone::Teal,
                }),
                score: 100,
                match_indices: vec![],
                icon: None,
                actions: vec![],
                preview: None,
                payload: Some(json!({ "text": ctx.scoped_query })),
                highlight_card: false,
                risk: RiskLevel::Normal,
            }])
        }

        async fn execute(
            &self,
            ctx: &ExecuteContext,
            _host: &dyn HostContext,
        ) -> Result<HostEffect, PluginError> {
            Ok(HostEffect::CopyText {
                text: ctx
                    .payload
                    .get("text")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                record_history: true,
                message: "Copied".to_string(),
            })
        }

        async fn health(&self, _host: &dyn HostContext) -> ProviderHealth {
            ProviderHealth::Ready { detail: None }
        }
    }

    #[tokio::test]
    async fn search_provider_trait_object_executes_cleanly() {
        let host = DummyHost {
            kv: Arc::new(KvCache::open_in_memory().expect("open memory kv")),
            http: reqwest::Client::new(),
        };
        let provider: Box<dyn SearchProvider> = Box::new(EchoProvider {
            manifest: ProviderManifest {
                id: "echo".to_string(),
                name: "Echo".to_string(),
                description: "Test echo provider".to_string(),
                version: "0.1.0".to_string(),
                triggers: vec![TriggerRule::Prefix(vec!["echo".to_string()])],
                policy: QueryPolicy::Instant,
                timeout_ms: 500,
                permissions: vec![],
                settings_schema: vec![],
            },
        });

        let ctx = SearchContext {
            query_id: 1,
            raw_query: "echo hello".to_string(),
            scoped_query: "hello".to_string(),
            active_scope: Some("echo".to_string()),
            limit: 10,
            cancel: CancellationToken::new(),
        };

        let items = provider.search(&ctx, &host).await.expect("search");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].title, "hello");

        let effect = provider
            .execute(
                &ExecuteContext {
                    action_id: "copy".to_string(),
                    payload: json!({ "text": "hello" }),
                    confirmed: false,
                },
                &host,
            )
            .await
            .expect("execute");
        assert_eq!(
            effect,
            HostEffect::CopyText {
                text: "hello".to_string(),
                record_history: true,
                message: "Copied".to_string(),
            }
        );

        assert_eq!(
            provider.health(&host).await,
            ProviderHealth::Ready { detail: None }
        );
        provider.shutdown().await;
    }
}
