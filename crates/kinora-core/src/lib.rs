//! Kinora core: shared types, player commands/events, and the master clock.
//!
//! This crate is the contract between every other crate. It has no I/O and no FFI.
#![forbid(unsafe_code)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, Ordering};
use std::time::Duration;

pub mod clock;
pub use clock::MasterClock;

/// Microseconds since media start. Signed so that pre-roll/offsets are representable.
pub type Micros = i64;

pub fn micros(d: Duration) -> Micros {
    d.as_micros() as Micros
}

/// Pixel layout of a decoded video frame as handed to the renderer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PixelFormat {
    /// Y plane + interleaved UV plane, 8-bit.
    Nv12,
    /// Y, U, V planes, 8-bit, 4:2:0.
    I420,
    /// Y plane + interleaved UV plane, 10-bit in 16-bit words (HDR-capable).
    P010,
    /// Packed 8-bit RGBA.
    Rgba8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ColorSpace {
    #[default]
    Bt709,
    Bt601,
    Bt2020,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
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

/// A decoded video frame in system memory. (Zero-copy GPU frames come later.)
#[derive(Debug, Clone)]
pub struct VideoFrame {
    pub pts: Micros,
    pub width: u32,
    pub height: u32,
    pub format: PixelFormat,
    pub color_space: ColorSpace,
    pub color_range: ColorRange,
    pub planes: Vec<Plane>,
}

/// Interleaved f32 PCM, already resampled to the output device format.
#[derive(Debug, Clone)]
pub struct AudioChunk {
    pub pts: Micros,
    pub sample_rate: u32,
    pub channels: u16,
    pub samples: Vec<f32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrackKind {
    Video,
    Audio,
    Subtitle,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackInfo {
    pub id: u32,
    pub kind: TrackKind,
    pub codec: String,
    pub language: Option<String>,
    pub title: Option<String>,
    pub default: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Chapter {
    pub start: Micros,
    pub title: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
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
    Buffered { until: Micros },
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
        self.volume_bits.store(v.clamp(0.0, 2.0).to_bits(), Ordering::Relaxed);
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
        self.rate_bits.store(r.clamp(0.25, 4.0).to_bits() as i64, Ordering::Relaxed);
    }
    /// Audio delay in media microseconds, `-10 s..=+10 s`. Positive = audio is heard later than
    /// the video (the master clock runs ahead of the audio by this much). Live-adjustable.
    pub fn audio_delay_us(&self) -> Micros {
        self.audio_delay_us.load(Ordering::Relaxed)
    }
    pub fn set_audio_delay_us(&self, us: Micros) {
        self.audio_delay_us
            .store(us.clamp(-MAX_AUDIO_DELAY_US, MAX_AUDIO_DELAY_US), Ordering::Relaxed);
    }
}
