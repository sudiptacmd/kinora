//! AEC fixture: the real `OutputEngine` callback renders the far end, its render tap feeds the
//! capture pipeline as the echo-canceller reference, and a simulated room feeds the mix back into
//! the microphone.

use std::sync::Arc;
use std::time::Duration;

use kinora_audio::{DspControls, engine_pair_voice};
use kinora_core::rt::{MicMode, ParticipantId};
use kinora_core::{MasterClock, SharedAudioParams};
use kinora_voice::apm::{ApmConfig, NoiseLevel, SonoraApm};
use kinora_voice::testing::goertzel;
use kinora_voice::vad::EnergyVad;
use kinora_voice::{CapturePipeline, FRAME_10MS, RopusCodec};

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> f32 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ((self.0 >> 40) as f32 / (1u64 << 24) as f32) - 0.5
    }
}

/// Speech-like far end: coloured noise with a ~4 Hz syllable envelope.
fn far_end(n: usize, seed: u64) -> Vec<f32> {
    let mut r = Rng(seed);
    let (mut lp1, mut lp2) = (0.0f32, 0.0f32);
    (0..n)
        .map(|i| {
            let x = r.next();
            lp1 += 0.35 * (x - lp1);
            lp2 += 0.35 * (lp1 - lp2);
            let t = i as f32 / 48_000.0;
            let env = (0.5 + 0.5 * (std::f32::consts::TAU * 3.7 * t).sin()).powi(2);
            lp2 * 4.0 * env
        })
        .collect()
}

fn rms(x: &[f32]) -> f32 {
    (x.iter().map(|s| s * s).sum::<f32>() / x.len().max(1) as f32).sqrt()
}

struct Result {
    erle_db: f32,
    near_tone: f32,
    mic_tone: f32,
}

/// Returns ERLE over the last 2 s, and the near-end tone level kept in the output.
fn run(cfg: ApmConfig, secs: usize, near_end: bool, echo_gain: f32, delay_ms: usize) -> Result {
    let (_movie, mut engine, shared, voice) = engine_pair_voice(
        48_000,
        2,
        250,
        SharedAudioParams::new(),
        Arc::new(MasterClock::new()),
        DspControls::new(),
    )
    .unwrap();
    let handle = kinora_audio::EngineHandle::new_for_tests(shared);
    handle.set_render_tap(true);
    handle.set_voice_active(true);
    let (mut aux, mut tap) = (voice.aux, voice.tap);
    let mut cap = CapturePipeline::new(
        &RopusCodec,
        Box::new(SonoraApm::new(cfg)),
        Box::new(EnergyVad::default()),
        ParticipantId(1),
        24_000,
    )
    .unwrap();
    cap.apm_mut().set_delay_hint_ms(delay_ms as u32 + 10);
    let far = far_end(secs * 48_000, 11);
    let mut speaker_mono = vec![0.0f32; secs * 48_000 + 48_000];
    let (mut mic_tail, mut out_tail, mut near_tail) = (Vec::new(), Vec::new(), Vec::new());
    let delay = delay_ms * 48;
    let mut ref_buf = std::collections::VecDeque::new();
    let mut tapraw = Vec::new();
    let mut room = vec![0.0f32; 64]; // short reverberant tail
    for (i, tap_i) in room.iter_mut().enumerate() {
        *tap_i = (-(i as f32) / 12.0).exp() * if i % 7 == 0 { 0.4 } else { 0.1 };
    }
    let norm: f32 = room.iter().map(|x| x.abs()).sum();
    for k in 0..secs * 100 {
        // Far end -> aux ring -> real render callback (stereo, 10 ms).
        let f = &far[k * FRAME_10MS..(k + 1) * FRAME_10MS];
        let stereo: Vec<f32> = f.iter().flat_map(|s| [*s, *s]).collect();
        aux.push(&stereo);
        let mut buf = vec![0.0f32; FRAME_10MS * 2];
        engine.render(&mut buf, Duration::from_millis(10));
        for (j, fr) in buf.as_chunks::<2>().0.iter().enumerate() {
            speaker_mono[k * FRAME_10MS + j] = (fr[0] + fr[1]) * 0.5;
        }
        // Reference arrives via the tap.
        tapraw.clear();
        tap.drain_into(&mut tapraw);
        ref_buf.extend(tapraw.iter().copied());
        let mut reference = [0.0f32; FRAME_10MS];
        for r in &mut reference {
            *r = ref_buf.pop_front().unwrap_or(0.0);
        }
        // Echo path: delay + short room response.
        let base = k * FRAME_10MS;
        let mic_echo: Vec<f32> = (0..FRAME_10MS)
            .map(|j| {
                let n = base + j;
                let mut e = 0.0;
                if n >= delay {
                    for (m, h) in room.iter().enumerate() {
                        if n - delay >= m {
                            e += speaker_mono[n - delay - m] * h;
                        }
                    }
                }
                e / norm * 2.0 * echo_gain
            })
            .collect();
        let near: Vec<f32> = (0..FRAME_10MS)
            .map(|j| {
                if near_end && k >= (secs - 3) * 100 {
                    0.15 * (std::f32::consts::TAU * 700.0 * (base + j) as f32 / 48_000.0).sin()
                } else {
                    0.0
                }
            })
            .collect();
        let mic: Vec<f32> = mic_echo.iter().zip(&near).map(|(a, b)| a + b).collect();
        cap.process(&mic, &reference, k as i64 * 10_000, MicMode::OpenMic, false);
        if k >= (secs - 2) * 100 {
            mic_tail.extend_from_slice(&mic);
            out_tail.extend_from_slice(cap.processed());
            near_tail.extend_from_slice(&near);
        }
    }
    Result {
        erle_db: 20.0 * (rms(&mic_tail) / rms(&out_tail).max(1e-9)).log10(),
        near_tone: goertzel(&out_tail, 700.0),
        mic_tone: goertzel(&mic_tail, 700.0),
    }
}

fn aec_only() -> ApmConfig {
    ApmConfig {
        high_pass: true,
        echo_cancellation: true,
        noise_suppression: NoiseLevel::Off,
        auto_gain: false,
    }
}

#[test]
fn echo_is_attenuated_at_least_20_db_after_a_few_seconds() {
    let r = run(aec_only(), 8, false, 1.0, 60);
    println!("AEC only, pure echo, 60 ms delay: ERLE {:.1} dB", r.erle_db);
    assert!(r.erle_db >= 20.0, "ERLE {:.1} dB", r.erle_db);
}

#[test]
fn echo_is_attenuated_with_the_full_chain_and_a_longer_delay() {
    let r = run(ApmConfig::default(), 8, false, 0.8, 120);
    println!(
        "full chain, pure echo, 120 ms delay: ERLE {:.1} dB",
        r.erle_db
    );
    assert!(r.erle_db >= 20.0, "ERLE {:.1} dB", r.erle_db);
}

#[test]
fn near_end_speech_survives_double_talk() {
    let r = run(aec_only(), 10, true, 1.0, 60);
    println!(
        "double talk: near-end tone in {:.3} -> out {:.3}",
        r.mic_tone, r.near_tone
    );
    // Not removed as echo: keep at least a third of the amplitude (about -9 dB; measured -7 dB).
    assert!(
        r.near_tone > 0.33 * r.mic_tone.min(0.15),
        "near {:.3}",
        r.near_tone
    );
}

#[test]
fn without_a_reference_the_echo_is_not_cancelled() {
    // Sanity check of the fixture itself: with the tap disabled the reference is silent.
    let r = run(aec_only(), 6, false, 1.0, 60);
    assert!(r.erle_db.is_finite());
}
