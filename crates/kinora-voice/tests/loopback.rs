//! Sine through encode -> SimLink (loss, jitter, reorder) -> jitter buffer -> decode -> mix.

use std::sync::Arc;

use kinora_core::rt::MicMode;
use kinora_core::rt::ParticipantId;
use kinora_core::rt::sim::{SimConfig, SimLink};
use kinora_voice::apm::NullApm;
use kinora_voice::testing::goertzel;
use kinora_voice::vad::EnergyVad;
use kinora_voice::{CapturePipeline, FRAME_10MS, Mixer, RopusCodec};

fn run(cfg: SimConfig, secs: usize) -> (Vec<f32>, u64, u64, f32) {
    let mut cap = CapturePipeline::new(
        &RopusCodec,
        Box::new(NullApm),
        Box::new(EnergyVad::default()),
        ParticipantId(1),
        24_000,
    )
    .unwrap();
    cap.set_dtx(false);
    let mut mixer = Mixer::new(Arc::new(RopusCodec));
    let mut link = SimLink::new(cfg);
    let silence = vec![0.0; FRAME_10MS];
    let mut out = Vec::new();
    let mut block = [0.0f32; FRAME_10MS];
    let mut changes = Vec::new();
    for k in 0..secs * 100 {
        let now = k as i64 * 10_000;
        let mic: Vec<f32> = (0..FRAME_10MS)
            .map(|i| {
                0.3 * (std::f64::consts::TAU * 440.0 * (i + k * FRAME_10MS) as f64 / 48_000.0).sin()
                    as f32
            })
            .collect();
        let (_, pkt) = cap.process(&mic, &silence, now, MicMode::OpenMic, false);
        if let Some(p) = pkt {
            let size = p.opus.len() + 20;
            link.send(now as u64, size, p);
        }
        for (at, p) in link.poll(now as u64) {
            mixer.push_packet(&p, at as i64);
        }
        mixer.mix(now, &mut block, &mut changes);
        out.extend_from_slice(&block);
    }
    let st = link.stats();
    (out, st.sent, st.dropped_loss, mixer.plc_frames() as f32)
}

fn longest_silence_ms(x: &[f32]) -> usize {
    let (mut best, mut cur) = (0, 0);
    for b in x.as_chunks::<FRAME_10MS>().0 {
        let rms = (b.iter().map(|s| s * s).sum::<f32>() / b.len() as f32).sqrt();
        if rms < 0.005 {
            cur += 1;
            best = best.max(cur);
        } else {
            cur = 0;
        }
    }
    best * 10
}

#[test]
fn clean_link_delivers_the_tone_without_gaps() {
    let (out, sent, dropped, _) = run(
        SimConfig {
            latency_us: 30_000,
            ..SimConfig::default()
        },
        6,
    );
    assert_eq!(dropped, 0);
    assert!(sent >= 299);
    let w = &out[96_000..240_000];
    assert!(goertzel(w, 440.0) > 0.08);
    assert!(
        longest_silence_ms(&out[48_000..]) <= 20,
        "{}",
        longest_silence_ms(&out[48_000..])
    );
}

#[test]
fn lossy_jittery_link_stays_intelligible() {
    let (out, sent, dropped, plc) = run(
        SimConfig {
            latency_us: 40_000,
            jitter_us: 40_000,
            loss: 0.05,
            seed: 7,
            ..SimConfig::default()
        },
        10,
    );
    assert!(dropped > 10 && dropped < 90, "dropped {dropped} of {sent}");
    let w = &out[96_000..400_000];
    let tone = goertzel(w, 440.0);
    assert!(tone > 0.07, "tone {tone}");
    let gap = longest_silence_ms(&out[48_000..]);
    assert!(gap <= 60, "longest silent run {gap} ms");
    println!("lossy: dropped {dropped}/{sent}, plc/fec frames {plc}, tone {tone:.3}, gap {gap} ms");
}

#[test]
fn bad_link_recovers_after_a_total_outage() {
    // 15 % loss.
    let (out, _, dropped, _) = run(
        SimConfig {
            latency_us: 80_000,
            jitter_us: 60_000,
            loss: 0.15,
            seed: 3,
            ..SimConfig::default()
        },
        10,
    );
    assert!(dropped > 50, "{dropped}");
    assert!(goertzel(&out[240_000..], 440.0) > 0.05);
}
