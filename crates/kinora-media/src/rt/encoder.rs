//! Webcam encoder: VP8 through FFmpeg's libvpx wrapper, with a VP9 fallback.
//!
//! The encoder is configured for low-latency real time (`deadline=realtime`, `cpu-used=8`, no
//! lag, error resilient, CBR-ish with a half-second VBV, 5 s GOP plus on-demand keyframes).
//! A tier change builds a new encoder (a keyframe is produced); simulcast/temporal layers are
//! out of scope.

use std::sync::OnceLock;

use ffmpeg_next::{self as ffmpeg, Dictionary, Rational, codec, encoder, format::Pixel, frame};
use kinora_capture::I420Frame;
use kinora_core::rt::{CamTier, VideoCodec, consts};

use crate::error::{MediaError, Result};

fn ff(e: ffmpeg::Error) -> MediaError {
    MediaError::Ffmpeg(e.to_string())
}

/// One encoder the linked FFmpeg can use for webcam video.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncoderInfo {
    /// FFmpeg encoder name (`libvpx`, `libvpx-vp9`).
    pub name: &'static str,
    pub codec: VideoCodec,
    /// A trial encode succeeded.
    pub usable: bool,
    /// Reason when not usable.
    pub reason: Option<String>,
}

/// Preference order: VP8 is the mandatory baseline, VP9 is only used when libvpx has no VP8
/// encoder but a VP9 one (decoders for both are native FFmpeg and present in every build).
const CHAIN: [(&str, VideoCodec); 2] =
    [("libvpx", VideoCodec::Vp8), ("libvpx-vp9", VideoCodec::Vp9)];

/// Probe the preference chain with a one-frame trial encode. Cached for the process.
pub fn probe_encoders() -> &'static [EncoderInfo] {
    static PROBE: OnceLock<Vec<EncoderInfo>> = OnceLock::new();
    PROBE.get_or_init(|| {
        if let Err(e) = crate::ffmpeg::init() {
            return CHAIN
                .iter()
                .map(|(name, codec)| EncoderInfo {
                    name,
                    codec: *codec,
                    usable: false,
                    reason: Some(e.to_string()),
                })
                .collect();
        }
        CHAIN
            .iter()
            .map(|(name, codec)| {
                let r = trial(name, *codec);
                EncoderInfo {
                    name,
                    codec: *codec,
                    usable: r.is_ok(),
                    reason: r.err().map(|e| e.to_string()),
                }
            })
            .collect()
    })
}

fn trial(name: &'static str, codec: VideoCodec) -> Result<()> {
    let mut enc = CamEncoder::open(name, codec, CamTier::Low, None)?;
    let f = I420Frame::black(CamTier::Low.width().into(), CamTier::Low.height().into());
    enc.encode(&f, 0, true)?;
    Ok(())
}

/// First usable encoder of the chain, or the reason none is.
pub fn select_encoder() -> Result<&'static EncoderInfo> {
    let probe = probe_encoders();
    probe.iter().find(|i| i.usable).ok_or_else(|| {
        let why: Vec<String> = probe
            .iter()
            .map(|i| {
                format!(
                    "{}: {}",
                    i.name,
                    i.reason.as_deref().unwrap_or("unavailable")
                )
            })
            .collect();
        MediaError::Unsupported(format!(
            "this FFmpeg build has no usable VP8/VP9 encoder for the webcam ({})",
            why.join("; ")
        ))
    })
}

/// One encoded frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncodedChunk {
    pub data: Vec<u8>,
    pub keyframe: bool,
    /// The caller's tag for the input frame this packet came from.
    pub tag: i64,
}

/// A webcam encoder instance for one tier. Input frames must be exactly the tier's size.
pub struct CamEncoder {
    enc: encoder::video::Encoder,
    codec: VideoCodec,
    tier: CamTier,
    width: u32,
    height: u32,
    frame: frame::Video,
    next_pts: i64,
    /// pts -> caller tag, for packets that come out later than their input.
    tags: std::collections::VecDeque<(i64, i64)>,
}

impl std::fmt::Debug for CamEncoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CamEncoder")
            .field("codec", &self.codec)
            .field("tier", &self.tier)
            .field("size", &(self.width, self.height))
            .finish_non_exhaustive()
    }
}

impl CamEncoder {
    /// Open the best available encoder for `tier`. `max_kbps` lowers the tier's target bitrate
    /// (room-size budget).
    pub fn new(tier: CamTier, max_kbps: Option<u32>) -> Result<Self> {
        let info = select_encoder()?;
        Self::open(info.name, info.codec, tier, max_kbps)
    }

    pub(crate) fn open(
        name: &str,
        codec: VideoCodec,
        tier: CamTier,
        max_kbps: Option<u32>,
    ) -> Result<Self> {
        crate::ffmpeg::init()?;
        let ffcodec = encoder::find_by_name(name)
            .ok_or_else(|| MediaError::Unsupported(format!("FFmpeg has no `{name}` encoder")))?;
        let (w, h, fps) = (
            u32::from(tier.width()),
            u32::from(tier.height()),
            tier.fps(),
        );
        let kbps = max_kbps.map_or(tier.target_kbps(), |m| m.min(tier.target_kbps()).max(30));
        let bps = kbps as usize * 1000;

        let mut video = codec::Context::new_with_codec(ffcodec)
            .encoder()
            .video()
            .map_err(ff)?;
        video.set_width(w);
        video.set_height(h);
        video.set_format(Pixel::YUV420P);
        video.set_time_base(Rational::new(1, fps as i32));
        video.set_frame_rate(Some(Rational::new(fps as i32, 1)));
        video.set_bit_rate(bps);
        video.set_max_bit_rate(bps);
        video.set_gop(consts::CAM_GOP_FRAMES);
        video.set_max_b_frames(0);

        let mut opts = Dictionary::new();
        opts.set("deadline", "realtime");
        opts.set("cpu-used", "8");
        opts.set("lag-in-frames", "0");
        opts.set("error-resilient", "1");
        opts.set("threads", "2");
        // CBR-ish: min == max == target with a half-second buffer.
        opts.set("minrate", &bps.to_string());
        opts.set("maxrate", &bps.to_string());
        opts.set("bufsize", &(bps / 2).to_string());
        opts.set("g", &consts::CAM_GOP_FRAMES.to_string());
        if codec == VideoCodec::Vp9 {
            opts.set("row-mt", "1");
        }
        let enc = video
            .open_as_with(ffcodec, opts)
            .map_err(|e| MediaError::Open(format!("{name} encoder: {e}")))?;
        Ok(Self {
            enc,
            codec,
            tier,
            width: w,
            height: h,
            frame: frame::Video::new(Pixel::YUV420P, w, h),
            next_pts: 0,
            tags: Default::default(),
        })
    }

    pub fn codec(&self) -> VideoCodec {
        self.codec
    }

    pub fn tier(&self) -> CamTier {
        self.tier
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Encode one frame. `tag` is returned with the packet. With `force_key` the frame is
    /// coded as a keyframe. Realtime/no-lag encoding yields one packet per frame; the vector is
    /// empty only if the encoder dropped the frame (rate control).
    pub fn encode(
        &mut self,
        src: &I420Frame,
        tag: i64,
        force_key: bool,
    ) -> Result<Vec<EncodedChunk>> {
        if src.width != self.width || src.height != self.height {
            return Err(MediaError::Unsupported(format!(
                "frame {}x{} does not match the {}x{} encoder",
                src.width, src.height, self.width, self.height
            )));
        }
        copy_plane(
            &mut self.frame,
            0,
            &src.y,
            self.width as usize,
            self.height as usize,
        );
        copy_plane(
            &mut self.frame,
            1,
            &src.u,
            self.width as usize / 2,
            self.height as usize / 2,
        );
        copy_plane(
            &mut self.frame,
            2,
            &src.v,
            self.width as usize / 2,
            self.height as usize / 2,
        );
        self.frame.set_pts(Some(self.next_pts));
        self.frame.set_kind(if force_key {
            ffmpeg::picture::Type::I
        } else {
            ffmpeg::picture::Type::None
        });
        self.tags.push_back((self.next_pts, tag));
        while self.tags.len() > 64 {
            self.tags.pop_front();
        }
        self.next_pts += 1;
        self.enc.send_frame(&self.frame).map_err(ff)?;
        self.drain()
    }

    fn drain(&mut self) -> Result<Vec<EncodedChunk>> {
        let mut out = Vec::new();
        let mut pkt = ffmpeg::Packet::empty();
        loop {
            match self.enc.receive_packet(&mut pkt) {
                Ok(()) => {
                    let tag = pkt
                        .pts()
                        .and_then(|p| self.tags.iter().find(|(pts, _)| *pts == p).map(|t| t.1))
                        .unwrap_or(0);
                    out.push(EncodedChunk {
                        data: pkt.data().map(<[u8]>::to_vec).unwrap_or_default(),
                        keyframe: pkt.is_key(),
                        tag,
                    });
                }
                Err(ffmpeg::Error::Other { errno }) if errno == ffmpeg::error::EAGAIN => break,
                Err(ffmpeg::Error::Eof) => break,
                Err(e) => return Err(ff(e)),
            }
        }
        Ok(out)
    }
}

fn copy_plane(f: &mut frame::Video, plane: usize, src: &[u8], w: usize, h: usize) {
    let stride = f.stride(plane);
    let dst = f.data_mut(plane);
    for r in 0..h {
        dst[r * stride..r * stride + w].copy_from_slice(&src[r * w..(r + 1) * w]);
    }
}
