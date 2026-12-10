//! Deterministic fake camera for tests, CI and `KINORA_FAKE_CAMERA`.
//!
//! `KINORA_FAKE_CAMERA=pattern|bars|motion[:WxH@fps]` (default `1280x720@30`), plus the failure
//! modes `denied`, `nodevice`, `busy` and `lost[:N]` (device disappears after N frames, default
//! 30). `KINORA_FAKE_CAMERA=y4m:<path>[@fps]` loops an 8-bit 4:2:0 file. Synthetic frames
//! carry two rows of [`MARKER_BLOCKS`] luma blocks at the top: a 16-bit frame
//! counter and the capture time in milliseconds (mod 65536), readable with [`decode_markers`] so
//! tests can check loss, freezes and latency end to end (the blocks are 16/235 luma and survive
//! lossy coding).

use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crossbeam_channel::bounded;

use crate::frame::{I420Frame, RawFormat, RawFrame};
use crate::source::{
    CameraDevice, CameraError, CameraSource, CameraStream, CaptureEvent, OpenRequest,
};

/// Bits per marker row.
pub const MARKER_BLOCKS: usize = 16;
const MARKER_ROWS: usize = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FakePattern {
    /// Smooth moving gradient (compresses well).
    Pattern,
    /// Static colour bars.
    Bars,
    /// Gradient plus a bouncing square (real motion for the encoder).
    Motion,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FakeBehavior {
    Normal,
    /// `open` fails with [`CameraError::PermissionDenied`].
    PermissionDenied,
    /// No devices; `open` fails with `NoDevice`.
    NoDevices,
    /// `open` fails with `Busy`.
    Busy,
    /// Delivers this many frames, then reports the device lost.
    LostAfter(u32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FakeSpec {
    pub pattern: FakePattern,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
}

impl Default for FakeSpec {
    fn default() -> Self {
        Self {
            pattern: FakePattern::Motion,
            width: 1280,
            height: 720,
            fps: 30,
        }
    }
}

#[derive(Debug, Clone)]
pub struct FakeCamera {
    spec: FakeSpec,
    behavior: FakeBehavior,
    y4m: Option<String>,
}

impl FakeCamera {
    pub fn new(spec: FakeSpec) -> Self {
        Self::with_spec_and_behavior(spec, FakeBehavior::Normal)
    }

    pub fn with_behavior(behavior: FakeBehavior) -> Self {
        Self::with_spec_and_behavior(FakeSpec::default(), behavior)
    }

    pub fn with_spec_and_behavior(spec: FakeSpec, behavior: FakeBehavior) -> Self {
        Self {
            spec,
            behavior,
            y4m: None,
        }
    }

    /// The synthetic pattern configuration. File playback reports its mode on the stream.
    pub fn spec(&self) -> FakeSpec {
        self.spec
    }
}

/// Parse `KINORA_FAKE_CAMERA`; `None` when unset or empty.
pub fn fake_from_env() -> Option<FakeCamera> {
    let v = std::env::var("KINORA_FAKE_CAMERA").ok()?;
    FakeCamera::parse(v.trim())
}

impl FakeCamera {
    /// Parse a spec string (see the module docs). Unknown words give `None`.
    pub fn parse(s: &str) -> Option<FakeCamera> {
        if let Some(setting) = s.strip_prefix("y4m:") {
            return Some(FakeCamera {
                y4m: Some(setting.to_owned()),
                ..Self::new(FakeSpec::default())
            });
        }
        let (kind, rest) = s.split_once(':').unwrap_or((s, ""));
        let mut spec = FakeSpec::default();
        let mut behavior = FakeBehavior::Normal;
        match kind {
            "pattern" => spec.pattern = FakePattern::Pattern,
            "bars" => spec.pattern = FakePattern::Bars,
            "motion" => spec.pattern = FakePattern::Motion,
            "denied" => behavior = FakeBehavior::PermissionDenied,
            "nodevice" => behavior = FakeBehavior::NoDevices,
            "busy" => behavior = FakeBehavior::Busy,
            "lost" => behavior = FakeBehavior::LostAfter(rest.parse().unwrap_or(30)),
            _ => return None,
        }
        if matches!(kind, "pattern" | "bars" | "motion") && !rest.is_empty() {
            let (dims, fps) = rest.split_once('@').unwrap_or((rest, ""));
            if let Some((w, h)) = dims.split_once('x') {
                spec.width = w.parse().ok()?;
                spec.height = h.parse().ok()?;
            }
            if !fps.is_empty() {
                spec.fps = fps.parse().ok()?;
            }
        }
        spec.width = spec.width.clamp(32, 3840) & !1;
        spec.height = spec.height.clamp(32, 2160) & !1;
        spec.fps = spec.fps.clamp(1, 120);
        Some(Self::with_spec_and_behavior(spec, behavior))
    }
}

impl CameraSource for FakeCamera {
    fn devices(&self) -> Result<Vec<CameraDevice>, CameraError> {
        if self.behavior == FakeBehavior::NoDevices {
            return Ok(Vec::new());
        }
        Ok(vec![
            CameraDevice {
                id: "fake:0".into(),
                name: "Kinora test camera".into(),
                is_default: true,
            },
            CameraDevice {
                id: "fake:1".into(),
                name: "Kinora test camera (second)".into(),
                is_default: false,
            },
        ])
    }

    fn open(
        &self,
        device: Option<&str>,
        _request: OpenRequest,
    ) -> Result<CameraStream, CameraError> {
        match self.behavior {
            FakeBehavior::PermissionDenied => return Err(CameraError::PermissionDenied),
            FakeBehavior::NoDevices => return Err(CameraError::NoDevice("no cameras".into())),
            FakeBehavior::Busy => return Err(CameraError::Busy("in use".into())),
            _ => {}
        }
        if let Some(id) = device
            && !id.starts_with("fake:")
        {
            return Err(CameraError::NoDevice(id.to_string()));
        }
        let spec = self.spec;
        let (mut y4m, mode, file_period) = if let Some(setting) = &self.y4m {
            let (reader, mode, period) = Y4mReader::open(setting)?;
            (Some(reader), mode, Some(period))
        } else {
            (
                None,
                OpenRequest {
                    width: spec.width,
                    height: spec.height,
                    fps: spec.fps,
                },
                None,
            )
        };
        let lost_after = match self.behavior {
            FakeBehavior::LostAfter(n) => Some(n),
            _ => None,
        };
        let (tx, rx) = bounded(2);
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        let thread = std::thread::Builder::new()
            .name("fake-camera".into())
            .spawn(move || {
                let period = file_period
                    .unwrap_or_else(|| Duration::from_secs_f64(1.0 / f64::from(spec.fps)));
                let t0 = Instant::now();
                let mut n: u32 = 0;
                while !stop2.load(Ordering::Acquire) {
                    if lost_after.is_some_and(|l| n >= l) {
                        let _ = tx.send_timeout(
                            CaptureEvent::Lost("fake camera unplugged".into()),
                            Duration::from_secs(1),
                        );
                        return;
                    }
                    let due = t0 + period * n;
                    if let Some(wait) = due.checked_duration_since(Instant::now()) {
                        std::thread::sleep(wait.min(Duration::from_millis(20)));
                        if Instant::now() < due {
                            continue;
                        }
                    }
                    let captured = Instant::now();
                    let (width, height, data) = if let Some(reader) = &mut y4m {
                        match reader.next_frame() {
                            Ok(data) => (mode.width, mode.height, data),
                            Err(e) => {
                                let _ = tx.send_timeout(
                                    CaptureEvent::Lost(format!("Y4M playback failed: {e}")),
                                    Duration::from_secs(1),
                                );
                                return;
                            }
                        }
                    } else {
                        let ms = captured.duration_since(t0).as_millis() as u32;
                        let f = render(&spec, n, ms);
                        (f.width, f.height, [f.y, f.u, f.v].concat())
                    };
                    n = n.wrapping_add(1);
                    let raw = RawFrame {
                        width,
                        height,
                        format: RawFormat::I420,
                        data,
                        captured,
                    };
                    // Consumer lagging: drop the frame (the counter still advances).
                    let _ = tx.try_send(CaptureEvent::Frame(raw));
                }
            })
            .map_err(|e| CameraError::Other(e.to_string()))?;
        Ok(CameraStream::new(rx, stop, thread, mode))
    }
}

struct Y4mReader {
    reader: BufReader<File>,
    first_frame: u64,
    frame_len: usize,
    mixed: bool,
    header: Vec<u8>,
}

impl Y4mReader {
    fn open(setting: &str) -> Result<(Self, OpenRequest, Duration), CameraError> {
        let (path, fps) = match setting.rsplit_once('@') {
            Some((path, fps)) if !fps.is_empty() && fps.bytes().all(|b| b.is_ascii_digit()) => {
                (path, Some(fps))
            }
            _ => (setting, None),
        };
        Self::read_file(path, fps)
            .map_err(|e| CameraError::Other(format!("Y4M file {path:?}: {e}")))
    }

    fn read_file(path: &str, fps: Option<&str>) -> io::Result<(Self, OpenRequest, Duration)> {
        if path.is_empty() {
            return Err(invalid_y4m("missing file path"));
        }
        let file = File::open(path)?;
        let metadata = file.metadata()?;
        if !metadata.is_file() {
            return Err(invalid_y4m("expected a regular file"));
        }
        let mut reader = BufReader::new(file);
        let mut header = Vec::new();
        let tags = read_y4m_header(&mut reader, &mut header, "YUV4MPEG2")?
            .ok_or_else(|| invalid_y4m("missing YUV4MPEG2 header"))?;
        let (mode, period, mixed) = y4m_mode(tags, fps)?;
        let luma = (mode.width * mode.height) as usize;
        let frame_len = luma + luma / 2;
        let first_frame = header.len() as u64;
        let mut stream = Self {
            reader,
            first_frame,
            frame_len,
            mixed,
            header,
        };

        // Check every frame boundary at open, skipping the pixel data without storing it.
        let mut remaining = metadata.len().saturating_sub(first_frame);
        if remaining == 0 {
            return Err(invalid_y4m("file contains no frames"));
        }
        while remaining > 0 {
            if !stream.read_frame_header()? {
                return Err(invalid_y4m("missing FRAME header"));
            }
            remaining = remaining
                .checked_sub((stream.header.len() + frame_len) as u64)
                .ok_or_else(|| invalid_y4m("truncated frame data"))?;
            stream.reader.seek_relative(frame_len as i64)?;
        }
        stream.reader.seek(SeekFrom::Start(first_frame))?;
        Ok((stream, mode, period))
    }

    fn read_frame_header(&mut self) -> io::Result<bool> {
        let Some(tags) = read_y4m_header(&mut self.reader, &mut self.header, "FRAME")? else {
            return Ok(false);
        };
        let mut interlace = false;
        for tag in tags {
            match tag.as_bytes() {
                [b'X', _, ..] => {}
                [
                    b'I',
                    b't' | b'T' | b'b' | b'B' | b'1' | b'2' | b'3',
                    b'p' | b'i',
                    b'p' | b'i',
                ] if self.mixed && !interlace => {
                    interlace = true;
                }
                _ => return Err(invalid_y4m("invalid FRAME header tag")),
            }
        }
        if self.mixed && !interlace {
            return Err(invalid_y4m("missing FRAME interlacing tag for mixed mode"));
        }
        Ok(true)
    }

    fn next_frame(&mut self) -> io::Result<Vec<u8>> {
        if !self.read_frame_header()? {
            self.reader.seek(SeekFrom::Start(self.first_frame))?;
            if !self.read_frame_header()? {
                return Err(invalid_y4m("missing FRAME header after rewind"));
            }
        }
        let mut data = vec![0; self.frame_len];
        self.reader.read_exact(&mut data)?;
        Ok(data)
    }
}

fn invalid_y4m(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn read_y4m_header<'a>(
    reader: &mut BufReader<File>,
    bytes: &'a mut Vec<u8>,
    magic: &str,
) -> io::Result<Option<std::str::Split<'a, char>>> {
    const HEADER_LIMIT: u64 = 4096;
    bytes.clear();
    if reader.take(HEADER_LIMIT).read_until(b'\n', bytes)? == 0 {
        return Ok(None);
    }
    let line = bytes
        .strip_suffix(b"\n")
        .ok_or_else(|| invalid_y4m(&format!("unterminated or oversized {magic} header")))?;
    let line = std::str::from_utf8(line)
        .ok()
        .filter(|line| line.bytes().all(|b| (b' '..=b'~').contains(&b)))
        .ok_or_else(|| invalid_y4m(&format!("invalid ASCII in {magic} header")))?;
    let mut tags = line.split(' ');
    if tags.next() != Some(magic) {
        return Err(invalid_y4m(&format!("expected {magic} header")));
    }
    Ok(Some(tags))
}

fn y4m_mode<'a>(
    tags: impl Iterator<Item = &'a str>,
    fps: Option<&str>,
) -> io::Result<(OpenRequest, Duration, bool)> {
    let (mut width, mut height, mut rate, mut chroma, mut interlace, mut aspect) =
        (None, None, None, None, None, None);
    for tag in tags {
        let (kind, value) = tag
            .split_at_checked(1)
            .filter(|(_, value)| !value.is_empty())
            .ok_or_else(|| invalid_y4m("empty stream header tag or value"))?;
        let slot = match kind {
            "W" => &mut width,
            "H" => &mut height,
            "F" => &mut rate,
            "C" => &mut chroma,
            "I" => &mut interlace,
            "A" => &mut aspect,
            "X" => continue,
            _ => return Err(invalid_y4m(&format!("unknown stream header tag {kind:?}"))),
        };
        if slot.replace(value).is_some() {
            return Err(invalid_y4m(&format!("duplicate stream header tag {kind}")));
        }
    }
    let width = y4m_dimension(width, "width", 1920)?;
    let height = y4m_dimension(height, "height", 1080)?;
    if !matches!(
        chroma,
        None | Some("420" | "420jpeg" | "420paldv" | "420mpeg2")
    ) {
        return Err(invalid_y4m(
            "expected 8-bit 4:2:0 chroma (C420, C420jpeg, C420paldv or C420mpeg2)",
        ));
    }
    if !matches!(interlace, None | Some("?" | "p" | "t" | "b" | "m")) {
        return Err(invalid_y4m("invalid stream interlacing tag (I)"));
    }
    if aspect.is_some_and(|value| y4m_ratio(value).is_none()) {
        return Err(invalid_y4m("invalid sample aspect ratio (A)"));
    }
    let file_rate = rate
        .map(|value| y4m_ratio(value).ok_or_else(|| invalid_y4m("invalid frame rate (F)")))
        .transpose()?;
    let (numerator, denominator) = match fps {
        Some(value) => (
            y4m_number(value)
                .filter(|&fps| fps > 0)
                .ok_or_else(|| invalid_y4m("@fps must be a positive integer"))?,
            1,
        ),
        None => file_rate.filter(|&(n, _)| n > 0).ok_or_else(|| {
            invalid_y4m("missing frame rate (F); supply @fps for an unknown rate")
        })?,
    };
    let fps = f64::from(numerator) / f64::from(denominator);
    let period = Duration::from_secs_f64(1.0 / fps).max(Duration::from_nanos(1));
    let mode = OpenRequest {
        width,
        height,
        // The stream's informational mode has an integer FPS field.
        fps: fps.round().max(1.0) as u32,
    };
    Ok((mode, period, interlace == Some("m")))
}

fn y4m_dimension(value: Option<&str>, name: &str, max: u32) -> io::Result<u32> {
    value
        .and_then(y4m_number)
        .filter(|&dim| (2..=max).contains(&dim) && dim.is_multiple_of(2))
        .ok_or_else(|| invalid_y4m(&format!("{name} must be an even integer from 2 to {max}")))
}

fn y4m_number(value: &str) -> Option<u32> {
    if value.bytes().all(|b| b.is_ascii_digit()) {
        value.parse().ok()
    } else {
        None
    }
}

fn y4m_ratio(value: &str) -> Option<(u32, u32)> {
    let (n, d) = value.split_once(':')?;
    let (n, d) = (y4m_number(n)?, y4m_number(d)?);
    ((n == 0) == (d == 0)).then_some((n, d))
}

/// Render frame `n` captured at `ms` milliseconds after start.
pub fn render(spec: &FakeSpec, n: u32, ms: u32) -> I420Frame {
    let mut f = I420Frame::black(spec.width, spec.height);
    let (w, h) = (f.width as usize, f.height as usize);
    match spec.pattern {
        FakePattern::Bars => {
            // 100% bars, limited-range BT.601.
            const BARS: [(u8, u8, u8); 8] = [
                (180, 128, 128),
                (162, 44, 142),
                (131, 156, 44),
                (112, 72, 58),
                (84, 184, 198),
                (65, 100, 212),
                (35, 212, 114),
                (16, 128, 128),
            ];
            for r in 0..h {
                for c in 0..w {
                    f.y[r * w + c] = BARS[c * 8 / w].0;
                }
            }
            for r in 0..h / 2 {
                for c in 0..w / 2 {
                    let b = BARS[c * 16 / w];
                    f.u[r * (w / 2) + c] = b.1;
                    f.v[r * (w / 2) + c] = b.2;
                }
            }
        }
        FakePattern::Pattern | FakePattern::Motion => {
            let shift = (n as usize * 2) % 256;
            for r in 0..h {
                for c in 0..w {
                    // Smooth diagonal gradient in the 40..200 luma range.
                    let t = ((r * 256 / h + c * 256 / w + shift) % 512) as i32;
                    let tri = if t < 256 { t } else { 511 - t };
                    f.y[r * w + c] = (40 + tri * 160 / 255) as u8;
                }
            }
            for r in 0..h / 2 {
                for c in 0..w / 2 {
                    f.u[r * (w / 2) + c] = (96 + (c * 64 / (w / 2))) as u8;
                    f.v[r * (w / 2) + c] = (96 + (r * 64 / (h / 2))) as u8;
                }
            }
            if spec.pattern == FakePattern::Motion {
                let side = (h / 6).max(8) & !1;
                let span_x = w - side;
                let span_y = h - side;
                let bounce = |t: usize, span: usize| {
                    let p = t % (2 * span.max(1));
                    if p < span { p } else { 2 * span - p }
                };
                let x0 = bounce(n as usize * 7, span_x) & !1;
                let y0 = bounce(n as usize * 4 + 30, span_y) & !1;
                for r in y0..y0 + side {
                    f.y[r * w + x0..r * w + x0 + side].fill(220);
                }
                for r in y0 / 2..(y0 + side) / 2 {
                    f.u[r * (w / 2) + x0 / 2..r * (w / 2) + (x0 + side) / 2].fill(90);
                    f.v[r * (w / 2) + x0 / 2..r * (w / 2) + (x0 + side) / 2].fill(200);
                }
            }
        }
    }
    draw_markers(&mut f, (n & 0xffff) as u16, (ms & 0xffff) as u16);
    f
}

/// Geometry of the marker blocks: (block width, block height, x of first block).
fn marker_geometry(w: usize, h: usize) -> (usize, usize) {
    ((w / MARKER_BLOCKS).max(2) & !1, (h / 12).max(4) & !1)
}

fn draw_markers(f: &mut I420Frame, counter: u16, ms: u16) {
    let (w, h) = (f.width as usize, f.height as usize);
    let (bw, bh) = marker_geometry(w, h);
    for (row, value) in [counter, ms].into_iter().enumerate() {
        for bit in 0..MARKER_BLOCKS {
            let on = value >> (MARKER_BLOCKS - 1 - bit) & 1 == 1;
            let luma = if on { 235 } else { 16 };
            for r in row * bh..(row + 1) * bh {
                f.y[r * w + bit * bw..r * w + (bit + 1) * bw].fill(luma);
            }
            // Neutral chroma under the blocks keeps them crisp.
            for r in row * bh / 2..(row + 1) * bh / 2 {
                let cw = w / 2;
                f.u[r * cw + bit * bw / 2..r * cw + (bit + 1) * bw / 2].fill(128);
                f.v[r * cw + bit * bw / 2..r * cw + (bit + 1) * bw / 2].fill(128);
            }
        }
    }
    let _ = MARKER_ROWS;
}

/// Read the `(frame counter, millisecond timestamp mod 65536)` markers back from a frame of any
/// size (after scaling or lossy coding). `None` if a block is too ambiguous to call.
pub fn decode_markers(f: &I420Frame) -> Option<(u16, u16)> {
    let (w, h) = (f.width as usize, f.height as usize);
    let (bw, bh) = marker_geometry(w, h);
    let mut out = [0u16; 2];
    for (row, slot) in out.iter_mut().enumerate() {
        for bit in 0..MARKER_BLOCKS {
            // Sample the inner half of the block to stay clear of edges blurred by scaling/coding.
            let (x0, x1) = (bit * bw + bw / 4, bit * bw + bw - bw / 4);
            let (y0, y1) = (row * bh + bh / 4, row * bh + bh - bh / 4);
            let (mut sum, mut n) = (0u32, 0u32);
            for r in y0..y1.max(y0 + 1) {
                for c in x0..x1.max(x0 + 1) {
                    sum += u32::from(*f.y.get(r * w + c)?);
                    n += 1;
                }
            }
            let mean = sum / n.max(1);
            if (90..=160).contains(&mean) {
                return None;
            }
            *slot = *slot << 1 | u16::from(mean > 125);
        }
    }
    Some((out[0], out[1]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::AtomicUsize;

    struct Y4mFixture(PathBuf);

    impl Y4mFixture {
        fn new(bytes: &[u8]) -> Self {
            static NEXT_ID: AtomicUsize = AtomicUsize::new(0);
            let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/tmp");
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join(format!(
                "fake-camera-{}-{}.y4m",
                std::process::id(),
                NEXT_ID.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::write(&path, bytes).unwrap();
            Self(path)
        }

        fn setting(&self) -> String {
            format!("y4m:{}", self.0.display())
        }
    }

    impl Drop for Y4mFixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    fn spec(p: FakePattern) -> FakeSpec {
        FakeSpec {
            pattern: p,
            width: 640,
            height: 360,
            fps: 60,
        }
    }

    #[test]
    fn parse_specs() {
        let c = FakeCamera::parse("motion:640x360@15").unwrap();
        assert_eq!(
            (c.spec.width, c.spec.height, c.spec.fps, c.spec.pattern),
            (640, 360, 15, FakePattern::Motion)
        );
        assert_eq!(
            FakeCamera::parse("bars").unwrap().spec.pattern,
            FakePattern::Bars
        );
        assert_eq!(
            FakeCamera::parse("denied").unwrap().behavior,
            FakeBehavior::PermissionDenied
        );
        assert_eq!(
            FakeCamera::parse("lost:5").unwrap().behavior,
            FakeBehavior::LostAfter(5)
        );
        assert!(FakeCamera::parse("nonsense").is_none());
        assert!(FakeCamera::parse("").is_none());
    }

    #[test]
    fn y4m_streams_i420_planes_and_loops() {
        let first = [0, 10, 20, 30, 40, 50, 60, 70, 80, 90, 100, 110];
        let second = [255, 240, 230, 220, 210, 200, 190, 180, 170, 160, 150, 140];
        let mut bytes = b"YUV4MPEG2 W4 H2 F24000:1001 Ip A1:1 C420jpeg\nFRAME\n".to_vec();
        bytes.extend(first);
        bytes.extend(b"FRAME Xsample=second\n");
        bytes.extend(second);
        let file = Y4mFixture::new(&bytes);
        let (_, _, period) = Y4mReader::open(file.0.to_str().unwrap()).unwrap();
        assert_eq!(period, Duration::from_secs_f64(1001.0 / 24000.0));

        let camera = FakeCamera::parse(&file.setting()).unwrap();
        let stream = camera.open(None, OpenRequest::default()).unwrap();
        assert_eq!((stream.width, stream.height, stream.fps), (4, 2, 24));
        // A slow consumer may miss frames (the camera drops them), so look for the clip's two
        // frames in order and then the first again, which only a rewind can produce.
        let mut want = [first, second, first].into_iter().peekable();
        for _ in 0..24 {
            let Some(&expected) = want.peek() else { break };
            let event = stream
                .events()
                .recv_timeout(Duration::from_secs(2))
                .unwrap();
            let CaptureEvent::Frame(raw) = event else {
                panic!("expected a Y4M frame, got {event:?}");
            };
            assert_eq!((raw.width, raw.height, raw.format), (4, 2, RawFormat::I420));
            assert_eq!(raw.data.len(), expected.len());
            let frame = crate::to_i420(&raw).unwrap();
            let got = [frame.y, frame.u, frame.v].concat();
            assert!(got == first || got == second, "unexpected frame {got:?}");
            if got == expected {
                want.next();
            }
        }
        assert!(want.peek().is_none(), "the clip did not loop");
    }

    #[test]
    fn y4m_accepts_supported_chroma_and_fps_override() {
        for chroma in ["", " C420", " C420jpeg", " C420paldv", " C420mpeg2"] {
            let mut bytes = format!("YUV4MPEG2 W2 H2 F2:1{chroma}\nFRAME\n").into_bytes();
            bytes.extend([16; 6]);
            let file = Y4mFixture::new(&bytes);
            let camera = FakeCamera::parse(&format!("{}@25", file.setting())).unwrap();
            let stream = camera.open(None, OpenRequest::default()).unwrap();
            assert_eq!((stream.width, stream.height, stream.fps), (2, 2, 25));
            let override_setting = format!("{}@25", file.0.display());
            let (_, _, period) = Y4mReader::open(&override_setting).unwrap();
            assert_eq!(period, Duration::from_millis(40));
        }

        let file = Y4mFixture::new(b"YUV4MPEG2 W2 H2 F0:0\nFRAME\n123456");
        let camera = FakeCamera::parse(&format!("{}@25", file.setting())).unwrap();
        assert_eq!(camera.open(None, OpenRequest::default()).unwrap().fps, 25);
    }

    #[test]
    fn y4m_rejects_malformed_files_at_open() {
        let cases: &[(&[u8], &str)] = &[
            (b"YUV4MPEG2BAD W2 H2 F25:1\n", "expected YUV4MPEG2"),
            (b"YUV4MPEG2 W2 H2 F25:1", "unterminated"),
            (b"YUV4MPEG2 H2 F25:1\n", "width"),
            (b"YUV4MPEG2 W3 H2 F25:1\n", "width"),
            (b"YUV4MPEG2 W1922 H2 F25:1\n", "width"),
            (b"YUV4MPEG2 W2 H1082 F25:1\n", "height"),
            (b"YUV4MPEG2 W2 H2 F25:0\n", "invalid frame rate"),
            (b"YUV4MPEG2 W2 H2\n", "missing frame rate"),
            (b"YUV4MPEG2 W2 H2 F25:1 C420p10\n", "8-bit 4:2:0"),
            (b"YUV4MPEG2 W2 H2 F25:1 W2\n", "duplicate"),
            (b"YUV4MPEG2 W2 H2 F25:1 X\xff\n", "invalid ASCII"),
            (b"YUV4MPEG2 W2 H2 F25:1\n", "no frames"),
            (b"YUV4MPEG2 W2 H2 F25:1\nFRAMEX\n123456", "expected FRAME"),
            (
                b"YUV4MPEG2 W2 H2 F25:1\nFRAME\n123456FRAME\n12345",
                "truncated frame",
            ),
        ];
        for (bytes, expected) in cases {
            let file = Y4mFixture::new(bytes);
            let camera = FakeCamera::parse(&file.setting()).unwrap();
            let err = camera.open(None, OpenRequest::default()).unwrap_err();
            assert!(
                matches!(err, CameraError::Other(ref message) if message.contains(expected)),
                "{err}"
            );
        }
    }

    #[test]
    fn markers_round_trip_and_survive_scaling() {
        for p in [FakePattern::Pattern, FakePattern::Bars, FakePattern::Motion] {
            let f = render(&spec(p), 12345, 0xBEEF);
            assert_eq!(decode_markers(&f), Some((12345, 0xBEEF)), "{p:?}");
            let small = crate::scale_cover(&f, 320, 180);
            assert_eq!(
                decode_markers(&small),
                Some((12345, 0xBEEF)),
                "{p:?} scaled"
            );
        }
    }

    #[test]
    fn motion_changes_between_frames() {
        let s = spec(FakePattern::Motion);
        assert_ne!(render(&s, 1, 0).y, render(&s, 2, 0).y);
        // Static bars are identical apart from the markers.
        let b = spec(FakePattern::Bars);
        let (a, c) = (render(&b, 1, 0), render(&b, 1, 0));
        assert_eq!(a, c);
    }

    #[test]
    fn streams_frames_at_rate_and_stops() {
        let cam = FakeCamera::new(spec(FakePattern::Motion));
        let mut stream = cam.open(None, OpenRequest::default()).unwrap();
        let t0 = Instant::now();
        let mut frames = Vec::new();
        while frames.len() < 12 {
            match stream
                .events()
                .recv_timeout(Duration::from_secs(2))
                .unwrap()
            {
                CaptureEvent::Frame(f) => frames.push(f),
                CaptureEvent::Lost(_) => panic!("lost"),
            }
        }
        // 60 fps: 12 frames take roughly 180 ms; allow generous scheduling slack.
        assert!(t0.elapsed() < Duration::from_secs(1));
        assert_eq!(frames[0].format, RawFormat::I420);
        stream.stop();
        stream.stop();
    }

    #[test]
    fn failure_modes() {
        let denied = FakeCamera::with_behavior(FakeBehavior::PermissionDenied);
        assert_eq!(
            denied.open(None, OpenRequest::default()).unwrap_err(),
            CameraError::PermissionDenied
        );
        let none = FakeCamera::with_behavior(FakeBehavior::NoDevices);
        assert!(none.devices().unwrap().is_empty());
        assert!(matches!(
            none.open(None, OpenRequest::default()),
            Err(CameraError::NoDevice(_))
        ));
        let cam = FakeCamera::new(spec(FakePattern::Pattern));
        assert!(matches!(
            cam.open(Some("/dev/video9"), OpenRequest::default()),
            Err(CameraError::NoDevice(_))
        ));
        let lost = FakeCamera::with_spec_and_behavior(
            spec(FakePattern::Pattern),
            FakeBehavior::LostAfter(3),
        );
        let s = lost.open(None, OpenRequest::default()).unwrap();
        let mut frames = 0;
        while let CaptureEvent::Frame(_) = s.events().recv_timeout(Duration::from_secs(2)).unwrap()
        {
            frames += 1;
        }
        assert_eq!(frames, 3);
    }
}
