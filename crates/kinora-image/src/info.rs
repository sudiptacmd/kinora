//! Cheap metadata probe and the embedded-thumbnail fast path.

use std::path::Path;

use crate::decode::{decode_jpeg, probe_dimensions, read_file, read_prefix};
use crate::error::{Error, Result};
use crate::format::{ImageFormat, sniff, sniff_refined};
use crate::image::{Image, Orientation};
use crate::meta::{ExifBlock, ExifSummary};

/// How much of the file head we read for header/EXIF probing (EXIF APP1 is at most 64 KiB).
const HEAD_BYTES: usize = 512 * 1024;

/// Summary of an image file, produced without decoding pixels.
#[derive(Debug, Clone, PartialEq)]
pub struct ImageInfo {
    /// Sniffed format.
    pub format: ImageFormat,
    /// Stored width in pixels (before orientation).
    pub width: u32,
    /// Stored height in pixels (before orientation).
    pub height: u32,
    /// EXIF orientation.
    pub orientation: Orientation,
    /// Whether the file holds more than one frame (GIF, APNG, animated WebP).
    pub animated: bool,
    /// File size in bytes.
    pub file_size: u64,
    /// EXIF summary when present.
    pub exif: Option<ExifSummary>,
}

impl ImageInfo {
    /// Dimensions as displayed (after orientation).
    pub fn display_size(&self) -> (u32, u32) {
        if self.orientation.swaps_axes() {
            (self.height, self.width)
        } else {
            (self.width, self.height)
        }
    }
}

/// Probe `path`: format, dimensions, animation flag and EXIF summary. Reads only the file head
/// when possible.
pub fn image_info(path: impl AsRef<Path>) -> Result<ImageInfo> {
    let path = path.as_ref();
    let (head, len) = read_prefix(path, HEAD_BYTES)?;
    match info_from_bytes(&head, len) {
        Ok(i) => Ok(i),
        // Header may live beyond the prefix (TIFF, big ICC profiles): retry with the whole file.
        Err(_) if len as usize > head.len() => info_from_bytes(&read_file(path)?, len),
        Err(e) => Err(e),
    }
}

fn info_from_bytes(data: &[u8], file_size: u64) -> Result<ImageInfo> {
    crate::decode::guard(|| {
        let format = sniff_refined(data).ok_or(Error::UnsupportedFormat)?;
        if !format.is_enabled() {
            return Err(Error::FormatDisabled(format));
        }
        let dims = match probe_dimensions(format, data)? {
            Some(d) => d,
            None => jxl_dimensions(data)?,
        };
        let exif = ExifBlock::from_file_bytes(format, data).map(|b| b.summary());
        Ok(ImageInfo {
            format,
            width: dims.0,
            height: dims.1,
            orientation: exif.as_ref().map(|e| e.orientation).unwrap_or_default(),
            animated: is_animated(format, data),
            file_size,
            exif,
        })
    })
}

fn jxl_dimensions(data: &[u8]) -> Result<(u32, u32)> {
    let img = jxl_oxide::JxlImage::builder()
        .alloc_tracker(jxl_oxide::AllocTracker::with_limit(
            crate::limits::MAX_ALLOC_BYTES as usize,
        ))
        .read(std::io::Cursor::new(data))
        .map_err(Error::decode)?;
    crate::limits::check_dimensions(img.width(), img.height())?;
    Ok((img.width(), img.height()))
}

/// Cheap animation detection from container headers (GIF is reported animated; a single-frame
/// GIF simply yields one frame from the iterator).
pub fn is_animated(format: ImageFormat, data: &[u8]) -> bool {
    match format {
        ImageFormat::Gif => true,
        // VP8X flags byte at offset 20, animation bit = 0x02.
        ImageFormat::WebP => data.len() > 20 && &data[12..16] == b"VP8X" && data[20] & 0x02 != 0,
        ImageFormat::Png => {
            let mut pos = 8usize;
            while pos + 8 <= data.len() {
                let len =
                    u32::from_be_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]])
                        as usize;
                match &data[pos + 4..pos + 8] {
                    b"acTL" => return true,
                    b"IDAT" | b"IEND" => return false,
                    _ => {}
                }
                pos = match pos.checked_add(12).and_then(|p| p.checked_add(len)) {
                    Some(p) => p,
                    None => return false,
                };
            }
            false
        }
        _ => false,
    }
}

/// Fast first-pixels path: the embedded EXIF JPEG thumbnail, decoded and oriented.
///
/// Reads only the first 256 KiB of the file, so cost is independent of the photo's resolution
/// (typically 160x120 to ~1600x1000). Returns `None` when the file is not a JPEG, has no
/// thumbnail, or anything looks off; the caller then falls back to [`crate::decode`].
///
/// TODO: embedded previews of camera RAW (DNG/CR2/NEF/ARW) via the same TIFF walker.
pub fn quick_preview(path: impl AsRef<Path>) -> Option<Image> {
    let (head, _) = read_prefix(path.as_ref(), 256 * 1024).ok()?;
    quick_preview_bytes(&head)
}

/// [`quick_preview`] on bytes already in memory (the first ~256 KiB suffice).
pub fn quick_preview_bytes(head: &[u8]) -> Option<Image> {
    crate::decode::guard(|| {
        if sniff(head) != Some(ImageFormat::Jpeg) {
            return Err(Error::UnsupportedFormat);
        }
        let block =
            ExifBlock::from_file_bytes(ImageFormat::Jpeg, head).ok_or(Error::UnsupportedFormat)?;
        let thumb = block.thumbnail().ok_or(Error::UnsupportedFormat)?;
        let img = decode_jpeg(thumb)?;
        Ok(block.orientation().apply(img))
    })
    .ok()
}

/// Small preview for filmstrips: the embedded EXIF thumbnail when the file has one (a few
/// milliseconds regardless of resolution), otherwise a downscaled full decode. Oriented, never
/// larger than `max`.
pub fn thumbnail(path: impl AsRef<Path>, max: (u32, u32)) -> Result<Image> {
    let path = path.as_ref();
    if let Some(p) = quick_preview(path)
        && p.width.max(p.height) >= 120
    {
        return crate::decode::resize_fit(p, max, false);
    }
    crate::decode::decode(
        path,
        &crate::DecodeOptions {
            max_size: Some(max),
            ..Default::default()
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::synth;

    #[test]
    fn quick_preview_returns_oriented_thumbnail() {
        let jpg = synth::camera_jpeg(1600, 1200, 6);
        let p = quick_preview_bytes(&jpg[..jpg.len().min(256 * 1024)]).expect("thumbnail");
        // 160x120 thumb rotated 90 -> 120x160.
        assert_eq!((p.width, p.height), (120, 160));
    }

    #[test]
    fn quick_preview_none_without_thumbnail() {
        assert!(quick_preview_bytes(&synth::jpeg(64, 64, 80)).is_none());
        assert!(quick_preview_bytes(b"garbage").is_none());
    }

    #[test]
    fn info_from_jpeg() {
        let jpg = synth::camera_jpeg(320, 200, 8);
        let i = info_from_bytes(&jpg, jpg.len() as u64).unwrap();
        assert_eq!(i.format, ImageFormat::Jpeg);
        assert_eq!((i.width, i.height), (320, 200));
        assert_eq!(i.display_size(), (200, 320));
        assert!(!i.animated);
        assert!(i.exif.is_some());
    }

    #[test]
    fn animation_flags() {
        assert!(is_animated(ImageFormat::Gif, b"GIF89a"));
        let mut webp = b"RIFF\0\0\0\0WEBPVP8X\x0a\0\0\0".to_vec();
        webp.push(0x02);
        webp.extend_from_slice(&[0; 9]);
        assert!(is_animated(ImageFormat::WebP, &webp));
        webp[20] = 0;
        assert!(!is_animated(ImageFormat::WebP, &webp));
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        png.extend_from_slice(&[0; 17]);
        png.extend_from_slice(b"\0\0\0\x08acTL\0\0\0\x02\0\0\0\0\0\0\0\0");
        assert!(is_animated(ImageFormat::Png, &png));
    }
}
