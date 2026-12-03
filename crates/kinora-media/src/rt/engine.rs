//! [`CameraEngineImpl`]: capture -> I420 -> tier scaling -> VP8 -> `frames()`.

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use bytes::Bytes;
use crossbeam_channel::{Receiver, Sender, TrySendError, bounded};
use kinora_capture::{
    CameraError, CameraSource, CaptureEvent, I420Frame, OpenRequest, scale_cover, to_i420,
};
use kinora_core::Micros;
use kinora_core::rt::{
    CamBudget, CamState, CamTier, CameraEngine, CameraEvent, DeviceInfo, DeviceKind,
    EncodedVideoFrame, ParticipantId, RtError, RtResult, VideoFrameHeader, consts,
};

use super::encoder::{CamEncoder, select_encoder};
use super::keyframe::KeyframeGate;
use crate::error::MediaError;

/// Host-clock time source for frame headers (`VideoFrameHeader::timestamp_us`).
pub type ClockFn = Arc<dyn Fn() -> Micros + Send + Sync>;

/// Counters for CPU/throughput measurements and the debug overlay.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct EngineStats {
    /// Frames received from the camera.
    pub captured: u64,
    /// Frames dropped because the camera is faster than the tier fps.
    pub skipped_fps: u64,
    /// Frames the camera thread dropped because we were too slow.
    pub frames_encoded: u64,
    pub keyframes: u64,
    pub bytes: u64,
    /// Encoded frames dropped because nobody drained `frames()`.
    pub dropped_output: u64,
    /// Wall time spent converting, scaling and encoding.
    pub busy: Duration,
}

#[derive(Debug, Default)]
struct StatsCell {
    captured: AtomicU64,
    skipped_fps: AtomicU64,
    frames_encoded: AtomicU64,
    keyframes: AtomicU64,
    bytes: AtomicU64,
    dropped_output: AtomicU64,
    busy_ns: AtomicU64,
}

struct Shared {
    tier: AtomicU8,
    /// 0 = no extra cap.
    max_kbps: AtomicU32,
    sender: AtomicU8,
    gate: Mutex<KeyframeGate>,
    stats: StatsCell,
    clock: Mutex<ClockFn>,
    frames_tx: Sender<EncodedVideoFrame>,
    events_tx: Sender<CameraEvent>,
    preview_tx: Sender<Arc<I420Frame>>,
    seq: AtomicU32,
}

struct Running {
    stop: Arc<AtomicBool>,
    thread: JoinHandle<()>,
}

/// The webcam engine. One instance per app; `start`/`stop` may be called repeatedly.
pub struct CameraEngineImpl {
    source: Arc<dyn CameraSource>,
    shared: Arc<Shared>,
    frames_rx: Receiver<EncodedVideoFrame>,
    events_rx: Receiver<CameraEvent>,
    preview_rx: Receiver<Arc<I420Frame>>,
    running: Mutex<Option<Running>>,
}

impl std::fmt::Debug for CameraEngineImpl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CameraEngineImpl")
            .field("source", &self.source)
            .field("tier", &self.tier())
            .finish_non_exhaustive()
    }
}

fn tier_to_u8(t: CamTier) -> u8 {
    match t {
        CamTier::Low => 0,
        CamTier::Standard => 1,
        CamTier::High => 2,
    }
}

fn tier_from_u8(v: u8) -> CamTier {
    match v {
        0 => CamTier::Low,
        2 => CamTier::High,
        _ => CamTier::Standard,
    }
}

fn rt_err(e: CameraError) -> RtError {
    match e {
        CameraError::PermissionDenied => RtError::PermissionDenied,
        CameraError::NoDevice(s) => RtError::NoDevice(s),
        CameraError::Busy(s) => RtError::Other(format!("camera is busy: {s}")),
        CameraError::Unavailable(s) => RtError::Unsupported(s),
        CameraError::Other(s) => RtError::Other(s),
    }
}

fn media_err(e: MediaError) -> RtError {
    match e {
        MediaError::Unsupported(s) => RtError::Unsupported(s),
        e => RtError::Other(e.to_string()),
    }
}

impl CameraEngineImpl {
    /// Engine over `source` (use [`kinora_capture::default_source`] in the app, a
    /// `FakeCamera` in tests). Starts at the Standard tier, sender id = host.
    pub fn new(source: Arc<dyn CameraSource>) -> Self {
        let (frames_tx, frames_rx) = bounded(8);
        let (events_tx, events_rx) = bounded(32);
        let (preview_tx, preview_rx) = bounded(2);
        let t0 = Instant::now();
        let shared = Arc::new(Shared {
            tier: AtomicU8::new(tier_to_u8(CamTier::Standard)),
            max_kbps: AtomicU32::new(0),
            sender: AtomicU8::new(ParticipantId::HOST.0),
            gate: Mutex::new(KeyframeGate::default()),
            stats: StatsCell::default(),
            clock: Mutex::new(Arc::new(move || t0.elapsed().as_micros() as Micros)),
            frames_tx,
            events_tx,
            preview_tx,
            seq: AtomicU32::new(0),
        });
        Self {
            source,
            shared,
            frames_rx,
            events_rx,
            preview_rx,
            running: Mutex::new(None),
        }
    }

    /// Use the room's host clock for frame timestamps (default: time since engine creation).
    pub fn set_clock(&self, clock: ClockFn) {
        *self.shared.clock.lock().unwrap() = clock;
    }

    /// Stamp for `VideoFrameHeader::sender`. The host overwrites it on relay anyway.
    pub fn set_participant(&self, id: ParticipantId) {
        self.shared.sender.store(id.0, Ordering::Relaxed);
    }

    /// Room budget (`CamTier::auto_for_room_size`, host cap): picks the tier and the bitrate
    /// ceiling. Restarts the encoder at the next frame.
    pub fn set_budget(&self, budget: CamBudget) {
        self.shared
            .max_kbps
            .store(budget.max_kbps.unwrap_or(0), Ordering::Relaxed);
        self.shared
            .tier
            .store(tier_to_u8(budget.tier), Ordering::Relaxed);
    }

    pub fn tier(&self) -> CamTier {
        tier_from_u8(self.shared.tier.load(Ordering::Relaxed))
    }

    /// Self-view tap: the scaled I420 frame that was fed to the encoder (what others see, before
    /// mirroring). Bounded and lossy; never blocks the encoder.
    pub fn preview(&self) -> Receiver<Arc<I420Frame>> {
        self.preview_rx.clone()
    }

    pub fn is_running(&self) -> bool {
        self.running
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|r| !r.thread.is_finished())
    }

    pub fn camera_state(&self) -> CamState {
        if self.is_running() {
            CamState::On
        } else {
            CamState::Off
        }
    }

    pub fn stats(&self) -> EngineStats {
        let s = &self.shared.stats;
        EngineStats {
            captured: s.captured.load(Ordering::Relaxed),
            skipped_fps: s.skipped_fps.load(Ordering::Relaxed),
            frames_encoded: s.frames_encoded.load(Ordering::Relaxed),
            keyframes: s.keyframes.load(Ordering::Relaxed),
            bytes: s.bytes.load(Ordering::Relaxed),
            dropped_output: s.dropped_output.load(Ordering::Relaxed),
            busy: Duration::from_nanos(s.busy_ns.load(Ordering::Relaxed)),
        }
    }

    fn emit(&self, e: CameraEvent) {
        let _ = self.shared.events_tx.try_send(e);
    }

    fn stop_inner(&self) -> bool {
        let r = self.running.lock().unwrap().take();
        match r {
            Some(r) => {
                r.stop.store(true, Ordering::Release);
                let _ = r.thread.join();
                true
            }
            None => false,
        }
    }
}

impl CameraEngine for CameraEngineImpl {
    fn enumerate(&self) -> RtResult<Vec<DeviceInfo>> {
        let devices = self.source.devices().map_err(rt_err)?;
        Ok(devices
            .into_iter()
            .map(|d| DeviceInfo {
                id: d.id,
                name: d.name,
                kind: DeviceKind::Camera,
                is_default: d.is_default,
            })
            .collect())
    }

    /// Opens the camera on the calling thread (so permission and device errors are returned
    /// here and also reported as events), then runs capture/encode on a worker thread. On macOS
    /// the first call can block while the system permission prompt is open: call it off the UI
    /// thread.
    fn start(&self, device_id: Option<String>) -> RtResult<()> {
        self.stop_inner();
        // Fail early and clearly if this FFmpeg cannot encode webcam video at all.
        select_encoder().map_err(|e| {
            let e = media_err(e);
            self.emit(CameraEvent::Error(e.to_string()));
            e
        })?;
        let tier = self.tier();
        let request = match tier {
            CamTier::High => OpenRequest {
                width: 1280,
                height: 720,
                fps: 30,
            },
            _ => OpenRequest {
                width: 640,
                height: 360,
                fps: 30,
            },
        };
        let mut stream = match self.source.open(device_id.as_deref(), request) {
            Ok(s) => s,
            Err(e) => {
                let e = rt_err(e);
                match &e {
                    RtError::PermissionDenied => self.emit(CameraEvent::PermissionDenied),
                    other => self.emit(CameraEvent::Error(other.to_string())),
                }
                return Err(e);
            }
        };
        let stop = Arc::new(AtomicBool::new(false));
        let shared = self.shared.clone();
        let stop2 = stop.clone();
        let thread = std::thread::Builder::new()
            .name("camera-encode".into())
            .spawn(move || {
                run(&shared, &mut stream, &stop2);
                drop(stream);
            })
            .map_err(|e| RtError::Other(e.to_string()))?;
        *self.running.lock().unwrap() = Some(Running { stop, thread });
        self.emit(CameraEvent::Started);
        Ok(())
    }

    fn stop(&self) {
        if self.stop_inner() {
            self.emit(CameraEvent::Stopped);
        }
    }

    fn set_tier(&self, tier: CamTier) -> RtResult<()> {
        self.shared.tier.store(tier_to_u8(tier), Ordering::Relaxed);
        Ok(())
    }

    fn request_keyframe(&self) {
        self.shared.gate.lock().unwrap().request();
    }

    fn frames(&self) -> Receiver<EncodedVideoFrame> {
        self.frames_rx.clone()
    }

    fn events(&self) -> Receiver<CameraEvent> {
        self.events_rx.clone()
    }
}

impl Drop for CameraEngineImpl {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

/// The capture/encode loop (runs on the `camera-encode` thread).
fn run(sh: &Shared, stream: &mut kinora_capture::CameraStream, stop: &AtomicBool) {
    let mut enc: Option<CamEncoder> = None;
    let mut enc_key: Option<(CamTier, u32)> = None;
    let mut force_key = true;
    let mut next_due: Option<Instant> = None;

    while !stop.load(Ordering::Acquire) {
        let ev = match stream.events().recv_timeout(Duration::from_millis(100)) {
            Ok(ev) => ev,
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => continue,
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                let _ = sh.events_tx.try_send(CameraEvent::DeviceLost);
                return;
            }
        };
        let raw = match ev {
            CaptureEvent::Frame(f) => f,
            CaptureEvent::Lost(why) => {
                tracing::info!("camera lost: {why}");
                let _ = sh.events_tx.try_send(CameraEvent::DeviceLost);
                return;
            }
        };
        sh.stats.captured.fetch_add(1, Ordering::Relaxed);
        let tier = tier_from_u8(sh.tier.load(Ordering::Relaxed));

        // Frame-rate pacing against the capture timestamps.
        let period = Duration::from_secs_f64(1.0 / f64::from(tier.fps()));
        if let Some(due) = next_due {
            // Half a camera period of slack so 30 fps -> 15 fps keeps every other frame.
            if raw.captured + period / 4 < due {
                sh.stats.skipped_fps.fetch_add(1, Ordering::Relaxed);
                continue;
            }
        }
        next_due = Some(match next_due {
            Some(d) if raw.captured < d + period * 4 => d + period,
            _ => raw.captured + period,
        });

        let t_start = Instant::now();
        let src = match to_i420(&raw) {
            Ok(f) => f,
            Err(e) => {
                tracing::debug!("bad camera frame: {e}");
                continue;
            }
        };
        let scaled = scale_cover(&src, u32::from(tier.width()), u32::from(tier.height()));

        let max_kbps = sh.max_kbps.load(Ordering::Relaxed);
        let key = (tier, max_kbps);
        if enc_key != Some(key) {
            let budget = (max_kbps != 0).then_some(max_kbps);
            match CamEncoder::new(tier, budget) {
                Ok(e) => {
                    enc = Some(e);
                    enc_key = Some(key);
                    force_key = true;
                }
                Err(e) => {
                    let _ = sh.events_tx.try_send(CameraEvent::Error(e.to_string()));
                    return;
                }
            }
        }
        let encoder = enc.as_mut().expect("encoder opened above");
        let now = Instant::now();
        let want_key = {
            let mut gate = sh.gate.lock().unwrap();
            if force_key {
                gate.note_keyframe(now);
                true
            } else {
                gate.take(now)
            }
        };

        let capture_us = {
            let clock = sh.clock.lock().unwrap().clone();
            clock() - raw.captured.elapsed().as_micros() as Micros
        };
        let chunks = match encoder.encode(&scaled, capture_us, want_key) {
            Ok(c) => c,
            Err(e) => {
                let _ = sh.events_tx.try_send(CameraEvent::Error(e.to_string()));
                // Recover with a fresh encoder and a keyframe.
                enc_key = None;
                continue;
            }
        };
        let _ = sh.preview_tx.try_send(Arc::new(scaled));
        let (width, height) = encoder.size();
        let codec = encoder.codec();
        let mut dropped = false;
        for c in chunks {
            if c.keyframe {
                force_key = false;
                sh.gate.lock().unwrap().note_keyframe(Instant::now());
                sh.stats.keyframes.fetch_add(1, Ordering::Relaxed);
            }
            let seq = sh.seq.fetch_add(1, Ordering::Relaxed);
            let frame = EncodedVideoFrame {
                header: VideoFrameHeader {
                    sender: ParticipantId(sh.sender.load(Ordering::Relaxed)),
                    seq,
                    timestamp_us: c.tag,
                    keyframe: c.keyframe,
                    codec,
                    width: width as u16,
                    height: height as u16,
                    tier,
                },
                payload: Bytes::from(c.data),
            };
            if frame.payload.len() > consts::MAX_VIDEO_PAYLOAD {
                // Cannot be sent; make the next frame a keyframe at a sane size.
                dropped = true;
                continue;
            }
            sh.stats
                .bytes
                .fetch_add(frame.payload.len() as u64, Ordering::Relaxed);
            sh.stats.frames_encoded.fetch_add(1, Ordering::Relaxed);
            match sh.frames_tx.try_send(frame) {
                Ok(()) => {}
                Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {
                    sh.stats.dropped_output.fetch_add(1, Ordering::Relaxed);
                    dropped = true;
                }
            }
        }
        if dropped {
            // A lost delta frame breaks the receiver's reference chain: resync with a keyframe.
            force_key = true;
        }
        sh.stats
            .busy_ns
            .fetch_add(t_start.elapsed().as_nanos() as u64, Ordering::Relaxed);
    }
}
