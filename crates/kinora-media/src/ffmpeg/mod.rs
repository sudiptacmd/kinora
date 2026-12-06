//! FFmpeg backend (cargo feature `ffmpeg`).
//!
//! * [`FfmpegSource::open`] opens a path/URL; [`FfmpegSource::from_reader`] opens any
//!   `Read + Seek + Send` reader through ffmpeg-next's safe custom-AVIO wrapper (`StreamIo`) so
//!   Watch Together can stream from a sparse block cache.
//! * Video decoding uses bounded frame threading and tries hardware
//!   decode first (see [`hw`]); frames are delivered as NV12 / I420 / P010 and anything else is
//!   converted with swscale.
//! * Audio is resampled with swresample to interleaved f32 in the caller's target format.
//! * Network URLs get timeouts, reconnects, a protocol whitelist and an interrupt callback
//!   ([`net`]); embedded subtitles are decoded by [`subtitle`]; [`thumbnail`] provides an
//!   independent preview extractor.

#[cfg(target_os = "linux")]
mod dmabuf;
pub(crate) mod hw;
pub(crate) mod net;
mod planes;
pub mod rgba;
mod subtitle;
mod thumbnail;

use std::io::{Read, Seek};
#[cfg(target_os = "linux")]
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use bytes::Bytes;
use ffmpeg_next::{
    self as ffmpeg, ChannelLayout, Rational, codec, color, format, frame, media,
    software::{resampling, scaling},
};
use kinora_core::{
    AudioChunk, Chapter, ColorRange, ColorSpace, MediaInfo, Micros, PixelFormat, Plane, TrackInfo,
    TrackKind, VideoFrame,
};

pub use net::OpenOptions;
pub use thumbnail::{
    DEFAULT_THUMB_WIDTH, ThumbnailExtractor, is_mostly_black, is_poor_poster, poster_frame,
};

use net::IoState;

use crate::error::{MediaError, Result};
use crate::kind::{UriKind, classify_uri};
use crate::source::{
    AudioDecoder, AudioTarget, InterruptHandle, MediaSource, Packet, PacketPayload, StreamKind,
    SubtitleDecoder, TrackSwitch, VideoDecoder,
};

fn ff(e: ffmpeg::Error) -> MediaError {
    MediaError::Ffmpeg(e.to_string())
}

pub(crate) fn init() -> Result<()> {
    static INIT: OnceLock<std::result::Result<(), ffmpeg::Error>> = OnceLock::new();
    INIT.get_or_init(|| {
        ffmpeg::init()?;
        ffmpeg::log::set_level(ffmpeg::log::Level::Error);
        Ok(())
    })
    .map_err(ff)
}

pub(crate) enum ConfinedInput {
    File(std::fs::File, Option<String>),
    /// Bytes supplied by the parent process through a custom AVIO reader.
    Remote(Box<dyn crate::ReadSeek + Send>, Option<String>),
    Live(Box<dyn Read + Send>, Micros),
    Network {
        uri: String,
        ca_file: Option<String>,
    },
}

impl ConfinedInput {
    fn open(self, interrupt: InterruptHandle) -> Result<(format::context::Input, Arc<IoState>)> {
        init()?;
        let opts = OpenOptions::default();
        let io = IoState::with_handle(opts.stall_threshold, interrupt);
        let input = match self {
            Self::File(file, name) => net::open_reader(file, name.as_deref(), &opts, &io)?,
            Self::Remote(reader, name) => net::open_reader(reader, name.as_deref(), &opts, &io)?,
            Self::Live(reader, _) => net::open_live_reader(reader, &opts, &io)?,
            Self::Network { uri, ca_file } => {
                net::open_url_with_ca(&uri, &classify_uri(&uri), &opts, &io, ca_file.as_deref())?
            }
        };
        Ok((input, io))
    }
}

/// Open only a regular file, so a FIFO or terminal cannot block the player before probing.
pub(crate) fn open_local_file(path: &std::path::Path) -> Result<(std::fs::File, Option<String>)> {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY);
    }
    let file = opts.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(MediaError::Unsupported(
            "decoder input must be a regular file".into(),
        ));
    }
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned());
    Ok((file, name))
}

/// Stand-in so the plane-writing path type-checks where frame slots are not used.
#[cfg(not(target_os = "linux"))]
type NoPlaneWriter = fn(&[&[u8]]) -> Result<()>;
#[cfg(target_os = "linux")]
pub(crate) type PlaneWriter = Arc<dyn Fn(&[&[u8]]) -> Result<()> + Send + Sync>;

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
    /// Selected subtitle stream (none until the user picks one).
    subtitle: Option<StreamSel>,
    /// Container start time in µs; subtracted so playback starts at 0.
    start_offset: Micros,
    hw_decode: bool,
    live: bool,
    #[cfg(target_os = "linux")]
    plane_writer: Option<PlaneWriter>,
    #[cfg(target_os = "linux")]
    dmabuf_output: bool,
    audio_target: AudioTarget,
    io: Arc<IoState>,
}

impl std::fmt::Debug for FfmpegSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FfmpegSource")
            .field("info", &self.info)
            .finish_non_exhaustive()
    }
}

impl FfmpegSource {
    /// Open a local path, `file://` URL or network URL (http(s), HLS, DASH, RTSP, RTMP, SRT, ...)
    /// with the default [`OpenOptions`].
    pub fn open(uri: &str) -> Result<Self> {
        Self::open_with(uri, &OpenOptions::default())
    }

    /// [`Self::open`] with explicit timeouts / user agent.
    pub fn open_with(uri: &str, opts: &OpenOptions) -> Result<Self> {
        Self::open_url(uri, opts, InterruptHandle::new())
    }

    /// Open a URL with the caller's cancellation handle active from the start of probing.
    pub fn open_interruptible(uri: &str, interrupt: InterruptHandle) -> Result<Self> {
        Self::open_url(uri, &OpenOptions::default(), interrupt)
    }

    /// Open a native path as a seekable reader, restricting FFmpeg to the chosen file.
    pub fn open_file(path: &std::path::Path, interrupt: InterruptHandle) -> Result<Self> {
        if interrupt.is_interrupted() {
            return Err(MediaError::DecoderStopped);
        }
        init()?;
        let (file, name) = open_local_file(path)?;
        let opts = OpenOptions::default();
        let io = IoState::with_handle(opts.stall_threshold, interrupt);
        let input = net::open_reader(file, name.as_deref(), &opts, &io)?;
        Self::from_input(input, io)
    }

    fn open_url(uri: &str, opts: &OpenOptions, interrupt: InterruptHandle) -> Result<Self> {
        init()?;
        let kind = classify_uri(uri);
        if matches!(kind, UriKind::Synthetic | UriKind::Unknown { .. }) {
            return Err(MediaError::Unsupported(format!("cannot open {uri}")));
        }
        let io = IoState::with_handle(opts.stall_threshold, interrupt);
        let input = net::open_url(uri, &kind, opts, &io)?;
        Self::from_input(input, io)
    }

    /// Open from an arbitrary seekable reader (Watch Together block cache, in-memory data, ...).
    /// `name_hint` (e.g. `"movie.mkv"`) helps format probing.
    pub fn from_reader<R: Read + Seek + Send + 'static>(
        reader: R,
        name_hint: Option<&str>,
    ) -> Result<Self> {
        Self::from_reader_with(reader, name_hint, &OpenOptions::default())
    }

    /// [`Self::from_reader`] with explicit options (`open_timeout`, `stall_threshold`).
    pub fn from_reader_with<R: Read + Seek + Send + 'static>(
        reader: R,
        name_hint: Option<&str>,
        opts: &OpenOptions,
    ) -> Result<Self> {
        init()?;
        let io = IoState::new(opts.stall_threshold);
        let input = net::open_reader(reader, name_hint, opts, &io)?;
        Self::from_input(input, io)
    }

    /// Handle that aborts blocking I/O of this source from any thread.
    pub fn interrupt(&self) -> InterruptHandle {
        self.io.handle()
    }

    /// Enable/disable the hardware decode attempt (default on).
    pub fn set_hw_decode(&mut self, on: bool) {
        self.hw_decode = on;
    }

    /// Allow retained VAAPI frames to travel to a renderer with DMA-BUF import.
    #[cfg(target_os = "linux")]
    pub fn set_dmabuf_output(&mut self, on: bool) {
        self.dmabuf_output = on;
    }

    /// Opens an already-authorized input after the decoder's policy is installed.
    pub(crate) fn confined(input: ConfinedInput, interrupt: InterruptHandle) -> Result<Self> {
        let live_start = match &input {
            ConfinedInput::Live(_, start) => Some(*start),
            _ => None,
        };
        let (input, io) = input.open(interrupt)?;
        let mut source = Self::from_input(input, io)?;
        source.set_hw_decode(false);
        if let Some(start) = live_start {
            source.live = true;
            source.info.seekable = false;
            source.info.duration = None;
            source.start_offset = source.start_offset.saturating_sub(start);
        }
        Ok(source)
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn set_plane_writer(&mut self, writer: PlaneWriter) {
        self.plane_writer = Some(writer);
    }

    fn from_input(input: format::context::Input, io: Arc<IoState>) -> Result<Self> {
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
            let disp = s.disposition();
            // SAFETY: `params` owns a valid AVCodecParameters; only plain integers are read.
            let (pw, ph, channels, rate) = unsafe {
                let p = params.as_ptr();
                (
                    (*p).width,
                    (*p).height,
                    (*p).ch_layout.nb_channels,
                    (*p).sample_rate,
                )
            };
            let pos = |v: i32| u32::try_from(v).ok().filter(|v| *v > 0);
            let is_video = kind == TrackKind::Video;
            let is_audio = kind == TrackKind::Audio;
            tracks.push(TrackInfo {
                language: md.get("language").map(str::to_string),
                title: md.get("title").map(str::to_string),
                default: disp.contains(format::stream::Disposition::DEFAULT),
                forced: disp.contains(format::stream::Disposition::FORCED),
                channels: pos(channels).filter(|_| is_audio).map(|c| c as u16),
                sample_rate: pos(rate).filter(|_| is_audio),
                width: pos(pw).filter(|_| is_video),
                height: pos(ph).filter(|_| is_video),
                ..TrackInfo::new(s.index() as u32, kind, params.id().name())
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
            .map(|c| {
                let start = to_micros(c.start(), c.time_base()) - start_offset;
                Chapter {
                    start,
                    end: (to_micros(c.end(), c.time_base()) - start_offset).max(start),
                    title: c.metadata().get("title").unwrap_or_default().to_string(),
                }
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
            subtitle: None,
            start_offset,
            hw_decode: true,
            live: false,
            #[cfg(target_os = "linux")]
            plane_writer: None,
            #[cfg(target_os = "linux")]
            dmabuf_output: false,
            audio_target: AudioTarget::default(),
            io,
        })
    }

    fn kind_of(&self, index: usize) -> Option<(StreamKind, Rational)> {
        if let Some(v) = self.video.as_ref().filter(|v| v.index == index) {
            return Some((StreamKind::Video, v.time_base));
        }
        if let Some(a) = self.audio.as_ref().filter(|a| a.index == index) {
            return Some((StreamKind::Audio, a.time_base));
        }
        self.subtitle
            .as_ref()
            .filter(|s| s.index == index)
            .map(|s| (StreamKind::Subtitle, s.time_base))
    }

    /// Stream `index` as a selectable stream of type `ty`.
    fn stream_sel(&self, index: u32, ty: media::Type) -> Result<StreamSel> {
        let s = self
            .input
            .stream(index as usize)
            .filter(|s| s.parameters().medium() == ty)
            .ok_or_else(|| MediaError::Unsupported(format!("no {ty:?} stream {index}")))?;
        Ok(StreamSel {
            index: s.index(),
            params: s.parameters(),
            time_base: s.time_base(),
        })
    }

    fn make_subtitle_decoder(&self) -> Result<Option<Box<dyn SubtitleDecoder>>> {
        let Some(s) = &self.subtitle else {
            return Ok(None);
        };
        let canvas = (self.info.width, self.info.height);
        let dec = subtitle::FfmpegSubtitleDecoder::new(
            s.params.clone(),
            s.time_base,
            self.start_offset,
            canvas,
        )?;
        Ok(Some(Box::new(dec)))
    }
}

impl MediaSource for FfmpegSource {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn read_packet(&mut self) -> Result<Option<Packet>> {
        self.io.begin_op(None);
        let r = self.read_packet_inner();
        self.io.end_op();
        r
    }

    fn seek(&mut self, to: Micros, _exact: bool) -> Result<()> {
        if self.live {
            return Err(MediaError::Seek("the host controls live playback".into()));
        }
        // Seek backwards to the keyframe at or before `to`; the pipeline discards the lead-in
        // when an exact position is wanted.
        let ts = to.max(0) + self.start_offset;
        self.io.begin_op(None);
        let r = self
            .input
            .seek(ts, ..ts)
            .map_err(|e| MediaError::Seek(e.to_string()));
        self.io.end_op();
        r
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
            #[cfg(target_os = "linux")]
            self.plane_writer.clone(),
            #[cfg(target_os = "linux")]
            self.dmabuf_output,
        )?;
        Ok(Some(Box::new(dec)))
    }

    fn audio_decoder(&mut self, target: AudioTarget) -> Result<Option<Box<dyn AudioDecoder>>> {
        self.audio_target = target;
        let Some(a) = &self.audio else {
            return Ok(None);
        };
        let dec =
            FfmpegAudioDecoder::new(a.params.clone(), a.time_base, self.start_offset, target)?;
        Ok(Some(Box::new(dec)))
    }

    fn subtitle_decoder(&mut self) -> Result<Option<Box<dyn SubtitleDecoder>>> {
        self.make_subtitle_decoder()
    }

    fn select_track(&mut self, kind: TrackKind, index: Option<u32>) -> Result<TrackSwitch> {
        if self.live {
            return Err(MediaError::Unsupported(
                "the host controls live tracks".into(),
            ));
        }
        match kind {
            TrackKind::Video => {
                self.video = index
                    .map(|i| self.stream_sel(i, media::Type::Video))
                    .transpose()?;
                Ok(TrackSwitch::Video(self.video_decoder()?))
            }
            TrackKind::Audio => {
                self.audio = index
                    .map(|i| self.stream_sel(i, media::Type::Audio))
                    .transpose()?;
                let target = self.audio_target;
                Ok(TrackSwitch::Audio(self.audio_decoder(target)?))
            }
            TrackKind::Subtitle => {
                self.subtitle = index
                    .map(|i| self.stream_sel(i, media::Type::Subtitle))
                    .transpose()?;
                Ok(TrackSwitch::Subtitle(self.make_subtitle_decoder()?))
            }
        }
    }

    fn selected_track(&self, kind: TrackKind) -> Option<u32> {
        let sel = match kind {
            TrackKind::Video => &self.video,
            TrackKind::Audio => &self.audio,
            TrackKind::Subtitle => &self.subtitle,
        };
        sel.as_ref().map(|s| s.index as u32)
    }

    fn interrupt_handle(&self) -> Option<InterruptHandle> {
        Some(self.io.handle())
    }

    fn set_event_sink(&mut self, sink: crossbeam_channel::Sender<crate::PipelineEvent>) {
        self.io.set_sink(sink);
    }
}

impl FfmpegSource {
    fn read_packet_inner(&mut self) -> Result<Option<Packet>> {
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
}

pub(crate) fn open_video_with_threads(
    params: &codec::Parameters,
    time_base: Rational,
    try_hw: bool,
    threads: usize,
) -> Result<(ffmpeg::decoder::Video, Option<i32>)> {
    open_video(params, time_base, try_hw, threads, 0)
}

fn open_video(
    params: &codec::Parameters,
    time_base: Rational,
    try_hw: bool,
    threads: usize,
    extra_hw_frames: i32,
) -> Result<(ffmpeg::decoder::Video, Option<i32>)> {
    #[cfg(target_os = "android")]
    if try_hw && let Some(video) = open_mediacodec(params, time_base) {
        return Ok((video, None));
    }
    let mut ctx = codec::Context::from_parameters(params.clone()).map_err(ff)?;
    let hw_fmt = if try_hw {
        hw::attach(&mut ctx, params.id())
    } else {
        None
    };
    if hw_fmt.is_some() && extra_hw_frames > 0 {
        // SAFETY: ctx is a valid AVCodecContext, and the codec has not opened yet.
        unsafe { (*ctx.as_mut_ptr()).extra_hw_frames = extra_hw_frames };
    }
    // Exported surfaces stay in the decode pool until the GPU is done. With VAAPI doing
    // the decoding work, frame threading would extend that queue and its memory cost.
    let mut threading = codec::threading::Config::kind(codec::threading::Type::Frame);
    threading.count = if hw_fmt.is_some() && extra_hw_frames > 0 {
        1
    } else {
        threads
    };
    ctx.set_threading(threading);
    let mut dec = ctx.decoder();
    dec.set_packet_time_base(time_base);
    match dec.video() {
        Ok(v) => Ok((v, hw_fmt)),
        Err(e) if hw_fmt.is_some() => {
            tracing::warn!("hardware decoder failed to open ({e}); falling back to software");
            open_video_with_threads(params, time_base, false, threads)
        }
        Err(e) => Err(MediaError::Open(format!("video decoder: {e}"))),
    }
}

/// Android hardware decode: FFmpeg's MediaCodec wrappers. They run the codec on the device's decoder hardware and
/// hand back system-memory frames (NV12), so the rest of the pipeline is unchanged. Returns `None` when the device
/// has no decoder for the codec (the caller then decodes in software).
#[cfg(target_os = "android")]
fn open_mediacodec(
    params: &codec::Parameters,
    time_base: Rational,
) -> Option<ffmpeg::decoder::Video> {
    let name = match params.id() {
        codec::Id::H264 => "h264_mediacodec",
        codec::Id::HEVC => "hevc_mediacodec",
        codec::Id::VP9 => "vp9_mediacodec",
        codec::Id::VP8 => "vp8_mediacodec",
        codec::Id::AV1 => "av1_mediacodec",
        codec::Id::MPEG4 => "mpeg4_mediacodec",
        codec::Id::MPEG2VIDEO => "mpeg2_mediacodec",
        _ => return None,
    };
    let decoder = ffmpeg::decoder::find_by_name(name)?;
    let ctx = codec::Context::from_parameters(params.clone()).ok()?;
    let mut dec = ctx.decoder();
    dec.set_packet_time_base(time_base);
    match dec.open_as(decoder).and_then(|opened| opened.video()) {
        Ok(video) => {
            tracing::info!(decoder = name, "using the MediaCodec hardware decoder");
            Some(video)
        }
        Err(error) => {
            tracing::info!(decoder = name, %error, "MediaCodec decoder unavailable, using software");
            None
        }
    }
}

pub(crate) fn video_threads() -> usize {
    static THREADS: OnceLock<usize> = OnceLock::new();
    *THREADS.get_or_init(|| std::thread::available_parallelism().map_or(1, |n| n.get().min(4)))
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
    #[cfg(target_os = "linux")]
    plane_writer: Option<PlaneWriter>,
    #[cfg(target_os = "linux")]
    dmabuf_output: Arc<AtomicBool>,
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
        #[cfg(target_os = "linux")] plane_writer: Option<PlaneWriter>,
        #[cfg(target_os = "linux")] dmabuf_output: bool,
    ) -> Result<Self> {
        #[cfg(target_os = "linux")]
        let dmabuf_output = dmabuf_output && plane_writer.is_none();
        #[cfg(not(target_os = "linux"))]
        let dmabuf_output = false;
        // VAAPI pools also have to cover the queued frames, the displayed frame and
        // surfaces still being read by the renderer.
        let extra_hw_frames = if dmabuf_output { 10 } else { 0 };
        let (dec, hw_fmt) =
            open_video(&params, time_base, try_hw, video_threads(), extra_hw_frames)?;
        Ok(Self {
            #[cfg(target_os = "linux")]
            plane_writer,
            #[cfg(target_os = "linux")]
            dmabuf_output: Arc::new(AtomicBool::new(dmabuf_output)),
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
        #[cfg(target_os = "linux")]
        if is_hw && self.dmabuf_output.load(Ordering::Relaxed) {
            let (width, height) = (self.frame.width(), self.frame.height());
            let (color_space, color_range) = frame_color(&self.frame);
            if let Some((format, surface)) =
                dmabuf::export(&mut self.frame, Arc::clone(&self.dmabuf_output))
            {
                return Ok(Some(VideoFrame {
                    pts,
                    width,
                    height,
                    format,
                    color_space,
                    color_range,
                    planes: Vec::new(),
                    dmabuf: Some(surface),
                }));
            }
        }
        let mut cur: &frame::Video = &self.frame;
        if is_hw {
            hw::download(&self.frame, &mut self.sw_frame).map_err(ff)?;
            cur = &self.sw_frame;
        }

        let src_fmt = cur.format();
        let (w, h) = (cur.width(), cur.height());
        let (format, out, scaled): (PixelFormat, &frame::Video, bool) = match src_fmt {
            format::Pixel::NV12 => (PixelFormat::Nv12, cur, false),
            format::Pixel::P010LE => (PixelFormat::P010, cur, false),
            format::Pixel::YUV420P => (PixelFormat::I420, cur, false),
            format::Pixel::YUV420P10LE => (PixelFormat::I010, cur, false),
            format::Pixel::YUVJ420P => (PixelFormat::I420, cur, false),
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
                (f, &*scaled, true)
            }
        };

        let (color_space, color_range) = frame_color(cur);

        #[cfg(target_os = "linux")]
        let writer = self.plane_writer.as_ref();
        #[cfg(not(target_os = "linux"))]
        let writer: Option<&NoPlaneWriter> = None;

        let planes = if let Some(write) = writer {
            let mut data = [&[][..]; 3];
            for (i, part) in data.iter_mut().take(out.planes()).enumerate() {
                *part = out.data(i);
            }
            write(&data[..out.planes()])?;
            // The child keeps just the layout here. Bytes are held in the sealed frame slot.
            (0..out.planes())
                .map(|i| Plane {
                    data: Bytes::new(),
                    stride: out.stride(i) as u32,
                })
                .collect()
        } else if scaled {
            // swscale writes the next converted frame into this same allocation.
            (0..out.planes())
                .map(|i| Plane {
                    data: Bytes::copy_from_slice(out.data(i)),
                    stride: out.stride(i) as u32,
                })
                .collect()
        } else {
            let owner = if is_hw {
                &mut self.sw_frame
            } else {
                &mut self.frame
            };
            planes::take(owner)?
        };
        Ok(Some(VideoFrame {
            pts,
            width: w,
            height: h,
            format,
            color_space,
            color_range,
            planes,
            #[cfg(target_os = "linux")]
            dmabuf: None,
        }))
    }

    fn fallback_to_software(&mut self, out: &mut Vec<VideoFrame>) -> Result<()> {
        tracing::warn!("hardware decode failed before the first frame; switching to software");
        let (dec, _) =
            open_video_with_threads(&self.params, self.time_base, false, video_threads())?;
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

fn frame_color(frame: &frame::Video) -> (ColorSpace, ColorRange) {
    let space = match frame.color_space() {
        color::Space::BT709 => ColorSpace::Bt709,
        color::Space::BT470BG | color::Space::SMPTE170M => ColorSpace::Bt601,
        color::Space::BT2020NCL | color::Space::BT2020CL => ColorSpace::Bt2020,
        _ if frame.height() >= 720 => ColorSpace::Bt709,
        _ => ColorSpace::Bt601,
    };
    let range =
        if frame.color_range() == color::Range::JPEG || frame.format() == format::Pixel::YUVJ420P {
            ColorRange::Full
        } else {
            ColorRange::Limited
        };
    (space, range)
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
    converted: frame::Audio,
    converted_capacity: usize,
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
            converted: frame::Audio::empty(),
            converted_capacity: 0,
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
        let needed = samples + delay + 1;
        if needed > self.converted_capacity {
            let converted = frame::Audio::new(output.format, needed, output.channel_layout);
            if converted.planes() == 0 {
                return Err(MediaError::Decode(
                    "could not allocate converted audio".into(),
                ));
            }
            self.converted = converted;
            self.converted_capacity = needed;
        }
        // swresample replaces nb_samples with the number written. Set this call's output limit.
        self.converted.set_samples(needed);
        rs.run(&self.frame, &mut self.converted).map_err(ff)?;
        let samples = self.copy_samples(&self.converted);
        self.push(samples, frame_pts, out);
        Ok(())
    }

    fn copy_samples(&self, converted: &frame::Audio) -> Vec<f32> {
        if converted.samples() == 0 {
            return Vec::new();
        }
        let count = converted.samples() * usize::from(self.target.channels);
        converted.plane::<f32>(0)[..count].to_vec()
    }

    fn push(&mut self, samples: Vec<f32>, frame_pts: Option<Micros>, out: &mut Vec<AudioChunk>) {
        if samples.is_empty() {
            return;
        }
        let n = samples.len() / usize::from(self.target.channels);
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
                self.push(self.copy_samples(&tail), None, out);
            }
            self.resampler = Some((key, rs));
        }
        Ok(())
    }
}
