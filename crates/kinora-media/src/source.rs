//! The backend-agnostic source abstraction: a demuxer plus decoder factories.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use bytes::Bytes;
use crossbeam_channel::Sender;
use kinora_core::{AudioChunk, MediaInfo, Micros, SubtitleEvent, TrackKind, VideoFrame};

use crate::error::Result;
use crate::pipeline::PipelineEvent;

/// Which elementary stream a packet belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StreamKind {
    Video,
    Audio,
    Subtitle,
}

/// Payload exchanged with a decoder. Isolated sources use decoded data carried by the same queues.
pub enum PacketPayload {
    #[cfg(feature = "ffmpeg")]
    DecodedVideo(VideoFrame),
    #[cfg(feature = "ffmpeg")]
    DecodedAudio(AudioChunk),
    #[cfg(feature = "ffmpeg")]
    DecodedSubtitle(SubtitleEvent),
    /// Opaque bytes (used by the synthetic source).
    Raw(Bytes),
    /// A native FFmpeg packet.
    #[cfg(feature = "ffmpeg")]
    Ffmpeg(ffmpeg_next::Packet),
}

impl std::fmt::Debug for PacketPayload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            #[cfg(feature = "ffmpeg")]
            Self::DecodedVideo(_) => write!(f, "DecodedVideo(..)"),
            #[cfg(feature = "ffmpeg")]
            Self::DecodedAudio(_) => write!(f, "DecodedAudio(..)"),
            #[cfg(feature = "ffmpeg")]
            Self::DecodedSubtitle(_) => write!(f, "DecodedSubtitle(..)"),
            Self::Raw(b) => write!(f, "Raw({} bytes)", b.len()),
            #[cfg(feature = "ffmpeg")]
            Self::Ffmpeg(_) => write!(f, "Ffmpeg(..)"),
        }
    }
}

/// A demuxed packet or a decoded item from an isolated source.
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

/// Turns subtitle packets into timed cues. Lives on the subtitle decode thread.
pub trait SubtitleDecoder: Send {
    /// Feed one packet; push any cues that became available to `out`.
    fn decode(&mut self, packet: Packet, out: &mut Vec<SubtitleEvent>) -> Result<()>;
    /// Drop all internal state (called after a seek).
    fn flush(&mut self);
    /// Codec header (for ASS: the `[Script Info]` / `[V4+ Styles]` part), if any.
    fn header(&self) -> Option<String> {
        None
    }
}

/// Result of [`MediaSource::select_track`]: the decoder to install on the matching decode
/// thread (`None` inside means the stream is now disabled).
pub enum TrackSwitch {
    Video(Option<Box<dyn VideoDecoder>>),
    Audio(Option<Box<dyn AudioDecoder>>),
    Subtitle(Option<Box<dyn SubtitleDecoder>>),
}

impl std::fmt::Debug for TrackSwitch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (name, on) = match self {
            Self::Video(d) => ("Video", d.is_some()),
            Self::Audio(d) => ("Audio", d.is_some()),
            Self::Subtitle(d) => ("Subtitle", d.is_some()),
        };
        write!(f, "TrackSwitch::{name}(enabled: {on})")
    }
}

/// Cloneable handle that aborts blocking I/O inside a source from another thread.
///
/// * [`InterruptHandle::interrupt`] is permanent (used by `Pipeline::stop`): every current and
///   future blocking operation fails immediately.
/// * [`InterruptHandle::cancel_current`] aborts only the operation in flight (used when a seek
///   arrives while a network read is stalled); later operations proceed normally.
#[derive(Debug, Clone, Default)]
pub struct InterruptHandle {
    stop: Arc<AtomicBool>,
    cancel: Arc<AtomicU64>,
}

impl InterruptHandle {
    pub fn new() -> Self {
        Self::default()
    }
    /// Permanently abort all blocking I/O.
    pub fn interrupt(&self) {
        self.stop.store(true, Ordering::Release);
    }
    /// Abort the blocking operation currently in flight, if any.
    pub fn cancel_current(&self) {
        self.cancel.fetch_add(1, Ordering::AcqRel);
    }
    pub fn is_interrupted(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }
    /// Current cancel counter; an operation that started at epoch `e` is cancelled once the
    /// counter differs from `e`.
    pub fn cancel_epoch(&self) -> u64 {
        self.cancel.load(Ordering::Acquire)
    }
}

/// A playable media source: probe info, packet reader, seek, and decoder factories.
///
/// A [`crate::Pipeline`] takes ownership of the source: the demux thread owns the
/// source itself, the decode threads own the decoders created from it up front.
pub trait MediaSource: Send {
    /// Probed stream information.
    fn info(&self) -> &MediaInfo;
    /// Next backend-specific packet. Returns `Ok(None)` at end of stream.
    fn read_packet(&mut self) -> Result<Option<Packet>>;
    /// Reposition the demuxer. Backends may land on an earlier keyframe; the pipeline
    /// discards decoded output before `to` when `exact` is set.
    fn seek(&mut self, to: Micros, exact: bool) -> Result<()>;
    /// Create the video decoder (`None` if there is no video stream). Call once.
    fn video_decoder(&mut self) -> Result<Option<Box<dyn VideoDecoder>>>;
    /// Create the audio decoder converting to `target` (`None` if no audio). Call once.
    fn audio_decoder(&mut self, target: AudioTarget) -> Result<Option<Box<dyn AudioDecoder>>>;

    /// Create the decoder for the initially selected subtitle track (`None` = subtitles off or
    /// no subtitle track). Call once.
    fn subtitle_decoder(&mut self) -> Result<Option<Box<dyn SubtitleDecoder>>> {
        Ok(None)
    }

    /// Switch the demuxed stream of `kind` to track `index` (`None` disables the kind) and
    /// return the decoder for it. Packets of the old track are no longer produced afterwards.
    fn select_track(&mut self, kind: TrackKind, index: Option<u32>) -> Result<TrackSwitch> {
        let _ = (kind, index);
        Err(crate::error::MediaError::Unsupported(
            "track selection is not supported by this source".into(),
        ))
    }

    /// Currently selected track id of `kind`.
    fn selected_track(&self, kind: TrackKind) -> Option<u32> {
        let _ = kind;
        None
    }

    /// Handle used to abort blocking reads (network). `None` if reads never block for long.
    fn interrupt_handle(&self) -> Option<InterruptHandle> {
        None
    }

    /// Install the channel for out-of-band notifications such as `PipelineEvent::Buffering`.
    /// Called once by the pipeline before the first `read_packet`.
    fn set_event_sink(&mut self, sink: Sender<PipelineEvent>) {
        let _ = sink;
    }
}
