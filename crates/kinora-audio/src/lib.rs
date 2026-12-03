//! Kinora audio: cpal output, lock-free ring buffer, resampling and realtime-safe DSP.
//!
//! * [`AudioOutput`] opens the default device and returns an [`AudioProducer`] for the decode
//!   thread. Chunks must already match the device rate/channels ([`AudioOutput::sample_rate`],
//!   [`Resampler`], [`remap_channels`]).
//! * The cpal callback ([`OutputEngine::render`]) never allocates, locks, logs or makes
//!   syscalls. It applies volume/mute from [`kinora_core::SharedAudioParams`] with a ramp, runs
//!   the DSP chain ([`dsp`]) and re-anchors the [`kinora_core::MasterClock`] to the pts of the
//!   audio actually being played, compensated by the device output latency.
//! * [`StretchFeeder`] wraps the producer with a pitch-preserving WSOLA [`TimeStretcher`]
//!   (0.25x-4x) that runs on the feeder thread, never in the callback. Rate-tagged chunks keep
//!   the callback's clock in media time. Audio delay (+-10 s) is applied to that clock via
//!   [`kinora_core::SharedAudioParams::set_audio_delay_us`].
//! * Voice (Watch Together v2): [`VoiceIo`] gives the voice engine an **aux input** mixed into the
//!   callback next to the movie (own small ring, keeps playing while the movie is paused) and a
//!   **render tap** (final device mix, mono) used as the echo-cancellation reference.
//! * [`devices`] enumerates input/output devices and resolves a saved device id or name;
//!   [`OutputOptions::device`] selects the output device.
#![forbid(unsafe_code)]

pub mod devices;
pub mod dsp;
mod engine;
mod error;
mod feeder;
mod output;
mod resample;
pub mod stretch;

pub use dsp::DspControls;
pub use engine::{
    AUX_BUFFER_MS, AudioProducer, AuxProducer, DEFAULT_BUFFER_MS, EngineHandle, OutputEngine,
    PushOutcome, RenderTap, Shared, TAP_BUFFER_MS, VoiceIo, engine_pair, engine_pair_voice,
};
pub use error::{AudioError, Result};
pub use feeder::StretchFeeder;
pub use output::{AudioOutput, OutputOptions};
pub use resample::{Resampler, remap_channels};
pub use stretch::{MediaSpan, TimeStretcher};
