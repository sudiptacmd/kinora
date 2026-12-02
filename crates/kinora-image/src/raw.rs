//! Embedded-preview extraction for camera RAW (TIFF-based DNG/NEF/ARW/CR2/ORF, ISO-BMFF CR3,
//! Fujifilm RAF) and HEIC/HEIF (EXIF thumbnail only; HEVC decode is out of scope).
//!
//! Everything here is pure Rust and walks untrusted structures: every offset is bounds-checked,
//! IFD/box counts and nesting depth are capped, and visited IFD offsets are tracked so loops end.

use std::collections::HashSet;

use crate::format::ImageFormat;
use crate::meta::jpeg_dimensions_checked;

const MAX_IFDS: usize = 32;
const MAX_IFD_ENTRIES: usize = 1024;
const MAX_BOXES: usize = 4096;
const MAX_BOX_DEPTH: usize = 6;

/// What a container yields for the viewer.
pub(crate) struct Preview<'a> {
    /// Largest embedded baseline/progressive JPEG.
    pub jpeg: &'a [u8],
    /// TIFF-structured EXIF of the container (orientation etc.), when it has one.
    pub exif: Option<&'a [u8]>,
}

// ---- format refinement -------------------------------------------------------------------

/// True when `data` is a TIFF-structured camera RAW rather than a plain TIFF.
pub(crate) fn is_raw_tiff(data: &[u8]) -> bool {
    let Some(t) = Tiff::new(data) else {
        return false;
    };
    if t.raw_magic || data.get(8..10) == Some(b"CR") {
        return true;
    }
    let Some(ifd) = t.ifd(t.u32(4).unwrap_or(0) as usize) else {
        return false;
    };
    ifd.find(0xC612).is_some() || (ifd.find(0x14A).is_some() && ifd.find(0x010F).is_some())
}

// ---- public entry points -----------------------------------------------------------------

/// Locate the best preview for a RAW/HEIC container.
pub(crate) fn preview(format: ImageFormat, data: &[u8]) -> Option<Preview<'_>> {
    match format {
        ImageFormat::Raw if data.starts_with(b"FUJIFILMCCD-RAW") => raf_preview(data),
        ImageFormat::Raw if data.get(4..8) == Some(b"ftyp") => bmff_raw_preview(data),
        ImageFormat::Raw => tiff_preview(data),
        ImageFormat::Heic => heic_preview(data),
        _ => None,
    }
}

/// TIFF-structured EXIF of a RAW/HEIC container (whole TIFF file, CMT1 box or HEIF Exif item).
pub(crate) fn exif_tiff(format: ImageFormat, data: &[u8]) -> Option<&[u8]> {
    match format {
        ImageFormat::Raw if data.starts_with(b"FUJIFILMCCD-RAW") => None,
        ImageFormat::Raw if data.get(4..8) == Some(b"ftyp") => bmff_raw_preview(data)?.exif,
        ImageFormat::Raw => Some(data),
        ImageFormat::Heic => heic_exif(data),
        _ => None,
    }
}

fn valid_jpeg(b: &[u8]) -> Option<u64> {
    b.starts_with(&[0xFF, 0xD8, 0xFF])
        .then(|| jpeg_dimensions_checked(b))
        .flatten()
        .map(|(w, h)| u64::from(w) * u64::from(h))
}

// ---- TIFF walker -------------------------------------------------------------------------

struct Tiff<'a> {
    d: &'a [u8],
    le: bool,
    raw_magic: bool,
}

#[derive(Clone, Copy)]
struct Entry {
    tag: u16,
    typ: u16,
    count: u32,
    /// Offset of the 4-byte value/offset field.
    field: usize,
}

struct Ifd<'s, 'a> {
    t: &'s Tiff<'a>,
    entries: Vec<Entry>,
    next: u32,
}

impl<'a> Tiff<'a> {
    fn new(d: &'a [u8]) -> Option<Self> {
        let le = match d.get(0..2)? {
            b"II" => true,
            b"MM" => false,
            _ => return None,
        };
        let m: [u8; 2] = d.get(2..4)?.try_into().ok()?;
        let magic = if le {
            u16::from_le_bytes(m)
        } else {
            u16::from_be_bytes(m)
        };
        // 42 = TIFF, 0x4F52/0x5352 = Olympus ORF, 0x55 = Panasonic RW2.
        let raw_magic = matches!(magic, 0x4F52 | 0x5352 | 0x55);
        (magic == 42 || raw_magic).then_some(Self { d, le, raw_magic })
    }

    fn u16(&self, off: usize) -> Option<u16> {
        let b: [u8; 2] = self.d.get(off..off.checked_add(2)?)?.try_into().ok()?;
        Some(if self.le {
            u16::from_le_bytes(b)
        } else {
            u16::from_be_bytes(b)
        })
    }

    fn u32(&self, off: usize) -> Option<u32> {
        let b: [u8; 4] = self.d.get(off..off.checked_add(4)?)?.try_into().ok()?;
        Some(if self.le {
            u32::from_le_bytes(b)
        } else {
            u32::from_be_bytes(b)
        })
    }

    fn ifd<'s>(&'s self, off: usize) -> Option<Ifd<'s, 'a>> {
        if off < 8 {
            return None;
        }
        let n = usize::from(self.u16(off)?);
        if n == 0 || n > MAX_IFD_ENTRIES {
            return None;
        }
        let mut entries = Vec::with_capacity(n);
        for i in 0..n {
            let e = off.checked_add(2)?.checked_add(i.checked_mul(12)?)?;
            entries.push(Entry {
                tag: self.u16(e)?,
                typ: self.u16(e + 2)?,
                count: self.u32(e + 4)?,
                field: e + 8,
            });
        }
        let next = self.u32(off + 2 + n * 12).unwrap_or(0);
        Some(Ifd {
            t: self,
            entries,
            next,
        })
    }

    /// First integer value (SHORT/LONG) of an entry.
    fn first_uint(&self, e: &Entry) -> Option<u32> {
        match e.typ {
            3 => self.u16(e.field).map(u32::from),
            4 | 13 => self.u32(e.field),
            _ => None,
        }
    }

    /// Up to `max` LONG values (e.g. SubIFD offsets).
    fn longs(&self, e: &Entry, max: usize) -> Vec<u32> {
        if !matches!(e.typ, 4 | 13) {
            return Vec::new();
        }
        let n = (e.count as usize).min(max);
        let base = if n <= 1 {
            Some(e.field)
        } else {
            self.u32(e.field).map(|o| o as usize)
        };
        let Some(base) = base else { return Vec::new() };
        (0..n)
            .filter_map(|i| self.u32(base.checked_add(i.checked_mul(4)?)?))
            .collect()
    }
}

impl Ifd<'_, '_> {
    fn find(&self, tag: u16) -> Option<&Entry> {
        self.entries.iter().find(|e| e.tag == tag)
    }

    fn uint(&self, tag: u16) -> Option<u32> {
        self.find(tag).and_then(|e| self.t.first_uint(e))
    }

    /// JPEG byte ranges referenced by this IFD.
    fn jpeg_ranges(&self) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        if let (Some(o), Some(l)) = (self.uint(0x201), self.uint(0x202)) {
            out.push((o as usize, l as usize));
        }
        if matches!(self.uint(0x103), Some(6 | 7))
            && let (Some(so), Some(sl)) = (self.find(0x111), self.find(0x117))
            && so.count == 1
            && sl.count == 1
            && let (Some(o), Some(l)) = (self.t.first_uint(so), self.t.first_uint(sl))
        {
            out.push((o as usize, l as usize));
        }
        out
    }
}

fn tiff_preview(data: &[u8]) -> Option<Preview<'_>> {
    let t = Tiff::new(data)?;
    let mut todo = vec![(t.u32(4)? as usize, 0usize)];
    let mut seen = HashSet::new();
    let mut best: Option<(u64, &[u8])> = None;
    while let Some((off, depth)) = todo.pop() {
        if seen.len() >= MAX_IFDS || !seen.insert(off) {
            continue;
        }
        let Some(ifd) = t.ifd(off) else { continue };
        for (o, l) in ifd.jpeg_ranges() {
            let Some(end) = o.checked_add(l) else {
                continue;
            };
            if let Some(slice) = data.get(o..end)
                && let Some(area) = valid_jpeg(slice)
                && best.is_none_or(|(a, _)| area > a)
            {
                best = Some((area, slice));
            }
        }
        if ifd.next != 0 && depth == 0 {
            todo.push((ifd.next as usize, 0));
        }
        if depth < 3
            && let Some(sub) = ifd.find(0x14A)
        {
            todo.extend(t.longs(sub, 8).into_iter().map(|o| (o as usize, depth + 1)));
        }
    }
    best.map(|(_, jpeg)| Preview {
        jpeg,
        exif: Some(data),
    })
}

// ---- Fujifilm RAF ------------------------------------------------------------------------

fn raf_preview(data: &[u8]) -> Option<Preview<'_>> {
    let off = u32::from_be_bytes(data.get(84..88)?.try_into().ok()?) as usize;
    let len = u32::from_be_bytes(data.get(88..92)?.try_into().ok()?) as usize;
    let jpeg = data.get(off..off.checked_add(len)?)?;
    valid_jpeg(jpeg)?;
    Some(Preview { jpeg, exif: None })
}

// ---- ISO-BMFF ----------------------------------------------------------------------------

struct BoxRef<'a> {
    kind: [u8; 4],
    body: &'a [u8],
}

/// Child boxes of `d` (bounds-checked; stops at the first malformed header).
fn boxes(d: &[u8]) -> Vec<BoxRef<'_>> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos + 8 <= d.len() && out.len() < MAX_BOXES {
        let size32 = u32::from_be_bytes([d[pos], d[pos + 1], d[pos + 2], d[pos + 3]]) as u64;
        let kind = [d[pos + 4], d[pos + 5], d[pos + 6], d[pos + 7]];
        let (hdr, size) = match size32 {
            0 => (8usize, (d.len() - pos) as u64),
            1 => {
                let Some(b) = d.get(pos + 8..pos + 16) else {
                    break;
                };
                (16, u64::from_be_bytes(b.try_into().expect("8 bytes")))
            }
            n => (8, n),
        };
        if size < hdr as u64 {
            break;
        }
        let Some(end) = usize::try_from(size)
            .ok()
            .and_then(|s| pos.checked_add(s))
            .filter(|&e| e <= d.len())
        else {
            break;
        };
        out.push(BoxRef {
            kind,
            body: &d[pos + hdr..end],
        });
        pos = end;
    }
    out
}

fn first_jpeg_in(body: &[u8]) -> Option<&[u8]> {
    let head = body.get(..body.len().min(64))?;
    let at = head.windows(3).position(|w| w == [0xFF, 0xD8, 0xFF])?;
    let jpeg = &body[at..];
    valid_jpeg(jpeg)?;
    Some(jpeg)
}

fn bmff_raw_preview(data: &[u8]) -> Option<Preview<'_>> {
    let mut best: Option<(u64, &[u8])> = None;
    let mut exif = None;
    let mut budget = MAX_BOXES;
    walk_cr3(data, 0, &mut budget, &mut best, &mut exif);
    best.map(|(_, jpeg)| Preview { jpeg, exif })
}

fn walk_cr3<'a>(
    d: &'a [u8],
    depth: usize,
    budget: &mut usize,
    best: &mut Option<(u64, &'a [u8])>,
    exif: &mut Option<&'a [u8]>,
) {
    if depth > MAX_BOX_DEPTH {
        return;
    }
    for b in boxes(d) {
        if *budget == 0 {
            return;
        }
        *budget -= 1;
        match &b.kind {
            b"moov" => walk_cr3(b.body, depth + 1, budget, best, exif),
            // 16-byte extended type, then child boxes.
            b"uuid" => {
                if let Some(rest) = b.body.get(16..) {
                    walk_cr3(rest, depth + 1, budget, best, exif);
                }
            }
            b"PRVW" | b"THMB" => {
                if let Some(j) = first_jpeg_in(b.body)
                    && let Some(area) = valid_jpeg(j)
                    && best.is_none_or(|(a, _)| area > a)
                {
                    *best = Some((area, j));
                }
            }
            b"CMT1" if exif.is_none() && Tiff::new(b.body).is_some() => *exif = Some(b.body),
            _ => {}
        }
    }
}

// ---- HEIC / HEIF -------------------------------------------------------------------------

fn be_uint(b: &[u8]) -> Option<u64> {
    (b.len() <= 8).then(|| b.iter().fold(0u64, |a, &x| (a << 8) | u64::from(x)))
}

/// Cursor over a big-endian byte slice.
struct Cur<'a>(&'a [u8]);

impl<'a> Cur<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (a, b) = (self.0.get(..n)?, self.0.get(n..)?);
        self.0 = b;
        Some(a)
    }

    fn uint(&mut self, n: usize) -> Option<u64> {
        be_uint(self.take(n)?)
    }
}

/// The Exif item payload: `(tiff bytes)`.
fn heic_exif(data: &[u8]) -> Option<&[u8]> {
    let meta = boxes(data).into_iter().find(|b| &b.kind == b"meta")?;
    let inner = meta.body.get(4..)?; // full box: version + flags
    let kids = boxes(inner);
    let iinf = kids.iter().find(|b| &b.kind == b"iinf")?;
    let iloc = kids.iter().find(|b| &b.kind == b"iloc")?;

    // Find the item id whose type is 'Exif'.
    let mut c = Cur(iinf.body);
    let ver = c.uint(1)?;
    c.take(3)?;
    let count = if ver == 0 { c.uint(2)? } else { c.uint(4)? };
    let item_id = boxes(c.0)
        .into_iter()
        .take(count.min(4096) as usize)
        .find_map(|infe| {
            if &infe.kind != b"infe" {
                return None;
            }
            let mut c = Cur(infe.body);
            let v = c.uint(1)?;
            c.take(3)?;
            if v < 2 {
                return None;
            }
            let id = if v == 2 { c.uint(2)? } else { c.uint(4)? };
            c.take(2)?; // protection index
            (c.take(4)? == b"Exif").then_some(id)
        })?;

    // Resolve it through iloc.
    let mut c = Cur(iloc.body);
    let ver = c.uint(1)?;
    c.take(3)?;
    let sizes = c.uint(1)?;
    let (off_sz, len_sz) = (((sizes >> 4) & 0xF) as usize, (sizes & 0xF) as usize);
    let sizes2 = c.uint(1)?;
    let base_sz = ((sizes2 >> 4) & 0xF) as usize;
    let idx_sz = if ver == 1 || ver == 2 {
        (sizes2 & 0xF) as usize
    } else {
        0
    };
    let items = if ver < 2 { c.uint(2)? } else { c.uint(4)? };
    for _ in 0..items.min(65_536) {
        let id = if ver < 2 { c.uint(2)? } else { c.uint(4)? };
        let method = if ver == 1 || ver == 2 {
            c.uint(2)? & 0xF
        } else {
            0
        };
        c.take(2)?; // data reference index
        let base = c.uint(base_sz)?;
        let extents = c.uint(2)?;
        let mut first = None;
        for i in 0..extents.min(64) {
            if idx_sz > 0 {
                c.take(idx_sz)?;
            }
            let o = c.uint(off_sz)?;
            let l = c.uint(len_sz)?;
            if i == 0 {
                first = Some((o, l));
            }
        }
        if id == item_id && method == 0 {
            let (o, l) = first?;
            let start = usize::try_from(base.checked_add(o)?).ok()?;
            let payload = data.get(start..start.checked_add(usize::try_from(l).ok()?)?)?;
            let skip = u32::from_be_bytes(payload.get(0..4)?.try_into().ok()?) as usize;
            return payload.get(4usize.checked_add(skip)?..);
        }
    }
    None
}

fn heic_preview(data: &[u8]) -> Option<Preview<'_>> {
    let exif = heic_exif(data)?;
    let block = crate::meta::ExifBlock::from_tiff(exif)?;
    let thumb = block.thumbnail_range()?;
    let jpeg = exif.get(thumb.0..thumb.1)?;
    valid_jpeg(jpeg)?;
    Some(Preview {
        jpeg,
        exif: Some(exif),
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::meta::jpeg_segments;
    use crate::synth;

    fn le16(v: u16) -> [u8; 2] {
        v.to_le_bytes()
    }
    fn le32(v: u32) -> [u8; 4] {
        v.to_le_bytes()
    }

    fn entry(tag: u16, typ: u16, count: u32, value: u32) -> Vec<u8> {
        let mut e = Vec::new();
        e.extend(le16(tag));
        e.extend(le16(typ));
        e.extend(le32(count));
        e.extend(le32(value));
        e
    }

    /// Minimal DNG-like TIFF: IFD0 {DNGVersion, Orientation, SubIFDs} -> SubIFD {JPEG interchange}.
    pub(crate) fn fake_dng(jpeg: &[u8], orientation: u16) -> Vec<u8> {
        let ifd0_off = 8u32;
        let ifd0_len = 2 + 3 * 12 + 4;
        let sub_off = ifd0_off + ifd0_len as u32;
        let sub_len = 2 + 2 * 12 + 4;
        let jpeg_off = sub_off + sub_len as u32;
        let mut d = b"II*\0".to_vec();
        d.extend(le32(ifd0_off));
        d.extend(le16(3));
        d.extend(entry(0x0112, 3, 1, u32::from(orientation)));
        d.extend(entry(0x014A, 4, 1, sub_off));
        d.extend(entry(0xC612, 1, 4, u32::from_le_bytes([1, 4, 0, 0])));
        d.extend(le32(0));
        d.extend(le16(2));
        d.extend(entry(0x0201, 4, 1, jpeg_off));
        d.extend(entry(0x0202, 4, 1, jpeg.len() as u32));
        d.extend(le32(0));
        d.extend_from_slice(jpeg);
        d
    }

    #[test]
    fn dng_preview_found_and_oriented() {
        let jpg = synth::jpeg(64, 48, 80);
        let dng = fake_dng(&jpg, 6);
        assert!(is_raw_tiff(&dng));
        let p = preview(ImageFormat::Raw, &dng).expect("preview");
        assert_eq!(p.jpeg, &jpg[..]);
        let img = crate::decode_bytes(&dng, &crate::DecodeOptions::default()).unwrap();
        assert_eq!((img.width, img.height), (48, 64)); // orientation 6 swaps axes
    }

    #[test]
    fn plain_tiff_is_not_raw() {
        let mut buf = Vec::new();
        image::RgbaImage::new(4, 4)
            .write_to(
                &mut std::io::Cursor::new(&mut buf),
                image::ImageFormat::Tiff,
            )
            .unwrap();
        assert!(!is_raw_tiff(&buf));
    }

    #[test]
    fn ifd_loops_and_truncation_do_not_hang_or_panic() {
        let jpg = synth::jpeg(16, 16, 50);
        let mut dng = fake_dng(&jpg, 1);
        // Point IFD0's next link back at itself.
        let next = 8 + 2 + 36;
        dng[next..next + 4].copy_from_slice(&le32(8));
        let _ = preview(ImageFormat::Raw, &dng);
        for cut in 0..dng.len().min(200) {
            let _ = preview(ImageFormat::Raw, &dng[..cut]);
            let _ = is_raw_tiff(&dng[..cut]);
        }
        // Absurd JPEG length.
        let mut bad = fake_dng(&jpg, 1);
        let len_at = 8 + 2 + 36 + 4 + 2 + 12 + 8;
        bad[len_at..len_at + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(preview(ImageFormat::Raw, &bad).is_none());
    }

    fn bmff_box(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut v = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        v.extend_from_slice(kind);
        v.extend_from_slice(body);
        v
    }

    #[test]
    fn cr3_preview_found() {
        let jpg = synth::jpeg(80, 60, 80);
        let mut prvw = vec![0u8; 20];
        prvw.extend_from_slice(&jpg);
        let mut uuid_body = vec![0xEA; 16];
        uuid_body.extend(bmff_box(b"PRVW", &prvw));
        let mut file = bmff_box(b"ftyp", b"crx \0\0\0\x01crx isom");
        file.extend(bmff_box(b"uuid", &uuid_body));
        assert_eq!(crate::sniff(&file), Some(ImageFormat::Raw));
        let img = crate::decode_bytes(&file, &crate::DecodeOptions::default()).unwrap();
        assert_eq!((img.width, img.height), (80, 60));
        for cut in 0..file.len().min(120) {
            let _ = preview(ImageFormat::Raw, &file[..cut]);
        }
    }

    #[test]
    fn heic_exif_thumbnail_preview() {
        let thumb = synth::jpeg(32, 24, 70);
        let jpg = synth::with_exif(&synth::jpeg(64, 48, 80), 1, Some(&thumb));
        // Pull the TIFF block back out of the synthetic JPEG and wrap it as a HEIF Exif item.
        let tiff = jpeg_segments(&jpg, |m, p| {
            (m == 0xE1 && p.starts_with(b"Exif\0\0")).then(|| p[6..].to_vec())
        })
        .unwrap();
        let mut item = 0u32.to_be_bytes().to_vec();
        item.extend_from_slice(&tiff);

        let mut infe = vec![2, 0, 0, 0, 0, 1, 0, 0];
        infe.extend_from_slice(b"Exif");
        infe.push(0);
        let mut iinf = vec![0, 0, 0, 0, 0, 1];
        iinf.extend(bmff_box(b"infe", &infe));

        // iloc v0: offset_size 4, length_size 4, base_offset_size 0; 1 item id 1, 1 extent.
        let build = |off: u32| {
            let mut iloc = vec![0, 0, 0, 0, 0x44, 0x00, 0, 1, 0, 1, 0, 0, 0, 1];
            iloc.extend(off.to_be_bytes());
            iloc.extend((item.len() as u32).to_be_bytes());
            let mut meta = vec![0, 0, 0, 0];
            meta.extend(bmff_box(b"iinf", &iinf));
            meta.extend(bmff_box(b"iloc", &iloc));
            let mut f = bmff_box(b"ftyp", b"heic\0\0\0\0mif1heic");
            f.extend(bmff_box(b"meta", &meta));
            f
        };
        let probe = build(0);
        let file = {
            let mut f = build(probe.len() as u32 + 8);
            f.extend(bmff_box(b"mdat", &item));
            f
        };
        assert_eq!(crate::sniff(&file), Some(ImageFormat::Heic));
        let img = crate::decode_bytes(&file, &crate::DecodeOptions::default()).unwrap();
        assert_eq!((img.width, img.height), (32, 24));
        // No preview at all -> a clear error rather than a panic.
        let bare = bmff_box(b"ftyp", b"heic\0\0\0\0mif1heic");
        assert!(matches!(
            crate::decode_bytes(&bare, &crate::DecodeOptions::default()),
            Err(crate::Error::NoPreview(ImageFormat::Heic))
        ));
        for cut in 0..file.len().min(160) {
            let _ = crate::decode_bytes(&file[..cut], &crate::DecodeOptions::default());
        }
    }
}
