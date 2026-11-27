//! Lightweight frequency + recency ("frecency") ranking store with JSON persistence.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::CoreError;

/// Maximum additive ranking boost awarded by frecency scoring.
pub const MAX_FRECENCY_BOOST: u32 = 250;

/// Half-life for recency decay in milliseconds (7 days).
const HALF_LIFE_MS: f64 = 7.0 * 24.0 * 60.0 * 60.0 * 1000.0;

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
}
