//! EXIF extraction: locating the TIFF block in a container, orientation, summary and the
//! embedded JPEG thumbnail. All parsing is bounds-checked and returns `Option` on junk.

use crate::format::ImageFormat;
use crate::image::Orientation;
use exif::{In, Tag, Value};

/// Human-oriented subset of EXIF for the info panel.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ExifSummary {
    /// "Make Model" (make omitted when the model already starts with it).
    pub camera: Option<String>,
    /// Lens model.
    pub lens: Option<String>,
    /// Exposure time, formatted e.g. `1/250 s`.
    pub exposure: Option<String>,
    /// Aperture as f-number (e.g. 2.8).
    pub f_number: Option<f32>,
    /// ISO sensitivity.
    pub iso: Option<u32>,
    /// Focal length in millimetres.
    pub focal_length_mm: Option<f32>,
    /// Capture date/time as stored (`YYYY:MM:DD HH:MM:SS`).
    pub date: Option<String>,
    /// Whether GPS coordinates are present (the coordinates themselves are never exposed here).
    pub has_gps: bool,
    /// GPS latitude/longitude in decimal degrees. Private by default: UIs must not show this
    /// unless the user explicitly reveals it, and it must never be logged.
    pub gps: Option<(f64, f64)>,
    /// Stored orientation.
    pub orientation: Orientation,
}

/// Parsed EXIF block plus convenience accessors.
pub(crate) struct ExifBlock {
    exif: exif::Exif,
}

impl ExifBlock {
    /// Locate and parse the EXIF of `data` (a whole file or a long-enough prefix).
    pub(crate) fn from_file_bytes(format: ImageFormat, data: &[u8]) -> Option<Self> {
        let tiff = find_tiff(format, data)?;
        let exif = exif::Reader::new().read_raw(tiff.to_vec()).ok()?;
        Some(Self { exif })
    }

    /// Parse a bare TIFF-structured EXIF block (RAW containers, HEIF Exif items).
    pub(crate) fn from_tiff(tiff: &[u8]) -> Option<Self> {
        Some(Self {
            exif: exif::Reader::new().read_raw(tiff.to_vec()).ok()?,
        })
    }

    /// Byte range of the IFD1 JPEG thumbnail inside the TIFF buffer.
    pub(crate) fn thumbnail_range(&self) -> Option<(usize, usize)> {
        let off = self
            .exif
            .get_field(Tag::JPEGInterchangeFormat, In::THUMBNAIL)?
            .value
            .get_uint(0)? as usize;
        let len = self
            .exif
            .get_field(Tag::JPEGInterchangeFormatLength, In::THUMBNAIL)?
            .value
            .get_uint(0)? as usize;
        Some((off, off.checked_add(len)?))
    }

    pub(crate) fn orientation(&self) -> Orientation {
        self.exif
            .get_field(Tag::Orientation, In::PRIMARY)
            .and_then(|f| f.value.get_uint(0))
            .map(Orientation::from_exif)
            .unwrap_or_default()
    }

    /// The embedded JPEG thumbnail (IFD1), if any and if it looks like a JPEG.
    pub(crate) fn thumbnail(&self) -> Option<&[u8]> {
        let off = self
            .exif
            .get_field(Tag::JPEGInterchangeFormat, In::THUMBNAIL)?
            .value
            .get_uint(0)? as usize;
        let len = self
            .exif
            .get_field(Tag::JPEGInterchangeFormatLength, In::THUMBNAIL)?
            .value
            .get_uint(0)? as usize;
        let end = off.checked_add(len)?;
        let t = self.exif.buf().get(off..end)?;
        t.starts_with(&[0xFF, 0xD8]).then_some(t)
    }

    pub(crate) fn summary(&self) -> ExifSummary {
        let ascii = |tag: Tag| -> Option<String> {
            let f = self.exif.get_field(tag, In::PRIMARY)?;
            match &f.value {
                Value::Ascii(v) => {
                    let s = String::from_utf8_lossy(v.first()?)
                        .trim_matches(['\0', ' '])
                        .to_string();
                    (!s.is_empty()).then_some(s)
                }
                _ => None,
            }
        };
        let rational = |tag: Tag| -> Option<(u32, u32)> {
            match &self.exif.get_field(tag, In::PRIMARY)?.value {
                Value::Rational(v) => v.first().map(|r| (r.num, r.denom)),
                _ => None,
            }
        };
        let make = ascii(Tag::Make);
        let model = ascii(Tag::Model);
        let camera = match (make, model) {
            (Some(mk), Some(md)) if md.to_lowercase().starts_with(&mk.to_lowercase()) => Some(md),
            (Some(mk), Some(md)) => Some(format!("{mk} {md}")),
            (None, Some(md)) => Some(md),
            (Some(mk), None) => Some(mk),
            _ => None,
        };
        let exposure = rational(Tag::ExposureTime).and_then(|(n, d)| {
            if n == 0 || d == 0 {
                None
            } else if n >= d {
                Some(format!("{} s", trim_float(f64::from(n) / f64::from(d))))
            } else {
                Some(format!(
                    "1/{} s",
                    (f64::from(d) / f64::from(n)).round() as u64
                ))
            }
        });
        let ratio = |t: Tag| {
            rational(t)
                .filter(|&(_, d)| d != 0)
                .map(|(n, d)| (f64::from(n) / f64::from(d)) as f32)
        };
        ExifSummary {
            camera,
            lens: ascii(Tag::LensModel),
            exposure,
            f_number: ratio(Tag::FNumber),
            iso: self
                .exif
                .get_field(Tag::PhotographicSensitivity, In::PRIMARY)
                .and_then(|f| f.value.get_uint(0)),
            focal_length_mm: ratio(Tag::FocalLength),
            date: ascii(Tag::DateTimeOriginal).or_else(|| ascii(Tag::DateTime)),
            has_gps: self.exif.get_field(Tag::GPSLatitude, In::PRIMARY).is_some()
                || self
                    .exif
                    .get_field(Tag::GPSLongitude, In::PRIMARY)
                    .is_some(),
            gps: self.gps(),
            orientation: self.orientation(),
        }
    }

    fn gps(&self) -> Option<(f64, f64)> {
        let dms = |tag: Tag| -> Option<f64> {
            match &self.exif.get_field(tag, In::PRIMARY)?.value {
                Value::Rational(v) if v.len() >= 3 && v.iter().take(3).all(|r| r.denom != 0) => {
                    Some(v[0].to_f64() + v[1].to_f64() / 60.0 + v[2].to_f64() / 3600.0)
                }
                _ => None,
            }
        };
        let reference = |tag: Tag| -> Option<u8> {
            match &self.exif.get_field(tag, In::PRIMARY)?.value {
                Value::Ascii(v) => v.first()?.first().copied(),
                _ => None,
            }
        };
        let mut lat = dms(Tag::GPSLatitude)?;
        let mut lon = dms(Tag::GPSLongitude)?;
        if reference(Tag::GPSLatitudeRef) == Some(b'S') {
            lat = -lat;
        }
        if reference(Tag::GPSLongitudeRef) == Some(b'W') {
            lon = -lon;
        }
        (lat.abs() <= 90.0 && lon.abs() <= 180.0).then_some((lat, lon))
    }
}

fn trim_float(v: f64) -> String {
    let s = format!("{v:.1}");
    s.strip_suffix(".0").map(str::to_string).unwrap_or(s)
}

/// Return the TIFF-structured EXIF payload for the given container.
fn find_tiff(format: ImageFormat, data: &[u8]) -> Option<&[u8]> {
    match format {
        ImageFormat::Jpeg => jpeg_segments(data, |marker, payload| {
            (marker == 0xE1 && payload.starts_with(b"Exif\0\0")).then(|| &payload[6..])
        }),
        ImageFormat::Tiff => Some(data),
        ImageFormat::Png => png_exif(data),
        ImageFormat::WebP => webp_exif(data),
        ImageFormat::Raw | ImageFormat::Heic => crate::raw::exif_tiff(format, data),
        _ => None,
    }
}

/// Walk JPEG marker segments until `f` returns `Some` or the scan data starts.
pub(crate) fn jpeg_segments<'a, T>(
    data: &'a [u8],
    mut f: impl FnMut(u8, &'a [u8]) -> Option<T>,
) -> Option<T> {
    if !data.starts_with(&[0xFF, 0xD8]) {
        return None;
    }
    let mut pos = 2usize;
    loop {
        // Skip fill bytes, find the next marker.
        while *data.get(pos)? != 0xFF {
            pos += 1;
        }
        while *data.get(pos)? == 0xFF {
            pos += 1;
        }
        let marker = *data.get(pos)?;
        pos += 1;
        match marker {
            0x00 | 0x01 | 0xD0..=0xD8 => continue, // standalone markers
            0xD9 => return None,
            _ => {}
        }
        let len = u16::from_be_bytes([*data.get(pos)?, *data.get(pos + 1)?]) as usize;
        if len < 2 {
            return None;
        }
        let payload = data.get(pos + 2..pos + len)?;
        if let Some(r) = f(marker, payload) {
            return Some(r);
        }
        if marker == 0xDA {
            return None; // entropy-coded data follows
        }
        pos += len;
    }
}

/// Width/height from the first JPEG SOF segment (cheap header probe).
pub(crate) fn jpeg_dimensions(data: &[u8]) -> Option<(u32, u32)> {
    jpeg_segments(data, |m, p| {
        let is_sof = matches!(m, 0xC0..=0xCF) && !matches!(m, 0xC4 | 0xC8 | 0xCC);
        (is_sof && p.len() >= 5).then(|| {
            (
                u32::from(u16::from_be_bytes([p[3], p[4]])),
                u32::from(u16::from_be_bytes([p[1], p[2]])),
            )
        })
    })
}

/// Like [`jpeg_dimensions`] but only for frames our decoder handles (baseline, extended, progressive).
pub(crate) fn jpeg_dimensions_checked(data: &[u8]) -> Option<(u32, u32)> {
    jpeg_segments(data, |m, p| {
        (matches!(m, 0xC0..=0xC2) && p.len() >= 5).then(|| {
            (
                u32::from(u16::from_be_bytes([p[3], p[4]])),
                u32::from(u16::from_be_bytes([p[1], p[2]])),
            )
        })
    })
}

fn png_exif(data: &[u8]) -> Option<&[u8]> {
    let mut pos = 8usize;
    while pos + 8 <= data.len() {
        let len = u32::from_be_bytes(data[pos..pos + 4].try_into().ok()?) as usize;
        let kind = &data[pos + 4..pos + 8];
        let body = data.get(pos + 8..pos + 8 + len)?;
        match kind {
            b"eXIf" => return Some(body),
            b"IDAT" => return None,
            _ => {}
        }
        pos = pos.checked_add(12)?.checked_add(len)?;
    }
    None
}

fn webp_exif(data: &[u8]) -> Option<&[u8]> {
    let mut pos = 12usize;
    while pos + 8 <= data.len() {
        let kind = &data[pos..pos + 4];
        let len = u32::from_le_bytes(data[pos + 4..pos + 8].try_into().ok()?) as usize;
        let body = data.get(pos + 8..pos + 8 + len)?;
        if kind == b"EXIF" {
            return Some(body.strip_prefix(b"Exif\0\0").unwrap_or(body));
        }
        pos = pos.checked_add(8)?.checked_add(len + (len & 1))?;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::synth;

    #[test]
    fn reads_orientation_and_thumbnail() {
        let thumb = synth::jpeg(32, 24, 70);
        let jpg = synth::with_exif(&synth::jpeg(64, 48, 80), 6, Some(&thumb));
        let block = ExifBlock::from_file_bytes(ImageFormat::Jpeg, &jpg).expect("exif");
        assert_eq!(block.orientation(), Orientation::Rotate90);
        assert_eq!(block.thumbnail().unwrap(), &thumb[..]);
        assert_eq!(block.summary().orientation, Orientation::Rotate90);
        assert!(!block.summary().has_gps);
    }

    #[test]
    fn garbage_is_none_not_panic() {
        assert!(
            ExifBlock::from_file_bytes(ImageFormat::Jpeg, &[0xFF, 0xD8, 0xFF, 0xE1, 0xFF, 0xFF, 1])
                .is_none()
        );
        assert!(ExifBlock::from_file_bytes(ImageFormat::Jpeg, &[]).is_none());
        assert!(ExifBlock::from_file_bytes(ImageFormat::Tiff, b"II*\0\xff\xff\xff\xff").is_none());
        assert_eq!(jpeg_dimensions(&synth::jpeg(40, 30, 50)), Some((40, 30)));
    }
}
