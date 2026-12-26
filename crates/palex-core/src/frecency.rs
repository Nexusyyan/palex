//! Lightweight frequency + recency ("frecency") ranking store with JSON persistence.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::CoreError;

/// Maximum additive ranking boost awarded by frecency scoring during keyword search.
pub const MAX_FRECENCY_BOOST: u32 = 250;

/// Half-life for search-boost recency decay in milliseconds (7 days).
const HALF_LIFE_MS: f64 = 7.0 * 24.0 * 60.0 * 60.0 * 1000.0;

/// Gentler half-life for home-screen open-frequency decay in milliseconds (14 days).
const HOME_HALF_LIFE_MS: f64 = 14.0 * 24.0 * 60.0 * 60.0 * 1000.0;

/// Shared permanent decay floor on the home screen (50%) so long-running daily apps
/// (e.g. WeChat / QQ) never drop below half their accumulated weight.
const HOME_DECAY_FLOOR: f64 = 0.50;

/// Dimensionless share of explicit Palex launch history in blended home-screen ranking (65%).
/// OS-level usage metadata receives the complement (`1.0 - HOME_PALEX_WEIGHT = 35%`).
const HOME_PALEX_WEIGHT: f64 = 0.65;

/// Laplace-style smoothing prior (equivalent to 5 launches) preventing a single cold-start
/// launch from saturating normalized `[0, 1]` scale to `1.0`.
const HOME_PRIOR_COUNT: f64 = 5.0;

/// Fixed-point integer precision for `[0, 1]` normalized home-screen scores (`0..=100_000`).
const HOME_SCORE_PRECISION: f64 = 100_000.0;

/// OS-level application launch metadata (for example macOS Spotlight `kMDItemUseCount`
/// and `kMDItemLastUsedDate`) blended with explicit Palex launches on the empty home screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OsAppUsage {
    pub use_count: u32,
    pub last_used_ms: Option<i64>,
}

/// Per-query normalization denominators shared across all home-screen candidates so both
/// Palex launch counts and OS usage counts map onto a scale-invariant `[0, 1]` range.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HomeSignalScales {
    pub palex_denom: f64,
    pub os_denom: f64,
}

impl HomeSignalScales {
    /// Builds smoothed `[0, 1]` denominators from the observed maximum raw Palex and OS signals.
    pub fn from_maxima(max_palex: f64, max_os: f64) -> Self {
        let prior = (1.0 + HOME_PRIOR_COUNT).ln();
        Self {
            palex_denom: max_palex.max(prior),
            os_denom: max_os.max(prior),
        }
    }
}

impl Default for HomeSignalScales {
    fn default() -> Self {
        Self::from_maxima(0.0, 0.0)
    }
}

/// Single tracked usage record for an application or command ID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrecencyEntry {
    pub use_count: u32,
    pub last_used_ms: i64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct PersistedFrecency {
    version: u32,
    entries: HashMap<String, FrecencyEntry>,
}

/// Tracks usage frequency and recency to boost regularly launched items.
#[derive(Debug, Clone, Default)]
pub struct FrecencyStore {
    entries: HashMap<String, FrecencyEntry>,
    path: Option<PathBuf>,
}

impl FrecencyStore {
    /// Creates a purely in-memory frecency store without disk persistence.
    pub fn new_in_memory() -> Self {
        Self {
            entries: HashMap::new(),
            path: None,
        }
    }

    /// Loads a frecency store from a JSON file, or initializes an empty store if the file
    /// does not yet exist.
    pub fn load_or_default(path: impl Into<PathBuf>) -> Result<Self, CoreError> {
        let path = path.into();
        if !path.exists() {
            return Ok(Self {
                entries: HashMap::new(),
                path: Some(path),
            });
        }
        let raw = fs::read_to_string(&path)?;
        let persisted: PersistedFrecency = serde_json::from_str(&raw)?;
        Ok(Self {
            entries: persisted.entries,
            path: Some(path),
        })
    }

    /// Returns the configured JSON persistence path, if any.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Persists the store atomically to its backing JSON file (no-op if in-memory).
    pub fn save(&self) -> Result<(), CoreError> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }

        let payload = PersistedFrecency {
            version: 1,
            entries: self.entries.clone(),
        };
        let encoded = serde_json::to_vec_pretty(&payload)?;
        let tmp_path = path.with_extension("json.tmp");
        fs::write(&tmp_path, encoded)?;
        fs::rename(&tmp_path, path)?;
        Ok(())
    }

    /// Records a launch/selection event using the current system wall-clock time.
    pub fn record_use(&mut self, id: &str) {
        self.record_use_at(id, current_epoch_ms());
    }

    /// Records a launch/selection event at a specific UTC epoch timestamp in milliseconds.
    pub fn record_use_at(&mut self, id: &str, now_ms: i64) {
        let entry = self
            .entries
            .entry(id.to_string())
            .or_insert(FrecencyEntry {
                use_count: 0,
                last_used_ms: now_ms,
            });
        entry.use_count = entry.use_count.saturating_add(1);
        entry.last_used_ms = entry.last_used_ms.max(now_ms);
    }

    /// Computes the frecency score boost (`0..=MAX_FRECENCY_BOOST`) at the current time.
    pub fn score_boost(&self, id: &str) -> u32 {
        self.score_boost_at(id, current_epoch_ms())
    }

    /// Computes the frecency score boost (`0..=MAX_FRECENCY_BOOST`) at a specific timestamp.
    pub fn score_boost_at(&self, id: &str, now_ms: i64) -> u32 {
        let Some(entry) = self.entries.get(id) else {
            return 0;
        };
        if entry.use_count == 0 {
            return 0;
        }
        let age_ms = now_ms.saturating_sub(entry.last_used_ms).max(0) as f64;
        let decay = 0.5_f64.powf(age_ms / HALF_LIFE_MS).clamp(0.1, 1.0);
        let freq = (1.0 + f64::from(entry.use_count)).ln() * 60.0;
        let weighted = (freq * (0.3 + 0.7 * decay)).round() as u32;
        weighted.clamp(1, MAX_FRECENCY_BOOST)
    }

    /// Computes the raw time-decayed log-frequency signal for an item's explicit Palex launches.
    pub fn raw_palex_home_signal_at(&self, id: &str, now_ms: i64) -> f64 {
        self.entries
            .get(id)
            .filter(|entry| entry.use_count > 0)
            .map(|entry| {
                let decay = home_gentle_decay(now_ms, Some(entry.last_used_ms));
                (1.0 + f64::from(entry.use_count)).ln() * decay
            })
            .unwrap_or(0.0)
    }

    /// Computes the raw time-decayed log-frequency signal for optional OS-level app usage metadata.
    pub fn raw_os_home_signal_at(os_usage: Option<OsAppUsage>, now_ms: i64) -> f64 {
        os_usage
            .filter(|usage| usage.use_count > 0)
            .map(|usage| {
                let decay = home_gentle_decay(now_ms, usage.last_used_ms);
                (1.0 + f64::from(usage.use_count)).ln() * decay
            })
            .unwrap_or(0.0)
    }

    /// Computes a scale-invariant, dimensionless `[0, 100_000]` home-screen frequency score
    /// combining normalized Palex launch history (`65%`) and optional normalized OS usage (`35%`).
    pub fn home_rank_score(
        &self,
        id: &str,
        os_usage: Option<OsAppUsage>,
        scales: HomeSignalScales,
    ) -> u32 {
        self.home_rank_score_at(id, os_usage, scales, current_epoch_ms())
    }

    /// Deterministic variant of [`Self::home_rank_score`] accepting an explicit UTC epoch ms.
    ///
    /// Both Palex and OS signals share the identical `ln(1 + count) * decay` form, normalized
    /// into `[0, 1]` by `scales` so absolute OS count growth across years never drowns explicit
    /// Palex habits and heavy daily apps never hit a low cap.
    pub fn home_rank_score_at(
        &self,
        id: &str,
        os_usage: Option<OsAppUsage>,
        scales: HomeSignalScales,
        now_ms: i64,
    ) -> u32 {
        let palex_raw = self.raw_palex_home_signal_at(id, now_ms);
        let os_raw = Self::raw_os_home_signal_at(os_usage, now_ms);
        if palex_raw <= 0.0 && os_raw <= 0.0 {
            return 0;
        }

        let palex_norm = (palex_raw / scales.palex_denom.max(f64::EPSILON)).clamp(0.0, 1.0);
        let os_norm = (os_raw / scales.os_denom.max(f64::EPSILON)).clamp(0.0, 1.0);
        let os_weight = 1.0 - HOME_PALEX_WEIGHT;
        let blended = HOME_PALEX_WEIGHT * palex_norm + os_weight * os_norm;
        let scaled = (blended * HOME_SCORE_PRECISION).round();
        (scaled as u32).clamp(1, HOME_SCORE_PRECISION as u32)
    }

    /// Returns the most recent usage timestamp across Palex launches and optional OS metadata.
    pub fn effective_last_used_ms(&self, id: &str, os_usage: Option<OsAppUsage>) -> i64 {
        let palex_ts = self.entries.get(id).map_or(0, |e| e.last_used_ms);
        let os_ts = os_usage.and_then(|u| u.last_used_ms).unwrap_or(0);
        palex_ts.max(os_ts)
    }

    /// Returns the raw entry for an item ID, if tracked.
    pub fn get(&self, id: &str) -> Option<&FrecencyEntry> {
        self.entries.get(id)
    }

    /// Removes an entry by ID.
    pub fn remove(&mut self, id: &str) -> Option<FrecencyEntry> {
        self.entries.remove(id)
    }

    /// Clears all tracked entries.
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Returns the number of tracked IDs.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns true if no usage records are stored.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Prunes lowest-scoring entries if the store exceeds `max_entries`.
    pub fn prune_max_entries(&mut self, max_entries: usize, now_ms: i64) -> usize {
        if self.entries.len() <= max_entries {
            return 0;
        }
        let mut ranked: Vec<(String, u32, i64)> = self
            .entries
            .iter()
            .map(|(id, entry)| (id.clone(), self.score_boost_at(id, now_ms), entry.last_used_ms))
            .collect();
        ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.2.cmp(&a.2)).then_with(|| a.0.cmp(&b.0)));

        let mut removed = 0;
        for (id, _, _) in ranked.into_iter().skip(max_entries) {
            if self.entries.remove(&id).is_some() {
                removed += 1;
            }
        }
        removed
    }
}

fn home_gentle_decay(now_ms: i64, last_used_ms: Option<i64>) -> f64 {
    match last_used_ms {
        Some(ts) => {
            let age_ms = now_ms.saturating_sub(ts).max(0) as f64;
            HOME_DECAY_FLOOR
                + (1.0 - HOME_DECAY_FLOOR) * 0.5_f64.powf(age_ms / HOME_HALF_LIFE_MS)
        }
        None => HOME_DECAY_FLOOR,
    }
}

pub(crate) fn current_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frequency_and_recency_ranking_behaves_monotonically() {
        let mut store = FrecencyStore::new_in_memory();
        let t0: i64 = 1_700_000_000_000;
        let one_day: i64 = 24 * 60 * 60 * 1000;

        store.record_use_at("app:rare", t0);
        for _ in 0..5 {
            store.record_use_at("app:frequent", t0);
        }
        store.record_use_at("app:stale", t0 - 21 * one_day);
        store.record_use_at("app:recent", t0);

        let boost_rare = store.score_boost_at("app:rare", t0);
        let boost_freq = store.score_boost_at("app:frequent", t0);
        let boost_stale = store.score_boost_at("app:stale", t0);
        let boost_recent = store.score_boost_at("app:recent", t0);

        assert!(boost_freq > boost_rare);
        assert!(boost_recent > boost_stale);
        assert!(boost_stale >= 1);
        assert!(boost_freq <= MAX_FRECENCY_BOOST);
        assert_eq!(store.score_boost_at("app:missing", t0), 0);
    }

    #[test]
    fn json_persistence_roundtrip_and_pruning() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("nested").join("frecency.json");
        let now: i64 = 1_750_000_000_000;

        let mut store = FrecencyStore::load_or_default(&file).expect("load missing");
        assert!(store.is_empty());

        store.record_use_at("app:one", now - 10_000);
        store.record_use_at("app:two", now);
        store.record_use_at("app:two", now);
        store.record_use_at("app:three", now - 900_000_000);
        store.save().expect("save");

        let mut reloaded = FrecencyStore::load_or_default(&file).expect("reload");
        assert_eq!(reloaded.len(), 3);
        assert_eq!(reloaded.get("app:two").expect("two").use_count, 2);

        let removed = reloaded.prune_max_entries(2, now);
        assert_eq!(removed, 1);
        assert_eq!(reloaded.len(), 2);
        assert!(reloaded.get("app:two").is_some());
        assert!(reloaded.get("app:three").is_none());
    }

    #[test]
    fn home_rank_score_is_scale_invariant_non_saturating_and_blends_os_usage() {
        let mut store = FrecencyStore::new_in_memory();
        let now: i64 = 1_798_000_000_000;
        let one_day: i64 = 24 * 60 * 60 * 1000;

        // 1. Heavy daily apps (200 vs 70 launches) remain strictly separated unlike search boost (250 cap).
        for _ in 0..200 {
            store.record_use_at("app:heavy", now);
        }
        for _ in 0..70 {
            store.record_use_at("app:medium", now);
        }
        let heavy_scales = HomeSignalScales::from_maxima(
            store.raw_palex_home_signal_at("app:heavy", now),
            0.0,
        );
        assert_eq!(store.score_boost_at("app:heavy", now), MAX_FRECENCY_BOOST);
        assert_eq!(store.score_boost_at("app:medium", now), MAX_FRECENCY_BOOST);
        assert!(
            store.home_rank_score_at("app:heavy", None, heavy_scales, now)
                > store.home_rank_score_at("app:medium", None, heavy_scales, now)
        );

        // 2. Gentle 14d half-life + 0.50 floor keeps 12-launch resident apps (5.6d old) above 6-launch today apps.
        for _ in 0..12 {
            store.record_use_at("app:wechat", now - (56 * one_day / 10));
        }
        for _ in 0..6 {
            store.record_use_at("app:usagedesk", now);
        }
        let wechat_palex_only = store.home_rank_score_at("app:wechat", None, heavy_scales, now);
        let usagedesk_score = store.home_rank_score_at("app:usagedesk", None, heavy_scales, now);
        assert!(
            wechat_palex_only > usagedesk_score,
            "12-launch resident app ({wechat_palex_only}) should stay above 6-launch app ({usagedesk_score})"
        );

        // 3. Scale invariance: multiplying all OS counts by 25x (new Mac vs 5-year-old Mac) keeps
        // top Palex habit strictly above OS-only top app.
        for _ in 0..35 {
            store.record_use_at("app:uuremote", now - one_day);
        }
        let max_p = store.raw_palex_home_signal_at("app:uuremote", now);
        for os_multiplier in [1u32, 25u32] {
            let chrome_os = OsAppUsage {
                use_count: 846 * os_multiplier,
                last_used_ms: Some(now),
            };
            let uuremote_os = OsAppUsage {
                use_count: 82 * os_multiplier,
                last_used_ms: Some(now - one_day),
            };
            let max_o = FrecencyStore::raw_os_home_signal_at(Some(chrome_os), now);
            let scales = HomeSignalScales::from_maxima(max_p, max_o);

            let uuremote_total =
                store.home_rank_score_at("app:uuremote", Some(uuremote_os), scales, now);
            let chrome_os_only =
                store.home_rank_score_at("app:chrome", Some(chrome_os), scales, now);
            let usage_score = store.home_rank_score_at("app:usagedesk", None, scales, now);

            assert!(
                uuremote_total > chrome_os_only,
                "mult={os_multiplier}: uuremote ({uuremote_total}) should beat OS-only chrome ({chrome_os_only})"
            );
            assert!(
                chrome_os_only > 0 && usage_score > 0,
                "mult={os_multiplier}: both signals should produce positive scores"
            );
            assert_eq!(
                store.home_rank_score_at("app:never_used", None, scales, now),
                0
            );
        }
    }
}
