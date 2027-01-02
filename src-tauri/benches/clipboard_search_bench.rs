//! Baseline and post-optimization benchmark for clipboard search on a 15,000-row SQLite DB.

use std::hint::black_box;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use palex_clipboard::{ClipboardConfig, ClipboardService, ClipboardStore, MemoryClipboardBackend};
use palex_core::{AppEntry, FrecencyStore, LauncherEngine};
use palex_lib::settings::AppSettings;
use palex_lib::state::{DesktopState, PaletteTab};
use rusqlite::{Connection, params};
use tempfile::TempDir;

const TOTAL_ROWS: usize = 15_000;
const WARMUP_ITERS: usize = 2;
const MEASURED_ITERS: usize = 10;

fn seed_synthetic_db(db_path: &std::path::Path) -> Duration {
    let started = Instant::now();
    // Ensure schema is initialized via ClipboardStore first.
    {
        let _store = ClipboardStore::open(db_path).expect("init schema");
    }

    let mut conn = Connection::open(db_path).expect("open raw sqlite");
    let tx = conn.transaction().expect("begin tx");
    {
        let mut stmt = tx
            .prepare(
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
            )
            .expect("prepare insert");

        let apps = [
            "VS Code",
            "Terminal",
            "Safari",
            "Slack",
            "Notes",
            "Finder",
            "Ghostty",
            "Chrome",
        ];
        let base_ts: i64 = 1_760_000_000_000;
        let large_body = "fn benchmark_payload() { let data = \"alpha beta gamma delta\"; }\n"
            .repeat(240);
        let fake_thumb_b64 = format!("data:image/webp;base64,{}", "A".repeat(18_000));

        for idx in 0..TOTAL_ROWS {
            // Row 0 is newest (highest last_used_at_ms), row 14_999 is oldest.
            let ts = base_ts - (idx as i64) * 1_000;
            let id = format!("clip-row-{idx:05}");
            let sha = format!("{idx:064x}");
            let app = apps[idx % apps.len()];
            let pinned = if idx < 25 { 1_i64 } else { 0_i64 };

            if idx % 20 == 19 {
                let preview = format!("Image 1920x1080 screenshot #{idx:05} (image/png)");
                stmt.execute(params![
                    id,
                    "image",
                    "image/png",
                    sha,
                    245_760_i64,
                    preview,
                    Option::<String>::None,
                    Some(&fake_thumb_b64),
                    Option::<String>::None,
                    Some(1920_i64),
                    Some(1080_i64),
                    "macbook-m5",
                    "macos",
                    Some(app),
                    ts,
                    ts,
                    pinned,
                ])
                .expect("insert image row");
            } else {
                let extra = if idx == 250 {
                    " needle-row-00250 deploy-pipeline-token"
                } else if idx == 5_000 {
                    " needle-row-05000 postgres-replica-config"
                } else if idx == 12_500 {
                    " needle-row-12500 ancient-archive-secret"
                } else if idx % 100 == 0 {
                    " kubernetes cluster rollout status deployment"
                } else {
                    ""
                };

                let inline = if idx % 25 == 0 {
                    format!(
                        "Record #{idx:05} from {app}:{extra} {}\n{large_body}",
                        "cargo build --release --workspace"
                    )
                } else {
                    format!(
                        "Clipboard snippet #{idx:05} captured from {app}:{extra} https://example.invalid/docs/{idx}"
                    )
                };
                let preview: String = inline.chars().take(180).collect();
                let byte_size = inline.len() as i64;

                stmt.execute(params![
                    id,
                    "text",
                    "text/plain",
                    sha,
                    byte_size,
                    preview,
                    Some(inline),
                    Option::<String>::None,
                    Option::<String>::None,
                    Option::<i64>::None,
                    Option::<i64>::None,
                    "macbook-m5",
                    "macos",
                    Some(app),
                    ts,
                    ts,
                    pinned,
                ])
                .expect("insert text row");
            }
        }
    }
    tx.commit().expect("commit 15k rows");
    started.elapsed()
}

fn build_state(dir: &TempDir) -> (DesktopState, Duration) {
    let clip_dir = dir.path().join("clipboard");
    let db_path = clip_dir.join("clipboard.db");
    let seed_elapsed = seed_synthetic_db(&db_path);
    println!("Seeded {TOTAL_ROWS} rows in {:.1} ms", seed_elapsed.as_secs_f64() * 1000.0);

    let open_start = Instant::now();
    let backend = Arc::new(MemoryClipboardBackend::new());
    let config = ClipboardConfig::new(&clip_dir, "bench-mac");
    let clipboard =
        Arc::new(ClipboardService::new(config, backend).expect("open clipboard service"));
    let open_elapsed = open_start.elapsed();

    let mut engine = LauncherEngine::with_app_dirs(Vec::new(), None, FrecencyStore::new_in_memory());
    let apps: Vec<AppEntry> = (0..120)
        .map(|i| AppEntry {
            id: format!("app:com.example.app{i:03}"),
            name: format!("Sample Application {i:03}"),
            path: PathBuf::from(format!("/Applications/SampleApp{i:03}.app")),
            bundle_id: Some(format!("com.example.app{i:03}")),
            icon_source: None,
            keywords: vec!["utility".to_string(), "tool".to_string()],
        })
        .collect();
    engine.set_apps(apps);

    let settings_path = dir.path().join("settings.json");
    let state = DesktopState::new(engine, clipboard, AppSettings::default(), settings_path);
    (state, open_elapsed)
}

fn measure_search(state: &DesktopState, label: &str, query: &str, tab: PaletteTab) {
    for _ in 0..WARMUP_ITERS {
        let res = state.search_palette(query, tab, 50).expect("warmup search");
        black_box(res);
    }

    let mut samples = Vec::with_capacity(MEASURED_ITERS);
    let mut last_hits = 0usize;
    let mut last_total = 0usize;

    for _ in 0..MEASURED_ITERS {
        let t0 = Instant::now();
        let res = state.search_palette(query, tab, 50).expect("measured search");
        let elapsed = t0.elapsed();
        last_hits = res.items.len();
        last_total = res.total_count;
        black_box(&res);
        samples.push(elapsed);
    }

    samples.sort();
    let median_ms = samples[samples.len() / 2].as_secs_f64() * 1000.0;
    let p95_ms = samples[((samples.len() * 95) / 100).min(samples.len() - 1)].as_secs_f64() * 1000.0;
    let min_ms = samples[0].as_secs_f64() * 1000.0;
    println!(
        "{label:<42} | hits={last_hits:<3} total={last_total:<5} | min={min_ms:7.3} ms  median={median_ms:7.3} ms  p95={p95_ms:7.3} ms"
    );
}

fn main() {
    let dir = TempDir::new().expect("tempdir");
    let (state, open_elapsed) = build_state(&dir);
    println!(
        "ClipboardService::new (open + migration): {:.2} ms",
        open_elapsed.as_secs_f64() * 1000.0
    );
    println!("--- DesktopState::search_palette on {TOTAL_ROWS} SQLite rows ---");

    measure_search(
        &state,
        "clipboard: needle @ row #250",
        "needle-row-00250",
        PaletteTab::Clipboard,
    );
    measure_search(
        &state,
        "clipboard: needle @ row #5000",
        "needle-row-05000",
        PaletteTab::Clipboard,
    );
    measure_search(
        &state,
        "clipboard: needle @ row #12500 (>10k)",
        "needle-row-12500",
        PaletteTab::Clipboard,
    );
    measure_search(
        &state,
        "clipboard: common token 'kubernetes'",
        "kubernetes",
        PaletteTab::Clipboard,
    );
    measure_search(
        &state,
        "all tab: common token 'kubernetes'",
        "kubernetes",
        PaletteTab::All,
    );
    measure_search(
        &state,
        "clipboard: zero-hit query",
        "zzqxnonexistent99",
        PaletteTab::Clipboard,
    );

    // Benchmark prune_retention on a fresh 15,000-row DB.
    let prune_dir = TempDir::new().expect("prune tempdir");
    let prune_db = prune_dir.path().join("prune.db");
    let _ = seed_synthetic_db(&prune_db);
    let mut store = ClipboardStore::open(&prune_db).expect("open prune db");
    let t0 = Instant::now();
    let outcome = store
        .prune_retention(14_950, 0, 1_760_000_000_000)
        .expect("prune retention");
    let prune_ms = t0.elapsed().as_secs_f64() * 1000.0;
    println!(
        "store.prune_retention(15000 -> 14950)      | removed={:<4}       | elapsed={prune_ms:7.3} ms",
        outcome.removed_count
    );
}
