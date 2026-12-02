//! Decoded pixel buffer and EXIF orientation transforms.

use std::fmt;

/// A decoded image: tightly packed, straight-alpha RGBA8, row-major, top-left origin.
///
/// TODO: 16-bit / HDR (f16 or u16) output for wide-gamut and HDR photos.
#[derive(Clone, PartialEq, Eq)]
pub struct Image {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// `width * height * 4` bytes of RGBA8.
    pub rgba: Vec<u8>,
}

impl fmt::Debug for Image {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Image")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("bytes", &self.rgba.len())
            .finish()
    }
}

impl Image {
    /// Wrap a buffer; returns `None` if the length does not match the dimensions.
    pub fn new(width: u32, height: u32, rgba: Vec<u8>) -> Option<Self> {
        (rgba.len() as u64 == u64::from(width) * u64::from(height) * 4).then_some(Self {
            width,
            height,
            rgba,
        })
    }

    /// Size of the pixel buffer in bytes (used for cache accounting).
    pub fn byte_len(&self) -> usize {
        self.rgba.len()
    }
}

/// EXIF orientation (tag 0x0112): how the stored pixels must be transformed for display.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub enum Orientation {
    /// 1: as stored.
    #[default]
    Normal,
    /// 2: mirrored horizontally.
    FlipH,
    /// 3: rotated 180 degrees.
    Rotate180,
    /// 4: mirrored vertically.
    FlipV,
    /// 5: transposed (mirror across the main diagonal).
    Transpose,
    /// 6: rotate 90 degrees clockwise to display.
    Rotate90,
    /// 7: transversed (mirror across the anti-diagonal).
    Transverse,
    /// 8: rotate 270 degrees clockwise (90 counter-clockwise) to display.
    Rotate270,
}

impl Orientation {
    /// Convert the raw EXIF value; anything outside 1..=8 is treated as `Normal`.
    pub fn from_exif(v: u32) -> Self {
        match v {
            2 => Self::FlipH,
            3 => Self::Rotate180,
            4 => Self::FlipV,
            5 => Self::Transpose,
            6 => Self::Rotate90,
            7 => Self::Transverse,
            8 => Self::Rotate270,
            _ => Self::Normal,
        }
    }

    /// The raw EXIF value (1..=8).
    pub fn to_exif(self) -> u32 {
        match self {
            Self::Normal => 1,
            Self::FlipH => 2,
            Self::Rotate180 => 3,
            Self::FlipV => 4,
            Self::Transpose => 5,
            Self::Rotate90 => 6,
            Self::Transverse => 7,
            Self::Rotate270 => 8,
        }
    }

    /// Whether width and height are exchanged by this transform.
    pub fn swaps_axes(self) -> bool {
        matches!(
            self,
            Self::Transpose | Self::Rotate90 | Self::Transverse | Self::Rotate270
        )
    }

    /// Apply the transform to an RGBA image, returning the display-oriented image.
    pub fn apply(self, img: Image) -> Image {
        if self == Self::Normal {
            return img;
        }
        let (w, h) = (img.width as usize, img.height as usize);
        let (ow, oh) = if self.swaps_axes() { (h, w) } else { (w, h) };
        let src: &[[u8; 4]] = as_pixels(&img.rgba);
        let mut out = vec![0u8; img.rgba.len()];
        let dst: &mut [[u8; 4]] = as_pixels_mut(&mut out);
        for oy in 0..oh {
            let row = &mut dst[oy * ow..(oy + 1) * ow];
            for (ox, px) in row.iter_mut().enumerate() {
                let (sx, sy) = match self {
                    Self::Normal => (ox, oy),
                    Self::FlipH => (w - 1 - ox, oy),
                    Self::Rotate180 => (w - 1 - ox, h - 1 - oy),
                    Self::FlipV => (ox, h - 1 - oy),
                    Self::Transpose => (oy, ox),
                    Self::Rotate90 => (oy, h - 1 - ox),
                    Self::Transverse => (w - 1 - oy, h - 1 - ox),
                    Self::Rotate270 => (w - 1 - oy, ox),
                };
                *px = src[sy * w + sx];
            }
        }
        Image {
            width: ow as u32,
            height: oh as u32,
            rgba: out,
        }
    }
}

// Safe reinterpretation of an RGBA byte buffer as pixels without `unsafe`.
fn as_pixels(b: &[u8]) -> &[[u8; 4]] {
    let (chunks, rest) = b.as_chunks::<4>();
    debug_assert!(rest.is_empty());
    chunks
}

fn as_pixels_mut(b: &mut [u8]) -> &mut [[u8; 4]] {
    let (chunks, rest) = b.as_chunks_mut::<4>();
    debug_assert!(rest.is_empty());
    chunks
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 3x2 image, pixel value = index (R channel), so positions are easy to check.
    fn sample() -> Image {
        let mut rgba = Vec::new();
        for i in 0..6u8 {
            rgba.extend_from_slice(&[i, 0, 0, 255]);
        }
        Image::new(3, 2, rgba).unwrap()
    }

    fn reds(img: &Image) -> Vec<u8> {
        img.rgba.chunks(4).map(|p| p[0]).collect()
    }

    // Source layout:  0 1 2
    //                 3 4 5
    #[test]
    fn all_eight_orientations() {
        let cases: [(u32, (u32, u32), [u8; 6]); 8] = [
            (1, (3, 2), [0, 1, 2, 3, 4, 5]),
            (2, (3, 2), [2, 1, 0, 5, 4, 3]),
            (3, (3, 2), [5, 4, 3, 2, 1, 0]),
            (4, (3, 2), [3, 4, 5, 0, 1, 2]),
            (5, (2, 3), [0, 3, 1, 4, 2, 5]),
            (6, (2, 3), [3, 0, 4, 1, 5, 2]),
            (7, (2, 3), [5, 2, 4, 1, 3, 0]),
            (8, (2, 3), [2, 5, 1, 4, 0, 3]),
        ];
        for (exif, dims, expect) in cases {
            let o = Orientation::from_exif(exif);
            assert_eq!(o.to_exif(), exif);
            let out = o.apply(sample());
            assert_eq!((out.width, out.height), dims, "orientation {exif}");
            assert_eq!(reds(&out), expect, "orientation {exif}");
            assert_eq!(out.rgba.len(), 24);
        }
    }

    #[test]
    fn out_of_range_is_normal() {
        assert_eq!(Orientation::from_exif(0), Orientation::Normal);
        assert_eq!(Orientation::from_exif(9), Orientation::Normal);
    }
}
