//! Synthetic test/benchmark image generators (no external files needed).
//!
//! Not part of the stable API; used by unit tests, integration tests and benches.

use image::ImageEncoder;
use image::codecs::jpeg::JpegEncoder;

/// Photo-like RGB test pattern: smooth gradients, a few sinusoids and mild noise, so the
/// compressed size and decode cost are in the same ballpark as a real photograph.
pub fn rgb_pattern(width: u32, height: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(width as usize * height as usize * 3);
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    for y in 0..height {
        let fy = y as f32 / height as f32;
        for x in 0..width {
            let fx = x as f32 / width as f32;
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            let noise = (seed & 0xF) as f32 - 8.0;
            let r = 128.0 + 100.0 * (fx * 9.0).sin() * (fy * 4.0).cos() + noise;
            let g = 255.0 * fx + 20.0 * (fy * 31.0).sin() + noise;
            let b = 255.0 * fy + 25.0 * ((fx + fy) * 17.0).sin() + noise;
            out.extend_from_slice(&[r as u8, g as u8, b as u8]);
        }
    }
    out
}

/// Encode a synthetic photo as baseline JPEG.
pub fn jpeg(width: u32, height: u32, quality: u8) -> Vec<u8> {
    jpeg_from_rgb(width, height, quality, &rgb_pattern(width, height))
}

/// Encode raw RGB8 as JPEG.
pub fn jpeg_from_rgb(width: u32, height: u32, quality: u8, rgb: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    JpegEncoder::new_with_quality(&mut out, quality)
        .write_image(rgb, width, height, image::ExtendedColorType::Rgb8)
        .expect("jpeg encode");
    out
}

/// Insert an APP1/Exif segment (orientation and optional JPEG thumbnail) after SOI.
pub fn with_exif(jpeg: &[u8], orientation: u16, thumbnail: Option<&[u8]>) -> Vec<u8> {
    assert!(jpeg.starts_with(&[0xFF, 0xD8]));
    let mut tiff: Vec<u8> = vec![b'I', b'I', 0x2A, 0, 8, 0, 0, 0];
    // IFD0: one entry (Orientation).
    let ifd1_off: u32 = 8 + 2 + 12 + 4;
    tiff.extend_from_slice(&1u16.to_le_bytes());
    tiff.extend_from_slice(&0x0112u16.to_le_bytes());
    tiff.extend_from_slice(&3u16.to_le_bytes()); // SHORT
    tiff.extend_from_slice(&1u32.to_le_bytes());
    tiff.extend_from_slice(&orientation.to_le_bytes());
    tiff.extend_from_slice(&[0, 0]);
    match thumbnail {
        Some(t) => {
            tiff.extend_from_slice(&ifd1_off.to_le_bytes());
            let thumb_off = ifd1_off + 2 + 24 + 4;
            tiff.extend_from_slice(&2u16.to_le_bytes());
            for (tag, val) in [(0x0201u16, thumb_off), (0x0202u16, t.len() as u32)] {
                tiff.extend_from_slice(&tag.to_le_bytes());
                tiff.extend_from_slice(&4u16.to_le_bytes()); // LONG
                tiff.extend_from_slice(&1u32.to_le_bytes());
                tiff.extend_from_slice(&val.to_le_bytes());
            }
            tiff.extend_from_slice(&0u32.to_le_bytes());
            tiff.extend_from_slice(t);
        }
        None => tiff.extend_from_slice(&0u32.to_le_bytes()),
    }
    let seg_len = u16::try_from(2 + 6 + tiff.len()).expect("exif segment must fit in 64 KiB");
    let mut out = Vec::with_capacity(jpeg.len() + tiff.len() + 10);
    out.extend_from_slice(&[0xFF, 0xD8, 0xFF, 0xE1]);
    out.extend_from_slice(&seg_len.to_be_bytes());
    out.extend_from_slice(b"Exif\0\0");
    out.extend_from_slice(&tiff);
    out.extend_from_slice(&jpeg[2..]);
    out
}

/// A ready-made "camera JPEG": full image plus an EXIF thumbnail and orientation.
pub fn camera_jpeg(width: u32, height: u32, orientation: u16) -> Vec<u8> {
    let tw = 160;
    let th = (u64::from(tw) * u64::from(height) / u64::from(width)).max(1) as u32;
    let thumb = jpeg(tw, th, 60);
    with_exif(&jpeg(width, height, 90), orientation, Some(&thumb))
}

/// Minimal PNG header claiming the given dimensions (no pixel data): for bomb-rejection tests.
pub fn png_header_only(width: u32, height: u32) -> Vec<u8> {
    let mut v = b"\x89PNG\r\n\x1a\n".to_vec();
    v.extend_from_slice(&13u32.to_be_bytes());
    v.extend_from_slice(b"IHDR");
    v.extend_from_slice(&width.to_be_bytes());
    v.extend_from_slice(&height.to_be_bytes());
    v.extend_from_slice(&[8, 6, 0, 0, 0]);
    let mut crc = 0xFFFF_FFFFu32;
    for &b in &v[12..] {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    v.extend_from_slice(&(!crc).to_be_bytes());
    v
}
