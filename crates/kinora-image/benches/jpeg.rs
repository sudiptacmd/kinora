//! JPEG fast-path benchmarks on a generated 6000x4000 (24 MP) camera-style JPEG.

use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use kinora_image::{DecodeOptions, decode, image_info, quick_preview, synth};

fn bench(c: &mut Criterion) {
    let dir = std::env::temp_dir().join(format!("kinora-image-bench-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("photo_24mp.jpg");
    std::fs::write(&path, synth::camera_jpeg(6000, 4000, 6)).unwrap();

    let mut g = c.benchmark_group("jpeg_24mp");
    g.sample_size(10);
    g.bench_function("quick_preview", |b| {
        b.iter(|| black_box(quick_preview(&path)))
    });
    g.bench_function("image_info", |b| {
        b.iter(|| black_box(image_info(&path).unwrap()))
    });
    g.bench_function("decode_1920x1080", |b| {
        b.iter(|| black_box(decode(&path, &DecodeOptions::fit(1920, 1080)).unwrap()))
    });
    g.bench_function("decode_full", |b| {
        b.iter(|| black_box(decode(&path, &DecodeOptions::default()).unwrap()))
    });
    g.finish();

    let _ = std::fs::remove_dir_all(&dir);
}

criterion_group!(benches, bench);
criterion_main!(benches);
