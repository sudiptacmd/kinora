//! Kinora voice (Watch Together v2, wave W2): `docs/TOGETHER_V2.md` section 5.
//!
//! ```text
//! mic -> 48k mono -> 10 ms frames -> APM (HPF, AEC3 with the output tap as reference, NS, AGC2)
//!     -> VAD -> gate (open mic / voice activation / push-to-talk) -> Opus 20 ms -> AudioPacket
//! AudioPacket -> per-sender jitter buffer (reorder, adaptive delay, PLC/FEC) -> decode
//!     -> WSOLA play-out adaption -> per-participant gain mix -> kinora-audio aux ring
//! ```
//!
//! The pure building blocks ([`jitter`], [`mixer`], [`remote`], [`capture`], [`gate`], [`apm`],
//! [`codec`]) are deterministic and take explicit time, so they are tested without devices or
//! sleeps. [`RtVoiceEngine`] wires them to threads, a [`kinora_core::rt::MediaTransport`], a
//! [`MicBackend`] and an [`OutputBackend`] and implements [`kinora_core::rt::VoiceEngine`].
//!
//! Nothing is captured until the microphone is turned on; with the mic `Off` the capture thread is
//! blocked (0 % CPU) and the device is closed. `Muted` keeps the device open but discards frames
//! before any processing.
#![forbid(unsafe_code)]

pub mod apm;
pub mod backend;
pub mod capture;
pub mod codec;
mod engine;
pub mod fake;
pub mod gate;
pub mod jitter;
pub mod mic_test;
pub mod mixer;
pub mod remote;
pub mod speaking;
pub mod testing;
pub mod vad;

pub use apm::{Apm, ApmConfig, NoiseLevel, SonoraApm};
pub use backend::{
    CpalMicBackend, CpalOutputBackend, MicBackend, MicSource, OutputBackend, VoiceOutput,
};
pub use capture::{CapturePipeline, FrameInfo};
pub use codec::{CodecError, FrameDecoder, FrameEncoder, RopusCodec, VoiceCodec};
pub use engine::{RtVoiceEngine, VoiceConfig, VoiceStats};
pub use fake::{FakeMicBackend, FakeSignal};
pub use gate::MicGate;
pub use jitter::{JitterBuffer, JitterStats, Pull};
pub use mic_test::MicTest;
pub use mixer::Mixer;
pub use remote::RemoteVoice;
pub use speaking::SpeakingTracker;
pub use vad::{EarshotVad, EnergyVad, VadKind, VoiceDetector};

/// Samples per 10 ms frame at 48 kHz mono (the processing and mixing granularity).
pub const FRAME_10MS: usize = 480;
/// Samples per 20 ms Opus frame at 48 kHz mono.
pub const FRAME_20MS: usize = kinora_core::rt::consts::OPUS_FRAME_SAMPLES;
/// Internal sample rate of everything between capture and the device.
pub const RATE: u32 = kinora_core::rt::consts::OPUS_SAMPLE_RATE;
