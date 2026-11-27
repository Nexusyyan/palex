//! Unified local launcher facade combining apps, commands, calculator,
//! fuzzy ranking, frecency weighting, and bounded icon disk caching.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::app_provider::{
    AppEntry, default_app_directories, launch_application, scan_app_directories,
};
use crate::calculator::evaluate_expression;
use crate::command_provider::{BuiltinCommand, builtin_commands};
use crate::frecency::{FrecencyStore, current_epoch_ms};
use crate::fuzzy::fuzzy_score_text;
use crate::icon_cache::IconCache;
use crate::{CoreError, ResultCategory};

const CALCULATOR_PINNED_SCORE: u32 = 10_000;

/// Filter restricting which launcher provider categories are searched.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchFilter {
    /// Include inline calculator, indexed applications, and built-in commands.
    #[default]
    All,
    /// Include indexed applications only.
    Apps,
    /// Include built-in commands only.
    Commands,
}

/// Ranked command palette entry returned by [`LauncherEngine::search`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScoredPaletteEntry {
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub category: ResultCategory,
    pub score: u32,
    pub match_indices: Vec<usize>,
    pub icon_path: Option<String>,
    pub command_id: Option<String>,
    pub app_path: Option<String>,
    pub calculator_value: Option<String>,
}

#[derive(Debug, Clone)]
struct IndexedApp {
    entry: AppEntry,
    icon_path: Option<String>,
}

/// Stateful local launcher engine holding indexed apps, commands, frecency, and icon cache.
#[derive(Debug)]
pub struct LauncherEngine {
    apps: Vec<IndexedApp>,
    commands: Vec<BuiltinCommand>,
    frecency: FrecencyStore,
    icon_cache: Option<IconCache>,
    app_dirs: Vec<PathBuf>,
}

impl LauncherEngine {
    /// Creates a launcher engine configured with default OS app scan directories
    /// and all Phase 1 built-in commands. Call [`Self::refresh_apps`] to populate apps.
    pub fn new(icon_cache: Option<IconCache>, frecency: FrecencyStore) -> Self {
        Self::with_app_dirs(default_app_directories(), icon_cache, frecency)
    }

    /// Creates a launcher engine scanning custom application directories.
    pub fn with_app_dirs(
        app_dirs: Vec<PathBuf>,
        icon_cache: Option<IconCache>,
        frecency: FrecencyStore,
    ) -> Self {
        Self {
            apps: Vec::new(),
            commands: builtin_commands(),
            frecency,
            icon_cache,
            app_dirs,
        }
    }

    /// Rescans configured application directories and caches 64px icons on disk.
    /// Returns the total number of indexed applications.
    pub fn refresh_apps(&mut self) -> usize {
        let discovered = scan_app_directories(&self.app_dirs);
        self.set_apps(discovered);
        self.apps.len()
    }

    /// Replaces the indexed application list directly (resolving cached icons if configured).
    pub fn set_apps(&mut self, apps: Vec<AppEntry>) {
        self.apps = apps
            .into_iter()
            .map(|entry| {
                let icon_path = self
                    .icon_cache
                    .as_ref()
                    .and_then(|cache| cache.resolve_app_icon_best_effort(&entry))
                    .map(|p| p.to_string_lossy().into_owned());
                IndexedApp { entry, icon_path }
            })
            .collect();
    }

    /// Returns the number of currently indexed applications.
    pub fn app_count(&self) -> usize {
        self.apps.len()
    }

    /// Returns references to all indexed applications.
    pub fn apps(&self) -> Vec<&AppEntry> {
        self.apps.iter().map(|a| &a.entry).collect()
    }

    /// Returns all registered built-in commands.
    pub fn commands(&self) -> &[BuiltinCommand] {
        &self.commands
    }

    /// Returns a reference to the frecency store.
    pub fn frecency(&self) -> &FrecencyStore {
        &self.frecency
    }

    /// Returns a mutable reference to the frecency store.
    pub fn frecency_mut(&mut self) -> &mut FrecencyStore {
        &mut self.frecency
    }

    /// Returns a reference to the bounded icon disk cache, if configured.
    pub fn icon_cache(&self) -> Option<&IconCache> {
        self.icon_cache.as_ref()
    }

    /// Looks up the filesystem path of an indexed application by its entry ID.
    pub fn find_app_path(&self, id: &str) -> Option<&Path> {
        self.apps
            .iter()
            .find(|a| a.entry.id == id)
            .map(|a| a.entry.path.as_path())
    }

    /// Records a launch/selection event in the frecency store and persists it if file-backed.
    pub fn record_launch(&mut self, id: &str) -> Result<(), CoreError> {
        self.record_launch_at(id, current_epoch_ms())
    }

    /// Deterministic variant of [`Self::record_launch`] accepting an explicit UTC epoch ms.
    pub fn record_launch_at(&mut self, id: &str, now_ms: i64) -> Result<(), CoreError> {
        self.frecency.record_use_at(id, now_ms);
        self.frecency.save()
    }

    /// Launches an indexed application by its entry ID and records frecency.
    pub fn launch_app_by_id(&mut self, id: &str) -> Result<(), CoreError> {
        let path = self
            .find_app_path(id)
            .ok_or_else(|| CoreError::InvalidPath(format!("unknown application id: {id}")))?
            .to_path_buf();
        launch_application(&path)?;
        self.record_launch(id)?;
        Ok(())
    }

    /// Searches indexed applications, built-in commands, and the inline calculator.
    pub fn search(
        &self,
        query: &str,
        filter: SearchFilter,
        limit: usize,
    ) -> Vec<ScoredPaletteEntry> {
        self.search_at(query, filter, limit, current_epoch_ms())
    }

    /// Deterministic variant of [`Self::search`] accepting an explicit UTC epoch ms timestamp.
    pub fn search_at(
        &self,
        query: &str,
        filter: SearchFilter,
        limit: usize,
        now_ms: i64,
    ) -> Vec<ScoredPaletteEntry> {
        if limit == 0 {
            return Vec::new();
        }

        let trimmed = query.trim();
        let is_empty_query = trimmed.is_empty();
        let mut results = Vec::new();

        // 1. Inline calculator (only in All mode for non-empty math expressions).
        if !is_empty_query
            && filter == SearchFilter::All
            && let Some(calc) = evaluate_expression(trimmed)
        {
            results.push(ScoredPaletteEntry {
                id: "calc:result".to_string(),
                title: calc.formatted.clone(),
                subtitle: format!("{} = {}", calc.expression, calc.formatted),
                category: ResultCategory::Calculator,
                score: CALCULATOR_PINNED_SCORE,
                match_indices: Vec::new(),
                icon_path: None,
                command_id: None,
                app_path: None,
                calculator_value: Some(calc.formatted),
            });
        }

        // 2. Indexed applications.
        if matches!(filter, SearchFilter::All | SearchFilter::Apps) {
            for indexed in &self.apps {
                let app = &indexed.entry;
                let subtitle = app.path.display().to_string();
                let boost = self.frecency.score_boost_at(&app.id, now_ms);

                if is_empty_query {
                    results.push(ScoredPaletteEntry {
                        id: app.id.clone(),
                        title: app.name.clone(),
                        subtitle,
                        category: ResultCategory::App,
                        score: boost,
                        match_indices: Vec::new(),
                        icon_path: indexed.icon_path.clone(),
                        command_id: None,
                        app_path: Some(app.path.to_string_lossy().into_owned()),
                        calculator_value: None,
                    });
                } else if let Some((fuzzy_score, match_indices)) =
                    score_candidate(trimmed, &app.name, &subtitle, &app.keywords)
                {
                    results.push(ScoredPaletteEntry {
                        id: app.id.clone(),
                        title: app.name.clone(),
                        subtitle,
                        category: ResultCategory::App,
                        score: fuzzy_score.saturating_add(boost),
                        match_indices,
                        icon_path: indexed.icon_path.clone(),
                        command_id: None,
                        app_path: Some(app.path.to_string_lossy().into_owned()),
                        calculator_value: None,
                    });
                }
            }
        }

        // 3. Built-in commands.
        if matches!(filter, SearchFilter::All | SearchFilter::Commands) {
            for cmd in &self.commands {
                let boost = self.frecency.score_boost_at(&cmd.id, now_ms);

                if is_empty_query {
                    results.push(ScoredPaletteEntry {
                        id: cmd.id.clone(),
                        title: cmd.title.clone(),
                        subtitle: cmd.subtitle.clone(),
                        category: ResultCategory::Command,
                        score: boost,
                        match_indices: Vec::new(),
                        icon_path: None,
                        command_id: Some(cmd.id.clone()),
                        app_path: None,
                        calculator_value: None,
                    });
                } else if let Some((fuzzy_score, match_indices)) =
                    score_candidate(trimmed, &cmd.title, &cmd.subtitle, &cmd.keywords)
                {
                    results.push(ScoredPaletteEntry {
                        id: cmd.id.clone(),
                        title: cmd.title.clone(),
                        subtitle: cmd.subtitle.clone(),
                        category: ResultCategory::Command,
                        score: fuzzy_score.saturating_add(boost),
                        match_indices,
                        icon_path: None,
                        command_id: Some(cmd.id.clone()),
                        app_path: None,
                        calculator_value: None,
                    });
                }
            }
        }

        results.sort_by(|a, b| {
            b.score
                .cmp(&a.score)
                .then_with(|| {
                    if is_empty_query {
                        empty_query_category_rank(a.category)
                            .cmp(&empty_query_category_rank(b.category))
                    } else {
                        std::cmp::Ordering::Equal
                    }
                })
                .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
                .then_with(|| a.id.cmp(&b.id))
        });

        results.truncate(limit);
        results
    }
}

fn empty_query_category_rank(category: ResultCategory) -> u8 {
    match category {
        ResultCategory::Calculator => 0,
        ResultCategory::Command => 1,
        ResultCategory::App => 2,
        ResultCategory::Clipboard => 3,
    }
}

fn score_candidate(
    query: &str,
    title: &str,
    subtitle: &str,
    keywords: &[String],
) -> Option<(u32, Vec<usize>)> {
    let title_match = fuzzy_score_text(query, title);

    let mut best_secondary: u32 = 0;
    for kw in keywords {
        if let Some((kw_score, _)) = fuzzy_score_text(query, kw) {
            let weighted = (kw_score * 85) / 100;
            if weighted > best_secondary {
                best_secondary = weighted;
            }
        }
    }
    if let Some((sub_score, _)) = fuzzy_score_text(query, subtitle) {
        let weighted = (sub_score * 70) / 100;
        if weighted > best_secondary {
            best_secondary = weighted;
        }
    }

    match title_match {
        Some((t_score, indices)) if t_score >= best_secondary => Some((t_score, indices)),
        Some((_, _)) => Some((best_secondary, Vec::new())),
        None if best_secondary > 0 => Some((best_secondary, Vec::new())),
        None => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command_provider::{CMD_SETTINGS, CMD_TOGGLE_THEME};
    use crate::icon_cache::IconCacheConfig;
    use icns::{IconFamily, IconType, PixelFormat};
    use std::fs::{self, File};

    fn create_mock_bundle_with_icon(
        root: &Path,
        folder: &str,
        display_name: &str,
        bundle_id: &str,
    ) {
        let app_dir = root.join(folder);
        let contents = app_dir.join("Contents");
        let resources = contents.join("Resources");
        fs::create_dir_all(&resources).expect("dirs");

        let mut dict = plist::Dictionary::new();
        dict.insert(
            "CFBundleDisplayName".to_string(),
            plist::Value::String(display_name.to_string()),
        );
        dict.insert(
            "CFBundleIdentifier".to_string(),
            plist::Value::String(bundle_id.to_string()),
        );
        dict.insert(
            "CFBundleIconFile".to_string(),
            plist::Value::String("AppIcon".to_string()),
        );
        plist::Value::Dictionary(dict)
            .to_file_xml(contents.join("Info.plist"))
            .expect("write plist");

        let mut family = IconFamily::new();
        let img = icns::Image::from_data(PixelFormat::RGBA, 128, 128, vec![255u8; 128 * 128 * 4])
            .expect("icns img");
        family
            .add_icon_with_type(&img, IconType::RGBA32_128x128)
            .expect("add icon");
        let file = File::create(resources.join("AppIcon.icns")).expect("create icns");
        family.write(file).expect("write icns");
    }

    #[test]
    fn end_to_end_engine_search_frecency_calculator_and_icons() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let apps_dir = tmp.path().join("Applications");
        fs::create_dir_all(&apps_dir).expect("apps dir");

        create_mock_bundle_with_icon(&apps_dir, "Safari.app", "Safari", "com.apple.Safari");
        create_mock_bundle_with_icon(
            &apps_dir,
            "SafariPreview.app",
            "Safari Technology Preview",
            "com.apple.SafariTechnologyPreview",
        );

        let icon_cache =
            IconCache::new(IconCacheConfig::new(tmp.path().join("icons"))).expect("cache");
        let frecency = FrecencyStore::load_or_default(tmp.path().join("frecency.json"))
            .expect("frecency");

        let mut engine =
            LauncherEngine::with_app_dirs(vec![apps_dir.clone()], Some(icon_cache), frecency);
        let count = if cfg!(target_os = "macos") {
            engine.refresh_apps()
        } else {
            let apps = crate::app_provider::scan_macos_app_bundles(&[apps_dir]);
            let len = apps.len();
            engine.set_apps(apps);
            len
        };
        assert_eq!(count, 2);

        let now: i64 = 1_760_000_000_000;

        // 1. Exact app beats longer prefix app by default, with cached 64px PNG icon path.
        let results = engine.search_at("safari", SearchFilter::Apps, 10, now);
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].id, "app:com.apple.Safari");
        assert_eq!(results[0].match_indices, vec![0, 1, 2, 3, 4, 5]);
        assert!(results[0].icon_path.as_ref().is_some_and(|p| Path::new(p).is_file()));
        assert!(results[0].app_path.is_some());

        // 2. Repeated launches boost Safari Technology Preview above Safari.
        for _ in 0..8 {
            engine
                .record_launch_at("app:com.apple.SafariTechnologyPreview", now)
                .expect("record launch");
        }
        let boosted = engine.search_at("safari", SearchFilter::Apps, 10, now);
        assert_eq!(boosted[0].id, "app:com.apple.SafariTechnologyPreview");

        // 3. Built-in command matches by keyword without highlighting mismatched title chars.
        let cmd_results = engine.search_at("preferences", SearchFilter::All, 10, now);
        assert!(cmd_results.iter().any(|r| {
            r.command_id.as_deref() == Some(CMD_SETTINGS)
                && r.category == ResultCategory::Command
                && r.match_indices.is_empty()
        }));

        // 4. Built-in command matches by title with accurate highlight indices.
        let theme_results = engine.search_at("toggle", SearchFilter::Commands, 10, now);
        assert_eq!(theme_results[0].command_id.as_deref(), Some(CMD_TOGGLE_THEME));
        assert_eq!(theme_results[0].match_indices, vec![0, 1, 2, 3, 4, 5]);

        // 5. Inline calculator ranks first in All mode, and is omitted in Apps mode.
        let calc_all = engine.search_at("(12 + 8) * 3", SearchFilter::All, 5, now);
        assert_eq!(calc_all[0].category, ResultCategory::Calculator);
        assert_eq!(calc_all[0].calculator_value.as_deref(), Some("60"));
        assert_eq!(calc_all[0].title, "60");

        let calc_apps = engine.search_at("(12 + 8) * 3", SearchFilter::Apps, 5, now);
        assert!(calc_apps.is_empty());

        // 6. Empty query floats frequently used app to top.
        let empty_res = engine.search_at("", SearchFilter::All, 5, now);
        assert_eq!(empty_res[0].id, "app:com.apple.SafariTechnologyPreview");
    }
}
