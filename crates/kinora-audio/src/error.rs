//! Error type for the audio crate.

use thiserror::Error;

#[derive(Debug, Error)]
pub enum AudioError {
    #[error("no default audio output device available")]
    NoDevice,
    #[error("audio device not found: {0}")]
    DeviceNotFound(String),
    #[error("no usable output configuration (f32, i16, u16 or i32) on the device")]
    NoUsableConfig,
    #[error("audio backend error: {0}")]
    Backend(#[from] cpal::Error),
    #[error(
        "chunk format {got_rate} Hz / {got_channels} ch does not match output {rate} Hz / {channels} ch"
    )]
    FormatMismatch {
        rate: u32,
        channels: u16,
        got_rate: u32,
        got_channels: u16,
    },
    #[error(
        "chunk has {samples} samples, which is not a whole number of {channels}-channel frames"
    )]
    PartialFrame { samples: usize, channels: u16 },
    #[error("chunk of {samples} samples exceeds the ring capacity of {capacity} samples")]
    ChunkTooLarge { samples: usize, capacity: usize },
    #[error("resampler error: {0}")]
    Resample(String),
    #[error("invalid argument: {0}")]
    InvalidArgument(&'static str),
}

pub type Result<T> = std::result::Result<T, AudioError>;
