use criterion::{BatchSize, Criterion, Throughput, criterion_group, criterion_main};
use kinora_audio::TimeStretcher;

const SR: u32 = 48_000;

fn stereo_tone(secs: f64) -> Vec<f32> {
    let frames = (secs * f64::from(SR)) as usize;
    let mut v = Vec::with_capacity(frames * 2);
    for i in 0..frames {
        let t = i as f64 / f64::from(SR);
        let s = 0.3 * (std::f64::consts::TAU * 220.0 * t).sin()
            + 0.2 * (std::f64::consts::TAU * 1760.0 * t).sin();
        v.push(s as f32);
        v.push((s * 0.8) as f32);
    }
    v
}

fn bench_stretch(c: &mut Criterion) {
    // 10 s of stereo 48 kHz audio per iteration; throughput is input frames, so
    // "x realtime" = elements/s / 48000.
    let input = stereo_tone(10.0);
    let mut g = c.benchmark_group("stretch_stereo_48k_10s");
    g.throughput(Throughput::Elements((input.len() / 2) as u64));
    for rate in [0.5, 1.0, 1.5, 2.0, 4.0] {
        g.bench_function(format!("rate_{rate}"), |b| {
            b.iter_batched(
                || {
                    let mut st = TimeStretcher::new(SR, 2);
                    st.set_rate(rate);
                    (st, Vec::with_capacity(input.len() * 4))
                },
                |(mut st, mut out)| {
                    for chunk in input.chunks(2 * 1024) {
                        st.process(chunk, &mut out);
                        out.clear();
                    }
                    (st, out)
                },
                BatchSize::LargeInput,
            );
        });
    }
    g.finish();
}

criterion_group!(benches, bench_stretch);
criterion_main!(benches);
