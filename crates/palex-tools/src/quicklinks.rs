//! Configurable web quicklinks provider (`{query}` URL templates with
//! RFC-3986 / form-urlencoded substitution and frecency ranking).

use std::sync::RwLock;

use async_trait::async_trait;
use palex_core::fuzzy_score_text;
use palex_plugin_api::{
    ExecuteContext, HostContext, HostEffect, IconRef, PaletteAction, PaletteBadge, PastelTone,
    PluginError, ProviderCategory, ProviderHealth, ProviderManifest, ProviderResultItem,
    QueryPolicy, RiskLevel, SearchContext, SearchProvider, TriggerRule,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use url::form_urlencoded;

/// Canonical provider ID for [`QuicklinksProvider`].
pub const QUICKLINKS_PROVIDER_ID: &str = "builtin.quicklinks";

/// Single quicklink definition (`{query}` placeholder receives URL-encoded args).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuicklinkSpec {
    pub id: String,
    pub keyword: String,
    pub title: String,
    pub url_template: String,
}

/// Runtime configuration for [`QuicklinksProvider`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuicklinksConfig {
    pub enabled: bool,
    pub items: Vec<QuicklinkSpec>,
}

impl Default for QuicklinksConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            items: default_quicklinks(),
        }
    }
}

/// Returns the default set of everyday developer & search quicklinks.
pub fn default_quicklinks() -> Vec<QuicklinkSpec> {
    vec![
        QuicklinkSpec {
            id: "quicklink-g".to_string(),
            keyword: "g".to_string(),
            title: "Google Search".to_string(),
            url_template: "https://www.google.com/search?q={query}".to_string(),
        },
        QuicklinkSpec {
            id: "quicklink-gh".to_string(),
            keyword: "gh".to_string(),
            title: "GitHub Search".to_string(),
            url_template: "https://github.com/search?q={query}".to_string(),
        },
        QuicklinkSpec {
            id: "quicklink-ddg".to_string(),
            keyword: "ddg".to_string(),
            title: "DuckDuckGo".to_string(),
            url_template: "https://duckduckgo.com/?q={query}".to_string(),
        },
        QuicklinkSpec {
            id: "quicklink-wiki".to_string(),
            keyword: "wiki".to_string(),
            title: "Wikipedia".to_string(),
            url_template: "https://en.wikipedia.org/w/index.php?search={query}".to_string(),
        },
        QuicklinkSpec {
            id: "quicklink-mdn".to_string(),
            keyword: "mdn".to_string(),
            title: "MDN Web Docs".to_string(),
            url_template: "https://developer.mozilla.org/en-US/search?q={query}".to_string(),
        },
        QuicklinkSpec {
            id: "quicklink-crates".to_string(),
            keyword: "crates".to_string(),
            title: "Crates.io".to_string(),
            url_template: "https://crates.io/search?q={query}".to_string(),
        },
        QuicklinkSpec {
            id: "quicklink-yt".to_string(),
            keyword: "yt".to_string(),
            title: "YouTube".to_string(),
            url_template: "https://www.youtube.com/results?search_query={query}".to_string(),
        },
    ]
}

/// Renders `url_template` by URL-encoding `query` into `{query}` using
/// `url::form_urlencoded::byte_serialize`.
pub fn render_quicklink_url(url_template: &str, query: &str) -> String {
    let encoded: String = form_urlencoded::byte_serialize(query.trim().as_bytes()).collect();
    if url_template.contains("{query}") {
        url_template.replace("{query}", &encoded)
    } else {
        url_template.to_string()
    }
}

fn quicklink_home_url(url_template: &str) -> String {
    if let Ok(parsed) = url::Url::parse(&url_template.replace("{query}", ""))
        && let Some(host) = parsed.host_str()
    {
        return match parsed.port() {
            Some(port) => format!("{}://{host}:{port}", parsed.scheme()),
            None => format!("{}://{host}", parsed.scheme()),
        };
    }
    url_template.replace("{query}", "")
}

/// Tier 1 built-in web quicklinks search provider.
pub struct QuicklinksProvider {
    manifest: ProviderManifest,
    config: RwLock<QuicklinksConfig>,
}

impl QuicklinksProvider {
    /// Creates a new `QuicklinksProvider` from `config`.
    pub fn new(config: QuicklinksConfig) -> Self {
        let keywords: Vec<String> = config
            .items
            .iter()
            .map(|item| item.keyword.trim().to_ascii_lowercase())
            .filter(|k| !k.is_empty())
            .collect();

        let mut triggers = Vec::new();
        if !keywords.is_empty() {
            triggers.push(TriggerRule::Prefix(keywords));
        }
        triggers.push(TriggerRule::Ambient { min_len: 1 });

        Self {
            manifest: ProviderManifest {
                id: QUICKLINKS_PROVIDER_ID.to_string(),
                name: "Web Quicklinks".to_string(),
                description: "Launch customizable web searches with short keyword prefixes."
                    .to_string(),
                version: env!("CARGO_PKG_VERSION").to_string(),
                triggers,
                policy: QueryPolicy::Instant,
                timeout_ms: 100,
                permissions: vec!["open_url".to_string()],
                settings_schema: Vec::new(),
            },
            config: RwLock::new(config),
        }
    }

    /// Hot-updates the quicklink configuration.
    pub fn update_config(&self, config: QuicklinksConfig) {
        if let Ok(mut guard) = self.config.write() {
            *guard = config;
        }
    }

    /// Returns a snapshot of the current quicklinks configuration.
    pub fn config(&self) -> QuicklinksConfig {
        self.config
            .read()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }
}

impl Default for QuicklinksProvider {
    fn default() -> Self {
        Self::new(QuicklinksConfig::default())
    }
}

#[async_trait]
impl SearchProvider for QuicklinksProvider {
    fn manifest(&self) -> &ProviderManifest {
        &self.manifest
    }

    async fn search(
        &self,
        ctx: &SearchContext,
        host: &dyn HostContext,
    ) -> Result<Vec<ProviderResultItem>, PluginError> {
        let cfg = self.config();
        if !cfg.enabled || cfg.items.is_empty() {
            return Ok(Vec::new());
        }

        let raw = ctx.raw_query.trim();
        if raw.is_empty() && ctx.active_scope.is_none() {
            return Ok(Vec::new());
        }

        let mut results: Vec<ProviderResultItem> = Vec::new();

        // 1. Check explicit prefix match (`<keyword> <query>` or active scope).
        let (prefix_kw, prefix_arg) = if let Some(scope) = ctx.active_scope.as_deref() {
            (scope.trim().to_ascii_lowercase(), ctx.scoped_query.trim())
        } else if let Some((first, rest)) = raw.split_once(char::is_whitespace) {
            (first.trim().to_ascii_lowercase(), rest.trim())
        } else {
            (raw.to_ascii_lowercase(), "")
        };

        if let Some(spec) = cfg
            .items
            .iter()
            .find(|item| item.keyword.eq_ignore_ascii_case(&prefix_kw))
        {
            let frecency_id = format!("quicklink:{}", spec.id);
            let boost = host.frecency_boost(&frecency_id);
            let has_placeholder = spec.url_template.contains("{query}");

            if !prefix_arg.is_empty() || !has_placeholder {
                let target_url = render_quicklink_url(&spec.url_template, prefix_arg);
                let title = if prefix_arg.is_empty() {
                    spec.title.clone()
                } else {
                    format!("{}: {prefix_arg}", spec.title)
                };
                results.push(ProviderResultItem {
                    id: format!("quicklink:{}:{}", spec.id, prefix_arg),
                    provider_id: QUICKLINKS_PROVIDER_ID.to_string(),
                    title,
                    subtitle: target_url.clone(),
                    category: ProviderCategory::Command,
                    badge: Some(PaletteBadge {
                        label: spec.keyword.to_ascii_uppercase(),
                        tone: PastelTone::Sky,
                    }),
                    score: 920u32.saturating_add(boost),
                    match_indices: Vec::new(),
                    icon: Some(IconRef::Builtin {
                        name: "globe".to_string(),
                        tone: Some(PastelTone::Sky),
                    }),
                    actions: vec![
                        PaletteAction {
                            id: "open".to_string(),
                            label: "Open in Browser".to_string(),
                            shortcut_hint: Some("Enter".to_string()),
                            is_default: true,
                            risk: RiskLevel::Normal,
                        },
                        PaletteAction {
                            id: "copy_url".to_string(),
                            label: "Copy URL".to_string(),
                            shortcut_hint: Some("Cmd+C".to_string()),
                            is_default: false,
                            risk: RiskLevel::Normal,
                        },
                    ],
                    preview: None,
                    payload: Some(json!({
                        "url": target_url,
                        "homeUrl": quicklink_home_url(&spec.url_template),
                        "keyword": spec.keyword,
                        "title": spec.title,
                        "frecencyId": frecency_id,
                    })),
                    highlight_card: false,
                    risk: RiskLevel::Normal,
                });
                return Ok(results);
            }

            // Exact keyword typed with no query yet -> prompt to type query (or open home).
            let home_url = quicklink_home_url(&spec.url_template);
            results.push(ProviderResultItem {
                id: format!("quicklink:{}:prompt", spec.id),
                provider_id: QUICKLINKS_PROVIDER_ID.to_string(),
                title: format!("Search {}", spec.title),
                subtitle: format!("Type `{} <query>` to search, or Shift+Enter to open {home_url}", spec.keyword),
                category: ProviderCategory::Command,
                badge: Some(PaletteBadge {
                    label: spec.keyword.to_ascii_uppercase(),
                    tone: PastelTone::Sky,
                }),
                score: 760u32.saturating_add(boost),
                match_indices: Vec::new(),
                icon: Some(IconRef::Builtin {
                    name: "globe".to_string(),
                    tone: Some(PastelTone::Sky),
                }),
                actions: vec![
                    PaletteAction {
                        id: "replace".to_string(),
                        label: "Start Search".to_string(),
                        shortcut_hint: Some("Enter".to_string()),
                        is_default: true,
                        risk: RiskLevel::Normal,
                    },
                    PaletteAction {
                        id: "open_home".to_string(),
                        label: "Open Homepage".to_string(),
                        shortcut_hint: Some("Shift+Enter".to_string()),
                        is_default: false,
                        risk: RiskLevel::Normal,
                    },
                ],
                preview: None,
                payload: Some(json!({
                    "url": home_url,
                    "homeUrl": home_url,
                    "keyword": spec.keyword,
                    "title": spec.title,
                    "frecencyId": frecency_id,
                })),
                highlight_card: false,
                risk: RiskLevel::Normal,
            });
            return Ok(results);
        }

        // 2. Ambient keyword / title discovery when query has no whitespace.
        if ctx.active_scope.is_none() && !raw.contains(char::is_whitespace) {
            for spec in &cfg.items {
                let kw_match = fuzzy_score_text(raw, &spec.keyword);
                let title_match = fuzzy_score_text(raw, &spec.title);
                let best = match (kw_match, title_match) {
                    (Some((ks, _)), Some((ts, t_idx))) => {
                        if ts >= ks {
                            Some((ts, t_idx))
                        } else {
                            Some((ks, Vec::new()))
                        }
                    }
                    (Some((ks, _)), None) => Some((ks, Vec::new())),
                    (None, Some((ts, t_idx))) => Some((ts, t_idx)),
                    (None, None) => None,
                };

                if let Some((raw_score, match_indices)) = best {
                    let frecency_id = format!("quicklink:{}", spec.id);
                    let boost = host.frecency_boost(&frecency_id);
                    let scaled = (raw_score * 55 / 100).saturating_add(120).saturating_add(boost);
                    let home_url = quicklink_home_url(&spec.url_template);
                    let has_placeholder = spec.url_template.contains("{query}");
                    let default_action_id = if has_placeholder { "replace" } else { "open" };
                    let default_label = if has_placeholder {
                        "Use Quicklink"
                    } else {
                        "Open in Browser"
                    };

                    results.push(ProviderResultItem {
                        id: format!("quicklink:{}:ambient", spec.id),
                        provider_id: QUICKLINKS_PROVIDER_ID.to_string(),
                        title: spec.title.clone(),
                        subtitle: format!("Keyword `{}` -> {}", spec.keyword, spec.url_template),
                        category: ProviderCategory::Command,
                        badge: Some(PaletteBadge {
                            label: spec.keyword.to_ascii_uppercase(),
                            tone: PastelTone::Sky,
                        }),
                        score: scaled,
                        match_indices,
                        icon: Some(IconRef::Builtin {
                            name: "globe".to_string(),
                            tone: Some(PastelTone::Sky),
                        }),
                        actions: vec![
                            PaletteAction {
                                id: default_action_id.to_string(),
                                label: default_label.to_string(),
                                shortcut_hint: Some("Enter".to_string()),
                                is_default: true,
                                risk: RiskLevel::Normal,
                            },
                            PaletteAction {
                                id: "open_home".to_string(),
                                label: "Open Homepage".to_string(),
                                shortcut_hint: Some("Shift+Enter".to_string()),
                                is_default: false,
                                risk: RiskLevel::Normal,
                            },
                        ],
                        preview: None,
                        payload: Some(json!({
                            "url": if has_placeholder { home_url.clone() } else { spec.url_template.clone() },
                            "homeUrl": home_url,
                            "keyword": spec.keyword,
                            "title": spec.title,
                            "frecencyId": frecency_id,
                        })),
                        highlight_card: false,
                        risk: RiskLevel::Normal,
                    });
                }
            }

            results.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.title.cmp(&b.title)));
            if ctx.limit > 0 && results.len() > ctx.limit {
                results.truncate(ctx.limit);
            }
        }

        Ok(results)
    }

    async fn execute(
        &self,
        ctx: &ExecuteContext,
        host: &dyn HostContext,
    ) -> Result<HostEffect, PluginError> {
        let keyword = ctx
            .payload
            .get("keyword")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        let title = ctx
            .payload
            .get("title")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("Quicklink");
        let frecency_id = ctx
            .payload
            .get("frecencyId")
            .and_then(serde_json::Value::as_str);

        match ctx.action_id.as_str() {
            "replace" => Ok(HostEffect::ReplaceInput {
                query: format!("{keyword} "),
                message: format!("Enter query for {title}"),
            }),
            "copy_url" => {
                let url = ctx
                    .payload
                    .get("url")
                    .and_then(serde_json::Value::as_str)
                    .ok_or_else(|| PluginError::InvalidInput("missing quicklink url".to_string()))?;
                Ok(HostEffect::CopyText {
                    text: url.to_string(),
                    record_history: true,
                    message: format!("Copied {title} URL"),
                })
            }
            "open_home" => {
                let target = ctx
                    .payload
                    .get("homeUrl")
                    .or_else(|| ctx.payload.get("url"))
                    .and_then(serde_json::Value::as_str)
                    .ok_or_else(|| {
                        PluginError::InvalidInput("missing quicklink homepage url".to_string())
                    })?;
                if let Some(fid) = frecency_id {
                    host.record_frecency(fid);
                }
                Ok(HostEffect::OpenUrlOrPath {
                    target: target.to_string(),
                    message: format!("Opened {title}"),
                })
            }
            _ => {
                let target = ctx
                    .payload
                    .get("url")
                    .and_then(serde_json::Value::as_str)
                    .ok_or_else(|| PluginError::InvalidInput("missing quicklink url".to_string()))?;
                if let Some(fid) = frecency_id {
                    host.record_frecency(fid);
                }
                Ok(HostEffect::OpenUrlOrPath {
                    target: target.to_string(),
                    message: format!("Opened {title}"),
                })
            }
        }
    }

    async fn health(&self, _host: &dyn HostContext) -> ProviderHealth {
        let cfg = self.config();
        if !cfg.enabled {
            return ProviderHealth::Disabled;
        }
        ProviderHealth::Ready {
            detail: Some(format!("{} quicklinks configured", cfg.items.len())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_quicklink_query_safely() {
        let url = render_quicklink_url(
            "https://github.com/search?q={query}",
            "tauri v2 & rust+ipc",
        );
        assert_eq!(
            url,
            "https://github.com/search?q=tauri+v2+%26+rust%2Bipc"
        );
    }

    #[test]
    fn extracts_home_origin_cleanly() {
        assert_eq!(
            quicklink_home_url("https://crates.io/search?q={query}"),
            "https://crates.io"
        );
    }
}
