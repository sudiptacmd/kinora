//! Versioned decoder control messages. Bulk image data travels separately.

use std::io::{self, Read, Write};

use kinora_core::{ColorRange, ColorSpace, MediaInfo, Micros, PixelFormat, TrackKind};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::AudioTarget;

const VERSION: u8 = 3;
const MAX_MESSAGE: usize = 256 * 1024;
pub(super) const MAX_BLOB: usize = 128 * 1024 * 1024;
/// Largest `ReadAt` length a child may request.
pub(super) const MAX_READ: u32 = 1024 * 1024;
/// Largest payload of one `ReadData` reply (must fit in `MAX_MESSAGE`); longer requests get a
/// short read, which `Read` permits.
pub(super) const MAX_READ_REPLY: usize = 128 * 1024;
pub(super) const MAX_DIMENSION: u32 = 8192;
pub(super) const MAX_TIME: Micros = 366 * 24 * 60 * 60 * 1_000_000;

#[derive(Debug, Serialize, Deserialize)]
pub(super) enum Input {
    #[cfg(unix)]
    File(Vec<u8>),
    #[cfg(windows)]
    File(Vec<u16>),
    Network(String),
    /// Bytes are served by the parent over `Reply::ReadAt` / `Command::Read*`.
    Reader {
        name: Option<String>,
        size: Option<u64>,
    },
    /// Sequential fragmented MP4, timestamped on the original movie timeline.
    LiveReader {
        start_us: Micros,
    },
}

impl Input {
    pub fn file(path: &std::path::Path) -> Self {
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            Self::File(path.as_os_str().as_bytes().to_vec())
        }
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt;
            Self::File(path.as_os_str().encode_wide().collect())
        }
    }

    #[cfg(unix)]
    pub fn path(bytes: Vec<u8>) -> std::path::PathBuf {
        use std::os::unix::ffi::OsStringExt;
        std::ffi::OsString::from_vec(bytes).into()
    }

    #[cfg(windows)]
    pub fn path(bytes: Vec<u16>) -> std::path::PathBuf {
        use std::os::windows::ffi::OsStringExt;
        std::ffi::OsString::from_wide(&bytes).into()
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) enum Mode {
    Playback,
    Thumbnail(u32),
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) enum Command {
    Open(Input, Mode),
    Read,
    AudioTarget {
        sample_rate: u32,
        channels: u16,
    },
    Seek(Micros, bool),
    Select(TrackKind, Option<u32>),
    Thumbnail(Micros),
    Poster,
    Cancel,
    /// Answer to `Reply::ReadAt { seq }`: 1..=`MAX_READ_REPLY` bytes at the requested offset.
    ReadData {
        seq: u32,
        data: Vec<u8>,
    },
    ReadEof {
        seq: u32,
    },
    ReadError {
        seq: u32,
        message: String,
    },
    #[cfg(windows)]
    Mapping(u64),
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Opened {
    pub info: MediaInfo,
    pub selected: [Option<u32>; 3],
    pub warning: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) enum Reply {
    Opened(Opened),
    PreviewOpened(Option<String>),
    Ready,
    Track(Option<String>),
    Video(Video),
    Audio(Audio),
    Subtitle(Subtitle),
    Image {
        width: u32,
        height: u32,
        blob: Blob,
    },
    Eof,
    Error(String),
    /// The child wants bytes of a `Input::Reader` source. At most one is outstanding.
    ReadAt(ReadRequest),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct ReadRequest {
    pub seq: u32,
    pub offset: u64,
    pub len: u32,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub(super) struct Blob {
    pub len: u32,
    pub slot: u8,
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Video {
    pub pts: Micros,
    pub width: u32,
    pub height: u32,
    pub format: PixelFormat,
    pub space: ColorSpace,
    pub range: ColorRange,
    pub strides: [u32; 3],
    pub blob: Blob,
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Audio {
    pub pts: Micros,
    pub sample_rate: u32,
    pub channels: u16,
    pub samples: Vec<f32>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Subtitle {
    pub start: Micros,
    pub end: Micros,
    pub payload: SubtitleData,
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) enum SubtitleData {
    Text(String, bool),
    Bitmap {
        canvas_w: u32,
        canvas_h: u32,
        rects: Vec<Rect>,
        blob: Option<Blob>,
    },
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Rect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

pub(super) fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid decoder message")
}

pub(super) fn write<T: Serialize>(w: &mut impl Write, message: &T) -> io::Result<()> {
    let mut inline = [0; 512];
    let mut heap;
    let data = match postcard::to_slice(message, &mut inline[5..]) {
        Ok(encoded) => {
            let len = encoded.len();
            &mut inline[..len + 5]
        }
        Err(postcard::Error::SerializeBufferFull) => {
            heap = postcard::to_extend(message, vec![0; 5]).map_err(|_| invalid())?;
            heap.as_mut_slice()
        }
        Err(_) => return Err(invalid()),
    };
    let len = data.len() - 5;
    if !(1..=MAX_MESSAGE).contains(&len) {
        return Err(invalid());
    }
    data[..4].copy_from_slice(&(len as u32).to_le_bytes());
    data[4] = VERSION;
    w.write_all(data)?;
    w.flush()
}

pub(super) fn read<T: DeserializeOwned>(r: &mut impl Read) -> io::Result<T> {
    let mut header = [0; 5];
    r.read_exact(&mut header)?;
    let len = u32::from_le_bytes([header[0], header[1], header[2], header[3]]) as usize;
    if header[4] != VERSION || !(1..=MAX_MESSAGE).contains(&len) {
        return Err(invalid());
    }
    let mut inline = [0; 512];
    let mut heap;
    let data = if len <= inline.len() {
        &mut inline[..len]
    } else {
        heap = vec![0; len];
        heap.as_mut_slice()
    };
    r.read_exact(data)?;
    let (value, tail) = postcard::take_from_bytes(data).map_err(|_| invalid())?;
    if !tail.is_empty() {
        return Err(invalid());
    }
    Ok(value)
}

pub(super) fn dimensions(w: u32, h: u32) -> bool {
    (1..=MAX_DIMENSION).contains(&w) && (1..=MAX_DIMENSION).contains(&h)
}

fn metadata_dimensions(w: u32, h: u32) -> bool {
    w <= MAX_DIMENSION && h <= MAX_DIMENSION
}

pub(super) fn time(pts: Micros) -> bool {
    (-MAX_TIME..=MAX_TIME).contains(&pts)
}

pub(super) fn text(s: &str, max: usize) -> bool {
    s.len() <= max && !s.contains('\0')
}

pub(super) fn audio_target(target: AudioTarget) -> bool {
    (1..=32).contains(&target.channels) && (4_000..=384_000).contains(&target.sample_rate)
}

impl Opened {
    pub fn validate(&self) -> io::Result<()> {
        let info = &self.info;
        let mut ids = std::collections::HashSet::new();
        if !metadata_dimensions(info.width, info.height)
            || info
                .frame_rate
                .is_some_and(|f| !(0.001..=1000.0).contains(&f))
            || self.selected[2].is_some()
            || info.duration.is_some_and(|d| d <= 0 || !time(d))
            || info.seekable && info.duration.is_none()
            || info.title.as_ref().is_some_and(|s| !text(s, 4096))
            || self.warning.as_ref().is_some_and(|s| !text(s, 4096))
            || info.tracks.len() > 512
            || info.chapters.len() > 4096
            || info
                .chapters
                .iter()
                .any(|c| !time(c.start) || !time(c.end) || c.end < c.start || !text(&c.title, 4096))
            || info.tracks.iter().any(|t| {
                !ids.insert(t.id)
                    || t.id > 65535
                    || !text(&t.codec, 128)
                    || t.language.as_ref().is_some_and(|s| !text(s, 128))
                    || t.title.as_ref().is_some_and(|s| !text(s, 4096))
                    || !metadata_dimensions(t.width.unwrap_or(0), t.height.unwrap_or(0))
                    || t.channels.is_some_and(|c| !(1..=64).contains(&c))
                    || t.sample_rate.is_some_and(|r| !(1..=768_000).contains(&r))
            })
        {
            return Err(invalid());
        }
        for (id, kind) in self.selected.iter().zip(super::KINDS) {
            if let Some(id) = id
                && !info.tracks.iter().any(|t| t.id == *id && t.kind == kind)
            {
                return Err(invalid());
            }
        }
        Ok(())
    }
}

impl Video {
    /// Tight bounds for each plane, accounting for odd-sized 4:2:0 frames.
    pub fn layout(&self) -> io::Result<Vec<(usize, usize)>> {
        if !dimensions(self.width, self.height) || !time(self.pts) {
            return Err(invalid());
        }
        let (w, h) = (self.width, self.height);
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        let geometry: &[(u32, u32)] = match self.format {
            PixelFormat::Nv12 => &[(w, h), (cw * 2, ch)],
            PixelFormat::I420 => &[(w, h), (cw, ch), (cw, ch)],
            PixelFormat::I010 => &[(w * 2, h), (cw * 2, ch), (cw * 2, ch)],
            PixelFormat::P010 => &[(w * 2, h), (cw * 4, ch)],
            PixelFormat::Rgba8 => &[(w * 4, h)],
        };
        let mut offset = 0usize;
        let mut planes = Vec::with_capacity(geometry.len());
        for ((min_stride, rows), stride) in geometry.iter().copied().zip(self.strides) {
            let alignment = match self.format {
                PixelFormat::I010 => 2,
                PixelFormat::P010 if planes.is_empty() => 2,
                PixelFormat::P010 | PixelFormat::Rgba8 => 4,
                PixelFormat::Nv12 if !planes.is_empty() => 2,
                _ => 1,
            };
            if stride < min_stride || stride > min_stride + 1024 || stride % alignment != 0 {
                return Err(invalid());
            }
            let end = offset + (stride as usize) * (rows as usize);
            planes.push((offset, end));
            offset = end;
        }
        if self.strides[geometry.len()..]
            .iter()
            .any(|&stride| stride != 0)
            || offset > MAX_BLOB
            || offset != self.blob.len as usize
        {
            return Err(invalid());
        }
        Ok(planes)
    }
}

impl Audio {
    pub fn validate(&self, target: AudioTarget) -> io::Result<()> {
        if !time(self.pts)
            || !audio_target(target)
            || (self.sample_rate, self.channels) != (target.sample_rate, target.channels)
            || self.samples.is_empty()
            || !self
                .samples
                .len()
                .is_multiple_of(usize::from(self.channels))
            || self.samples.iter().any(|v| !v.is_finite())
        {
            return Err(invalid());
        }
        Ok(())
    }
}

pub(super) fn rgba_len(w: u32, h: u32) -> io::Result<usize> {
    if !dimensions(w, h) {
        return Err(invalid());
    }
    let len = w as usize * h as usize * 4;
    if len > MAX_BLOB {
        return Err(invalid());
    }
    Ok(len)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn framing_and_untrusted_inputs() {
        let mut frame = Vec::new();
        write(&mut frame, &Reply::Track(Some("header".into()))).unwrap();
        assert!(matches!(read(&mut &frame[..]), Ok(Reply::Track(Some(s))) if s == "header"));
        for n in 0..frame.len() {
            assert!(read::<Reply>(&mut &frame[..n]).is_err());
        }
        frame[4] += 1;
        assert!(read::<Reply>(&mut &frame[..]).is_err());
        assert!(read::<Reply>(&mut [255; 5].as_slice()).is_err());

        let mut random = 123456789u32;
        for size in (1..=1024u32).cycle().take(12_000) {
            let mut frame = size.to_le_bytes().to_vec();
            frame.push(VERSION);
            frame.extend((0..size).map(|_| {
                random ^= random << 13;
                random ^= random >> 17;
                random ^= random << 5;
                random as u8
            }));
            let _ = read::<Reply>(&mut &frame[..]);
        }
    }

    #[test]
    fn rejects_invalid_planes_and_metadata() {
        let mut frame = Video {
            pts: 0,
            width: 3,
            height: 3,
            format: PixelFormat::Nv12,
            space: ColorSpace::Bt709,
            range: ColorRange::Limited,
            strides: [3, 4, 0],
            blob: Blob { len: 17, slot: 0 },
        };
        assert_eq!(frame.layout().unwrap(), [(0, 9), (9, 17)]);
        frame.strides[1] = u32::MAX;
        assert!(frame.layout().is_err());
        frame.strides[1] = 4;
        frame.blob.len -= 1;
        assert!(frame.layout().is_err());
        let info = MediaInfo {
            frame_rate: Some(f64::NAN),
            ..Default::default()
        };
        assert!(
            Opened {
                info,
                selected: [None; 3],
                warning: None
            }
            .validate()
            .is_err()
        );
    }
}
