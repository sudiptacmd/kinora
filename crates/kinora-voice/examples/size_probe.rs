//! Binary-size probe: links the whole voice stack (ropus, sonora, earshot, kinora-voice) with a
//! fake device. Compare against `size_baseline` (kinora-audio + cpal only) built with the same
//! release profile.

use std::sync::Arc;

use kinora_core::rt::{MicMode, MicState, VoiceEngine};
use kinora_voice::testing::{LoopTransport, SimOutput};
use kinora_voice::{FakeMicBackend, FakeSignal, RtVoiceEngine, VoiceConfig};

fn main() {
    let (t, _peer) = LoopTransport::pair();
    let e = RtVoiceEngine::new(
        t,
        Arc::new(FakeMicBackend::new(FakeSignal::Sine(440.0))),
        Arc::new(SimOutput::new(48_000, 2)),
        VoiceConfig::default(),
    )
    .unwrap();
    e.set_mic_mode(MicMode::OpenMic);
    let _ = e.start_capture();
    e.set_mic_state(MicState::Live);
    std::thread::sleep(std::time::Duration::from_millis(500));
    println!("{:?}", e.stats());
}
