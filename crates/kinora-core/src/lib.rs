//! Kinora core: shared types, player commands/events, and the master clock.
//!
//! This crate is the contract between every other crate. It has no I/O and no FFI.
#![forbid(unsafe_code)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, Ordering};
use std::time::Duration;

pub mod clock;
pub use clock::MasterClock;

pub mod rt;

/// Microseconds since media start. Signed so that pre-roll/offsets are representable.
pub type Micros = i64;

pub fn micros(d: Duration) -> Micros {
    d.as_micros() as Micros
}

/// Pixel layout of a decoded video frame as handed to the renderer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum PixelFormat {
    /// Y plane + interleaved UV plane, 8-bit.
    Nv12,
    /// Y, U, V planes, 8-bit, 4:2:0.
    I420,
    /// Y plane + interleaved UV plane, 10-bit in 16-bit words (HDR-capable).
    P010,
    /// Packed 8-bit RGBA.
    Rgba8,
    /// Y, U, V planes, 4:2:0, with 10 bits in the low bits of little-endian words.
    I010,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum ColorSpace {
    #[default]
    Bt709,
    Bt601,
    Bt2020,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum ColorRange {
    #[default]
    Limited,
    Full,
}

/// One plane of a decoded frame.
#[derive(Debug, Clone)]
pub struct Plane {
    pub data: bytes::Bytes,
    /// Bytes per row (may exceed width * bytes-per-pixel).
    pub stride: u32,
}

/// One separately importable, read-only DMA-BUF video plane.
#[cfg(target_os = "linux")]
#[derive(Debug, Clone, Copy)]
pub struct DmaBufPlane<'a> {
    pub fd: std::os::fd::BorrowedFd<'a>,
    pub offset: u32,
    pub stride: u32,
    pub modifier: u64,
    pub fourcc: u32,
}

/// An exported decoder surface. Keep a reference until all GPU reads have finished.
#[cfg(target_os = "linux")]
pub trait DmaBufFrame: std::fmt::Debug + Send + Sync {
    fn drm_planes(&self) -> Option<[DmaBufPlane<'_>; 2]>;
    fn cpu_planes(&self) -> &[Plane];
    /// Ask the decoder to transfer future frames to system memory before sending them.
    fn disable_import(&self);
}

/// A decoded video frame. GPU surfaces can be transferred to system memory on demand.
#[derive(Debug, Clone)]
pub struct VideoFrame {
    pub pts: Micros,
    pub width: u32,
    pub height: u32,
    pub format: PixelFormat,
    pub color_space: ColorSpace,
    pub color_range: ColorRange,
    pub planes: Vec<Plane>,
    #[cfg(target_os = "linux")]
    pub dmabuf: Option<Arc<dyn DmaBufFrame>>,
}

impl VideoFrame {
    /// Get the CPU plane data, downloading a GPU surface on first access if necessary.
    pub fn cpu_planes(&self) -> &[Plane] {
        #[cfg(target_os = "linux")]
        if let Some(frame) = &self.dmabuf {
            return frame.cpu_planes();
        }
        &self.planes
    }
}

/// Interleaved f32 PCM, already resampled to the output device format.
#[derive(Debug, Clone)]
pub struct AudioChunk {
    pub pts: Micros,
    pub sample_rate: u32,
    pub channels: u16,
    pub samples: Vec<f32>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum TrackKind {
    Video,
    Audio,
    Subtitle,
}

/// One elementary stream of a container.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TrackInfo {
    /// Container stream index; this is the id used by `Command::SelectTrack` and
    /// `Pipeline::select_track`.
    pub id: u32,
    pub kind: TrackKind,
    pub codec: String,
    pub language: Option<String>,
    pub title: Option<String>,
    pub default: bool,
    /// "Forced" disposition flag (e.g. forced-narrative subtitles).
    pub forced: bool,
    /// Audio: channel count.
    pub channels: Option<u16>,
    /// Audio: sample rate in Hz.
    pub sample_rate: Option<u32>,
    /// Video: coded resolution.
    pub width: Option<u32>,
    pub height: Option<u32>,
}

impl TrackInfo {
    /// A track with only the mandatory fields set.
    pub fn new(id: u32, kind: TrackKind, codec: impl Into<String>) -> Self {
        Self {
            id,
            kind,
            codec: codec.into(),
            language: None,
            title: None,
            default: false,
            forced: false,
            channels: None,
            sample_rate: None,
            width: None,
            height: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Chapter {
    pub start: Micros,
    /// End of the chapter (start of the next one, or the media duration for the last).
    pub end: Micros,
    pub title: String,
}

#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct MediaInfo {
    pub title: Option<String>,
    pub duration: Option<Micros>,
    pub width: u32,
    pub height: u32,
    pub frame_rate: Option<f64>,
    pub tracks: Vec<TrackInfo>,
    pub chapters: Vec<Chapter>,
    pub seekable: bool,
}

/// A decoded straight-alpha RGBA8 image (screenshots, thumbnails, subtitle bitmaps).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RgbaImage {
    pub width: u32,
    pub height: u32,
    /// `width * height * 4` bytes, tightly packed, row-major.
    pub data: Vec<u8>,
}

/// One bitmap of a bitmap subtitle (PGS / VobSub / DVB), already converted from its palette.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubtitleRect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
    /// `w * h * 4` bytes, straight alpha.
    pub rgba: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubtitlePayload {
    /// Text cue. `is_ass == true`: the string is an ASS event in FFmpeg's packet layout
    /// `ReadOrder,Layer,Style,Name,MarginL,MarginR,MarginV,Effect,Text` (feed it to libass'
    /// `ass_process_chunk` together with the track header). SRT, WebVTT and mov_text are
    /// converted to this form by FFmpeg. `is_ass == false`: plain text.
    Text(String, bool),
    /// Bitmap cue positioned on a `canvas_w x canvas_h` canvas. An event with no rects clears
    /// the screen.
    Bitmap {
        rects: Vec<SubtitleRect>,
        canvas_w: u32,
        canvas_h: u32,
    },
}

/// A timed subtitle cue decoded from an embedded subtitle stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubtitleEvent {
    pub start: Micros,
    /// End time; `Micros::MAX` means "until the next event" (typical for PGS).
    pub end: Micros,
    pub payload: SubtitlePayload,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PlaybackState {
    #[default]
    Idle,
    Loading,
    Playing,
    Paused,
    Buffering,
    Ended,
    Error,
}

/// Commands the UI (or Watch Together) sends to the player engine.
#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    Open(String),
    Play,
    Pause,
    TogglePause,
    Stop,
    Seek { to: Micros, exact: bool },
    SeekRelative(Micros),
    FrameStep { forward: bool },
    SetRate(f64),
    SetVolume(f32),
    SetMuted(bool),
    SelectTrack { kind: TrackKind, id: Option<u32> },
}

/// Events the engine emits to the UI.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    Opened(MediaInfo),
    StateChanged(PlaybackState),
    /// Throttled position update (UI should also read `MasterClock` directly for smooth seekbar).
    Position(Micros),
    Buffered {
        until: Micros,
    },
    EndOfStream,
    Error(String),
}

/// Lock-free shared player settings readable from realtime threads.
#[derive(Debug)]
pub struct SharedAudioParams {
    volume_bits: AtomicU32,
    muted: AtomicBool,
    rate_bits: AtomicI64,
    audio_delay_us: AtomicI64,
}

/// Largest audio delay magnitude accepted by [`SharedAudioParams::set_audio_delay_us`].
pub const MAX_AUDIO_DELAY_US: Micros = 10_000_000;

impl Default for SharedAudioParams {
    fn default() -> Self {
        Self {
            volume_bits: AtomicU32::new(1.0f32.to_bits()),
            muted: AtomicBool::new(false),
            rate_bits: AtomicI64::new(1.0f64.to_bits() as i64),
            audio_delay_us: AtomicI64::new(0),
        }
    }
}

impl SharedAudioParams {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }
    pub fn volume(&self) -> f32 {
        f32::from_bits(self.volume_bits.load(Ordering::Relaxed))
    }
    pub fn set_volume(&self, v: f32) {
        self.volume_bits
            .store(v.clamp(0.0, 2.0).to_bits(), Ordering::Relaxed);
    }
    pub fn muted(&self) -> bool {
        self.muted.load(Ordering::Relaxed)
    }
    pub fn set_muted(&self, m: bool) {
        self.muted.store(m, Ordering::Relaxed);
    }
    pub fn rate(&self) -> f64 {
        f64::from_bits(self.rate_bits.load(Ordering::Relaxed) as u64)
    }
    pub fn set_rate(&self, r: f64) {
        self.rate_bits
            .store(r.clamp(0.25, 4.0).to_bits() as i64, Ordering::Relaxed);
    }
    /// Audio delay in media microseconds, `-10 s..=+10 s`. Positive = audio is heard later than
    /// the video (the master clock runs ahead of the audio by this much). Live-adjustable.
    pub fn audio_delay_us(&self) -> Micros {
        self.audio_delay_us.load(Ordering::Relaxed)
    }
    pub fn set_audio_delay_us(&self, us: Micros) {
        self.audio_delay_us.store(
            us.clamp(-MAX_AUDIO_DELAY_US, MAX_AUDIO_DELAY_US),
            Ordering::Relaxed,
        );
    }
}
