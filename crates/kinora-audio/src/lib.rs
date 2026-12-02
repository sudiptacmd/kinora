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
#![forbid(unsafe_code)]

pub mod dsp;
mod engine;
mod error;
mod feeder;
mod output;
mod resample;
pub mod stretch;

pub use engine::{
    AudioProducer, DEFAULT_BUFFER_MS, EngineHandle, OutputEngine, PushOutcome, Shared, engine_pair,
};
pub use error::{AudioError, Result};
pub use output::{AudioOutput, OutputOptions};
pub use resample::{Resampler, remap_channels};
pub use feeder::StretchFeeder;
pub use stretch::{MediaSpan, TimeStretcher};
