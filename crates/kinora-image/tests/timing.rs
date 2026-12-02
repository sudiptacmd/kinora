//! Quick wall-clock timing check. Run with:
//! `cargo test --release -p kinora-image --test timing -- --ignored --nocapture`

use std::time::{Duration, Instant};

use kinora_image::{
    CacheConfig, DecodeOptions, PhotoCache, decode, image_info, quick_preview, synth,
};

fn best_of<T>(n: usize, mut f: impl FnMut() -> T) -> (f64, T) {
    let mut best = f64::MAX;
    let mut last = None;
    for _ in 0..n {
        let t = Instant::now();
        let v = f();
        best = best.min(t.elapsed().as_secs_f64() * 1000.0);
        last = Some(v);
    }
    (best, last.unwrap())
}

#[test]
#[ignore = "timing; run in release with --ignored --nocapture"]
fn jpeg_24mp_timings() {
    let dir = std::env::temp_dir().join(format!("kinora-image-timing-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("photo.jpg");
    let t = Instant::now();
    let bytes = synth::camera_jpeg(6000, 4000, 6);
    println!(
        "generated 6000x4000 JPEG ({} KiB) in {:?}",
        bytes.len() / 1024,
        t.elapsed()
    );
    std::fs::write(&path, &bytes).unwrap();

    let (ms, p) = best_of(20, || quick_preview(&path));
    let p = p.expect("thumbnail");
    println!(
        "quick_preview:        {ms:8.3} ms  -> {}x{}",
        p.width, p.height
    );
    assert!(ms < 15.0);

    let (ms, i) = best_of(20, || image_info(&path).unwrap());
    println!(
        "image_info:           {ms:8.3} ms  -> {}x{} {:?}",
        i.width, i.height, i.format
    );

    let (ms, img) = best_of(5, || {
        decode(&path, &DecodeOptions::fit(1920, 1080)).unwrap()
    });
    println!(
        "decode fit 1920x1080: {ms:8.3} ms  -> {}x{}",
        img.width, img.height
    );

    let (ms, img) = best_of(3, || decode(&path, &DecodeOptions::default()).unwrap());
    println!(
        "decode full:          {ms:8.3} ms  -> {}x{}",
        img.width, img.height
    );

    let neighbours = [dir.join("previous.jpg"), path, dir.join("next.jpg")];
    for index in [0, 2] {
        std::fs::write(&neighbours[index], &bytes).unwrap();
    }
    let cache = PhotoCache::new(CacheConfig {
        max_bytes: 64 << 20,
        threads: 2,
    });
    let fit = Some((1920, 1080));
    cache.prefetch_neighbours(&neighbours, 1, 2, fit, cache.generation());
    let deadline = Instant::now() + Duration::from_secs(15);
    while cache.stats().entries < 2 {
        assert!(Instant::now() < deadline, "neighbour prefetch timed out");
        std::thread::sleep(Duration::from_millis(5));
    }
    for (index, label) in [(2, "next"), (0, "previous")] {
        let (ms, _) = best_of(20, || {
            let generation = cache.advance_generation();
            cache
                .request(&neighbours[index], fit, generation)
                .expect("prefetch hit")
        });
        println!("prefetched {label:8}   {ms:8.3} ms");
        assert!(ms < 16.0);
    }
    drop(cache);

    let _ = std::fs::remove_dir_all(&dir);
}
