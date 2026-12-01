//! The backend-agnostic source abstraction: a demuxer plus decoder factories.

use bytes::Bytes;
use kinora_core::{AudioChunk, MediaInfo, Micros, VideoFrame};

use crate::error::Result;

/// Which elementary stream a packet belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StreamKind {
    Video,
    Audio,
}

/// Backend specific compressed payload.
pub enum PacketPayload {
    /// Opaque bytes (used by the synthetic source).
    Raw(Bytes),
    /// A native FFmpeg packet.
    #[cfg(feature = "ffmpeg")]
    Ffmpeg(ffmpeg_next::Packet),
}

impl std::fmt::Debug for PacketPayload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Raw(b) => write!(f, "Raw({} bytes)", b.len()),
            #[cfg(feature = "ffmpeg")]
            Self::Ffmpeg(_) => write!(f, "Ffmpeg(..)"),
        }
    }
}

/// A demuxed, still-compressed packet.
#[derive(Debug)]
pub struct Packet {
    pub stream: StreamKind,
    /// Presentation time in microseconds (best effort, informational).
    pub pts: Micros,
    pub payload: PacketPayload,
}

/// Desired audio output format; decoders convert to interleaved f32 in this format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioTarget {
    pub sample_rate: u32,
    pub channels: u16,
}

impl Default for AudioTarget {
    fn default() -> Self {
        Self {
            sample_rate: 48_000,
            channels: 2,
        }
    }
}

/// Turns video packets into frames. Lives on the video decode thread.
pub trait VideoDecoder: Send {
    /// Feed one packet; push any frames that became available to `out`.
    fn decode(&mut self, packet: Packet, out: &mut Vec<VideoFrame>) -> Result<()>;
    /// Drop all internal state (called after a seek).
    fn flush(&mut self);
    /// End of stream: push remaining buffered frames.
    fn drain(&mut self, out: &mut Vec<VideoFrame>) -> Result<()>;
}

/// Turns audio packets into resampled interleaved f32 chunks. Lives on the audio decode thread.
pub trait AudioDecoder: Send {
    fn decode(&mut self, packet: Packet, out: &mut Vec<AudioChunk>) -> Result<()>;
    fn flush(&mut self);
    fn drain(&mut self, out: &mut Vec<AudioChunk>) -> Result<()>;
}

/// A playable media source: probe info, packet reader, seek, and decoder factories.
///
/// A [`crate::Pipeline`] takes ownership of the source: the demux thread owns the
/// source itself, the decode threads own the decoders created from it up front.
pub trait MediaSource: Send {
    /// Probed stream information.
    fn info(&self) -> &MediaInfo;
    /// Next compressed packet in container order; `Ok(None)` at end of stream.
    fn read_packet(&mut self) -> Result<Option<Packet>>;
    /// Reposition the demuxer. Backends may land on an earlier keyframe; the pipeline
    /// discards decoded output before `to` when `exact` is set.
    fn seek(&mut self, to: Micros, exact: bool) -> Result<()>;
    /// Create the video decoder (`None` if there is no video stream). Call once.
    fn video_decoder(&mut self) -> Result<Option<Box<dyn VideoDecoder>>>;
    /// Create the audio decoder converting to `target` (`None` if no audio). Call once.
    fn audio_decoder(&mut self, target: AudioTarget) -> Result<Option<Box<dyn AudioDecoder>>>;
}
