//! FFmpeg backend (cargo feature `ffmpeg`).
//!
//! * [`FfmpegSource::open`] opens a path/URL; [`FfmpegSource::from_reader`] opens any
//!   `Read + Seek + Send` reader through ffmpeg-next's safe custom-AVIO wrapper (`StreamIo`) so
//!   Watch Together can stream from a sparse block cache.
//! * Video decoding uses frame threading with automatic thread count and tries hardware
//!   decode first (see [`hw`]); frames are delivered as NV12 / I420 / P010 and anything else is
//!   converted with swscale.
//! * Audio is resampled with swresample to interleaved f32 in the caller's target format.

mod hw;

use std::io::{Read, Seek};
use std::sync::OnceLock;

use bytes::Bytes;
use ffmpeg_next::{
    self as ffmpeg, ChannelLayout, Rational, codec, color, format, frame, media,
    software::{resampling, scaling},
};
use kinora_core::{
    AudioChunk, Chapter, ColorRange, ColorSpace, MediaInfo, Micros, PixelFormat, Plane, TrackInfo,
    TrackKind, VideoFrame,
};

use crate::error::{MediaError, Result};
use crate::kind::{UriKind, classify_uri};
use crate::source::{
    AudioDecoder, AudioTarget, MediaSource, Packet, PacketPayload, StreamKind, VideoDecoder,
};

fn ff(e: ffmpeg::Error) -> MediaError {
    MediaError::Ffmpeg(e.to_string())
}

fn init() -> Result<()> {
    static INIT: OnceLock<std::result::Result<(), ffmpeg::Error>> = OnceLock::new();
    INIT.get_or_init(|| {
        ffmpeg::init()?;
        ffmpeg::log::set_level(ffmpeg::log::Level::Error);
        Ok(())
    })
    .map_err(ff)
}

/// Convert a timestamp in `tb` units to microseconds.
fn to_micros(ts: i64, tb: Rational) -> Micros {
    let den = i128::from(tb.denominator());
    if den == 0 {
        return 0;
    }
    (i128::from(ts) * i128::from(tb.numerator()) * 1_000_000 / den) as Micros
}

struct StreamSel {
    index: usize,
    params: codec::Parameters,
    time_base: Rational,
}

/// A demuxer + decoder factory backed by libavformat/libavcodec.
pub struct FfmpegSource {
    // Declared first so the format context is closed before anything else it may reference.
    input: format::context::Input,
    info: MediaInfo,
    video: Option<StreamSel>,
    audio: Option<StreamSel>,
    /// Container start time in µs; subtracted so playback starts at 0.
    start_offset: Micros,
    hw_decode: bool,
}

impl std::fmt::Debug for FfmpegSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FfmpegSource")
            .field("info", &self.info)
            .finish_non_exhaustive()
    }
}

impl FfmpegSource {
    /// Open a local path, `file://` URL or network URL.
    pub fn open(uri: &str) -> Result<Self> {
        init()?;
        let input = match classify_uri(uri) {
            UriKind::File(p) => format::input(&p),
            _ => format::input(uri),
        }
        .map_err(|e| MediaError::Open(format!("{uri}: {e}")))?;
        Self::from_input(input)
    }

    /// Open from an arbitrary seekable reader (Watch Together block cache, in-memory data, ...).
    /// `name_hint` (e.g. `"movie.mkv"`) helps format probing.
    pub fn from_reader<R: Read + Seek + Send + 'static>(
        reader: R,
        name_hint: Option<&str>,
    ) -> Result<Self> {
        init()?;
        let io = format::context::StreamIo::from_read_seek(reader).map_err(ff)?;
        let input = format::input_from_stream(io, name_hint, None)
            .map_err(|e| MediaError::Open(e.to_string()))?;
        Self::from_input(input)
    }

    /// Enable/disable the hardware decode attempt (default on).
    pub fn set_hw_decode(&mut self, on: bool) {
        self.hw_decode = on;
    }

    fn from_input(input: format::context::Input) -> Result<Self> {
        let mut tracks = Vec::new();
        for s in input.streams() {
            let params = s.parameters();
            let kind = match params.medium() {
                media::Type::Video => TrackKind::Video,
                media::Type::Audio => TrackKind::Audio,
                media::Type::Subtitle => TrackKind::Subtitle,
                _ => continue,
            };
            let md = s.metadata();
            tracks.push(TrackInfo {
                id: s.index() as u32,
                kind,
                codec: params.id().name().to_string(),
                language: md.get("language").map(str::to_string),
                title: md.get("title").map(str::to_string),
                default: s
                    .disposition()
                    .contains(format::stream::Disposition::DEFAULT),
            });
        }

        let pick = |kind: media::Type| {
            input.streams().best(kind).map(|s| StreamSel {
                index: s.index(),
                params: s.parameters(),
                time_base: s.time_base(),
            })
        };
        let video = pick(media::Type::Video);
        let audio = pick(media::Type::Audio);

        let (mut width, mut height, mut frame_rate) = (0, 0, None);
        if let Some(v) = &video {
            // SAFETY: `params` owns a valid AVCodecParameters for as long as `v` lives.
            let p = unsafe { v.params.as_ptr() };
            // SAFETY: `p` is non-null (see above) and only plain integers are read.
            (width, height) = unsafe { ((*p).width.max(0) as u32, (*p).height.max(0) as u32) };
            if let Some(s) = input.stream(v.index) {
                let r = s.avg_frame_rate();
                if r.numerator() > 0 && r.denominator() > 0 {
                    frame_rate = Some(f64::from(r.numerator()) / f64::from(r.denominator()));
                }
            }
        }

        // SAFETY: the format context is valid for the lifetime of `input`; plain integer read.
        let start_time = unsafe { (*input.as_ptr()).start_time };
        let start_offset = if start_time == i64::MIN {
            0
        } else {
            start_time
        };

        let duration = input.duration();
        let chapters = input
            .chapters()
            .map(|c| Chapter {
                start: to_micros(c.start(), c.time_base()) - start_offset,
                title: c.metadata().get("title").unwrap_or_default().to_string(),
            })
            .collect();

        let info = MediaInfo {
            title: input.metadata().get("title").map(str::to_string),
            duration: (duration > 0).then_some(duration),
            width,
            height,
            frame_rate,
            tracks,
            chapters,
            seekable: duration > 0,
        };
        Ok(Self {
            input,
            info,
            video,
            audio,
            start_offset,
            hw_decode: true,
        })
    }

    fn kind_of(&self, index: usize) -> Option<(StreamKind, Rational)> {
        if let Some(v) = self.video.as_ref().filter(|v| v.index == index) {
            return Some((StreamKind::Video, v.time_base));
        }
        self.audio
            .as_ref()
            .filter(|a| a.index == index)
            .map(|a| (StreamKind::Audio, a.time_base))
    }
}

impl MediaSource for FfmpegSource {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn read_packet(&mut self) -> Result<Option<Packet>> {
        loop {
            let mut packet = ffmpeg::Packet::empty();
            match packet.read(&mut self.input) {
                Ok(()) => {}
                Err(ffmpeg::Error::Eof) => return Ok(None),
                Err(ffmpeg::Error::InvalidData) => continue, // corrupt packet: resync
                Err(ffmpeg::Error::Other { errno }) if errno == ffmpeg::error::EAGAIN => continue,
                Err(e) => return Err(ff(e)),
            }
            let Some((stream, tb)) = self.kind_of(packet.stream()) else {
                continue; // stream we do not decode
            };
            let pts = packet
                .pts()
                .or(packet.dts())
                .map_or(0, |t| to_micros(t, tb) - self.start_offset);
            return Ok(Some(Packet {
                stream,
                pts,
                payload: PacketPayload::Ffmpeg(packet),
            }));
        }
    }

    fn seek(&mut self, to: Micros, _exact: bool) -> Result<()> {
        // Seek backwards to the keyframe at or before `to`; the pipeline discards the lead-in
        // when an exact position is wanted.
        let ts = to.max(0) + self.start_offset;
        self.input
            .seek(ts, ..ts)
            .map_err(|e| MediaError::Seek(e.to_string()))
    }

    fn video_decoder(&mut self) -> Result<Option<Box<dyn VideoDecoder>>> {
        let Some(v) = &self.video else {
            return Ok(None);
        };
        let dec = FfmpegVideoDecoder::new(
            v.params.clone(),
            v.time_base,
            self.start_offset,
            self.hw_decode,
        )?;
        Ok(Some(Box::new(dec)))
    }

    fn audio_decoder(&mut self, target: AudioTarget) -> Result<Option<Box<dyn AudioDecoder>>> {
        let Some(a) = &self.audio else {
            return Ok(None);
        };
        let dec =
            FfmpegAudioDecoder::new(a.params.clone(), a.time_base, self.start_offset, target)?;
        Ok(Some(Box::new(dec)))
    }
}

fn open_video(
    params: &codec::Parameters,
    time_base: Rational,
    try_hw: bool,
) -> Result<(ffmpeg::decoder::Video, Option<i32>)> {
    let mut ctx = codec::Context::from_parameters(params.clone()).map_err(ff)?;
    ctx.set_threading(codec::threading::Config::kind(codec::threading::Type::Frame));
    let hw_fmt = if try_hw {
        hw::attach(&mut ctx, params.id())
    } else {
        None
    };
    let mut dec = ctx.decoder();
    dec.set_packet_time_base(time_base);
    match dec.video() {
        Ok(v) => Ok((v, hw_fmt)),
        Err(e) if hw_fmt.is_some() => {
            tracing::warn!("hardware decoder failed to open ({e}); falling back to software");
            open_video(params, time_base, false)
        }
        Err(e) => Err(MediaError::Open(format!("video decoder: {e}"))),
    }
}

/// swscale contexts are not marked `Send` by ffmpeg-next. The wrapper is only ever used by the
/// single thread that owns the decoder.
struct SendScaler {
    key: (format::Pixel, u32, u32),
    ctx: scaling::Context,
}

// SAFETY: an SwsContext has no thread affinity and is exclusively owned by this wrapper; it is
// moved to the decode thread once and never shared.
unsafe impl Send for SendScaler {}

struct FfmpegVideoDecoder {
    dec: ffmpeg::decoder::Video,
    params: codec::Parameters,
    time_base: Rational,
    start_offset: Micros,
    /// Raw `AVPixelFormat` of hardware surfaces when hardware decode is active.
    hw_fmt: Option<i32>,
    produced_any: bool,
    startup_packets: Vec<ffmpeg::Packet>,
    frame: frame::Video,
    sw_frame: frame::Video,
    scaled: Option<frame::Video>,
    scaler: Option<SendScaler>,
}

impl FfmpegVideoDecoder {
    fn new(
        params: codec::Parameters,
        time_base: Rational,
        start_offset: Micros,
        try_hw: bool,
    ) -> Result<Self> {
        let (dec, hw_fmt) = open_video(&params, time_base, try_hw)?;
        Ok(Self {
            dec,
            params,
            time_base,
            start_offset,
            hw_fmt,
            produced_any: false,
            startup_packets: Vec::new(),
            frame: frame::Video::empty(),
            sw_frame: frame::Video::empty(),
            scaled: None,
            scaler: None,
        })
    }

    fn receive(&mut self, out: &mut Vec<VideoFrame>) -> Result<()> {
        loop {
            match self.dec.receive_frame(&mut self.frame) {
                Ok(()) => {}
                Err(ffmpeg::Error::Eof) => return Ok(()),
                Err(ffmpeg::Error::Other { errno }) if errno == ffmpeg::error::EAGAIN => {
                    return Ok(());
                }
                Err(e) => return Err(ff(e)),
            }
            if let Some(f) = self.convert()? {
                self.produced_any = true;
                out.push(f);
            }
        }
    }

    /// Turn `self.frame` into a `VideoFrame`, downloading/converting as needed.
    fn convert(&mut self) -> Result<Option<VideoFrame>> {
        let pts = self
            .frame
            .timestamp()
            .or(self.frame.pts())
            .map_or(0, |t| to_micros(t, self.time_base) - self.start_offset);

        let is_hw = self
            .hw_fmt
            .is_some_and(|h| ffmpeg::ffi::AVPixelFormat::from(self.frame.format()) as i32 == h);
        let mut cur: &frame::Video = &self.frame;
        if is_hw {
            hw::download(&self.frame, &mut self.sw_frame).map_err(ff)?;
            cur = &self.sw_frame;
        }

        let src_fmt = cur.format();
        let (w, h) = (cur.width(), cur.height());
        let mut range_full = matches!(cur.color_range(), color::Range::JPEG);
        let (format, out): (PixelFormat, &frame::Video) = match src_fmt {
            format::Pixel::NV12 => (PixelFormat::Nv12, cur),
            format::Pixel::P010LE => (PixelFormat::P010, cur),
            format::Pixel::YUV420P => (PixelFormat::I420, cur),
            format::Pixel::YUVJ420P => {
                range_full = true;
                (PixelFormat::I420, cur)
            }
            other => {
                let dst = if is_high_bit_depth(other) {
                    format::Pixel::P010LE
                } else {
                    format::Pixel::NV12
                };
                let key = (other, w, h);
                if self.scaler.as_ref().map(|s| s.key) != Some(key) {
                    let ctx =
                        scaling::Context::get(other, w, h, dst, w, h, scaling::Flags::BILINEAR)
                            .map_err(ff)?;
                    self.scaler = Some(SendScaler { key, ctx });
                    self.scaled = Some(frame::Video::new(dst, w, h));
                }
                let (Some(scaler), Some(scaled)) = (self.scaler.as_mut(), self.scaled.as_mut())
                else {
                    return Err(MediaError::Decode("scaler not initialised".into()));
                };
                scaler.ctx.run(cur, scaled).map_err(ff)?;
                let f = if dst == format::Pixel::P010LE {
                    PixelFormat::P010
                } else {
                    PixelFormat::Nv12
                };
                (f, &*scaled)
            }
        };

        let planes = (0..out.planes())
            .map(|i| Plane {
                data: Bytes::copy_from_slice(out.data(i)),
                stride: out.stride(i) as u32,
            })
            .collect();
        let color_space = match cur.color_space() {
            color::Space::BT709 => ColorSpace::Bt709,
            color::Space::BT470BG | color::Space::SMPTE170M => ColorSpace::Bt601,
            color::Space::BT2020NCL | color::Space::BT2020CL => ColorSpace::Bt2020,
            _ if h >= 720 => ColorSpace::Bt709,
            _ => ColorSpace::Bt601,
        };
        Ok(Some(VideoFrame {
            pts,
            width: w,
            height: h,
            format,
            color_space,
            color_range: if range_full {
                ColorRange::Full
            } else {
                ColorRange::Limited
            },
            planes,
        }))
    }

    fn fallback_to_software(&mut self, out: &mut Vec<VideoFrame>) -> Result<()> {
        tracing::warn!("hardware decode failed before the first frame; switching to software");
        let (dec, _) = open_video(&self.params, self.time_base, false)?;
        self.dec = dec;
        self.hw_fmt = None;
        for packet in std::mem::take(&mut self.startup_packets) {
            self.submit(&packet, out)?;
        }
        Ok(())
    }

    fn submit(&mut self, packet: &ffmpeg::Packet, out: &mut Vec<VideoFrame>) -> Result<()> {
        match self.dec.send_packet(packet) {
            Ok(()) => self.receive(out),
            // Decoder full: drain, then retry once.
            Err(ffmpeg::Error::Other { errno }) if errno == ffmpeg::error::EAGAIN => self
                .receive(out)
                .and_then(|()| self.dec.send_packet(packet).map_err(ff))
                .and_then(|()| self.receive(out)),
            Err(e) => Err(ff(e)),
        }
    }

    fn drain_decoder(&mut self, out: &mut Vec<VideoFrame>) -> Result<()> {
        match self.dec.send_eof() {
            Ok(()) | Err(ffmpeg::Error::Eof) => {}
            Err(e) => return Err(ff(e)),
        }
        self.receive(out)
    }
}

fn is_high_bit_depth(p: format::Pixel) -> bool {
    use format::Pixel as P;
    matches!(
        p,
        P::YUV420P10LE
            | P::YUV422P10LE
            | P::YUV444P10LE
            | P::YUV420P12LE
            | P::YUV422P12LE
            | P::YUV444P12LE
            | P::P016LE
    )
}

impl VideoDecoder for FfmpegVideoDecoder {
    fn decode(&mut self, packet: Packet, out: &mut Vec<VideoFrame>) -> Result<()> {
        let PacketPayload::Ffmpeg(packet) = packet.payload else {
            return Err(MediaError::Decode("not an FFmpeg packet".into()));
        };
        if self.hw_fmt.is_some() && !self.produced_any {
            // Retain the lead-in so software decoding can start from the same keyframe.
            if self.startup_packets.len() == 64 {
                self.fallback_to_software(out)?;
                return self.submit(&packet, out);
            }
            self.startup_packets.push(packet.clone());
        }
        let result = self.submit(&packet, out);
        if self.produced_any {
            self.startup_packets.clear();
        }
        match result {
            Err(_) if self.hw_fmt.is_some() && !self.produced_any => self.fallback_to_software(out),
            other => other,
        }
    }

    fn flush(&mut self) {
        self.dec.flush();
        self.startup_packets.clear();
        self.produced_any = false;
    }

    fn drain(&mut self, out: &mut Vec<VideoFrame>) -> Result<()> {
        match self.drain_decoder(out) {
            Err(_) if self.hw_fmt.is_some() && !self.produced_any => {
                self.fallback_to_software(out)?;
                self.drain_decoder(out)
            }
            result => result,
        }
    }
}

type ResampleKey = (format::Sample, u64, u16, u32);

struct FfmpegAudioDecoder {
    dec: ffmpeg::decoder::Audio,
    time_base: Rational,
    start_offset: Micros,
    target: AudioTarget,
    resampler: Option<(ResampleKey, resampling::Context)>,
    frame: frame::Audio,
    /// pts of the first sample of the current contiguous run, and samples emitted since.
    base_pts: Option<Micros>,
    emitted: u64,
}

impl FfmpegAudioDecoder {
    fn new(
        params: codec::Parameters,
        time_base: Rational,
        start_offset: Micros,
        target: AudioTarget,
    ) -> Result<Self> {
        let ctx = codec::Context::from_parameters(params).map_err(ff)?;
        let mut dec = ctx.decoder();
        dec.set_packet_time_base(time_base);
        let dec = dec
            .audio()
            .map_err(|e| MediaError::Open(format!("audio decoder: {e}")))?;
        Ok(Self {
            dec,
            time_base,
            start_offset,
            target,
            resampler: None,
            frame: frame::Audio::empty(),
            base_pts: None,
            emitted: 0,
        })
    }

    fn receive(&mut self, out: &mut Vec<AudioChunk>) -> Result<()> {
        loop {
            match self.dec.receive_frame(&mut self.frame) {
                Ok(()) => {}
                Err(ffmpeg::Error::Eof) => return Ok(()),
                Err(ffmpeg::Error::Other { errno }) if errno == ffmpeg::error::EAGAIN => {
                    return Ok(());
                }
                Err(e) => return Err(ff(e)),
            }
            self.process_frame(out)?;
        }
    }

    fn process_frame(&mut self, out: &mut Vec<AudioChunk>) -> Result<()> {
        if self.frame.channel_layout().is_empty() {
            self.frame
                .set_channel_layout(ChannelLayout::default(i32::from(self.frame.channels())));
        }
        let rate = if self.frame.rate() > 0 {
            self.frame.rate()
        } else {
            let rate = self.dec.rate();
            self.frame.set_rate(rate);
            rate
        };
        if rate == 0 {
            return Err(MediaError::Decode("audio frame has no sample rate".into()));
        }
        let key: ResampleKey = (
            self.frame.format(),
            self.frame.channel_layout().bits(),
            self.frame.channels(),
            rate,
        );
        if self.resampler.as_ref().map(|r| r.0) != Some(key) {
            let ctx = resampling::Context::get(
                self.frame.format(),
                self.frame.channel_layout(),
                rate,
                format::Sample::F32(format::sample::Type::Packed),
                ChannelLayout::default(i32::from(self.target.channels)),
                self.target.sample_rate,
            )
            .map_err(ff)?;
            self.resampler = Some((key, ctx));
        }
        let frame_pts = self
            .frame
            .pts()
            .map(|t| to_micros(t, self.time_base) - self.start_offset);
        let Some((_, rs)) = self.resampler.as_mut() else {
            return Ok(());
        };
        let output = rs.output();
        let delay = rs.delay().map_or(0, |d| d.output as usize);
        let samples = (self.frame.samples() * output.rate as usize).div_ceil(rate as usize);
        let mut converted = frame::Audio::new(output.format, (samples + delay + 1).max(1), output.channel_layout);
        rs.run(&self.frame, &mut converted).map_err(ff)?;
        self.push(&converted, frame_pts, out);
        Ok(())
    }

    fn push(
        &mut self,
        converted: &frame::Audio,
        frame_pts: Option<Micros>,
        out: &mut Vec<AudioChunk>,
    ) {
        let n = converted.samples();
        if n == 0 {
            return;
        }
        let ch = usize::from(self.target.channels);
        let rate = i128::from(self.target.sample_rate);
        // Contiguous run: derive pts from the sample count; re-base on discontinuities > 100 ms.
        let expected = self
            .base_pts
            .map(|b| b + (i128::from(self.emitted) * 1_000_000 / rate) as Micros);
        match (expected, frame_pts) {
            (None, p) => {
                self.base_pts = Some(p.unwrap_or(0));
                self.emitted = 0;
            }
            (Some(e), Some(p)) if (p - e).abs() > 100_000 => {
                self.base_pts = Some(p);
                self.emitted = 0;
            }
            _ => {}
        }
        let pts =
            self.base_pts.unwrap_or(0) + (i128::from(self.emitted) * 1_000_000 / rate) as Micros;
        let samples = converted.plane::<f32>(0)[..n * ch].to_vec();
        self.emitted += n as u64;
        out.push(AudioChunk {
            pts,
            sample_rate: self.target.sample_rate,
            channels: self.target.channels,
            samples,
        });
    }
}

impl AudioDecoder for FfmpegAudioDecoder {
    fn decode(&mut self, packet: Packet, out: &mut Vec<AudioChunk>) -> Result<()> {
        let PacketPayload::Ffmpeg(pkt) = packet.payload else {
            return Err(MediaError::Decode("not an FFmpeg packet".into()));
        };
        match self.dec.send_packet(&pkt) {
            Ok(()) => {}
            Err(ffmpeg::Error::Other { errno }) if errno == ffmpeg::error::EAGAIN => {
                self.receive(out)?;
                self.dec.send_packet(&pkt).map_err(ff)?;
            }
            Err(e) => return Err(ff(e)),
        }
        self.receive(out)
    }

    fn flush(&mut self) {
        self.dec.flush();
        self.base_pts = None;
        self.emitted = 0;
        // swresample keeps a little history; start from a clean converter after a seek.
        self.resampler = None;
    }

    fn drain(&mut self, out: &mut Vec<AudioChunk>) -> Result<()> {
        match self.dec.send_eof() {
            Ok(()) | Err(ffmpeg::Error::Eof) => {}
            Err(e) => return Err(ff(e)),
        }
        self.receive(out)?;
        // Flush samples buffered inside the resampler.
        if let Some((key, mut rs)) = self.resampler.take() {
            while let Some(delay) = rs.delay() {
                let output = rs.output();
                let mut tail = frame::Audio::new(
                    output.format,
                    delay.output as usize + 1,
                    output.channel_layout,
                );
                rs.flush(&mut tail).map_err(ff)?;
                if tail.samples() == 0 {
                    break;
                }
                self.push(&tail, None, out);
            }
            self.resampler = Some((key, rs));
        }
        Ok(())
    }
}
