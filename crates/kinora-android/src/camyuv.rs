//! Pixel work for Android webcams, free of JNI so it is tested on the desktop too.
//!
//! * [`rotate_to_i420`]: the three `YUV_420_888` planes of a Camera2 frame (any row stride and any
//!   chroma pixel stride, so I420, NV12 and NV21 all work) become one tightly packed, upright I420
//!   buffer in a single pass.
//! * [`i420_to_argb`]: a decoded I420 picture becomes packed `0xAARRGGBB` ints at the size of the tile
//!   that shows it (nearest neighbour), ready for `Bitmap.setPixels`.

/// One plane of a camera image as the platform hands it over.
#[derive(Debug, Clone, Copy)]
pub struct SrcPlane<'a> {
    pub data: &'a [u8],
    /// Bytes between the starts of two rows.
    pub row_stride: usize,
    /// Bytes between two horizontally adjacent samples (1 for planar, 2 for interleaved chroma).
    pub pixel_stride: usize,
}

impl SrcPlane<'_> {
    /// Whether `cols` x `rows` samples can be read without going out of bounds. The last row of a
    /// camera buffer is usually shorter than the stride, so only the bytes actually touched count.
    fn fits(&self, cols: usize, rows: usize) -> bool {
        if cols == 0 || rows == 0 || self.pixel_stride == 0 {
            return false;
        }
        let last = (rows - 1)
            .checked_mul(self.row_stride)
            .and_then(|r| r.checked_add((cols - 1).checked_mul(self.pixel_stride)?))
            .and_then(|r| r.checked_add(1));
        last.is_some_and(|n| n <= self.data.len()) && self.row_stride >= cols * self.pixel_stride
    }
}

/// Sizes beyond this are refused (the encoder never needs more; it bounds the allocation).
const MAX_SIDE: usize = 4096;

/// Rotate one plane clockwise by `rotation` (0, 90, 180, 270) into `out`, which holds
/// `cols * rows` bytes (the destination has `dw` columns).
fn rotate_plane(src: &SrcPlane<'_>, cols: usize, rows: usize, rotation: u32, out: &mut [u8]) {
    let (dw, dh) = if rotation % 180 == 90 {
        (rows, cols)
    } else {
        (cols, rows)
    };
    for dy in 0..dh {
        let row = &mut out[dy * dw..(dy + 1) * dw];
        for (dx, px) in row.iter_mut().enumerate() {
            let (sx, sy) = match rotation {
                90 => (dy, rows - 1 - dx),
                180 => (cols - 1 - dx, rows - 1 - dy),
                270 => (cols - 1 - dy, dx),
                _ => (dx, dy),
            };
            *px = src.data[sy * src.row_stride + sx * src.pixel_stride];
        }
    }
}

/// Convert and rotate a camera frame to upright, tightly packed I420 (`Y`, then `U`, then `V`).
///
/// `width` x `height` is the luma size as captured; odd sizes lose their last column or row.
/// `rotation` is the clockwise turn that makes the picture upright (a multiple of 90).
/// Returns `(width, height, data)` of the rotated picture, or `None` for planes that are too small
/// for the stated size or an unusable size.
pub fn rotate_to_i420(
    width: usize,
    height: usize,
    y: SrcPlane<'_>,
    u: SrcPlane<'_>,
    v: SrcPlane<'_>,
    rotation: u32,
) -> Option<(u32, u32, Vec<u8>)> {
    let (w, h) = (width & !1, height & !1);
    if w < 2 || h < 2 || w > MAX_SIDE || h > MAX_SIDE || !rotation.is_multiple_of(90) {
        return None;
    }
    let rotation = rotation % 360;
    let (cw, ch) = (w / 2, h / 2);
    if !y.fits(w, h) || !u.fits(cw, ch) || !v.fits(cw, ch) {
        return None;
    }
    let mut out = vec![0u8; w * h * 3 / 2];
    let (luma, chroma) = out.split_at_mut(w * h);
    let (cb, cr) = chroma.split_at_mut(cw * ch);
    rotate_plane(&y, w, h, rotation, luma);
    rotate_plane(&u, cw, ch, rotation, cb);
    rotate_plane(&v, cw, ch, rotation, cr);
    let (dw, dh) = if rotation % 180 == 90 { (h, w) } else { (w, h) };
    Some((dw as u32, dh as u32, out))
}

/// A decoded I420 picture to read from (strides may exceed the widths).
#[derive(Debug, Clone, Copy)]
pub struct I420View<'a> {
    pub width: usize,
    pub height: usize,
    pub y: &'a [u8],
    pub y_stride: usize,
    pub u: &'a [u8],
    pub u_stride: usize,
    pub v: &'a [u8],
    pub v_stride: usize,
}

impl I420View<'_> {
    fn valid(&self) -> bool {
        let (cw, ch) = (self.width.div_ceil(2), self.height.div_ceil(2));
        let fits = |data: &[u8], stride: usize, cols: usize, rows: usize| {
            cols > 0
                && rows > 0
                && stride >= cols
                && (rows - 1)
                    .checked_mul(stride)
                    .and_then(|n| n.checked_add(cols))
                    .is_some_and(|n| n <= data.len())
        };
        fits(self.y, self.y_stride, self.width, self.height)
            && fits(self.u, self.u_stride, cw, ch)
            && fits(self.v, self.v_stride, cw, ch)
    }
}

fn clamp8(v: i32) -> u32 {
    v.clamp(0, 255) as u32
}

/// Scale `src` to `dw` x `dh` (nearest neighbour) and write `0xFF_RR_GG_BB` pixels (BT.601, limited
/// range, like what the senders encode) into `out`, which must hold `dw * dh` values.
/// Returns false when the sizes or planes do not fit.
pub fn i420_to_argb(src: &I420View<'_>, dw: usize, dh: usize, out: &mut [i32]) -> bool {
    if dw == 0 || dh == 0 || out.len() < dw * dh || !src.valid() {
        return false;
    }
    let xs: Vec<usize> = (0..dw).map(|x| x * src.width / dw).collect();
    for dy in 0..dh {
        let sy = dy * src.height / dh;
        let yrow = &src.y[sy * src.y_stride..];
        let urow = &src.u[(sy / 2) * src.u_stride..];
        let vrow = &src.v[(sy / 2) * src.v_stride..];
        let row = &mut out[dy * dw..(dy + 1) * dw];
        for (px, &sx) in row.iter_mut().zip(&xs) {
            let c = i32::from(yrow[sx]) - 16;
            let d = i32::from(urow[sx / 2]) - 128;
            let e = i32::from(vrow[sx / 2]) - 128;
            let luma = 298 * c + 128;
            let r = clamp8((luma + 409 * e) >> 8);
            let g = clamp8((luma - 100 * d - 208 * e) >> 8);
            let b = clamp8((luma + 516 * d) >> 8);
            *px = (0xFF00_0000 | (r << 16) | (g << 8) | b) as i32;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 4x2 luma image with distinct values, planar chroma.
    fn planar(w: usize, h: usize) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
        let y: Vec<u8> = (0..w * h).map(|i| i as u8 + 10).collect();
        let u: Vec<u8> = (0..w * h / 4).map(|i| 100 + i as u8).collect();
        let v: Vec<u8> = (0..w * h / 4).map(|i| 200 + i as u8).collect();
        (y, u, v)
    }

    fn plane(data: &[u8], row_stride: usize, pixel_stride: usize) -> SrcPlane<'_> {
        SrcPlane {
            data,
            row_stride,
            pixel_stride,
        }
    }

    #[test]
    fn rotation_zero_is_a_copy() {
        let (y, u, v) = planar(4, 4);
        let (w, h, out) =
            rotate_to_i420(4, 4, plane(&y, 4, 1), plane(&u, 2, 1), plane(&v, 2, 1), 0).unwrap();
        assert_eq!((w, h), (4, 4));
        assert_eq!(&out[..16], &y[..]);
        assert_eq!(&out[16..20], &u[..]);
        assert_eq!(&out[20..24], &v[..]);
    }

    #[test]
    fn rotation_90_turns_clockwise() {
        // 4 wide, 2 high:  a b c d / e f g h  ->  clockwise: e a / f b / g c / h d
        let y = [1u8, 2, 3, 4, 5, 6, 7, 8];
        let u = [50u8, 51];
        let v = [60u8, 61];
        let (w, h, out) =
            rotate_to_i420(4, 2, plane(&y, 4, 1), plane(&u, 2, 1), plane(&v, 2, 1), 90).unwrap();
        assert_eq!((w, h), (2, 4));
        assert_eq!(&out[..8], &[5, 1, 6, 2, 7, 3, 8, 4]);
        // Chroma is 2x1 -> 1x2: first the left sample, then the right.
        assert_eq!(&out[8..10], &[50, 51]);
        assert_eq!(&out[10..12], &[60, 61]);
    }

    #[test]
    fn rotation_270_turns_counter_clockwise() {
        let y = [1u8, 2, 3, 4, 5, 6, 7, 8];
        let u = [50u8, 51];
        let v = [60u8, 61];
        let (w, h, out) =
            rotate_to_i420(4, 2, plane(&y, 4, 1), plane(&u, 2, 1), plane(&v, 2, 1), 270).unwrap();
        assert_eq!((w, h), (2, 4));
        assert_eq!(&out[..8], &[4, 8, 3, 7, 2, 6, 1, 5]);
        assert_eq!(&out[8..10], &[51, 50]);
    }

    #[test]
    fn rotation_180_reverses_everything() {
        let (y, u, v) = planar(4, 2);
        let (w, h, out) =
            rotate_to_i420(4, 2, plane(&y, 4, 1), plane(&u, 2, 1), plane(&v, 2, 1), 180).unwrap();
        assert_eq!((w, h), (4, 2));
        let mut want = y.clone();
        want.reverse();
        assert_eq!(&out[..8], &want[..]);
        assert_eq!(&out[8..10], &[101, 100]);
    }

    #[test]
    fn four_quarter_turns_are_identity() {
        let (y, u, v) = planar(6, 4);
        let (mut w, mut h) = (6usize, 4usize);
        let (mut cy, mut cu, mut cv) = (y.clone(), u.clone(), v.clone());
        for _ in 0..4 {
            let (nw, nh, out) = rotate_to_i420(
                w,
                h,
                plane(&cy, w, 1),
                plane(&cu, w / 2, 1),
                plane(&cv, w / 2, 1),
                90,
            )
            .unwrap();
            (w, h) = (nw as usize, nh as usize);
            cy = out[..w * h].to_vec();
            cu = out[w * h..w * h + w * h / 4].to_vec();
            cv = out[w * h + w * h / 4..].to_vec();
        }
        assert_eq!((w, h), (6, 4));
        assert_eq!((cy, cu, cv), (y, u, v));
    }

    #[test]
    fn padded_rows_and_interleaved_chroma() {
        // 4x2 luma with a stride of 6; NV12-style chroma: U at even bytes, V at odd bytes, stride 6,
        // and the last row of each buffer is cut short the way camera buffers are.
        let mut ydata = vec![0u8; 6 + 4];
        ydata[..4].copy_from_slice(&[1, 2, 3, 4]);
        ydata[6..10].copy_from_slice(&[5, 6, 7, 8]);
        let uv = [50u8, 60, 51, 61];
        let (w, h, out) = rotate_to_i420(
            4,
            2,
            plane(&ydata, 6, 1),
            plane(&uv, 6, 2),
            plane(&uv[1..], 6, 2),
            0,
        )
        .unwrap();
        assert_eq!((w, h), (4, 2));
        assert_eq!(&out[..8], &[1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(&out[8..10], &[50, 51]);
        assert_eq!(&out[10..12], &[60, 61]);
    }

    #[test]
    fn short_or_odd_input_is_handled() {
        let (y, u, v) = planar(4, 4);
        // Luma plane claims 4x4 but only 15 bytes.
        assert!(
            rotate_to_i420(
                4,
                4,
                plane(&y[..15], 4, 1),
                plane(&u, 2, 1),
                plane(&v, 2, 1),
                0
            )
            .is_none()
        );
        // Odd sizes lose the last column/row.
        let (yo, uo, vo) = planar(6, 6);
        let (w, h, _) = rotate_to_i420(
            5,
            5,
            plane(&yo, 6, 1),
            plane(&uo, 3, 1),
            plane(&vo, 3, 1),
            0,
        )
        .unwrap();
        assert_eq!((w, h), (4, 4));
        // Bad rotation, empty.
        assert!(
            rotate_to_i420(4, 4, plane(&y, 4, 1), plane(&u, 2, 1), plane(&v, 2, 1), 45).is_none()
        );
        assert!(
            rotate_to_i420(
                0,
                0,
                plane(&[], 0, 1),
                plane(&[], 0, 1),
                plane(&[], 0, 1),
                0
            )
            .is_none()
        );
    }

    #[test]
    fn argb_conversion_and_scaling() {
        // Mid grey stays grey, black and white map to the full range.
        let y = [16u8, 235, 126, 126];
        let u = [128u8];
        let v = [128u8];
        let view = I420View {
            width: 2,
            height: 2,
            y: &y,
            y_stride: 2,
            u: &u,
            u_stride: 1,
            v: &v,
            v_stride: 1,
        };
        let mut out = [0i32; 4];
        assert!(i420_to_argb(&view, 2, 2, &mut out));
        assert_eq!(out[0] as u32, 0xFF00_0000);
        assert_eq!(out[1] as u32, 0xFFFF_FFFF);
        let grey = (out[2] as u32) & 0xFF;
        assert!((grey as i32 - 128).abs() <= 2);
        // Scaling up repeats pixels; a buffer that is too small is refused.
        let mut big = [0i32; 16];
        assert!(i420_to_argb(&view, 4, 4, &mut big));
        assert_eq!(big[0], big[1]);
        assert_eq!(big[2], big[3]);
        assert_ne!(big[1], big[2]);
        assert!(!i420_to_argb(&view, 4, 4, &mut big[..8]));
        // Red: Y=81 U=90 V=240 is roughly (255, 0, 0).
        let (y, u, v) = ([81u8; 4], [90u8], [240u8]);
        let red = I420View {
            y: &y,
            u: &u,
            v: &v,
            ..view
        };
        assert!(i420_to_argb(&red, 1, 1, &mut out));
        let px = out[0] as u32;
        assert!(((px >> 16) & 0xFF) > 240 && ((px >> 8) & 0xFF) < 20 && (px & 0xFF) < 20);
    }
}
