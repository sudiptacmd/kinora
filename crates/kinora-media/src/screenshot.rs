//! Screenshots: decoded `VideoFrame` -> RGBA8 -> PNG (pure Rust, no FFmpeg needed).
//!
//! YUV is converted with the frame's own matrix (BT.601 / BT.709 / BT.2020 non-constant
//! luminance) and range (limited / full). Chroma is upsampled with nearest neighbour, which is
//! plenty for a still. HDR (PQ/HLG) frames are not tone mapped: they come out flat, like the
//! bit depth reduction of the raw signal.

#![allow(clippy::chunks_exact_to_as_chunks)]

use std::io::{BufWriter, Write};
use std::path::Path;

use kinora_core::{ColorRange, ColorSpace, PixelFormat, RgbaImage, VideoFrame};

use crate::error::{MediaError, Result};

/// `(Kr, Kb)` luma weights of a colour matrix.
fn weights(cs: ColorSpace) -> (f64, f64) {
    match cs {
        ColorSpace::Bt601 => (0.299, 0.114),
        ColorSpace::Bt709 => (0.2126, 0.0722),
        ColorSpace::Bt2020 => (0.2627, 0.0593),
    }
}

/// Fixed-point (Q16) YCbCr -> RGB coefficients producing 8-bit output from `bits`-bit samples.
struct Matrix {
    y_off: i32,
    y_mul: i32,
    c_mid: i32,
    rv: i32,
    gu: i32,
    gv: i32,
    bu: i32,
}

impl Matrix {
    fn new(cs: ColorSpace, range: ColorRange, bits: u32) -> Self {
        let (kr, kb) = weights(cs);
        let kg = 1.0 - kr - kb;
        let shift = f64::from(1u32 << (bits - 8));
        let (y_off, y_range, c_range) = match range {
            ColorRange::Limited => (16.0 * shift, 219.0 * shift, 224.0 * shift),
            ColorRange::Full => (0.0, f64::from((1u32 << bits) - 1), f64::from((1u32 << bits) - 1)),
        };
        let q = 65536.0;
        let ys = 255.0 / y_range;
        let cs_ = 255.0 / c_range;
        Self {
            y_off: y_off as i32,
            y_mul: (q * ys).round() as i32,
            c_mid: 128 << (bits - 8),
            rv: (q * cs_ * 2.0 * (1.0 - kr)).round() as i32,
            bu: (q * cs_ * 2.0 * (1.0 - kb)).round() as i32,
            gu: (q * cs_ * 2.0 * kb * (1.0 - kb) / kg).round() as i32,
            gv: (q * cs_ * 2.0 * kr * (1.0 - kr) / kg).round() as i32,
        }
    }

    #[inline(always)]
    fn rgb(&self, y: i32, u: i32, v: i32) -> [u8; 3] {
        let yy = (y - self.y_off) * self.y_mul + 32768;
        let (cb, cr) = (u - self.c_mid, v - self.c_mid);
        let r = (yy + self.rv * cr) >> 16;
        let g = (yy - self.gu * cb - self.gv * cr) >> 16;
        let b = (yy + self.bu * cb) >> 16;
        [
            r.clamp(0, 255) as u8,
            g.clamp(0, 255) as u8,
            b.clamp(0, 255) as u8,
        ]
    }
}

/// Convert a decoded frame to straight-alpha RGBA8 (NV12, I420, P010 and RGBA8 inputs).
///
/// Malformed frames (planes shorter than the geometry implies) yield black for the missing
/// parts instead of panicking.
pub fn frame_to_rgba(frame: &VideoFrame) -> RgbaImage {
    let (w, h) = (frame.width as usize, frame.height as usize);
    let mut data = vec![0u8; w * h * 4];
    for px in data.chunks_exact_mut(4) {
        px[3] = 255;
    }
    if w == 0 || h == 0 {
        return RgbaImage {
            width: frame.width,
            height: frame.height,
            data,
        };
    }
    match frame.format {
        PixelFormat::Rgba8 => {
            if let Some(p) = frame.planes.first() {
                let stride = p.stride as usize;
                for (y, dst) in data.chunks_exact_mut(w * 4).enumerate() {
                    if let Some(src) = p.data.get(y * stride..y * stride + w * 4) {
                        dst.copy_from_slice(src);
                    }
                }
            }
        }
        PixelFormat::Nv12 | PixelFormat::I420 | PixelFormat::P010 => yuv_to_rgba(frame, &mut data),
    }
    RgbaImage {
        width: frame.width,
        height: frame.height,
        data,
    }
}

fn yuv_to_rgba(frame: &VideoFrame, out: &mut [u8]) {
    let (w, h) = (frame.width as usize, frame.height as usize);
    let high = frame.format == PixelFormat::P010;
    let bits = if high { 10 } else { 8 };
    let m = Matrix::new(frame.color_space, frame.color_range, bits);
    let Some(yp) = frame.planes.first() else {
        return;
    };
    let ys = yp.stride as usize;
    let bps = if high { 2 } else { 1 };

    // Sample accessors; `None` rows leave the pixel black.
    let sample = |buf: &[u8], idx: usize| -> i32 {
        if high {
            // P010: 10 significant bits in the high bits of a little-endian 16-bit word.
            i32::from(u16::from_le_bytes([buf[idx * 2], buf[idx * 2 + 1]]) >> 6)
        } else {
            i32::from(buf[idx])
        }
    };

    for (row, dst) in out.chunks_exact_mut(w * 4).enumerate().take(h) {
        let Some(yrow) = yp.data.get(row * ys..row * ys + w * bps) else {
            continue;
        };
        let cy = row / 2;
        match frame.format {
            PixelFormat::I420 => {
                let (Some(up), Some(vp)) = (frame.planes.get(1), frame.planes.get(2)) else {
                    continue;
                };
                let (us, vs) = (up.stride as usize, vp.stride as usize);
                let cw = w.div_ceil(2);
                let (Some(urow), Some(vrow)) = (
                    up.data.get(cy * us..cy * us + cw),
                    vp.data.get(cy * vs..cy * vs + cw),
                ) else {
                    continue;
                };
                for (x, px) in dst.chunks_exact_mut(4).enumerate() {
                    let rgb = m.rgb(i32::from(yrow[x]), i32::from(urow[x / 2]), i32::from(vrow[x / 2]));
                    px[..3].copy_from_slice(&rgb);
                }
            }
            _ => {
                let Some(cp) = frame.planes.get(1) else {
                    continue;
                };
                let cs = cp.stride as usize;
                let cw = w.div_ceil(2) * 2;
                let Some(crow) = cp.data.get(cy * cs..cy * cs + cw * bps) else {
                    continue;
                };
                for (x, px) in dst.chunks_exact_mut(4).enumerate() {
                    let c = x / 2 * 2;
                    let rgb = m.rgb(sample(yrow, x), sample(crow, c), sample(crow, c + 1));
                    px[..3].copy_from_slice(&rgb);
                }
            }
        }
    }
}

/// Encode `img` as an 8-bit RGBA PNG into memory.
pub fn encode_png(img: &RgbaImage) -> Result<Vec<u8>> {
    let mut buf = Vec::new();
    write_png(img, &mut buf)?;
    Ok(buf)
}

/// Write `img` as a PNG file (parent directory must exist).
pub fn save_png(img: &RgbaImage, path: impl AsRef<Path>) -> Result<()> {
    let file = std::fs::File::create(path.as_ref())?;
    let mut w = BufWriter::new(file);
    write_png(img, &mut w)?;
    w.flush()?;
    Ok(())
}

/// Convert `frame` and save it as a PNG (the "screenshot" action).
pub fn save_frame_png(frame: &VideoFrame, path: impl AsRef<Path>) -> Result<()> {
    save_png(&frame_to_rgba(frame), path)
}

fn write_png<W: Write>(img: &RgbaImage, sink: W) -> Result<()> {
    let expected = img.width as usize * img.height as usize * 4;
    if img.width == 0 || img.height == 0 || img.data.len() != expected {
        return Err(MediaError::Decode(format!(
            "invalid image: {}x{} with {} bytes",
            img.width,
            img.height,
            img.data.len()
        )));
    }
    let mut enc = png::Encoder::new(sink, img.width, img.height);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(png::Compression::Fast);
    let mut writer = enc
        .write_header()
        .map_err(|e| MediaError::Decode(format!("png: {e}")))?;
    writer
        .write_image_data(&img.data)
        .map_err(|e| MediaError::Decode(format!("png: {e}")))?;
    writer
        .finish()
        .map_err(|e| MediaError::Decode(format!("png: {e}")))
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;
    use kinora_core::Plane;

    use super::*;

    fn nv12(y: u8, u: u8, v: u8, cs: ColorSpace, range: ColorRange) -> VideoFrame {
        let (w, h) = (4u32, 4u32);
        VideoFrame {
            pts: 0,
            width: w,
            height: h,
            format: PixelFormat::Nv12,
            color_space: cs,
            color_range: range,
            planes: vec![
                Plane {
                    data: Bytes::from(vec![y; 16]),
                    stride: 4,
                },
                Plane {
                    data: Bytes::from([u, v].repeat(4)),
                    stride: 4,
                },
            ],
        }
    }

    fn px(img: &RgbaImage) -> [u8; 4] {
        [img.data[0], img.data[1], img.data[2], img.data[3]]
    }

    #[test]
    fn limited_range_black_white_grey() {
        let l = ColorRange::Limited;
        assert_eq!(px(&frame_to_rgba(&nv12(16, 128, 128, ColorSpace::Bt709, l))), [0, 0, 0, 255]);
        assert_eq!(
            px(&frame_to_rgba(&nv12(235, 128, 128, ColorSpace::Bt709, l))),
            [255, 255, 255, 255]
        );
        let g = px(&frame_to_rgba(&nv12(126, 128, 128, ColorSpace::Bt601, l)));
        assert!((g[0] as i32 - 128).abs() <= 1 && g[0] == g[1] && g[1] == g[2]);
    }

    #[test]
    fn full_range_differs_from_limited() {
        let full = frame_to_rgba(&nv12(235, 128, 128, ColorSpace::Bt709, ColorRange::Full));
        assert_eq!(px(&full), [235, 235, 235, 255]);
    }

    #[test]
    fn matrices_differ_for_saturated_colour() {
        // Pure-ish red in YCbCr limited range: Cr high.
        let l = ColorRange::Limited;
        let a = px(&frame_to_rgba(&nv12(81, 90, 240, ColorSpace::Bt601, l)));
        let b = px(&frame_to_rgba(&nv12(81, 90, 240, ColorSpace::Bt709, l)));
        assert!(a[0] > 200 && a[1] < 40 && a[2] < 40, "bt601 red: {a:?}");
        assert_ne!(a, b);
    }

    #[test]
    fn bt709_red_primary() {
        // BT.709 limited-range red: Y=63 Cb=102 Cr=240.
        let p = px(&frame_to_rgba(&nv12(63, 102, 240, ColorSpace::Bt709, ColorRange::Limited)));
        assert!(p[0] >= 250 && p[1] <= 5 && p[2] <= 5, "{p:?}");
    }

    #[test]
    fn i420_and_p010_match_nv12() {
        let (y, u, v) = (120u8, 100u8, 160u8);
        let base = nv12(y, u, v, ColorSpace::Bt709, ColorRange::Limited);
        let i420 = VideoFrame {
            format: PixelFormat::I420,
            planes: vec![
                base.planes[0].clone(),
                Plane {
                    data: Bytes::from(vec![u; 4]),
                    stride: 2,
                },
                Plane {
                    data: Bytes::from(vec![v; 4]),
                    stride: 2,
                },
            ],
            ..base.clone()
        };
        let word = |s: u8| (u16::from(s) << 8).to_le_bytes();
        let p010 = VideoFrame {
            format: PixelFormat::P010,
            planes: vec![
                Plane {
                    data: Bytes::from([word(y)].repeat(16).concat()),
                    stride: 8,
                },
                Plane {
                    data: Bytes::from([word(u), word(v)].repeat(4).concat()),
                    stride: 8,
                },
            ],
            ..base.clone()
        };
        let a = px(&frame_to_rgba(&base));
        let b = px(&frame_to_rgba(&i420));
        let c = px(&frame_to_rgba(&p010));
        assert_eq!(a, b);
        for i in 0..3 {
            assert!((i32::from(a[i]) - i32::from(c[i])).abs() <= 1, "{a:?} vs {c:?}");
        }
    }

    #[test]
    fn png_roundtrip_and_malformed_frame() {
        let img = frame_to_rgba(&nv12(235, 128, 128, ColorSpace::Bt709, ColorRange::Limited));
        let bytes = encode_png(&img).unwrap();
        assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
        let dec = png::Decoder::new(std::io::Cursor::new(bytes));
        let mut reader = dec.read_info().unwrap();
        let mut buf = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut buf).unwrap();
        assert_eq!((info.width, info.height), (4, 4));
        assert_eq!(&buf[..4], &[255, 255, 255, 255]);

        let mut bad = nv12(0, 0, 0, ColorSpace::Bt709, ColorRange::Limited);
        bad.planes.truncate(1);
        let out = frame_to_rgba(&bad);
        assert_eq!(out.data.len(), 4 * 4 * 4);
        assert!(encode_png(&RgbaImage::default()).is_err());
    }
}
