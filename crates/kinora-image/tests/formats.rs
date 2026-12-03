//! Format coverage: every format the PRD lists decodes (or reports a clear message) from small
//! generated fixtures. Animated/AVIF/JXL/HEIC fixtures are tiny files checked in under `fixtures/`.

use std::io::Cursor;
use std::sync::Arc;

use kinora_image::{
    Animation, DecodeOptions, Error, ImageFormat, decode_bytes, is_animated, sniff_refined, synth,
};

const W: u32 = 48;
const H: u32 = 32;

fn rgba() -> image::RgbaImage {
    image::RgbaImage::from_fn(W, H, |x, y| {
        image::Rgba([(x * 5) as u8, (y * 7) as u8, 128, 255])
    })
}

fn encode(fmt: image::ImageFormat) -> Vec<u8> {
    let mut buf = Vec::new();
    match fmt {
        // JPEG/ICO-with-alpha quirks: go through RGB where the encoder insists.
        image::ImageFormat::Jpeg => image::DynamicImage::ImageRgba8(rgba())
            .to_rgb8()
            .write_to(&mut Cursor::new(&mut buf), fmt)
            .unwrap(),
        _ => rgba().write_to(&mut Cursor::new(&mut buf), fmt).unwrap(),
    }
    buf
}

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(format!(
        "{}/tests/fixtures/{name}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap()
}

fn check_dims(bytes: &[u8], fmt: ImageFormat) {
    assert_eq!(sniff_refined(bytes), Some(fmt));
    let img =
        decode_bytes(bytes, &DecodeOptions::default()).unwrap_or_else(|e| panic!("{fmt:?}: {e}"));
    assert_eq!((img.width, img.height), (W, H), "{fmt:?}");
    assert_eq!(img.rgba.len(), (W * H * 4) as usize);
}

#[test]
fn still_formats_decode() {
    check_dims(&synth::jpeg(W, H, 85), ImageFormat::Jpeg);
    check_dims(&encode(image::ImageFormat::Png), ImageFormat::Png);
    check_dims(&encode(image::ImageFormat::Bmp), ImageFormat::Bmp);
    check_dims(&encode(image::ImageFormat::Tiff), ImageFormat::Tiff);
    check_dims(&encode(image::ImageFormat::Ico), ImageFormat::Ico);
    check_dims(&encode(image::ImageFormat::Qoi), ImageFormat::Qoi);
    check_dims(&encode(image::ImageFormat::WebP), ImageFormat::WebP);
    check_dims(&fixture("still.jxl"), ImageFormat::JpegXl);
}

#[test]
fn pixels_survive_lossless_roundtrips() {
    for fmt in [
        image::ImageFormat::Png,
        image::ImageFormat::Bmp,
        image::ImageFormat::Tiff,
        image::ImageFormat::Qoi,
    ] {
        let img = decode_bytes(&encode(fmt), &DecodeOptions::default()).unwrap();
        assert_eq!(img.rgba, rgba().into_raw(), "{fmt:?}");
    }
}

#[test]
fn avif_decodes_or_reports_disabled() {
    let avif = fixture("still.avif");
    assert_eq!(sniff_refined(&avif), Some(ImageFormat::Avif));
    let r = decode_bytes(&avif, &DecodeOptions::default());
    if cfg!(feature = "avif") {
        let img = r.expect("avif");
        assert_eq!((img.width, img.height), (W, H));
    } else {
        assert!(matches!(r, Err(Error::FormatDisabled(ImageFormat::Avif))));
    }
}

#[test]
fn heic_without_jpeg_preview_gives_clear_message() {
    let heic = fixture("still.heic");
    assert_eq!(sniff_refined(&heic), Some(ImageFormat::Heic));
    match decode_bytes(&heic, &DecodeOptions::default()) {
        Ok(img) => assert!(img.width > 0), // an encoder that embeds an EXIF thumbnail
        Err(e @ Error::NoPreview(ImageFormat::Heic)) => assert!(e.to_string().contains("HEIC")),
        Err(e) => panic!("unexpected: {e}"),
    }
}

fn frames(name: &str, fmt: ImageFormat) -> Vec<kinora_image::AnimFrame> {
    let data: Arc<[u8]> = fixture(name).into();
    assert_eq!(sniff_refined(&data), Some(fmt));
    assert!(is_animated(fmt, &data), "{name} should be flagged animated");
    Animation::from_bytes(data, None)
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap()
}

fn dominant(p: &[u8]) -> usize {
    (0..3).max_by_key(|&i| p[i]).unwrap()
}

#[test]
fn animated_formats_yield_all_frames_in_order() {
    for (name, fmt) in [
        ("anim.gif", ImageFormat::Gif),
        ("anim.apng", ImageFormat::Png),
        ("anim.webp", ImageFormat::WebP),
    ] {
        let f = frames(name, fmt);
        assert_eq!(f.len(), 3, "{name}");
        // red, green, blue
        for (i, fr) in f.iter().enumerate() {
            assert_eq!((fr.image.width, fr.image.height), (W, H), "{name}");
            assert_eq!(dominant(&fr.image.rgba[..4]), i, "{name} frame {i}");
            assert!(fr.delay >= std::time::Duration::from_millis(10), "{name}");
        }
    }
}

#[test]
fn animation_restart_loops() {
    let data: Arc<[u8]> = fixture("anim.gif").into();
    let mut a = Animation::from_bytes(data, None).unwrap();
    assert_eq!(a.by_ref().count(), 3);
    a.restart().unwrap();
    assert_eq!(a.count(), 3);
}

#[test]
fn truncated_and_garbled_fixtures_never_panic() {
    for name in [
        "anim.gif",
        "anim.apng",
        "anim.webp",
        "still.jxl",
        "still.avif",
        "still.heic",
    ] {
        let data = fixture(name);
        for cut in (0..data.len()).step_by(7) {
            let _ = decode_bytes(&data[..cut], &DecodeOptions::default());
            let _ = Animation::from_bytes(data[..cut].to_vec().into(), None).map(|a| a.count());
        }
        let mut junk = data.clone();
        for i in (0..junk.len()).step_by(11) {
            junk[i] ^= 0x5A;
        }
        let _ = decode_bytes(&junk, &DecodeOptions::default());
    }
}

#[test]
fn jpeg_variants_decode_full_and_scaled() {
    // Progressive, grayscale, 4:4:4 and CMYK JPEGs (800x600) must decode on every path:
    // full, mild reduction (zune) and >= 1/4 reduction (DCT-scaled).
    for name in ["progressive.jpg", "gray.jpg", "i444.jpg", "cmyk.jpg"] {
        let bytes = fixture(name);
        let full = decode_bytes(&bytes, &DecodeOptions::default())
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!((full.width, full.height), (800, 600), "{name}");
        for (fit, expect) in [
            ((400, 300), (400, 300)),
            ((200, 150), (200, 150)),
            ((100, 100), (100, 75)),
        ] {
            let img = decode_bytes(&bytes, &DecodeOptions::fit(fit.0, fit.1))
                .unwrap_or_else(|e| panic!("{name} {fit:?}: {e}"));
            assert_eq!((img.width, img.height), expect, "{name} {fit:?}");
            assert!(img.rgba.chunks(4).all(|p| p[3] == 255), "{name} alpha");
        }
    }
}

#[test]
fn jpeg_scaled_decode_keeps_colour() {
    // Mean colour of the 1/4-scaled decode must match the full decode's mean per channel.
    for name in ["progressive.jpg", "gray.jpg", "i444.jpg"] {
        let bytes = fixture(name);
        let full = decode_bytes(&bytes, &DecodeOptions::default()).unwrap();
        let small = decode_bytes(&bytes, &DecodeOptions::fit(200, 150)).unwrap();
        let mean = |img: &kinora_image::Image, c: usize| {
            let n = img.rgba.len() / 4;
            img.rgba.chunks(4).map(|p| f64::from(p[c])).sum::<f64>() / n as f64
        };
        for c in 0..3 {
            assert!(
                (mean(&full, c) - mean(&small, c)).abs() < 3.0,
                "{name} channel {c}"
            );
        }
    }
}
