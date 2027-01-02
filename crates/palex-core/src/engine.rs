//! Unified local launcher facade combining apps, commands, calculator,
//! tiered fuzzy/Pinyin/typo ranking, frecency weighting, directory mtime
//! staleness detection, and bounded icon disk caching.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};

use crate::app_provider::{
    AppEntry, collect_os_app_usage, default_app_directories, is_generic_bundle_segment,
    launch_application, scan_app_directories,
};
use crate::calculator::evaluate_expression;
use crate::command_provider::{BuiltinCommand, builtin_commands};
use crate::frecency::{FrecencyStore, HomeSignalScales, OsAppUsage, current_epoch_ms};
use crate::fuzzy::CompiledQuery;
use crate::icon_cache::IconCache;
use crate::pinyin_index::build_pinyin_aliases;
use crate::{CoreError, ResultCategory};

const CALCULATOR_PINNED_SCORE: u32 = 10_000;

/// Bundle identifier of Palex itself, excluded from empty-query home-screen frequency boosts
/// so Palex never occupies slot #1 when users summon it to launch another application.
const PALEX_SELF_BUNDLE_ID: &str = "io.github.nexusyyan.palex";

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
    pinyin_aliases: Vec<String>,
    bundle_tokens: Vec<String>,
    folder_keyword: Option<String>,
    os_usage: Option<OsAppUsage>,
}

#[derive(Debug, Clone)]
struct IndexedCommand {
    cmd: BuiltinCommand,
    pinyin_aliases: Vec<String>,
}

/// Pre-scanned application batch built off-lock before being swapped into [`LauncherEngine`].
#[derive(Debug, Clone)]
pub struct PreparedAppIndex {
    apps: Vec<IndexedApp>,
    fingerprint: u64,
}

/// Stateful local launcher engine holding indexed apps, commands, frecency, and icon cache.
#[derive(Debug)]
pub struct LauncherEngine {
    apps: Vec<IndexedApp>,
    commands: Vec<BuiltinCommand>,
    indexed_commands: Vec<IndexedCommand>,
    frecency: FrecencyStore,
    icon_cache: Option<IconCache>,
    app_dirs: Vec<PathBuf>,
    app_dirs_fingerprint: Option<u64>,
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
        let commands = builtin_commands();
        let indexed_commands = commands
            .iter()
            .cloned()
            .map(|cmd| {
                let mut pinyin_aliases = Vec::new();
                collect_pinyin_aliases(&mut pinyin_aliases, &cmd.title);
                for kw in &cmd.keywords {
                    collect_pinyin_aliases(&mut pinyin_aliases, kw);
                }
                IndexedCommand {
                    cmd,
                    pinyin_aliases,
                }
            })
            .collect();

        Self {
            apps: Vec::new(),
            commands,
            indexed_commands,
            frecency,
            icon_cache,
            app_dirs,
            app_dirs_fingerprint: None,
        }
    }

    /// Returns a cloned snapshot of configured app directories and icon cache so callers can
    /// execute [`Self::prepare_app_scan`] off-lock without blocking interactive searches.
    pub fn scan_snapshot(&self) -> (Vec<PathBuf>, Option<IconCache>) {
        (self.app_dirs.clone(), self.icon_cache.clone())
    }

    /// Scans `app_dirs`, resolves cached 64px icons, and precomputes Pinyin/metadata search
    /// tokens entirely off-lock. Pass the result to [`Self::apply_prepared_apps`].
    pub fn prepare_app_scan(
        app_dirs: &[PathBuf],
        icon_cache: Option<&IconCache>,
    ) -> PreparedAppIndex {
        // Capture fingerprint BEFORE walking directories so any concurrent install during the
        // scan is still detected as stale on the next open.
        let fingerprint = compute_app_dirs_fingerprint(app_dirs);
        let discovered = scan_app_directories(app_dirs);
        let os_usage_map = collect_os_app_usage(&discovered);
        let apps = discovered
            .into_iter()
            .map(|entry| {
                let os_usage = os_usage_map.get(&entry.path).copied();
                build_indexed_app(entry, icon_cache, os_usage)
            })
            .collect();
        PreparedAppIndex { apps, fingerprint }
    }

    /// Atomically swaps in a pre-scanned [`PreparedAppIndex`] and returns the new app count.
    pub fn apply_prepared_apps(&mut self, prepared: PreparedAppIndex) -> usize {
        self.apps = prepared.apps;
        self.app_dirs_fingerprint = Some(prepared.fingerprint);
        self.apps.len()
    }

    /// Rescans configured application directories and caches 64px icons on disk.
    /// Returns the total number of indexed applications.
    pub fn refresh_apps(&mut self) -> usize {
        let prepared = Self::prepare_app_scan(&self.app_dirs, self.icon_cache.as_ref());
        self.apply_prepared_apps(prepared)
    }

    /// Returns `true` when any configured application root directory (or immediate subfolder)
    /// changed `mtime` since the last scan. Performs only lightweight filesystem metadata checks
    /// with zero background timers.
    pub fn app_index_is_stale(&self) -> bool {
        if self.app_dirs.is_empty() {
            return false;
        }
        let Some(prev) = self.app_dirs_fingerprint else {
            return false;
        };
        compute_app_dirs_fingerprint(&self.app_dirs) != prev
    }

    /// Replaces the indexed application list directly (resolving cached icons if configured).
    pub fn set_apps(&mut self, apps: Vec<AppEntry>) {
        let icon_cache = self.icon_cache.as_ref();
        self.apps = apps
            .into_iter()
            .map(|entry| build_indexed_app(entry, icon_cache, None))
            .collect();
    }

    /// Attaches or overrides OS-level usage metadata for an indexed application by entry ID
    /// (intended for deterministic tests and diagnostics).
    pub fn set_app_os_usage(&mut self, id: &str, usage: OsAppUsage) -> bool {
        if let Some(app) = self.apps.iter_mut().find(|a| a.entry.id == id) {
            app.os_usage = Some(usage);
            true
        } else {
            false
        }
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
        let compiled_query = (!is_empty_query).then(|| CompiledQuery::new(trimmed));
        let home_scales = if is_empty_query {
            self.compute_home_signal_scales(now_ms)
        } else {
            HomeSignalScales::default()
        };
        let mut ranked: Vec<(ScoredPaletteEntry, i64, String)> = Vec::new();

        // 1. Inline calculator (only in All mode for non-empty math expressions).
        if !is_empty_query
            && filter == SearchFilter::All
            && let Some(calc) = evaluate_expression(trimmed)
        {
            let title_lower = calc.formatted.to_lowercase();
            ranked.push((
                ScoredPaletteEntry {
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
                },
                0,
                title_lower,
            ));
        }

        // 2. Indexed applications.
        if matches!(filter, SearchFilter::All | SearchFilter::Apps) {
            for indexed in &self.apps {
                let app = &indexed.entry;
                let subtitle = app.path.display().to_string();

                if is_empty_query {
                    let (score, last_used) = if is_self_palex_app(app) {
                        (0, 0)
                    } else {
                        (
                            self.frecency.home_rank_score_at(
                                &app.id,
                                indexed.os_usage,
                                home_scales,
                                now_ms,
                            ),
                            self.frecency
                                .effective_last_used_ms(&app.id, indexed.os_usage),
                        )
                    };
                    let title_lower = app.name.to_lowercase();
                    ranked.push((
                        ScoredPaletteEntry {
                            id: app.id.clone(),
                            title: app.name.clone(),
                            subtitle,
                            category: ResultCategory::App,
                            score,
                            match_indices: Vec::new(),
                            icon_path: indexed.icon_path.clone(),
                            command_id: None,
                            app_path: Some(app.path.to_string_lossy().into_owned()),
                            calculator_value: None,
                        },
                        last_used,
                        title_lower,
                    ));
                } else if let Some(ref compiled) = compiled_query
                    && let Some((fuzzy_score, match_indices)) =
                        score_app_candidate(compiled, indexed, &subtitle)
                {
                    let boost = self.frecency.score_boost_at(&app.id, now_ms);
                    let title_lower = app.name.to_lowercase();
                    ranked.push((
                        ScoredPaletteEntry {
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
                        },
                        0,
                        title_lower,
                    ));
                }
            }
        }

        // 3. Built-in commands.
        if matches!(filter, SearchFilter::All | SearchFilter::Commands) {
            for indexed_cmd in &self.indexed_commands {
                let cmd = &indexed_cmd.cmd;

                if is_empty_query {
                    let score =
                        self.frecency
                            .home_rank_score_at(&cmd.id, None, home_scales, now_ms);
                    let last_used = self.frecency.effective_last_used_ms(&cmd.id, None);
                    let title_lower = cmd.title.to_lowercase();
                    ranked.push((
                        ScoredPaletteEntry {
                            id: cmd.id.clone(),
                            title: cmd.title.clone(),
                            subtitle: cmd.subtitle.clone(),
                            category: ResultCategory::Command,
                            score,
                            match_indices: Vec::new(),
                            icon_path: None,
                            command_id: Some(cmd.id.clone()),
                            app_path: None,
                            calculator_value: None,
                        },
                        last_used,
                        title_lower,
                    ));
                } else if let Some(ref compiled) = compiled_query
                    && let Some((fuzzy_score, match_indices)) =
                        score_command_candidate(compiled, indexed_cmd)
                {
                    let boost = self.frecency.score_boost_at(&cmd.id, now_ms);
                    let title_lower = cmd.title.to_lowercase();
                    ranked.push((
                        ScoredPaletteEntry {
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
                        },
                        0,
                        title_lower,
                    ));
                }
            }
        }

        ranked.sort_by(|(a, a_ts, a_lower), (b, b_ts, b_lower)| {
            b.score
                .cmp(&a.score)
                .then_with(|| {
                    if is_empty_query {
                        b_ts.cmp(a_ts)
                            .then_with(|| {
                                empty_query_category_rank(a.category)
                                    .cmp(&empty_query_category_rank(b.category))
                            })
                    } else {
                        std::cmp::Ordering::Equal
                    }
                })
                .then_with(|| a_lower.cmp(b_lower))
                .then_with(|| a.id.cmp(&b.id))
        });

        ranked.truncate(limit);
        ranked.into_iter().map(|(entry, _, _)| entry).collect()
    }

    fn compute_home_signal_scales(&self, now_ms: i64) -> HomeSignalScales {
        let mut max_palex = 0.0_f64;
        let mut max_os = 0.0_f64;

        for indexed in &self.apps {
            if is_self_palex_app(&indexed.entry) {
                continue;
            }
            let p = self
                .frecency
                .raw_palex_home_signal_at(&indexed.entry.id, now_ms);
            if p > max_palex {
                max_palex = p;
            }
            let o = FrecencyStore::raw_os_home_signal_at(indexed.os_usage, now_ms);
            if o > max_os {
                max_os = o;
            }
        }

        for indexed_cmd in &self.indexed_commands {
            let p = self
                .frecency
                .raw_palex_home_signal_at(&indexed_cmd.cmd.id, now_ms);
            if p > max_palex {
                max_palex = p;
            }
        }

        HomeSignalScales::from_maxima(max_palex, max_os)
    }
}

fn is_self_palex_app(app: &AppEntry) -> bool {
    app.bundle_id
        .as_deref()
        .is_some_and(|bid| bid.eq_ignore_ascii_case(PALEX_SELF_BUNDLE_ID))
}

fn build_indexed_app(
    entry: AppEntry,
    icon_cache: Option<&IconCache>,
    os_usage: Option<OsAppUsage>,
) -> IndexedApp {
    let icon_path = icon_cache
        .and_then(|cache| cache.resolve_app_icon_best_effort(&entry))
        .map(|p| p.to_string_lossy().into_owned());

    let mut pinyin_aliases = Vec::new();
    collect_pinyin_aliases(&mut pinyin_aliases, &entry.name);
    for kw in &entry.keywords {
        collect_pinyin_aliases(&mut pinyin_aliases, kw);
    }

    let mut bundle_tokens = Vec::new();
    if let Some(ref bid) = entry.bundle_id {
        for seg in bid.split('.') {
            let trimmed = seg.trim();
            if trimmed.is_empty() || is_generic_bundle_segment(trimmed) {
                continue;
            }
            if trimmed.eq_ignore_ascii_case(&entry.name)
                || entry
                    .keywords
                    .iter()
                    .any(|k| k.eq_ignore_ascii_case(trimmed))
                || bundle_tokens
                    .iter()
                    .any(|k: &String| k.eq_ignore_ascii_case(trimmed))
            {
                continue;
            }
            bundle_tokens.push(trimmed.to_string());
        }
    }

    let folder_keyword = entry
        .path
        .parent()
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().trim().to_string())
        .filter(|folder| !is_generic_app_folder(folder))
        .filter(|folder| {
            !folder.eq_ignore_ascii_case(&entry.name)
                && !entry
                    .keywords
                    .iter()
                    .any(|k| k.eq_ignore_ascii_case(folder))
        });

    IndexedApp {
        entry,
        icon_path,
        pinyin_aliases,
        bundle_tokens,
        folder_keyword,
        os_usage,
    }
}

fn collect_pinyin_aliases(out: &mut Vec<String>, text: &str) {
    for alias in build_pinyin_aliases(text) {
        if !out.iter().any(|existing| existing.eq_ignore_ascii_case(&alias)) {
            out.push(alias);
        }
    }
}

fn is_generic_app_folder(folder: &str) -> bool {
    let lower = folder.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "" | "applications" | "programs" | "start menu" | "coreservices" | "system" | "users"
    )
}

/// Computes a deterministic 64-bit FNV-1a fingerprint over configured app root directories
/// (and immediate non-`.app` subdirectories) using lightweight filesystem `mtime` metadata.
pub fn compute_app_dirs_fingerprint(dirs: &[PathBuf]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for root in dirs {
        hash_path_mtime(&mut hash, root);
        // If `root` is a directory (not a direct `.app` bundle like `Finder.app`), also hash
        // immediate non-`.app` subdirectories so nested Start Menu vendor folders and
        // `/Applications/Utilities` trigger auto-refresh when updated.
        let is_bundle = root
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("app"));
        if !is_bundle && let Ok(entries) = fs::read_dir(root) {
            let mut subdirs: Vec<PathBuf> = Vec::new();
            let mut entry_count: u64 = 0;
            for entry in entries.flatten() {
                entry_count += 1;
                let path = entry.path();
                let is_child_bundle = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("app"));
                if !is_child_bundle
                    && let Ok(ft) = entry.file_type()
                    && ft.is_dir()
                {
                    subdirs.push(path);
                }
            }
            fnv_mix_u64(&mut hash, entry_count);
            subdirs.sort();
            for sub in subdirs {
                hash_path_mtime(&mut hash, &sub);
            }
        }
    }
    hash
}

fn hash_path_mtime(hash: &mut u64, path: &Path) {
    fnv_mix_bytes(hash, path.to_string_lossy().as_bytes());
    match fs::metadata(path).and_then(|m| m.modified()) {
        Ok(mtime) => {
            fnv_mix_u64(hash, 1);
            let nanos = mtime
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            fnv_mix_u64(hash, nanos as u64);
            fnv_mix_u64(hash, (nanos >> 64) as u64);
        }
        Err(_) => {
            fnv_mix_u64(hash, 0);
        }
    }
}

fn fnv_mix_bytes(hash: &mut u64, bytes: &[u8]) {
    for &b in bytes {
        *hash ^= u64::from(b);
        *hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
}

fn fnv_mix_u64(hash: &mut u64, value: u64) {
    fnv_mix_bytes(hash, &value.to_le_bytes());
}

fn empty_query_category_rank(category: ResultCategory) -> u8 {
    match category {
        ResultCategory::Calculator => 0,
        ResultCategory::Command => 1,
        ResultCategory::App => 2,
        ResultCategory::Clipboard => 3,
    }
}

fn score_app_candidate(
    compiled: &CompiledQuery,
    indexed: &IndexedApp,
    subtitle: &str,
) -> Option<(u32, Vec<usize>)> {
    let app = &indexed.entry;
    let query = compiled.trimmed();

    // Tier 1 (100%): Direct title match.
    let title_match = compiled.score_text(&app.name);

    // Tier 2 (95%): Human-facing aliases (localized Chinese names, bundle stem, non-generic tail,
    // Windows Start Menu folder keywords).
    let mut best_secondary: u32 = 0;
    for kw in &app.keywords {
        if let Some(kw_score) = compiled.score_text_only(kw) {
            best_secondary = best_secondary.max((kw_score * 95) / 100);
        }
    }

    // Tier 3 (90%): Precomputed Pinyin full & initials aliases.
    for py in &indexed.pinyin_aliases {
        if let Some(py_score) = compiled.score_text_only(py) {
            best_secondary = best_secondary.max((py_score * 90) / 100);
        }
    }

    // Tier 4 (60%): Low-priority metadata fallback (non-generic bundle tokens, non-generic parent
    // folder, explicit dotted bundle IDs, or explicit path queries containing `/` or `\`).
    for token in &indexed.bundle_tokens {
        if let Some(tok_score) = compiled.score_text_only(token) {
            best_secondary = best_secondary.max((tok_score * 60) / 100);
        }
    }
    if let Some(ref folder) = indexed.folder_keyword
        && let Some(f_score) = compiled.score_text_only(folder)
    {
        best_secondary = best_secondary.max((f_score * 60) / 100);
    }
    if query.contains('.')
        && let Some(ref bid) = app.bundle_id
        && let Some(bid_score) = compiled.score_text_only(bid)
    {
        best_secondary = best_secondary.max((bid_score * 60) / 100);
    }
    if (query.contains('/') || query.contains('\\'))
        && let Some(sub_score) = compiled.score_text_only(subtitle)
    {
        best_secondary = best_secondary.max((sub_score * 60) / 100);
    }

    match title_match {
        Some((t_score, indices)) if t_score >= best_secondary => return Some((t_score, indices)),
        Some(_) => return Some((best_secondary, Vec::new())),
        None if best_secondary > 0 => return Some((best_secondary, Vec::new())),
        None => {}
    }

    // Tier 5 (<= 620): Bounded typo-tolerance fallback only when no subsequence match hit.
    let mut best_typo: u32 = 0;
    if let Some(typo_title) = compiled.score_text_tolerant_only(&app.name) {
        best_typo = best_typo.max(typo_title);
    }
    for kw in &app.keywords {
        if let Some(typo_kw) = compiled.score_text_tolerant_only(kw) {
            best_typo = best_typo.max((typo_kw * 95) / 100);
        }
    }
    (best_typo > 0).then_some((best_typo, Vec::new()))
}

fn score_command_candidate(
    compiled: &CompiledQuery,
    indexed: &IndexedCommand,
) -> Option<(u32, Vec<usize>)> {
    let cmd = &indexed.cmd;
    let title_match = compiled.score_text(&cmd.title);

    let mut best_secondary: u32 = 0;
    for kw in &cmd.keywords {
        if let Some(kw_score) = compiled.score_text_only(kw) {
            best_secondary = best_secondary.max((kw_score * 90) / 100);
        }
    }
    for py in &indexed.pinyin_aliases {
        if let Some(py_score) = compiled.score_text_only(py) {
            best_secondary = best_secondary.max((py_score * 85) / 100);
        }
    }
    if let Some(sub_score) = compiled.score_text_only(&cmd.subtitle) {
        best_secondary = best_secondary.max((sub_score * 70) / 100);
    }

    match title_match {
        Some((t_score, indices)) if t_score >= best_secondary => return Some((t_score, indices)),
        Some(_) => return Some((best_secondary, Vec::new())),
        None if best_secondary > 0 => return Some((best_secondary, Vec::new())),
        None => {}
    }

    // Typo fallback on command title and keywords when no direct match exists.
    let mut best_typo: u32 = 0;
    if let Some(typo_title) = compiled.score_text_tolerant_only(&cmd.title) {
        best_typo = best_typo.max(typo_title);
    }
    for kw in &cmd.keywords {
        if let Some(typo_kw) = compiled.score_text_tolerant_only(kw) {
            best_typo = best_typo.max((typo_kw * 90) / 100);
        }
    }
    (best_typo > 0).then_some((best_typo, Vec::new()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command_provider::{CMD_REFRESH_APPS, CMD_SETTINGS, CMD_TOGGLE_THEME};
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

        // 5. Built-in command matches Chinese & Pinyin keywords (refresh = \u{5237}\u{65B0}).
        let zh_refresh = engine.search_at("\u{5237}\u{65B0}", SearchFilter::Commands, 10, now);
        assert_eq!(
            zh_refresh.first().and_then(|r| r.command_id.as_deref()),
            Some(CMD_REFRESH_APPS)
        );
        let py_refresh = engine.search_at("shuaxin", SearchFilter::Commands, 10, now);
        assert_eq!(
            py_refresh.first().and_then(|r| r.command_id.as_deref()),
            Some(CMD_REFRESH_APPS)
        );

        // 6. Inline calculator ranks first in All mode, and is omitted in Apps mode.
        let calc_all = engine.search_at("(12 + 8) * 3", SearchFilter::All, 5, now);
        assert_eq!(calc_all[0].category, ResultCategory::Calculator);
        assert_eq!(calc_all[0].calculator_value.as_deref(), Some("60"));
        assert_eq!(calc_all[0].title, "60");

        let calc_apps = engine.search_at("(12 + 8) * 3", SearchFilter::Apps, 5, now);
        assert!(calc_apps.is_empty());

        // 7. Empty query floats frequently used app to top.
        let empty_res = engine.search_at("", SearchFilter::All, 5, now);
        assert_eq!(empty_res[0].id, "app:com.apple.SafariTechnologyPreview");
    }

    #[test]
    fn desk_query_ranks_usagedesk_and_filters_generic_desktop_bundle_ids() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let apps_dir = tmp.path().join("Applications");
        fs::create_dir_all(&apps_dir).expect("apps dir");

        create_mock_bundle_with_icon(&apps_dir, "Deskex.app", "Deskex", "com.example.deskex");
        create_mock_bundle_with_icon(&apps_dir, "Deskflow.app", "Deskflow", "org.deskflow.deskflow");
        create_mock_bundle_with_icon(
            &apps_dir,
            "WebCodex Desktop.app",
            "WebCodex Desktop",
            "dev.webcodex.desktop",
        );
        create_mock_bundle_with_icon(
            &apps_dir,
            "UsageDesk.app",
            "UsageDesk",
            "io.example.usagedesk",
        );
        create_mock_bundle_with_icon(&apps_dir, "Unbind.app", "Unbind", "com.unbind.desktop");
        create_mock_bundle_with_icon(&apps_dir, "Bypax.app", "Bypax", "com.bypax.desktop");

        let apps = crate::app_provider::scan_macos_app_bundles(&[apps_dir]);
        let mut engine =
            LauncherEngine::with_app_dirs(Vec::new(), None, FrecencyStore::new_in_memory());
        engine.set_apps(apps);

        let now: i64 = 1_780_000_000_000;
        let hits = engine.search_at("desk", SearchFilter::Apps, 10, now);
        let titles: Vec<&str> = hits.iter().map(|h| h.title.as_str()).collect();

        assert_eq!(
            titles,
            vec!["Deskex", "Deskflow", "UsageDesk", "WebCodex Desktop"],
            "generic `.desktop` bundle IDs (Unbind/Bypax) must not pollute `desk` and UsageDesk must rank in top 4"
        );

        // Explicit dotted bundle ID lookup still finds Unbind.
        let explicit_bid = engine.search_at("com.unbind.desktop", SearchFilter::Apps, 5, now);
        assert_eq!(
            explicit_bid.first().map(|h| h.title.as_str()),
            Some("Unbind")
        );

        // Typo query recovers UsageDesk cleanly.
        let typo = engine.search_at("usagedsek", SearchFilter::Apps, 5, now);
        assert_eq!(typo.first().map(|h| h.title.as_str()), Some("UsageDesk"));
    }

    #[test]
    fn localized_chinese_and_pinyin_search_works_for_macos_and_windows_apps() {
        let mut engine =
            LauncherEngine::with_app_dirs(Vec::new(), None, FrecencyStore::new_in_memory());
        engine.set_apps(vec![
            AppEntry {
                id: "app:com.tencent.xinWeChat".to_string(),
                name: "WeChat".to_string(),
                bundle_id: Some("com.tencent.xinWeChat".to_string()),
                path: PathBuf::from("/Applications/WeChat.app"),
                icon_source: None,
                keywords: vec!["\u{5FAE}\u{4FE1}".to_string()],
            },
            AppEntry {
                id: "app:com.netease.163music".to_string(),
                name: "NeteaseMusic".to_string(),
                bundle_id: Some("com.netease.163music".to_string()),
                path: PathBuf::from("/Applications/NeteaseMusic.app"),
                icon_source: None,
                keywords: vec!["\u{7F51}\u{6613}\u{4E91}\u{97F3}\u{4E50}".to_string()],
            },
            AppEntry {
                id: "app:win:feishu".to_string(),
                name: "\u{98DE}\u{4E66}".to_string(),
                bundle_id: None,
                path: PathBuf::from("C:/StartMenu/Feishu.lnk"),
                icon_source: None,
                keywords: Vec::new(),
            },
        ]);

        let now: i64 = 1_780_000_000_000;
        for (query, expected_id) in [
            ("\u{5FAE}\u{4FE1}", "app:com.tencent.xinWeChat"),
            ("wx", "app:com.tencent.xinWeChat"),
            ("weixin", "app:com.tencent.xinWeChat"),
            ("wecaht", "app:com.tencent.xinWeChat"),
            ("\u{7F51}\u{6613}\u{4E91}", "app:com.netease.163music"),
            ("wyy", "app:com.netease.163music"),
            ("yinyue", "app:com.netease.163music"),
            ("fs", "app:win:feishu"),
            ("feishu", "app:win:feishu"),
        ] {
            let hits = engine.search_at(query, SearchFilter::Apps, 5, now);
            assert_eq!(
                hits.first().map(|h| h.id.as_str()),
                Some(expected_id),
                "query `{query}` expected `{expected_id}`, got {hits:?}"
            );
        }
    }

    #[test]
    fn app_dirs_fingerprint_detects_newly_installed_app_lazily() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let apps_dir = tmp.path().join("Applications");
        fs::create_dir_all(&apps_dir).expect("apps dir");
        create_mock_bundle_with_icon(&apps_dir, "Alpha.app", "Alpha", "com.example.alpha");

        let mut engine = LauncherEngine::with_app_dirs(
            vec![apps_dir.clone()],
            None,
            FrecencyStore::new_in_memory(),
        );
        assert!(!engine.app_index_is_stale(), "not stale before initial scan");
        engine.refresh_apps();
        assert!(!engine.app_index_is_stale(), "fresh immediately after scan");

        // Adding a new app bundle into the scanned root flips staleness immediately.
        create_mock_bundle_with_icon(&apps_dir, "Beta.app", "Beta", "com.example.beta");
        assert!(
            engine.app_index_is_stale(),
            "adding Beta.app must mark index stale"
        );

        engine.refresh_apps();
        assert!(!engine.app_index_is_stale(), "fresh again after refresh");
    }

    #[test]
    fn empty_query_blends_palex_and_os_usage_and_excludes_self_palex_app() {
        let mut engine =
            LauncherEngine::with_app_dirs(Vec::new(), None, FrecencyStore::new_in_memory());
        engine.set_apps(vec![
            AppEntry {
                id: "app:io.github.nexusyyan.palex".to_string(),
                name: "Palex".to_string(),
                bundle_id: Some("io.github.nexusyyan.palex".to_string()),
                path: PathBuf::from("/Applications/Palex.app"),
                icon_source: None,
                keywords: Vec::new(),
            },
            AppEntry {
                id: "app:com.google.Chrome".to_string(),
                name: "Google Chrome".to_string(),
                bundle_id: Some("com.google.Chrome".to_string()),
                path: PathBuf::from("/Applications/Google Chrome.app"),
                icon_source: None,
                keywords: Vec::new(),
            },
            AppEntry {
                id: "app:com.netease.uuremote".to_string(),
                name: "UURemote".to_string(),
                bundle_id: Some("com.netease.uuremote".to_string()),
                path: PathBuf::from("/Applications/UURemote.app"),
                icon_source: None,
                keywords: Vec::new(),
            },
            AppEntry {
                id: "app:io.example.usagedesk".to_string(),
                name: "UsageDesk".to_string(),
                bundle_id: Some("io.example.usagedesk".to_string()),
                path: PathBuf::from("/Applications/UsageDesk.app"),
                icon_source: None,
                keywords: Vec::new(),
            },
            AppEntry {
                id: "app:io.example.rare".to_string(),
                name: "RareApp".to_string(),
                bundle_id: Some("io.example.rare".to_string()),
                path: PathBuf::from("/Applications/RareApp.app"),
                icon_source: None,
                keywords: Vec::new(),
            },
        ]);

        let now: i64 = 1_798_000_000_000;
        let one_day: i64 = 24 * 60 * 60 * 1000;

        // Even with huge OS usage, Palex itself must score 0 on empty home query (still searchable by name).
        assert!(engine.set_app_os_usage(
            "app:io.github.nexusyyan.palex",
            OsAppUsage {
                use_count: 999,
                last_used_ms: Some(now),
            },
        ));
        assert!(engine.set_app_os_usage(
            "app:com.google.Chrome",
            OsAppUsage {
                use_count: 846,
                last_used_ms: Some(now),
            },
        ));
        assert!(engine.set_app_os_usage(
            "app:com.netease.uuremote",
            OsAppUsage {
                use_count: 82,
                last_used_ms: Some(now - one_day),
            },
        ));
        for _ in 0..35 {
            engine
                .record_launch_at("app:com.netease.uuremote", now - one_day)
                .expect("record uuremote");
        }
        for _ in 0..6 {
            engine
                .record_launch_at("app:io.example.usagedesk", now)
                .expect("record usagedesk");
        }
        engine
            .record_launch_at("app:io.example.rare", now)
            .expect("record rare");

        let home_apps = engine.search_at("", SearchFilter::Apps, 10, now);
        let titles: Vec<&str> = home_apps.iter().map(|e| e.title.as_str()).collect();
        assert_eq!(
            titles,
            vec!["UURemote", "UsageDesk", "Google Chrome", "RareApp", "Palex"]
        );
        assert!(home_apps[2].score > home_apps[3].score);
        assert_eq!(home_apps[4].score, 0, "Palex self entry must stay unboosted on home");

        // Explicit search for `palex` still finds Palex normally.
        let search_palex = engine.search_at("palex", SearchFilter::Apps, 5, now);
        assert_eq!(search_palex.first().map(|e| e.title.as_str()), Some("Palex"));
    }
}
