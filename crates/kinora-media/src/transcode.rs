//! Host-side fragmented MP4 for the Watch Together movie ladder.

use std::io::{self, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::{Bytes, BytesMut};
use ffmpeg_next::{
    self as ffmpeg, ChannelLayout, Dictionary, Packet, Rational, Rescale, codec, color, ffi,
    filter, format, frame, media, picture,
};
use kinora_core::Micros;
use kinora_core::rt::Tier;
use kinora_core::rt::consts::{MOVIE_AUDIO_KBPS, MOVIE_GOP_SECS};
use kinora_core::rt::movie::{
    MAX_MOVIE_CHUNK, MovieAudio, MovieCapabilities, MovieChunk, MovieEncode, MovieEncoder,
    MovieTier,
};

use crate::{MediaError, Result};

mod hardware;
mod hdr;

const FPS: i32 = 30;
const GOP: u32 = FPS as u32 * MOVIE_GOP_SECS;
const SAMPLE_RATE: i32 = 48_000;
const TIME: Rational = Rational(1, 1_000_000);
const VIDEO_TIME: Rational = Rational(1, FPS);
const VP9: &str = "libvpx-vp9";
const DECODE_THREADS_PER_TIER: usize = 2;
const HW: &[&str] = &[
    "h264_vaapi",
    "h264_nvenc",
    "h264_qsv",
    "h264_amf",
    "h264_mf",
    "h264_videotoolbox",
];

fn ff(error: ffmpeg::Error) -> MediaError {
    MediaError::Ffmpeg(error.to_string())
}

/// Set to any non-empty value other than `0` to skip hardware encoders (CI without GPUs, debugging).
pub const NO_HW_ENV: &str = "KINORA_TRANSCODE_NO_HW";

fn hardware_disabled() -> bool {
    std::env::var_os(NO_HW_ENV).is_some_and(|value| !value.is_empty() && value != "0")
}

/// Runtime-probed host encoder. Keep one instance for the lifetime of a room.
///
/// Each tier keeps an ordered list of encoders that passed a representative trial (frames
/// through the same encoder and fragmented-MP4 muxer a session uses). A session tries them in
/// order and falls back to the next one if one fails before the first fragment is delivered.
#[derive(Debug)]
pub struct Transcoder {
    capabilities: MovieCapabilities,
    encoders: [Vec<&'static str>; 4],
}

impl Transcoder {
    /// Probe a local movie and encode real frames through each candidate encoder and the muxer.
    /// This is blocking, including the VP9 trial used as the software fallback.
    pub fn probe(source: &Path) -> Result<Self> {
        crate::ffmpeg::init()?;
        let input = open(source)?;
        let stream = video_stream(&input, None)?;
        let decoder = codec::Context::from_parameters(stream.parameters())
            .and_then(|ctx| ctx.decoder().video())
            .map_err(ff)?;
        let source_height = decoder.height();
        let no_hw = hardware_disabled();
        let mut encoders: [Vec<&'static str>; 4] = Default::default();
        let mut tiers = Vec::new();
        for (slot, tier) in encoders.iter_mut().zip(Tier::ALL.into_iter().take(4)) {
            let height = tier.height().expect("transcode tier");
            if height > source_height {
                continue;
            }
            let width = scaled_width(&decoder, height);
            if !no_hw {
                for name in HW.iter().copied() {
                    match trial(name, width, height, tier, HW_TRIAL_FRAMES) {
                        Ok(_) => slot.push(name),
                        Err(error) => tracing::debug!("{name} rejected for {tier:?}: {error}"),
                    }
                }
            }
            let has_hw = !slot.is_empty();
            let mut software = Err("The host’s VP9 encoder is unavailable".to_string());
            if tier != Tier::P1080 {
                let frames = if tier == Tier::P720 { 3 * FPS } else { 1 };
                software = match trial(VP9, width, height, tier, frames) {
                    Ok(elapsed)
                        if tier != Tier::P720 || elapsed <= Duration::from_secs_f64(3.0 / 1.3) =>
                    {
                        slot.push(VP9);
                        Ok(())
                    }
                    Ok(_) => Err("This host cannot encode 720p fast enough".into()),
                    Err(error) => {
                        tracing::debug!("VP9 rejected for {tier:?}: {error}");
                        Err("The host’s VP9 encoder is unavailable".into())
                    }
                };
            }
            let bitrate_bps = match slot.first() {
                Some(&VP9) => Ok(total_bps(tier.vp9_kbps().expect("VP9 tier"))),
                Some(_) => Ok(total_bps(tier.h264_kbps().expect("H.264 tier"))),
                None if tier == Tier::P1080 => {
                    Err("1080p requires a working hardware encoder".into())
                }
                None => Err(software.err().unwrap_or_default()),
            };
            tracing::info!("movie tier {tier:?}: encoders {slot:?} (hardware: {has_hw})");
            tiers.push(MovieTier { tier, bitrate_bps });
        }
        Ok(Self {
            capabilities: MovieCapabilities {
                source_height,
                tiers,
            },
            encoders,
        })
    }

    /// Name of the first FFmpeg encoder a session will try for a concrete transcoded tier.
    pub fn encoder_name(&self, tier: Tier) -> Option<&'static str> {
        self.candidates(tier).first().copied()
    }

    /// Every encoder that passed the probe for a tier, in the order sessions try them.
    pub fn candidates(&self, tier: Tier) -> &[&'static str] {
        self.encoders.get(tier as usize).map_or(&[], Vec::as_slice)
    }

    /// Put an encoder at the front of a tier's list without probing it. Tests use this to
    /// prove that a failing candidate falls back to the next one.
    #[doc(hidden)]
    pub fn prefer_unprobed(&mut self, tier: Tier, name: &'static str) {
        if let Some(list) = self.encoders.get_mut(tier as usize) {
            list.insert(0, name);
        }
    }
}

impl MovieEncoder for Transcoder {
    fn capabilities(&self) -> &MovieCapabilities {
        &self.capabilities
    }

    fn encode(
        &self,
        source: &Path,
        request: MovieEncode,
        stop: &AtomicBool,
        output: &mut dyn FnMut(MovieChunk) -> bool,
    ) -> std::result::Result<(), String> {
        let candidates = self.candidates(request.tier);
        if candidates.is_empty() {
            return Err("Movie tier is unavailable".into());
        }
        let mut failures = Vec::new();
        for &name in candidates {
            // The init segment is held back until the first fragment exists: until then nothing
            // has reached the viewer, so a failing encoder can be replaced invisibly.
            let mut held = None;
            let mut committed = false;
            let result = encode(source, request, name, stop, &mut |chunk| match chunk {
                MovieChunk::Init(init) if !committed => {
                    held = Some(init);
                    true
                }
                MovieChunk::Fragment(fragment) if !committed => {
                    committed = true;
                    held.take()
                        .is_none_or(|init| output(MovieChunk::Init(init)))
                        && output(MovieChunk::Fragment(fragment))
                }
                chunk => output(chunk),
            });
            match result {
                Ok(()) => {
                    if let Some(init) = held {
                        output(MovieChunk::Init(init));
                    }
                    return Ok(());
                }
                Err(error) if committed => return Err(error.to_string()),
                Err(error) => {
                    tracing::warn!(
                        "{name} failed before the first fragment ({error}); trying the next encoder"
                    );
                    failures.push(format!("{name}: {error}"));
                }
            }
        }
        Err(failures.join("; "))
    }
}

const HW_TRIAL_FRAMES: i32 = 8;

fn total_bps(video_kbps: u32) -> u64 {
    u64::from(video_kbps + MOVIE_AUDIO_KBPS) * 1000
}

fn open(source: &Path) -> Result<format::context::Input> {
    // Use the same custom AVIO allowlist as local sandbox inputs. Even a playlist
    // masquerading as a movie cannot read other files or contact the network.
    let file = std::fs::File::open(source)?;
    if !file.metadata()?.is_file() {
        return Err(MediaError::Unsupported(
            "shared movie must be a regular file".into(),
        ));
    }
    let opts = crate::ffmpeg::OpenOptions::default();
    let io = crate::ffmpeg::net::IoState::new(opts.stall_threshold);
    crate::ffmpeg::net::open_reader(
        file,
        source.file_name().and_then(|name| name.to_str()),
        &opts,
        &io,
    )
}

fn video_stream(
    input: &format::context::Input,
    track: Option<u32>,
) -> Result<format::stream::Stream<'_>> {
    match track {
        Some(id) => input
            .stream(id as usize)
            .filter(|stream| stream.parameters().medium() == media::Type::Video),
        None => input.streams().best(media::Type::Video),
    }
    .ok_or_else(|| MediaError::Unsupported("shared movie has no video track".into()))
}

fn scaled_width(decoder: &codec::decoder::Video, target: u32) -> u32 {
    let Rational(num, den) = decoder.aspect_ratio();
    let (num, den) = if num > 0 && den > 0 {
        (num, den)
    } else {
        (1, 1)
    };
    let width = u128::from(decoder.width()) * u128::from(target) * num as u128;
    let height = u128::from(decoder.height().max(1)) * den as u128;
    (width.div_ceil(height).min(8192) as u32)
        .next_multiple_of(2)
        .clamp(2, 8192)
}

fn drained(error: ffmpeg::Error) -> Result<()> {
    match error {
        ffmpeg::Error::Eof
        | ffmpeg::Error::Other {
            errno: ffmpeg::error::EAGAIN,
        } => Ok(()),
        error => Err(ff(error)),
    }
}

struct VideoEncoder {
    codec: codec::encoder::video::Encoder,
    pixel: format::Pixel,
}

impl VideoEncoder {
    fn open(name: &str, width: u32, height: u32, tier: Tier) -> Result<Self> {
        let codec = ffmpeg::encoder::find_by_name(name)
            .ok_or_else(|| MediaError::Unsupported(format!("{name} is unavailable")))?;
        let mut encoder = codec::Context::new_with_codec(codec)
            .encoder()
            .video()
            .map_err(ff)?;
        let mut opts = Dictionary::new();
        let kbps = if name == VP9 {
            opts.set("deadline", "realtime");
            opts.set("cpu-used", "8");
            opts.set("row-mt", "1");
            opts.set("lag-in-frames", "0");
            tier.vp9_kbps()
        } else {
            if name == "h264_nvenc" || name == "h264_qsv" {
                opts.set("forced-idr", "1");
            }
            tier.h264_kbps()
        }
        .expect("video tier");
        let pixel = if name == VP9 {
            format::Pixel::YUV420P
        } else {
            format::Pixel::NV12
        };
        encoder.set_format(pixel);
        encoder.set_width(width);
        encoder.set_height(height);
        encoder.set_time_base(VIDEO_TIME);
        encoder.set_frame_rate(Some(Rational(FPS, 1)));
        encoder.set_aspect_ratio(Rational(1, 1));
        encoder.set_gop(GOP);
        encoder.set_max_b_frames(0);
        encoder.set_colorspace(color::Space::BT709);
        encoder.set_color_range(color::Range::MPEG);
        encoder.set_flags(codec::flag::Flags::GLOBAL_HEADER | codec::flag::Flags::CLOSED_GOP);
        encoder.set_bit_rate(kbps as usize * 1000);
        encoder.set_max_bit_rate(kbps as usize * 1000);
        // SAFETY: the codec context is exclusively owned and has not been opened.
        unsafe {
            let ptr = encoder.as_mut_ptr();
            (*ptr).rc_buffer_size = (kbps * 1000) as i32;
            (*ptr).color_primaries = ffi::AVColorPrimaries::AVCOL_PRI_BT709;
            (*ptr).color_trc = ffi::AVColorTransferCharacteristic::AVCOL_TRC_BT709;
        }
        encoder.set_threading(codec::threading::Config::count(2));
        hardware::configure(name, &mut encoder)?;
        let codec = encoder.open_as_with(codec, opts).map_err(ff)?;
        Ok(Self { codec, pixel })
    }

    fn send(&mut self, frame: &frame::Video) -> Result<()> {
        if let Some(surface) = hardware::upload(&self.codec, frame)? {
            self.codec.send_frame(&surface).map_err(ff)
        } else {
            self.codec.send_frame(frame).map_err(ff)
        }
    }
}

fn trial(name: &str, width: u32, height: u32, tier: Tier, frames: i32) -> Result<Duration> {
    let start = Instant::now();
    let mut encoder = VideoEncoder::open(name, width, height, tier)?;
    let mut mux = Mux::new()?;
    let output = mux.stream(&encoder.codec, VIDEO_TIME)?;
    mux.start(&mut |_| true)?;
    let mut frame = frame::Video::new(encoder.pixel, width, height);
    // Use a moving patterned image so the VP9 trial does not benchmark a static black frame.
    let mut packets = 0;
    let mut packet = Packet::empty();
    for i in 0..frames {
        let stride = frame.stride(0);
        for (y, row) in frame.data_mut(0).chunks_mut(stride).enumerate() {
            for (x, luma) in row.iter_mut().take(width as usize).enumerate() {
                *luma = (((x * 3) ^ (y * 5) ^ ((x + y + i as usize * 7) / 8)) & 0xff) as u8;
            }
        }
        for plane in 1..frame.planes() {
            frame.data_mut(plane).fill(128);
        }
        frame.set_pts(Some(i64::from(i)));
        frame.set_kind(if i == 0 {
            picture::Type::I
        } else {
            picture::Type::None
        });
        encoder.send(&frame)?;
        while encoder.codec.receive_packet(&mut packet).is_ok() {
            packets += 1;
            mux.packet(
                std::mem::replace(&mut packet, Packet::empty()),
                output,
                VIDEO_TIME,
            )?;
        }
    }
    encoder.codec.send_eof().map_err(ff)?;
    while encoder.codec.receive_packet(&mut packet).is_ok() {
        packets += 1;
        mux.packet(
            std::mem::replace(&mut packet, Packet::empty()),
            output,
            VIDEO_TIME,
        )?;
    }
    if packets == 0 {
        return Err(MediaError::Decode(format!(
            "{name} produced no trial packet"
        )));
    }
    mux.output.write_trailer().map_err(ff)?;
    Ok(start.elapsed())
}

#[derive(Clone, Default)]
struct FragmentBuffer(Arc<Mutex<BytesMut>>);

impl Write for FragmentBuffer {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut pending = self.0.lock().expect("fragment buffer");
        if pending.len() + buf.len() > MAX_MOVIE_CHUNK {
            return Err(io::Error::other("movie fragment exceeds size limit"));
        }
        pending.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct Mux {
    output: format::context::Output,
    buffer: FragmentBuffer,
    stopped: bool,
}

impl Mux {
    fn new() -> Result<Self> {
        let buffer = FragmentBuffer::default();
        let sink = format::context::StreamIo::from_write(buffer.clone()).map_err(ff)?;
        let output = format::output_to_stream(sink, None, Some("mp4")).map_err(ff)?;
        Ok(Self {
            output,
            buffer,
            stopped: false,
        })
    }

    fn stream(&mut self, encoder: &impl AsRef<codec::Context>, time: Rational) -> Result<usize> {
        let mut stream = self
            .output
            .add_stream(ffmpeg::encoder::find(encoder.as_ref().id()))
            .map_err(ff)?;
        stream.set_parameters(encoder);
        stream.set_time_base(time);
        Ok(stream.index())
    }

    fn start(&mut self, sink: &mut dyn FnMut(MovieChunk) -> bool) -> Result<()> {
        let mut opts = Dictionary::new();
        opts.set(
            "movflags",
            "empty_moov+default_base_moof+frag_keyframe+skip_trailer",
        );
        opts.set("flush_packets", "1");
        opts.set("max_interleave_delta", "500000");
        let min_fragment_us = kinora_core::rt::movie::MOVIE_GOP_US - 1_000;
        opts.set("min_frag_duration", &min_fragment_us.to_string());
        self.output.write_header_with(opts).map_err(ff)?;
        let init = self
            .buffer
            .0
            .lock()
            .expect("fragment buffer")
            .split()
            .freeze();
        if init.is_empty() {
            return Err(MediaError::Decode("MP4 initialization is empty".into()));
        }
        self.stopped = !sink(MovieChunk::Init(init));
        Ok(())
    }

    fn packet(&mut self, mut packet: Packet, index: usize, time: Rational) -> Result<()> {
        let out_time = self.output.stream(index).expect("mux stream").time_base();
        packet.set_stream(index);
        packet.set_position(-1);
        packet.rescale_ts(time, out_time);
        packet.write_interleaved(&mut self.output).map_err(ff)
    }

    fn fragments(&mut self, sink: &mut dyn FnMut(MovieChunk) -> bool) -> Result<()> {
        loop {
            let fragment = {
                let mut pending = self.buffer.0.lock().expect("fragment buffer");
                take_fragment(&mut pending)?
            };
            let Some(fragment) = fragment else {
                return Ok(());
            };
            if !sink(MovieChunk::Fragment(fragment)) {
                self.stopped = true;
                return Ok(());
            }
        }
    }
}

fn take_fragment(pending: &mut BytesMut) -> Result<Option<Bytes>> {
    let mut start = 0;
    while let Some(header) = pending.get(start..start + 8) {
        let len = u32::from_be_bytes(header[..4].try_into().expect("size field")) as usize;
        if !(8..=MAX_MOVIE_CHUNK).contains(&len) {
            return Err(MediaError::Decode("invalid MP4 fragment length".into()));
        }
        let end = start + len;
        if end > pending.len() {
            return Ok(None);
        }
        if &header[4..] == b"mdat" {
            return Ok(Some(pending.split_to(end).freeze()));
        }
        start = end;
    }
    Ok(None)
}

fn graph(source: &str, args: &str, sink: &str, chain: &str) -> Result<filter::Graph> {
    let mut graph = filter::Graph::new();
    // SAFETY: This graph is exclusively owned and no filters have been added yet.
    unsafe { (*graph.as_mut_ptr()).nb_threads = 2 };
    for (filter, name, args) in [(source, "in", args), (sink, "out", "")] {
        let filter = filter::find(filter)
            .ok_or_else(|| MediaError::Unsupported(format!("FFmpeg filter {filter} is missing")))?;
        graph.add(&filter, name, args).map_err(ff)?;
    }
    graph
        .output("in", 0)
        .and_then(|out| out.input("out", 0))
        .and_then(|out| out.parse(chain))
        .map_err(ff)?;
    graph.validate().map_err(ff)?;
    Ok(graph)
}

struct Video {
    index: usize,
    decoder: codec::decoder::Video,
    encoder: VideoEncoder,
    filter: Option<filter::Graph>,
    output: usize,
    origin: i64,
    time: Rational,
    hw_decode: Option<i32>,
    params: codec::Parameters,
    produced: bool,
    startup: Vec<Packet>,
    tone_map: Option<hdr::ToneMap>,
}

impl Video {
    fn new(
        input: &format::context::Input,
        request: MovieEncode,
        name: &str,
        origin: Micros,
        mux: &mut Mux,
    ) -> Result<Self> {
        let stream = video_stream(input, request.tracks.video)?;
        // Frame threads each hold full source-resolution frames. Bound that cache per tier.
        let (decoder, hw_decode) = crate::ffmpeg::open_video_with_threads(
            &stream.parameters(),
            stream.time_base(),
            name != VP9,
            DECODE_THREADS_PER_TIER.min(crate::ffmpeg::video_threads()),
        )?;
        let height = request.tier.height().expect("transcode tier");
        let width = scaled_width(&decoder, height);
        let encoder = VideoEncoder::open(name, width, height, request.tier)?;
        let output = mux.stream(&encoder.codec, VIDEO_TIME)?;
        Ok(Self {
            index: stream.index(),
            decoder,
            encoder,
            filter: None,
            output,
            time: stream.time_base(),
            origin: origin.rescale(TIME, stream.time_base()),
            hw_decode,
            params: stream.parameters(),
            produced: false,
            startup: Vec::new(),
            tone_map: None,
        })
    }

    /// Hardware decoders can open fine and still reject the stream (unsupported profile) when
    /// the first packets arrive. Until a frame has been produced, replay the lead-in on a
    /// software decoder instead of failing the session.
    fn software_decoder(&mut self, mux: &mut Mux) -> Result<()> {
        tracing::warn!("hardware decode failed before the first frame; switching to software");
        let (decoder, _) = crate::ffmpeg::open_video_with_threads(
            &self.params,
            self.time,
            false,
            DECODE_THREADS_PER_TIER.min(crate::ffmpeg::video_threads()),
        )?;
        self.decoder = decoder;
        self.hw_decode = None;
        for packet in std::mem::take(&mut self.startup) {
            self.decoder.send_packet(&packet).map_err(ff)?;
            self.decode(mux)?;
        }
        Ok(())
    }

    fn feed(&mut self, packet: &Packet, mux: &mut Mux) -> Result<()> {
        let trial_decode = self.hw_decode.is_some() && !self.produced;
        if trial_decode {
            self.startup.push(packet.clone());
        }
        let result = self
            .decoder
            .send_packet(packet)
            .map_err(ff)
            .and_then(|()| self.decode(mux));
        match result {
            Err(_) if trial_decode && !self.produced => self.software_decoder(mux),
            result => {
                if self.produced {
                    self.startup = Vec::new();
                }
                result
            }
        }
    }

    fn decode(&mut self, mux: &mut Mux) -> Result<()> {
        let mut frame = frame::Video::empty();
        loop {
            if let Err(err) = self.decoder.receive_frame(&mut frame) {
                return drained(err);
            }
            self.produced = true;
            let Some(pts) = frame.timestamp() else {
                continue;
            };
            if pts < self.origin {
                continue;
            }
            let mut downloaded = frame::Video::empty();
            let pixel: ffi::AVPixelFormat = frame.format().into();
            let frame = if self.hw_decode == Some(pixel as i32) {
                crate::ffmpeg::hw::download(&frame, &mut downloaded).map_err(ff)?;
                &mut downloaded
            } else {
                &mut frame
            };
            frame.set_pts(Some(pts - self.origin));
            if self.filter.is_none() {
                let transfer = frame.color_transfer_characteristic();
                let hdr = matches!(
                    transfer,
                    color::TransferCharacteristic::SMPTE2084
                        | color::TransferCharacteristic::ARIB_STD_B67
                );
                let pix: ffi::AVPixelFormat = frame.format().into();
                let args = format!(
                    "video_size={}x{}:pix_fmt={}:time_base={}:pixel_aspect=1/1",
                    frame.width(),
                    frame.height(),
                    pix as i32,
                    self.time,
                );
                let pixel = self.encoder.pixel;
                let pix = pixel.descriptor().expect("encoder pixel").name();
                let width = self.encoder.codec.width();
                let height = self.encoder.codec.height();
                let chain = if !hdr {
                    format!(
                        "fps={FPS}:start_time=0,scale={width}:{height}:out_color_matrix=bt709,setsar=1,format={pix}"
                    )
                } else if filter::find("zscale").is_some() {
                    format!(
                        "fps={FPS}:start_time=0,zscale=w={width}:h={height}:t=linear:npl=100,format=gbrpf32le,tonemap=tonemap=hable,zscale=p=bt709:t=bt709:m=bt709:r=limited,setsar=1,format={pix}"
                    )
                } else {
                    self.tone_map = Some(hdr::ToneMap::new(
                        transfer == color::TransferCharacteristic::SMPTE2084,
                        width,
                        height,
                        pixel,
                    )?);
                    format!(
                        "fps={FPS}:start_time=0,scale={width}:{height}:in_color_matrix=bt2020:out_range=full,setsar=1,format=gbrp10le"
                    )
                };
                self.filter = Some(graph("buffer", &args, "buffersink", &chain)?);
            }
            self.filter
                .as_mut()
                .expect("video graph")
                .get("in")
                .expect("video source")
                .source()
                .add(frame)
                .map_err(ff)?;
            self.filtered(mux)?;
        }
    }

    fn filtered(&mut self, mux: &mut Mux) -> Result<()> {
        let Some(filter) = &mut self.filter else {
            return Ok(());
        };
        let mut frame = frame::Video::empty();
        loop {
            if let Err(err) = filter
                .get("out")
                .expect("video sink")
                .sink()
                .frame(&mut frame)
            {
                return drained(err);
            }
            let mut mapped;
            let frame = if let Some(tone_map) = &mut self.tone_map {
                mapped = tone_map.frame(&mut frame)?;
                &mut mapped
            } else {
                &mut frame
            };
            frame.set_kind(
                if frame.pts().is_some_and(|pts| pts % i64::from(GOP) == 0) {
                    picture::Type::I
                } else {
                    picture::Type::None
                },
            );
            self.encoder.send(frame)?;
            Self::packets(&mut self.encoder.codec, self.output, mux)?;
        }
    }

    fn packets(
        encoder: &mut codec::encoder::video::Encoder,
        output: usize,
        mux: &mut Mux,
    ) -> Result<()> {
        let mut packet = Packet::empty();
        loop {
            if let Err(err) = encoder.receive_packet(&mut packet) {
                return drained(err);
            }
            mux.packet(
                std::mem::replace(&mut packet, Packet::empty()),
                output,
                VIDEO_TIME,
            )?;
        }
    }

    fn finish(&mut self, mux: &mut Mux) -> Result<()> {
        let drained = self
            .decoder
            .send_eof()
            .map_err(ff)
            .and_then(|()| self.decode(mux));
        if drained.is_err() && self.hw_decode.is_some() && !self.produced {
            self.software_decoder(mux)?;
            self.decoder.send_eof().map_err(ff)?;
            self.decode(mux)?;
        } else {
            drained?;
        }
        if let Some(graph) = &mut self.filter {
            graph
                .get("in")
                .expect("video source")
                .source()
                .flush()
                .map_err(ff)?;
            self.filtered(mux)?;
        }
        self.encoder.codec.send_eof().map_err(ff)?;
        Self::packets(&mut self.encoder.codec, self.output, mux)
    }
}

struct Audio {
    index: usize,
    decoder: codec::decoder::Audio,
    encoder: codec::encoder::audio::Encoder,
    filter: Option<filter::Graph>,
    output: usize,
    time: Rational,
    origin: i64,
}

impl Audio {
    fn new(
        input: &format::context::Input,
        selection: MovieAudio,
        origin: Micros,
        mux: &mut Mux,
    ) -> Result<Option<Self>> {
        let stream = match selection {
            MovieAudio::Default => input.streams().best(media::Type::Audio),
            MovieAudio::Track(id) => Some(
                input
                    .stream(id as usize)
                    .filter(|s| s.parameters().medium() == media::Type::Audio)
                    .ok_or_else(|| MediaError::Unsupported("unknown host audio track".into()))?,
            ),
            MovieAudio::Off => None,
        };
        let Some(stream) = stream else {
            return Ok(None);
        };
        let mut decoder = codec::Context::from_parameters(stream.parameters())
            .map_err(ff)?
            .decoder();
        decoder.set_packet_time_base(stream.time_base());
        let decoder = decoder.audio().map_err(ff)?;
        let codec = ffmpeg::encoder::find_by_name("libopus")
            .or_else(|| ffmpeg::encoder::find_by_name("opus"))
            .ok_or_else(|| MediaError::Unsupported("FFmpeg has no Opus encoder".into()))?;
        let pixel = codec
            .audio()
            .map_err(ff)?
            .formats()
            .and_then(|mut formats| formats.next())
            .ok_or_else(|| MediaError::Unsupported("Opus sample format unavailable".into()))?;
        let mut encoder = codec::Context::new_with_codec(codec)
            .encoder()
            .audio()
            .map_err(ff)?;
        encoder.set_flags(codec::flag::Flags::GLOBAL_HEADER);
        encoder.compliance(codec::Compliance::Experimental);
        encoder.set_rate(SAMPLE_RATE);
        encoder.set_channel_layout(ChannelLayout::STEREO);
        encoder.set_format(pixel);
        encoder.set_bit_rate(MOVIE_AUDIO_KBPS as usize * 1000);
        let time = Rational(1, SAMPLE_RATE);
        encoder.set_time_base(time);
        let encoder = encoder.open_as(codec).map_err(ff)?;
        let output = mux.stream(&encoder, time)?;
        Ok(Some(Self {
            index: stream.index(),
            decoder,
            encoder,
            filter: None,
            output,
            time: stream.time_base(),
            origin: origin.rescale(TIME, stream.time_base()),
        }))
    }

    fn decode(&mut self, mux: &mut Mux) -> Result<()> {
        let mut frame = frame::Audio::empty();
        loop {
            if let Err(err) = self.decoder.receive_frame(&mut frame) {
                return drained(err);
            }
            let Some(pts) = frame.timestamp() else {
                continue;
            };
            let duration =
                (frame.samples() as i64).rescale(Rational(1, frame.rate() as i32), self.time);
            if pts + duration <= self.origin {
                continue;
            }
            frame.set_pts(Some(pts - self.origin));
            if self.filter.is_none() {
                let layout = if frame.channel_layout().is_empty() {
                    ChannelLayout::default(i32::from(frame.channels()))
                } else {
                    frame.channel_layout()
                };
                frame.set_channel_layout(layout);
                let args = format!(
                    "time_base={}:sample_rate={}:sample_fmt={}:channel_layout=0x{:x}",
                    self.time,
                    frame.rate(),
                    frame.format().name(),
                    layout.bits()
                );
                let chain = format!(
                    "atrim=start=0,aresample={SAMPLE_RATE},aformat=sample_fmts={}:channel_layouts=stereo",
                    self.encoder.format().name()
                );
                let mut filter = graph("abuffer", &args, "abuffersink", &chain)?;
                filter
                    .get("out")
                    .expect("audio sink")
                    .sink()
                    .set_frame_size(self.encoder.frame_size());
                self.filter = Some(filter);
            }
            self.filter
                .as_mut()
                .expect("audio graph")
                .get("in")
                .expect("audio source")
                .source()
                .add(&frame)
                .map_err(ff)?;
            self.filtered(mux)?;
        }
    }

    fn filtered(&mut self, mux: &mut Mux) -> Result<()> {
        let Some(filter) = &mut self.filter else {
            return Ok(());
        };
        let mut frame = frame::Audio::empty();
        loop {
            if let Err(err) = filter
                .get("out")
                .expect("audio sink")
                .sink()
                .frame(&mut frame)
            {
                return drained(err);
            }
            self.encoder.send_frame(&frame).map_err(ff)?;
            Self::packets(&mut self.encoder, self.output, mux)?;
        }
    }

    fn packets(
        encoder: &mut codec::encoder::audio::Encoder,
        output: usize,
        mux: &mut Mux,
    ) -> Result<()> {
        let mut packet = Packet::empty();
        loop {
            if let Err(err) = encoder.receive_packet(&mut packet) {
                return drained(err);
            }
            mux.packet(
                std::mem::replace(&mut packet, Packet::empty()),
                output,
                Rational(1, SAMPLE_RATE),
            )?;
        }
    }

    fn finish(&mut self, mux: &mut Mux) -> Result<()> {
        self.decoder.send_eof().map_err(ff)?;
        self.decode(mux)?;
        if let Some(graph) = &mut self.filter {
            graph
                .get("in")
                .expect("audio source")
                .source()
                .flush()
                .map_err(ff)?;
            self.filtered(mux)?;
        }
        self.encoder.send_eof().map_err(ff)?;
        Self::packets(&mut self.encoder, self.output, mux)
    }
}

fn encode(
    source: &Path,
    request: MovieEncode,
    name: &str,
    stop: &AtomicBool,
    sink: &mut dyn FnMut(MovieChunk) -> bool,
) -> Result<()> {
    let mut input = open(source)?;
    // SAFETY: the input owns a valid AVFormatContext; only a timestamp is read.
    let start = unsafe { (*input.as_ptr()).start_time };
    let start = if start == i64::MIN { 0 } else { start };
    let origin = start.saturating_add(request.start_us);
    let mut mux = Mux::new()?;
    let mut video = Video::new(&input, request, name, origin, &mut mux)?;
    let mut audio = Audio::new(&input, request.tracks.audio, origin, &mut mux)?;
    if request.start_us > 0 {
        input.seek(origin, ..origin).map_err(ff)?;
    }
    mux.start(sink)?;
    let mut packet = Packet::empty();
    while !mux.stopped && !stop.load(Ordering::Relaxed) {
        match packet.read(&mut input) {
            Ok(()) => {}
            Err(ffmpeg::Error::Eof) => {
                video.finish(&mut mux)?;
                if let Some(audio) = &mut audio {
                    audio.finish(&mut mux)?;
                }
                mux.output.write_trailer().map_err(ff)?;
                return mux.fragments(sink);
            }
            Err(err) => return Err(ff(err)),
        }
        if packet.stream() == video.index {
            video.feed(&packet, &mut mux)?;
        } else if let Some(audio) = &mut audio
            && packet.stream() == audio.index
        {
            audio.decoder.send_packet(&packet).map_err(ff)?;
            audio.decode(&mut mux)?;
        }
        mux.fragments(sink)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::process::{Command, Stdio};

    use kinora_core::{
        TrackKind,
        rt::movie::{MOVIE_GOP_US, MovieTracks},
    };

    use super::*;
    use crate::ffmpeg::{ConfinedInput, FfmpegSource};
    use crate::{AudioTarget, InterruptHandle, MediaSource, Pipeline};

    #[test]
    fn vp9_fragments_keep_the_timeline_and_selected_audio_across_seek() {
        if !Command::new("ffmpeg")
            .arg("-version")
            .stdout(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
        {
            eprintln!("ffmpeg CLI unavailable; skipping movie fixture");
            return;
        }
        let file = std::env::temp_dir().join(format!("kinora-vp9-{}.mkv", std::process::id()));
        struct Fixture(std::path::PathBuf);
        impl Drop for Fixture {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(&self.0);
            }
        }
        let _fixture = Fixture(file.clone());
        assert!(
            Command::new("ffmpeg")
                .args([
                    "-hide_banner",
                    "-loglevel",
                    "error",
                    "-y",
                    "-f",
                    "lavfi",
                    "-i",
                    "testsrc2=size=640x480:rate=30:duration=6",
                    "-f",
                    "lavfi",
                    "-i",
                    "sine=frequency=660:sample_rate=48000:duration=6",
                    "-f",
                    "lavfi",
                    "-i",
                    "sine=frequency=880:sample_rate=48000:duration=6",
                    "-map",
                    "0:v",
                    "-map",
                    "1:a",
                    "-map",
                    "2:a",
                    "-vf",
                    "setsar=4/3",
                    "-c:v",
                    "mpeg4",
                    "-threads:v",
                    "2",
                    "-g",
                    "30",
                    "-c:a",
                    "pcm_s16le"
                ])
                .arg(&file)
                .status()
                .unwrap()
                .success()
        );
        crate::ffmpeg::init().unwrap();
        if ffmpeg::encoder::find_by_name(VP9).is_none() {
            eprintln!("This FFmpeg build has no libvpx VP9 encoder");
            return;
        }
        for (start_us, track, count, index, hz) in [(0, 1, 3, 1, 660), (3_100_000, 2, 2, 0, 880)] {
            let mut init = None;
            let mut fragments = Vec::new();
            encode(
                &file,
                MovieEncode {
                    tier: Tier::P360,
                    start_us,
                    tracks: MovieTracks {
                        video: None,
                        audio: MovieAudio::Track(track),
                    },
                },
                VP9,
                &AtomicBool::new(false),
                &mut |chunk| {
                    match chunk {
                        MovieChunk::Init(bytes) => init = Some(bytes),
                        MovieChunk::Fragment(bytes) => fragments.push(bytes),
                    }
                    true
                },
            )
            .unwrap();
            assert_eq!(fragments.len(), count);
            let stream = [init.unwrap().as_ref(), fragments[index].as_ref()].concat();
            assert_fragment(stream, start_us + index as Micros * MOVIE_GOP_US, hz);
        }
    }

    fn assert_fragment(stream: Vec<u8>, start_us: Micros, hz: usize) {
        let mut source = FfmpegSource::confined(
            ConfinedInput::Live(Box::new(Cursor::new(stream)), start_us),
            InterruptHandle::new(),
        )
        .unwrap();
        assert!(!source.info().seekable);
        assert!(source.select_track(TrackKind::Audio, None).is_err());
        assert!(source.seek(0, true).is_err());
        assert!(
            source
                .info()
                .tracks
                .iter()
                .any(|track| track.codec == "opus")
        );
        let pipeline = Pipeline::start(Box::new(source), AudioTarget::default()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut frames = 0;
        let mut pcm = Vec::new();
        while Instant::now() < deadline && (frames < 60 || pcm.len() < 90_000) {
            if let Some(frame) = pipeline.recv_video_timeout(Duration::from_millis(10)) {
                if frames == 0 {
                    assert!(
                        frame.pts.abs_diff(start_us) < 40_000,
                        "first video PTS {}",
                        frame.pts
                    );
                    assert_eq!((frame.width, frame.height), (640, 360));
                }
                frames += 1;
            }
            while let Some(chunk) = pipeline.recv_audio_timeout(Duration::ZERO) {
                pcm.extend(
                    chunk
                        .samples
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|frame| frame[0]),
                );
            }
        }
        assert_eq!(frames, 60);
        assert!(
            pcm.len() >= 90_000,
            "decoded only {} audio samples",
            pcm.len()
        );
        let crossings = pcm.windows(2).filter(|w| w[0] <= 0.0 && w[1] > 0.0).count();
        assert!((crossings * 48_000 / pcm.len()).abs_diff(hz) < 20);
    }
}
