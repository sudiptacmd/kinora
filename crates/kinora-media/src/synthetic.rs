//! Built-in test source: moving bar + frame-number blocks (NV12 1280x720@30) and a 440 Hz sine.
//!
//! Open with `synthetic://test`; an optional `?duration=<seconds>` query shortens/lengthens it.
//! The source is seekable and snaps every seek to a "keyframe" (every 2 s), like a real
//! codec would, so exact seeks exercise the pipeline's discard logic.

use std::sync::Arc;

use bytes::Bytes;
use kinora_core::{
    AudioChunk, Chapter, ColorRange, ColorSpace, MediaInfo, Micros, PixelFormat, Plane,
    SubtitleEvent, SubtitlePayload, TrackInfo, TrackKind, VideoFrame,
};

use crate::error::{MediaError, Result};
use crate::source::{
    AudioDecoder, AudioTarget, MediaSource, Packet, PacketPayload, StreamKind, SubtitleDecoder,
    TrackSwitch, VideoDecoder,
};

pub const WIDTH: u32 = 1280;
pub const HEIGHT: u32 = 720;
pub const FPS: u64 = 30;
pub const DEFAULT_DURATION: Micros = 60_000_000;
/// Samples (per channel) in one audio packet/chunk.
pub const AUDIO_CHUNK: u64 = 1024;
/// Distance between synthetic keyframes.
pub const GOP_FRAMES: u64 = 60;
pub const TONE_HZ: u64 = 440;
/// Tone of the second audio track (track id 2).
pub const TONE2_HZ: u64 = 880;
/// A subtitle cue starts every `CUE_PERIOD` and lasts `CUE_LEN`.
pub const CUE_PERIOD: Micros = 2_000_000;
pub const CUE_LEN: Micros = 1_500_000;
const ASS_HEADER: &str = "[Script Info]\nScriptType: v4.00+\nPlayResX: 1280\nPlayResY: 720\n";
const AMPLITUDE: f32 = 0.2;
const BAR_W: usize = 48;
const BLOCK: usize = 24;
const BAR_STEP: u64 = 8;

/// Timestamp of video frame `idx`.
pub fn frame_pts(idx: u64) -> Micros {
    (idx * 1_000_000 / FPS) as Micros
}

/// Timestamp of audio sample `n` at `rate`.
fn sample_pts(n: u64, rate: u32) -> Micros {
    (n * 1_000_000 / u64::from(rate)) as Micros
}

#[derive(Debug)]
pub struct SyntheticSource {
    info: MediaInfo,
    target: AudioTarget,
    duration: Micros,
    total_frames: u64,
    total_samples: u64,
    next_frame: u64,
    next_sample: u64,
    template: Arc<Template>,
    sel_audio: Option<u32>,
    sel_sub: Option<u32>,
    next_cue: u64,
}

impl SyntheticSource {
    /// 60 s source producing audio in `target` format.
    pub fn new(target: AudioTarget) -> Self {
        Self::with_duration(target, DEFAULT_DURATION)
    }

    pub fn with_duration(target: AudioTarget, duration: Micros) -> Self {
        let duration = duration.max(0);
        let info = MediaInfo {
            title: Some("Kinora synthetic test pattern".into()),
            duration: Some(duration),
            width: WIDTH,
            height: HEIGHT,
            frame_rate: Some(FPS as f64),
            tracks: vec![
                TrackInfo {
                    title: Some("Test pattern".into()),
                    default: true,
                    width: Some(WIDTH),
                    height: Some(HEIGHT),
                    ..TrackInfo::new(0, TrackKind::Video, "synthetic-nv12")
                },
                TrackInfo {
                    language: Some("und".into()),
                    title: Some("440 Hz".into()),
                    default: true,
                    channels: Some(target.channels),
                    sample_rate: Some(target.sample_rate),
                    ..TrackInfo::new(1, TrackKind::Audio, "synthetic-sine")
                },
                TrackInfo {
                    language: Some("und".into()),
                    title: Some("880 Hz".into()),
                    channels: Some(target.channels),
                    sample_rate: Some(target.sample_rate),
                    ..TrackInfo::new(2, TrackKind::Audio, "synthetic-sine")
                },
                TrackInfo {
                    language: Some("eng".into()),
                    title: Some("Synthetic cues".into()),
                    ..TrackInfo::new(3, TrackKind::Subtitle, "synthetic-ass")
                },
            ],
            chapters: (0..)
                .map(|i| i as Micros * 10_000_000)
                .take_while(|&t| t < duration)
                .enumerate()
                .map(|(i, start)| Chapter {
                    start,
                    end: (start + 10_000_000).min(duration),
                    title: format!("Chapter {}", i + 1),
                })
                .collect(),
            seekable: true,
        };
        Self {
            info,
            target,
            duration,
            total_frames: duration as u64 * FPS / 1_000_000,
            total_samples: duration as u64 * u64::from(target.sample_rate) / 1_000_000,
            next_frame: 0,
            next_sample: 0,
            template: Arc::new(Template::new()),
            sel_audio: Some(1),
            sel_sub: None,
            next_cue: 0,
        }
    }

    /// Parse a `synthetic://...` URI (`?duration=<seconds>` supported).
    pub fn from_uri(uri: &str, target: AudioTarget) -> Result<Self> {
        let rest = uri
            .strip_prefix("synthetic://")
            .ok_or_else(|| MediaError::Open(format!("not a synthetic uri: {uri}")))?;
        let mut duration = DEFAULT_DURATION;
        if let Some((_, query)) = rest.split_once('?') {
            for kv in query.split('&') {
                if let Some(v) = kv.strip_prefix("duration=") {
                    let secs: f64 = v
                        .parse()
                        .map_err(|_| MediaError::Open(format!("bad duration: {v}")))?;
                    if !(0.0..=86_400.0).contains(&secs) {
                        return Err(MediaError::Open(format!("duration out of range: {secs}")));
                    }
                    duration = (secs * 1e6) as Micros;
                }
            }
        }
        Ok(Self::with_duration(target, duration))
    }

    fn video_time(&self) -> Option<Micros> {
        (self.next_frame < self.total_frames).then(|| frame_pts(self.next_frame))
    }

    fn audio_time(&self) -> Option<Micros> {
        (self.sel_audio.is_some() && self.next_sample < self.total_samples)
            .then(|| sample_pts(self.next_sample, self.target.sample_rate))
    }

    fn sub_time(&self) -> Option<Micros> {
        let start = self.next_cue as Micros * CUE_PERIOD;
        (self.sel_sub.is_some() && start < self.duration).then_some(start)
    }
}

impl MediaSource for SyntheticSource {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn read_packet(&mut self) -> Result<Option<Packet>> {
        let (v, a, sub) = (self.video_time(), self.audio_time(), self.sub_time());
        if let Some(t) = sub
            && v.is_none_or(|v| t < v)
            && a.is_none_or(|a| t < a)
        {
            let n = self.next_cue;
            self.next_cue += 1;
            return Ok(Some(Packet {
                stream: StreamKind::Subtitle,
                pts: t,
                payload: PacketPayload::Raw(Bytes::copy_from_slice(&n.to_le_bytes())),
            }));
        }
        let take_video = match (v, a) {
            (None, None) => return Ok(None),
            (Some(_), None) => true,
            (None, Some(_)) => false,
            (Some(v), Some(a)) => v <= a,
        };
        if take_video {
            let pts = frame_pts(self.next_frame);
            self.next_frame += 1;
            Ok(Some(Packet {
                stream: StreamKind::Video,
                pts,
                payload: PacketPayload::Raw(Bytes::new()),
            }))
        } else {
            let start = self.next_sample;
            let count = AUDIO_CHUNK.min(self.total_samples - start);
            self.next_sample += count;
            let mut raw = Vec::with_capacity(12);
            raw.extend_from_slice(&start.to_le_bytes());
            raw.extend_from_slice(&(count as u32).to_le_bytes());
            let pts = sample_pts(start, self.target.sample_rate);
            Ok(Some(Packet {
                stream: StreamKind::Audio,
                pts,
                payload: PacketPayload::Raw(raw.into()),
            }))
        }
    }

    fn seek(&mut self, to: Micros, _exact: bool) -> Result<()> {
        let to = to.clamp(0, self.duration) as u64;
        let frame = (to * FPS / 1_000_000) / GOP_FRAMES * GOP_FRAMES;
        let key_us = frame_pts(frame) as u64;
        self.next_frame = frame.min(self.total_frames);
        self.next_sample =
            (key_us * u64::from(self.target.sample_rate) / 1_000_000).min(self.total_samples);
        self.next_cue = (to as Micros / CUE_PERIOD) as u64;
        Ok(())
    }

    fn video_decoder(&mut self) -> Result<Option<Box<dyn VideoDecoder>>> {
        Ok(Some(Box::new(SyntheticVideoDecoder {
            template: Arc::clone(&self.template),
        })))
    }

    fn audio_decoder(&mut self, target: AudioTarget) -> Result<Option<Box<dyn AudioDecoder>>> {
        // The synthetic generator can produce any rate/channel count directly.
        self.target = target;
        self.total_samples = self.duration as u64 * u64::from(target.sample_rate) / 1_000_000;
        Ok(Some(Box::new(SyntheticAudioDecoder {
            target,
            hz: TONE_HZ,
        })))
    }

    fn subtitle_decoder(&mut self) -> Result<Option<Box<dyn SubtitleDecoder>>> {
        Ok(self
            .sel_sub
            .map(|_| Box::new(SyntheticSubtitleDecoder) as Box<dyn SubtitleDecoder>))
    }

    fn select_track(&mut self, kind: TrackKind, index: Option<u32>) -> Result<TrackSwitch> {
        let valid = |i: u32| self.info.tracks.iter().any(|t| t.id == i && t.kind == kind);
        if let Some(i) = index
            && !valid(i)
        {
            return Err(MediaError::Unsupported(format!("no {kind:?} track {i}")));
        }
        Ok(match kind {
            TrackKind::Video => TrackSwitch::Video(match index {
                Some(_) => self.video_decoder()?,
                None => None,
            }),
            TrackKind::Audio => {
                self.sel_audio = index;
                TrackSwitch::Audio(index.map(|i| {
                    Box::new(SyntheticAudioDecoder {
                        target: self.target,
                        hz: if i == 2 { TONE2_HZ } else { TONE_HZ },
                    }) as Box<dyn AudioDecoder>
                }))
            }
            TrackKind::Subtitle => {
                self.sel_sub = index;
                TrackSwitch::Subtitle(
                    index.map(|_| Box::new(SyntheticSubtitleDecoder) as Box<dyn SubtitleDecoder>),
                )
            }
        })
    }

    fn selected_track(&self, kind: TrackKind) -> Option<u32> {
        match kind {
            TrackKind::Video => Some(0),
            TrackKind::Audio => self.sel_audio,
            TrackKind::Subtitle => self.sel_sub,
        }
    }
}

/// Pre-rendered static background, cloned and decorated per frame.
#[derive(Debug)]
struct Template {
    y: Vec<u8>,
    uv: Vec<u8>,
}

impl Template {
    fn new() -> Self {
        let (w, h) = (WIDTH as usize, HEIGHT as usize);
        let mut row = vec![0u8; w];
        for (x, p) in row.iter_mut().enumerate() {
            *p = (40 + x * 100 / w) as u8; // dark horizontal gradient
        }
        let mut y = Vec::with_capacity(w * h);
        for _ in 0..h {
            y.extend_from_slice(&row);
        }
        let mut uv = vec![128u8; w * h / 2];
        for (r, line) in uv.chunks_exact_mut(w).enumerate() {
            let tint = (96 + r * 64 / (h / 2)) as u8;
            for u in line.iter_mut().step_by(2) {
                *u = tint;
            }
        }
        Self { y, uv }
    }

    fn render(&self, idx: u64) -> VideoFrame {
        let (w, h) = (WIDTH as usize, HEIGHT as usize);
        let mut y = self.y.clone();
        let mut uv = self.uv.clone();

        // Moving bar (wraps around the right edge).
        let x0 = (idx * BAR_STEP % w as u64) as usize;
        for row in y.chunks_exact_mut(w).skip(BLOCK) {
            fill_wrapped(row, x0, BAR_W, 235);
        }
        for row in uv.chunks_exact_mut(w) {
            fill_wrapped_pairs(row, x0 / 2, BAR_W / 2, 90, 240);
        }

        // "Timecode": 16 blocks, MSB first, of the frame index.
        for bit in 0..16usize {
            let on = (idx >> (15 - bit)) & 1 == 1;
            let v = if on { 235 } else { 16 };
            for row in y.chunks_exact_mut(w).take(BLOCK) {
                row[bit * BLOCK..(bit + 1) * BLOCK].fill(v);
            }
        }
        debug_assert_eq!(y.len(), w * h);

        VideoFrame {
            #[cfg(target_os = "linux")]
            dmabuf: None,
            pts: frame_pts(idx),
            width: WIDTH,
            height: HEIGHT,
            format: PixelFormat::Nv12,
            color_space: ColorSpace::Bt709,
            color_range: ColorRange::Limited,
            planes: vec![
                Plane {
                    data: Bytes::from(y),
                    stride: WIDTH,
                },
                Plane {
                    data: Bytes::from(uv),
                    stride: WIDTH,
                },
            ],
        }
    }
}

fn fill_wrapped(row: &mut [u8], x0: usize, len: usize, v: u8) {
    let w = row.len();
    let end = (x0 + len).min(w);
    row[x0..end].fill(v);
    if x0 + len > w {
        row[..x0 + len - w].fill(v);
    }
}

/// `row` is interleaved UV pairs; positions/lengths are in chroma samples.
fn fill_wrapped_pairs(row: &mut [u8], c0: usize, len: usize, u: u8, v: u8) {
    let n = row.len() / 2;
    for i in 0..len {
        let c = (c0 + i) % n;
        row[c * 2] = u;
        row[c * 2 + 1] = v;
    }
}

/// Recover the frame index of a synthetic video packet.
fn index_from_pts(pts: Micros) -> u64 {
    ((pts as u64 * FPS + 500_000) / 1_000_000).min(u64::from(u16::MAX))
}

struct SyntheticVideoDecoder {
    template: Arc<Template>,
}

impl VideoDecoder for SyntheticVideoDecoder {
    fn decode(&mut self, packet: Packet, out: &mut Vec<VideoFrame>) -> Result<()> {
        out.push(self.template.render(index_from_pts(packet.pts)));
        Ok(())
    }
    fn flush(&mut self) {}
    fn drain(&mut self, _out: &mut Vec<VideoFrame>) -> Result<()> {
        Ok(())
    }
}

struct SyntheticAudioDecoder {
    target: AudioTarget,
    hz: u64,
}

struct SyntheticSubtitleDecoder;

impl SubtitleDecoder for SyntheticSubtitleDecoder {
    fn decode(&mut self, packet: Packet, out: &mut Vec<SubtitleEvent>) -> Result<()> {
        #[allow(irrefutable_let_patterns)] // refutable with the `ffmpeg` feature
        let PacketPayload::Raw(raw) = &packet.payload else {
            return Err(MediaError::Decode("unexpected packet payload".into()));
        };
        let n = u64::from_le_bytes(raw.as_ref().try_into().unwrap_or_default());
        out.push(SubtitleEvent {
            start: packet.pts,
            end: packet.pts + CUE_LEN,
            payload: SubtitlePayload::Text(format!("{n},0,Default,,0,0,0,,Cue {n}"), true),
        });
        Ok(())
    }
    fn flush(&mut self) {}
    fn header(&self) -> Option<String> {
        Some(ASS_HEADER.to_string())
    }
}

impl AudioDecoder for SyntheticAudioDecoder {
    fn decode(&mut self, packet: Packet, out: &mut Vec<AudioChunk>) -> Result<()> {
        #[allow(irrefutable_let_patterns)] // refutable with the `ffmpeg` feature
        let PacketPayload::Raw(raw) = &packet.payload else {
            return Err(MediaError::Decode("unexpected packet payload".into()));
        };
        let (Some(start), Some(count)) = (raw.get(..8), raw.get(8..12)) else {
            return Err(MediaError::Decode("short synthetic audio packet".into()));
        };
        let start = u64::from_le_bytes(start.try_into().unwrap_or_default());
        let count = u32::from_le_bytes(count.try_into().unwrap_or_default()) as u64;
        let rate = u64::from(self.target.sample_rate);
        let ch = usize::from(self.target.channels);
        let mut samples = Vec::with_capacity(count as usize * ch);
        for n in start..start + count {
            let cycle = ((n * self.hz) % rate) as f64 / rate as f64;
            let s = (cycle * std::f64::consts::TAU).sin() as f32 * AMPLITUDE;
            samples.extend(std::iter::repeat_n(s, ch));
        }
        out.push(AudioChunk {
            pts: sample_pts(start, self.target.sample_rate),
            sample_rate: self.target.sample_rate,
            channels: self.target.channels,
            samples,
        });
        Ok(())
    }
    fn flush(&mut self) {}
    fn drain(&mut self, _out: &mut Vec<AudioChunk>) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collect(src: &mut SyntheticSource) -> (Vec<VideoFrame>, Vec<AudioChunk>) {
        let mut vd = src.video_decoder().unwrap().unwrap();
        let mut ad = src.audio_decoder(src.target).unwrap().unwrap();
        let (mut v, mut a) = (vec![], vec![]);
        while let Some(p) = src.read_packet().unwrap() {
            match p.stream {
                StreamKind::Video => vd.decode(p, &mut v).unwrap(),
                StreamKind::Audio => ad.decode(p, &mut a).unwrap(),
                StreamKind::Subtitle => {}
            }
        }
        (v, a)
    }

    #[test]
    fn full_run_counts_and_monotonic_pts() {
        let mut src = SyntheticSource::with_duration(AudioTarget::default(), 2_000_000);
        let (v, a) = collect(&mut src);
        assert_eq!(v.len(), 60);
        assert!(v.windows(2).all(|w| w[0].pts < w[1].pts));
        assert_eq!(v[1].pts, 33_333);
        assert_eq!(v[0].planes.len(), 2);
        assert_eq!(v[0].planes[0].data.len(), 1280 * 720);
        assert_eq!(v[0].planes[1].data.len(), 1280 * 360);
        assert!(a.windows(2).all(|w| w[0].pts < w[1].pts));
        let total: usize = a.iter().map(|c| c.samples.len()).sum();
        assert_eq!(total, 2 * 48_000 * 2);
        assert!(a.iter().all(|c| c.channels == 2 && c.sample_rate == 48_000));
    }

    #[test]
    fn tone_is_440hz() {
        let mut src = SyntheticSource::with_duration(AudioTarget::default(), 1_000_000);
        let (_, a) = collect(&mut src);
        let mono: Vec<f32> = a
            .iter()
            .flat_map(|c| c.samples.chunks(2).map(|f| f[0]))
            .collect();
        let crossings = mono
            .windows(2)
            .filter(|w| w[0] <= 0.0 && w[1] > 0.0)
            .count();
        assert!((439..=441).contains(&crossings), "got {crossings}");
        assert!(mono.iter().all(|s| s.abs() <= AMPLITUDE + 1e-6));
    }

    #[test]
    fn packets_interleave_by_time() {
        let mut src = SyntheticSource::with_duration(AudioTarget::default(), 1_000_000);
        let mut last = 0;
        while let Some(p) = src.read_packet().unwrap() {
            assert!(p.pts >= last);
            last = p.pts;
        }
    }

    #[test]
    fn seek_snaps_to_keyframe() {
        let mut src = SyntheticSource::new(AudioTarget::default());
        src.seek(10_300_000, false).unwrap();
        let p = src.read_packet().unwrap().unwrap();
        assert_eq!(p.stream, StreamKind::Video);
        assert_eq!(p.pts, 10_000_000);
        src.seek(-5, true).unwrap();
        assert_eq!(src.read_packet().unwrap().unwrap().pts, 0);
        src.seek(999_000_000, false).unwrap();
        assert!(src.read_packet().unwrap().is_some() || src.next_frame == src.total_frames);
    }

    #[test]
    fn frames_differ_over_time_and_encode_index() {
        let t = Template::new();
        let (a, b) = (t.render(0), t.render(1));
        assert_ne!(a.planes[0].data, b.planes[0].data);
        // Block 15 (LSB) of frame 1 is on.
        assert_eq!(b.planes[0].data[15 * BLOCK + 1], 235);
        assert_eq!(a.planes[0].data[15 * BLOCK + 1], 16);
    }

    #[test]
    fn uri_parsing() {
        let s = SyntheticSource::from_uri("synthetic://test?duration=5", AudioTarget::default())
            .unwrap();
        assert_eq!(s.info().duration, Some(5_000_000));
        assert!(
            SyntheticSource::from_uri("synthetic://test?duration=abc", AudioTarget::default())
                .is_err()
        );
        assert_eq!(
            SyntheticSource::from_uri("synthetic://test", AudioTarget::default())
                .unwrap()
                .info()
                .duration,
            Some(DEFAULT_DURATION)
        );
    }
}
