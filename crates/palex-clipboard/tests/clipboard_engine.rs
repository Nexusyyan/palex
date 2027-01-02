//! Comprehensive integration tests for `palex-clipboard`.

use std::io::Cursor;
use std::path::Path;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use image::{ImageFormat, Rgba, RgbaImage};
use palex_clipboard::{
    ACTIVE_POLL_INTERVAL, AdaptivePollSchedule, BlobStore, CaptureOutcome, ClipListOrder,
    ClipListQuery, ClipboardConfig, ClipboardError, ClipboardService, ClipboardStore,
    ClipboardWatcher, DEEP_IDLE_POLL_INTERVAL, DEFAULT_DENYLIST_APPS, DEFAULT_ECHO_WINDOW_MS,
    DEFAULT_POLL_INTERVAL, IDLE_POLL_INTERVAL, MAX_THUMB_ENCODED_BYTES, MemoryClipboardBackend,
    MergeClipIssueKind, NewClipItem, PrivacyDecision, PrivacyPolicy, RemoteReplaceOutcome,
    StoredClipItem, THUMB_MAX_EDGE_PX, WARM_POLL_INTERVAL, build_preview_text,
    is_concealed_marker, is_text_entry_complete_fast, sha256_hex, truncate_utf8_bytes,
};
use palex_protocol::{
    ClipItem, ClipKind, DevicePlatform, MACOS_CONCEALED_MARKERS, MAX_BLOB_BYTES,
    MAX_INLINE_TEXT_BYTES, MAX_INLINE_THUMB_BYTES, WINDOWS_CONCEALED_FORMATS,
};
use tempfile::TempDir;

fn encode_gradient_image(width: u32, height: u32, format: ImageFormat) -> Vec<u8> {
    let mut img = RgbaImage::new(width, height);
    for (x, y, pixel) in img.enumerate_pixels_mut() {
        let r = ((x * 255) / width.max(1)) as u8;
        let g = ((y * 255) / height.max(1)) as u8;
        let b = (((x + y) * 127) / (width + height).max(1)) as u8;
        *pixel = Rgba([r, g, b, 255]);
    }
    let mut out = Vec::new();
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut Cursor::new(&mut out), format)
        .expect("encode synthetic image");
    out
}

fn encode_noisy_png(width: u32, height: u32) -> Vec<u8> {
    let mut img = RgbaImage::new(width, height);
    let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
    for pixel in img.pixels_mut() {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
        let r = (state >> 56) as u8;
        let g = (state >> 48) as u8;
        let b = (state >> 40) as u8;
        *pixel = Rgba([r, g, b, 255]);
    }
    let mut out = Vec::new();
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut Cursor::new(&mut out), ImageFormat::Png)
        .expect("encode noisy png");
    out
}

fn sample_text_new_item(text: &str, now_ms: i64, pinned: bool) -> NewClipItem {
    NewClipItem {
        id: None,
        kind: ClipKind::Text,
        mime: "text/plain".to_string(),
        sha256: sha256_hex(text.as_bytes()),
        byte_size: text.len() as u64,
        preview_text: build_preview_text(text, 200),
        inline_text: Some(text.to_string()),
        thumb_b64: None,
        blob_path: None,
        image_width: None,
        image_height: None,
        origin_device_id: "mac-test".to_string(),
        origin_platform: DevicePlatform::Macos,
        source_app: Some("Notes".to_string()),
        now_ms,
        pinned,
    }
}

#[test]
fn privacy_policy_blocks_os_concealed_markers_and_default_password_managers() {
    for marker in MACOS_CONCEALED_MARKERS {
        assert!(is_concealed_marker(marker), "expected macOS marker {marker}");
    }
    for marker in WINDOWS_CONCEALED_FORMATS {
        assert!(
            is_concealed_marker(marker),
            "expected Windows format {marker}"
        );
    }
    assert!(is_concealed_marker("ORG.NSPASTEBOARD.CONCEALEDTYPE"));
    assert!(!is_concealed_marker("public.utf8-plain-text"));
    assert!(!is_concealed_marker(""));

    let mut policy = PrivacyPolicy::new();
    assert!(policy.has_concealed_marker(["public.utf8-plain-text", "org.nspasteboard.TransientType"]));
    assert!(!policy.has_concealed_marker(["public.utf8-plain-text", "public.png"]));

    // Every default denylist entry must match exact and case-insensitive substring forms.
    for entry in DEFAULT_DENYLIST_APPS {
        assert!(policy.is_app_denied(entry), "default denied: {entry}");
        assert!(
            policy.is_app_denied(&entry.to_ascii_lowercase()),
            "lowercase denied: {entry}"
        );
    }
    assert!(policy.is_app_denied("1Password 8"));
    assert!(policy.is_app_denied("com.1password.1password"));
    assert!(policy.is_app_denied("Bitwarden Desktop"));
    assert!(policy.is_app_denied("org.keepassxc.keepassxc"));
    assert!(policy.is_app_denied("com.apple.keychainaccess"));
    assert!(!policy.is_app_denied("Safari"));
    assert!(!policy.is_app_denied("com.apple.Safari"));
    assert!(!policy.is_app_denied(""));

    // User-configurable additional denylist keeps defaults active.
    policy.set_denylist(["VaultApp", "com.corp.secretclient"]);
    assert!(policy.is_app_denied("VaultApp Helper"));
    assert!(policy.is_app_denied("com.corp.secretclient.agent"));
    assert!(policy.is_app_denied("1Password"));

    // Replace denylist allows full settings override; restore_defaults resets.
    policy.replace_denylist(["OnlyThisApp"]);
    assert!(policy.is_app_denied("OnlyThisApp"));
    assert!(!policy.is_app_denied("1Password"));
    policy.restore_defaults();
    assert!(policy.is_app_denied("1Password"));
    assert!(!policy.is_app_denied("OnlyThisApp"));

    let decision = policy.inspect(
        &["public.utf8-plain-text".to_string()],
        Some("1Password 8"),
        Some("com.1password.1password"),
    );
    assert!(matches!(decision, PrivacyDecision::BlockedDeniedApp(_)));
}

#[test]
fn blob_store_persists_dedups_generates_bounded_thumbnails_and_transcodes_tiff() {
    assert_eq!(
        sha256_hex(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );

    let dir = TempDir::new().expect("tempdir");
    let store = BlobStore::open(dir.path()).expect("open blob store");

    // 1. Large 1000x500 PNG image -> thumbnail longest edge <= 256px and <= 16 KB.
    let png = encode_gradient_image(1000, 500, ImageFormat::Png);
    let asset = store
        .store_image_bytes(&png, Some("image/png"))
        .expect("store png");
    assert_eq!(asset.width, 1000);
    assert_eq!(asset.height, 500);
    assert_eq!(asset.mime, "image/png");
    assert!(asset.blob_path.starts_with(store.blobs_dir()));
    assert!(asset.blob_path.is_file());
    assert!(asset.thumb_path.starts_with(store.thumbs_dir()));
    assert!(asset.thumb_path.is_file());
    assert!(asset.thumb_bytes_len <= MAX_THUMB_ENCODED_BYTES);
    assert!(asset.thumb_data_url.starts_with("data:image/"));

    let cached_thumb = store
        .read_thumbnail(&asset.sha256)
        .expect("read thumb")
        .expect("thumb present");
    let decoded_thumb = image::load_from_memory(&cached_thumb.bytes).expect("decode thumb");
    assert!(decoded_thumb.width() <= THUMB_MAX_EDGE_PX);
    assert!(decoded_thumb.height() <= THUMB_MAX_EDGE_PX);
    assert_eq!(decoded_thumb.width(), 256);
    assert_eq!(decoded_thumb.height(), 128);

    // 2. Identical image deduplicates cleanly to the same content-addressed path.
    let asset_dup = store
        .store_image_bytes(&png, Some("image/png"))
        .expect("store dup png");
    assert_eq!(asset_dup.sha256, asset.sha256);
    assert_eq!(asset_dup.blob_path, asset.blob_path);

    // 3. High-entropy noisy image must STILL stay <= 16 KB inline thumbnail cap and validate for sync.
    let noisy = encode_noisy_png(640, 480);
    let noisy_asset = store
        .store_image_bytes(&noisy, Some("image/png"))
        .expect("store noisy png");
    assert!(
        noisy_asset.thumb_bytes_len <= MAX_INLINE_THUMB_BYTES,
        "noisy thumbnail {} exceeded {}",
        noisy_asset.thumb_bytes_len,
        MAX_INLINE_THUMB_BYTES
    );
    let noisy_stored = StoredClipItem {
        id: "noisy-1".to_string(),
        kind: ClipKind::Image,
        mime: noisy_asset.mime.clone(),
        sha256: noisy_asset.sha256.clone(),
        byte_size: noisy_asset.byte_size,
        preview_text: "Image 640x480".to_string(),
        inline_text: None,
        thumb_b64: Some(noisy_asset.thumb_data_url.clone()),
        blob_path: Some(noisy_asset.blob_path.to_string_lossy().into_owned()),
        image_width: Some(noisy_asset.width),
        image_height: Some(noisy_asset.height),
        origin_device_id: "mac-test".to_string(),
        origin_platform: DevicePlatform::Macos,
        source_app: None,
        created_at_ms: 1_000,
        last_used_at_ms: 1_000,
        pinned: false,
    };
    let proto_noisy = noisy_stored
        .to_protocol_item(1, 999_999)
        .expect("noisy thumbnail should validate for protocol sync");
    let roundtrip_noisy = StoredClipItem::from_protocol_item(
        &proto_noisy,
        noisy_stored.blob_path.clone(),
        Some((noisy_asset.width, noisy_asset.height)),
        None,
    );
    assert_eq!(roundtrip_noisy.thumb_b64, noisy_stored.thumb_b64);
    assert!(
        roundtrip_noisy
            .thumb_b64
            .as_deref()
            .is_some_and(|url| url.starts_with("data:image/jpeg;base64,/9j/")),
        "JPEG fallback thumbnail MIME must survive protocol round-trip, got {:?}",
        roundtrip_noisy.thumb_b64
    );

    // Also verify PNG and WebP magic-byte MIME detection on protocol round-trip.
    let mut proto_png = proto_noisy.clone();
    proto_png.thumb_webp_b64 = Some("iVBORw0KGgoAAAANSUhEUg==".to_string());
    let roundtrip_png = StoredClipItem::from_protocol_item(&proto_png, None, None, None);
    assert_eq!(
        roundtrip_png.thumb_b64.as_deref(),
        Some("data:image/png;base64,iVBORw0KGgoAAAANSUhEUg==")
    );

    let mut proto_webp = proto_noisy;
    proto_webp.thumb_webp_b64 = Some("UklGRh4AAABXRUJQ".to_string());
    let roundtrip_webp = StoredClipItem::from_protocol_item(&proto_webp, None, None, None);
    assert_eq!(
        roundtrip_webp.thumb_b64.as_deref(),
        Some("data:image/webp;base64,UklGRh4AAABXRUJQ")
    );

    // 4. TIFF input (macOS pasteboard fallback) transcodes cleanly to canonical PNG blob.
    let tiff = encode_gradient_image(320, 200, ImageFormat::Tiff);
    let tiff_asset = store
        .store_image_bytes(&tiff, Some("image/tiff"))
        .expect("store tiff");
    assert_eq!(tiff_asset.mime, "image/png");
    assert_eq!(
        tiff_asset.blob_path.extension().and_then(|s| s.to_str()),
        Some("png")
    );
    assert_eq!(tiff_asset.width, 320);
    assert_eq!(tiff_asset.height, 200);
}

#[test]
fn blob_store_enforces_max_blob_size_cap() {
    let dir = TempDir::new().expect("tempdir");
    // Verify default protocol cap constant is 20 MB.
    assert_eq!(MAX_BLOB_BYTES, 20 * 1024 * 1024);

    // Use a tight custom limit to verify BlobTooLarge enforcement quickly without 20 MB test allocs.
    let limited = BlobStore::with_limits(dir.path(), 256).expect("open limited store");
    let png = encode_gradient_image(128, 128, ImageFormat::Png);
    assert!(png.len() > 256);
    let err = limited
        .store_image_bytes(&png, Some("image/png"))
        .expect_err("oversized blob must fail");
    assert!(matches!(err, ClipboardError::BlobTooLarge { .. }));
}

#[test]
fn disk_thumbnails_persist_and_remote_thumbnails_materialize_to_disk() {
    let dir = TempDir::new().expect("tempdir");
    let store = BlobStore::open(dir.path()).expect("open store");
    let a1 = store
        .store_image_bytes(
            &encode_gradient_image(120, 90, ImageFormat::Png),
            Some("image/png"),
        )
        .expect("img 1");
    let a2 = store
        .store_image_bytes(
            &encode_gradient_image(140, 90, ImageFormat::Png),
            Some("image/png"),
        )
        .expect("img 2");

    for sha in [&a1.sha256, &a2.sha256] {
        assert!(store.resolve_thumbnail_path(sha).is_some());
        assert!(
            store.read_thumbnail(sha).expect("disk read").is_some(),
            "thumbnail {sha} must load directly from disk"
        );
    }

    // Remote thumbnail base64 materializes atomically to disk under thumbs/<sha256>.webp.
    let remote_sha = "f".repeat(64);
    let webp_b64 = "UklGRh4AAABXRUJQVlA4TBEAAAAvAAAAAAfQ//73v/+BiOh/AAA=";
    let materialized = store
        .store_remote_thumbnail(&remote_sha, webp_b64)
        .expect("store remote thumb")
        .expect("path created");
    assert!(materialized.is_file());
    assert_eq!(
        materialized.extension().and_then(|e| e.to_str()),
        Some("webp")
    );
    assert_eq!(store.resolve_thumbnail_path(&remote_sha), Some(materialized));
}

#[test]
fn adaptive_poll_schedule_accelerates_when_active_and_backs_off_when_idle() {
    let t0 = Instant::now();
    let mut schedule = AdaptivePollSchedule::new(DEFAULT_POLL_INTERVAL, t0);

    // Active user input (< 3s idle) -> fast 150ms polling (<100ms average capture latency).
    assert_eq!(schedule.next_interval(t0, Some(0.2)), ACTIVE_POLL_INTERVAL);
    // Warm window (3s..15s idle) -> 500ms.
    assert_eq!(
        schedule.next_interval(t0 + Duration::from_secs(5), Some(5.0)),
        WARM_POLL_INTERVAL
    );
    // Idle window (15s..60s idle) -> 1500ms (< 0.7 wakeups/s).
    assert_eq!(
        schedule.next_interval(t0 + Duration::from_secs(20), Some(20.0)),
        IDLE_POLL_INTERVAL
    );
    // Deep idle (>= 60s) -> 3000ms (0.33 wakeups/s).
    assert_eq!(
        schedule.next_interval(t0 + Duration::from_secs(90), Some(90.0)),
        DEEP_IDLE_POLL_INTERVAL
    );
    // Fresh clipboard activity snaps immediately back to fast 150ms polling.
    let t1 = t0 + Duration::from_secs(91);
    schedule.note_activity(t1);
    assert_eq!(schedule.next_interval(t1, Some(91.0)), ACTIVE_POLL_INTERVAL);

    // Fast test intervals (< 100ms) remain fixed.
    let fast = AdaptivePollSchedule::new(Duration::from_millis(15), t0);
    assert_eq!(
        fast.next_interval(t0 + Duration::from_secs(120), Some(120.0)),
        Duration::from_millis(15)
    );
}

#[test]
fn fts5_migration_backfills_legacy_db_and_syncs_insert_update_delete() {
    let dir = TempDir::new().expect("tempdir");
    let db_path = dir.path().join("legacy_v0.db");

    // Simulate a pre-FTS5 legacy database (user_version == 0, no clipboard_fts table).
    {
        let conn = rusqlite::Connection::open(&db_path).expect("open raw sqlite");
        conn.execute_batch(
            "CREATE TABLE clipboard_items (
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
            INSERT INTO clipboard_items VALUES (
                'legacy-1', 'text', 'text/plain', '1111111111111111111111111111111111111111111111111111111111111111',
                42, 'Legacy kubernetes deploy secret', 'Legacy kubernetes deploy secret payload',
                NULL, NULL, NULL, NULL, 'mac-old', 'macos', 'Terminal', 1000, 1000, 0
            );",
        )
        .expect("seed legacy v0 db");
    }

    // Opening via ClipboardStore triggers idempotent FTS5 creation + one-time backfill.
    let store = ClipboardStore::open(&db_path).expect("migrate legacy db");
    let found = store
        .search_candidates("kubernetes", false, 50)
        .expect("search migrated row");
    assert_eq!(found.candidates.len(), 1);
    assert_eq!(found.candidates[0].id, "legacy-1");
    assert!(!found.is_fuzzy_fallback);

    // Insert trigger indexes new items immediately.
    let inserted = store
        .insert_or_bump(NewClipItem {
            id: Some("fresh-2".to_string()),
            kind: ClipKind::Text,
            mime: "text/plain".to_string(),
            sha256: sha256_hex(b"fresh postgres replica"),
            byte_size: 22,
            preview_text: "fresh postgres replica".to_string(),
            inline_text: Some("fresh postgres replica".to_string()),
            thumb_b64: None,
            blob_path: None,
            image_width: None,
            image_height: None,
            origin_device_id: "mac-new".to_string(),
            origin_platform: DevicePlatform::Macos,
            source_app: Some("Ghostty".to_string()),
            now_ms: 2000,
            pinned: false,
        })
        .expect("insert fresh");
    let found_fresh = store
        .search_candidates("postgres", false, 50)
        .expect("search inserted");
    assert_eq!(found_fresh.candidates.len(), 1);
    assert_eq!(found_fresh.candidates[0].id, inserted.id);

    // Delete trigger removes deleted rows from FTS5 cleanly.
    assert!(store.delete("legacy-1").expect("delete legacy").is_some());
    let after_del = store
        .search_candidates("kubernetes", false, 50)
        .expect("search after delete");
    assert!(
        after_del.is_fuzzy_fallback || after_del.candidates.is_empty(),
        "deleted item must no longer appear in FTS5 index"
    );

    // Re-opening is idempotent and preserves FTS5 hits.
    drop(store);
    let reopened = ClipboardStore::open(&db_path).expect("reopen migrated db");
    let still_found = reopened
        .search_candidates("postgres", false, 50)
        .expect("search after reopen");
    assert_eq!(still_found.candidates.len(), 1);
    assert_eq!(still_found.candidates[0].id, "fresh-2");
}

#[test]
fn blob_store_garbage_collects_unreferenced_blobs_and_thumbs() {
    let dir = TempDir::new().expect("tempdir");
    let store = BlobStore::open(dir.path()).expect("open blob store");

    let img_a = encode_gradient_image(120, 90, ImageFormat::Png);
    let img_b = encode_gradient_image(160, 110, ImageFormat::Png);
    let asset_a = store.store_image_bytes(&img_a, Some("image/png")).expect("a");
    let asset_b = store.store_image_bytes(&img_b, Some("image/png")).expect("b");

    let mut keep_paths = std::collections::HashSet::new();
    keep_paths.insert(asset_a.blob_path.clone());
    let mut keep_hashes = std::collections::HashSet::new();
    keep_hashes.insert(asset_a.sha256.clone());

    let report = store
        .garbage_collect(&keep_paths, &keep_hashes)
        .expect("gc");
    assert_eq!(report.removed_blobs, 1);
    assert_eq!(report.removed_thumbs, 1);
    assert!(report.reclaimed_bytes > 0);
    assert!(asset_a.blob_path.exists());
    assert!(asset_a.thumb_path.exists());
    assert!(!asset_b.blob_path.exists());
    assert!(!asset_b.thumb_path.exists());
}

#[test]
fn sqlite_store_wal_dedup_pin_filter_delete_prune_and_protocol_conversion() {
    let dir = TempDir::new().expect("tempdir");
    let db_path = dir.path().join("clipboard.db");
    let mut store = ClipboardStore::open(&db_path).expect("open sqlite store");
    assert_eq!(
        store.journal_mode().expect("journal mode").to_ascii_lowercase(),
        "wal"
    );

    // Insert three text items.
    let item1 = store
        .insert_or_bump(sample_text_new_item("first snippet 100%", 1_000, false))
        .expect("insert 1");
    let item2 = store
        .insert_or_bump(sample_text_new_item("second rust snippet", 2_000, false))
        .expect("insert 2");
    let item3 = store
        .insert_or_bump(sample_text_new_item("third item", 3_000, false))
        .expect("insert 3");
    assert_eq!(store.count().expect("count"), 3);

    // Deduplicate item1 with newer timestamp -> bumps to top, keeps ID, does not duplicate.
    let (bumped, was_dup) = store
        .insert_or_bump_with_status(sample_text_new_item("first snippet 100%", 4_000, false))
        .expect("bump 1");
    assert!(was_dup);
    assert_eq!(bumped.id, item1.id);
    assert_eq!(bumped.created_at_ms, 1_000);
    assert_eq!(bumped.last_used_at_ms, 4_000);
    assert_eq!(store.count().expect("count"), 3);

    let ordered = store.list(&ClipListQuery::default()).expect("list all");
    assert_eq!(ordered[0].id, item1.id);
    assert_eq!(ordered[1].id, item3.id);
    assert_eq!(ordered[2].id, item2.id);

    // Toggle pin on item2 -> moves ahead of unpinned in PinnedFirst, stays chronological in Chronological.
    let pinned2 = store
        .toggle_pin(&item2.id)
        .expect("toggle pin")
        .expect("exists");
    assert!(pinned2.pinned);

    let pinned_first = store
        .list(&ClipListQuery {
            order: ClipListOrder::PinnedFirst,
            ..Default::default()
        })
        .expect("pinned first");
    assert_eq!(pinned_first[0].id, item2.id);

    let chrono = store
        .list(&ClipListQuery {
            order: ClipListOrder::Chronological,
            ..Default::default()
        })
        .expect("chronological");
    assert_eq!(chrono[0].id, item1.id);

    // Pinned-only filter + literal `%` substring search.
    let only_pinned = store
        .list(&ClipListQuery {
            pinned_only: true,
            ..Default::default()
        })
        .expect("pinned only");
    assert_eq!(only_pinned.len(), 1);
    assert_eq!(only_pinned[0].id, item2.id);

    let literal_pct = store
        .list(&ClipListQuery {
            query: Some("100%".to_string()),
            ..Default::default()
        })
        .expect("like escaped");
    assert_eq!(literal_pct.len(), 1);
    assert_eq!(literal_pct[0].id, item1.id);

    // Pagination.
    let page = store
        .list(&ClipListQuery {
            limit: 1,
            offset: 1,
            ..Default::default()
        })
        .expect("page");
    assert_eq!(page.len(), 1);
    assert_eq!(page[0].id, item1.id);

    // Add old unpinned image item and old pinned image item to verify retention never deletes pinned.
    let old_ts = 10_000;
    let now_ts = old_ts + 40 * 86_400_000;
    let old_unpinned = store
        .insert_or_bump(NewClipItem {
            id: None,
            kind: ClipKind::Image,
            mime: "image/png".to_string(),
            sha256: sha256_hex(b"old-img-unpinned"),
            byte_size: 4096,
            preview_text: "Image 100x100 (image/png)".to_string(),
            inline_text: None,
            thumb_b64: Some("data:image/webp;base64,AAAA".to_string()),
            blob_path: Some("/tmp/fake-old-unpinned.png".to_string()),
            image_width: Some(100),
            image_height: Some(100),
            origin_device_id: "mac-test".to_string(),
            origin_platform: DevicePlatform::Macos,
            source_app: Some("Preview".to_string()),
            now_ms: old_ts,
            pinned: false,
        })
        .expect("insert old unpinned");

    let old_pinned = store
        .insert_or_bump(NewClipItem {
            id: None,
            kind: ClipKind::Image,
            mime: "image/png".to_string(),
            sha256: sha256_hex(b"old-img-pinned"),
            byte_size: 8192,
            preview_text: "Image 200x200 (image/png)".to_string(),
            inline_text: None,
            thumb_b64: Some("data:image/webp;base64,BBBB".to_string()),
            blob_path: Some("/tmp/fake-old-pinned.png".to_string()),
            image_width: Some(200),
            image_height: Some(200),
            origin_device_id: "mac-test".to_string(),
            origin_platform: DevicePlatform::Macos,
            source_app: Some("Preview".to_string()),
            now_ms: old_ts,
            pinned: true,
        })
        .expect("insert old pinned");

    // Add two fresh unpinned items so max_unpinned=1 also triggers count-based pruning.
    let fresh_a = store
        .insert_or_bump(sample_text_new_item("fresh a", now_ts - 1000, false))
        .expect("fresh a");
    let fresh_b = store
        .insert_or_bump(sample_text_new_item("fresh b", now_ts, false))
        .expect("fresh b");

    let pruned = store.prune_retention(1, 30, now_ts).expect("prune");
    assert!(pruned.removed_count >= 4);
    assert!(
        pruned
            .orphaned_blob_paths
            .contains(&"/tmp/fake-old-unpinned.png".to_string())
    );
    assert!(
        !pruned
            .orphaned_blob_paths
            .contains(&"/tmp/fake-old-pinned.png".to_string())
    );
    assert!(store.get_by_id(&old_unpinned.id).expect("get").is_none());
    assert!(store.get_by_id(&old_pinned.id).expect("get").is_some());
    assert!(store.get_by_id(&item2.id).expect("get").is_some());
    assert!(store.get_by_id(&fresh_a.id).expect("get").is_none());
    assert!(store.get_by_id(&fresh_b.id).expect("get").is_some());

    // Clear unpinned preserves pinned items only.
    let cleared = store.clear_unpinned().expect("clear unpinned");
    assert_eq!(cleared.removed_count, 1);
    assert_eq!(store.count().expect("count"), 2);
    assert_eq!(store.count_pinned().expect("pinned count"), 2);

    // Delete pinned item explicitly and verify orphaned blob path returned.
    let deleted = store
        .delete(&old_pinned.id)
        .expect("delete")
        .expect("existed");
    assert_eq!(
        deleted.orphaned_blob_path.as_deref(),
        Some("/tmp/fake-old-pinned.png")
    );

    // StoredClipItem <-> palex_protocol::ClipItem round-trip validation.
    let proto_text = item2
        .to_protocol_item(7, now_ts + 86_400_000)
        .expect("valid text protocol item");
    assert_eq!(proto_text.validate(), Ok(()));
    let roundtrip_text =
        StoredClipItem::from_protocol_item(&proto_text, None, None, Some("Notes".to_string()));
    assert_eq!(roundtrip_text.sha256, item2.sha256);
    assert_eq!(roundtrip_text.inline_text, item2.inline_text);

    let proto_img = old_pinned
        .to_protocol_item(8, now_ts + 86_400_000)
        .expect("valid image protocol item");
    assert_eq!(proto_img.validate(), Ok(()));
    assert_eq!(proto_img.thumb_webp_b64.as_deref(), Some("BBBB"));
    assert_eq!(proto_img.blob_sha256.as_deref(), Some(old_pinned.sha256.as_str()));
    let roundtrip_img = StoredClipItem::from_protocol_item(
        &proto_img,
        Some("/tmp/restored.png".to_string()),
        Some((200, 200)),
        None,
    );
    assert_eq!(
        roundtrip_img.thumb_b64.as_deref(),
        Some("data:image/webp;base64,BBBB")
    );
}

#[test]
fn inline_text_truncation_respects_utf8_boundaries() {
    let repeated = "a".repeat(MAX_INLINE_TEXT_BYTES + 128);
    let truncated = truncate_utf8_bytes(&repeated, MAX_INLINE_TEXT_BYTES);
    assert_eq!(truncated.len(), MAX_INLINE_TEXT_BYTES);

    // Multi-byte UTF-8 sequence constructed via Unicode escapes (pure 7-bit ASCII source).
    let multibyte = "\u{4e2d}\u{6587}".repeat(20_000);
    let cut = truncate_utf8_bytes(&multibyte, MAX_INLINE_TEXT_BYTES);
    assert!(cut.len() <= MAX_INLINE_TEXT_BYTES);
    assert!(cut.is_char_boundary(cut.len()));
}

#[test]
fn service_echo_guard_privacy_and_disk_gc_with_mock_backend() {
    let dir = TempDir::new().expect("tempdir");
    let backend = Arc::new(MemoryClipboardBackend::new());
    let config = ClipboardConfig::new(dir.path(), "mac-local");
    let service = ClipboardService::new(config, backend.clone()).expect("create service");

    // 1. Initial empty clipboard poll -> Empty, then Unchanged with zero extra reads.
    assert_eq!(service.poll_once_at(1_000).expect("poll 1"), CaptureOutcome::Empty);
    let reads_after_first = backend.read_count();
    assert_eq!(
        service.poll_once_at(1_750).expect("poll 2"),
        CaptureOutcome::Unchanged
    );
    assert_eq!(backend.read_count(), reads_after_first);

    // 2. Concealed marker is blocked and never persisted.
    backend.push_text(
        "super-secret-token",
        vec![
            "public.utf8-plain-text".to_string(),
            "org.nspasteboard.ConcealedType".to_string(),
        ],
        Some("Notes".to_string()),
        Some("com.apple.Notes".to_string()),
    );
    assert!(matches!(
        service.poll_once_at(2_000).expect("poll concealed"),
        CaptureOutcome::IgnoredPrivacy { .. }
    ));
    assert_eq!(service.count_items().expect("count"), 0);

    // 3. Password-manager source app is blocked and never persisted.
    backend.push_text(
        "vault-password-123",
        vec!["public.utf8-plain-text".to_string()],
        Some("1Password 8".to_string()),
        Some("com.1password.1password".to_string()),
    );
    assert!(matches!(
        service.poll_once_at(3_000).expect("poll denied app"),
        CaptureOutcome::IgnoredPrivacy { .. }
    ));
    assert_eq!(service.count_items().expect("count"), 0);

    // 4. Normal text capture persists cleanly.
    backend.push_text(
        "cargo test --workspace",
        vec!["public.utf8-plain-text".to_string()],
        Some("Terminal".to_string()),
        Some("com.apple.Terminal".to_string()),
    );
    let captured_text = match service.poll_once_at(4_000).expect("poll text") {
        CaptureOutcome::Captured(item) => *item,
        other => panic!("expected Captured, got {other:?}"),
    };
    assert_eq!(captured_text.kind, ClipKind::Text);
    assert_eq!(captured_text.source_app.as_deref(), Some("Terminal"));

    // 5. Copying stored item back to OS clipboard arms EchoGuard (2000ms) and suppresses echo.
    service
        .copy_item_to_clipboard_at(&captured_text.id, 5_000)
        .expect("copy text");
    assert_eq!(backend.written_texts(), vec!["cargo test --workspace"]);
    assert!(matches!(
        service.poll_once_at(5_500).expect("poll echo"),
        CaptureOutcome::SuppressedEcho { .. }
    ));

    // After the 2000ms EchoGuard window expires, re-copying externally captures & bumps again.
    backend.push_text(
        "cargo test --workspace",
        vec!["public.utf8-plain-text".to_string()],
        Some("Terminal".to_string()),
        Some("com.apple.Terminal".to_string()),
    );
    let recapped = match service
        .poll_once_at(5_000 + DEFAULT_ECHO_WINDOW_MS + 500)
        .expect("poll after echo window")
    {
        CaptureOutcome::Captured(item) => *item,
        other => panic!("expected Captured after echo window, got {other:?}"),
    };
    assert_eq!(recapped.id, captured_text.id);

    // 6. Capture image, verify disk blob + thumb + EchoGuard on image copy, then delete & verify GC.
    let png = encode_gradient_image(400, 300, ImageFormat::Png);
    backend.push_image(
        png.clone(),
        "image/png",
        vec!["public.png".to_string()],
        Some("Preview".to_string()),
        Some("com.apple.Preview".to_string()),
    );
    let captured_img = match service.poll_once_at(10_000).expect("poll image") {
        CaptureOutcome::Captured(item) => *item,
        other => panic!("expected Captured image, got {other:?}"),
    };
    assert_eq!(captured_img.kind, ClipKind::Image);
    assert_eq!(captured_img.image_width, Some(400));
    assert_eq!(captured_img.image_height, Some(300));
    let blob_path = captured_img.blob_path.clone().expect("blob_path");
    assert!(Path::new(&blob_path).is_file());

    service
        .copy_item_to_clipboard_at(&captured_img.id, 11_000)
        .expect("copy image");
    assert_eq!(backend.written_images().len(), 1);
    assert!(matches!(
        service.poll_once_at(11_500).expect("poll image echo"),
        CaptureOutcome::SuppressedEcho { .. }
    ));

    // Regression: when echo arrives as alternate encoding (TIFF -> same normalized PNG sha256),
    // echo suppression must NOT delete the live SQLite item's existing blob or thumbnail.
    let tiff_same_pixels = encode_gradient_image(400, 300, ImageFormat::Tiff);
    assert_ne!(sha256_hex(&tiff_same_pixels), captured_img.sha256);
    backend.push_image(
        tiff_same_pixels,
        "image/tiff",
        vec!["public.tiff".to_string()],
        Some("Preview".to_string()),
        Some("com.apple.Preview".to_string()),
    );
    assert!(matches!(
        service.poll_once_at(11_750).expect("poll tiff echo"),
        CaptureOutcome::SuppressedEcho { ref sha256 } if sha256 == &captured_img.sha256
    ));
    assert!(
        Path::new(&blob_path).is_file(),
        "live image blob must survive TIFF echo suppression"
    );
    assert!(
        service
            .blob_store()
            .read_thumbnail(&captured_img.sha256)
            .expect("read live thumb")
            .is_some(),
        "live image thumbnail must survive TIFF echo suppression"
    );
    service
        .copy_item_to_clipboard_at(&captured_img.id, 12_000)
        .expect("subsequent copy after TIFF echo suppression must succeed");

    // Deleting the image item cleans up its blob and thumbnail on disk automatically.
    assert!(service.delete_item(&captured_img.id).expect("delete image"));
    assert!(!Path::new(&blob_path).exists());
    assert!(
        service
            .blob_store()
            .read_thumbnail(&captured_img.sha256)
            .expect("read deleted thumb")
            .is_none()
    );
}

#[test]
fn watcher_captures_background_events_and_shuts_down_cooperatively() {
    // Verify default poll interval stays under the < 1.5 idle wakeups/s power budget.
    assert_eq!(DEFAULT_POLL_INTERVAL, Duration::from_millis(750));
    let wakeups_per_sec = 1.0 / DEFAULT_POLL_INTERVAL.as_secs_f64();
    assert!(wakeups_per_sec < 1.5);

    let dir = TempDir::new().expect("tempdir");
    let backend = Arc::new(MemoryClipboardBackend::new());
    let config = ClipboardConfig::new(dir.path(), "mac-watcher-test");
    let service = Arc::new(ClipboardService::new(config, backend.clone()).expect("service"));

    let (tx, rx) = mpsc::channel::<StoredClipItem>();
    let watcher = ClipboardWatcher::start(
        Arc::clone(&service),
        Duration::from_millis(15),
        move |item| {
            let _ = tx.send(item);
        },
    )
    .expect("start watcher");

    // Push concealed item first: must NEVER fire callback.
    backend.push_text(
        "hidden-secret",
        vec![
            "public.utf8-plain-text".to_string(),
            "org.nspasteboard.TransientType".to_string(),
        ],
        Some("Notes".to_string()),
        Some("com.apple.Notes".to_string()),
    );
    assert!(rx.recv_timeout(Duration::from_millis(60)).is_err());

    // Push regular text item: callback fires promptly.
    backend.push_text(
        "hello background watcher",
        vec!["public.utf8-plain-text".to_string()],
        Some("Zed".to_string()),
        Some("dev.zed.Zed".to_string()),
    );
    let first = rx
        .recv_timeout(Duration::from_secs(2))
        .expect("watcher should emit captured text");
    assert_eq!(first.inline_text.as_deref(), Some("hello background watcher"));
    assert_eq!(first.source_app.as_deref(), Some("Zed"));

    // Push image item: callback fires promptly.
    let png = encode_gradient_image(128, 64, ImageFormat::Png);
    backend.push_image(
        png,
        "image/png",
        vec!["public.png".to_string()],
        Some("Screenshot".to_string()),
        Some("com.apple.screencaptureui".to_string()),
    );
    let second = rx
        .recv_timeout(Duration::from_secs(2))
        .expect("watcher should emit captured image");
    assert_eq!(second.kind, ClipKind::Image);
    assert_eq!(second.image_width, Some(128));
    assert_eq!(second.image_height, Some(64));

    // Cooperative stop wakes the condvar immediately without waiting for poll timeout.
    let start_stop = Instant::now();
    watcher.stop();
    assert!(start_stop.elapsed() < Duration::from_millis(500));
}

#[cfg(target_os = "macos")]
#[test]
fn macos_native_backend_reads_change_token_safely_in_autoreleasepool() {
    use palex_clipboard::ClipboardBackend;

    let backend = palex_clipboard::MacOsClipboardBackend::new();
    let token_a = backend.change_token().expect("read NSPasteboard changeCount");
    let token_b = backend.change_token().expect("read NSPasteboard changeCount");
    assert!(token_b >= token_a);
}

#[cfg(target_os = "windows")]
#[test]
fn windows_native_backend_reads_sequence_number_safely() {
    use palex_clipboard::ClipboardBackend;

    let backend = palex_clipboard::WindowsClipboardBackend::new();
    let token_a = backend
        .change_token()
        .expect("read GetClipboardSequenceNumber");
    let token_b = backend
        .change_token()
        .expect("read GetClipboardSequenceNumber");
    assert!(token_b >= token_a);
}

#[test]
fn service_blocks_windows_privacy_markers_and_exe_denylist() {
    let dir = TempDir::new().expect("tempdir");
    let backend = Arc::new(MemoryClipboardBackend::new());
    let config = ClipboardConfig::new(dir.path(), "win-local");
    let service = ClipboardService::new(config, backend.clone()).expect("create service");

    for marker in WINDOWS_CONCEALED_FORMATS {
        backend.push_text(
            "secret-from-windows",
            vec!["CF_UNICODETEXT".to_string(), (*marker).to_string()],
            Some("Notepad".to_string()),
            Some("notepad.exe".to_string()),
        );
        assert!(
            matches!(
                service.poll_once_at(1_000).expect("poll concealed win marker"),
                CaptureOutcome::IgnoredPrivacy { .. }
            ),
            "expected Windows privacy marker {marker} to be ignored"
        );
    }

    let (exe_name, app_stem) =
        palex_clipboard::extract_exe_names(r"C:\Program Files\1Password\1Password.exe");
    backend.push_text(
        "win-vault-secret",
        vec!["CF_UNICODETEXT".to_string()],
        app_stem,
        exe_name,
    );
    assert!(matches!(
        service.poll_once_at(2_000).expect("poll denied win exe"),
        CaptureOutcome::IgnoredPrivacy { .. }
    ));
    assert_eq!(service.count_items().expect("count"), 0);

    // Normal Windows copy (where CanIncludeInClipboardHistory=1 is NOT emitted as a concealed
    // marker by WindowsClipboardBackend) captures cleanly.
    let (code_exe, code_stem) =
        palex_clipboard::extract_exe_names(r"C:\Program Files\VS Code\Code.exe");
    backend.push_text(
        "hello from windows",
        vec!["CF_UNICODETEXT".to_string()],
        code_stem,
        code_exe,
    );
    let captured = match service.poll_once_at(3_000).expect("poll normal win copy") {
        CaptureOutcome::Captured(item) => *item,
        other => panic!("expected Captured, got {other:?}"),
    };
    assert_eq!(captured.inline_text.as_deref(), Some("hello from windows"));
    assert_eq!(captured.source_app.as_deref(), Some("Code"));
}

#[test]
fn remote_image_upsert_keeps_blob_lazy_until_attached_for_copy() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let backend = Arc::new(MemoryClipboardBackend::new());
    let config = ClipboardConfig::new(tmp.path(), "win-receiver");
    let service = ClipboardService::new(config, backend.clone()).expect("service");

    let png_bytes = encode_gradient_image(96, 48, ImageFormat::Png);
    let digest = sha256_hex(&png_bytes);
    let remote_clip = palex_protocol::ClipItem {
        id: "remote-img-01".to_string(),
        seq: 7,
        origin_device_id: "mac-sender".to_string(),
        origin_platform: DevicePlatform::Macos,
        created_at_ms: 1_795_800_000_000,
        kind: ClipKind::Image,
        mime: "image/png".to_string(),
        sha256: digest.clone(),
        byte_size: png_bytes.len() as u64,
        inline_text: None,
        thumb_webp_b64: Some("UklGRh4AAABXRUJQVlA4TBEAAAAvAAAAAAfQ//73v/+BiOh/AAA=".to_string()),
        blob_sha256: Some(digest.clone()),
        ttl_expires_at_ms: 1_796_404_800_000,
        deleted: false,
    };

    let stored = service
        .upsert_remote_item(&remote_clip)
        .expect("upsert remote image");
    assert_eq!(stored.id, "remote-img-01");
    assert_eq!(stored.origin_device_id, "mac-sender");
    assert_eq!(stored.origin_platform, DevicePlatform::Macos);
    assert_eq!(stored.sha256, digest);
    assert!(stored.blob_path.is_none());
    assert!(
        stored
            .thumb_b64
            .as_deref()
            .is_some_and(|v| v.starts_with("data:image/webp;base64,"))
    );

    // Copying before blob attachment fails cleanly instead of panicking.
    assert!(service.copy_item_to_clipboard("remote-img-01").is_err());

    // Attach lazily fetched bytes and confirm copy writes valid PNG with EchoGuard.
    let attached = service
        .attach_remote_image_bytes("remote-img-01", &png_bytes, Some("image/png"))
        .expect("attach remote image bytes");
    assert!(attached.blob_path.is_some());
    assert_eq!(attached.image_width, Some(96));
    assert_eq!(attached.image_height, Some(48));

    let copied = service
        .copy_item_to_clipboard("remote-img-01")
        .expect("copy attached remote image");
    assert_eq!(copied.id, "remote-img-01");
    assert_eq!(backend.written_images().len(), 1);
    assert_eq!(backend.written_images()[0], png_bytes);

    // Replay upsert must not wipe locally attached blob_path or dimensions.
    let replayed = service
        .upsert_remote_item(&remote_clip)
        .expect("replay upsert");
    assert_eq!(replayed.blob_path, attached.blob_path);
    assert_eq!(replayed.image_width, Some(96));
    assert_eq!(replayed.image_height, Some(48));
}

#[derive(Default)]
struct MockWin32ClipboardState {
    seq: u64,
    owner_hwnd: usize,
    foreground_hwnd: usize,
    window_paths: std::collections::HashMap<usize, Option<String>>,
    unicode_text_bytes: Option<Vec<u8>>,
    mutate_on_text_read: Option<(u64, usize)>,
}

struct MockWin32Driver {
    state: std::sync::Mutex<MockWin32ClipboardState>,
}

impl MockWin32Driver {
    fn new() -> Self {
        Self {
            state: std::sync::Mutex::new(MockWin32ClipboardState::default()),
        }
    }

    fn register_window(&self, hwnd: usize, exe_path: Option<&str>) {
        self.state
            .lock()
            .expect("mock win32 lock")
            .window_paths
            .insert(hwnd, exe_path.map(str::to_string));
    }

    fn set_foreground(&self, hwnd: usize) {
        self.state.lock().expect("mock win32 lock").foreground_hwnd = hwnd;
    }

    fn write_as_owner(&self, owner_hwnd: usize, text: &str) -> u64 {
        let mut guard = self.state.lock().expect("mock win32 lock");
        guard.seq += 1;
        guard.owner_hwnd = owner_hwnd;
        let utf16 = palex_clipboard::encode_utf16_nul_terminated(text);
        let mut bytes = Vec::with_capacity(utf16.len() * 2);
        for unit in utf16 {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        guard.unicode_text_bytes = Some(bytes);
        guard.seq
    }

    fn arm_mid_read_mutation(&self, next_seq: u64, next_owner: usize) {
        self.state
            .lock()
            .expect("mock win32 lock")
            .mutate_on_text_read = Some((next_seq, next_owner));
    }
}

impl palex_clipboard::Win32ClipboardDriver for MockWin32Driver {
    type Lock<'a> = ();

    fn sequence_number(&self) -> u64 {
        self.state.lock().expect("mock win32 lock").seq
    }

    fn acquire_lock(&self) -> palex_clipboard::ClipboardResult<Self::Lock<'_>> {
        Ok(())
    }

    fn clipboard_owner(&self, _lock: &Self::Lock<'_>) -> usize {
        self.state.lock().expect("mock win32 lock").owner_hwnd
    }

    fn process_image_path_for_window(&self, hwnd: usize) -> Option<String> {
        self.state
            .lock()
            .expect("mock win32 lock")
            .window_paths
            .get(&hwnd)
            .cloned()
            .flatten()
    }

    fn is_format_available(
        &self,
        _lock: &Self::Lock<'_>,
        format: palex_clipboard::Win32ClipboardFormat,
    ) -> bool {
        let guard = self.state.lock().expect("mock win32 lock");
        match format {
            palex_clipboard::Win32ClipboardFormat::UnicodeText => guard.unicode_text_bytes.is_some(),
            _ => false,
        }
    }

    fn read_format_bytes(
        &self,
        _lock: &Self::Lock<'_>,
        format: palex_clipboard::Win32ClipboardFormat,
        _max_bytes: usize,
    ) -> palex_clipboard::ClipboardResult<Option<Vec<u8>>> {
        let mut guard = self.state.lock().expect("mock win32 lock");
        if format == palex_clipboard::Win32ClipboardFormat::UnicodeText {
            let data = guard.unicode_text_bytes.clone();
            if let Some((next_seq, next_owner)) = guard.mutate_on_text_read.take() {
                guard.seq = next_seq;
                guard.owner_hwnd = next_owner;
            }
            return Ok(data);
        }
        Ok(None)
    }

    fn write_text(&self, text: &str) -> palex_clipboard::ClipboardResult<()> {
        let _ = self.write_as_owner(0, text);
        Ok(())
    }

    fn write_image_png(&self, _png_bytes: &[u8]) -> palex_clipboard::ClipboardResult<()> {
        Ok(())
    }
}

#[test]
fn windows_owner_sequence_attribution_blocks_background_writes_rapid_switch_and_unverified_sources()
{
    let dir = TempDir::new().expect("tempdir");
    let driver = MockWin32Driver::new();

    const HWND_NOTEPAD: usize = 0x1001;
    const HWND_CODE: usize = 0x1002;
    const HWND_KEEPASS: usize = 0x2001;
    const HWND_ONEPASSWORD: usize = 0x2002;
    const HWND_ELEVATED_INACCESSIBLE: usize = 0x2003;

    driver.register_window(HWND_NOTEPAD, Some(r"C:\Windows\System32\notepad.exe"));
    driver.register_window(HWND_CODE, Some(r"C:\Users\dev\VS Code\Code.exe"));
    driver.register_window(HWND_KEEPASS, Some(r"C:\Program Files\KeePassXC\KeePassXC.exe"));
    driver.register_window(HWND_ONEPASSWORD, Some(r"C:\Program Files\1Password\1Password.exe"));
    // Simulates OpenProcess returning NULL for an elevated/protected process.
    driver.register_window(HWND_ELEVATED_INACCESSIBLE, None);

    let backend = Arc::new(palex_clipboard::Win32DriverBackend::new(driver));
    let config = ClipboardConfig::new(dir.path(), "win-owner-test");
    let service = ClipboardService::new(config, backend.clone()).expect("clipboard service");

    // 1. Background clipboard write by excluded app while foreground is an allowed app (Notepad).
    backend.driver().set_foreground(HWND_NOTEPAD);
    backend
        .driver()
        .write_as_owner(HWND_KEEPASS, "keepass-background-secret");
    let bg_outcome = service.poll_once_at(1_000).expect("poll bg write");
    assert!(
        matches!(
            bg_outcome,
            CaptureOutcome::IgnoredPrivacy { ref reason } if reason.contains("KeePassXC")
        ),
        "background write from excluded app must be blocked, got {bg_outcome:?}"
    );
    assert_eq!(service.count_items().expect("count after bg"), 0);

    // 2. Rapid window switch: 1Password copies, user immediately Alt-Tabs to VS Code before poll.
    backend.driver().set_foreground(HWND_ONEPASSWORD);
    backend
        .driver()
        .write_as_owner(HWND_ONEPASSWORD, "onepassword-rapid-switch-secret");
    backend.driver().set_foreground(HWND_CODE);
    let switch_denied = service.poll_once_at(2_000).expect("poll rapid switch");
    assert!(
        matches!(
            switch_denied,
            CaptureOutcome::IgnoredPrivacy { ref reason } if reason.contains("1Password")
        ),
        "rapid window switch must still attribute to 1Password owner, got {switch_denied:?}"
    );
    assert_eq!(service.count_items().expect("count after rapid switch"), 0);

    // 3. Reverse rapid switch: VS Code copies, user switches foreground to 1Password before poll.
    backend.driver().set_foreground(HWND_CODE);
    backend
        .driver()
        .write_as_owner(HWND_CODE, "legit-code-snippet");
    backend.driver().set_foreground(HWND_ONEPASSWORD);
    let switch_allowed = service
        .poll_once_at(3_000)
        .expect("poll allowed rapid switch");
    match switch_allowed {
        CaptureOutcome::Captured(item) => {
            assert_eq!(item.inline_text.as_deref(), Some("legit-code-snippet"));
            assert_eq!(item.source_app.as_deref(), Some("Code"));
        }
        other => panic!("expected allowed VS Code snippet to capture, got {other:?}"),
    }

    // 4. Unverifiable background writes (NULL owner or inaccessible elevated owner) while
    //    Notepad is in the foreground MUST NOT be misattributed to Notepad and MUST be
    //    conservatively blocked when the app exclusion list is active.
    backend.driver().set_foreground(HWND_NOTEPAD);
    backend
        .driver()
        .write_as_owner(0, "null-owner-secret-payload");
    let null_owner_outcome = service.poll_once_at(4_000).expect("poll null owner");
    assert!(
        matches!(
            null_owner_outcome,
            CaptureOutcome::IgnoredPrivacy { ref reason } if reason.contains("unverified")
        ),
        "NULL clipboard owner must be conservatively blocked, got {null_owner_outcome:?}"
    );

    backend
        .driver()
        .write_as_owner(HWND_ELEVATED_INACCESSIBLE, "elevated-owner-secret");
    let elevated_outcome = service.poll_once_at(5_000).expect("poll elevated owner");
    assert!(
        matches!(
            elevated_outcome,
            CaptureOutcome::IgnoredPrivacy { ref reason } if reason.contains("unverified")
        ),
        "inaccessible owner process must be conservatively blocked, got {elevated_outcome:?}"
    );
    assert_eq!(service.count_items().expect("count after unverified"), 1);

    // 5. Mid-read sequence/owner race: clipboard mutates from Code -> 1Password during read.
    //    Snapshot must be treated as unverified and blocked, leaving next seq ready to re-inspect.
    let seq_race = backend
        .driver()
        .write_as_owner(HWND_CODE, "raced-payload");
    backend
        .driver()
        .arm_mid_read_mutation(seq_race + 1, HWND_ONEPASSWORD);
    let race_outcome = service.poll_once_at(6_000).expect("poll mid-read race");
    assert!(
        matches!(
            race_outcome,
            CaptureOutcome::IgnoredPrivacy { ref reason } if reason.contains("unverified")
        ),
        "mid-read sequence change must be marked unverified and blocked, got {race_outcome:?}"
    );
    assert_eq!(service.count_items().expect("count after race"), 1);

    // 6. Explicit policy check: when user clears the entire exclusion list, unverified sources
    //    are permitted because no app exclusions are active.
    service
        .replace_denylist(Vec::<String>::new())
        .expect("clear denylist");
    backend
        .driver()
        .write_as_owner(0, "allowed-when-denylist-empty");
    let empty_denylist_outcome = service
        .poll_once_at(7_000)
        .expect("poll unverified with empty denylist");
    match empty_denylist_outcome {
        CaptureOutcome::Captured(item) => {
            assert_eq!(
                item.inline_text.as_deref(),
                Some("allowed-when-denylist-empty")
            );
            assert_eq!(item.source_app, None);
        }
        other => panic!("expected capture when denylist is empty, got {other:?}"),
    }
}

#[test]
fn large_text_over_64kib_across_utf8_boundaries_restores_byte_exact_and_keeps_protocol_bounded() {
    let dir = TempDir::new().expect("tempdir");
    let backend = Arc::new(MemoryClipboardBackend::new());
    let config = ClipboardConfig::new(dir.path(), "win-large-text");
    let service = ClipboardService::new(config, backend.clone()).expect("create service");

    // Position a 4-byte UTF-8 emoji (U+1F680) across byte offset MAX_INLINE_TEXT_BYTES (65536),
    // followed by 3-byte CJK characters and a distinctive tail well beyond 64 KiB.
    let mut full_text = "x".repeat(MAX_INLINE_TEXT_BYTES - 2);
    full_text.push('\u{1F680}'); // bytes 65534..65538 straddle 65536!
    for _ in 0..4_000 {
        full_text.push_str("\u{4e2d}\u{6587}-payload-");
    }
    full_text.push_str("EXACT-TAIL-MARKER-\u{1F389}-END");

    assert!(full_text.len() > MAX_INLINE_TEXT_BYTES);
    assert!(
        !full_text.is_char_boundary(MAX_INLINE_TEXT_BYTES),
        "test fixture must straddle a multi-byte UTF-8 character at the 64 KiB boundary"
    );

    backend.push_text(
        full_text.clone(),
        vec!["CF_UNICODETEXT".to_string()],
        Some("Code".to_string()),
        Some("Code.exe".to_string()),
    );

    let captured = match service.poll_once_at(10_000).expect("capture large text") {
        CaptureOutcome::Captured(item) => *item,
        other => panic!("expected Captured, got {other:?}"),
    };

    assert_eq!(captured.kind, ClipKind::Text);
    assert_eq!(captured.byte_size, full_text.len() as u64);
    assert_eq!(captured.sha256, sha256_hex(full_text.as_bytes()));
    let inline = captured.inline_text.as_deref().expect("inline preview");
    assert_eq!(inline.len(), MAX_INLINE_TEXT_BYTES - 2);
    assert!(inline.len() <= MAX_INLINE_TEXT_BYTES);

    let text_blob_path = captured
        .blob_path
        .as_deref()
        .expect("large text must persist a full local text blob");
    assert!(Path::new(text_blob_path).is_file());

    // Network protocol conversion obeys the 64 KiB inline limit while referencing the full
    // content-addressed text blob so peers can fetch >64 KiB text without silent truncation.
    let proto = captured
        .to_protocol_item(1, 999_999)
        .expect("protocol item must validate within 64 KiB inline cap");
    assert_eq!(proto.validate(), Ok(()));
    assert_eq!(proto.inline_text.as_deref(), Some(inline));
    assert_eq!(proto.blob_sha256.as_deref(), Some(captured.sha256.as_str()));

    // Restoring from local history writes the complete >64 KiB text byte-for-byte.
    service
        .copy_item_to_clipboard_at(&captured.id, 11_000)
        .expect("restore large text");
    let restored = backend
        .written_texts()
        .pop()
        .expect("restored text written to clipboard");
    assert_eq!(restored.as_bytes(), full_text.as_bytes());

    // Immediate re-poll must suppress echo using the full-text SHA-256.
    assert!(matches!(
        service.poll_once_at(11_500).expect("echo check"),
        CaptureOutcome::SuppressedEcho { ref sha256 } if sha256 == &captured.sha256
    ));

    // Simulate process restart by reopening ClipboardService on the same data directory.
    let restarted_backend = Arc::new(MemoryClipboardBackend::new());
    let restarted = ClipboardService::new(
        ClipboardConfig::new(dir.path(), "win-large-text"),
        restarted_backend.clone(),
    )
    .expect("reopen service");
    assert_eq!(
        restarted
            .get_full_text(&captured.id)
            .expect("get_full_text")
            .as_deref(),
        Some(full_text.as_str())
    );
    restarted
        .copy_item_to_clipboard_at(&captured.id, 12_000)
        .expect("restore after restart");
    assert_eq!(
        restarted_backend
            .written_texts()
            .last()
            .expect("written after restart")
            .as_bytes(),
        full_text.as_bytes()
    );

    // Deleting the entry cleans up the on-disk full-text blob cleanly.
    assert!(restarted.delete_item(&captured.id).expect("delete large text"));
    assert!(!Path::new(text_blob_path).exists());
}

#[test]
fn ordered_merge_reads_full_large_utf8_text_reorders_separators_and_preserves_clipboard_on_cancel() {
    let dir = TempDir::new().expect("tempdir");
    let backend = Arc::new(MemoryClipboardBackend::new());
    let config = ClipboardConfig::new(dir.path(), "win-merge-test");
    let service = ClipboardService::new(config, backend.clone()).expect("create service");

    let text_a = "Alpha header \u{4e00}\u{53f7}".to_string();

    // Entry B exceeds 64 KiB and straddles a 4-byte UTF-8 codepoint across byte offset 65536.
    let mut text_b = "b".repeat(MAX_INLINE_TEXT_BYTES - 2);
    text_b.push('\u{1F680}');
    for i in 0..2_500 {
        text_b.push_str("\u{4e2d}\u{6587}-");
        if i % 500 == 0 {
            text_b.push('\n');
        }
    }
    text_b.push_str("LARGE-TAIL-SENTINEL-\u{1F389}");
    assert!(text_b.len() > MAX_INLINE_TEXT_BYTES);
    assert!(!text_b.is_char_boundary(MAX_INLINE_TEXT_BYTES));

    let text_c = "Gamma line 1\nGamma line 2".to_string();

    backend.push_text(
        text_a.clone(),
        vec!["CF_UNICODETEXT".to_string()],
        Some("Notes".to_string()),
        None,
    );
    let clip_a = match service.poll_once_at(1_000).expect("poll a") {
        CaptureOutcome::Captured(item) => *item,
        other => panic!("expected Captured for A, got {other:?}"),
    };

    backend.push_text(
        text_b.clone(),
        vec!["CF_UNICODETEXT".to_string()],
        Some("Code".to_string()),
        None,
    );
    let clip_b = match service.poll_once_at(2_000).expect("poll b") {
        CaptureOutcome::Captured(item) => *item,
        other => panic!("expected Captured for B, got {other:?}"),
    };
    assert!(clip_b.blob_path.is_some());
    assert!(is_text_entry_complete_fast(&clip_b));

    backend.push_text(
        text_c.clone(),
        vec!["CF_UNICODETEXT".to_string()],
        Some("Terminal".to_string()),
        None,
    );
    let clip_c = match service.poll_once_at(3_000).expect("poll c") {
        CaptureOutcome::Captured(item) => *item,
        other => panic!("expected Captured for C, got {other:?}"),
    };

    // Place a sentinel on the OS clipboard before starting preview/cancel checks.
    backend.push_text(
        "ORIGINAL-CLIPBOARD-UNTOUCHED",
        vec!["CF_UNICODETEXT".to_string()],
        Some("Notes".to_string()),
        None,
    );
    let writes_before = backend.written_texts().len();

    // Reorder selected items to [C, A, B] and verify newline, blank line, space, and custom separators.
    let reordered_ids = vec![clip_c.id.clone(), clip_a.id.clone(), clip_b.id.clone()];
    for sep in ["\n", "\n\n", " ", " ||| "] {
        let plan = service
            .prepare_merged_text(&reordered_ids, sep)
            .expect("prepare merged preview");
        let expected = format!("{text_c}{sep}{text_a}{sep}{text_b}");
        assert!(plan.complete, "expected complete plan for separator {sep:?}");
        assert!(plan.issues.is_empty());
        assert_eq!(plan.entries.len(), 3);
        assert_eq!(plan.entries[0].id, clip_c.id);
        assert_eq!(plan.entries[1].id, clip_a.id);
        assert_eq!(plan.entries[2].id, clip_b.id);
        assert_eq!(plan.merged_text.as_bytes(), expected.as_bytes());
        assert_eq!(plan.total_bytes, expected.len() as u64);
        assert_eq!(plan.total_chars, expected.chars().count());
    }

    // Cancel path: previewing without committing copy leaves OS clipboard untouched.
    assert_eq!(backend.written_texts().len(), writes_before);

    // Commit copy with custom separator and verify final clipboard content matches preview byte-for-byte.
    let final_sep = "\n---\n";
    let expected_plan = service
        .prepare_merged_text(&reordered_ids, final_sep)
        .expect("final preview");
    let outcome = service
        .copy_merged_texts_at(&reordered_ids, final_sep, 5_000)
        .expect("copy merged texts");

    assert_eq!(outcome.item_count, 3);
    assert_eq!(outcome.byte_size, expected_plan.total_bytes);
    assert_eq!(outcome.char_count, expected_plan.total_chars);
    assert_eq!(
        outcome.sha256,
        sha256_hex(expected_plan.merged_text.as_bytes())
    );

    let copied = backend
        .written_texts()
        .pop()
        .expect("merged text written to OS clipboard");
    assert_eq!(copied.as_bytes(), expected_plan.merged_text.as_bytes());

    // Immediate re-poll must be echo-suppressed so merged copy does not loop.
    assert!(matches!(
        service.poll_once_at(5_400).expect("echo check"),
        CaptureOutcome::SuppressedEcho { ref sha256 } if sha256 == &outcome.sha256
    ));
}

#[test]
fn ordered_merge_blocks_legacy_truncated_missing_blob_non_text_and_privacy_denied_entries() {
    let dir = TempDir::new().expect("tempdir");
    let backend = Arc::new(MemoryClipboardBackend::new());
    let config = ClipboardConfig::new(dir.path(), "win-merge-guard");
    let service = ClipboardService::new(config, backend.clone()).expect("create service");

    // 1. Capture one valid short text clip and one valid >64 KiB text clip (whose blob we will delete).
    backend.push_text(
        "Complete clip",
        vec!["CF_UNICODETEXT".to_string()],
        Some("Notes".to_string()),
        None,
    );
    let complete_clip = match service.poll_once_at(1_000).expect("poll complete") {
        CaptureOutcome::Captured(item) => *item,
        other => panic!("expected Captured, got {other:?}"),
    };

    let huge_text = "z".repeat(MAX_INLINE_TEXT_BYTES + 2_048);
    backend.push_text(
        huge_text,
        vec!["CF_UNICODETEXT".to_string()],
        Some("Editor".to_string()),
        None,
    );
    let missing_blob_clip = match service.poll_once_at(2_000).expect("poll huge") {
        CaptureOutcome::Captured(item) => *item,
        other => panic!("expected Captured, got {other:?}"),
    };
    let blob_path = missing_blob_clip
        .blob_path
        .as_deref()
        .expect("large text blob path");
    std::fs::remove_file(blob_path).expect("remove text blob to simulate missing file");
    assert!(!is_text_entry_complete_fast(&missing_blob_clip));

    // 2. Capture one image clip to verify non-text rejection.
    let img_bytes = encode_gradient_image(16, 16, ImageFormat::Png);
    backend.push_image(
        img_bytes,
        "image/png",
        Vec::new(),
        Some("Preview".to_string()),
        None,
    );
    let image_clip = match service.poll_once_at(3_000).expect("poll image") {
        CaptureOutcome::Captured(item) => *item,
        other => panic!("expected Captured image, got {other:?}"),
    };

    // 3. Capture a text clip from an app that the user later adds to the privacy denylist.
    backend.push_text(
        "Sensitive note from VaultApp",
        vec!["CF_UNICODETEXT".to_string()],
        Some("VaultApp".to_string()),
        None,
    );
    let later_denied_clip = match service.poll_once_at(4_000).expect("poll vault") {
        CaptureOutcome::Captured(item) => *item,
        other => panic!("expected Captured vault clip, got {other:?}"),
    };

    // 4. Insert a legacy truncated >64 KiB text item directly in SQLite (no blob_path, inline < byte_size).
    let legacy_full = "legacy-".repeat(12_000);
    let legacy_truncated = truncate_utf8_bytes(&legacy_full, MAX_INLINE_TEXT_BYTES);
    assert!(legacy_truncated.len() < legacy_full.len());
    let legacy_clip = {
        let store = ClipboardStore::open(dir.path().join("clipboard.db")).expect("open store");
        store
            .insert_or_bump(NewClipItem {
                id: Some("legacy-truncated-1".to_string()),
                kind: ClipKind::Text,
                mime: "text/plain".to_string(),
                sha256: sha256_hex(legacy_full.as_bytes()),
                byte_size: legacy_full.len() as u64,
                preview_text: "Legacy truncated entry".to_string(),
                inline_text: Some(legacy_truncated.clone()),
                thumb_b64: None,
                blob_path: None,
                image_width: None,
                image_height: None,
                origin_device_id: "old-device".to_string(),
                origin_platform: DevicePlatform::Windows,
                source_app: Some("Notepad".to_string()),
                now_ms: 5_000,
                pinned: false,
            })
            .expect("insert legacy truncated clip")
    };
    assert!(!is_text_entry_complete_fast(&legacy_clip));

    // Legacy truncated entry: preview flags TruncatedLegacy, copy fails and does NOT write to clipboard.
    let legacy_ids = vec![complete_clip.id.clone(), legacy_clip.id.clone()];
    let legacy_plan = service
        .prepare_merged_text(&legacy_ids, "\n")
        .expect("prepare legacy plan");
    assert!(!legacy_plan.complete);
    assert_eq!(legacy_plan.issues.len(), 1);
    assert_eq!(
        legacy_plan.issues[0].kind,
        MergeClipIssueKind::TruncatedLegacy
    );
    assert_eq!(
        legacy_plan.issues[0].stored_bytes,
        Some(legacy_truncated.len() as u64)
    );
    assert_eq!(
        legacy_plan.issues[0].expected_bytes,
        Some(legacy_full.len() as u64)
    );
    assert!(matches!(
        service.copy_merged_texts_at(&legacy_ids, "\n", 6_000),
        Err(ClipboardError::IncompleteText { ref id, .. }) if id == &legacy_clip.id
    ));
    assert!(backend.written_texts().is_empty());

    // Missing disk blob file: preview flags MissingBlob, copy fails and does NOT write to clipboard.
    let missing_blob_ids = vec![complete_clip.id.clone(), missing_blob_clip.id.clone()];
    let missing_plan = service
        .prepare_merged_text(&missing_blob_ids, "\n")
        .expect("prepare missing blob plan");
    assert!(!missing_plan.complete);
    assert_eq!(missing_plan.issues[0].kind, MergeClipIssueKind::MissingBlob);
    assert!(matches!(
        service.copy_merged_texts_at(&missing_blob_ids, "\n", 6_100),
        Err(ClipboardError::IncompleteText { ref id, .. }) if id == &missing_blob_clip.id
    ));
    assert!(backend.written_texts().is_empty());

    // Non-text image entry: preview flags UnsupportedKind, copy fails cleanly.
    let img_ids = vec![complete_clip.id.clone(), image_clip.id.clone()];
    let img_plan = service
        .prepare_merged_text(&img_ids, "\n")
        .expect("prepare image plan");
    assert!(!img_plan.complete);
    assert_eq!(img_plan.issues[0].kind, MergeClipIssueKind::UnsupportedKind);
    assert!(matches!(
        service.copy_merged_texts_at(&img_ids, "\n", 6_200),
        Err(ClipboardError::UnsupportedItem(_))
    ));
    assert!(backend.written_texts().is_empty());

    // Active privacy denylist updated to block VaultApp: preview flags PrivacyBlocked and omits text.
    service
        .replace_denylist(["VaultApp"])
        .expect("update denylist");
    let denied_ids = vec![complete_clip.id.clone(), later_denied_clip.id.clone()];
    let denied_plan = service
        .prepare_merged_text(&denied_ids, "\n")
        .expect("prepare denied plan");
    assert!(!denied_plan.complete);
    assert_eq!(
        denied_plan.issues[0].kind,
        MergeClipIssueKind::PrivacyBlocked
    );
    assert!(!denied_plan.merged_text.contains("Sensitive note from VaultApp"));
    assert!(matches!(
        service.copy_merged_texts_at(&denied_ids, "\n", 6_300),
        Err(ClipboardError::PrivacyBlocked { ref source_app, .. }) if source_app == "VaultApp"
    ));
    assert!(backend.written_texts().is_empty());
}

#[test]
fn seamless_remote_replace_three_layer_echo_privacy_shield_stale_token_and_large_text_attach() {
    let dir = TempDir::new().expect("tempdir");
    let backend = Arc::new(MemoryClipboardBackend::new());
    let config = ClipboardConfig::new(dir.path(), "mac-seamless-test");
    let service = ClipboardService::new(config, backend.clone()).expect("create service");

    // 1. Consecutive remote writes succeed without self-blocking and Layer 1 suppresses
    //    polling in O(1) without calling backend.read_snapshot()!
    let reads_before = backend.read_count();
    let r1 = service
        .apply_remote_text_to_clipboard_at("Remote clip #1", None, 10_000)
        .expect("remote replace #1");
    assert!(matches!(r1, RemoteReplaceOutcome::Replaced { .. }));
    let echo1 = service.poll_once_at(10_050).expect("poll after remote #1");
    assert!(
        matches!(echo1, CaptureOutcome::SuppressedEcho { .. }),
        "expected O(1) Layer 1 SuppressedEcho, got {echo1:?}"
    );
    assert_eq!(
        backend.read_count(),
        reads_before,
        "Layer 1 self-write change_token suppression must avoid reading OS clipboard payload"
    );

    // Consecutive remote replace must NOT be blocked by the previous remote-sync marker.
    let r2 = service
        .apply_remote_text_to_clipboard_at("Remote clip #2", None, 10_100)
        .expect("remote replace #2");
    assert!(matches!(r2, RemoteReplaceOutcome::Replaced { .. }));
    assert_eq!(
        backend.written_texts().last().map(String::as_str),
        Some("Remote clip #2")
    );
    assert!(matches!(
        service.poll_once_at(10_150).expect("poll after remote #2"),
        CaptureOutcome::SuppressedEcho { .. }
    ));

    // 2. Stale-token guard refuses overwrite if local clipboard changed concurrently.
    let stale_token = service.current_change_token().expect("token");
    backend.push_text(
        "Newer local copy on this device",
        vec!["public.utf8-plain-text".to_string()],
        Some("Notes".to_string()),
        None,
    );
    let stale_res = service
        .apply_remote_text_to_clipboard_at("Late async remote text", Some(stale_token), 10_200)
        .expect("stale token check");
    assert_eq!(stale_res, RemoteReplaceOutcome::SkippedStaleLocalChange);
    assert_eq!(
        backend.written_texts().last().map(String::as_str),
        Some("Remote clip #2"),
        "stale remote replace must not overwrite newer local clipboard"
    );

    // 3. Privacy Shield: OS concealed marker blocks seamless overwrite immediately.
    backend.push_text(
        "top-secret-otp-482910",
        vec!["org.nspasteboard.ConcealedType".to_string()],
        Some("Safari".to_string()),
        None,
    );
    assert!(
        service
            .is_clipboard_privacy_shielded_at(10_300)
            .expect("shield active for concealed marker")
    );
    let shielded_marker = service
        .apply_remote_text_to_clipboard_at("Should not clobber concealed OTP", None, 10_310)
        .expect("shielded marker replace");
    assert_eq!(shielded_marker, RemoteReplaceOutcome::SkippedPrivacyShield);

    // 4. Privacy Shield: denylisted password manager without OS markers blocks seamless
    //    overwrite after poll_once observes it, for the 30s shield window.
    backend.push_text(
        "vault-password-xyz",
        vec!["public.utf8-plain-text".to_string()],
        Some("1Password".to_string()),
        Some("com.1password.1password".to_string()),
    );
    let denied_poll = service.poll_once_at(10_400).expect("poll denylisted app");
    assert!(matches!(denied_poll, CaptureOutcome::IgnoredPrivacy { .. }));
    assert!(
        service
            .is_clipboard_privacy_shielded_at(10_450)
            .expect("shield active for denylisted token")
    );
    let shielded_app = service
        .apply_remote_text_to_clipboard_at("Should not clobber 1Password", None, 10_450)
        .expect("shielded denylist replace");
    assert_eq!(shielded_app, RemoteReplaceOutcome::SkippedPrivacyShield);

    // Once the user copies normal content, the shield lifts and remote replace resumes.
    backend.push_text(
        "Normal work note",
        vec!["public.utf8-plain-text".to_string()],
        Some("Notes".to_string()),
        None,
    );
    assert!(matches!(
        service.poll_once_at(10_500).expect("poll normal note"),
        CaptureOutcome::Captured(_)
    ));
    let resumed = service
        .apply_remote_text_to_clipboard_at("Remote clip after shield lifts", None, 10_550)
        .expect("resumed remote replace");
    assert!(matches!(resumed, RemoteReplaceOutcome::Replaced { .. }));

    // 5. attach_remote_text_bytes validates UTF-8, byte_size, and SHA-256 strictly.
    let full_large = format!(
        "{}\u{1F680}-tail",
        "L".repeat(MAX_INLINE_TEXT_BYTES + 2_048)
    );
    let full_sha = sha256_hex(full_large.as_bytes());
    let inline_prefix = truncate_utf8_bytes(&full_large, MAX_INLINE_TEXT_BYTES).to_string();
    let remote_large = ClipItem {
        id: "remote-large-text-1".to_string(),
        seq: 42,
        kind: ClipKind::Text,
        mime: "text/plain; charset=utf-8".to_string(),
        sha256: full_sha.clone(),
        byte_size: full_large.len() as u64,
        inline_text: Some(inline_prefix),
        thumb_webp_b64: None,
        blob_sha256: Some(full_sha),
        origin_device_id: "win-peer".to_string(),
        origin_platform: DevicePlatform::Windows,
        created_at_ms: 11_000,
        ttl_expires_at_ms: 999_999,
        deleted: false,
    };
    service
        .upsert_remote_item(&remote_large)
        .expect("upsert remote large text metadata");

    // Corrupted / truncated bytes must be rejected.
    let bad_attach = service.attach_remote_text_bytes(&remote_large.id, b"truncated");
    assert!(matches!(
        bad_attach,
        Err(ClipboardError::IncompleteText { .. })
    ));

    // Exact full UTF-8 bytes attach cleanly and read back byte-for-byte.
    let attached = service
        .attach_remote_text_bytes(&remote_large.id, full_large.as_bytes())
        .expect("attach exact remote large text");
    assert!(attached.blob_path.is_some());
    assert_eq!(
        service
            .get_full_text(&remote_large.id)
            .expect("get full text")
            .as_deref(),
        Some(full_large.as_str())
    );
}
