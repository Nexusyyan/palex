//! Baseline and post-optimization benchmark for IconCache cold-start write enforcement (200 icons).

use std::hint::black_box;
use std::time::Instant;

use palex_core::{IconCache, IconCacheConfig};
use tempfile::TempDir;

const ICON_COUNT: usize = 200;
const RUNS: usize = 5;

fn make_rgba_icon(seed: usize) -> Vec<u8> {
    let w = 64usize;
    let h = 64usize;
    let mut buf = vec![0u8; w * h * 4];
    let r = ((seed * 37) % 256) as u8;
    let g = ((seed * 73) % 256) as u8;
    let b = ((seed * 131) % 256) as u8;
    for chunk in buf.as_chunks_mut::<4>().0 {
        chunk[0] = r;
        chunk[1] = g;
        chunk[2] = b;
        chunk[3] = 255;
    }
    buf
}

fn bench_cold_start(label: &str, max_entries: usize) {
    let icons: Vec<Vec<u8>> = (0..ICON_COUNT).map(make_rgba_icon).collect();

    let mut samples = Vec::with_capacity(RUNS);
    for _ in 0..RUNS {
        let dir = TempDir::new().expect("tempdir");
        let mut cfg = IconCacheConfig::new(dir.path().join("icons"));
        cfg.max_entries = max_entries;
        let cache = IconCache::new(cfg).expect("open icon cache");

        let t0 = Instant::now();
        for (idx, rgba) in icons.iter().enumerate() {
            let key_seed = format!("app-icon-{idx:04}");
            let path = cache
                .cache_rgba_icon(&key_seed, 64, 64, rgba)
                .expect("cache rgba icon");
            black_box(path);
        }
        samples.push(t0.elapsed());
    }

    samples.sort();
    let min_ms = samples[0].as_secs_f64() * 1000.0;
    let median_ms = samples[samples.len() / 2].as_secs_f64() * 1000.0;
    let per_icon_us = (median_ms * 1000.0) / (ICON_COUNT as f64);
    println!(
        "{label:<46} | min={min_ms:7.2} ms  median={median_ms:7.2} ms  ({per_icon_us:6.1} us/icon)"
    );
}

fn main() {
    println!("--- IconCache cold-start write benchmark ({ICON_COUNT} x 64x64 RGBA icons) ---");
    bench_cold_start("cold_start_200_icons (max_entries=512)", 512);
    bench_cold_start("cold_start_200_icons_evict (max_entries=128)", 128);
}
