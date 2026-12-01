//! Kinora audio: cpal output, lock-free ring buffer, resampling and realtime-safe DSP.
//!
//! * [`AudioOutput`] opens the default device and returns an [`AudioProducer`] for the decode
//!   thread. Chunks must already match the device rate/channels ([`AudioOutput::sample_rate`],
//!   [`Resampler`], [`remap_channels`]).
//! * The cpal callback ([`OutputEngine::render`]) never allocates, locks, logs or makes
//!   syscalls. It applies volume/mute from [`kinora_core::SharedAudioParams`] with a ramp, runs
//!   the DSP chain ([`dsp`]) and re-anchors the [`kinora_core::MasterClock`] to the pts of the
//!   audio actually being played, compensated by the device output latency.
//! * The feeder converts audio for playback rate changes. Rate-tagged chunks keep the callback's
//!   clock in media time.
#![forbid(unsafe_code)]

pub mod dsp;
mod engine;
mod error;
mod output;
mod resample;

pub use engine::{
    AudioProducer, DEFAULT_BUFFER_MS, EngineHandle, OutputEngine, PushOutcome, Shared, engine_pair,
};
pub use error::{AudioError, Result};
pub use output::{AudioOutput, OutputOptions};
pub use resample::{Resampler, remap_channels};
