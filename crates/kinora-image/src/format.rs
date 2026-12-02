//! Format sniffing by magic bytes and extension classification for folder listing.

use std::path::Path;

/// Image container/codec families recognised by [`sniff`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ImageFormat {
    /// JPEG / JFIF / Exif.
    Jpeg,
    /// PNG (including APNG).
    Png,
    /// GIF87a / GIF89a.
    Gif,
    /// WebP (lossy, lossless, animated).
    WebP,
    /// Windows bitmap.
    Bmp,
    /// TIFF (little or big endian).
    Tiff,
    /// Windows icon.
    Ico,
    /// Quite OK Image format.
    Qoi,
    /// JPEG XL (bare codestream or ISO-BMFF container).
    JpegXl,
    /// AVIF (decoder behind the `avif` cargo feature).
    Avif,
    /// HEIC/HEIF: only the embedded EXIF JPEG thumbnail is shown (no HEVC decoder).
    Heic,
    /// Camera RAW (DNG, NEF, ARW, CR2, CR3, ORF, RAF): the largest embedded JPEG preview is shown.
    Raw,
}

impl ImageFormat {
    /// MIME type.
    pub fn mime(self) -> &'static str {
        match self {
            Self::Jpeg => "image/jpeg",
            Self::Png => "image/png",
            Self::Gif => "image/gif",
            Self::WebP => "image/webp",
            Self::Bmp => "image/bmp",
            Self::Tiff => "image/tiff",
            Self::Ico => "image/x-icon",
            Self::Qoi => "image/qoi",
            Self::JpegXl => "image/jxl",
            Self::Avif => "image/avif",
            Self::Heic => "image/heic",
            Self::Raw => "image/x-raw",
        }
    }

    /// Whether a decoder for this format is compiled into this build.
    pub fn is_enabled(self) -> bool {
        match self {
            Self::Avif => cfg!(feature = "avif"),
            Self::Jpeg
            | Self::Heic
            | Self::Raw
            | Self::Png
            | Self::Gif
            | Self::WebP
            | Self::Bmp
            | Self::Tiff
            | Self::Ico
            | Self::Qoi
            | Self::JpegXl => true,
        }
    }

    /// The matching `image` crate format, if that crate decodes it in this build.
    pub(crate) fn image_rs(self) -> Option<image::ImageFormat> {
        Some(match self {
            Self::Png => image::ImageFormat::Png,
            Self::Gif => image::ImageFormat::Gif,
            Self::WebP => image::ImageFormat::WebP,
            Self::Bmp => image::ImageFormat::Bmp,
            Self::Tiff => image::ImageFormat::Tiff,
            Self::Ico => image::ImageFormat::Ico,
            Self::Qoi => image::ImageFormat::Qoi,
            Self::Jpeg => image::ImageFormat::Jpeg,
            #[cfg(feature = "avif")]
            Self::Avif => image::ImageFormat::Avif,
            _ => return None,
        })
    }
}

/// Like [`sniff`] but also tells camera RAW apart from plain TIFF, which needs the IFDs (so pass
/// the whole file, or at least the head containing IFD0).
pub fn sniff_refined(b: &[u8]) -> Option<ImageFormat> {
    match sniff(b)? {
        ImageFormat::Tiff if crate::raw::is_raw_tiff(b) => Some(ImageFormat::Raw),
        f => Some(f),
    }
}

/// Identify an image format from its leading bytes. Never trusts file extensions.
pub fn sniff(b: &[u8]) -> Option<ImageFormat> {
    if b.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some(ImageFormat::Jpeg);
    }
    if b.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        return Some(ImageFormat::Png);
    }
    if b.starts_with(b"GIF87a") || b.starts_with(b"GIF89a") {
        return Some(ImageFormat::Gif);
    }
    if b.len() >= 12 && &b[0..4] == b"RIFF" && &b[8..12] == b"WEBP" {
        return Some(ImageFormat::WebP);
    }
    if b.starts_with(b"qoif") {
        return Some(ImageFormat::Qoi);
    }
    if b.starts_with(b"FUJIFILMCCD-RAW")
        || (b.starts_with(&[0x49, 0x49, 0x2A, 0x00]) && b.get(8..10) == Some(b"CR"))
    {
        return Some(ImageFormat::Raw); // Fujifilm RAF, Canon CR2
    }
    if b.starts_with(&[0x49, 0x49, 0x2A, 0x00]) || b.starts_with(&[0x4D, 0x4D, 0x00, 0x2A]) {
        return Some(ImageFormat::Tiff);
    }
    if b.starts_with(b"IIRO") || b.starts_with(b"IIRS") || b.starts_with(b"IIU\0") {
        return Some(ImageFormat::Raw); // Olympus ORF, Panasonic RW2
    }
    if b.starts_with(&[0, 0, 1, 0]) && b.len() >= 6 && (b[4] != 0 || b[5] != 0) {
        return Some(ImageFormat::Ico);
    }
    if b.starts_with(&[0xFF, 0x0A])
        || b.starts_with(&[
            0, 0, 0, 0x0C, b'J', b'X', b'L', b' ', 0x0D, 0x0A, 0x87, 0x0A,
        ])
    {
        return Some(ImageFormat::JpegXl);
    }
    if b.len() >= 26 && &b[0..2] == b"BM" {
        // DIB header size sits at offset 14; this avoids matching arbitrary text starting with "BM".
        let dib = u32::from_le_bytes([b[14], b[15], b[16], b[17]]);
        if matches!(dib, 12 | 40 | 52 | 56 | 64 | 108 | 124) {
            return Some(ImageFormat::Bmp);
        }
    }
    if b.len() >= 16 && &b[4..8] == b"ftyp" {
        return sniff_heif_family(b);
    }
    None
}

fn sniff_heif_family(b: &[u8]) -> Option<ImageFormat> {
    let box_len =
        (u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize).clamp(16, b.len().min(256));
    let major = &b[8..12];
    let compat = b[16..box_len].as_chunks::<4>().0.iter().map(|c| &c[..]);
    let mut heic = false;
    for brand in std::iter::once(major).chain(compat) {
        match brand {
            b"avif" | b"avis" => return Some(ImageFormat::Avif),
            b"crx " => return Some(ImageFormat::Raw),
            b"heic" | b"heix" | b"hevc" | b"hevx" | b"heim" | b"heis" | b"mif1" | b"msf1" => {
                heic = true
            }
            _ => {}
        }
    }
    heic.then_some(ImageFormat::Heic)
}

/// Kind of media in a mixed folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MediaKind {
    /// Still or animated image handled by this crate.
    Photo,
    /// Video handled by the player pipeline.
    Video,
}

const PHOTO_EXT: &[&str] = &[
    "jpg", "jpeg", "jpe", "jfif", "png", "apng", "gif", "webp", "avif", "jxl", "bmp", "tif",
    "tiff", "ico", "qoi", "heic", "heif", "dng", "cr2", "cr3", "nef", "nrw", "arw", "orf", "rw2",
    "raf", "pef", "srw",
];
const VIDEO_EXT: &[&str] = &[
    "mp4", "m4v", "mkv", "webm", "mov", "avi", "wmv", "flv", "ts", "m2ts", "mts", "mpg", "mpeg",
    "3gp", "ogv", "vob",
];

/// Classify a path by extension (used only for listing; decoding sniffs magic bytes).
pub fn media_kind(path: &Path) -> Option<MediaKind> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    if PHOTO_EXT.contains(&ext.as_str()) {
        Some(MediaKind::Photo)
    } else if VIDEO_EXT.contains(&ext.as_str()) {
        Some(MediaKind::Video)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sniffs_magic() {
        assert_eq!(
            sniff(&[0xFF, 0xD8, 0xFF, 0xE0, 0, 0]),
            Some(ImageFormat::Jpeg)
        );
        assert_eq!(
            sniff(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"),
            Some(ImageFormat::Png)
        );
        assert_eq!(sniff(b"GIF89a\x01\0\x01\0"), Some(ImageFormat::Gif));
        assert_eq!(sniff(b"RIFF\x10\0\0\0WEBPVP8 "), Some(ImageFormat::WebP));
        assert_eq!(sniff(b"qoif\0\0\0\x01"), Some(ImageFormat::Qoi));
        assert_eq!(sniff(b"II*\0\x08\0\0\0"), Some(ImageFormat::Tiff));
        assert_eq!(sniff(&[0, 0, 1, 0, 1, 0, 16, 16]), Some(ImageFormat::Ico));
        assert_eq!(sniff(&[0xFF, 0x0A, 1, 2]), Some(ImageFormat::JpegXl));
        let mut avif = vec![0, 0, 0, 0x18];
        avif.extend_from_slice(b"ftypavif\0\0\0\0mif1avif");
        assert_eq!(sniff(&avif), Some(ImageFormat::Avif));
        let mut heic = vec![0, 0, 0, 0x18];
        heic.extend_from_slice(b"ftypheic\0\0\0\0mif1heic");
        assert_eq!(sniff(&heic), Some(ImageFormat::Heic));
        assert_eq!(sniff(b"BMhello this is text, not a bitmap at all"), None);
        assert_eq!(sniff(b""), None);
        assert_eq!(sniff(b"not an image"), None);
    }

    #[test]
    fn extension_is_only_for_listing() {
        assert_eq!(media_kind(Path::new("a.JPG")), Some(MediaKind::Photo));
        assert_eq!(media_kind(Path::new("a.MKV")), Some(MediaKind::Video));
        assert_eq!(media_kind(Path::new("a.txt")), None);
        // A PNG named .jpg still sniffs as PNG.
        assert_eq!(sniff(b"\x89PNG\r\n\x1a\n"), Some(ImageFormat::Png));
    }
}
