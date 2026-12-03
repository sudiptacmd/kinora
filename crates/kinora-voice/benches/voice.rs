//! CPU budget (docs/TOGETHER_V2.md section 10). Every iteration processes 1 s of audio, so the
//! reported time in ms divided by 1000 is the fraction of one core.
//! Budget: AEC/NS <= 8 %, Opus encode <= 4 %, 7 Opus decodes <= 5 %.

use std::sync::Arc;

use criterion::{Criterion, criterion_group, criterion_main};
use kinora_core::rt::{AudioPacket, MicMode, ParticipantId};
use kinora_voice::apm::{Apm, ApmConfig, NullApm, SonoraApm};
use kinora_voice::vad::{EarshotVad, EnergyVad};
use kinora_voice::{CapturePipeline, FRAME_10MS, Mixer, RopusCodec, VoiceCodec};

fn speechy(n: usize, seed: u64) -> Vec<f32> {
    let mut s = seed;
    let (mut a, mut b) = (0.0f32, 0.0f32);
    (0..n)
        .map(|i| {
            s = s
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let x = ((s >> 40) as f32 / (1u64 << 24) as f32) - 0.5;
            a += 0.3 * (x - a);
            b += 0.3 * (a - b);
            let env =
                (0.5 + 0.5 * (std::f32::consts::TAU * 3.0 * i as f32 / 48_000.0).sin()).powi(2);
            b * 3.0 * env
        })
        .collect()
}

fn capture_second(c: &mut CapturePipeline, mic: &[f32], reference: &[f32]) {
    for k in 0..100 {
        let r = k * FRAME_10MS..(k + 1) * FRAME_10MS;
        std::hint::black_box(c.process(
            &mic[r.clone()],
            &reference[r],
            k as i64 * 10_000,
            MicMode::OpenMic,
            false,
        ));
    }
}

fn bench(c: &mut Criterion) {
    let mic = speechy(48_000, 1);
    let reference = speechy(48_000, 2);
    let mut g = c.benchmark_group("per_second_of_audio");

    let mut full = CapturePipeline::new(
        &RopusCodec,
        Box::new(SonoraApm::new(ApmConfig::default())),
        Box::new(EarshotVad::new()),
        ParticipantId(1),
        24_000,
    )
    .unwrap();
    g.bench_function("capture_full_apm_vad_opus", |b| {
        b.iter(|| capture_second(&mut full, &mic, &reference))
    });

    let mut no_apm = CapturePipeline::new(
        &RopusCodec,
        Box::new(NullApm),
        Box::new(EnergyVad::default()),
        ParticipantId(1),
        24_000,
    )
    .unwrap();
    g.bench_function("capture_opus_encode_only", |b| {
        b.iter(|| capture_second(&mut no_apm, &mic, &reference))
    });

    let mut apm = SonoraApm::new(ApmConfig::default());
    g.bench_function("apm_aec_ns_agc_only", |b| {
        b.iter(|| {
            let mut f = mic[..FRAME_10MS].to_vec();
            for k in 0..100 {
                apm.process_render(&reference[k * FRAME_10MS..(k + 1) * FRAME_10MS]);
                apm.process_capture(&mut f);
            }
        })
    });

    // Seven active talkers: pre-encode 1 s each, then jitter + decode + mix.
    let codec: Arc<dyn VoiceCodec> = Arc::new(RopusCodec);
    let streams: Vec<Vec<AudioPacket>> = (1..=7u8)
        .map(|id| {
            let sig = speechy(48_000, 10 + u64::from(id));
            let mut enc = codec.new_encoder(24_000).unwrap();
            (0..50)
                .map(|k| {
                    let mut buf = vec![0u8; 200];
                    let n = enc.encode(&sig[k * 960..(k + 1) * 960], &mut buf).unwrap();
                    buf.truncate(n);
                    AudioPacket {
                        sender: ParticipantId(id),
                        seq: k as u16,
                        ts_20ms: k as u32,
                        flags: Default::default(),
                        opus: buf,
                    }
                })
                .collect()
        })
        .collect();
    g.bench_function("mix_7_talkers_decode_jitter", |b| {
        b.iter(|| {
            let mut m = Mixer::new(Arc::clone(&codec));
            let mut out = [0.0f32; FRAME_10MS];
            let mut ch = Vec::new();
            for t in 0..100i64 {
                let now = t * 10_000;
                if t % 2 == 0 {
                    for s in &streams {
                        m.push_packet(&s[(t / 2) as usize], now);
                    }
                }
                m.mix(now, &mut out, &mut ch);
            }
            std::hint::black_box(out[0])
        })
    });
    g.finish();
}

criterion_group!(benches, bench);
criterion_main!(benches);
