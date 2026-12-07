//! Webcams for Watch Together on Android.
//!
//! Capture is Kotlin's (Camera2 + `ImageReader`); everything after the pixels is the same Rust code the desktop
//! app runs (`kinora_media::rt`):
//!
//! ```text
//! Camera2 YUV_420_888 -> JNI push (rotate + pack, one pass) -> AndroidCamera (a `CameraSource`)
//!   -> CameraEngineImpl (I420, cover-crop to the tier, VP8 via libvpx) -> Room::send_video      (send)
//! Room::video_rx -> CamDecoderClient (FFmpeg VP8, in process) -> latest picture per sender
//!   -> JNI `frame` (nearest scale to the tile size, ARGB ints) -> Bitmap in a Compose tile       (receive)
//! ```
//!
//! The room's camera budget and pause flag (`CamGovernor` on the host, room policy) are applied exactly like on the
//! desktop by the same pipe loop. Nothing here opens a camera by itself: Kotlin only captures while Rust says the
//! camera is on, and Rust only turns it on when the user asked for it.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, bounded, select, unbounded};
use kinora_capture::{
    CameraDevice, CameraError, CameraSource, CameraStream, CaptureEvent, I420Frame, OpenRequest,
    RawFormat, RawFrame,
};
use kinora_core::rt::{
    CameraEngine, MediaKind, MediaTransport, ParticipantId, Subscription,
};
use kinora_core::{PixelFormat, VideoFrame};
use kinora_media::rt::{CamDecoderClient, CameraEngineImpl, ClientOutput};
use kinora_together::rt::Room;

use crate::camyuv::{I420View, SrcPlane, i420_to_argb, rotate_to_i420};

/// How often the pipe loop looks at the room's camera budget (same as the desktop app).
const BUDGET_EVERY: Duration = Duration::from_millis(500);
/// Statistics line in the log.
const LOG_EVERY: Duration = Duration::from_secs(5);

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

// ---- the camera source: frames pushed from Kotlin ---------------------------------------------------------

struct Sink {
    tx: Sender<CaptureEvent>,
    generation: u64,
    last: Option<Instant>,
}

static SINK: Mutex<Option<Sink>> = Mutex::new(None);
static GENERATION: AtomicU64 = AtomicU64::new(0);
/// Minimum spacing between accepted frames, microseconds (tracks the encoder tier's frame rate).
static MIN_INTERVAL_US: AtomicU64 = AtomicU64::new(66_000);

/// What `push` did with a frame, returned to Kotlin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pushed {
    /// No camera is wanted right now: Kotlin should stop capturing.
    NotWanted,
    /// Converted and handed to the encoder.
    Accepted,
    /// Dropped (frame rate pacing, bad geometry, encoder busy).
    Skipped,
}

/// Whether the next frame is due, without touching its pixels. Called before any copy so a 30 fps sensor feeding a
/// 15 fps tier costs almost nothing for the frames that are dropped.
pub fn frame_due() -> Pushed {
    let mut sink = lock(&SINK);
    let Some(sink) = sink.as_mut() else {
        return Pushed::NotWanted;
    };
    let min = Duration::from_micros(MIN_INTERVAL_US.load(Ordering::Relaxed) * 3 / 4);
    if sink.last.is_some_and(|at| at.elapsed() < min) {
        Pushed::Skipped
    } else {
        Pushed::Accepted
    }
}

/// Hand an upright I420 frame to the encoder. Never blocks.
pub fn push_frame(width: u32, height: u32, data: Vec<u8>) -> Pushed {
    let mut guard = lock(&SINK);
    let Some(sink) = guard.as_mut() else {
        return Pushed::NotWanted;
    };
    let now = Instant::now();
    let frame = RawFrame {
        width,
        height,
        format: RawFormat::I420,
        data,
        captured: now,
    };
    match sink.tx.try_send(CaptureEvent::Frame(frame)) {
        Ok(()) => {
            sink.last = Some(now);
            Pushed::Accepted
        }
        Err(_) => Pushed::Skipped,
    }
}

/// Convert one `YUV_420_888` frame (rotated upright) and push it.
pub fn push_planes(
    width: usize,
    height: usize,
    y: SrcPlane<'_>,
    u: SrcPlane<'_>,
    v: SrcPlane<'_>,
    rotation: u32,
) -> Pushed {
    match frame_due() {
        Pushed::Accepted => {}
        other => return other,
    }
    match rotate_to_i420(width, height, y, u, v, rotation) {
        Some((w, h, data)) => push_frame(w, h, data),
        None => Pushed::Skipped,
    }
}

/// The phone's cameras as a `CameraSource`. `open` does not touch hardware: it installs the sink Kotlin pushes into.
#[derive(Debug, Default)]
pub struct AndroidCamera;

impl CameraSource for AndroidCamera {
    fn devices(&self) -> Result<Vec<CameraDevice>, CameraError> {
        Ok(vec![CameraDevice {
            id: "default".into(),
            name: "Camera".into(),
            is_default: true,
        }])
    }

    fn open(
        &self,
        _device: Option<&str>,
        request: OpenRequest,
    ) -> Result<CameraStream, CameraError> {
        let (tx, rx) = bounded(2);
        let generation = GENERATION.fetch_add(1, Ordering::Relaxed) + 1;
        *lock(&SINK) = Some(Sink {
            tx,
            generation,
            last: None,
        });
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = Arc::clone(&stop);
        let thread = thread::Builder::new()
            .name("kinora-cam-sink".into())
            .spawn(move || {
                // `CameraStream` wants a thread that owns the device; here it only removes the sink again.
                while !stop2.load(Ordering::Acquire) {
                    thread::park_timeout(Duration::from_millis(50));
                }
                let mut sink = lock(&SINK);
                if sink.as_ref().is_some_and(|s| s.generation == generation) {
                    *sink = None;
                }
            })
            .map_err(|e| CameraError::Other(e.to_string()))?;
        Ok(CameraStream::new(rx, stop, thread, request))
    }
}

// ---- pictures for the tiles --------------------------------------------------------------------------------

enum Picture {
    Remote(VideoFrame),
    Local(Arc<I420Frame>),
}

struct Slot {
    serial: u64,
    picture: Picture,
}

static FRAMES: Mutex<Option<HashMap<u8, Slot>>> = Mutex::new(None);
static SERIAL: AtomicU64 = AtomicU64::new(0);

fn store(id: ParticipantId, picture: Picture) {
    let serial = SERIAL.fetch_add(1, Ordering::Relaxed) + 1;
    lock(&FRAMES)
        .get_or_insert_default()
        .insert(id.0, Slot { serial, picture });
}

fn forget(id: ParticipantId) {
    if let Some(map) = lock(&FRAMES).as_mut() {
        map.remove(&id.0);
    }
}

fn forget_all() {
    *lock(&FRAMES) = None;
}

/// Draw participant `id`'s newest picture into `out` (`width` x `height` ARGB ints). Returns the serial of what is in
/// `out`: `last` again when nothing newer exists (and `out` is untouched), 0 when there is no picture at all.
pub fn frame_into(id: u8, last: u64, width: usize, height: usize, out: &mut [i32]) -> u64 {
    let guard = lock(&FRAMES);
    let Some(slot) = guard.as_ref().and_then(|m| m.get(&id)) else {
        return 0;
    };
    if slot.serial == last {
        return last;
    }
    let done = match &slot.picture {
        Picture::Local(f) => i420_to_argb(
            &I420View {
                width: f.width as usize,
                height: f.height as usize,
                y: &f.y,
                y_stride: f.width as usize,
                u: &f.u,
                u_stride: f.width as usize / 2,
                v: &f.v,
                v_stride: f.width as usize / 2,
            },
            width,
            height,
            out,
        ),
        Picture::Remote(f) => {
            let planes = f.cpu_planes();
            f.format == PixelFormat::I420
                && planes.len() >= 3
                && i420_to_argb(
                    &I420View {
                        width: f.width as usize,
                        height: f.height as usize,
                        y: &planes[0].data,
                        y_stride: planes[0].stride as usize,
                        u: &planes[1].data,
                        u_stride: planes[1].stride as usize,
                        v: &planes[2].data,
                        v_stride: planes[2].stride as usize,
                    },
                    width,
                    height,
                    out,
                )
        }
    };
    if done { slot.serial } else { 0 }
}

// ---- the room's camera pipes -------------------------------------------------------------------------------

enum Cmd {
    Forget(ParticipantId),
}

/// The camera engine plus the two threads that connect it to a room. Dropping it stops the camera and the threads.
/// The threads never touch the Together lock (they only hold the room), so dropping while holding it is fine.
pub struct CamRoom {
    pub me: ParticipantId,
    pub engine: Arc<CameraEngineImpl>,
    room: Room,
    stop: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
    cmd: Sender<Cmd>,
    hidden: Vec<ParticipantId>,
}

impl std::fmt::Debug for CamRoom {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CamRoom")
            .field("me", &self.me)
            .finish_non_exhaustive()
    }
}

impl CamRoom {
    pub fn new(room: Room, me: ParticipantId) -> Self {
        let engine = Arc::new(CameraEngineImpl::new(Arc::new(AndroidCamera)));
        engine.set_participant(me);
        let stop = Arc::new(AtomicBool::new(false));
        let (cmd, cmd_rx) = unbounded();
        let mut threads = Vec::new();
        let pipe = {
            let (room, engine, stop) = (room.clone(), Arc::clone(&engine), Arc::clone(&stop));
            thread::Builder::new()
                .name("kinora-cam-pipe".into())
                .spawn(move || pipe_loop(&room, &engine, me, &stop))
        };
        let decode = {
            let (room, stop) = (room.clone(), Arc::clone(&stop));
            thread::Builder::new()
                .name("kinora-cam-decode".into())
                .spawn(move || decode_loop(&room, &cmd_rx, &stop))
        };
        threads.extend(pipe.ok());
        threads.extend(decode.ok());
        Self {
            me,
            engine,
            room,
            stop,
            threads,
            cmd,
            hidden: Vec::new(),
        }
    }

    /// Cameras the user does not want to see: they are unsubscribed, so nothing is sent to or decoded on this phone.
    pub fn set_hidden(&mut self, hidden: Vec<ParticipantId>) {
        if hidden == self.hidden {
            return;
        }
        let items = hidden
            .iter()
            .map(|p| Subscription {
                participant: *p,
                kind: MediaKind::Camera,
                wanted: false,
            })
            .collect();
        if self.room.set_subscriptions(items).is_ok() {
            for p in &hidden {
                let _ = self.cmd.send(Cmd::Forget(*p));
                forget(*p);
            }
            self.hidden = hidden;
        }
    }

    /// Someone left or turned their camera off: drop their decoder and picture.
    pub fn forget(&self, id: ParticipantId) {
        let _ = self.cmd.send(Cmd::Forget(id));
        forget(id);
    }
}

impl Drop for CamRoom {
    fn drop(&mut self) {
        self.engine.stop();
        self.stop.store(true, Ordering::Release);
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
        forget_all();
    }
}

/// Encoded frames to the room, keyframe requests to the encoder, the room's camera budget to the encoder, and the
/// encoder's self-view picture to the tile store (the desktop app's `pipe_loop`, plus the preview).
fn pipe_loop(room: &Room, camera: &CameraEngineImpl, me: ParticipantId, stop: &AtomicBool) {
    let frames = camera.frames();
    let keyframes = room.keyframe_requests();
    let preview = camera.preview();
    let mut budget = None;
    let mut checked = Instant::now() - BUDGET_EVERY;
    let mut logged = Instant::now();
    let mut last_log = kinora_media::rt::EngineStats::default();
    while !stop.load(Ordering::Acquire) {
        select! {
            recv(frames) -> frame => if let Ok(frame) = frame {
                let _ = room.send_video(frame);
            },
            recv(keyframes) -> _ => camera.request_keyframe(),
            recv(preview) -> picture => if let Ok(picture) = picture {
                store(me, Picture::Local(picture));
            },
            default(Duration::from_millis(100)) => {}
        }
        if checked.elapsed() >= BUDGET_EVERY {
            checked = Instant::now();
            let now = (room.camera_budget(), room.camera_paused());
            if budget != Some(now)
                && let Some(b) = now.0
            {
                budget = Some(now);
                camera.set_budget(b);
                if !now.1 {
                    camera.request_keyframe();
                }
            }
            let fps = camera.tier().fps().max(1);
            MIN_INTERVAL_US.store(1_000_000 / u64::from(fps), Ordering::Relaxed);
        }
        if logged.elapsed() >= LOG_EVERY {
            logged = Instant::now();
            let s = camera.stats();
            if s.captured != last_log.captured {
                tracing::info!(
                    captured = s.captured,
                    encoded = s.frames_encoded,
                    keyframes = s.keyframes,
                    kbytes = s.bytes / 1000,
                    skipped_fps = s.skipped_fps,
                    dropped_output = s.dropped_output,
                    busy_ms = s.busy.as_millis() as u64,
                    tier = ?camera.tier(),
                    paused = room.camera_paused(),
                    "watch together: camera send"
                );
            }
            last_log = s;
        }
    }
}

/// Remote camera packets -> decoded pictures (the desktop app's `decode_loop`, in process like Android's other
/// decoders: the app sandbox replaces the worker).
fn decode_loop(room: &Room, cmds: &Receiver<Cmd>, stop: &AtomicBool) {
    let mut client = CamDecoderClient::in_process();
    let video = room.video_rx();
    let mut logged = Instant::now();
    while !stop.load(Ordering::Acquire) {
        select! {
            recv(video) -> frame => {
                let Ok(frame) = frame else { thread::sleep(Duration::from_millis(50)); continue };
                for output in client.push(&frame) {
                    match output {
                        ClientOutput::Frame(f) => store(f.sender, Picture::Remote(f.frame)),
                        ClientOutput::RequestKeyframe(req) => {
                            let _ = room.request_keyframe(req);
                        }
                    }
                }
            },
            recv(cmds) -> cmd => if let Ok(Cmd::Forget(id)) = cmd {
                client.remove(id);
            },
            default(Duration::from_millis(100)) => {}
        }
        if logged.elapsed() >= LOG_EVERY {
            logged = Instant::now();
            let s = client.stats();
            if s.frames_decoded > 0 || s.decode_errors > 0 {
                tracing::info!(
                    decoded = s.frames_decoded,
                    dropped = s.frames_dropped,
                    errors = s.decode_errors,
                    keyframe_requests = s.keyframe_requests,
                    streams = client.stream_count(),
                    "watch together: camera receive"
                );
            }
        }
    }
}

/// Camera state owned by the Together room: the pipes (created when the room has a participant id), whether my camera
/// is on, the cameras I hid and the last problem for the UI.
#[derive(Debug, Default)]
pub struct CamSlot {
    pub room: Option<CamRoom>,
    pub on: bool,
    pub error: Option<String>,
    pub hidden: Vec<ParticipantId>,
    /// People whose camera was on at the last look, to notice who switched off.
    pub seen_on: Vec<ParticipantId>,
}
