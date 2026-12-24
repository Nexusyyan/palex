//! Canonical provider, palette item, preview, host effect, and streaming event DTOs.

use serde::{Deserialize, Serialize};

use crate::rpc::SettingFieldSchema;

/// Nine calibrated pastel tones locked to `DESIGN.md` (`04-notion-arc-warm`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PastelTone {
    Sand,
    Sage,
    Sky,
    Lilac,
    Butter,
    Rose,
    Teal,
    Peach,
    #[default]
    Gray,
}

/// Logical category displayed for a palette item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderCategory {
    App,
    Command,
    Clipboard,
    Calculator,
    File,
    Plugin,
}

/// Risk level of an item or action, driving confirmation guards and badge styling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RiskLevel {
    #[default]
    Normal,
    Caution,
    Destructive,
}

/// Rule describing when a provider participates in a palette query.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TriggerRule {
    /// Explicit leading scope prefix tokens (e.g. `["f", "file"]`, `[">", "$"]`).
    Prefix(Vec<String>),
    /// Intent-based instant recognizer (e.g. calculator, currency, color, units).
    IntentMatcher,
    /// Ambient participation once query length reaches at least `min_len`.
    Ambient {
        #[serde(alias = "minLen")]
        min_len: usize,
    },
}

/// Scheduling and debounce policy for a provider's `search` method.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueryPolicy {
    /// Executes immediately in Phase 1.
    #[default]
    Instant,
    /// Executes asynchronously in Phase 2 after debouncing for `ms` milliseconds.
    Debounced { ms: u64 },
    /// Never runs side effects while typing; only executes when submitted.
    OnSubmitOnly,
}

/// Runtime health status reported by a provider for Settings diagnostics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ProviderHealth {
    Ready {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
    Degraded {
        reason: String,
    },
    Unavailable {
        reason: String,
    },
    Disabled,
}

/// Static descriptor returned by every Tier 1 or Tier 2 [`crate::SearchProvider`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderManifest {
    pub id: String,
    pub name: String,
    pub description: String,
    pub version: String,
    #[serde(default)]
    pub triggers: Vec<TriggerRule>,
    #[serde(default)]
    pub policy: QueryPolicy,
    pub timeout_ms: u64,
    #[serde(default)]
    pub permissions: Vec<String>,
    #[serde(default)]
    pub settings_schema: Vec<SettingFieldSchema>,
}

/// Compact pastel badge attached to palette rows or rich previews.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PaletteBadge {
    pub label: String,
    pub tone: PastelTone,
}

/// Executable action offered on a [`ProviderResultItem`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PaletteAction {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shortcut_hint: Option<String>,
    #[serde(default)]
    pub is_default: bool,
    #[serde(default)]
    pub risk: RiskLevel,
}

/// Visual icon reference for a palette row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum IconRef {
    CachedPath {
        path: String,
    },
    Builtin {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tone: Option<PastelTone>,
    },
    ExtBadge {
        ext: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tone: Option<PastelTone>,
    },
    DataUrl {
        url: String,
    },
}

/// Right-hand detail pane payload rendered by `PaletteDetailPane`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", rename_all_fields = "camelCase")]
pub enum DetailView {
    FileMeta {
        path: String,
        is_dir: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        size_bytes: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        modified_ms: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        extension: Option<String>,
    },
    Translation {
        source_lang: String,
        target_lang: String,
        source_text: String,
        translated_text: String,
        provider_label: String,
        #[serde(default)]
        cached: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    ColorSwatch {
        hex: String,
        rgb: String,
        hsl: String,
    },
    RichText {
        title: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subtitle: Option<String>,
        body: String,
        #[serde(default)]
        mono: bool,
        #[serde(default)]
        badges: Vec<PaletteBadge>,
    },
    TerminalStream {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task_id: Option<String>,
        command: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
        #[serde(default)]
        stdout: String,
        #[serde(default)]
        stderr: String,
        #[serde(default)]
        running: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        duration_ms: Option<u64>,
    },
}

/// Scoped trigger pill displayed inside the search input header.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScopeBadgeDto {
    pub id: String,
    pub trigger: String,
    pub label: String,
    pub tone: PastelTone,
}

/// Canonical search result item emitted by any provider.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderResultItem {
    pub id: String,
    pub provider_id: String,
    pub title: String,
    pub subtitle: String,
    pub category: ProviderCategory,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub badge: Option<PaletteBadge>,
    #[serde(default)]
    pub score: u32,
    #[serde(default)]
    pub match_indices: Vec<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<IconRef>,
    #[serde(default)]
    pub actions: Vec<PaletteAction>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<DetailView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<serde_json::Value>,
    #[serde(default)]
    pub highlight_card: bool,
    #[serde(default)]
    pub risk: RiskLevel,
}

/// Inline confirmation banner metadata returned before running destructive actions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfirmationPrompt {
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_preview: Option<String>,
}

fn default_true() -> bool {
    true
}

/// Declarative effect returned by [`crate::SearchProvider::execute`] for the host to perform.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", rename_all_fields = "camelCase")]
pub enum HostEffect {
    CopyText {
        text: String,
        #[serde(default = "default_true")]
        record_history: bool,
        message: String,
    },
    HidePalette {
        action: String,
        message: String,
    },
    OpenSettings {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        section: Option<String>,
    },
    Toast {
        action: String,
        message: String,
    },
    KeepOpenDetail {
        action: String,
        message: String,
        detail: DetailView,
    },
    StartStreamCommand {
        command: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
    },
    ReplaceInput {
        query: String,
        message: String,
    },
    LaunchExternalTerminal {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        command: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        argv: Option<Vec<String>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
        message: String,
    },
    NeedsConfirmation {
        prompt: ConfirmationPrompt,
    },
    OpenUrlOrPath {
        target: String,
        message: String,
    },
    RevealPath {
        path: String,
        message: String,
    },
}

/// Incremental Phase 2 search patch pushed over `palex://search-patch`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchPatchEvent {
    pub query_id: u64,
    pub provider_id: String,
    pub items: Vec<ProviderResultItem>,
    pub done: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Streaming shell output chunk pushed over `palex://task-stream`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskStreamEvent {
    pub task_id: String,
    pub command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    pub chunk: String,
    /// Output stream identifier: `"stdout"` or `"stderr"`.
    pub stream: String,
    pub done: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn serializes_enum_casing_and_tags_accurately() {
        assert_eq!(serde_json::to_value(PastelTone::Butter).unwrap(), json!("butter"));
        assert_eq!(
            serde_json::to_value(ProviderCategory::File).unwrap(),
            json!("file")
        );
        assert_eq!(RiskLevel::default(), RiskLevel::Normal);
        assert_eq!(
            serde_json::to_value(RiskLevel::Destructive).unwrap(),
            json!("destructive")
        );

        let health = ProviderHealth::Ready {
            detail: Some("v1.5 pipe".to_string()),
        };
        assert_eq!(
            serde_json::to_value(&health).unwrap(),
            json!({ "state": "ready", "detail": "v1.5 pipe" })
        );
        assert_eq!(
            serde_json::to_value(ProviderHealth::Disabled).unwrap(),
            json!({ "state": "disabled" })
        );

        let icon = IconRef::ExtBadge {
            ext: "rs".to_string(),
            tone: Some(PastelTone::Peach),
        };
        assert_eq!(
            serde_json::to_value(&icon).unwrap(),
            json!({ "kind": "ext_badge", "ext": "rs", "tone": "peach" })
        );
    }

    #[test]
    fn detail_view_roundtrips_with_snake_tag_and_camel_fields() {
        let views = vec![
            DetailView::FileMeta {
                path: "/tmp/report.pdf".to_string(),
                is_dir: false,
                size_bytes: Some(2048),
                modified_ms: Some(1_700_000_000_000),
                extension: Some("pdf".to_string()),
            },
            DetailView::Translation {
                source_lang: "en".to_string(),
                target_lang: "zh-CN".to_string(),
                source_text: "hello".to_string(),
                translated_text: "hi".to_string(),
                provider_label: "Free".to_string(),
                cached: true,
                note: None,
            },
            DetailView::ColorSwatch {
                hex: "#CF4529".to_string(),
                rgb: "rgb(207, 69, 41)".to_string(),
                hsl: "hsl(10, 67%, 49%)".to_string(),
            },
            DetailView::RichText {
                title: "JWT".to_string(),
                subtitle: Some("Valid".to_string()),
                body: "{\"sub\":\"123\"}".to_string(),
                mono: true,
                badges: vec![PaletteBadge {
                    label: "HS256".to_string(),
                    tone: PastelTone::Sage,
                }],
            },
            DetailView::TerminalStream {
                task_id: Some("task-1".to_string()),
                command: "git status".to_string(),
                cwd: Some("/workspace".to_string()),
                stdout: "clean".to_string(),
                stderr: String::new(),
                running: false,
                exit_code: Some(0),
                duration_ms: Some(42),
            },
        ];

        for view in views {
            let encoded = serde_json::to_value(&view).expect("serialize detail view");
            assert!(encoded.get("kind").is_some());
            let decoded: DetailView =
                serde_json::from_value(encoded.clone()).expect("deserialize detail view");
            assert_eq!(decoded, view);
        }

        let file_json = serde_json::to_value(&DetailView::FileMeta {
            path: "/a".to_string(),
            is_dir: true,
            size_bytes: None,
            modified_ms: Some(123),
            extension: None,
        })
        .unwrap();
        assert_eq!(
            file_json,
            json!({
                "kind": "file_meta",
                "path": "/a",
                "isDir": true,
                "modifiedMs": 123
            })
        );
    }

    #[test]
    fn provider_result_item_and_events_serialize_as_camel_case() {
        let item = ProviderResultItem {
            id: "file:1".to_string(),
            provider_id: "files".to_string(),
            title: "README.md".to_string(),
            subtitle: "/workspace/README.md".to_string(),
            category: ProviderCategory::File,
            badge: Some(PaletteBadge {
                label: "MD".to_string(),
                tone: PastelTone::Sand,
            }),
            score: 900,
            match_indices: vec![0, 1, 2],
            icon: Some(IconRef::Builtin {
                name: "file".to_string(),
                tone: Some(PastelTone::Sky),
            }),
            actions: vec![PaletteAction {
                id: "open".to_string(),
                label: "Open".to_string(),
                shortcut_hint: Some("Enter".to_string()),
                is_default: true,
                risk: RiskLevel::Normal,
            }],
            preview: None,
            payload: Some(json!({ "path": "/workspace/README.md" })),
            highlight_card: false,
            risk: RiskLevel::Normal,
        };

        let patch = SearchPatchEvent {
            query_id: 7,
            provider_id: "files".to_string(),
            items: vec![item.clone()],
            done: true,
            error: None,
        };

        let val = serde_json::to_value(&patch).unwrap();
        assert_eq!(val["queryId"], 7);
        assert_eq!(val["providerId"], "files");
        assert_eq!(val["items"][0]["providerId"], "files");
        assert_eq!(val["items"][0]["matchIndices"], json!([0, 1, 2]));
        assert_eq!(val["items"][0]["highlightCard"], false);
        assert_eq!(val["items"][0]["actions"][0]["shortcutHint"], "Enter");
        assert_eq!(val["items"][0]["actions"][0]["isDefault"], true);

        let decoded: SearchPatchEvent = serde_json::from_value(val).unwrap();
        assert_eq!(decoded, patch);

        let stream = TaskStreamEvent {
            task_id: "t1".to_string(),
            command: "echo hi".to_string(),
            cwd: None,
            chunk: "hi\n".to_string(),
            stream: "stdout".to_string(),
            done: true,
            exit_code: Some(0),
            duration_ms: Some(15),
        };
        let stream_val = serde_json::to_value(&stream).unwrap();
        assert_eq!(stream_val["taskId"], "t1");
        assert_eq!(stream_val["exitCode"], 0);
        assert_eq!(stream_val["durationMs"], 15);
        assert_eq!(
            serde_json::from_value::<TaskStreamEvent>(stream_val).unwrap(),
            stream
        );
    }

    #[test]
    fn host_effect_and_trigger_rules_roundtrip() {
        let effect = HostEffect::NeedsConfirmation {
            prompt: ConfirmationPrompt {
                prompt: "Run destructive command?".to_string(),
                command_preview: Some("rm -rf /tmp/demo".to_string()),
            },
        };
        let encoded = serde_json::to_value(&effect).unwrap();
        assert_eq!(encoded["kind"], "needs_confirmation");
        assert_eq!(encoded["prompt"]["commandPreview"], "rm -rf /tmp/demo");
        assert_eq!(
            serde_json::from_value::<HostEffect>(encoded).unwrap(),
            effect
        );

        let rules = vec![
            TriggerRule::Prefix(vec!["f".to_string(), "file".to_string()]),
            TriggerRule::IntentMatcher,
            TriggerRule::Ambient { min_len: 2 },
        ];
        let rules_json = serde_json::to_value(&rules).unwrap();
        assert_eq!(
            serde_json::from_value::<Vec<TriggerRule>>(rules_json).unwrap(),
            rules
        );

        // Verify camelCase alias on Ambient min_len also deserializes cleanly.
        let alias_rule: TriggerRule =
            serde_json::from_value(json!({ "ambient": { "minLen": 3 } })).unwrap();
        assert_eq!(alias_rule, TriggerRule::Ambient { min_len: 3 });

        let policy = QueryPolicy::Debounced { ms: 120 };
        let policy_val = serde_json::to_value(policy).unwrap();
        assert_eq!(policy_val, json!({ "debounced": { "ms": 120 } }));
        assert_eq!(
            serde_json::from_value::<QueryPolicy>(policy_val).unwrap(),
            policy
        );
    }
}
