//! Baseline and post-optimization benchmark for clipboard image capture and thumbnail pipeline.

use std::hint::black_box;
use std::io::Cursor;
use std::time::Instant;

use image::{DynamicImage, ImageBuffer, ImageFormat, Rgba};
use palex_clipboard::BlobStore;
use tempfile::TempDir;

const ITERS: usize = 5;

fn make_screenshot_image(width: u32, height: u32) -> DynamicImage {
    let mut img = ImageBuffer::<Rgba<u8>, Vec<u8>>::new(width, height);
    for (x, y, px) in img.enumerate_pixels_mut() {
        let band = ((y / 48) % 5) as u8;
        let r = ((x * 255) / width.max(1)) as u8;
        let g = ((y * 255) / height.max(1)) as u8;
        let b = band.wrapping_mul(47).wrapping_add((x % 31) as u8);
        *px = Rgba([r, g, b, 255]);
    }
    DynamicImage::ImageRgba8(img)
}

fn make_noisy_image(width: u32, height: u32) -> DynamicImage {
    let mut img = ImageBuffer::<Rgba<u8>, Vec<u8>>::new(width, height);
    let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
    for (_, _, px) in img.enumerate_pixels_mut() {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
        let r = (state >> 56) as u8;
        let g = (state >> 48) as u8;
        let b = (state >> 40) as u8;
        *px = Rgba([r, g, b, 255]);
    }
    DynamicImage::ImageRgba8(img)
}

fn encode_image(img: &DynamicImage, format: ImageFormat) -> Vec<u8> {
    let mut out = Vec::new();
    img.write_to(&mut Cursor::new(&mut out), format)
        .expect("encode synthetic image");
    out
}

fn bench_op<F>(label: &str, mut op: F)
where
    F: FnMut() -> usize,
{
    // Warmup once.
    black_box(op());

    let mut samples = Vec::with_capacity(ITERS);
    let mut thumb_len = 0usize;
    for _ in 0..ITERS {
        let t0 = Instant::now();
        thumb_len = op();
        samples.push(t0.elapsed());
    }
    samples.sort();
    let min_ms = samples[0].as_secs_f64() * 1000.0;
    let median_ms = samples[samples.len() / 2].as_secs_f64() * 1000.0;
    println!(
        "{label:<46} | thumb={thumb_len:5} B | min={min_ms:7.2} ms  median={median_ms:7.2} ms"
    );
}

fn main() {
    let screenshot = make_screenshot_image(1920, 1080);
    let noisy = make_noisy_image(1280, 720);

    let tiff_1080p = encode_image(&screenshot, ImageFormat::Tiff);
    let png_1080p = encode_image(&screenshot, ImageFormat::Png);
    let tiff_noisy = encode_image(&noisy, ImageFormat::Tiff);
    let png_noisy = encode_image(&noisy, ImageFormat::Png);

    println!(
        "Synthetic inputs: tiff_1080p={} KB, png_1080p={} KB, tiff_noisy={} KB, png_noisy={} KB",
        tiff_1080p.len() / 1024,
        png_1080p.len() / 1024,
        tiff_noisy.len() / 1024,
        png_noisy.len() / 1024,
    );

    // 1. Legacy macOS double-decode path: TIFF -> decode -> PNG -> store_image_bytes (re-decodes PNG).
    bench_op("legacy_double_decode: tiff_1080p -> png -> store", || {
        let dir = TempDir::new().expect("tempdir");
        let store = BlobStore::open(dir.path()).expect("open");
        let decoded = image::load_from_memory_with_format(&tiff_1080p, ImageFormat::Tiff)
            .expect("decode tiff");
        let mut png = Vec::new();
        decoded
            .write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
            .expect("encode png");
        let asset = store
            .store_image_bytes(&png, Some("image/png"))
            .expect("store png");
        black_box(asset.thumb_bytes_len)
    });

    // 2. Direct single-decode TIFF -> BlobStore::store_image_bytes.
    bench_op("direct_store: tiff_1080p -> store_image_bytes", || {
        let dir = TempDir::new().expect("tempdir");
        let store = BlobStore::open(dir.path()).expect("open");
        let asset = store
            .store_image_bytes(&tiff_1080p, Some("image/tiff"))
            .expect("store tiff");
        black_box(asset.thumb_bytes_len)
    });

    // 3. Direct PNG 1080p -> BlobStore::store_image_bytes.
    bench_op("direct_store: png_1080p -> store_image_bytes", || {
        let dir = TempDir::new().expect("tempdir");
        let store = BlobStore::open(dir.path()).expect("open");
        let asset = store
            .store_image_bytes(&png_1080p, Some("image/png"))
            .expect("store png");
        black_box(asset.thumb_bytes_len)
    });

    // 4. High-entropy noisy 720p PNG (stresses thumbnail sizing loop).
    bench_op("direct_store: png_noisy_720p -> thumb", || {
        let dir = TempDir::new().expect("tempdir");
        let store = BlobStore::open(dir.path()).expect("open");
        let asset = store
            .store_image_bytes(&png_noisy, Some("image/png"))
            .expect("store noisy png");
        black_box(asset.thumb_bytes_len)
    });

    // 5. High-entropy noisy 720p TIFF (single decode + thumbnail sizing).
    bench_op("direct_store: tiff_noisy_720p -> thumb", || {
        let dir = TempDir::new().expect("tempdir");
        let store = BlobStore::open(dir.path()).expect("open");
        let asset = store
            .store_image_bytes(&tiff_noisy, Some("image/tiff"))
            .expect("store noisy tiff");
        black_box(asset.thumb_bytes_len)
    });
}
