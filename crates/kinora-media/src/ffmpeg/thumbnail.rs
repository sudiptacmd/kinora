//! Seek-bar thumbnails and poster frames.
//!
//! [`ThumbnailExtractor`] owns a private demuxer + software decoder, completely independent of
//! any playback pipeline, so it can run on a background thread while a file is playing. It only
//! ever decodes keyframes (`AVDISCARD_NONKEY` on the stream and the decoder, all other streams
//! discarded), so a thumbnail costs one seek plus one intra frame decode.

use std::sync::Arc;
use std::time::Duration;

use ffmpeg_next::{self as ffmpeg, codec, color, ffi, format, frame, media, software::scaling};
use kinora_core::{Micros, RgbaImage};

use super::net::{IoState, OpenOptions, open_url};
use super::{SendScaler, ff, init};
use crate::error::{MediaError, Result};
use crate::kind::{UriKind, classify_uri};
use crate::source::InterruptHandle;

/// Default maximum thumbnail width in pixels.
pub const DEFAULT_THUMB_WIDTH: u32 = 240;
/// Keyframes without a key flag are accepted after this many packets (broken demuxers).
const MAX_NONKEY_SCAN: u32 = 600;

/// Extracts small RGBA preview images from a media file or stream.
///
/// `Send` but not `Sync`: use one extractor per thread.
pub struct ThumbnailExtractor {
    // Declared first so the demuxer closes before the decoder/scaler.
    input: format::context::Input,
    dec: ffmpeg::decoder::Video,
    index: usize,
    start_offset: Micros,
    duration: Option<Micros>,
    max_width: u32,
    scaler: Option<ScalerSlot>,
    frame: frame::Video,
    rgba: Option<frame::Video>,
    io: Arc<IoState>,
}

struct ScalerSlot {
    key: (
        format::Pixel,
        u32,
        u32,
        u32,
        u32,
        color::Space,
        color::Range,
    ),
    ctx: SendScaler,
}

impl std::fmt::Debug for ThumbnailExtractor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ThumbnailExtractor")
            .field("max_width", &self.max_width)
            .field("duration", &self.duration)
            .finish_non_exhaustive()
    }
}

impl ThumbnailExtractor {
    /// Open `uri` (path, `file://` or network URL) with the default thumbnail width.
    pub fn open(uri: &str) -> Result<Self> {
        Self::open_with(uri, DEFAULT_THUMB_WIDTH, &OpenOptions::default())
    }

    /// Open with an explicit maximum width (never upscales) and open options.
    pub fn open_with(uri: &str, max_width: u32, opts: &OpenOptions) -> Result<Self> {
        init()?;
        let kind = classify_uri(uri);
        if matches!(kind, UriKind::Synthetic | UriKind::Unknown { .. }) {
            return Err(MediaError::Unsupported(format!("no thumbnails for {uri}")));
        }
        let io = IoState::new(opts.stall_threshold);
        let input = open_url(uri, &kind, opts, &io)?;
        Self::from_input(input, max_width, io)
    }

    pub(crate) fn confined(
        input: super::ConfinedInput,
        max_width: u32,
        interrupt: InterruptHandle,
    ) -> Result<Self> {
        let (input, io) = input.open(interrupt)?;
        Self::from_input(input, max_width, io)
    }

    fn from_input(
        mut input: format::context::Input,
        max_width: u32,
        io: Arc<IoState>,
    ) -> Result<Self> {
        let (index, params) = input
            .streams()
            .best(media::Type::Video)
            .map(|s| (s.index(), s.parameters()))
            .ok_or_else(|| MediaError::Unsupported("no video stream".into()))?;

        // Only the video stream is demuxed, and only its keyframes.
        // SAFETY: `input` owns a valid AVFormatContext whose `streams` array has `nb_streams`
        // entries; we only write the plain `discard` field of each AVStream, before reading.
        unsafe {
            let ctx = input.as_mut_ptr();
            for i in 0..(*ctx).nb_streams as usize {
                let st = *(*ctx).streams.add(i);
                if st.is_null() {
                    continue;
                }
                (*st).discard = if i == index {
                    ffi::AVDiscard::AVDISCARD_NONKEY
                } else {
                    ffi::AVDiscard::AVDISCARD_ALL
                };
            }
        }

        let tb = input
            .stream(index)
            .map(|s| s.time_base())
            .unwrap_or(ffmpeg::Rational(1, 1_000_000));
        let ctx = codec::Context::from_parameters(params).map_err(ff)?;
        let mut dec = ctx.decoder();
        dec.skip_frame(ffmpeg::Discard::NonKey);
        dec.set_packet_time_base(tb);
        let dec = dec
            .video()
            .map_err(|e| MediaError::Open(format!("video decoder: {e}")))?;

        // SAFETY: valid format context; plain integer read.
        let start_time = unsafe { (*input.as_ptr()).start_time };
        let duration = input.duration();
        Ok(Self {
            input,
            dec,
            index,
            start_offset: if start_time == i64::MIN {
                0
            } else {
                start_time
            },
            duration: (duration > 0).then_some(duration),
            max_width: max_width.max(1),
            scaler: None,
            frame: frame::Video::empty(),
            rgba: None,
            io,
        })
    }

    pub(crate) fn poster(&mut self) -> Result<RgbaImage> {
        let candidates: Vec<Micros> = match self.duration() {
            Some(d) => [0.10, 0.20, 0.35, 0.50, 0.05, 0.75, 0.0]
                .iter()
                .map(|f| (d as f64 * f) as Micros)
                .collect(),
            None => vec![5_000_000, 15_000_000, 0],
        };
        let mut best: Option<(f64, RgbaImage)> = None;
        let mut last_err = None;
        for t in candidates {
            match self.thumbnail_at(t) {
                Ok(img) => {
                    let bad = poster_badness(&img);
                    if bad < 1.0 {
                        return Ok(img);
                    }
                    if best.as_ref().is_none_or(|(d, _)| bad < *d) {
                        best = Some((bad, img));
                    }
                }
                Err(e) => last_err = Some(e),
            }
        }
        best.map(|(_, img)| img)
            .ok_or_else(|| last_err.unwrap_or_else(|| MediaError::Decode("no frame".into())))
    }

    /// Duration of the media, if known.
    pub fn duration(&self) -> Option<Micros> {
        self.duration
    }

    /// Handle that aborts a blocking open/seek/read (e.g. a stalled network stream).
    pub fn interrupt_handle(&self) -> InterruptHandle {
        self.io.handle()
    }

    /// The keyframe at or before `t` (µs from media start), scaled to at most `max_width`.
    pub fn thumbnail_at(&mut self, t: Micros) -> Result<RgbaImage> {
        let t = t.clamp(0, self.duration.unwrap_or(Micros::MAX));
        match self.try_at(t) {
            Err(MediaError::Decode(_)) if t > 0 => self.try_at(t / 2),
            r => r,
        }
    }

    fn try_at(&mut self, t: Micros) -> Result<RgbaImage> {
        let ts = t + self.start_offset;
        self.io.begin_op(Some(Duration::from_secs(30)));
        let seek = self.input.seek(ts, ..ts);
        self.io.end_op();
        seek.map_err(|e| MediaError::Seek(e.to_string()))?;
        self.dec.flush();

        let mut scanned = 0u32;
        loop {
            let mut packet = ffmpeg::Packet::empty();
            self.io.begin_op(Some(Duration::from_secs(30)));
            let read = packet.read(&mut self.input);
            self.io.end_op();
            match read {
                Ok(()) => {}
                Err(ffmpeg::Error::Eof) => {
                    return Err(MediaError::Decode("no keyframe found".into()));
                }
                Err(ffmpeg::Error::InvalidData) => continue,
                Err(e) => return Err(ff(e)),
            }
            if packet.stream() != self.index {
                continue;
            }
            scanned += 1;
            if !packet.is_key() && scanned < MAX_NONKEY_SCAN {
                continue;
            }
            if self.decode_one(&packet)? {
                return self.scale_current();
            }
            if scanned >= MAX_NONKEY_SCAN {
                return Err(MediaError::Decode("no decodable keyframe".into()));
            }
        }
    }

    /// Feed one packet and try to obtain its frame (draining the decoder if it buffers).
    fn decode_one(&mut self, packet: &ffmpeg::Packet) -> Result<bool> {
        match self.dec.send_packet(packet) {
            Ok(()) => {}
            Err(ffmpeg::Error::InvalidData) => return Ok(false),
            Err(e) => return Err(ff(e)),
        }
        if self.receive()? {
            return Ok(true);
        }
        // Reordering decoders hold the frame back until more input or EOF arrives.
        match self.dec.send_eof() {
            Ok(()) | Err(ffmpeg::Error::Eof) => {}
            Err(e) => return Err(ff(e)),
        }
        let got = self.receive()?;
        self.dec.flush(); // leave the draining state
        Ok(got)
    }

    fn receive(&mut self) -> Result<bool> {
        match self.dec.receive_frame(&mut self.frame) {
            Ok(()) => Ok(true),
            Err(ffmpeg::Error::Eof) => Ok(false),
            Err(ffmpeg::Error::Other { errno }) if errno == ffmpeg::error::EAGAIN => Ok(false),
            Err(e) => Err(ff(e)),
        }
    }

    fn scale_current(&mut self) -> Result<RgbaImage> {
        let f = &self.frame;
        let (sw, sh) = (f.width(), f.height());
        if sw == 0 || sh == 0 {
            return Err(MediaError::Decode("empty frame".into()));
        }
        let dw = sw.min(self.max_width);
        let dh =
            ((u64::from(sh) * u64::from(dw) + u64::from(sw) / 2) / u64::from(sw)).max(1) as u32;
        let space = f.color_space();
        let range = f.color_range();
        let key = (f.format(), sw, sh, dw, dh, space, range);
        if self.scaler.as_ref().map(|s| s.key) != Some(key) {
            let mut ctx = scaling::Context::get(
                f.format(),
                sw,
                sh,
                format::Pixel::RGBA,
                dw,
                dh,
                scaling::Flags::AREA,
            )
            .map_err(ff)?;
            set_colorspace(&mut ctx, space, range, sh);
            self.scaler = Some(ScalerSlot {
                key,
                ctx: SendScaler {
                    key: (f.format(), sw, sh),
                    ctx,
                },
            });
            self.rgba = Some(frame::Video::new(format::Pixel::RGBA, dw, dh));
        }
        let (Some(slot), Some(out)) = (self.scaler.as_mut(), self.rgba.as_mut()) else {
            return Err(MediaError::Decode("scaler not initialised".into()));
        };
        slot.ctx.ctx.run(&self.frame, out).map_err(ff)?;

        let (w, h, stride) = (dw as usize, dh as usize, out.stride(0));
        let src = out.data(0);
        let mut data = Vec::with_capacity(w * h * 4);
        for row in 0..h {
            data.extend_from_slice(&src[row * stride..row * stride + w * 4]);
        }
        Ok(RgbaImage {
            width: dw,
            height: dh,
            data,
        })
    }
}

/// Tell swscale which YUV matrix/range the source uses (its default is BT.601 limited).
fn set_colorspace(
    ctx: &mut scaling::Context,
    space: color::Space,
    range: color::Range,
    height: u32,
) {
    let cs = match space {
        color::Space::BT709 => ffi::SWS_CS_ITU709,
        color::Space::BT470BG | color::Space::SMPTE170M => ffi::SWS_CS_ITU601,
        color::Space::BT2020NCL | color::Space::BT2020CL => ffi::SWS_CS_BT2020,
        _ if height >= 720 => ffi::SWS_CS_ITU709,
        _ => ffi::SWS_CS_ITU601,
    };
    let src_full = i32::from(matches!(range, color::Range::JPEG));
    // SAFETY: `ctx` wraps a valid SwsContext; sws_getCoefficients returns a pointer to a static
    // table valid for the process lifetime. The return value is ignored on purpose: failure only
    // means swscale keeps its default (BT.601) matrix.
    unsafe {
        let coeffs = ffi::sws_getCoefficients(cs);
        ffi::sws_setColorspaceDetails(
            ctx.as_mut_ptr(),
            coeffs,
            src_full,
            ffi::sws_getCoefficients(ffi::SWS_CS_DEFAULT),
            1,
            0,
            1 << 16,
            1 << 16,
        );
    }
}

/// Fraction of (sub-sampled) pixels that are near black.
fn dark_fraction(img: &RgbaImage) -> f64 {
    let (w, h) = (img.width as usize, img.height as usize);
    let (mut dark, mut total) = (0u32, 0u32);
    for y in (0..h).step_by(2) {
        for x in (0..w).step_by(2) {
            let p = &img.data[(y * w + x) * 4..(y * w + x) * 4 + 3];
            let luma =
                (u32::from(p[0]) * 2126 + u32::from(p[1]) * 7152 + u32::from(p[2]) * 722) / 10_000;
            dark += u32::from(luma < 24);
            total += 1;
        }
    }
    if total == 0 {
        1.0
    } else {
        f64::from(dark) / f64::from(total)
    }
}

/// How unsuitable a frame is as a poster: `>= 1.0` for near-black fades, white or flat title cards and
/// solid colours (the score then ranks the least bad fallback); `< 1.0` means "use it".
fn poster_badness(img: &RgbaImage) -> f64 {
    let (w, h) = (img.width as usize, img.height as usize);
    let (mut dark, mut bright, mut n) = (0u32, 0u32, 0u32);
    let (mut sum, mut sum_sq) = (0f64, 0f64);
    for y in (0..h).step_by(2) {
        for x in (0..w).step_by(2) {
            let p = &img.data[(y * w + x) * 4..(y * w + x) * 4 + 3];
            let luma =
                (u32::from(p[0]) * 2126 + u32::from(p[1]) * 7152 + u32::from(p[2]) * 722) / 10_000;
            dark += u32::from(luma < 24);
            bright += u32::from(luma > 232);
            sum += f64::from(luma);
            sum_sq += f64::from(luma * luma);
            n += 1;
        }
    }
    if n == 0 {
        return 2.0;
    }
    let n = f64::from(n);
    let std_dev = (sum_sq / n - (sum / n).powi(2)).max(0.0).sqrt();
    // Each term reaches 1.0 at its rejection threshold.
    let dark = f64::from(dark) / n / 0.97;
    let bright = f64::from(bright) / n / 0.80;
    let flat = if std_dev < 10.0 {
        1.0 + (10.0 - std_dev) / 10.0
    } else {
        0.0
    };
    dark.max(bright).max(flat)
}

/// Whether `img` makes a poor poster: a near-black fade, a white or flat title card, or a solid colour.
pub fn is_poor_poster(img: &RgbaImage) -> bool {
    poster_badness(img) >= 1.0
}

/// Whether `img` is (almost) entirely black, e.g. a fade-in.
pub fn is_mostly_black(img: &RgbaImage) -> bool {
    dark_fraction(img) >= 0.97
}

/// A representative still for recent-file lists: the keyframe around 10 % into the media,
/// moving on to other positions when that frame is black. `max_width` caps the width.
pub fn poster_frame(uri: &str, max_width: u32) -> Result<RgbaImage> {
    let mut ex = ThumbnailExtractor::open_with(uri, max_width, &OpenOptions::default())?;
    ex.poster()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(f: impl Fn(u32, u32) -> [u8; 3]) -> RgbaImage {
        let (width, height) = (64, 36);
        let mut data = Vec::with_capacity((width * height * 4) as usize);
        for y in 0..height {
            for x in 0..width {
                let [r, g, b] = f(x, y);
                data.extend_from_slice(&[r, g, b, 255]);
            }
        }
        RgbaImage {
            width,
            height,
            data,
        }
    }

    #[test]
    fn poster_rejects_black_white_and_flat_frames() {
        assert!(poster_badness(&image(|_, _| [0, 0, 0])) >= 1.0);
        assert!(poster_badness(&image(|_, _| [255, 255, 255])) >= 1.0);
        assert!(poster_badness(&image(|_, _| [90, 140, 200])) >= 1.0);
        // White title card with a little dark text.
        let card = image(|x, y| {
            if (20..44).contains(&x) && y == 18 {
                [0; 3]
            } else {
                [250; 3]
            }
        });
        assert!(poster_badness(&card) >= 1.0);
    }

    #[test]
    fn poster_accepts_a_detailed_frame() {
        let scene = image(|x, y| [(x * 4) as u8, (y * 7) as u8, ((x + y) * 3) as u8]);
        assert!(poster_badness(&scene) < 1.0);
    }
}
