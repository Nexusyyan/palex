//! Local SQLite clipboard history store (WAL mode) with dedup, pinning, and retention.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use palex_protocol::{ClipItem, ClipKind, DevicePlatform, FileRefPayload, MAX_INLINE_TEXT_BYTES};
use rusqlite::{Connection, OptionalExtension, Row, params, params_from_iter};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::error::{ClipboardError, ClipboardResult};

/// MIME type identifying structured Palex file-reference clipboard entries.
pub const FILE_REF_MIME: &str = "application/vnd.palex.file-ref+json";

/// Formats a compact human-readable byte size string (for example `2.4 MB`).
pub fn format_human_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    let b = bytes as f64;
    if b >= GIB {
        format!("{:.2} GB", b / GIB)
    } else if b >= MIB {
        format!("{:.1} MB", b / MIB)
    } else if b >= KIB {
        format!("{:.1} KB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}

/// Builds a concise display preview string for a [`FileRefPayload`].
pub fn format_file_ref_preview(payload: &FileRefPayload) -> String {
    let size_label = format_human_bytes(payload.total_bytes);
    match payload.files.as_slice() {
        [] => format!("Files ({size_label})"),
        [single] => format!("{} ({size_label})", single.file_name),
        [first, rest @ ..] => {
            format!("{} +{} files ({size_label})", first.file_name, rest.len())
        }
    }
}

/// Default maximum character count retained in `preview_text`.
pub const DEFAULT_PREVIEW_MAX_CHARS: usize = 280;

/// Local clipboard entry persisted in SQLite.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredClipItem {
    pub id: String,
    pub kind: ClipKind,
    pub mime: String,
    pub sha256: String,
    pub byte_size: u64,
    pub preview_text: String,
    pub inline_text: Option<String>,
    pub thumb_b64: Option<String>,
    pub blob_path: Option<String>,
    pub image_width: Option<u32>,
    pub image_height: Option<u32>,
    pub origin_device_id: String,
    pub origin_platform: DevicePlatform,
    pub source_app: Option<String>,
    pub created_at_ms: i64,
    pub last_used_at_ms: i64,
    pub pinned: bool,
}

impl StoredClipItem {
    /// Returns raw base64 thumbnail payload (stripping any `data:...;base64,` prefix).
    pub fn thumb_raw_base64(&self) -> Option<&str> {
        let thumb = self.thumb_b64.as_deref()?;
        if let Some(idx) = thumb.find(";base64,") {
            Some(&thumb[idx + 8..])
        } else {
            Some(thumb)
        }
    }

    /// Converts this local entry into a validated wire protocol [`ClipItem`] for Phase 2 sync.
    pub fn to_protocol_item(&self, seq: u64, ttl_expires_at_ms: i64) -> ClipboardResult<ClipItem> {
        let inline_text = self
            .inline_text
            .as_deref()
            .map(|text| truncate_utf8_bytes(text, MAX_INLINE_TEXT_BYTES));

        let thumb_webp_b64 = self.thumb_raw_base64().map(str::to_string);
        let blob_sha256 = if self.kind == ClipKind::Image
            || (self.kind == ClipKind::Text
                && (self.blob_path.is_some() || self.byte_size > MAX_INLINE_TEXT_BYTES as u64))
        {
            Some(self.sha256.clone())
        } else {
            None
        };

        let item = ClipItem {
            id: self.id.clone(),
            seq,
            origin_device_id: self.origin_device_id.clone(),
            origin_platform: self.origin_platform,
            created_at_ms: self.created_at_ms,
            kind: self.kind,
            mime: self.mime.clone(),
            sha256: self.sha256.clone(),
            byte_size: self.byte_size,
            inline_text,
            thumb_webp_b64,
            blob_sha256,
            ttl_expires_at_ms,
            deleted: false,
        };
        item.validate()?;
        Ok(item)
    }

    /// Converts a replicated wire protocol [`ClipItem`] into a [`StoredClipItem`].
    pub fn from_protocol_item(
        item: &ClipItem,
        blob_path: Option<String>,
        image_dimensions: Option<(u32, u32)>,
        source_app: Option<String>,
    ) -> Self {
        let inline_text = item
            .inline_text
            .as_deref()
            .map(|text| truncate_utf8_bytes(text, MAX_INLINE_TEXT_BYTES));

        let preview_text = match item.kind {
            ClipKind::Text => inline_text
                .as_deref()
                .map(|t| build_preview_text(t, DEFAULT_PREVIEW_MAX_CHARS))
                .unwrap_or_else(|| item.mime.clone()),
            ClipKind::FileRef => inline_text
                .as_deref()
                .and_then(FileRefPayload::from_json)
                .map(|payload| format_file_ref_preview(&payload))
                .or_else(|| {
                    inline_text
                        .as_deref()
                        .map(|t| build_preview_text(t, DEFAULT_PREVIEW_MAX_CHARS))
                })
                .unwrap_or_else(|| item.mime.clone()),
            ClipKind::Image => match image_dimensions {
                Some((w, h)) => format!("Image {w}x{h} ({})", item.mime),
                None => format!("Image ({})", item.mime),
            },
        };

        let thumb_b64 = item.thumb_webp_b64.as_ref().map(|raw| {
            if raw.starts_with("data:") {
                raw.clone()
            } else {
                let mime = detect_image_mime_from_base64(raw);
                format!("data:{mime};base64,{raw}")
            }
        });

        Self {
            id: item.id.clone(),
            kind: item.kind,
            mime: item.mime.clone(),
            sha256: item.sha256.clone(),
            byte_size: item.byte_size,
            preview_text,
            inline_text,
            thumb_b64,
            blob_path,
            image_width: image_dimensions.map(|(w, _)| w),
            image_height: image_dimensions.map(|(_, h)| h),
            origin_device_id: item.origin_device_id.clone(),
            origin_platform: item.origin_platform,
            source_app,
            created_at_ms: item.created_at_ms,
            last_used_at_ms: item.created_at_ms,
            pinned: false,
        }
    }
}

/// Input payload for [`ClipboardStore::insert_or_bump`].
#[derive(Debug, Clone)]
pub struct NewClipItem {
    pub id: Option<String>,
    pub kind: ClipKind,
    pub mime: String,
    pub sha256: String,
    pub byte_size: u64,
    pub preview_text: String,
    pub inline_text: Option<String>,
    pub thumb_b64: Option<String>,
    pub blob_path: Option<String>,
    pub image_width: Option<u32>,
    pub image_height: Option<u32>,
    pub origin_device_id: String,
    pub origin_platform: DevicePlatform,
    pub source_app: Option<String>,
    pub now_ms: i64,
    pub pinned: bool,
}

/// Ordering strategy for [`ClipboardStore::list`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ClipListOrder {
    /// Pinned items first, then most recently used.
    #[default]
    PinnedFirst,
    /// Strictly by most recently used regardless of pin status.
    Chronological,
}

/// Filter and pagination parameters for [`ClipboardStore::list`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipListQuery {
    pub pinned_only: bool,
    pub kind: Option<ClipKind>,
    pub query: Option<String>,
    pub limit: usize,
    pub offset: usize,
    pub order: ClipListOrder,
}

impl Default for ClipListQuery {
    fn default() -> Self {
        Self {
            pinned_only: false,
            kind: None,
            query: None,
            limit: 100,
            offset: 0,
            order: ClipListOrder::PinnedFirst,
        }
    }
}

/// Lightweight candidate row returned during indexed clipboard search before
/// hydrating full [`StoredClipItem`] records for the final display page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipSearchCandidate {
    pub id: String,
    pub preview_text: String,
    pub source_app: Option<String>,
    pub origin_device_id: String,
    pub origin_platform: DevicePlatform,
    pub pinned: bool,
}

/// Candidate set returned by [`ClipboardStore::search_candidates`].
#[derive(Debug, Clone, Default)]
pub struct ClipSearchCandidates {
    pub candidates: Vec<ClipSearchCandidate>,
    /// Exact count of indexed matches when `fts_truncated` is `true`, otherwise `candidates.len()`.
    pub exact_match_count: Option<usize>,
    /// `true` when candidates came from the recent-preview fuzzy fallback after an FTS5 miss.
    pub is_fuzzy_fallback: bool,
}

/// Result of deleting a single clipboard entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeleteOutcome {
    pub item: StoredClipItem,
    pub orphaned_blob_path: Option<String>,
}

/// Result of clearing unpinned items or applying retention pruning.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct PruneOutcome {
    pub removed_count: usize,
    pub orphaned_blob_paths: Vec<String>,
}

/// SQLite-backed clipboard history repository configured in WAL mode.
pub struct ClipboardStore {
    conn: Connection,
}

impl ClipboardStore {
    /// Opens or initializes a SQLite clipboard store at `db_path` with WAL mode enabled.
    pub fn open(db_path: impl AsRef<Path>) -> ClipboardResult<Self> {
        let db_path = db_path.as_ref();
        if let Some(parent) = db_path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(db_path)?;
        Self::init_connection(conn)
    }

    /// Opens an in-memory SQLite clipboard store (primarily for tests).
    pub fn open_in_memory() -> ClipboardResult<Self> {
        let conn = Connection::open_in_memory()?;
        Self::init_connection(conn)
    }

    fn init_connection(mut conn: Connection) -> ClipboardResult<Self> {
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 5000;
             PRAGMA temp_store = MEMORY;",
        )?;

        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS clipboard_items (
                id TEXT PRIMARY KEY NOT NULL,
                kind TEXT NOT NULL,
                mime TEXT NOT NULL,
                sha256 TEXT NOT NULL UNIQUE,
                byte_size INTEGER NOT NULL,
                preview_text TEXT NOT NULL,
                inline_text TEXT,
                thumb_b64 TEXT,
                blob_path TEXT,
                image_width INTEGER,
                image_height INTEGER,
                origin_device_id TEXT NOT NULL,
                origin_platform TEXT NOT NULL,
                source_app TEXT,
                created_at_ms INTEGER NOT NULL,
                last_used_at_ms INTEGER NOT NULL,
                pinned INTEGER NOT NULL DEFAULT 0
            );
            CREATE INDEX IF NOT EXISTS idx_clipboard_order
                ON clipboard_items (pinned DESC, last_used_at_ms DESC, created_at_ms DESC);
            CREATE INDEX IF NOT EXISTS idx_clipboard_unpinned_order
                ON clipboard_items (last_used_at_ms DESC, created_at_ms DESC, id DESC)
                WHERE pinned = 0;
            CREATE INDEX IF NOT EXISTS idx_clipboard_last_used
                ON clipboard_items (last_used_at_ms DESC);
            CREATE INDEX IF NOT EXISTS idx_clipboard_kind
                ON clipboard_items (kind);",
        )?;

        Self::ensure_fts5_index(&mut conn)?;

        Ok(Self { conn })
    }

    fn ensure_fts5_index(conn: &mut Connection) -> ClipboardResult<()> {
        let user_version: i64 = conn.query_row("PRAGMA user_version;", [], |row| row.get(0))?;
        let fts_exists: bool = conn
            .query_row(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'clipboard_fts'",
                [],
                |_| Ok(true),
            )
            .optional()?
            .unwrap_or(false);

        if user_version < 2 || !fts_exists {
            let tx = conn.transaction()?;
            tx.execute_batch(
                "DROP TRIGGER IF EXISTS trg_clipboard_items_ai;
                 DROP TRIGGER IF EXISTS trg_clipboard_items_ad;
                 DROP TRIGGER IF EXISTS trg_clipboard_items_au;
                 DROP TABLE IF EXISTS clipboard_fts;
                 CREATE VIRTUAL TABLE clipboard_fts USING fts5(
                     preview_text,
                     inline_text,
                     source_app,
                     origin_device_id,
                     origin_platform,
                     mime,
                     content='clipboard_items',
                     content_rowid='rowid',
                     tokenize='trigram'
                 );
                 CREATE TRIGGER trg_clipboard_items_ai AFTER INSERT ON clipboard_items BEGIN
                     INSERT INTO clipboard_fts(
                         rowid, preview_text, inline_text, source_app,
                         origin_device_id, origin_platform, mime
                     ) VALUES (
                         new.rowid, new.preview_text, new.inline_text, new.source_app,
                         new.origin_device_id, new.origin_platform, new.mime
                     );
                 END;
                 CREATE TRIGGER trg_clipboard_items_ad AFTER DELETE ON clipboard_items BEGIN
                     INSERT INTO clipboard_fts(
                         clipboard_fts, rowid, preview_text, inline_text, source_app,
                         origin_device_id, origin_platform, mime
                     ) VALUES (
                         'delete', old.rowid, old.preview_text, old.inline_text, old.source_app,
                         old.origin_device_id, old.origin_platform, old.mime
                     );
                 END;
                 CREATE TRIGGER trg_clipboard_items_au AFTER UPDATE OF
                     preview_text, inline_text, source_app, origin_device_id, origin_platform, mime
                 ON clipboard_items BEGIN
                     INSERT INTO clipboard_fts(
                         clipboard_fts, rowid, preview_text, inline_text, source_app,
                         origin_device_id, origin_platform, mime
                     ) VALUES (
                         'delete', old.rowid, old.preview_text, old.inline_text, old.source_app,
                         old.origin_device_id, old.origin_platform, old.mime
                     );
                     INSERT INTO clipboard_fts(
                         rowid, preview_text, inline_text, source_app,
                         origin_device_id, origin_platform, mime
                     ) VALUES (
                         new.rowid, new.preview_text, new.inline_text, new.source_app,
                         new.origin_device_id, new.origin_platform, new.mime
                     );
                 END;
                 INSERT INTO clipboard_fts(clipboard_fts) VALUES('rebuild');
                 PRAGMA user_version = 2;",
            )?;
            tx.commit()?;
        }

        Ok(())
    }

    /// Returns the active SQLite journal mode (for diagnostics and tests).
    pub fn journal_mode(&self) -> ClipboardResult<String> {
        let mode: String = self
            .conn
            .query_row("PRAGMA journal_mode;", [], |row| row.get(0))?;
        Ok(mode)
    }

    /// Inserts a new clipboard entry or bumps an existing entry matching `sha256`.
    ///
    /// Deduplication updates `last_used_at_ms` (moving the entry to the top) while
    /// preserving its `id`, `created_at_ms`, and `pinned` state.
    pub fn insert_or_bump(&self, item: NewClipItem) -> ClipboardResult<StoredClipItem> {
        let (stored, _) = self.insert_or_bump_with_status(item)?;
        Ok(stored)
    }

    /// Inserts or bumps an entry and reports whether it deduplicated an existing item.
    pub fn insert_or_bump_with_status(
        &self,
        item: NewClipItem,
    ) -> ClipboardResult<(StoredClipItem, bool)> {
        let bounded_inline = item
            .inline_text
            .as_deref()
            .map(|text| truncate_utf8_bytes(text, MAX_INLINE_TEXT_BYTES));

        if let Some(existing) = self.get_by_sha256(&item.sha256)? {
            let next_last_used = existing.last_used_at_ms.max(item.now_ms);
            let next_source_app = item.source_app.or(existing.source_app.clone());
            let next_blob_path = existing.blob_path.clone().or(item.blob_path);
            let next_thumb = existing.thumb_b64.clone().or(item.thumb_b64);
            let next_width = existing.image_width.or(item.image_width);
            let next_height = existing.image_height.or(item.image_height);

            self.conn.execute(
                "UPDATE clipboard_items
                 SET last_used_at_ms = ?1,
                     source_app = ?2,
                     blob_path = ?3,
                     thumb_b64 = ?4,
                     image_width = ?5,
                     image_height = ?6
                 WHERE id = ?7",
                params![
                    next_last_used,
                    next_source_app,
                    next_blob_path,
                    next_thumb,
                    next_width.map(i64::from),
                    next_height.map(i64::from),
                    existing.id,
                ],
            )?;

            let updated = self
                .get_by_id(&existing.id)?
                .ok_or_else(|| ClipboardError::NotFound(existing.id))?;
            return Ok((updated, true));
        }

        let id = item
            .id
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| Uuid::now_v7().to_string());

        let preview_text = if item.preview_text.trim().is_empty() {
            bounded_inline
                .as_deref()
                .map(|t| build_preview_text(t, DEFAULT_PREVIEW_MAX_CHARS))
                .unwrap_or_else(|| item.mime.clone())
        } else {
            item.preview_text
        };

        self.conn.execute(
            "INSERT INTO clipboard_items (
                id, kind, mime, sha256, byte_size, preview_text, inline_text,
                thumb_b64, blob_path, image_width, image_height,
                origin_device_id, origin_platform, source_app,
                created_at_ms, last_used_at_ms, pinned
             ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6, ?7,
                ?8, ?9, ?10, ?11,
                ?12, ?13, ?14,
                ?15, ?16, ?17
             )",
            params![
                id,
                kind_to_str(item.kind),
                item.mime,
                item.sha256,
                i64::try_from(item.byte_size).unwrap_or(i64::MAX),
                preview_text,
                bounded_inline,
                item.thumb_b64,
                item.blob_path,
                item.image_width.map(i64::from),
                item.image_height.map(i64::from),
                item.origin_device_id,
                platform_to_str(item.origin_platform),
                item.source_app,
                item.now_ms,
                item.now_ms,
                if item.pinned { 1_i64 } else { 0_i64 },
            ],
        )?;

        let inserted = self
            .get_by_id(&id)?
            .ok_or_else(|| ClipboardError::NotFound(id))?;
        Ok((inserted, false))
    }

    /// Inserts or updates a replicated remote clipboard item without downloading image blobs.
    ///
    /// Preserves remote `id`, `origin_device_id`, `origin_platform`, `sha256`, and `thumb_b64`,
    /// keeping `blob_path = None` for remote images until lazily fetched on copy/paste.
    pub fn upsert_remote_item(&self, item: &ClipItem) -> ClipboardResult<StoredClipItem> {
        let converted = StoredClipItem::from_protocol_item(item, None, None, None);

        if let Some(existing) = self.get_by_id(&converted.id)? {
            let next_last_used = existing.last_used_at_ms.max(converted.created_at_ms);
            let next_thumb = existing.thumb_b64.clone().or(converted.thumb_b64);
            let next_inline = existing.inline_text.clone().or(converted.inline_text);
            let next_preview = if existing.preview_text.trim().is_empty() {
                converted.preview_text
            } else {
                existing.preview_text
            };
            self.conn.execute(
                "UPDATE clipboard_items
                 SET last_used_at_ms = ?1,
                     thumb_b64 = ?2,
                     inline_text = ?3,
                     preview_text = ?4
                 WHERE id = ?5",
                params![
                    next_last_used,
                    next_thumb,
                    next_inline,
                    next_preview,
                    existing.id,
                ],
            )?;
            return self
                .get_by_id(&existing.id)?
                .ok_or_else(|| ClipboardError::NotFound(existing.id));
        }

        if let Some(existing) = self.get_by_sha256(&converted.sha256)? {
            let next_last_used = existing.last_used_at_ms.max(converted.created_at_ms);
            let next_thumb = existing.thumb_b64.clone().or(converted.thumb_b64);
            let next_inline = existing.inline_text.clone().or(converted.inline_text);
            self.conn.execute(
                "UPDATE clipboard_items
                 SET last_used_at_ms = ?1,
                     thumb_b64 = ?2,
                     inline_text = ?3
                 WHERE id = ?4",
                params![next_last_used, next_thumb, next_inline, existing.id],
            )?;
            return self
                .get_by_id(&existing.id)?
                .ok_or_else(|| ClipboardError::NotFound(existing.id));
        }

        self.conn.execute(
            "INSERT INTO clipboard_items (
                id, kind, mime, sha256, byte_size, preview_text, inline_text,
                thumb_b64, blob_path, image_width, image_height,
                origin_device_id, origin_platform, source_app,
                created_at_ms, last_used_at_ms, pinned
             ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6, ?7,
                ?8, ?9, ?10, ?11,
                ?12, ?13, ?14,
                ?15, ?16, ?17
             )",
            params![
                converted.id,
                kind_to_str(converted.kind),
                converted.mime,
                converted.sha256,
                i64::try_from(converted.byte_size).unwrap_or(i64::MAX),
                converted.preview_text,
                converted.inline_text,
                converted.thumb_b64,
                converted.blob_path,
                converted.image_width.map(i64::from),
                converted.image_height.map(i64::from),
                converted.origin_device_id,
                platform_to_str(converted.origin_platform),
                converted.source_app,
                converted.created_at_ms,
                converted.last_used_at_ms,
                0_i64,
            ],
        )?;

        self.get_by_id(&converted.id)?
            .ok_or_else(|| ClipboardError::NotFound(converted.id))
    }

    /// Attaches a lazily fetched local blob path and optional dimensions to an existing entry.
    pub fn attach_blob(
        &self,
        id: &str,
        blob_path: &str,
        image_width: Option<u32>,
        image_height: Option<u32>,
    ) -> ClipboardResult<Option<StoredClipItem>> {
        let Some(existing) = self.get_by_id(id)? else {
            return Ok(None);
        };
        let next_width = image_width.or(existing.image_width);
        let next_height = image_height.or(existing.image_height);
        let next_preview = if existing.kind == ClipKind::Image
            && existing.image_width.is_none()
            && existing.image_height.is_none()
            && let (Some(w), Some(h)) = (next_width, next_height)
        {
            format!("Image {w}x{h} ({})", existing.mime)
        } else {
            existing.preview_text.clone()
        };

        self.conn.execute(
            "UPDATE clipboard_items
             SET blob_path = ?1,
                 image_width = ?2,
                 image_height = ?3,
                 preview_text = ?4
             WHERE id = ?5",
            params![
                blob_path,
                next_width.map(i64::from),
                next_height.map(i64::from),
                next_preview,
                id,
            ],
        )?;
        self.get_by_id(id)
    }

    /// Lists clipboard items matching filter, substring search, ordering, and pagination.
    pub fn list(&self, filter: &ClipListQuery) -> ClipboardResult<Vec<StoredClipItem>> {
        let mut conditions: Vec<&'static str> = Vec::new();
        let mut bound: Vec<rusqlite::types::Value> = Vec::new();
        let mut use_fts_join = false;

        if let Some(raw_query) = filter.query.as_deref() {
            let trimmed = raw_query.trim();
            if !trimmed.is_empty() {
                if let Some(fts_expr) = build_fts5_phrase_query(trimmed) {
                    use_fts_join = true;
                    conditions.push("clipboard_fts MATCH ?");
                    bound.push(rusqlite::types::Value::Text(fts_expr));
                } else {
                    let pattern = format!("%{}%", escape_like_pattern(&trimmed.to_lowercase()));
                    conditions.push(
                        "(LOWER(c.preview_text) LIKE ? ESCAPE '\\' \
                          OR LOWER(COALESCE(c.inline_text, '')) LIKE ? ESCAPE '\\' \
                          OR LOWER(COALESCE(c.source_app, '')) LIKE ? ESCAPE '\\' \
                          OR LOWER(c.mime) LIKE ? ESCAPE '\\')",
                    );
                    for _ in 0..4 {
                        bound.push(rusqlite::types::Value::Text(pattern.clone()));
                    }
                }
            }
        }

        if filter.pinned_only {
            conditions.push("c.pinned = 1");
        }

        if let Some(kind) = filter.kind {
            conditions.push("c.kind = ?");
            bound.push(rusqlite::types::Value::Text(kind_to_str(kind).to_string()));
        }

        let mut sql = String::from(
            "SELECT c.id, c.kind, c.mime, c.sha256, c.byte_size, c.preview_text, c.inline_text,
                    c.thumb_b64, c.blob_path, c.image_width, c.image_height,
                    c.origin_device_id, c.origin_platform, c.source_app,
                    c.created_at_ms, c.last_used_at_ms, c.pinned
             FROM ",
        );
        if use_fts_join {
            sql.push_str("clipboard_fts JOIN clipboard_items c ON c.rowid = clipboard_fts.rowid");
        } else {
            sql.push_str("clipboard_items c");
        }

        if !conditions.is_empty() {
            sql.push_str(" WHERE ");
            sql.push_str(&conditions.join(" AND "));
        }

        match filter.order {
            ClipListOrder::PinnedFirst => {
                sql.push_str(
                    " ORDER BY c.pinned DESC, c.last_used_at_ms DESC, c.created_at_ms DESC, c.id DESC",
                );
            }
            ClipListOrder::Chronological => {
                sql.push_str(" ORDER BY c.last_used_at_ms DESC, c.created_at_ms DESC, c.id DESC");
            }
        }

        sql.push_str(" LIMIT ? OFFSET ?");
        bound.push(rusqlite::types::Value::Integer(
            i64::try_from(filter.limit).unwrap_or(i64::MAX),
        ));
        bound.push(rusqlite::types::Value::Integer(
            i64::try_from(filter.offset).unwrap_or(i64::MAX),
        ));

        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(bound), map_row)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Searches across ALL stored clipboard rows (no 10k cutoff) via SQLite FTS5 trigram index
    /// and returns lightweight candidate metadata (omitting `thumb_b64` and bounding large bodies)
    /// for fast scoring before hydrating only the final page of winners.
    pub fn search_candidates(
        &self,
        raw_query: &str,
        pinned_only: bool,
        candidate_limit: usize,
    ) -> ClipboardResult<ClipSearchCandidates> {
        const RECENT_FUZZY_FALLBACK_LIMIT: usize = 200;

        let trimmed = raw_query.trim();
        if trimmed.is_empty() || candidate_limit == 0 {
            return Ok(ClipSearchCandidates::default());
        }

        let (fts_expr, has_short_token) = build_fts5_token_query(trimmed);

        if let Some(expr) = fts_expr {
            let mut sql = String::from(
                "SELECT c.id, c.preview_text, c.source_app,
                        c.origin_device_id, c.origin_platform, c.pinned
                 FROM clipboard_fts
                 JOIN clipboard_items c ON c.rowid = clipboard_fts.rowid
                 WHERE clipboard_fts MATCH ?1",
            );
            if pinned_only {
                sql.push_str(" AND c.pinned = 1");
            }
            sql.push_str(
                " ORDER BY c.pinned DESC, c.last_used_at_ms DESC, c.created_at_ms DESC, c.id DESC
                  LIMIT ?2",
            );

            let limit_i64 = i64::try_from(candidate_limit).unwrap_or(i64::MAX);
            let mut stmt = self.conn.prepare(&sql)?;
            let rows = stmt.query_map(params![&expr, limit_i64], map_candidate_row)?;
            let mut candidates = Vec::new();
            for row in rows {
                candidates.push(row?);
            }

            if !candidates.is_empty() {
                let exact_match_count = if !has_short_token && candidates.len() >= candidate_limit {
                    let count_sql = if pinned_only {
                        "SELECT COUNT(*) FROM clipboard_fts
                         JOIN clipboard_items c ON c.rowid = clipboard_fts.rowid
                         WHERE clipboard_fts MATCH ?1 AND c.pinned = 1"
                    } else {
                        "SELECT COUNT(*) FROM clipboard_fts WHERE clipboard_fts MATCH ?1"
                    };
                    let total: i64 =
                        self.conn
                            .query_row(count_sql, params![&expr], |row| row.get(0))?;
                    Some(usize::try_from(total).unwrap_or(candidates.len()))
                } else {
                    None
                };

                return Ok(ClipSearchCandidates {
                    candidates,
                    exact_match_count,
                    is_fuzzy_fallback: false,
                });
            }

            // FTS5 returned 0 exact/substring hits: allow fast subsequence fuzzy fallback
            // on the most recent 200 previews only (no inline_text or thumb_b64 read).
            if trimmed.chars().count() <= 32 {
                let recent = self.list_recent_preview_candidates(
                    pinned_only,
                    RECENT_FUZZY_FALLBACK_LIMIT.min(candidate_limit),
                )?;
                return Ok(ClipSearchCandidates {
                    candidates: recent,
                    exact_match_count: None,
                    is_fuzzy_fallback: true,
                });
            }

            return Ok(ClipSearchCandidates::default());
        }

        // Short 1-2 char queries cannot match trigram FTS5 tokens; run a lightweight
        // LIKE scan omitting `thumb_b64` and deferring large inline_text reads.
        let tokens: Vec<String> = trimmed
            .split_whitespace()
            .filter(|t| !t.is_empty())
            .map(|t| format!("%{}%", escape_like_pattern(&t.to_lowercase())))
            .collect();
        if tokens.is_empty() {
            return Ok(ClipSearchCandidates::default());
        }

        let mut sql = String::from(
            "SELECT id, preview_text, source_app, origin_device_id, origin_platform, pinned
             FROM clipboard_items
             WHERE ",
        );
        let mut conditions: Vec<&'static str> = Vec::new();
        let mut bound: Vec<rusqlite::types::Value> = Vec::new();

        if pinned_only {
            conditions.push("pinned = 1");
        }
        for pattern in &tokens {
            conditions.push(
                "(LOWER(preview_text) LIKE ? ESCAPE '\\' \
                  OR LOWER(COALESCE(inline_text, '')) LIKE ? ESCAPE '\\' \
                  OR LOWER(COALESCE(source_app, '')) LIKE ? ESCAPE '\\' \
                  OR LOWER(origin_device_id) LIKE ? ESCAPE '\\' \
                  OR LOWER(origin_platform) LIKE ? ESCAPE '\\')",
            );
            for _ in 0..5 {
                bound.push(rusqlite::types::Value::Text(pattern.clone()));
            }
        }
        sql.push_str(&conditions.join(" AND "));
        sql.push_str(
            " ORDER BY pinned DESC, last_used_at_ms DESC, created_at_ms DESC, id DESC
              LIMIT ?",
        );
        bound.push(rusqlite::types::Value::Integer(
            i64::try_from(candidate_limit).unwrap_or(i64::MAX),
        ));

        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(bound), map_candidate_row)?;
        let mut candidates = Vec::new();
        for row in rows {
            candidates.push(row?);
        }

        if candidates.is_empty() {
            let recent = self.list_recent_preview_candidates(
                pinned_only,
                RECENT_FUZZY_FALLBACK_LIMIT.min(candidate_limit),
            )?;
            return Ok(ClipSearchCandidates {
                candidates: recent,
                exact_match_count: None,
                is_fuzzy_fallback: true,
            });
        }

        Ok(ClipSearchCandidates {
            candidates,
            exact_match_count: None,
            is_fuzzy_fallback: false,
        })
    }

    fn list_recent_preview_candidates(
        &self,
        pinned_only: bool,
        limit: usize,
    ) -> ClipboardResult<Vec<ClipSearchCandidate>> {
        let sql = if pinned_only {
            "SELECT id, preview_text, source_app, origin_device_id, origin_platform, pinned
             FROM clipboard_items
             WHERE pinned = 1
             ORDER BY last_used_at_ms DESC, created_at_ms DESC, id DESC
             LIMIT ?1"
        } else {
            "SELECT id, preview_text, source_app, origin_device_id, origin_platform, pinned
             FROM clipboard_items
             ORDER BY pinned DESC, last_used_at_ms DESC, created_at_ms DESC, id DESC
             LIMIT ?1"
        };
        let mut stmt = self.conn.prepare(sql)?;
        let rows = stmt.query_map(
            params![i64::try_from(limit).unwrap_or(i64::MAX)],
            map_candidate_row,
        )?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Batch-fetches `inline_text` only for the narrow subset of FTS5 hits whose match
    /// occurred beyond `preview_text`.
    pub fn get_inline_texts_by_ids(&self, ids: &[&str]) -> ClipboardResult<Vec<(String, String)>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        const CHUNK_SIZE: usize = 500;
        let mut out = Vec::with_capacity(ids.len());
        for chunk in ids.chunks(CHUNK_SIZE) {
            let mut sql = String::from(
                "SELECT id, inline_text FROM clipboard_items WHERE inline_text IS NOT NULL AND id IN (",
            );
            for idx in 0..chunk.len() {
                if idx > 0 {
                    sql.push(',');
                }
                sql.push('?');
            }
            sql.push(')');
            let mut stmt = self.conn.prepare(&sql)?;
            let params_iter = chunk
                .iter()
                .map(|id| rusqlite::types::Value::Text((*id).to_string()));
            let rows = stmt.query_map(params_from_iter(params_iter), |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            for row in rows {
                out.push(row?);
            }
        }
        Ok(out)
    }

    /// Batch-hydrates full [`StoredClipItem`] records for the given IDs in chunks.
    pub fn get_by_ids(&self, ids: &[&str]) -> ClipboardResult<Vec<StoredClipItem>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        const CHUNK_SIZE: usize = 500;
        let mut out = Vec::with_capacity(ids.len());

        for chunk in ids.chunks(CHUNK_SIZE) {
            let mut sql = String::from(
                "SELECT id, kind, mime, sha256, byte_size, preview_text, inline_text,
                        thumb_b64, blob_path, image_width, image_height,
                        origin_device_id, origin_platform, source_app,
                        created_at_ms, last_used_at_ms, pinned
                 FROM clipboard_items
                 WHERE id IN (",
            );
            for idx in 0..chunk.len() {
                if idx > 0 {
                    sql.push(',');
                }
                sql.push('?');
            }
            sql.push(')');

            let mut stmt = self.conn.prepare(&sql)?;
            let params_iter = chunk
                .iter()
                .map(|id| rusqlite::types::Value::Text((*id).to_string()));
            let rows = stmt.query_map(params_from_iter(params_iter), map_row)?;
            for row in rows {
                out.push(row?);
            }
        }
        Ok(out)
    }

    /// Fetches a single clipboard entry by its unique `id`.
    pub fn get_by_id(&self, id: &str) -> ClipboardResult<Option<StoredClipItem>> {
        let item = self
            .conn
            .query_row(
                "SELECT id, kind, mime, sha256, byte_size, preview_text, inline_text,
                        thumb_b64, blob_path, image_width, image_height,
                        origin_device_id, origin_platform, source_app,
                        created_at_ms, last_used_at_ms, pinned
                 FROM clipboard_items
                 WHERE id = ?1",
                params![id],
                map_row,
            )
            .optional()?;
        Ok(item)
    }

    /// Fetches a single clipboard entry by its content `sha256` digest.
    pub fn get_by_sha256(&self, sha256: &str) -> ClipboardResult<Option<StoredClipItem>> {
        let item = self
            .conn
            .query_row(
                "SELECT id, kind, mime, sha256, byte_size, preview_text, inline_text,
                        thumb_b64, blob_path, image_width, image_height,
                        origin_device_id, origin_platform, source_app,
                        created_at_ms, last_used_at_ms, pinned
                 FROM clipboard_items
                 WHERE sha256 = ?1",
                params![sha256],
                map_row,
            )
            .optional()?;
        Ok(item)
    }

    /// Updates `last_used_at_ms` for an entry so it moves to the top of recency lists.
    pub fn touch(&self, id: &str, now_ms: i64) -> ClipboardResult<Option<StoredClipItem>> {
        let affected = self.conn.execute(
            "UPDATE clipboard_items SET last_used_at_ms = MAX(last_used_at_ms, ?1) WHERE id = ?2",
            params![now_ms, id],
        )?;
        if affected == 0 {
            return Ok(None);
        }
        self.get_by_id(id)
    }

    /// Toggles the pinned status of an entry and returns the updated item.
    pub fn toggle_pin(&self, id: &str) -> ClipboardResult<Option<StoredClipItem>> {
        let affected = self.conn.execute(
            "UPDATE clipboard_items SET pinned = CASE WHEN pinned = 0 THEN 1 ELSE 0 END WHERE id = ?1",
            params![id],
        )?;
        if affected == 0 {
            return Ok(None);
        }
        self.get_by_id(id)
    }

    /// Explicitly sets the pinned status of an entry.
    pub fn set_pin(&self, id: &str, pinned: bool) -> ClipboardResult<Option<StoredClipItem>> {
        let affected = self.conn.execute(
            "UPDATE clipboard_items SET pinned = ?1 WHERE id = ?2",
            params![if pinned { 1_i64 } else { 0_i64 }, id],
        )?;
        if affected == 0 {
            return Ok(None);
        }
        self.get_by_id(id)
    }

    /// Deletes a single entry by ID and returns any orphaned `blob_path` for GC.
    pub fn delete(&self, id: &str) -> ClipboardResult<Option<DeleteOutcome>> {
        let Some(existing) = self.get_by_id(id)? else {
            return Ok(None);
        };
        self.conn
            .execute("DELETE FROM clipboard_items WHERE id = ?1", params![id])?;

        let orphaned_blob_path = match existing.blob_path.as_deref() {
            Some(path) if !self.is_blob_path_referenced(path)? => Some(path.to_string()),
            _ => None,
        };

        Ok(Some(DeleteOutcome {
            item: existing,
            orphaned_blob_path,
        }))
    }

    /// Deletes all unpinned items while preserving pinned entries, returning orphaned blobs.
    pub fn clear_unpinned(&mut self) -> ClipboardResult<PruneOutcome> {
        let tx = self.conn.transaction()?;
        let candidate_paths: Vec<String> = {
            let mut stmt = tx.prepare(
                "SELECT DISTINCT blob_path FROM clipboard_items
                 WHERE pinned = 0 AND blob_path IS NOT NULL",
            )?;
            let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            out
        };

        let removed_count = tx.execute("DELETE FROM clipboard_items WHERE pinned = 0", [])?;
        let orphaned_blob_paths = filter_unreferenced_paths(&tx, candidate_paths)?;
        tx.commit()?;

        Ok(PruneOutcome {
            removed_count,
            orphaned_blob_paths,
        })
    }

    /// Prunes unpinned entries older than `retention_days` or exceeding `max_unpinned`.
    ///
    /// Pinned items are NEVER deleted. Returns orphaned blob paths for disk garbage collection.
    pub fn prune_retention(
        &mut self,
        max_unpinned: usize,
        retention_days: u32,
        now_ms: i64,
    ) -> ClipboardResult<PruneOutcome> {
        let tx = self.conn.transaction()?;
        let mut removed_count = 0usize;
        let mut candidate_paths: Vec<String> = Vec::new();

        if retention_days > 0 {
            let retention_ms = i64::from(retention_days).saturating_mul(86_400_000);
            let cutoff_ms = now_ms.saturating_sub(retention_ms);
            let mut expired_ids: Vec<String> = Vec::new();
            {
                let mut stmt = tx.prepare(
                    "SELECT id, blob_path FROM clipboard_items
                     WHERE pinned = 0 AND last_used_at_ms < ?1",
                )?;
                let rows = stmt.query_map(params![cutoff_ms], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
                })?;
                for row in rows {
                    let (id, blob_path) = row?;
                    expired_ids.push(id);
                    if let Some(path) = blob_path {
                        candidate_paths.push(path);
                    }
                }
            }
            if !expired_ids.is_empty() {
                let mut del_stmt = tx.prepare("DELETE FROM clipboard_items WHERE id = ?1")?;
                for id in &expired_ids {
                    removed_count += del_stmt.execute(params![id])?;
                }
            }
        }

        let unpinned_count: usize = {
            let count: i64 = tx.query_row(
                "SELECT COUNT(*) FROM clipboard_items WHERE pinned = 0",
                [],
                |row| row.get(0),
            )?;
            usize::try_from(count).unwrap_or(0)
        };
        let excess_count = unpinned_count.saturating_sub(max_unpinned);

        if excess_count > 0 {
            let mut excess_ids: Vec<String> = Vec::with_capacity(excess_count);
            {
                let mut stmt = tx.prepare(
                    "SELECT id, blob_path FROM clipboard_items
                     WHERE pinned = 0
                     ORDER BY last_used_at_ms ASC, created_at_ms ASC, id ASC
                     LIMIT ?1",
                )?;
                let limit_i64 = i64::try_from(excess_count).unwrap_or(i64::MAX);
                let rows = stmt.query_map(params![limit_i64], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
                })?;
                for row in rows {
                    let (id, blob_path) = row?;
                    excess_ids.push(id);
                    if let Some(path) = blob_path {
                        candidate_paths.push(path);
                    }
                }
            }
            if !excess_ids.is_empty() {
                let mut del_stmt = tx.prepare("DELETE FROM clipboard_items WHERE id = ?1")?;
                for id in &excess_ids {
                    removed_count += del_stmt.execute(params![id])?;
                }
            }
        }

        let orphaned_blob_paths = if candidate_paths.is_empty() {
            Vec::new()
        } else {
            filter_unreferenced_paths(&tx, candidate_paths)?
        };
        tx.commit()?;

        Ok(PruneOutcome {
            removed_count,
            orphaned_blob_paths,
        })
    }

    /// Returns total number of stored clipboard entries (pinned + unpinned).
    pub fn count(&self) -> ClipboardResult<usize> {
        let count: i64 =
            self.conn
                .query_row("SELECT COUNT(*) FROM clipboard_items", [], |row| row.get(0))?;
        Ok(usize::try_from(count).unwrap_or(0))
    }

    /// Returns the number of pinned entries.
    pub fn count_pinned(&self) -> ClipboardResult<usize> {
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM clipboard_items WHERE pinned = 1",
            [],
            |row| row.get(0),
        )?;
        Ok(usize::try_from(count).unwrap_or(0))
    }

    /// Returns all currently referenced blob paths and SHA-256 digests for full GC sweeps.
    pub fn referenced_blobs(&self) -> ClipboardResult<(HashSet<PathBuf>, HashSet<String>)> {
        let mut paths = HashSet::new();
        let mut hashes = HashSet::new();
        let mut stmt = self
            .conn
            .prepare("SELECT sha256, blob_path FROM clipboard_items")?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
        })?;
        for row in rows {
            let (sha256, blob_path) = row?;
            if let Some(path) = blob_path {
                paths.insert(PathBuf::from(path));
                hashes.insert(sha256);
            }
        }
        Ok((paths, hashes))
    }

    /// Returns true if any stored entry currently references `blob_path`.
    pub fn is_blob_path_referenced(&self, blob_path: &str) -> ClipboardResult<bool> {
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM clipboard_items WHERE blob_path = ?1",
            params![blob_path],
            |row| row.get(0),
        )?;
        Ok(count > 0)
    }
}

fn detect_image_mime_from_base64(raw_b64: &str) -> &'static str {
    let trimmed = raw_b64.trim();
    if trimmed.starts_with("/9j/") {
        "image/jpeg"
    } else if trimmed.starts_with("iVBOR") {
        "image/png"
    } else {
        "image/webp"
    }
}

/// Builds a compact trimmed preview snippet suitable for palette list rows.
pub fn build_preview_text(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let mut out = String::new();
    let mut prev_was_space = false;
    let mut chars_written = 0usize;

    for ch in trimmed.chars() {
        let normalized = if ch == '\r' || ch == '\n' || ch == '\t' {
            ' '
        } else {
            ch
        };
        if normalized == ' ' {
            if prev_was_space {
                continue;
            }
            prev_was_space = true;
        } else {
            prev_was_space = false;
        }
        if chars_written >= max_chars {
            out.push_str("...");
            break;
        }
        out.push(normalized);
        chars_written += 1;
    }

    out.trim_end().to_string()
}

/// Truncates a UTF-8 string cleanly on a character boundary to at most `max_bytes`.
pub fn truncate_utf8_bytes(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

fn filter_unreferenced_paths(
    tx: &rusqlite::Transaction<'_>,
    candidate_paths: Vec<String>,
) -> ClipboardResult<Vec<String>> {
    let mut unique = HashSet::new();
    let mut orphaned = Vec::new();
    let mut check_stmt =
        tx.prepare("SELECT COUNT(*) FROM clipboard_items WHERE blob_path = ?1")?;

    for path in candidate_paths {
        if !unique.insert(path.clone()) {
            continue;
        }
        let count: i64 = check_stmt.query_row(params![&path], |row| row.get(0))?;
        if count == 0 {
            orphaned.push(path);
        }
    }
    Ok(orphaned)
}

fn build_fts5_phrase_query(trimmed: &str) -> Option<String> {
    if trimmed.chars().count() < 3 {
        return None;
    }
    let escaped = trimmed.replace('"', "\"\"");
    Some(format!("\"{escaped}\""))
}

fn build_fts5_token_query(trimmed: &str) -> (Option<String>, bool) {
    let mut long_tokens = Vec::new();
    let mut has_short_token = false;

    for token in trimmed.split_whitespace() {
        if token.chars().count() >= 3 {
            let escaped = token.replace('"', "\"\"");
            long_tokens.push(format!("\"{escaped}\""));
        } else if !token.is_empty() {
            has_short_token = true;
        }
    }

    if long_tokens.is_empty() {
        (None, has_short_token)
    } else {
        (Some(long_tokens.join(" AND ")), has_short_token)
    }
}

fn map_candidate_row(row: &Row<'_>) -> rusqlite::Result<ClipSearchCandidate> {
    let platform_str: String = row.get(4)?;
    let pinned_int: i64 = row.get(5)?;
    Ok(ClipSearchCandidate {
        id: row.get(0)?,
        preview_text: row.get(1)?,
        source_app: row.get(2)?,
        origin_device_id: row.get(3)?,
        origin_platform: str_to_platform(&platform_str),
        pinned: pinned_int != 0,
    })
}

fn escape_like_pattern(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            other => out.push(other),
        }
    }
    out
}

fn kind_to_str(kind: ClipKind) -> &'static str {
    match kind {
        ClipKind::Text => "text",
        ClipKind::Image => "image",
        ClipKind::FileRef => "file_ref",
    }
}

fn str_to_kind(value: &str) -> ClipKind {
    match value {
        "image" => ClipKind::Image,
        "file_ref" => ClipKind::FileRef,
        _ => ClipKind::Text,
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

fn str_to_platform(value: &str) -> DevicePlatform {
    match value {
        "macos" => DevicePlatform::Macos,
        "windows" => DevicePlatform::Windows,
        "ios" => DevicePlatform::Ios,
        _ => DevicePlatform::Linux,
    }
}

fn map_row(row: &Row<'_>) -> rusqlite::Result<StoredClipItem> {
    let kind_str: String = row.get(1)?;
    let byte_size_i64: i64 = row.get(4)?;
    let image_width: Option<i64> = row.get(9)?;
    let image_height: Option<i64> = row.get(10)?;
    let platform_str: String = row.get(12)?;
    let pinned_int: i64 = row.get(16)?;

    Ok(StoredClipItem {
        id: row.get(0)?,
        kind: str_to_kind(&kind_str),
        mime: row.get(2)?,
        sha256: row.get(3)?,
        byte_size: u64::try_from(byte_size_i64).unwrap_or(0),
        preview_text: row.get(5)?,
        inline_text: row.get(6)?,
        thumb_b64: row.get(7)?,
        blob_path: row.get(8)?,
        image_width: image_width.and_then(|v| u32::try_from(v).ok()),
        image_height: image_height.and_then(|v| u32::try_from(v).ok()),
        origin_device_id: row.get(11)?,
        origin_platform: str_to_platform(&platform_str),
        source_app: row.get(13)?,
        created_at_ms: row.get(14)?,
        last_used_at_ms: row.get(15)?,
        pinned: pinned_int != 0,
    })
}
