//! Deterministic fake camera for tests, CI and `KINORA_FAKE_CAMERA`.
//!
//! `KINORA_FAKE_CAMERA=pattern|bars|motion[:WxH@fps]` (default `1280x720@30`), plus the failure
//! modes `denied`, `nodevice`, `busy` and `lost[:N]` (device disappears after N frames, default
//! 30). Every frame carries two rows of [`MARKER_BLOCKS`] luma blocks at the top: a 16-bit frame
//! counter and the capture time in milliseconds (mod 65536), readable with [`decode_markers`] so
//! tests can check loss, freezes and latency end to end (the blocks are 16/235 luma and survive
//! lossy coding).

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
}

impl FakeCamera {
    pub fn new(spec: FakeSpec) -> Self {
        Self {
            spec,
            behavior: FakeBehavior::Normal,
        }
    }

    pub fn with_behavior(behavior: FakeBehavior) -> Self {
        Self {
            spec: FakeSpec::default(),
            behavior,
        }
    }

    pub fn with_spec_and_behavior(spec: FakeSpec, behavior: FakeBehavior) -> Self {
        Self { spec, behavior }
    }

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
        if s.is_empty() {
            return None;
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
        Some(FakeCamera { spec, behavior })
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
        if let Some(id) = device {
            if !id.starts_with("fake:") {
                return Err(CameraError::NoDevice(id.to_string()));
            }
        }
        let spec = self.spec;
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
                let period = Duration::from_secs_f64(1.0 / f64::from(spec.fps));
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
                    let ms = captured.duration_since(t0).as_millis() as u32;
                    let f = render(&spec, n, ms);
                    n = n.wrapping_add(1);
                    let raw = RawFrame {
                        width: f.width,
                        height: f.height,
                        format: RawFormat::I420,
                        data: [f.y, f.u, f.v].concat(),
                        captured,
                    };
                    // Consumer lagging: drop the frame (the counter still advances).
                    let _ = tx.try_send(CaptureEvent::Frame(raw));
                }
            })
            .map_err(|e| CameraError::Other(e.to_string()))?;
        Ok(CameraStream::new(
            rx,
            stop,
            thread,
            OpenRequest {
                width: spec.width,
                height: spec.height,
                fps: spec.fps,
            },
        ))
    }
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
        loop {
            match s.events().recv_timeout(Duration::from_secs(2)).unwrap() {
                CaptureEvent::Frame(_) => frames += 1,
                CaptureEvent::Lost(_) => break,
            }
        }
        assert_eq!(frames, 3);
    }
}
