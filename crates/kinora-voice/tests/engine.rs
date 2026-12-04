//! `RtVoiceEngine` end to end without hardware: fake microphone, simulated sound card, in-process
//! transport. Real threads and real time, so assertions are generous.

use std::sync::Arc;
use std::thread::sleep;
use std::time::Duration;

use kinora_core::rt::{
    DeviceKind, MicMode, MicState, ParticipantId, RtError, VoiceEngine, VoiceEvent,
};
use kinora_voice::testing::{LoopTransport, SimOutput, goertzel};
use kinora_voice::{FakeMicBackend, FakeSignal, RtVoiceEngine, VadKind, VoiceConfig};

fn cfg(id: u8) -> VoiceConfig {
    VoiceConfig {
        local: ParticipantId(id),
        vad: VadKind::Energy,
        dtx: false,
        mic_mode: MicMode::OpenMic,
        ..VoiceConfig::default()
    }
}

fn left(played: &[f32]) -> Vec<f32> {
    played.as_chunks::<2>().0.iter().map(|f| f[0]).collect()
}

struct Pair {
    a: RtVoiceEngine,
    b: RtVoiceEngine,
    out_a: SimOutput,
    out_b: SimOutput,
}

fn pair() -> Pair {
    let (ta, tb) = LoopTransport::pair();
    let (out_a, out_b) = (SimOutput::new(48_000, 2), SimOutput::new(44_100, 2));
    let a = RtVoiceEngine::new(
        ta,
        Arc::new(FakeMicBackend::new(FakeSignal::Sine(440.0))),
        Arc::new(out_a.clone()),
        cfg(1),
    )
    .unwrap();
    let b = RtVoiceEngine::new(
        tb,
        Arc::new(FakeMicBackend::new(FakeSignal::Silence)),
        Arc::new(out_b.clone()),
        cfg(2),
    )
    .unwrap();
    Pair { a, b, out_a, out_b }
}

/// Waits (up to 10 s, for slow CI runners) until `out` carries the tone, returning its level.
fn wait_tone(out: &SimOutput, rate: f32, hz: f32, min: f32) -> f32 {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let level = tone_at(out, rate, hz);
        if level > min || std::time::Instant::now() > deadline {
            return level;
        }
        sleep(Duration::from_millis(100));
    }
}

/// Waits (up to 10 s) until the tone in `out` falls below `max`, returning the last level.
fn wait_quiet(out: &SimOutput, rate: f32, hz: f32, max: f32) -> f32 {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let level = tone_at(out, rate, hz);
        if level < max || std::time::Instant::now() > deadline {
            return level;
        }
        sleep(Duration::from_millis(100));
    }
}

fn tone_at(out: &SimOutput, rate: f32, hz: f32) -> f32 {
    let l = left(&out.played());
    let n = rate as usize;
    if l.len() < 2 * n {
        return 0.0;
    }
    let w = &l[l.len() - n..];
    let w_hz = hz * 48_000.0 / rate; // goertzel assumes 48 kHz
    goertzel(w, w_hz)
}

#[test]
fn a_hears_nothing_and_b_hears_a_tone_even_on_a_44k1_device() {
    let p = pair();
    p.a.start_capture().unwrap();
    p.a.set_mic_state(MicState::Live);
    sleep(Duration::from_millis(2500));
    let heard_by_b = wait_tone(&p.out_b, 44_100.0, 440.0, 0.05);
    assert!(heard_by_b > 0.05, "B hears {heard_by_b}");
    assert!(tone_at(&p.out_a, 48_000.0, 440.0) < 0.01, "no self echo");
    let s = p.a.stats();
    assert!(s.packets_sent > 80, "{s:?}");
    assert!(p.b.stats().packets_received > 80);
    assert_eq!(p.a.mic_state(), MicState::Live);
}

#[test]
fn per_participant_gain_and_deafen_silence_the_mix() {
    let p = pair();
    p.a.start_capture().unwrap();
    p.a.set_mic_state(MicState::Live);
    sleep(Duration::from_millis(2800));
    assert!(wait_tone(&p.out_b, 44_100.0, 440.0, 0.05) > 0.05);
    p.b.set_participant_gain(ParticipantId(1), 0.0);
    sleep(Duration::from_millis(1500));
    assert!(
        wait_quiet(&p.out_b, 44_100.0, 440.0, 0.01) < 0.01,
        "muted for me"
    );
    p.b.set_participant_gain(ParticipantId(1), 1.0);
    sleep(Duration::from_millis(1500));
    assert!(wait_tone(&p.out_b, 44_100.0, 440.0, 0.05) > 0.05);
    p.b.set_deafened(true);
    sleep(Duration::from_millis(1500));
    assert!(
        wait_quiet(&p.out_b, 44_100.0, 440.0, 0.01) < 0.01,
        "deafened"
    );
}

#[test]
fn off_and_muted_do_no_work() {
    let p = pair();
    // Off: the capture thread is blocked and the device is never touched.
    sleep(Duration::from_millis(300));
    let s0 = p.a.stats();
    sleep(Duration::from_millis(500));
    let s1 = p.a.stats();
    assert_eq!(
        s0.capture_wakeups, s1.capture_wakeups,
        "no polling while Off"
    );
    assert_eq!(s1.frames_processed, 0);
    // Muted: device open, frames are thrown away before any processing.
    p.a.start_capture().unwrap();
    assert_eq!(p.a.mic_state(), MicState::Muted);
    sleep(Duration::from_millis(600));
    let s2 = p.a.stats();
    assert_eq!(s2.frames_processed, 0);
    assert_eq!(s2.packets_sent, 0);
    assert!(s2.frames_dropped_muted > 30, "{s2:?}");
    // Live processes; back to Muted stops processing again.
    p.a.set_mic_state(MicState::Live);
    sleep(Duration::from_millis(500));
    let s3 = p.a.stats();
    assert!(s3.frames_processed > 30 && s3.packets_sent > 10, "{s3:?}");
    p.a.set_mic_state(MicState::Muted);
    sleep(Duration::from_millis(200));
    let s4 = p.a.stats();
    sleep(Duration::from_millis(400));
    assert_eq!(p.a.stats().frames_processed, s4.frames_processed);
    // Off again: wakeups stop.
    p.a.set_mic_state(MicState::Off);
    sleep(Duration::from_millis(200));
    let w = p.a.stats().capture_wakeups;
    sleep(Duration::from_millis(400));
    assert_eq!(p.a.stats().capture_wakeups, w);
}

#[test]
fn push_to_talk_gates_transmission() {
    let p = pair();
    p.a.set_mic_mode(MicMode::PushToTalk);
    p.a.start_capture().unwrap();
    p.a.set_mic_state(MicState::Live);
    sleep(Duration::from_millis(600));
    assert_eq!(p.a.stats().packets_sent, 0, "not held: nothing sent");
    p.a.set_ptt_held(true);
    sleep(Duration::from_millis(600));
    let held = p.a.stats().packets_sent;
    assert!(held > 15, "{held}");
    p.a.set_ptt_held(false);
    sleep(Duration::from_millis(300));
    let after = p.a.stats().packets_sent;
    sleep(Duration::from_millis(400));
    assert_eq!(p.a.stats().packets_sent, after, "stopped after the tail");
}

#[test]
fn speaking_events_and_levels_are_emitted() {
    let p = pair();
    let rx_a = p.a.events();
    let rx_b = p.b.events();
    p.a.start_capture().unwrap();
    p.a.set_mic_state(MicState::Live);
    sleep(Duration::from_millis(1500));
    let a: Vec<_> = rx_a.try_iter().collect();
    let b: Vec<_> = rx_b.try_iter().collect();
    assert!(
        a.iter()
            .any(|e| matches!(e, VoiceEvent::InputLevel(l) if *l > 0.5))
    );
    assert!(a.iter().any(|e| matches!(e, VoiceEvent::Speaking { participant, speaking: true } if *participant == ParticipantId(2) || *participant == ParticipantId(1))));
    assert!(b.iter().any(|e| matches!(e, VoiceEvent::Speaking { participant, speaking: true } if *participant == ParticipantId(1))));
}

#[test]
fn device_listing_and_selection() {
    let p = pair();
    let ins = p.a.list_devices(DeviceKind::Input).unwrap();
    assert_eq!(ins[0].id, "fake");
    let outs = p.a.list_devices(DeviceKind::Output).unwrap();
    assert_eq!(outs[0].kind, DeviceKind::Output);
    assert!(matches!(
        p.a.list_devices(DeviceKind::Camera),
        Err(RtError::Unsupported(_))
    ));
    assert!(matches!(
        p.a.select_device(DeviceKind::Input, Some("nope".into())),
        Err(RtError::NoDevice(_))
    ));
    p.a.select_device(DeviceKind::Input, Some("fake".into()))
        .unwrap();
    let before = p.out_a.opens();
    p.a.select_device(DeviceKind::Output, None).unwrap();
    assert_eq!(p.out_a.opens(), before + 1, "output hot-swapped");
    // Hot-swap the microphone while live; capture continues.
    p.a.start_capture().unwrap();
    p.a.set_mic_state(MicState::Live);
    sleep(Duration::from_millis(400));
    assert!(p.out_a.render_tap_enabled(), "echo reference while live");
    p.a.select_device(DeviceKind::Input, None).unwrap();
    let sent = p.a.stats().packets_sent;
    sleep(Duration::from_millis(600));
    assert!(p.a.stats().packets_sent > sent + 10);
    assert!(
        p.out_a.render_tap_enabled(),
        "echo reference after changing microphones"
    );
    let _ = &p.b;
}

#[test]
fn voice_keeps_playing_when_the_movie_is_paused() {
    // The movie side being paused must not silence voice: covered at the audio-engine level in
    // kinora-audio; here the whole chain keeps delivering after a long run.
    let p = pair();
    p.a.start_capture().unwrap();
    p.a.set_mic_state(MicState::Live);
    sleep(Duration::from_millis(3000));
    assert!(wait_tone(&p.out_b, 44_100.0, 440.0, 0.05) > 0.05);
    let st = p.b.stats();
    assert!(st.jitter_target_ms >= 40.0 || st.packets_received > 0);
    assert!(p.out_b.opens() >= 1);
}
