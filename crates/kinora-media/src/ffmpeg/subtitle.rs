//! Embedded subtitle decoding (text, ASS and bitmap subtitles).
//!
//! FFmpeg converts SRT, WebVTT, mov_text, ... to ASS events, so almost everything arrives as
//! `SubtitlePayload::Text(line, true)`. Bitmap formats (PGS, VobSub, DVB, XSUB) have their
//! palette expanded to straight-alpha RGBA.

#![allow(clippy::chunks_exact_to_as_chunks)]

use std::ffi::CStr;

use ffmpeg_next::{self as ffmpeg, codec, ffi};
use kinora_core::{Micros, SubtitleEvent, SubtitlePayload, SubtitleRect};

use super::to_micros;
use crate::error::{MediaError, Result};
use crate::source::{Packet, PacketPayload, SubtitleDecoder};

pub(super) struct FfmpegSubtitleDecoder {
    dec: ffmpeg::decoder::Subtitle,
    time_base: ffmpeg::Rational,
    start_offset: Micros,
    /// Used when the decoder does not report a canvas size.
    fallback_canvas: (u32, u32),
    bitmap_codec: bool,
    header: Option<String>,
    sub: ffmpeg::Subtitle,
}

// SAFETY: the only non-`Send` member is the reusable `AVSubtitle` scratch struct, whose heap
// allocations are exclusively owned by this decoder; the decoder is moved to the subtitle
// thread once and never shared.
unsafe impl Send for FfmpegSubtitleDecoder {}

impl FfmpegSubtitleDecoder {
    pub fn new(
        params: codec::Parameters,
        time_base: ffmpeg::Rational,
        start_offset: Micros,
        fallback_canvas: (u32, u32),
    ) -> Result<Self> {
        let id = params.id();
        let header = matches!(id, codec::Id::ASS | codec::Id::SSA)
            .then(|| extradata_string(&params))
            .flatten();
        let bitmap_codec = matches!(
            id,
            codec::Id::HDMV_PGS_SUBTITLE
                | codec::Id::DVD_SUBTITLE
                | codec::Id::DVB_SUBTITLE
                | codec::Id::XSUB
        );
        let ctx = codec::Context::from_parameters(params).map_err(super::ff)?;
        let mut dec = ctx.decoder();
        dec.set_packet_time_base(time_base);
        let dec = dec
            .subtitle()
            .map_err(|e| MediaError::Open(format!("subtitle decoder: {e}")))?;
        Ok(Self {
            dec,
            time_base,
            start_offset,
            fallback_canvas,
            bitmap_codec,
            header,
            sub: ffmpeg::Subtitle::new(),
        })
    }

    fn canvas(&self) -> (u32, u32) {
        // SAFETY: the decoder owns a valid AVCodecContext; only plain integers are read.
        let (w, h) = unsafe {
            let p = self.dec.as_ptr();
            ((*p).width, (*p).height)
        };
        if w > 0 && h > 0 {
            (w as u32, h as u32)
        } else {
            self.fallback_canvas
        }
    }

    /// Turn the freshly decoded `self.sub` into events.
    fn convert(&mut self, pkt: &ffmpeg::Packet, out: &mut Vec<SubtitleEvent>) {
        let canvas = self.canvas();
        // SAFETY: `sub` was filled by a successful avcodec_decode_subtitle2 and has not been
        // freed yet; the pointer is valid for reads for the duration of this function.
        let s: &ffi::AVSubtitle = unsafe { &*self.sub.as_ptr() };

        let pkt_pts = pkt
            .pts()
            .or(pkt.dts())
            .map(|t| to_micros(t, self.time_base));
        let base = (s.pts != ffi::AV_NOPTS_VALUE)
            .then_some(s.pts)
            .or(pkt_pts)
            .unwrap_or(0);
        let start = base + Micros::from(s.start_display_time) * 1000 - self.start_offset;
        let end = if s.end_display_time != 0 && s.end_display_time != u32::MAX {
            base + Micros::from(s.end_display_time) * 1000 - self.start_offset
        } else if pkt.duration() > 0 {
            start + to_micros(pkt.duration(), self.time_base)
        } else {
            Micros::MAX
        };

        let rects: &[*mut ffi::AVSubtitleRect] = if s.num_rects > 0 && !s.rects.is_null() {
            // SAFETY: FFmpeg guarantees `rects` points to `num_rects` valid pointers.
            unsafe { std::slice::from_raw_parts(s.rects, s.num_rects as usize) }
        } else {
            &[]
        };

        let mut bitmaps = Vec::new();
        for &r in rects {
            if r.is_null() {
                continue;
            }
            // SAFETY: non-null rect pointer owned by `sub`, valid until avsubtitle_free.
            let r = unsafe { &*r };
            match r.type_ {
                ffi::AVSubtitleType::SUBTITLE_ASS => {
                    if let Some(t) = cstr(r.ass) {
                        out.push(SubtitleEvent {
                            start,
                            end,
                            payload: SubtitlePayload::Text(t, true),
                        });
                    }
                }
                ffi::AVSubtitleType::SUBTITLE_TEXT => {
                    if let Some(t) = cstr(r.text) {
                        out.push(SubtitleEvent {
                            start,
                            end,
                            payload: SubtitlePayload::Text(t, false),
                        });
                    }
                }
                ffi::AVSubtitleType::SUBTITLE_BITMAP => {
                    if let Some(b) = bitmap_rect(r) {
                        bitmaps.push(b);
                    }
                }
                _ => {}
            }
        }
        if !bitmaps.is_empty() || (self.bitmap_codec && rects.is_empty()) {
            // An empty rect list from a bitmap codec clears the screen.
            out.push(SubtitleEvent {
                start,
                end,
                payload: SubtitlePayload::Bitmap {
                    rects: bitmaps,
                    canvas_w: canvas.0,
                    canvas_h: canvas.1,
                },
            });
        }
    }
}

fn cstr(p: *const std::ffi::c_char) -> Option<String> {
    if p.is_null() {
        return None;
    }
    // SAFETY: FFmpeg stores NUL-terminated strings in text/ASS rects; `p` is non-null.
    Some(unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned())
}

fn extradata_string(params: &codec::Parameters) -> Option<String> {
    // SAFETY: `params` owns a valid AVCodecParameters; extradata is `extradata_size` bytes.
    let bytes = unsafe {
        let p = params.as_ptr();
        let (d, n) = ((*p).extradata, (*p).extradata_size);
        if d.is_null() || n <= 0 {
            return None;
        }
        std::slice::from_raw_parts(d, n as usize)
    };
    Some(
        String::from_utf8_lossy(bytes)
            .trim_end_matches('\0')
            .to_string(),
    )
}

/// Expand a PAL8 bitmap rect to RGBA.
fn bitmap_rect(r: &ffi::AVSubtitleRect) -> Option<SubtitleRect> {
    let (w, h) = (usize::try_from(r.w).ok()?, usize::try_from(r.h).ok()?);
    let stride = usize::try_from(r.linesize[0]).ok()?;
    let colors = usize::try_from(r.nb_colors).ok()?.min(256);
    if w == 0 || h == 0 || stride < w || r.data[0].is_null() || r.data[1].is_null() || colors == 0 {
        return None;
    }
    // SAFETY: a PAL8 rect holds `h` rows of `stride` bytes (the last row only needs `w`) and a
    // palette of `nb_colors` 32-bit entries; both pointers were checked for null above.
    let (idx, pal) = unsafe {
        (
            std::slice::from_raw_parts(r.data[0], stride * (h - 1) + w),
            std::slice::from_raw_parts(r.data[1], colors * 4),
        )
    };
    // Palette entries are native-endian 0xAARRGGBB words.
    let mut lut = [[0u8; 4]; 256];
    for (dst, c) in lut.iter_mut().zip(pal.chunks_exact(4)) {
        let v = u32::from_ne_bytes([c[0], c[1], c[2], c[3]]);
        *dst = [(v >> 16) as u8, (v >> 8) as u8, v as u8, (v >> 24) as u8];
    }
    let mut rgba = Vec::with_capacity(w * h * 4);
    for row in 0..h {
        for &i in &idx[row * stride..row * stride + w] {
            // Out-of-palette indices stay fully transparent.
            rgba.extend_from_slice(if usize::from(i) < colors {
                &lut[usize::from(i)]
            } else {
                &[0, 0, 0, 0]
            });
        }
    }
    Some(SubtitleRect {
        x: r.x.max(0) as u32,
        y: r.y.max(0) as u32,
        w: w as u32,
        h: h as u32,
        rgba,
    })
}

impl SubtitleDecoder for FfmpegSubtitleDecoder {
    fn decode(&mut self, packet: Packet, out: &mut Vec<SubtitleEvent>) -> Result<()> {
        let PacketPayload::Ffmpeg(pkt) = packet.payload else {
            return Err(MediaError::Decode("not an FFmpeg packet".into()));
        };
        let got = self.dec.decode(&pkt, &mut self.sub).map_err(super::ff)?;
        if got {
            self.convert(&pkt, out);
        }
        // SAFETY: `sub` is a valid AVSubtitle (zeroed or filled by the decoder); avsubtitle_free
        // releases its rects and resets it so it can be reused for the next packet.
        unsafe { ffi::avsubtitle_free(self.sub.as_mut_ptr()) };
        Ok(())
    }

    fn flush(&mut self) {
        self.dec.flush();
    }

    fn header(&self) -> Option<String> {
        self.header.clone()
    }
}

impl Drop for FfmpegSubtitleDecoder {
    fn drop(&mut self) {
        // SAFETY: see `decode`; frees anything left if decoding was interrupted mid-way.
        unsafe { ffi::avsubtitle_free(self.sub.as_mut_ptr()) };
    }
}
