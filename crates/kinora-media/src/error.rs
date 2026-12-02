//! Error type for the media layer.

/// Errors produced while opening, demuxing or decoding media.
///
/// Every variant renders to a human readable string suitable for
/// [`kinora_core::Event::Error`] (see [`MediaError::to_event`]).
#[derive(Debug, thiserror::Error)]
pub enum MediaError {
    #[error("The decoder stopped unexpectedly")]
    DecoderStopped,
    #[error("cannot open media: {0}")]
    Open(String),
    #[error("unsupported: {0}")]
    Unsupported(String),
    #[error("seek failed: {0}")]
    Seek(String),
    #[error("decode error: {0}")]
    Decode(String),
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    #[error("ffmpeg: {0}")]
    Ffmpeg(String),
}

impl MediaError {
    /// Convert into the event the UI understands.
    pub fn to_event(&self) -> kinora_core::Event {
        kinora_core::Event::Error(self.to_string())
    }
}

pub type Result<T> = std::result::Result<T, MediaError>;
