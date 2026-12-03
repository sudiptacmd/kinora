//! Full decode pipeline: sniff -> bound -> decode -> (resize) -> orient -> RGBA8.

use std::fs::File;
use std::io::{Cursor, Read};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;

use fast_image_resize as fir;
use zune_core::bytestream::ZCursor;
use zune_core::colorspace::ColorSpace;
use zune_core::options::DecoderOptions;
use zune_jpeg::JpegDecoder;

use crate::error::{Error, Result};
use crate::format::{ImageFormat, sniff_refined};
use crate::image::{Image, Orientation};
use crate::limits::{MAX_ALLOC_BYTES, MAX_DIMENSION, MAX_FILE_BYTES, check_dimensions};
use crate::meta::{ExifBlock, jpeg_dimensions};

/// Options for [`decode`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecodeOptions {
    /// Fit the result inside this box (display orientation, aspect preserved, never upscaled).
    /// `None` decodes at full resolution.
    pub max_size: Option<(u32, u32)>,
    /// Apply the EXIF orientation (default `true`).
    pub apply_orientation: bool,
}

impl Default for DecodeOptions {
    fn default() -> Self {
        Self {
            max_size: None,
            apply_orientation: true,
        }
    }
}

impl DecodeOptions {
    /// Convenience: decode to fit within `w` x `h`.
    pub fn fit(w: u32, h: u32) -> Self {
        Self {
            max_size: Some((w, h)),
            ..Self::default()
        }
    }
}

/// Read a whole file, enforcing [`MAX_FILE_BYTES`].
pub(crate) fn read_file(path: &Path) -> Result<Vec<u8>> {
    let mut f = File::open(path)?;
    let len = f.metadata()?.len();
    if len > MAX_FILE_BYTES {
        return Err(Error::FileTooLarge(len));
    }
    let mut buf = Vec::with_capacity(len as usize);
    f.read_to_end(&mut buf)?;
    Ok(buf)
}

/// Read at most `n` leading bytes; also returns the file length.
pub(crate) fn read_prefix(path: &Path, n: usize) -> Result<(Vec<u8>, u64)> {
    let f = File::open(path)?;
    let len = f.metadata()?.len();
    let mut buf = Vec::with_capacity(n.min(len as usize));
    f.take(n as u64).read_to_end(&mut buf)?;
    Ok((buf, len))
}

/// Run `f`, converting a decoder panic (malformed input hitting a codec bug) into an error.
///
/// Note: with `panic = "abort"` (the workspace release profile) a panic still aborts; fuzzing and
/// the planned decoder sandbox process are the real defence there.
pub(crate) fn guard<T>(f: impl FnOnce() -> Result<T>) -> Result<T> {
    catch_unwind(AssertUnwindSafe(f))
        .unwrap_or_else(|_| Err(Error::Decode("decoder panicked".into())))
}

/// Decode `path` to RGBA8, honouring `opts`.
pub fn decode(path: impl AsRef<Path>, opts: &DecodeOptions) -> Result<Image> {
    let data = read_file(path.as_ref())?;
    decode_bytes(&data, opts)
}

/// Decode an in-memory file. Format is sniffed from the bytes.
pub fn decode_bytes(data: &[u8], opts: &DecodeOptions) -> Result<Image> {
    guard(|| decode_inner(data, opts))
}

struct Raw {
    image: Image,
    /// All alpha values are known to be 255 (lets the resizer skip premultiplication).
    opaque: bool,
    /// Orientation inherent to the codec (JPEG XL applies it itself, so `Some(Normal)`).
    orientation_override: Option<Orientation>,
}

fn decode_inner(data: &[u8], opts: &DecodeOptions) -> Result<Image> {
    let fmt = sniff_refined(data).ok_or(Error::UnsupportedFormat)?;
    if !fmt.is_enabled() {
        return Err(Error::FormatDisabled(fmt));
    }
    let dimensions = probe_dimensions(fmt, data)?;
    let exif_orientation = if opts.apply_orientation {
        ExifBlock::from_file_bytes(fmt, data).map(|b| b.orientation())
    } else {
        None
    };
    if let (ImageFormat::Jpeg, Some((w, h)), Some(max)) = (fmt, dimensions, opts.max_size) {
        let orientation = exif_orientation.unwrap_or_default();
        let max = if orientation.swaps_axes() {
            (max.1, max.0)
        } else {
            max
        };
        let target = fit_within(w, h, max);
        // Both decoders are bound by sequential Huffman decoding; zune-jpeg's is faster, so a
        // 1/2 IDCT reduction does not pay for jpeg-decoder's slower entropy stage (measured:
        // zune full decode + SIMD resize wins at 1/2, scaled decode wins from 1/4). `scale`
        // selects the 1/4 or 1/8 IDCT from the requested size.
        if target.0 <= w.div_ceil(4)
            && target.1 <= h.div_ceil(4)
            && let Some(decoded) = decode_jpeg_scaled(data, target)
        {
            return Ok(orientation.apply(resize_to(decoded, target, true)?));
        }
    }
    let raw = decode_raw(fmt, data)?;
    let orientation = if opts.apply_orientation {
        raw.orientation_override
            .or(exif_orientation)
            .unwrap_or_default()
    } else {
        Orientation::Normal
    };
    let image = match opts.max_size {
        Some((mw, mh)) => {
            // `max_size` is expressed in display orientation; the resize happens before rotation.
            let max = if orientation.swaps_axes() {
                (mh, mw)
            } else {
                (mw, mh)
            };
            resize_fit(raw.image, max, raw.opaque)?
        }
        None => raw.image,
    };
    Ok(orientation.apply(image))
}

/// Read the declared dimensions from the header and apply the bomb limits.
/// JPEG XL is checked inside its decoder (needs a parse of the container).
pub(crate) fn probe_dimensions(fmt: ImageFormat, data: &[u8]) -> Result<Option<(u32, u32)>> {
    // The PNG decoder reads through to IDAT during its probe. Check the declared
    // dimensions first so even files consisting of just IHDR hit the size limit.
    if fmt == ImageFormat::Png
        && let Some(header) = data.get(8..33)
        && header.starts_with(b"\0\0\0\rIHDR")
    {
        let width = u32::from_be_bytes(header[8..12].try_into().expect("IHDR width"));
        let height = u32::from_be_bytes(header[12..16].try_into().expect("IHDR height"));
        check_dimensions(width, height)?;
    }
    let dims = match fmt {
        ImageFormat::Jpeg => Some(
            jpeg_dimensions(data).ok_or_else(|| Error::Decode("no JPEG frame header".into()))?,
        ),
        ImageFormat::JpegXl => None,
        ImageFormat::Raw | ImageFormat::Heic => {
            let p = crate::raw::preview(fmt, data).ok_or(Error::NoPreview(fmt))?;
            Some(jpeg_dimensions(p.jpeg).ok_or(Error::NoPreview(fmt))?)
        }
        _ => {
            let f = fmt.image_rs().ok_or(Error::FormatDisabled(fmt))?;
            Some(
                image::ImageReader::with_format(Cursor::new(data), f)
                    .into_dimensions()
                    .map_err(Error::decode)?,
            )
        }
    };
    if let Some((w, h)) = dims {
        check_dimensions(w, h)?;
    }
    Ok(dims)
}

fn decode_raw(fmt: ImageFormat, data: &[u8]) -> Result<Raw> {
    match fmt {
        ImageFormat::Jpeg => Ok(Raw {
            image: decode_jpeg(data)?,
            opaque: true,
            orientation_override: None,
        }),
        ImageFormat::JpegXl => decode_jxl(data),
        ImageFormat::Raw | ImageFormat::Heic => {
            let p = crate::raw::preview(fmt, data).ok_or(Error::NoPreview(fmt))?;
            // Container EXIF wins; RAF/DNG previews often carry their own.
            let orientation = p
                .exif
                .and_then(ExifBlock::from_tiff)
                .or_else(|| ExifBlock::from_file_bytes(ImageFormat::Jpeg, p.jpeg))
                .map(|b| b.orientation())
                .unwrap_or_default();
            Ok(Raw {
                image: decode_jpeg(p.jpeg)?,
                opaque: true,
                orientation_override: Some(orientation),
            })
        }
        _ => decode_image_rs(fmt, data),
    }
}

/// Fast JPEG decode straight to RGBA via zune-jpeg (SIMD IDCT + colour conversion).
pub(crate) fn decode_jpeg(data: &[u8]) -> Result<Image> {
    let options = DecoderOptions::default()
        .jpeg_set_out_colorspace(ColorSpace::RGBA)
        .set_max_width(MAX_DIMENSION as usize)
        .set_max_height(MAX_DIMENSION as usize)
        .set_strict_mode(false);
    let mut dec = JpegDecoder::new_with_options(ZCursor::new(data), options);
    dec.decode_headers().map_err(Error::decode)?;
    let info = dec
        .info()
        .ok_or_else(|| Error::Decode("missing JPEG info".into()))?;
    let (w, h) = (u32::from(info.width), u32::from(info.height));
    check_dimensions(w, h)?;
    let px = dec.decode().map_err(Error::decode)?;
    Image::new(w, h, px).ok_or_else(|| Error::Decode("unexpected JPEG output size".into()))
}

fn decode_jpeg_scaled(data: &[u8], target: (u32, u32)) -> Option<Image> {
    use jpeg_decoder::{Decoder, PixelFormat};

    let mut decoder = Decoder::new(data);
    decoder.set_max_decoding_buffer_size(MAX_ALLOC_BYTES as usize);
    decoder
        .scale(target.0.try_into().ok()?, target.1.try_into().ok()?)
        .ok()?;
    let info = decoder.info()?;
    let (w, h) = (u32::from(info.width), u32::from(info.height));
    if w < target.0 || h < target.1 {
        return None;
    }
    // Keep the established zune path for other colour formats and files the scaled
    // decoder rejects. It also handles all full-resolution and zoom decodes.
    check_dimensions(w, h).ok()?;
    let mut rgba = Vec::with_capacity(w as usize * h as usize * 4);
    match info.pixel_format {
        PixelFormat::RGB24 => {
            for rgb in decoder.decode().ok()?.as_chunks::<3>().0 {
                rgba.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
            }
        }
        PixelFormat::L8 => {
            for gray in decoder.decode().ok()? {
                rgba.extend_from_slice(&[gray, gray, gray, 255]);
            }
        }
        _ => return None,
    }
    Image::new(w, h, rgba)
}

fn decode_image_rs(fmt: ImageFormat, data: &[u8]) -> Result<Raw> {
    let f = fmt.image_rs().ok_or(Error::FormatDisabled(fmt))?;
    let mut reader = image::ImageReader::with_format(Cursor::new(data), f);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_DIMENSION);
    limits.max_image_height = Some(MAX_DIMENSION);
    limits.max_alloc = Some(MAX_ALLOC_BYTES);
    reader.limits(limits);
    let dynimg = reader.decode().map_err(Error::decode)?;
    let opaque = !dynimg.color().has_alpha();
    let rgba = dynimg.into_rgba8();
    let (w, h) = rgba.dimensions();
    let image =
        Image::new(w, h, rgba.into_raw()).ok_or_else(|| Error::Decode("bad buffer".into()))?;
    Ok(Raw {
        image,
        opaque,
        orientation_override: None,
    })
}

fn decode_jxl(data: &[u8]) -> Result<Raw> {
    use jxl_oxide::{AllocTracker, EnumColourEncoding, JxlImage, RenderingIntent};
    let tracker = AllocTracker::with_limit(MAX_ALLOC_BYTES as usize);
    let mut img = JxlImage::builder()
        .alloc_tracker(tracker)
        .read(Cursor::new(data))
        .map_err(Error::decode)?;
    check_dimensions(img.width(), img.height())?;
    img.request_color_encoding(EnumColourEncoding::srgb(RenderingIntent::Relative));
    let render = img.render_frame(0).map_err(Error::decode)?;
    let mut stream = render.stream();
    let (w, h, c) = (stream.width(), stream.height(), stream.channels() as usize);
    check_dimensions(w, h)?;
    let mut buf = vec![0u8; w as usize * h as usize * c];
    stream.write_to_buffer::<u8>(&mut buf);
    let n = w as usize * h as usize;
    let mut rgba = Vec::with_capacity(n * 4);
    let opaque = c == 1 || c == 3;
    match c {
        1 => buf
            .iter()
            .for_each(|&g| rgba.extend_from_slice(&[g, g, g, 255])),
        2 => buf
            .as_chunks::<2>()
            .0
            .iter()
            .for_each(|p| rgba.extend_from_slice(&[p[0], p[0], p[0], p[1]])),
        3 => buf
            .as_chunks::<3>()
            .0
            .iter()
            .for_each(|p| rgba.extend_from_slice(&[p[0], p[1], p[2], 255])),
        4 => rgba = buf,
        _ => return Err(Error::Decode(format!("unsupported JXL channel count {c}"))),
    }
    let image = Image::new(w, h, rgba).ok_or_else(|| Error::Decode("bad JXL buffer".into()))?;
    Ok(Raw {
        image,
        opaque,
        orientation_override: Some(Orientation::Normal),
    })
}

/// Largest size with the aspect ratio of `(w, h)` that fits `max`, never upscaling.
pub fn fit_within(w: u32, h: u32, max: (u32, u32)) -> (u32, u32) {
    let (mw, mh) = (max.0.max(1), max.1.max(1));
    if w <= mw && h <= mh {
        return (w, h);
    }
    let scale = (f64::from(mw) / f64::from(w)).min(f64::from(mh) / f64::from(h));
    (
        ((f64::from(w) * scale).round() as u32).clamp(1, mw),
        ((f64::from(h) * scale).round() as u32).clamp(1, mh),
    )
}

/// SIMD (AVX2/SSE4/NEON via fast_image_resize) downscale of an RGBA image to fit `max`.
pub(crate) fn resize_fit(img: Image, max: (u32, u32), opaque: bool) -> Result<Image> {
    let target = fit_within(img.width, img.height, max);
    resize_to(img, target, opaque)
}

fn resize_to(img: Image, (nw, nh): (u32, u32), opaque: bool) -> Result<Image> {
    if (nw, nh) == (img.width, img.height) {
        return Ok(img);
    }
    let src =
        fir::images::Image::from_vec_u8(img.width, img.height, img.rgba, fir::PixelType::U8x4)
            .map_err(|e| Error::Resize(e.to_string()))?;
    let mut dst = fir::images::Image::new(nw, nh, fir::PixelType::U8x4);
    let options = fir::ResizeOptions::new()
        .resize_alg(fir::ResizeAlg::Convolution(fir::FilterType::Hamming))
        .use_alpha(!opaque);
    fir::Resizer::new()
        .resize(&src, &mut dst, &options)
        .map_err(|e| Error::Resize(e.to_string()))?;
    Image::new(nw, nh, dst.into_vec()).ok_or_else(|| Error::Resize("bad output size".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::synth;

    #[test]
    fn fit_math() {
        assert_eq!(fit_within(6000, 4000, (1920, 1080)), (1620, 1080));
        assert_eq!(fit_within(100, 50, (1920, 1080)), (100, 50));
        assert_eq!(fit_within(4000, 6000, (1920, 1080)), (720, 1080));
        assert_eq!(fit_within(10_000, 1, (100, 100)), (100, 1));
    }

    #[test]
    fn decodes_jpeg_and_scales() {
        let jpg = synth::jpeg(640, 480, 85);
        let full = decode_bytes(&jpg, &DecodeOptions::default()).unwrap();
        assert_eq!((full.width, full.height), (640, 480));
        assert_eq!(full.rgba.len(), 640 * 480 * 4);
        assert!(full.rgba.chunks(4).all(|p| p[3] == 255));
        let small = decode_bytes(&jpg, &DecodeOptions::fit(320, 320)).unwrap();
        assert_eq!((small.width, small.height), (320, 240));
    }

    #[test]
    fn orientation_applied_and_box_follows_display() {
        // 6 = rotate 90 CW: stored 640x480 displays as 480x640; box is in display space.
        let jpg = synth::camera_jpeg(640, 480, 6);
        let img = decode_bytes(&jpg, &DecodeOptions::default()).unwrap();
        assert_eq!((img.width, img.height), (480, 640));
        let fit = decode_bytes(&jpg, &DecodeOptions::fit(240, 320)).unwrap();
        assert_eq!((fit.width, fit.height), (240, 320));
        let raw = decode_bytes(
            &jpg,
            &DecodeOptions {
                apply_orientation: false,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!((raw.width, raw.height), (640, 480));
    }

    fn mean_abs_diff(a: &Image, b: &Image) -> f64 {
        assert_eq!((a.width, a.height), (b.width, b.height));
        let sum: u64 = a
            .rgba
            .iter()
            .zip(&b.rgba)
            .map(|(x, y)| u64::from(x.abs_diff(*y)))
            .sum();
        sum as f64 / a.rgba.len() as f64
    }

    #[test]
    fn scaled_path_matches_full_decode_and_resize() {
        let jpg = synth::jpeg(640, 480, 90);
        // 160x120 is a 1/4 reduction: takes the DCT-scaled path.
        let fast = decode_bytes(&jpg, &DecodeOptions::fit(160, 120)).unwrap();
        let full = decode_jpeg(&jpg).unwrap();
        let reference = resize_to(full, (160, 120), true).unwrap();
        assert!(mean_abs_diff(&fast, &reference) < 3.0);
    }

    #[test]
    fn scaled_path_honours_orientation() {
        // Stored 640x480, orientation 6 (rotate 90 CW) -> displays 480x640.
        let jpg = synth::camera_jpeg(640, 480, 6);
        let fast = decode_bytes(&jpg, &DecodeOptions::fit(120, 160)).unwrap();
        assert_eq!((fast.width, fast.height), (120, 160));
        let full = decode_bytes(&jpg, &DecodeOptions::default()).unwrap();
        let reference = resize_to(full, (120, 160), true).unwrap();
        assert!(mean_abs_diff(&fast, &reference) < 3.0);
    }

    #[test]
    fn png_roundtrip_with_alpha() {
        let mut buf = Vec::new();
        let img = image::RgbaImage::from_fn(8, 4, |x, _| image::Rgba([x as u8 * 30, 0, 0, 128]));
        img.write_to(&mut Cursor::new(&mut buf), image::ImageFormat::Png)
            .unwrap();
        let out = decode_bytes(&buf, &DecodeOptions::default()).unwrap();
        assert_eq!((out.width, out.height), (8, 4));
        assert_eq!(&out.rgba[4..8], &[30, 0, 0, 128]);
    }

    #[test]
    fn bomb_rejected_before_allocation() {
        // Claims 60000x60000 = 3.6 GP in a 33-byte file.
        let bomb = synth::png_header_only(60_000, 60_000);
        assert!(matches!(
            decode_bytes(&bomb, &DecodeOptions::default()),
            Err(Error::TooLarge { .. })
        ));
        let bomb = synth::png_header_only(u32::MAX, u32::MAX);
        assert!(decode_bytes(&bomb, &DecodeOptions::default()).is_err());
    }

    #[test]
    fn jpeg_bomb_header_rejected() {
        let mut jpg = synth::jpeg(16, 16, 50);
        // Patch SOF0 dimensions to 65535 x 65535 (4.29 GP).
        let sof = jpg.windows(2).position(|w| w == [0xFF, 0xC0]).unwrap();
        jpg[sof + 5..sof + 9].copy_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF]);
        assert!(matches!(
            decode_bytes(&jpg, &DecodeOptions::default()),
            Err(Error::TooLarge { .. })
        ));
    }

    #[test]
    fn garbage_never_panics() {
        for input in [
            &b""[..],
            b"\xFF\xD8\xFF",
            b"\x89PNG\r\n\x1a\n",
            b"GIF89a",
            b"RIFF\0\0\0\0WEBP",
            &[0xFF, 0x0A, 0, 0],
        ] {
            assert!(decode_bytes(input, &DecodeOptions::default()).is_err());
        }
        // Truncated JPEG body.
        let jpg = synth::jpeg(64, 64, 80);
        let _ = decode_bytes(&jpg[..jpg.len() / 2], &DecodeOptions::default());
    }

    #[test]
    fn heic_without_preview_reports_cleanly() {
        let mut heic = vec![0, 0, 0, 0x18];
        heic.extend_from_slice(b"ftypheic\0\0\0\0mif1heic");
        assert!(matches!(
            decode_bytes(&heic, &DecodeOptions::default()),
            Err(Error::NoPreview(ImageFormat::Heic))
        ));
    }
}
