//! SQLite WAL metadata store and content-addressed disk blob store.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use palex_protocol::{ClipItem, ClipKind, DevicePlatform};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use crate::error::RelayError;

/// Metadata tracked per content-addressed blob in SQLite.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlobMeta {
    pub sha256: String,
    pub byte_size: u64,
    pub mime: String,
    pub created_at_ms: i64,
    pub last_accessed_at_ms: i64,
}

/// Outcome of persisting a pushed `ClipItem`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PushOutcome {
    /// Item was newly stored (or updated) with an authoritative server sequence number.
    Stored { item: ClipItem },
    /// Duplicate active item with identical `id` and `sha256`; no new sequence allocated.
    Idempotent { seq: u64 },
}

/// Outcome of processing a `DeleteItem` request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeleteOutcome {
    /// Active item transitioned to a tombstone with a newly allocated sequence number.
    Deleted { tombstone: ClipItem },
    /// Item was already deleted previously; no new tombstone broadcast needed.
    AlreadyDeleted { seq: u64 },
    /// Unknown item ID; acknowledged idempotently with the current server sequence.
    NotFound { latest_seq: u64 },
}

/// Summary of work performed during one TTL and orphan-blob sweep pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SweepReport {
    pub expired_items: usize,
    pub deleted_blobs: usize,
}

/// Validates that a blob digest is strictly 64 lowercase ASCII hexadecimal characters.
pub fn is_valid_sha256_hex(digest: &str) -> bool {
    digest.len() == 64 && digest.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Encodes raw bytes into lowercase ASCII hexadecimal text.
pub fn encode_hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

/// Returns current wall-clock time as Unix epoch milliseconds.
pub fn now_unix_ms() -> i64 {
    let duration = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

/// Persistent SQLite WAL + content-addressed blob storage engine for `palex-relay`.
pub struct RelayStore {
    conn: Mutex<Connection>,
    blobs_dir: PathBuf,
    max_blob_bytes: u64,
    default_ttl_ms: i64,
    tmp_counter: AtomicU64,
}

impl RelayStore {
    /// Opens or initializes `<data_dir>/relay.db` (WAL mode) and `<data_dir>/blobs/`.
    pub fn open(
        data_dir: &Path,
        max_blob_bytes: u64,
        default_ttl: Duration,
    ) -> Result<Self, RelayError> {
        fs::create_dir_all(data_dir)?;
        let blobs_dir = data_dir.join("blobs");
        fs::create_dir_all(&blobs_dir)?;

        let db_path = data_dir.join("relay.db");
        let conn = Connection::open(&db_path)?;

        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 5000;

             CREATE TABLE IF NOT EXISTS relay_meta (
                 key TEXT PRIMARY KEY,
                 value INTEGER NOT NULL
             );

             INSERT OR IGNORE INTO relay_meta (key, value) VALUES ('latest_seq', 0);

             CREATE TABLE IF NOT EXISTS clip_items (
                 id TEXT PRIMARY KEY,
                 seq INTEGER NOT NULL UNIQUE,
                 origin_device_id TEXT NOT NULL,
                 origin_platform TEXT NOT NULL,
                 created_at_ms INTEGER NOT NULL,
                 kind TEXT NOT NULL,
                 mime TEXT NOT NULL,
                 sha256 TEXT NOT NULL,
                 byte_size INTEGER NOT NULL,
                 inline_text TEXT,
                 thumb_webp_b64 TEXT,
                 blob_sha256 TEXT,
                 ttl_expires_at_ms INTEGER NOT NULL,
                 deleted INTEGER NOT NULL DEFAULT 0
             );

             CREATE INDEX IF NOT EXISTS idx_clip_items_seq
                 ON clip_items (seq);
             CREATE INDEX IF NOT EXISTS idx_clip_items_ttl
                 ON clip_items (ttl_expires_at_ms);
             CREATE INDEX IF NOT EXISTS idx_clip_items_blob
                 ON clip_items (blob_sha256)
                 WHERE blob_sha256 IS NOT NULL;

             CREATE TABLE IF NOT EXISTS blobs (
                 sha256 TEXT PRIMARY KEY,
                 byte_size INTEGER NOT NULL,
                 mime TEXT NOT NULL,
                 created_at_ms INTEGER NOT NULL,
                 last_accessed_at_ms INTEGER NOT NULL
             );

             CREATE INDEX IF NOT EXISTS idx_blobs_lru
                 ON blobs (last_accessed_at_ms ASC, created_at_ms ASC);",
        )?;

        let default_ttl_ms = i64::try_from(default_ttl.as_millis()).unwrap_or(i64::MAX);

        Ok(Self {
            conn: Mutex::new(conn),
            blobs_dir,
            max_blob_bytes,
            default_ttl_ms,
            tmp_counter: AtomicU64::new(1),
        })
    }

    /// Returns the directory holding `<sha256>.bin` blob files.
    pub fn blobs_dir(&self) -> &Path {
        &self.blobs_dir
    }

    /// Resolves `<data_dir>/blobs/<sha256>.bin` after re-validating the digest.
    pub fn blob_path(&self, sha256: &str) -> Result<PathBuf, RelayError> {
        if !is_valid_sha256_hex(sha256) {
            return Err(RelayError::InvalidDigest(
                "blob digest must be 64 lowercase hex characters".to_string(),
            ));
        }
        Ok(self.blobs_dir.join(format!("{sha256}.bin")))
    }

    /// Allocates a unique staging path inside `<data_dir>/blobs/` for atomic uploads.
    pub fn next_temp_blob_path(&self, sha256: &str) -> Result<PathBuf, RelayError> {
        if !is_valid_sha256_hex(sha256) {
            return Err(RelayError::InvalidDigest(
                "blob digest must be 64 lowercase hex characters".to_string(),
            ));
        }
        let seq = self.tmp_counter.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        Ok(self.blobs_dir.join(format!(".tmp-{sha256}-{pid}-{seq}")))
    }

    /// Returns the configured SQLite journal mode string (used by diagnostics/tests).
    pub fn journal_mode(&self) -> Result<String, RelayError> {
        let conn = self.lock_conn()?;
        let mode: String = conn.pragma_query_value(None, "journal_mode", |row| row.get(0))?;
        Ok(mode)
    }

    /// Returns the current authoritative monotonic sequence counter.
    pub fn latest_seq(&self) -> Result<u64, RelayError> {
        let conn = self.lock_conn()?;
        read_latest_seq(&conn)
    }

    /// Queries all non-expired items (including tombstones) with `seq > last_seq` ordered `seq ASC`.
    pub fn items_since(
        &self,
        last_seq: u64,
        now_ms: i64,
    ) -> Result<(Vec<ClipItem>, u64), RelayError> {
        let conn = self.lock_conn()?;
        let latest = read_latest_seq(&conn)?;
        let last_seq_i64 = u64_to_i64(last_seq, "last_seq")?;

        let mut stmt = conn.prepare(
            "SELECT id, seq, origin_device_id, origin_platform, created_at_ms, kind, mime,
                    sha256, byte_size, inline_text, thumb_webp_b64, blob_sha256,
                    ttl_expires_at_ms, deleted
             FROM clip_items
             WHERE seq > ?1 AND ttl_expires_at_ms > ?2
             ORDER BY seq ASC",
        )?;

        let mut rows = stmt.query(params![last_seq_i64, now_ms])?;
        let mut items = Vec::new();
        while let Some(row) = rows.next()? {
            items.push(row_to_clip_item(row)?);
        }
        Ok((items, latest))
    }

    /// Persists a validated `ClipItem` with an authoritative monotonic `seq`.
    pub fn push_item(&self, item: ClipItem, now_ms: i64) -> Result<PushOutcome, RelayError> {
        self.push_item_with_hook(item, now_ms, |_| {})
    }

    /// Persists a validated `ClipItem` and invokes `on_committed` immediately after SQLite
    /// commit while still holding the store serialization lock so broadcasts preserve `seq` order.
    pub fn push_item_with_hook<F>(
        &self,
        mut item: ClipItem,
        now_ms: i64,
        on_committed: F,
    ) -> Result<PushOutcome, RelayError>
    where
        F: FnOnce(&ClipItem),
    {
        item.validate()?;
        if item.id.trim().is_empty() {
            return Err(RelayError::StorageInvariant(
                "item id must not be empty".to_string(),
            ));
        }

        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let existing: Option<(i64, String, i64)> = tx
            .query_row(
                "SELECT seq, sha256, deleted FROM clip_items WHERE id = ?1",
                params![&item.id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;

        if let Some((existing_seq, existing_sha256, existing_deleted)) = existing {
            // Tombstone dominance: a stale retry must never resurrect a deleted item.
            if existing_deleted != 0 {
                tx.commit()?;
                return Ok(PushOutcome::Idempotent {
                    seq: i64_to_u64(existing_seq, "clip_items.seq")?,
                });
            }
            if !item.deleted && existing_sha256 == item.sha256 {
                tx.commit()?;
                return Ok(PushOutcome::Idempotent {
                    seq: i64_to_u64(existing_seq, "clip_items.seq")?,
                });
            }
        }

        let new_seq = allocate_next_seq(&tx)?;
        item.seq = new_seq;
        if item.ttl_expires_at_ms <= 0 {
            item.ttl_expires_at_ms = now_ms.saturating_add(self.default_ttl_ms);
        }

        let seq_i64 = u64_to_i64(item.seq, "clip_items.seq")?;
        let byte_size_i64 = u64_to_i64(item.byte_size, "clip_items.byte_size")?;
        let deleted_i64 = i64::from(item.deleted);

        tx.execute(
            "INSERT INTO clip_items (
                 id, seq, origin_device_id, origin_platform, created_at_ms, kind, mime,
                 sha256, byte_size, inline_text, thumb_webp_b64, blob_sha256,
                 ttl_expires_at_ms, deleted
             ) VALUES (
                 ?1, ?2, ?3, ?4, ?5, ?6, ?7,
                 ?8, ?9, ?10, ?11, ?12,
                 ?13, ?14
             )
             ON CONFLICT(id) DO UPDATE SET
                 seq = excluded.seq,
                 origin_device_id = excluded.origin_device_id,
                 origin_platform = excluded.origin_platform,
                 created_at_ms = excluded.created_at_ms,
                 kind = excluded.kind,
                 mime = excluded.mime,
                 sha256 = excluded.sha256,
                 byte_size = excluded.byte_size,
                 inline_text = excluded.inline_text,
                 thumb_webp_b64 = excluded.thumb_webp_b64,
                 blob_sha256 = excluded.blob_sha256,
                 ttl_expires_at_ms = excluded.ttl_expires_at_ms,
                 deleted = excluded.deleted",
            params![
                &item.id,
                seq_i64,
                &item.origin_device_id,
                platform_to_str(item.origin_platform),
                item.created_at_ms,
                kind_to_str(item.kind),
                &item.mime,
                &item.sha256,
                byte_size_i64,
                item.inline_text.as_deref(),
                item.thumb_webp_b64.as_deref(),
                item.blob_sha256.as_deref(),
                item.ttl_expires_at_ms,
                deleted_i64,
            ],
        )?;

        tx.commit()?;
        on_committed(&item);
        Ok(PushOutcome::Stored { item })
    }

    /// Marks an item deleted (tombstone), bumps its monotonic sequence, and GCs orphaned blobs.
    pub fn delete_item(&self, id: &str, now_ms: i64) -> Result<DeleteOutcome, RelayError> {
        self.delete_item_with_hook(id, now_ms, |_| {})
    }

    /// Marks an item deleted and invokes `on_committed` immediately after SQLite commit while
    /// still holding the store serialization lock so broadcasts and disk unlinks stay serialized.
    pub fn delete_item_with_hook<F>(
        &self,
        id: &str,
        now_ms: i64,
        on_committed: F,
    ) -> Result<DeleteOutcome, RelayError>
    where
        F: FnOnce(&ClipItem),
    {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let existing = tx
            .query_row(
                "SELECT id, seq, origin_device_id, origin_platform, created_at_ms, kind, mime,
                        sha256, byte_size, inline_text, thumb_webp_b64, blob_sha256,
                        ttl_expires_at_ms, deleted
                 FROM clip_items
                 WHERE id = ?1",
                params![id],
                row_to_clip_item_rusqlite,
            )
            .optional()?;

        let Some(existing_result) = existing else {
            let latest_seq = read_latest_seq(&tx)?;
            tx.commit()?;
            return Ok(DeleteOutcome::NotFound { latest_seq });
        };

        let mut item = existing_result?;
        if item.deleted {
            tx.commit()?;
            return Ok(DeleteOutcome::AlreadyDeleted { seq: item.seq });
        }

        let old_blob = item.blob_sha256.take();
        let new_seq = allocate_next_seq(&tx)?;
        item.seq = new_seq;
        item.deleted = true;
        item.inline_text = None;
        item.thumb_webp_b64 = None;
        item.blob_sha256 = None;
        item.ttl_expires_at_ms = item
            .ttl_expires_at_ms
            .max(now_ms.saturating_add(self.default_ttl_ms));

        let seq_i64 = u64_to_i64(item.seq, "clip_items.seq")?;
        tx.execute(
            "UPDATE clip_items
             SET seq = ?1,
                 inline_text = NULL,
                 thumb_webp_b64 = NULL,
                 blob_sha256 = NULL,
                 ttl_expires_at_ms = ?2,
                 deleted = 1
             WHERE id = ?3",
            params![seq_i64, item.ttl_expires_at_ms, &item.id],
        )?;

        let mut orphan_to_unlink: Option<String> = None;
        if let Some(blob_sha256) = old_blob {
            let still_referenced: i64 = tx.query_row(
                "SELECT EXISTS(
                     SELECT 1 FROM clip_items
                     WHERE blob_sha256 = ?1 AND deleted = 0
                 )",
                params![&blob_sha256],
                |row| row.get(0),
            )?;
            if still_referenced == 0 {
                tx.execute("DELETE FROM blobs WHERE sha256 = ?1", params![&blob_sha256])?;
                if is_valid_sha256_hex(&blob_sha256) {
                    orphan_to_unlink = Some(blob_sha256);
                }
            }
        }

        tx.commit()?;

        if let Some(digest) = orphan_to_unlink {
            self.remove_blob_file_best_effort(&digest);
        }
        on_committed(&item);

        Ok(DeleteOutcome::Deleted { tombstone: item })
    }

    /// Atomically moves a staged blob file into place, records SQLite metadata, and enforces LRU quota.
    pub fn commit_blob(
        &self,
        sha256: &str,
        tmp_path: &Path,
        byte_size: u64,
        mime: &str,
        now_ms: i64,
    ) -> Result<BlobMeta, RelayError> {
        let final_path = self.blob_path(sha256)?;
        let byte_size_i64 = u64_to_i64(byte_size, "blobs.byte_size")?;
        let normalized_mime = normalize_mime(mime);

        let mut conn = self.lock_conn()?;

        let renamed_new_file = if final_path.is_file() {
            let _ = fs::remove_file(tmp_path);
            false
        } else {
            fs::rename(tmp_path, &final_path)?;
            true
        };

        let tx_result: Result<(BlobMeta, Vec<String>), RelayError> = (|| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

            tx.execute(
                "INSERT INTO blobs (sha256, byte_size, mime, created_at_ms, last_accessed_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?4)
                 ON CONFLICT(sha256) DO UPDATE SET
                     byte_size = excluded.byte_size,
                     mime = CASE
                         WHEN excluded.mime != 'application/octet-stream' THEN excluded.mime
                         ELSE blobs.mime
                     END,
                     last_accessed_at_ms = excluded.last_accessed_at_ms",
                params![sha256, byte_size_i64, normalized_mime, now_ms],
            )?;

            let meta = tx.query_row(
                "SELECT sha256, byte_size, mime, created_at_ms, last_accessed_at_ms
                 FROM blobs
                 WHERE sha256 = ?1",
                params![sha256],
                row_to_blob_meta_rusqlite,
            )??;

            let total_i64: i64 = tx.query_row(
                "SELECT COALESCE(SUM(byte_size), 0) FROM blobs",
                [],
                |row| row.get(0),
            )?;
            let mut total_bytes = i64_to_u64(total_i64, "blobs.sum_byte_size")?;

            let mut evicted_digests = Vec::new();
            if total_bytes > self.max_blob_bytes {
                // Evict unreferenced blobs before actively referenced blobs, oldest LRU first.
                let candidates: Vec<(String, u64)> = {
                    let mut stmt = tx.prepare(
                        "SELECT b.sha256, b.byte_size
                         FROM blobs b
                         WHERE b.sha256 != ?1
                         ORDER BY
                             EXISTS(
                                 SELECT 1
                                 FROM clip_items c
                                 WHERE c.blob_sha256 = b.sha256
                                   AND c.deleted = 0
                             ) ASC,
                             b.last_accessed_at_ms ASC,
                             b.created_at_ms ASC,
                             b.sha256 ASC",
                    )?;
                    let mut rows = stmt.query(params![sha256])?;
                    let mut list = Vec::new();
                    while let Some(row) = rows.next()? {
                        let digest: String = row.get(0)?;
                        let size = i64_to_u64(row.get(1)?, "blobs.byte_size")?;
                        list.push((digest, size));
                    }
                    list
                };

                for (candidate_digest, candidate_size) in candidates {
                    if total_bytes <= self.max_blob_bytes {
                        break;
                    }
                    tx.execute(
                        "DELETE FROM blobs WHERE sha256 = ?1",
                        params![&candidate_digest],
                    )?;
                    total_bytes = total_bytes.saturating_sub(candidate_size);
                    evicted_digests.push(candidate_digest);
                }
            }

            tx.commit()?;
            Ok((meta, evicted_digests))
        })();

        let (meta, evicted_digests) = match tx_result {
            Ok(ok) => ok,
            Err(err) => {
                if renamed_new_file {
                    let _ = fs::remove_file(&final_path);
                }
                return Err(err);
            }
        };

        for digest in evicted_digests {
            self.remove_blob_file_best_effort(&digest);
        }

        Ok(meta)
    }

    /// Checks whether a blob exists both in SQLite and on disk (for `HEAD /v1/blobs/{sha256}`).
    pub fn head_blob(&self, sha256: &str) -> Result<Option<BlobMeta>, RelayError> {
        let path = self.blob_path(sha256)?;
        let conn = self.lock_conn()?;

        let found = conn
            .query_row(
                "SELECT sha256, byte_size, mime, created_at_ms, last_accessed_at_ms
                 FROM blobs
                 WHERE sha256 = ?1",
                params![sha256],
                row_to_blob_meta_rusqlite,
            )
            .optional()?;

        let Some(meta_res) = found else {
            return Ok(None);
        };
        let meta = meta_res?;

        if !path.is_file() {
            let _ = conn.execute("DELETE FROM blobs WHERE sha256 = ?1", params![sha256]);
            return Ok(None);
        }
        Ok(Some(meta))
    }

    /// Looks up a blob for reading (`GET /v1/blobs/{sha256}`) and refreshes `last_accessed_at_ms`.
    pub fn get_blob_for_read(
        &self,
        sha256: &str,
        now_ms: i64,
    ) -> Result<Option<(BlobMeta, PathBuf)>, RelayError> {
        let path = self.blob_path(sha256)?;
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let found = tx
            .query_row(
                "SELECT sha256, byte_size, mime, created_at_ms, last_accessed_at_ms
                 FROM blobs
                 WHERE sha256 = ?1",
                params![sha256],
                row_to_blob_meta_rusqlite,
            )
            .optional()?;

        let Some(meta_res) = found else {
            tx.commit()?;
            return Ok(None);
        };
        let mut meta = meta_res?;

        if !path.is_file() {
            let _ = tx.execute("DELETE FROM blobs WHERE sha256 = ?1", params![sha256]);
            tx.commit()?;
            return Ok(None);
        }

        tx.execute(
            "UPDATE blobs SET last_accessed_at_ms = ?1 WHERE sha256 = ?2",
            params![now_ms, sha256],
        )?;
        tx.commit()?;

        meta.last_accessed_at_ms = now_ms;
        Ok(Some((meta, path)))
    }

    /// Sweeps expired `clip_items` and unreferenced blobs older than the configured TTL.
    pub fn sweep_expired(&self, now_ms: i64) -> Result<SweepReport, RelayError> {
        let cutoff_ms = now_ms.saturating_sub(self.default_ttl_ms);

        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let expired_items = tx.execute(
            "DELETE FROM clip_items WHERE ttl_expires_at_ms <= ?1",
            params![now_ms],
        )?;

        let orphan_digests: Vec<String> = {
            let mut stmt = tx.prepare(
                "SELECT b.sha256
                 FROM blobs b
                 WHERE b.last_accessed_at_ms <= ?1
                   AND NOT EXISTS (
                       SELECT 1
                       FROM clip_items c
                       WHERE c.blob_sha256 = b.sha256
                         AND c.deleted = 0
                   )",
            )?;
            let mut rows = stmt.query(params![cutoff_ms])?;
            let mut digests = Vec::new();
            while let Some(row) = rows.next()? {
                digests.push(row.get(0)?);
            }
            digests
        };

        for digest in &orphan_digests {
            tx.execute("DELETE FROM blobs WHERE sha256 = ?1", params![digest])?;
        }

        tx.commit()?;

        for digest in &orphan_digests {
            self.remove_blob_file_best_effort(digest);
        }

        Ok(SweepReport {
            expired_items,
            deleted_blobs: orphan_digests.len(),
        })
    }

    fn remove_blob_file_best_effort(&self, sha256: &str) {
        if let Ok(path) = self.blob_path(sha256)
            && let Err(err) = fs::remove_file(&path)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(error = %err, digest = %sha256, "failed to remove blob file");
        }
    }

    fn lock_conn(&self) -> Result<std::sync::MutexGuard<'_, Connection>, RelayError> {
        self.conn.lock().map_err(|_| {
            RelayError::StorageInvariant("sqlite connection mutex poisoned".to_string())
        })
    }
}

fn read_latest_seq(conn: &Connection) -> Result<u64, RelayError> {
    let val: i64 = conn.query_row(
        "SELECT value FROM relay_meta WHERE key = 'latest_seq'",
        [],
        |row| row.get(0),
    )?;
    i64_to_u64(val, "relay_meta.latest_seq")
}

fn allocate_next_seq(conn: &Connection) -> Result<u64, RelayError> {
    conn.execute(
        "UPDATE relay_meta SET value = value + 1 WHERE key = 'latest_seq'",
        [],
    )?;
    read_latest_seq(conn)
}

fn normalize_mime(mime: &str) -> &str {
    let trimmed = mime.trim();
    if trimmed.is_empty() {
        "application/octet-stream"
    } else {
        trimmed
    }
}

fn platform_to_str(platform: DevicePlatform) -> &'static str {
    match platform {
        DevicePlatform::Macos => "macos",
        DevicePlatform::Windows => "windows",
        DevicePlatform::Ios => "ios",
        DevicePlatform::Linux => "linux",
    }
}

fn str_to_platform(raw: &str) -> Result<DevicePlatform, RelayError> {
    match raw {
        "macos" => Ok(DevicePlatform::Macos),
        "windows" => Ok(DevicePlatform::Windows),
        "ios" => Ok(DevicePlatform::Ios),
        "linux" => Ok(DevicePlatform::Linux),
        other => Err(RelayError::StorageInvariant(format!(
            "unknown origin_platform '{other}'"
        ))),
    }
}

fn kind_to_str(kind: ClipKind) -> &'static str {
    match kind {
        ClipKind::Text => "text",
        ClipKind::Image => "image",
        ClipKind::FileRef => "file_ref",
    }
}

fn str_to_kind(raw: &str) -> Result<ClipKind, RelayError> {
    match raw {
        "text" => Ok(ClipKind::Text),
        "image" => Ok(ClipKind::Image),
        "file_ref" => Ok(ClipKind::FileRef),
        other => Err(RelayError::StorageInvariant(format!(
            "unknown clip kind '{other}'"
        ))),
    }
}

fn u64_to_i64(value: u64, field: &str) -> Result<i64, RelayError> {
    i64::try_from(value)
        .map_err(|_| RelayError::StorageInvariant(format!("{field} exceeds SQLite integer range")))
}

fn i64_to_u64(value: i64, field: &str) -> Result<u64, RelayError> {
    u64::try_from(value)
        .map_err(|_| RelayError::StorageInvariant(format!("{field} must not be negative")))
}

fn row_to_clip_item(row: &rusqlite::Row<'_>) -> Result<ClipItem, RelayError> {
    let seq_i64: i64 = row.get(1)?;
    let platform_str: String = row.get(3)?;
    let kind_str: String = row.get(5)?;
    let byte_size_i64: i64 = row.get(8)?;
    let deleted_i64: i64 = row.get(13)?;

    Ok(ClipItem {
        id: row.get(0)?,
        seq: i64_to_u64(seq_i64, "clip_items.seq")?,
        origin_device_id: row.get(2)?,
        origin_platform: str_to_platform(&platform_str)?,
        created_at_ms: row.get(4)?,
        kind: str_to_kind(&kind_str)?,
        mime: row.get(6)?,
        sha256: row.get(7)?,
        byte_size: i64_to_u64(byte_size_i64, "clip_items.byte_size")?,
        inline_text: row.get(9)?,
        thumb_webp_b64: row.get(10)?,
        blob_sha256: row.get(11)?,
        ttl_expires_at_ms: row.get(12)?,
        deleted: deleted_i64 != 0,
    })
}

fn row_to_clip_item_rusqlite(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<Result<ClipItem, RelayError>> {
    Ok(row_to_clip_item(row))
}

fn row_to_blob_meta_rusqlite(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<Result<BlobMeta, RelayError>> {
    let sha256: String = row.get(0)?;
    let byte_size_i64: i64 = row.get(1)?;
    let mime: String = row.get(2)?;
    let created_at_ms: i64 = row.get(3)?;
    let last_accessed_at_ms: i64 = row.get(4)?;
    Ok(i64_to_u64(byte_size_i64, "blobs.byte_size").map(|byte_size| BlobMeta {
        sha256,
        byte_size,
        mime,
        created_at_ms,
        last_accessed_at_ms,
    }))
}

#[cfg(test)]
mod tests {
    use sha2::{Digest, Sha256};
    use tempfile::TempDir;

    use super::*;

    fn sha256_hex(bytes: &[u8]) -> String {
        encode_hex_lower(&Sha256::digest(bytes))
    }

    fn make_text_item(id: &str, text: &str, ttl_expires_at_ms: i64) -> ClipItem {
        ClipItem {
            id: id.to_string(),
            seq: 0,
            origin_device_id: "mac-1".to_string(),
            origin_platform: DevicePlatform::Macos,
            created_at_ms: 1_700_000_000_000,
            kind: ClipKind::Text,
            mime: "text/plain".to_string(),
            sha256: sha256_hex(text.as_bytes()),
            byte_size: text.len() as u64,
            inline_text: Some(text.to_string()),
            thumb_webp_b64: None,
            blob_sha256: None,
            ttl_expires_at_ms,
            deleted: false,
        }
    }

    #[test]
    fn validates_strict_lowercase_64_hex_digests() {
        let valid = sha256_hex(b"palex");
        assert!(is_valid_sha256_hex(&valid));
        assert!(!is_valid_sha256_hex(&valid.to_uppercase()));
        assert!(!is_valid_sha256_hex("../etc/passwd"));
        assert!(!is_valid_sha256_hex(&valid[..63]));
        assert!(!is_valid_sha256_hex(&format!("{valid}a")));
    }

    #[test]
    fn sqlite_wal_mode_and_idempotent_push_and_tombstone_delete() {
        let dir = TempDir::new().expect("tempdir");
        let store = RelayStore::open(dir.path(), 1024 * 1024, Duration::from_secs(3600))
            .expect("open store");
        assert_eq!(store.journal_mode().expect("journal mode"), "wal");

        let now = 1_700_000_000_000_i64;
        let item = make_text_item("item-1", "hello", now + 60_000);

        let stored = match store.push_item(item.clone(), now).expect("push 1") {
            PushOutcome::Stored { item } => item,
            other => panic!("expected Stored, got {other:?}"),
        };
        assert_eq!(stored.seq, 1);

        // Idempotent duplicate push must not bump seq.
        assert_eq!(
            store.push_item(item, now).expect("push dup"),
            PushOutcome::Idempotent { seq: 1 }
        );
        assert_eq!(store.latest_seq().expect("latest_seq"), 1);

        // Delete creates tombstone with seq 2 and clears payload.
        let tombstone = match store.delete_item("item-1", now + 10).expect("delete") {
            DeleteOutcome::Deleted { tombstone } => tombstone,
            other => panic!("expected Deleted, got {other:?}"),
        };
        assert_eq!(tombstone.seq, 2);
        assert!(tombstone.deleted);
        assert!(tombstone.inline_text.is_none());
        assert!(tombstone.thumb_webp_b64.is_none());

        // Catch-up from seq 0 sees tombstone.
        let (batch, latest) = store.items_since(0, now + 20).expect("items_since");
        assert_eq!(latest, 2);
        assert_eq!(batch.len(), 1);
        assert!(batch[0].deleted);
        assert_eq!(batch[0].seq, 2);

        // Unknown delete returns NotFound with current latest_seq.
        assert_eq!(
            store.delete_item("does-not-exist", now + 30).expect("del"),
            DeleteOutcome::NotFound { latest_seq: 2 }
        );
    }

    #[test]
    fn blob_lru_eviction_and_access_refresh() {
        let dir = TempDir::new().expect("tempdir");
        // Quota holds 100 bytes; each blob is 40 bytes -> max 2 blobs fit.
        let store =
            RelayStore::open(dir.path(), 100, Duration::from_secs(3600)).expect("open store");

        let a = vec![b'a'; 40];
        let b = vec![b'b'; 40];
        let c = vec![b'c'; 40];
        let da = sha256_hex(&a);
        let db = sha256_hex(&b);
        let dc = sha256_hex(&c);

        for (digest, bytes, ts) in [(&da, &a, 1_000_i64), (&db, &b, 2_000_i64)] {
            let tmp = store.next_temp_blob_path(digest).expect("tmp");
            fs::write(&tmp, bytes).expect("write tmp");
            store
                .commit_blob(digest, &tmp, bytes.len() as u64, "image/webp", ts)
                .expect("commit");
        }

        // Touch `a` at ts=3000 so `b` (ts=2000) becomes LRU.
        assert!(
            store
                .get_blob_for_read(&da, 3_000)
                .expect("read a")
                .is_some()
        );

        let tmp_c = store.next_temp_blob_path(&dc).expect("tmp c");
        fs::write(&tmp_c, &c).expect("write c");
        store
            .commit_blob(&dc, &tmp_c, c.len() as u64, "image/webp", 4_000)
            .expect("commit c");

        assert!(store.head_blob(&da).expect("head a").is_some());
        assert!(store.head_blob(&dc).expect("head c").is_some());
        assert!(store.head_blob(&db).expect("head b").is_none());
        assert!(!store.blob_path(&db).expect("path b").exists());
    }

    #[test]
    fn stale_push_retry_does_not_resurrect_deleted_tombstone() {
        let dir = TempDir::new().expect("tempdir");
        let store = RelayStore::open(dir.path(), 1024 * 1024, Duration::from_secs(3600))
            .expect("open store");
        let now = 1_700_000_000_000_i64;
        let item = make_text_item("tomb-item", "sensitive", now + 60_000);

        store.push_item(item.clone(), now).expect("push");
        match store.delete_item("tomb-item", now + 10).expect("delete") {
            DeleteOutcome::Deleted { tombstone } => assert_eq!(tombstone.seq, 2),
            other => panic!("expected Deleted, got {other:?}"),
        }

        // Retrying the original active PushItem must remain idempotent and keep deleted=true.
        assert_eq!(
            store.push_item(item, now + 20).expect("retry push"),
            PushOutcome::Idempotent { seq: 2 }
        );
        assert_eq!(store.latest_seq().expect("latest_seq"), 2);

        let (batch, latest) = store.items_since(0, now + 30).expect("items_since");
        assert_eq!(latest, 2);
        assert_eq!(batch.len(), 1);
        assert!(batch[0].deleted);
        assert!(batch[0].inline_text.is_none());
    }

    #[test]
    fn blob_lru_evicts_unreferenced_blobs_before_live_referenced_blobs() {
        let dir = TempDir::new().expect("tempdir");
        let store =
            RelayStore::open(dir.path(), 100, Duration::from_secs(3600)).expect("open store");

        let live_bytes = vec![b'L'; 40];
        let orphan_bytes = vec![b'O'; 40];
        let fresh_bytes = vec![b'F'; 40];
        let d_live = sha256_hex(&live_bytes);
        let d_orphan = sha256_hex(&orphan_bytes);
        let d_fresh = sha256_hex(&fresh_bytes);

        // Live blob is OLDER (ts=1000) than orphan blob (ts=2000), but referenced by an active item.
        let tmp_live = store.next_temp_blob_path(&d_live).expect("tmp live");
        fs::write(&tmp_live, &live_bytes).expect("write live");
        store
            .commit_blob(&d_live, &tmp_live, live_bytes.len() as u64, "image/webp", 1_000)
            .expect("commit live");

        let img_item = ClipItem {
            id: "live-img".to_string(),
            seq: 0,
            origin_device_id: "mac-1".to_string(),
            origin_platform: DevicePlatform::Macos,
            created_at_ms: 1_000,
            kind: ClipKind::Image,
            mime: "image/webp".to_string(),
            sha256: d_live.clone(),
            byte_size: live_bytes.len() as u64,
            inline_text: None,
            thumb_webp_b64: None,
            blob_sha256: Some(d_live.clone()),
            ttl_expires_at_ms: 10_000,
            deleted: false,
        };
        store.push_item(img_item, 1_000).expect("push live img");

        let tmp_orphan = store.next_temp_blob_path(&d_orphan).expect("tmp orphan");
        fs::write(&tmp_orphan, &orphan_bytes).expect("write orphan");
        store
            .commit_blob(
                &d_orphan,
                &tmp_orphan,
                orphan_bytes.len() as u64,
                "image/webp",
                2_000,
            )
            .expect("commit orphan");

        // Adding a 3rd 40-byte blob pushes total to 120 > 100 -> orphan must evict first.
        let tmp_fresh = store.next_temp_blob_path(&d_fresh).expect("tmp fresh");
        fs::write(&tmp_fresh, &fresh_bytes).expect("write fresh");
        store
            .commit_blob(
                &d_fresh,
                &tmp_fresh,
                fresh_bytes.len() as u64,
                "image/webp",
                3_000,
            )
            .expect("commit fresh");

        assert!(store.head_blob(&d_live).expect("head live").is_some());
        assert!(store.head_blob(&d_fresh).expect("head fresh").is_some());
        assert!(store.head_blob(&d_orphan).expect("head orphan").is_none());
        assert!(!store.blob_path(&d_orphan).expect("path orphan").exists());
    }
}
