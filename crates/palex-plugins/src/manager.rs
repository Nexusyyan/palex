//! Lifecycle manager for Tier 2 external process plugins under `<plugins_dir>`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use palex_plugin_api::{
    PluginError, ProviderHealth, SearchProvider, SettingFieldSchema, TriggerRule,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::Mutex as AsyncMutex;
use tokio::task::JoinSet;

use crate::manifest::{
    DiscoveredPlugin, InvalidPluginRecord, discover_plugins, format_trigger_labels,
};
use crate::process::ExternalPluginProvider;

/// Settings and diagnostics summary for a discovered Tier 2 external plugin.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalPluginSummary {
    pub id: String,
    pub name: String,
    pub description: String,
    pub version: String,
    pub plugin_dir: PathBuf,
    pub enabled: bool,
    pub running: bool,
    pub triggers: Vec<TriggerRule>,
    pub trigger_labels: Vec<String>,
    pub health: ProviderHealth,
    pub permissions: Vec<String>,
    pub settings_schema: Vec<SettingFieldSchema>,
}

enum ManagedEntry {
    Valid(Arc<ExternalPluginProvider>),
    Invalid(InvalidPluginRecord),
}

/// Manages discovery, configuration reload, status export, and shutdown of Tier 2 plugins.
pub struct PluginManager {
    plugins_dir: PathBuf,
    idle_timeout_override: Option<Duration>,
    reload_lock: AsyncMutex<()>,
    entries: RwLock<Vec<ManagedEntry>>,
}

impl PluginManager {
    /// Creates a manager bound to `<plugins_dir>` without scanning or spawning anything yet.
    pub fn new(plugins_dir: impl Into<PathBuf>) -> Self {
        Self {
            plugins_dir: plugins_dir.into(),
            idle_timeout_override: None,
            reload_lock: AsyncMutex::new(()),
            entries: RwLock::new(Vec::new()),
        }
    }

    /// Overrides the idle TTL reap timeout for all providers managed by this instance.
    pub fn with_idle_timeout_override(mut self, timeout: Duration) -> Self {
        self.idle_timeout_override = Some(timeout);
        self
    }

    /// Returns the root `<plugins_dir>` managed by this instance.
    pub fn plugins_dir(&self) -> &Path {
        &self.plugins_dir
    }

    /// Shuts down any previously live child processes, re-discovers `<plugins_dir>`,
    /// applies disabled IDs and per-plugin configs, and returns fresh summaries.
    ///
    /// Discovery never spawns any child process.
    pub async fn reload(
        &self,
        disabled_ids: &[String],
        plugin_configs: &BTreeMap<String, Value>,
    ) -> Result<Vec<ExternalPluginSummary>, PluginError> {
        let _reload_guard = self.reload_lock.lock().await;

        let previous_providers = self.take_valid_providers();
        shutdown_providers_concurrently(previous_providers).await;

        let discovered = discover_plugins(&self.plugins_dir)?;
        let disabled_set: BTreeSet<&str> = disabled_ids.iter().map(String::as_str).collect();

        let mut next_entries = Vec::with_capacity(discovered.len());
        for entry in discovered {
            match entry {
                DiscoveredPlugin::Valid(validated) => {
                    let plugin_id = validated.manifest.id.clone();
                    let disabled = disabled_set.contains(plugin_id.as_str());
                    let config = plugin_configs
                        .get(&plugin_id)
                        .cloned()
                        .unwrap_or_else(|| Value::Object(Default::default()));
                    let mut provider = ExternalPluginProvider::new(validated, config, disabled);
                    if let Some(override_ttl) = self.idle_timeout_override {
                        provider = provider.with_idle_timeout_override(override_ttl);
                    }
                    next_entries.push(ManagedEntry::Valid(Arc::new(provider)));
                }
                DiscoveredPlugin::Invalid(record) => {
                    next_entries.push(ManagedEntry::Invalid(record));
                }
            }
        }

        {
            let mut guard = self
                .entries
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *guard = next_entries;
        }

        Ok(self.summaries())
    }

    /// Returns all currently enabled valid external providers as trait objects.
    pub fn providers(&self) -> Vec<Arc<dyn SearchProvider>> {
        let guard = self
            .entries
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .iter()
            .filter_map(|entry| match entry {
                ManagedEntry::Valid(provider) if !provider.is_disabled() => {
                    Some(Arc::clone(provider) as Arc<dyn SearchProvider>)
                }
                _ => None,
            })
            .collect()
    }

    /// Returns concrete handles to all valid discovered external plugin providers.
    pub fn external_providers(&self) -> Vec<Arc<ExternalPluginProvider>> {
        let guard = self
            .entries
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .iter()
            .filter_map(|entry| match entry {
                ManagedEntry::Valid(provider) => Some(Arc::clone(provider)),
                ManagedEntry::Invalid(_) => None,
            })
            .collect()
    }

    /// Looks up a specific valid external plugin provider by manifest `id`.
    pub fn get_provider(&self, id: &str) -> Option<Arc<ExternalPluginProvider>> {
        let guard = self
            .entries
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.iter().find_map(|entry| match entry {
            ManagedEntry::Valid(provider) if provider.manifest().id == id => {
                Some(Arc::clone(provider))
            }
            _ => None,
        })
    }

    /// Resets the circuit breaker for a specific plugin ID. Returns `true` if found.
    pub fn reset_circuit_breaker(&self, id: &str) -> bool {
        if let Some(provider) = self.get_provider(id) {
            provider.reset_circuit_breaker();
            true
        } else {
            false
        }
    }

    /// Returns deterministic summaries for all discovered plugins (valid and invalid).
    pub fn summaries(&self) -> Vec<ExternalPluginSummary> {
        let guard = self
            .entries
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        guard
            .iter()
            .map(|entry| match entry {
                ManagedEntry::Valid(provider) => {
                    let manifest = provider.manifest();
                    ExternalPluginSummary {
                        id: manifest.id.clone(),
                        name: manifest.name.clone(),
                        description: manifest.description.clone(),
                        version: manifest.version.clone(),
                        plugin_dir: provider.plugin_dir().to_path_buf(),
                        enabled: !provider.is_disabled(),
                        running: provider.is_running(),
                        triggers: manifest.triggers.clone(),
                        trigger_labels: format_trigger_labels(&manifest.triggers),
                        health: provider.current_health(),
                        permissions: manifest.permissions.clone(),
                        settings_schema: manifest.settings_schema.clone(),
                    }
                }
                ManagedEntry::Invalid(record) => ExternalPluginSummary {
                    id: record.id.clone(),
                    name: record.name.clone(),
                    description: record.description.clone(),
                    version: record.version.clone(),
                    plugin_dir: record.plugin_dir.clone(),
                    enabled: false,
                    running: false,
                    triggers: Vec::new(),
                    trigger_labels: Vec::new(),
                    health: ProviderHealth::Unavailable {
                        reason: record.reason.clone(),
                    },
                    permissions: Vec::new(),
                    settings_schema: Vec::new(),
                },
            })
            .collect()
    }

    /// Gracefully shuts down all live external plugin processes concurrently.
    pub async fn shutdown_all(&self) {
        let providers = self.external_providers();
        shutdown_providers_concurrently(providers).await;
    }

    fn take_valid_providers(&self) -> Vec<Arc<ExternalPluginProvider>> {
        let mut guard = self
            .entries
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .drain(..)
            .filter_map(|entry| match entry {
                ManagedEntry::Valid(provider) => Some(provider),
                ManagedEntry::Invalid(_) => None,
            })
            .collect()
    }
}

async fn shutdown_providers_concurrently(providers: Vec<Arc<ExternalPluginProvider>>) {
    if providers.is_empty() {
        return;
    }
    let mut set = JoinSet::new();
    for provider in providers {
        set.spawn(async move {
            provider.shutdown().await;
        });
    }
    while set.join_next().await.is_some() {}
}
