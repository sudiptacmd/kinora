//! Raw camera frame -> I420, and cover-crop scaling.

use zune_core::bytestream::ZCursor;
use zune_core::colorspace::ColorSpace;
use zune_core::options::DecoderOptions;
use zune_jpeg::JpegDecoder;

use crate::frame::{I420Frame, RawFormat, RawFrame};
use crate::source::CameraError;

/// Largest camera frame accepted (guards the MJPEG decoder and buffer sizes).
const MAX_DIM: u32 = 4096;

fn bad(msg: impl Into<String>) -> CameraError {
    CameraError::Other(msg.into())
}

/// Convert any [`RawFrame`] to I420 (limited-range BT.601, even dimensions).
pub fn to_i420(raw: &RawFrame) -> Result<I420Frame, CameraError> {
    let (w, h) = (raw.width, raw.height);
    if w < 2 || h < 2 || w > MAX_DIM || h > MAX_DIM {
        return Err(bad(format!("unsupported camera frame size {w}x{h}")));
    }
    let (ew, eh) = (w & !1, h & !1);
    let (wu, hu, ewu, ehu) = (w as usize, h as usize, ew as usize, eh as usize);
    let need = |n: usize| -> Result<(), CameraError> {
        if raw.data.len() < n {
            Err(bad(format!(
                "short {:?} frame: {} bytes, need {n}",
                raw.format,
                raw.data.len()
            )))
        } else {
            Ok(())
        }
    };
    let d = &raw.data;
    let mut out = I420Frame::black(ew, eh);
    match raw.format {
        RawFormat::I420 => {
            need(wu * hu + 2 * (wu / 2) * (hu / 2))?;
            let (cw, ch) = (wu / 2, hu / 2);
            copy_rect(d, wu, ewu, ehu, &mut out.y);
            copy_rect(&d[wu * hu..], cw, ewu / 2, ehu / 2, &mut out.u);
            copy_rect(&d[wu * hu + cw * ch..], cw, ewu / 2, ehu / 2, &mut out.v);
        }
        RawFormat::Nv12 => {
            need(wu * hu + wu * hu.div_ceil(2))?;
            copy_rect(d, wu, ewu, ehu, &mut out.y);
            let uv = &d[wu * hu..];
            for r in 0..ehu / 2 {
                for c in 0..ewu / 2 {
                    out.u[r * (ewu / 2) + c] = uv[r * wu + 2 * c];
                    out.v[r * (ewu / 2) + c] = uv[r * wu + 2 * c + 1];
                }
            }
        }
        RawFormat::Yuyv => {
            need(wu * 2 * hu)?;
            let stride = wu * 2;
            for r in 0..ehu {
                for c in 0..ewu {
                    out.y[r * ewu + c] = d[r * stride + c * 2];
                }
            }
            for r in 0..ehu / 2 {
                for c in 0..ewu / 2 {
                    let a = r * 2 * stride + c * 4;
                    let b = (r * 2 + 1) * stride + c * 4;
                    out.u[r * (ewu / 2) + c] = avg2(d[a + 1], d[b + 1]);
                    out.v[r * (ewu / 2) + c] = avg2(d[a + 3], d[b + 3]);
                }
            }
        }
        RawFormat::Gray => {
            need(wu * hu)?;
            copy_rect(d, wu, ewu, ehu, &mut out.y);
            for y in &mut out.y {
                *y = (16 + (u32::from(*y) * 219 + 127) / 255) as u8;
            }
        }
        RawFormat::Rgb => {
            need(wu * hu * 3)?;
            rgb_to_i420(d, wu, ewu, ehu, false, &mut out);
        }
        RawFormat::Bgr => {
            need(wu * hu * 3)?;
            rgb_to_i420(d, wu, ewu, ehu, true, &mut out);
        }
        RawFormat::Mjpeg => return mjpeg_to_i420(d),
    }
    Ok(out)
}

fn avg2(a: u8, b: u8) -> u8 {
    ((u16::from(a) + u16::from(b) + 1) >> 1) as u8
}

fn copy_rect(src: &[u8], src_stride: usize, w: usize, h: usize, dst: &mut [u8]) {
    for r in 0..h {
        dst[r * w..(r + 1) * w].copy_from_slice(&src[r * src_stride..r * src_stride + w]);
    }
}

fn mjpeg_to_i420(data: &[u8]) -> Result<I420Frame, CameraError> {
    let options = DecoderOptions::default()
        .jpeg_set_out_colorspace(ColorSpace::RGB)
        .set_max_width(MAX_DIM as usize)
        .set_max_height(MAX_DIM as usize)
        .set_strict_mode(false);
    let mut dec = JpegDecoder::new_with_options(ZCursor::new(data), options);
    dec.decode_headers()
        .map_err(|e| bad(format!("MJPEG header: {e:?}")))?;
    let info = dec.info().ok_or_else(|| bad("MJPEG: missing info"))?;
    let (w, h) = (usize::from(info.width), usize::from(info.height));
    if w < 2 || h < 2 {
        return Err(bad("MJPEG frame too small"));
    }
    let px = dec.decode().map_err(|e| bad(format!("MJPEG: {e:?}")))?;
    if px.len() < w * h * 3 {
        return Err(bad("MJPEG: short decode"));
    }
    let (ew, eh) = (w & !1, h & !1);
    let mut out = I420Frame::black(ew as u32, eh as u32);
    rgb_to_i420(&px, w, ew, eh, false, &mut out);
    Ok(out)
}

/// Packed 24-bit RGB/BGR (row stride `stride_px * 3`) to I420 with 2x2 chroma averaging.
fn rgb_to_i420(src: &[u8], stride_px: usize, w: usize, h: usize, bgr: bool, out: &mut I420Frame) {
    let (ri, bi) = if bgr { (2, 0) } else { (0, 2) };
    let px = |r: usize, c: usize| -> (i32, i32, i32) {
        let o = (r * stride_px + c) * 3;
        (
            i32::from(src[o + ri]),
            i32::from(src[o + 1]),
            i32::from(src[o + bi]),
        )
    };
    for r in 0..h {
        for c in 0..w {
            let (rr, gg, bb) = px(r, c);
            out.y[r * w + c] =
                (((66 * rr + 129 * gg + 25 * bb + 128) >> 8) + 16).clamp(0, 255) as u8;
        }
    }
    for r in 0..h / 2 {
        for c in 0..w / 2 {
            let (mut sr, mut sg, mut sb) = (0, 0, 0);
            for (dr, dc) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
                let (rr, gg, bb) = px(r * 2 + dr, c * 2 + dc);
                sr += rr;
                sg += gg;
                sb += bb;
            }
            let (rr, gg, bb) = ((sr + 2) >> 2, (sg + 2) >> 2, (sb + 2) >> 2);
            out.u[r * (w / 2) + c] =
                (((-38 * rr - 74 * gg + 112 * bb + 128) >> 8) + 128).clamp(0, 255) as u8;
            out.v[r * (w / 2) + c] =
                (((112 * rr - 94 * gg - 18 * bb + 128) >> 8) + 128).clamp(0, 255) as u8;
        }
    }
}

/// Fixed-point weight precision (weights of one output sample sum to `1 << WBITS`).
const WBITS: u32 = 12;

/// For every output index along one axis: (first source index, weights...).
struct Axis {
    first: Vec<u32>,
    off: Vec<u32>,
    w: Vec<u32>,
}

/// Map `n_out` samples onto `n_src` samples starting at `origin`. Downscaling uses a box
/// filter over the covered source span; upscaling interpolates linearly between the two
/// nearest source samples.
fn axis(origin: usize, n_src: usize, n_out: usize) -> Axis {
    let scale = n_src as f64 / n_out as f64;
    let mut a = Axis {
        first: Vec::with_capacity(n_out),
        off: Vec::with_capacity(n_out + 1),
        w: Vec::new(),
    };
    for o in 0..n_out {
        a.off.push(a.w.len() as u32);
        let mut taps: Vec<(usize, f64)> = Vec::new();
        if scale > 1.0 {
            let (s, e) = (o as f64 * scale, (o as f64 + 1.0) * scale);
            let mut i = s.floor() as usize;
            while (i as f64) < e && i < n_src {
                let cover = e.min(i as f64 + 1.0) - s.max(i as f64);
                if cover > 0.0 {
                    taps.push((i, cover));
                }
                i += 1;
            }
        } else {
            let centre = (o as f64 + 0.5) * scale - 0.5;
            let i0 = centre.floor();
            let f = centre - i0;
            let (i0, i1) = (
                (i0.max(0.0) as usize).min(n_src - 1),
                ((i0 + 1.0).max(0.0) as usize).min(n_src - 1),
            );
            if i0 == i1 {
                taps.push((i0, 1.0));
            } else {
                taps.push((i0, 1.0 - f));
                taps.push((i1, f));
            }
        }
        let total: f64 = taps.iter().map(|t| t.1).sum();
        let mut ws: Vec<u32> = taps
            .iter()
            .map(|t| (t.1 / total * f64::from(1u32 << WBITS)).round() as u32)
            .collect();
        // Make the weights sum exactly to 1 << WBITS.
        let sum: u32 = ws.iter().sum();
        let big = (0..ws.len()).max_by_key(|i| ws[*i]).unwrap_or(0);
        ws[big] = ws[big] + (1 << WBITS) - sum;
        a.first.push((origin + taps[0].0) as u32);
        a.w.extend(ws);
    }
    a.off.push(a.w.len() as u32);
    a
}

#[allow(clippy::too_many_arguments)]
fn resize_plane(
    src: &[u8],
    stride: usize,
    crop: (usize, usize, usize, usize), // x, y, w, h
    dw: usize,
    dh: usize,
    dst: &mut [u8],
) {
    let (cx, cy, cw, ch) = crop;
    let ax = axis(cx, cw, dw);
    let ay = axis(cy, ch, dh);
    // Vertical pass first (contiguous rows, vectorises, halves the data for 2:1 downscales) ...
    let mut tmp = vec![0u8; cw * dh];
    let mut acc = vec![0u32; cw];
    for o in 0..dh {
        let (s, e) = (ay.off[o] as usize, ay.off[o + 1] as usize);
        let first = ay.first[o] as usize;
        acc.fill(1 << (WBITS - 1));
        for (k, w) in ay.w[s..e].iter().enumerate() {
            let row = &src[(first + k) * stride + cx..(first + k) * stride + cx + cw];
            for (a, p) in acc.iter_mut().zip(row) {
                *a += u32::from(*p) * w;
            }
        }
        for (d, a) in tmp[o * cw..(o + 1) * cw].iter_mut().zip(&acc) {
            *d = (*a >> WBITS) as u8;
        }
    }
    // ... then the horizontal pass over the already reduced rows.
    for o in 0..dh {
        let row = &tmp[o * cw..(o + 1) * cw];
        let out = &mut dst[o * dw..(o + 1) * dw];
        for (x, d) in out.iter_mut().enumerate() {
            let (s, e) = (ax.off[x] as usize, ax.off[x + 1] as usize);
            let first = ax.first[x] as usize - cx;
            let ws = &ax.w[s..e];
            let px = &row[first..first + ws.len()];
            let sum: u32 = px.iter().zip(ws).map(|(p, w)| u32::from(*p) * w).sum();
            *d = ((sum + (1 << (WBITS - 1))) >> WBITS) as u8;
        }
    }
}

/// Scale `src` to `dw` x `dh` (both even): center-crop to the target aspect ratio first, then
/// box-filter (downscale) or interpolate (upscale). Returns a clone when the size already
/// matches.
pub fn scale_cover(src: &I420Frame, dw: u32, dh: u32) -> I420Frame {
    let (dw, dh) = (dw.max(2) & !1, dh.max(2) & !1);
    if src.width == dw && src.height == dh {
        return src.clone();
    }
    let (sw, sh) = (src.width as usize, src.height as usize);
    // Crop rect with the destination aspect, even-aligned.
    let (mut cw, mut ch) = (sw, sh);
    if sw as u64 * dh as u64 > sh as u64 * dw as u64 {
        cw = ((sh as u64 * dw as u64 / dh as u64) as usize) & !1;
    } else {
        ch = ((sw as u64 * dh as u64 / dw as u64) as usize) & !1;
    }
    let (cw, ch) = (cw.max(2), ch.max(2));
    let (cx, cy) = (((sw - cw) / 2) & !1, ((sh - ch) / 2) & !1);
    let mut out = I420Frame::black(dw, dh);
    let (dwu, dhu) = (dw as usize, dh as usize);
    resize_plane(&src.y, sw, (cx, cy, cw, ch), dwu, dhu, &mut out.y);
    let crop_c = (cx / 2, cy / 2, cw / 2, ch / 2);
    resize_plane(&src.u, sw / 2, crop_c, dwu / 2, dhu / 2, &mut out.u);
    resize_plane(&src.v, sw / 2, crop_c, dwu / 2, dhu / 2, &mut out.v);
    out
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    fn raw(format: RawFormat, w: u32, h: u32, data: Vec<u8>) -> RawFrame {
        RawFrame {
            width: w,
            height: h,
            format,
            data,
            captured: Instant::now(),
        }
    }

    #[test]
    fn i420_passthrough_and_odd_crop() {
        let (w, h) = (7u32, 5u32);
        let (wu, hu) = (w as usize, h as usize);
        let mut d = vec![50u8; wu * hu];
        d.extend(vec![100u8; (wu / 2) * (hu / 2)]);
        d.extend(vec![200u8; (wu / 2) * (hu / 2)]);
        let f = to_i420(&raw(RawFormat::I420, w, h, d)).unwrap();
        assert_eq!((f.width, f.height), (6, 4));
        f.validate().unwrap();
        assert!(f.y.iter().all(|v| *v == 50));
        assert!(f.u.iter().all(|v| *v == 100) && f.v.iter().all(|v| *v == 200));
    }

    #[test]
    fn nv12_and_yuyv_match() {
        let (w, h) = (8usize, 4usize);
        let y: Vec<u8> = (0..w * h).map(|i| (i * 3) as u8).collect();
        let mut nv = y.clone();
        for r in 0..h / 2 {
            for c in 0..w / 2 {
                nv.push((r * 10 + c) as u8);
                nv.push((r * 10 + c + 100) as u8);
            }
        }
        let mut yuyv = Vec::new();
        for r in 0..h {
            for c in 0..w / 2 {
                yuyv.extend([
                    y[r * w + 2 * c],
                    ((r / 2) * 10 + c) as u8,
                    y[r * w + 2 * c + 1],
                    ((r / 2) * 10 + c + 100) as u8,
                ]);
            }
        }
        let a = to_i420(&raw(RawFormat::Nv12, w as u32, h as u32, nv)).unwrap();
        let b = to_i420(&raw(RawFormat::Yuyv, w as u32, h as u32, yuyv)).unwrap();
        assert_eq!(a, b);
    }

    #[test]
    fn rgb_primaries() {
        let mut d = Vec::new();
        for _ in 0..4 {
            d.extend([255u8, 0, 0]);
        }
        let f = to_i420(&raw(RawFormat::Rgb, 2, 2, d.clone())).unwrap();
        assert!((i32::from(f.y[0]) - 82).abs() <= 1);
        assert!((i32::from(f.v[0]) - 240).abs() <= 1);
        // The same bytes read as BGR are blue.
        let g = to_i420(&raw(RawFormat::Bgr, 2, 2, d)).unwrap();
        assert!((i32::from(g.u[0]) - 240).abs() <= 1);
    }

    #[test]
    fn mjpeg_decodes_to_the_right_colours() {
        // A 64x48 JPEG, left half red, right half blue.
        let (w, h) = (64u32, 48u32);
        let mut rgb = Vec::new();
        for _ in 0..h {
            for x in 0..w {
                rgb.extend(if x < w / 2 {
                    [220u8, 20, 20]
                } else {
                    [20u8, 20, 220]
                });
            }
        }
        let mut jpg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpg, 95)
            .encode(&rgb, w, h, image::ExtendedColorType::Rgb8)
            .unwrap();
        let f = to_i420(&raw(RawFormat::Mjpeg, w, h, jpg)).unwrap();
        assert_eq!((f.width, f.height), (64, 48));
        // Red: V high, U low; blue: U high, V low.
        let (cw, _) = (32usize, 24usize);
        assert!(f.v[10 * cw + 4] > 170 && f.u[10 * cw + 4] < 120);
        assert!(f.u[10 * cw + 28] > 170 && f.v[10 * cw + 28] < 120);
    }

    #[test]
    fn short_and_bad_frames_error() {
        assert!(to_i420(&raw(RawFormat::Nv12, 8, 8, vec![0; 10])).is_err());
        assert!(to_i420(&raw(RawFormat::Mjpeg, 8, 8, vec![1, 2, 3])).is_err());
        assert!(to_i420(&raw(RawFormat::I420, 0, 0, vec![])).is_err());
    }

    #[test]
    fn scale_cover_crops_to_aspect_and_preserves_flat_colour() {
        let src = I420Frame::solid(640, 480, 120, 90, 160);
        let out = scale_cover(&src, 320, 180);
        assert_eq!((out.width, out.height), (320, 180));
        out.validate().unwrap();
        assert!(out.y.iter().all(|v| *v == 120));
        assert!(out.u.iter().all(|v| *v == 90) && out.v.iter().all(|v| *v == 160));
    }

    #[test]
    fn scale_cover_crop_picks_the_middle() {
        // 4:3 source, top third white, middle third black, bottom third white; cover to 16:9
        // keeps the middle band only.
        let mut src = I420Frame::black(640, 480);
        for r in 0..480usize {
            let v = if (160..320).contains(&r) { 16 } else { 235 };
            src.y[r * 640..(r + 1) * 640].fill(v);
        }
        let out = scale_cover(&src, 320, 180);
        // Crop is 640x360 centred (rows 60..420): the black band covers source rows 160..320,
        // so output rows 50..130 are dark and the very top/bottom are bright.
        assert!(out.y[0] > 200 && out.y[179 * 320] > 200);
        assert!(out.y[90 * 320] < 40);
    }

    #[test]
    fn scale_up_interpolates() {
        let mut src = I420Frame::black(2, 2);
        src.y = vec![0, 255, 0, 255];
        let out = scale_cover(&src, 8, 8);
        assert_eq!(out.y[0], 0);
        assert_eq!(out.y[7], 255);
        assert!(out.y[3] > 0 && out.y[3] < 255);
    }
}

#[cfg(test)]
mod perf {
    use super::*;

    #[test]
    #[ignore = "measurement"]
    fn scale_speed() {
        let src = I420Frame::solid(1280, 720, 100, 120, 130);
        let t = std::time::Instant::now();
        for _ in 0..100 {
            std::hint::black_box(scale_cover(&src, 640, 360));
        }
        eprintln!("720p->360p: {:?} per frame", t.elapsed() / 100);
        let t = std::time::Instant::now();
        for _ in 0..100 {
            std::hint::black_box(scale_cover(&src, 320, 180));
        }
        eprintln!("720p->180p: {:?} per frame", t.elapsed() / 100);
    }
}
