//! SQLite WAL-backed TTL key-value cache with stale-while-revalidate support
//! and bounded LRU eviction (zero background polling timers).

use std::fs;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, params};

use crate::error::PluginError;

/// Default maximum entry cap for [`KvCache`].
pub const DEFAULT_KV_MAX_ENTRIES: usize = 2_048;

/// Thread-safe (`Send + Sync`) SQLite key-value cache supporting TTL expiration,
/// stale-while-revalidate reads, and bounded LRU eviction with zero timers.
pub struct KvCache {
    conn: Mutex<Connection>,
    max_entries: usize,
}

impl std::fmt::Debug for KvCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KvCache")
            .field("max_entries", &self.max_entries)
            .finish_non_exhaustive()
    }
}

impl KvCache {
    /// Opens or creates a file-backed SQLite WAL cache at `path` with the default entry cap.
    pub fn open_file(path: impl AsRef<Path>) -> Result<Self, PluginError> {
        Self::open_file_with_capacity(path, DEFAULT_KV_MAX_ENTRIES)
    }

    /// Opens or creates a file-backed SQLite WAL cache at `path` with a custom entry cap.
    pub fn open_file_with_capacity(
        path: impl AsRef<Path>,
        max_entries: usize,
    ) -> Result<Self, PluginError> {
        let path = path.as_ref();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA busy_timeout = 5000;",
        )?;
        init_schema(&conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
            max_entries: max_entries.max(1),
        })
    }

    /// Opens an in-memory SQLite cache with the default entry cap (ideal for tests).
    pub fn open_in_memory() -> Result<Self, PluginError> {
        Self::open_in_memory_with_capacity(DEFAULT_KV_MAX_ENTRIES)
    }

    /// Opens an in-memory SQLite cache with a custom entry cap.
    pub fn open_in_memory_with_capacity(max_entries: usize) -> Result<Self, PluginError> {
        let conn = Connection::open_in_memory()?;
        conn.execute_batch("PRAGMA busy_timeout = 5000;")?;
        init_schema(&conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
            max_entries: max_entries.max(1),
        })
    }

    /// Returns the configured bounded entry cap.
    pub fn max_entries(&self) -> usize {
        self.max_entries
    }

    /// Returns the cached JSON value only when it has not yet expired.
    ///
    /// Expired entries are left untouched so callers using [`Self::get_stale_ok`]
    /// can still perform stale-while-revalidate reads until explicitly pruned.
    pub fn get_fresh(&self, namespace: &str, key: &str) -> Result<Option<String>, PluginError> {
        self.get_fresh_at(namespace, key, now_epoch_ms())
    }

    /// Deterministic clock variant of [`Self::get_fresh`].
    pub fn get_fresh_at(
        &self,
        namespace: &str,
        key: &str,
        now_ms: i64,
    ) -> Result<Option<String>, PluginError> {
        let conn = self.lock_conn()?;
        let row: Option<(String, i64)> = conn
            .query_row(
                "SELECT value_json, expires_at_ms
                 FROM kv_cache
                 WHERE namespace = ?1 AND key = ?2",
                params![namespace, key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;

        match row {
            Some((value_json, expires_at_ms)) if expires_at_ms > now_ms => {
                conn.execute(
                    "UPDATE kv_cache
                     SET accessed_at_ms = ?1
                     WHERE namespace = ?2 AND key = ?3",
                    params![now_ms, namespace, key],
                )?;
                Ok(Some(value_json))
            }
            _ => Ok(None),
        }
    }

    /// Returns `Some((value_json, is_stale))` whether fresh or expired.
    ///
    /// `is_stale` is `true` when `expires_at_ms <= now_ms`.
    pub fn get_stale_ok(
        &self,
        namespace: &str,
        key: &str,
    ) -> Result<Option<(String, bool)>, PluginError> {
        self.get_stale_ok_at(namespace, key, now_epoch_ms())
    }

    /// Deterministic clock variant of [`Self::get_stale_ok`].
    pub fn get_stale_ok_at(
        &self,
        namespace: &str,
        key: &str,
        now_ms: i64,
    ) -> Result<Option<(String, bool)>, PluginError> {
        let conn = self.lock_conn()?;
        let row: Option<(String, i64)> = conn
            .query_row(
                "SELECT value_json, expires_at_ms
                 FROM kv_cache
                 WHERE namespace = ?1 AND key = ?2",
                params![namespace, key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;

        match row {
            Some((value_json, expires_at_ms)) => {
                conn.execute(
                    "UPDATE kv_cache
                     SET accessed_at_ms = ?1
                     WHERE namespace = ?2 AND key = ?3",
                    params![now_ms, namespace, key],
                )?;
                let is_stale = expires_at_ms <= now_ms;
                Ok(Some((value_json, is_stale)))
            }
            None => Ok(None),
        }
    }

    /// Inserts or replaces `(namespace, key)` with `value_json` and `ttl`,
    /// enforcing the bounded `max_entries` LRU cap inline.
    pub fn set_with_ttl(
        &self,
        namespace: &str,
        key: &str,
        value_json: &str,
        ttl: Duration,
    ) -> Result<(), PluginError> {
        self.set_with_ttl_at(namespace, key, value_json, ttl, now_epoch_ms())
    }

    /// Deterministic clock variant of [`Self::set_with_ttl`].
    pub fn set_with_ttl_at(
        &self,
        namespace: &str,
        key: &str,
        value_json: &str,
        ttl: Duration,
        now_ms: i64,
    ) -> Result<(), PluginError> {
        let ttl_ms = i64::try_from(ttl.as_millis()).unwrap_or(i64::MAX);
        let expires_at_ms = now_ms.saturating_add(ttl_ms);

        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO kv_cache (namespace, key, value_json, updated_at_ms, expires_at_ms, accessed_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(namespace, key) DO UPDATE SET
                 value_json = excluded.value_json,
                 updated_at_ms = excluded.updated_at_ms,
                 expires_at_ms = excluded.expires_at_ms,
                 accessed_at_ms = excluded.accessed_at_ms",
            params![namespace, key, value_json, now_ms, expires_at_ms, now_ms],
        )?;

        enforce_lru_cap(&conn, self.max_entries, namespace, key)?;
        Ok(())
    }

    /// Removes a single `(namespace, key)` entry. Returns `true` if a row existed.
    pub fn delete(&self, namespace: &str, key: &str) -> Result<bool, PluginError> {
        let conn = self.lock_conn()?;
        let affected = conn.execute(
            "DELETE FROM kv_cache WHERE namespace = ?1 AND key = ?2",
            params![namespace, key],
        )?;
        Ok(affected > 0)
    }

    /// Removes all entries whose `expires_at_ms <= now_ms`. Returns deleted row count.
    pub fn prune_expired(&self) -> Result<usize, PluginError> {
        self.prune_expired_at(now_epoch_ms())
    }

    /// Deterministic clock variant of [`Self::prune_expired`].
    pub fn prune_expired_at(&self, now_ms: i64) -> Result<usize, PluginError> {
        let conn = self.lock_conn()?;
        let removed = conn.execute(
            "DELETE FROM kv_cache WHERE expires_at_ms <= ?1",
            params![now_ms],
        )?;
        Ok(removed)
    }

    /// Lists up to `limit` non-expired entries in `namespace`, ordered newest updated first.
    pub fn list_namespace(
        &self,
        namespace: &str,
        limit: usize,
    ) -> Result<Vec<(String, String)>, PluginError> {
        self.list_namespace_at(namespace, limit, now_epoch_ms())
    }

    /// Deterministic clock variant of [`Self::list_namespace`].
    pub fn list_namespace_at(
        &self,
        namespace: &str,
        limit: usize,
        now_ms: i64,
    ) -> Result<Vec<(String, String)>, PluginError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT key, value_json
             FROM kv_cache
             WHERE namespace = ?1 AND expires_at_ms > ?2
             ORDER BY updated_at_ms DESC, key ASC
             LIMIT ?3",
        )?;
        let rows = stmt.query_map(
            params![namespace, now_ms, i64::try_from(limit).unwrap_or(i64::MAX)],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Returns the total number of rows currently stored across all namespaces.
    pub fn len(&self) -> Result<usize, PluginError> {
        let conn = self.lock_conn()?;
        let count: i64 = conn.query_row("SELECT COUNT(*) FROM kv_cache", [], |r| r.get(0))?;
        Ok(usize::try_from(count.max(0)).unwrap_or(0))
    }

    /// Returns `true` when the cache stores zero entries.
    pub fn is_empty(&self) -> Result<bool, PluginError> {
        Ok(self.len()? == 0)
    }

    fn lock_conn(&self) -> Result<std::sync::MutexGuard<'_, Connection>, PluginError> {
        self.conn
            .lock()
            .map_err(|_| PluginError::Execution("kv cache mutex poisoned".to_string()))
    }
}

fn init_schema(conn: &Connection) -> Result<(), PluginError> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS kv_cache (
             namespace TEXT NOT NULL,
             key TEXT NOT NULL,
             value_json TEXT NOT NULL,
             updated_at_ms INTEGER NOT NULL,
             expires_at_ms INTEGER NOT NULL,
             accessed_at_ms INTEGER NOT NULL,
             PRIMARY KEY (namespace, key)
         );
         CREATE INDEX IF NOT EXISTS idx_kv_cache_accessed
             ON kv_cache (accessed_at_ms ASC, updated_at_ms ASC);
         CREATE INDEX IF NOT EXISTS idx_kv_cache_expires
             ON kv_cache (expires_at_ms ASC);",
    )?;
    Ok(())
}

fn enforce_lru_cap(
    conn: &Connection,
    max_entries: usize,
    keep_ns: &str,
    keep_key: &str,
) -> Result<usize, PluginError> {
    let count: i64 = conn.query_row("SELECT COUNT(*) FROM kv_cache", [], |r| r.get(0))?;
    let current = usize::try_from(count.max(0)).unwrap_or(0);
    if current <= max_entries {
        return Ok(0);
    }

    let overflow = i64::try_from(current - max_entries).unwrap_or(i64::MAX);
    let evicted = conn.execute(
        "DELETE FROM kv_cache
         WHERE rowid IN (
             SELECT rowid
             FROM kv_cache
             WHERE NOT (namespace = ?1 AND key = ?2)
             ORDER BY accessed_at_ms ASC, updated_at_ms ASC, namespace ASC, key ASC
             LIMIT ?3
         )",
        params![keep_ns, keep_key, overflow],
    )?;
    Ok(evicted)
}

fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const _: fn() = || {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<KvCache>();
    };

    #[test]
    fn ttl_fresh_stale_and_prune_semantics() {
        let cache = KvCache::open_in_memory().expect("open in-memory kv");
        let t0 = 1_700_000_000_000i64;

        cache
            .set_with_ttl_at("rates", "usd", r#"{"CNY":7.2}"#, Duration::from_secs(60), t0)
            .expect("set rate");

        // Fresh before expiration.
        assert_eq!(
            cache
                .get_fresh_at("rates", "usd", t0 + 30_000)
                .expect("fresh"),
            Some(r#"{"CNY":7.2}"#.to_string())
        );
        assert_eq!(
            cache
                .get_stale_ok_at("rates", "usd", t0 + 30_000)
                .expect("stale ok while fresh"),
            Some((r#"{"CNY":7.2}"#.to_string(), false))
        );

        // Expired at t0 + 60_000: get_fresh returns None, get_stale_ok returns stale=true.
        assert_eq!(
            cache
                .get_fresh_at("rates", "usd", t0 + 60_000)
                .expect("expired fresh"),
            None
        );
        assert_eq!(
            cache
                .get_stale_ok_at("rates", "usd", t0 + 60_000)
                .expect("expired stale ok"),
            Some((r#"{"CNY":7.2}"#.to_string(), true))
        );

        // Pruning removes expired entries.
        let pruned = cache.prune_expired_at(t0 + 60_000).expect("prune");
        assert_eq!(pruned, 1);
        assert!(cache.is_empty().expect("empty"));
    }

    #[test]
    fn enforces_lru_max_entries_eviction_on_write() {
        let cache = KvCache::open_in_memory_with_capacity(2).expect("open capped kv");
        let t0 = 1_700_000_000_000i64;

        cache
            .set_with_ttl_at("tr", "k1", "\"v1\"", Duration::from_secs(3600), t0)
            .expect("set k1");
        cache
            .set_with_ttl_at("tr", "k2", "\"v2\"", Duration::from_secs(3600), t0 + 10)
            .expect("set k2");

        // Touch k1 so k2 becomes least-recently used.
        assert_eq!(
            cache.get_fresh_at("tr", "k1", t0 + 20).expect("touch k1"),
            Some("\"v1\"".to_string())
        );

        // Writing k3 evicts k2 and retains k1 + k3.
        cache
            .set_with_ttl_at("tr", "k3", "\"v3\"", Duration::from_secs(3600), t0 + 30)
            .expect("set k3");

        assert_eq!(cache.len().expect("len"), 2);
        assert!(
            cache
                .get_fresh_at("tr", "k2", t0 + 35)
                .expect("k2 evicted")
                .is_none()
        );
        assert_eq!(
            cache.get_fresh_at("tr", "k1", t0 + 35).expect("k1 kept"),
            Some("\"v1\"".to_string())
        );
        assert_eq!(
            cache.get_fresh_at("tr", "k3", t0 + 35).expect("k3 kept"),
            Some("\"v3\"".to_string())
        );
    }

    #[test]
    fn file_backed_wal_persists_delete_and_list_namespace() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("cache").join("providers.sqlite");
        let t0 = 1_700_000_000_000i64;

        {
            let cache = KvCache::open_file(&db_path).expect("open file kv");
            cache
                .set_with_ttl_at("shell", "1", "\"git status\"", Duration::from_secs(600), t0)
                .expect("set 1");
            cache
                .set_with_ttl_at(
                    "shell",
                    "2",
                    "\"cargo test\"",
                    Duration::from_secs(600),
                    t0 + 100,
                )
                .expect("set 2");
            cache
                .set_with_ttl_at("other", "x", "\"ignored\"", Duration::from_secs(600), t0)
                .expect("set other");
        }

        // Reopen from disk to confirm durability.
        let reopened = KvCache::open_file(&db_path).expect("reopen file kv");
        let listed = reopened
            .list_namespace_at("shell", 10, t0 + 200)
            .expect("list shell");
        assert_eq!(
            listed,
            vec![
                ("2".to_string(), "\"cargo test\"".to_string()),
                ("1".to_string(), "\"git status\"".to_string()),
            ]
        );

        assert!(reopened.delete("shell", "1").expect("delete existing"));
        assert!(!reopened.delete("shell", "1").expect("delete missing"));
        assert_eq!(reopened.len().expect("len"), 2);
    }
}
