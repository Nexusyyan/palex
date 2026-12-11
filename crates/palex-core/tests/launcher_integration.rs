//! Integration tests exercising `palex-core` providers, persistence, and icon cache.

use std::fs::{self, File};
use std::path::Path;
use std::time::{Duration, UNIX_EPOCH};

use icns::{IconFamily, IconType, PixelFormat};
use image::{ImageFormat, Rgba, RgbaImage};
use palex_core::{
    CMD_CHECK_UPDATES, CMD_CLEAR_CLIPBOARD, CMD_QUIT, CMD_REFRESH_APPS, CMD_SEND_FILES,
    CMD_SETTINGS, CMD_TOGGLE_THEME, CoreError, FrecencyStore, IconCache, IconCacheConfig,
    LauncherEngine, MAX_ICON_EDGE_PX, ResultCategory, SearchFilter, evaluate_expression,
    fuzzy_score_text, scan_macos_app_bundles, scan_windows_app_entries,
};

fn build_multi_res_icns(path: &Path) {
    let mut family = IconFamily::new();
    for (size, icon_type, color) in [
        (32u32, IconType::RGBA32_32x32, [60u8, 120, 200, 255]),
        (64u32, IconType::RGBA32_64x64, [217u8, 119, 87, 255]),
        (256u32, IconType::RGBA32_256x256, [90u8, 160, 120, 255]),
    ] {
        let mut pixels = Vec::with_capacity((size * size * 4) as usize);
        for _ in 0..(size * size) {
            pixels.extend_from_slice(&color);
        }
        let img = icns::Image::from_data(PixelFormat::RGBA, size, size, pixels)
            .expect("create icns image");
        family
            .add_icon_with_type(&img, icon_type)
            .expect("add icon size");
    }
    let file = File::create(path).expect("create icns");
    family.write(file).expect("write multi-res icns");
}

#[test]
fn cjk_localized_bundle_matches_both_display_name_and_english_stem() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let apps_dir = tmp.path().join("Applications");
    let bundle = apps_dir.join("WeChat.app");
    let contents = bundle.join("Contents");
    let resources = contents.join("Resources");
    fs::create_dir_all(&resources).expect("dirs");

    let mut dict = plist::Dictionary::new();
    dict.insert(
        "CFBundleDisplayName".to_string(),
        plist::Value::String("\u{5FAE}\u{4FE1}".to_string()),
    );
    dict.insert(
        "CFBundleIdentifier".to_string(),
        plist::Value::String("com.tencent.xinWeChat".to_string()),
    );
    plist::Value::Dictionary(dict)
        .to_file_xml(contents.join("Info.plist"))
        .expect("plist");

    // Also include a bundle with empty display name and corrupt plist fallback.
    let broken_bundle = apps_dir.join("FallbackTool.app");
    fs::create_dir_all(broken_bundle.join("Contents")).expect("broken dirs");
    fs::write(
        broken_bundle.join("Contents").join("Info.plist"),
        b"not valid plist xml",
    )
    .expect("corrupt plist");

    let discovered = scan_macos_app_bundles(&[apps_dir]);
    assert_eq!(discovered.len(), 2);

    let mut engine = LauncherEngine::with_app_dirs(Vec::new(), None, FrecencyStore::new_in_memory());
    engine.set_apps(discovered);

    let now: i64 = 1_770_000_000_000;

    // Search in Simplified Chinese -> matches title with exact CJK highlight indices.
    let zh_hits = engine.search_at("\u{5FAE}\u{4FE1}", SearchFilter::Apps, 5, now);
    assert_eq!(zh_hits.len(), 1);
    assert_eq!(zh_hits[0].title, "\u{5FAE}\u{4FE1}");
    assert_eq!(zh_hits[0].match_indices, vec![0, 1]);

    // Search by English bundle stem keyword -> matches via keyword with empty title indices.
    let en_hits = engine.search_at("wechat", SearchFilter::Apps, 5, now);
    assert_eq!(en_hits.len(), 1);
    assert_eq!(en_hits[0].id, "app:com.tencent.xinWeChat");
    assert!(en_hits[0].match_indices.is_empty());

    // Fallback app with corrupt plist still indexed by folder stem.
    let fb_hits = engine.search_at("fallback", SearchFilter::Apps, 5, now);
    assert_eq!(fb_hits.len(), 1);
    assert_eq!(fb_hits[0].title, "FallbackTool");
    assert!(fb_hits[0].id.starts_with("app:path:"));
}

#[test]
fn icon_cache_handles_multi_res_icns_aspect_ratio_invalidation_and_corrupt_files() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let cache =
        IconCache::new(IconCacheConfig::new(tmp.path().join("cache"))).expect("create cache");

    // 1. Multi-resolution ICNS selects 64x64 directly and produces 64x64 PNG.
    let icns_path = tmp.path().join("Multi.icns");
    build_multi_res_icns(&icns_path);
    let cached_icns = cache
        .cache_icon_from_path(&icns_path)
        .expect("cache multi-res icns");
    let decoded_icns = image::open(&cached_icns).expect("decode cached icns png");
    assert_eq!(decoded_icns.width(), MAX_ICON_EDGE_PX);
    assert_eq!(decoded_icns.height(), MAX_ICON_EDGE_PX);
    // Verify it chose the 64x64 terracotta entry ([217, 119, 87, 255]) over 256x256.
    assert_eq!(
        decoded_icns.to_rgba8().get_pixel(0, 0),
        &Rgba([217, 119, 87, 255])
    );

    // 2. Non-square PNG preserves aspect ratio within 64px max edge.
    let rect_src = tmp.path().join("Wide.png");
    let rect_img = RgbaImage::from_pixel(128, 64, Rgba([10, 20, 30, 255]));
    rect_img
        .save_with_format(&rect_src, ImageFormat::Png)
        .expect("save wide png");
    let cached_rect = cache
        .cache_icon_from_path(&rect_src)
        .expect("cache wide png");
    let decoded_rect = image::open(&cached_rect).expect("decode wide");
    assert_eq!(decoded_rect.width(), 64);
    assert_eq!(decoded_rect.height(), 32);

    // 3. Smaller icon (32x32) is never upscaled.
    let small_src = tmp.path().join("Small.png");
    let small_img = RgbaImage::from_pixel(32, 32, Rgba([5, 6, 7, 255]));
    small_img
        .save_with_format(&small_src, ImageFormat::Png)
        .expect("save small png");
    let cached_small = cache
        .cache_icon_from_path(&small_src)
        .expect("cache small png");
    let decoded_small = image::open(&cached_small).expect("decode small");
    assert_eq!(decoded_small.width(), 32);
    assert_eq!(decoded_small.height(), 32);

    // 4. Modifying mtime invalidates cache key and creates a fresh cached file.
    File::options()
        .write(true)
        .open(&small_src)
        .expect("open small")
        .set_modified(UNIX_EPOCH + Duration::from_secs(1_800_000_000))
        .expect("update mtime");
    let cached_small_updated = cache
        .cache_icon_from_path(&small_src)
        .expect("cache after mtime bump");
    assert_ne!(cached_small, cached_small_updated);

    // 5. Corrupt .icns fails cleanly with CoreError::Icon without leaving temp files.
    let bad_icns = tmp.path().join("Corrupt.icns");
    fs::write(&bad_icns, b"not-an-icns-file").expect("write bad icns");
    let err = cache
        .cache_icon_from_path(&bad_icns)
        .expect_err("corrupt icns must fail");
    assert!(matches!(err, CoreError::Icon(_)));

    let cleared = cache.clear().expect("clear cache");
    assert!(cleared >= 3);
    assert_eq!(cache.stats().expect("stats").entry_count, 0);
}

#[test]
fn frecency_persists_across_engine_restarts() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let frecency_path = tmp.path().join("frecency.json");
    let now: i64 = 1_780_000_000_000;

    {
        let store = FrecencyStore::load_or_default(&frecency_path).expect("load");
        let mut engine = LauncherEngine::with_app_dirs(Vec::new(), None, store);
        for _ in 0..4 {
            engine.record_launch_at(CMD_QUIT, now).expect("save launch");
        }
    }

    let reloaded_store = FrecencyStore::load_or_default(&frecency_path).expect("reload");
    let engine = LauncherEngine::with_app_dirs(Vec::new(), None, reloaded_store);

    let results = engine.search_at("", SearchFilter::Commands, 10, now);
    assert_eq!(results.len(), 7);
    assert_eq!(results[0].command_id.as_deref(), Some(CMD_QUIT));
    assert!(results[0].score > 0);

    // Verify all 7 built-in commands are present.
    let ids: Vec<&str> = results
        .iter()
        .filter_map(|r| r.command_id.as_deref())
        .collect();
    for expected in [
        CMD_SETTINGS,
        CMD_REFRESH_APPS,
        CMD_CLEAR_CLIPBOARD,
        CMD_TOGGLE_THEME,
        CMD_SEND_FILES,
        CMD_CHECK_UPDATES,
        CMD_QUIT,
    ] {
        assert!(ids.contains(&expected), "missing command {expected}");
    }
}

#[test]
fn calculator_and_clipboard_fuzzy_helper_cover_edge_cases() {
    // Calculator edge cases.
    assert_eq!(
        evaluate_expression("--5 + 2").map(|c| c.formatted),
        Some("7".to_string())
    );
    assert_eq!(
        evaluate_expression("2 ^ 0").map(|c| c.formatted),
        Some("1".to_string())
    );
    assert_eq!(evaluate_expression("0 / 0"), None);
    assert_eq!(evaluate_expression("0 % 0"), None);
    assert_eq!(evaluate_expression("1Password"), None);
    assert_eq!(evaluate_expression("100%"), None);
    assert_eq!(evaluate_expression("2024"), None);
    assert!(
        evaluate_expression("10 ^ 20")
            .map(|c| c.formatted)
            .is_some_and(|s| s.contains('e'))
    );

    // Standalone fuzzy helper for src-tauri clipboard ranking.
    let clip_a = "https://github.com/Nexusyyan/palex";
    let clip_b = "grocery list: apples, pears, bananas";
    let hit_a = fuzzy_score_text("palex", clip_a).expect("should match URL");
    assert!(hit_a.0 > 0);
    assert_eq!(hit_a.1, vec![29, 30, 31, 32, 33]);
    assert!(fuzzy_score_text("palex", clip_b).is_none());

    // Limit = 0 always returns empty.
    let engine = LauncherEngine::with_app_dirs(Vec::new(), None, FrecencyStore::new_in_memory());
    assert!(engine.search("1 + 1", SearchFilter::All, 0).is_empty());
    let calc = engine.search("1 + 1", SearchFilter::All, 1);
    assert_eq!(calc.len(), 1);
    assert_eq!(calc[0].category, ResultCategory::Calculator);
}

#[test]
fn windows_start_menu_entries_rank_by_folder_keyword_and_cache_ico_icons() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let programs = tmp.path().join("Programs");
    let vs_dir = programs.join("Visual Studio");
    fs::create_dir_all(&vs_dir).expect("create start menu folder");

    fs::write(vs_dir.join("Blend.lnk"), b"mock-lnk").expect("write blend");
    fs::write(vs_dir.join("Uninstall Blend.lnk"), b"mock-lnk").expect("write uninstall");

    let discovered = scan_windows_app_entries(&[programs]);
    assert_eq!(discovered.len(), 1);
    assert_eq!(discovered[0].name, "Blend");
    assert!(discovered[0].icon_source.is_some());

    let mut engine = LauncherEngine::with_app_dirs(Vec::new(), None, FrecencyStore::new_in_memory());
    engine.set_apps(discovered);

    let hits = engine.search_at("visual studio", SearchFilter::Apps, 5, 1_780_000_000_000);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].title, "Blend");

    // End-to-end .ico caching into 64px PNG cache.
    let ico_path = tmp.path().join("App.ico");
    let ico_img = RgbaImage::from_pixel(96, 96, Rgba([60, 120, 200, 255]));
    ico_img
        .save_with_format(&ico_path, ImageFormat::Ico)
        .expect("save ico");

    let cache =
        IconCache::new(IconCacheConfig::new(tmp.path().join("ico-cache"))).expect("init cache");
    let cached = cache
        .cache_icon_from_path(&ico_path)
        .expect("cache ico icon");
    let decoded = image::open(&cached).expect("open cached png");
    assert_eq!(decoded.width(), MAX_ICON_EDGE_PX);
    assert_eq!(decoded.height(), MAX_ICON_EDGE_PX);
}
