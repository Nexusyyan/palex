//! Persistent sync cursor (`last_seq`) and bounded offline outbound retry queue.

use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use palex_protocol::ClipItem;
use serde::{Deserialize, Serialize};

use crate::config::derive_scoped_state_path;
use crate::error::SyncError;

/// Default maximum number of pending outbound operations retained in the offline queue.
pub const DEFAULT_MAX_PENDING_OPS: usize = 256;

static TMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Queued local clipboard mutation waiting for relay acknowledgement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum PendingOp {
    Push(ClipItem),
    PushWithBlob {
        item: ClipItem,
        blob_path: PathBuf,
    },
    Delete {
        id: String,
    },
}

impl PendingOp {
    /// Returns the clipboard item identifier targeted by this operation.
    pub fn item_id(&self) -> &str {
        match self {
            PendingOp::Push(item) => &item.id,
            PendingOp::PushWithBlob { item, .. } => &item.id,
            PendingOp::Delete { id } => id,
        }
    }
}

/// On-disk JSON representation of the sync cursor and offline outbound queue.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedSyncState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    #[serde(default)]
    pub last_seq: u64,
    #[serde(default)]
    pub pending_ops: VecDeque<PendingOp>,
}

/// Manages monotonic `last_seq` cursor tracking and a bounded deduplicated FIFO outbound queue.
#[derive(Debug)]
pub struct SyncStateStore {
    path: Option<PathBuf>,
    state: PersistedSyncState,
    max_pending_ops: usize,
}

impl SyncStateStore {
    /// Opens or creates a state store at `path` (or purely in-memory if `None`).
    pub fn open(path: Option<PathBuf>) -> Result<Self, SyncError> {
        Self::open_with_capacity(path, DEFAULT_MAX_PENDING_OPS)
    }

    /// Opens or creates a state store with an explicit outbound queue capacity.
    pub fn open_with_capacity(
        path: Option<PathBuf>,
        max_pending_ops: usize,
    ) -> Result<Self, SyncError> {
        Self::open_internal(path, None, max_pending_ops)
    }

    /// Opens or creates a state store isolated to `namespace`.
    ///
    /// If `path` already holds persisted state belonging to a different namespace,
    /// the existing file is left untouched and this store isolates itself to a
    /// namespace-derived sibling file so cursors and pending queues never cross destinations.
    pub fn open_scoped(
        path: Option<PathBuf>,
        namespace: impl Into<String>,
        max_pending_ops: usize,
    ) -> Result<Self, SyncError> {
        let ns = namespace.into();
        if ns.trim().is_empty() {
            return Err(SyncError::InvalidConfig(
                "sync state namespace must not be empty".to_string(),
            ));
        }
        Self::open_internal(path, Some(ns), max_pending_ops)
    }

    fn open_internal(
        path: Option<PathBuf>,
        expected_namespace: Option<String>,
        max_pending_ops: usize,
    ) -> Result<Self, SyncError> {
        if max_pending_ops == 0 {
            return Err(SyncError::InvalidConfig(
                "max_pending_ops must be greater than zero".to_string(),
            ));
        }

        let (resolved_path, mut state) = match (path, expected_namespace) {
            (Some(file_path), Some(ns)) => {
                if file_path.exists() {
                    let loaded = read_state_file(&file_path)?;
                    match loaded.namespace.as_deref() {
                        Some(existing_ns) if existing_ns != ns => {
                            let isolated_path = derive_scoped_state_path(&file_path, &ns);
                            let mut isolated_state = if isolated_path.exists() {
                                let candidate = read_state_file(&isolated_path)?;
                                if candidate
                                    .namespace
                                    .as_deref()
                                    .is_some_and(|candidate_ns| candidate_ns != ns)
                                {
                                    PersistedSyncState::default()
                                } else {
                                    candidate
                                }
                            } else {
                                PersistedSyncState::default()
                            };
                            isolated_state.namespace = Some(ns);
                            (Some(isolated_path), isolated_state)
                        }
                        _ => {
                            let mut adopted = loaded;
                            adopted.namespace = Some(ns);
                            (Some(file_path), adopted)
                        }
                    }
                } else {
                    (
                        Some(file_path),
                        PersistedSyncState {
                            namespace: Some(ns),
                            ..PersistedSyncState::default()
                        },
                    )
                }
            }
            (Some(file_path), None) => {
                let loaded = if file_path.exists() {
                    read_state_file(&file_path)?
                } else {
                    PersistedSyncState::default()
                };
                (Some(file_path), loaded)
            }
            (None, Some(ns)) => (
                None,
                PersistedSyncState {
                    namespace: Some(ns),
                    ..PersistedSyncState::default()
                },
            ),
            (None, None) => (None, PersistedSyncState::default()),
        };

        while state.pending_ops.len() > max_pending_ops {
            state.pending_ops.pop_front();
        }

        Ok(Self {
            path: resolved_path,
            state,
            max_pending_ops,
        })
    }

    /// Returns the bound sync namespace digest, if scoped.
    pub fn namespace(&self) -> Option<&str> {
        self.state.namespace.as_deref()
    }

    /// Returns the resolved on-disk state file path, if persistence is enabled.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Returns the last monotonically persisted relay sequence number.
    pub fn last_seq(&self) -> u64 {
        self.state.last_seq
    }

    /// Advances `last_seq` monotonically if `seq > last_seq`, persisting atomically.
    pub fn advance_seq(&mut self, seq: u64) -> Result<bool, SyncError> {
        if seq <= self.state.last_seq {
            return Ok(false);
        }
        self.state.last_seq = seq;
        self.persist()?;
        Ok(true)
    }

    /// Enqueues a pending operation in FIFO order, deduplicating any earlier op for the same `id`.
    pub fn enqueue(&mut self, op: PendingOp) -> Result<(), SyncError> {
        let target_id = op.item_id().to_string();
        self.state
            .pending_ops
            .retain(|existing| existing.item_id() != target_id);
        while self.state.pending_ops.len() >= self.max_pending_ops {
            self.state.pending_ops.pop_front();
        }
        self.state.pending_ops.push_back(op);
        self.persist()
    }

    /// Enqueues a `Push` operation for `item`.
    pub fn enqueue_push(&mut self, item: ClipItem) -> Result<(), SyncError> {
        self.enqueue(PendingOp::Push(item))
    }

    /// Enqueues a durable media upload + metadata push operation for `item` and `blob_path`.
    pub fn enqueue_push_with_blob(
        &mut self,
        item: ClipItem,
        blob_path: PathBuf,
    ) -> Result<(), SyncError> {
        self.enqueue(PendingOp::PushWithBlob { item, blob_path })
    }

    /// Enqueues a `Delete` operation for `id`.
    pub fn enqueue_delete(&mut self, id: String) -> Result<(), SyncError> {
        self.enqueue(PendingOp::Delete { id })
    }

    /// Marks `id` as acknowledged at relay `seq`, removing it from the queue and advancing `last_seq`.
    pub fn acknowledge(&mut self, id: &str, seq: u64) -> Result<bool, SyncError> {
        let mut removed = false;
        if let Some(pos) = self
            .state
            .pending_ops
            .iter()
            .position(|existing| existing.item_id() == id)
        {
            self.state.pending_ops.remove(pos);
            removed = true;
        }

        let seq_advanced = if seq > self.state.last_seq {
            self.state.last_seq = seq;
            true
        } else {
            false
        };

        if removed || seq_advanced {
            self.persist()?;
        }

        Ok(removed)
    }

    /// Marks `id` as acknowledged, removing the queued op ONLY if it exactly matches `expected`.
    /// Returns `(op_removed, cursor_advanced)`.
    pub(crate) fn acknowledge_if_matches(
        &mut self,
        id: &str,
        expected: &PendingOp,
        seq: u64,
    ) -> Result<(bool, bool), SyncError> {
        let mut removed = false;
        if let Some(pos) = self
            .state
            .pending_ops
            .iter()
            .position(|existing| existing.item_id() == id)
            && &self.state.pending_ops[pos] == expected
        {
            self.state.pending_ops.remove(pos);
            removed = true;
        }

        let seq_advanced = if seq > self.state.last_seq {
            self.state.last_seq = seq;
            true
        } else {
            false
        };

        if removed || seq_advanced {
            self.persist()?;
        }

        Ok((removed, seq_advanced))
    }

    /// Removes any queued operation matching `id` without modifying `last_seq`.
    pub fn remove_by_id(&mut self, id: &str) -> Result<bool, SyncError> {
        let before = self.state.pending_ops.len();
        self.state
            .pending_ops
            .retain(|existing| existing.item_id() != id);
        let removed = self.state.pending_ops.len() != before;
        if removed {
            self.persist()?;
        }
        Ok(removed)
    }

    /// Returns a FIFO snapshot of currently pending outbound operations.
    pub fn pending_ops(&self) -> Vec<PendingOp> {
        self.state.pending_ops.iter().cloned().collect()
    }

    /// Returns the number of queued outbound operations.
    pub fn pending_len(&self) -> usize {
        self.state.pending_ops.len()
    }

    /// Returns `true` when there are no pending outbound operations.
    pub fn is_empty(&self) -> bool {
        self.state.pending_ops.is_empty()
    }

    fn persist(&self) -> Result<(), SyncError> {
        let Some(ref path) = self.path else {
            return Ok(());
        };

        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|err| {
                SyncError::Io(format!("failed to create sync state directory: {err}"))
            })?;
        }

        let payload = serde_json::to_vec(&self.state).map_err(|err| {
            SyncError::Serialization(format!("failed to serialize sync state: {err}"))
        })?;

        let counter = TMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let file_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("sync-state.json");
        let tmp_path = path.with_file_name(format!(".{file_name}.tmp.{pid}.{counter}"));

        let write_result = (|| -> std::io::Result<()> {
            let mut file = File::create(&tmp_path)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let perms = fs::Permissions::from_mode(0o600);
                let _ = file.set_permissions(perms);
            }
            file.write_all(&payload)?;
            file.sync_all()?;
            Ok(())
        })();

        if let Err(err) = write_result {
            let _ = fs::remove_file(&tmp_path);
            return Err(SyncError::Io(format!(
                "failed to write temporary sync state file: {err}"
            )));
        }

        if let Err(err) = fs::rename(&tmp_path, path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(SyncError::Io(format!(
                "failed to atomically replace sync state file: {err}"
            )));
        }

        Ok(())
    }
}

fn read_state_file(file_path: &Path) -> Result<PersistedSyncState, SyncError> {
    let bytes = fs::read(file_path)
        .map_err(|err| SyncError::Io(format!("failed to read sync state: {err}")))?;
    if bytes.is_empty() {
        Ok(PersistedSyncState::default())
    } else {
        serde_json::from_slice::<PersistedSyncState>(&bytes)
            .map_err(|err| SyncError::Serialization(format!("failed to parse sync state JSON: {err}")))
    }
}

#[cfg(test)]
mod tests {
    use palex_protocol::{ClipKind, DevicePlatform};
    use tempfile::tempdir;

    use super::*;

    fn sample_item(id: &str, text: &str) -> ClipItem {
        ClipItem {
            id: id.to_string(),
            seq: 0,
            origin_device_id: "mac-1".to_string(),
            origin_platform: DevicePlatform::Macos,
            created_at_ms: 1_795_755_000_000,
            kind: ClipKind::Text,
            mime: "text/plain".to_string(),
            sha256: "a".repeat(64),
            byte_size: text.len() as u64,
            inline_text: Some(text.to_string()),
            thumb_webp_b64: None,
            blob_sha256: None,
            ttl_expires_at_ms: 1_796_359_800_000,
            deleted: false,
        }
    }

    #[test]
    fn persists_cursor_and_deduplicated_fifo_queue_atomically() {
        let dir = tempdir().expect("tempdir");
        let state_path = dir.path().join("nested").join("sync_state.json");

        {
            let mut store = SyncStateStore::open(Some(state_path.clone())).expect("open");
            assert_eq!(store.last_seq(), 0);
            assert!(store.advance_seq(12).expect("advance"));
            assert!(!store.advance_seq(7).expect("monotonic"));
            assert_eq!(store.last_seq(), 12);

            store.enqueue_push(sample_item("item-1", "first")).expect("push 1");
            store.enqueue_push(sample_item("item-2", "second")).expect("push 2");
            // Delete item-1 supersedes earlier push and moves to tail in causal order.
            store.enqueue_delete("item-1".to_string()).expect("delete 1");
            assert_eq!(store.pending_len(), 2);
        }

        // Reopen from disk to confirm atomic persistence.
        let mut reopened = SyncStateStore::open(Some(state_path)).expect("reopen");
        assert_eq!(reopened.last_seq(), 12);
        let ops = reopened.pending_ops();
        assert_eq!(ops.len(), 2);
        assert_eq!(ops[0].item_id(), "item-2");
        assert!(matches!(ops[0], PendingOp::Push(_)));
        assert_eq!(ops[1], PendingOp::Delete { id: "item-1".to_string() });

        assert!(reopened.acknowledge("item-2", 15).expect("ack"));
        assert_eq!(reopened.last_seq(), 15);
        assert_eq!(reopened.pending_len(), 1);
    }

    #[test]
    fn enforces_queue_capacity_by_evicting_oldest_ops() {
        let mut store = SyncStateStore::open_with_capacity(None, 3).expect("open");
        store.enqueue_push(sample_item("a", "1")).expect("a");
        store.enqueue_push(sample_item("b", "2")).expect("b");
        store.enqueue_push(sample_item("c", "3")).expect("c");
        store.enqueue_push(sample_item("d", "4")).expect("d");

        let ids: Vec<&str> = store
            .pending_ops()
            .iter()
            .map(PendingOp::item_id)
            .collect::<Vec<_>>()
            .into_iter()
            .map(|id| match id {
                "b" => "b",
                "c" => "c",
                "d" => "d",
                other => panic!("unexpected id {other}"),
            })
            .collect();
        assert_eq!(ids, vec!["b", "c", "d"]);
    }

    #[test]
    fn acknowledge_matching_preserves_newer_delete_when_push_ack_arrives_late() {
        let mut store = SyncStateStore::open(None).expect("open");
        let push_op = PendingOp::Push(sample_item("x", "hello"));
        store.enqueue(push_op.clone()).expect("push");
        store.enqueue_delete("x".to_string()).expect("delete");

        let (removed, advanced) = store
            .acknowledge_if_matches("x", &push_op, 20)
            .expect("ack matching");
        assert!(!removed);
        assert!(advanced);
        assert_eq!(store.last_seq(), 20);
        assert_eq!(
            store.pending_ops(),
            vec![PendingOp::Delete { id: "x".to_string() }]
        );
    }

    #[test]
    fn open_scoped_isolates_mismatched_namespace_without_touching_original_file() {
        let dir = tempdir().expect("tempdir");
        let shared_path = dir.path().join("sync-state.json");
        let ns_a = "1".repeat(64);
        let ns_b = "2".repeat(64);

        {
            let mut store_a = SyncStateStore::open_scoped(
                Some(shared_path.clone()),
                ns_a.clone(),
                DEFAULT_MAX_PENDING_OPS,
            )
            .expect("open A");
            store_a.advance_seq(42).expect("advance A");
            store_a
                .enqueue_push(sample_item("only-a", "bound to relay A"))
                .expect("enqueue A");
        }

        // Opening the same base path for namespace B must isolate into a separate state file
        // starting at seq 0 with an empty queue, without touching namespace A's file.
        {
            let mut store_b = SyncStateStore::open_scoped(
                Some(shared_path.clone()),
                ns_b.clone(),
                DEFAULT_MAX_PENDING_OPS,
            )
            .expect("open B");
            assert_eq!(store_b.last_seq(), 0);
            assert!(store_b.is_empty());
            assert_ne!(store_b.path(), Some(shared_path.as_path()));
            store_b.advance_seq(3).expect("advance B");
        }

        // Reopening namespace A still preserves its cursor and pending item intact.
        let reopened_a = SyncStateStore::open_scoped(
            Some(shared_path.clone()),
            ns_a,
            DEFAULT_MAX_PENDING_OPS,
        )
        .expect("reopen A");
        assert_eq!(reopened_a.last_seq(), 42);
        assert_eq!(reopened_a.pending_len(), 1);
        assert_eq!(reopened_a.pending_ops()[0].item_id(), "only-a");

        // Reopening namespace B via the same base path reloads B's isolated cursor.
        let reopened_b =
            SyncStateStore::open_scoped(Some(shared_path), ns_b, DEFAULT_MAX_PENDING_OPS)
                .expect("reopen B");
        assert_eq!(reopened_b.last_seq(), 3);
        assert!(reopened_b.is_empty());
    }

    #[test]
    fn persists_push_with_blob_and_supersedes_with_delete() {
        let dir = tempdir().expect("tempdir");
        let state_path = dir.path().join("media-state.json");
        let blob_path = dir.path().join("blobs").join("deadbeef.png");

        let mut img_item = sample_item("img-1", "");
        img_item.kind = ClipKind::Image;
        img_item.mime = "image/png".to_string();
        img_item.inline_text = None;
        img_item.blob_sha256 = Some(img_item.sha256.clone());

        {
            let mut store = SyncStateStore::open(Some(state_path.clone())).expect("open");
            store
                .enqueue_push_with_blob(img_item.clone(), blob_path.clone())
                .expect("enqueue push_with_blob");
            assert_eq!(store.pending_len(), 1);
        }

        let mut reopened = SyncStateStore::open(Some(state_path.clone())).expect("reopen");
        assert_eq!(
            reopened.pending_ops(),
            vec![PendingOp::PushWithBlob {
                item: img_item,
                blob_path,
            }]
        );

        // Local delete while still offline supersedes pending blob upload cleanly.
        reopened
            .enqueue_delete("img-1".to_string())
            .expect("supersede with delete");
        assert_eq!(
            reopened.pending_ops(),
            vec![PendingOp::Delete {
                id: "img-1".to_string(),
            }]
        );
    }
}
