//! The real Watch Together v2 engines behind `rt::State`: the room (transport + administration),
//! the voice engine over the player's audio device, the webcam encoder and the sandboxed camera
//! decoder. Fakes (`fakert.rs`) are only used by unit tests and by `KINORA_FAKE_ROOM` in debug
//! builds.
//!
//! Threads (all stop when [`Live`] is dropped):
//! * `kinora-rt-pipe`: encoded camera frames -> `Room::send_video`, keyframe requests addressed to
//!   my camera -> the encoder, camera budget changes -> the encoder.
//! * `kinora-rt-decode`: `Room::video_rx` -> [`CamDecoderClient`] (sandboxed worker) -> decoded
//!   I420 frames for the tile renderer; its keyframe requests go back through the room.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use bytes::Bytes;
use crossbeam_channel::{Receiver, Sender, bounded, select, unbounded};
use kinora_capture::I420Frame;
use kinora_core::rt::{
    DeviceInfo, DeviceKind, MediaKind, MediaState, MediaTransport, MicMode, MicState,
    ParticipantId, PeerPolicy, RoomControl, RoomPolicy, RtError, RtResult, Subscription, Tier,
    VoiceEngine, VoiceEvent,
};
use kinora_core::{ColorRange, ColorSpace, PixelFormat, Plane, VideoFrame};
use kinora_media::rt::{CamDecoderClient, CameraEngineImpl, ClientOutput};
use kinora_together::rt::{Room, RoomSnapshot};
use kinora_voice::backend::selection_exists;
use kinora_voice::{
    CpalMicBackend, FakeMicBackend, MicBackend, OutputBackend, RtVoiceEngine, VoiceConfig,
};
use tokio::sync::watch;

use crate::voicehub::AppOutput;

/// How long a room waits for the player's audio device before voice opens one of its own.
const DEVICE_WAIT: Duration = Duration::from_secs(3);
/// How often the pipe thread looks at the room's camera budget.
const BUDGET_EVERY: Duration = Duration::from_millis(500);

/// The microphone source: the synthetic one when `KINORA_FAKE_MIC` is set, else the system's.
pub fn mic_backend() -> Arc<dyn MicBackend> {
    match FakeMicBackend::from_env() {
        Some(fake) => Arc::new(fake),
        None => Arc::new(CpalMicBackend),
    }
}

pub fn fake_mic() -> bool {
    std::env::var_os("KINORA_FAKE_MIC")
        .is_some_and(|v| FakeMicBackend::from_env().is_some() && !v.is_empty())
}

// ---- before a room exists ----------------------------------------------------------------------

/// Voice before a room: lists and remembers devices, never opens the microphone.
pub struct IdleVoice {
    mic: Arc<dyn MicBackend>,
    input: Mutex<Option<String>>,
    output: Mutex<Option<String>>,
    events: (Sender<VoiceEvent>, Receiver<VoiceEvent>),
}

impl IdleVoice {
    pub fn new(input: Option<String>, output: Option<String>) -> Self {
        Self {
            mic: mic_backend(),
            input: Mutex::new(input),
            output: Mutex::new(output),
            events: unbounded(),
        }
    }
}

impl VoiceEngine for IdleVoice {
    fn start_capture(&self) -> RtResult<()> {
        Err(RtError::Unsupported(
            "the microphone is available inside a room".into(),
        ))
    }
    fn stop_capture(&self) {}
    fn set_mic_state(&self, _: MicState) {}
    fn set_mic_mode(&self, _: MicMode) {}
    fn set_ptt_held(&self, _: bool) {}
    fn set_participant_gain(&self, _: ParticipantId, _: f32) {}
    fn set_deafened(&self, _: bool) {}
    fn events(&self) -> Receiver<VoiceEvent> {
        self.events.1.clone()
    }
    fn list_devices(&self, kind: DeviceKind) -> RtResult<Vec<DeviceInfo>> {
        match kind {
            DeviceKind::Input => self.mic.list(),
            DeviceKind::Output => AppOutput.list(),
            DeviceKind::Camera => Err(RtError::Unsupported("not a voice device".into())),
        }
    }
    fn select_device(&self, kind: DeviceKind, id: Option<String>) -> RtResult<()> {
        let (list, slot) = match kind {
            DeviceKind::Input => (self.mic.list()?, &self.input),
            DeviceKind::Output => (AppOutput.list()?, &self.output),
            DeviceKind::Camera => return Err(RtError::Unsupported("not a voice device".into())),
        };
        if let Some(wanted) = id.as_deref()
            && !selection_exists(&list, wanted, kind)
        {
            return Err(RtError::NoDevice(wanted.to_owned()));
        }
        *slot.lock().unwrap_or_else(PoisonError::into_inner) = id;
        Ok(())
    }
}

/// Room administration before a room exists: nothing to administer.
#[derive(Debug, Default)]
pub struct IdleRoom;

impl RoomControl for IdleRoom {
    fn policy(&self) -> RoomPolicy {
        RoomPolicy::default()
    }
    fn set_policy(&self, _: RoomPolicy) -> RtResult<()> {
        Err(RtError::Closed)
    }
    fn set_locked(&self, _: bool) -> RtResult<()> {
        Err(RtError::Closed)
    }
    fn set_peer_policy(&self, _: PeerPolicy) -> RtResult<()> {
        Err(RtError::Closed)
    }
    fn kick(&self, _: ParticipantId) -> RtResult<()> {
        Err(RtError::Closed)
    }
    fn set_viewer_quality_cap(&self, _: ParticipantId, _: Tier) -> RtResult<()> {
        Err(RtError::Closed)
    }
    fn set_my_quality(&self, _: Tier) -> RtResult<()> {
        Err(RtError::Closed)
    }
}

// ---- inside a room -----------------------------------------------------------------------------

/// A decoded remote camera frame for the UI thread.
pub struct RemoteFrame {
    pub sender: ParticipantId,
    pub frame: Arc<VideoFrame>,
}

enum DecodeCmd {
    Remove(ParticipantId),
}

struct Worker {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Worker {
    fn spawn(name: &str, stop: Arc<AtomicBool>, f: impl FnOnce() + Send + 'static) -> Self {
        let thread = thread::Builder::new().name(name.into()).spawn(f).ok();
        Self { stop, thread }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Everything that exists only while a room is up.
pub struct Live {
    pub room: Room,
    pub me: ParticipantId,
    pub host: bool,
    snapshot: watch::Receiver<RoomSnapshot>,
    pub voice: Option<Arc<RtVoiceEngine>>,
    voice_generation: u64,
    started: Instant,
    frames: Receiver<RemoteFrame>,
    decode_cmd: Sender<DecodeCmd>,
    last_media: Option<MediaState>,
    last_subs: Vec<Subscription>,
    _pipe: Worker,
    _decode: Worker,
}

impl std::fmt::Debug for Live {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Live")
            .field("me", &self.me)
            .field("host", &self.host)
            .finish_non_exhaustive()
    }
}

impl Live {
    pub fn new(room: Room, me: ParticipantId, host: bool, camera: Arc<CameraEngineImpl>) -> Self {
        camera.set_participant(me);
        let snapshot = room.subscribe();
        let pipe_stop = Arc::new(AtomicBool::new(false));
        let pipe = {
            let (room, camera, stop) = (room.clone(), Arc::clone(&camera), Arc::clone(&pipe_stop));
            Worker::spawn("kinora-rt-pipe", pipe_stop, move || {
                pipe_loop(&room, &camera, &stop);
            })
        };
        let (frames_tx, frames) = bounded(32);
        let (decode_cmd, cmd_rx) = unbounded();
        let decode_stop = Arc::new(AtomicBool::new(false));
        let decode = {
            let (room, stop) = (room.clone(), Arc::clone(&decode_stop));
            Worker::spawn("kinora-rt-decode", decode_stop, move || {
                decode_loop(&room, &frames_tx, &cmd_rx, &stop);
            })
        };
        Self {
            room,
            me,
            host,
            snapshot,
            voice: None,
            voice_generation: 0,
            started: Instant::now(),
            frames,
            decode_cmd,
            last_media: None,
            last_subs: Vec::new(),
            _pipe: pipe,
            _decode: decode,
        }
    }

    /// The room's roster and policy if it changed since the last call.
    pub fn changed(&mut self) -> Option<RoomSnapshot> {
        if self.snapshot.has_changed().unwrap_or(false) {
            Some(self.snapshot.borrow_and_update().clone())
        } else {
            None
        }
    }

    pub fn current(&self) -> RoomSnapshot {
        self.snapshot.borrow().clone()
    }

    /// Latest decoded frames, oldest first.
    pub fn drain_frames(&self) -> Vec<RemoteFrame> {
        self.frames.try_iter().collect()
    }

    pub fn forget_peer(&self, id: ParticipantId) {
        let _ = self.decode_cmd.send(DecodeCmd::Remove(id));
        if let Some(voice) = &self.voice {
            voice.remove_participant(id);
        }
    }

    /// Tell the room what my mic and camera are doing (only when it changed).
    pub fn advertise(&mut self, mut media: MediaState) -> Option<RtError> {
        media.speaking = false;
        if self.last_media == Some(media) {
            return None;
        }
        self.last_media = Some(media);
        self.room.set_my_media(media).err()
    }

    /// Unsubscribe the cameras I chose to hide.
    pub fn subscribe_cameras(&mut self, hidden: &[ParticipantId]) {
        let items: Vec<Subscription> = hidden
            .iter()
            .map(|p| Subscription {
                participant: *p,
                kind: MediaKind::Camera,
                wanted: false,
            })
            .collect();
        if items != self.last_subs && self.room.set_subscriptions(items.clone()).is_ok() {
            self.last_subs = items;
        }
    }

    /// Voice should be (re)installed: no engine yet and the player's device is ready (or we have
    /// waited long enough), or the player opened a new output since the engine took the last one.
    pub fn voice_due(&self) -> bool {
        match &self.voice {
            None => crate::voicehub::has_output() || self.started.elapsed() >= DEVICE_WAIT,
            Some(_) => {
                crate::voicehub::generation() != self.voice_generation
                    && crate::voicehub::has_output()
            }
        }
    }

    /// Start voice, or move it onto the player's newly opened output.
    pub fn install_voice(
        &mut self,
        input: Option<String>,
        output: Option<String>,
    ) -> RtResult<Arc<RtVoiceEngine>> {
        if let Some(voice) = self.voice.clone() {
            self.voice_generation = crate::voicehub::generation();
            voice.select_device(DeviceKind::Output, output)?;
            return Ok(voice);
        }
        let fake = fake_mic();
        let cfg = if fake {
            VoiceConfig::fake_mic(self.me)
        } else {
            VoiceConfig {
                local: self.me,
                ..VoiceConfig::default()
            }
        };
        let transport: Arc<dyn MediaTransport> = Arc::new(self.room.clone());
        self.voice_generation = crate::voicehub::generation();
        let voice = Arc::new(RtVoiceEngine::new(
            transport,
            mic_backend(),
            Arc::new(AppOutput),
            cfg,
        )?);
        // Saved choices are applied now; one that no longer exists is ignored (system default).
        let _ = voice.select_device(DeviceKind::Input, input);
        let _ = output;
        self.voice = Some(Arc::clone(&voice));
        #[cfg(debug_assertions)]
        watch_voice(&voice);
        Ok(voice)
    }
}

/// Debug builds, `KINORA_DEBUG_VOICE=1`: log how continuous the voice that arrives is, measured
/// where the datagrams come off the wire (a paused player cannot hide a gap). Once a second:
/// packets so far, the longest gap between two voice packets in that second, the longest so far,
/// and the player's concealed frames (`target: kinora::voice`), for the throttled-link scripts.
#[cfg(debug_assertions)]
fn watch_voice(voice: &Arc<RtVoiceEngine>) {
    if std::env::var_os("KINORA_DEBUG_VOICE").is_none() {
        return;
    }
    let weak = Arc::downgrade(voice);
    let _ = std::thread::Builder::new()
        .name("kinora-voice-watch".into())
        .spawn(move || {
            let (mut longest, mut flowing) = (0, false);
            while let Some(voice) = weak.upgrade() {
                let plc = voice.stats().plc_frames;
                drop(voice);
                std::thread::sleep(Duration::from_secs(1));
                let arrivals = kinora_together::rt::voice_arrivals();
                if arrivals.packets == 0 {
                    continue;
                }
                // The first second only holds the time before the first packet.
                if std::mem::replace(&mut flowing, true) {
                    longest = longest.max(arrivals.max_gap_ms);
                    tracing::info!(
                        target: "kinora::voice",
                        packets = arrivals.packets,
                        sent = arrivals.sent,
                        no_room = arrivals.send_no_room,
                        send_errors = arrivals.send_errors,
                        decode_errors = arrivals.decode_errors,
                        max_gap_ms = arrivals.max_gap_ms,
                        longest_gap_ms = longest,
                        concealed_frames = plc,
                        "voice continuity"
                    );
                }
            }
        });
}

fn pipe_loop(room: &Room, camera: &CameraEngineImpl, stop: &AtomicBool) {
    use kinora_core::rt::CameraEngine;
    let frames = camera.frames();
    let keyframes = room.keyframe_requests();
    let mut budget = None;
    let mut checked = Instant::now() - BUDGET_EVERY;
    while !stop.load(Ordering::Acquire) {
        select! {
            recv(frames) -> frame => if let Ok(frame) = frame {
                let _ = room.send_video(frame);
            },
            recv(keyframes) -> _ => camera.request_keyframe(),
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
        }
    }
}

fn decode_loop(
    room: &Room,
    out: &Sender<RemoteFrame>,
    cmds: &Receiver<DecodeCmd>,
    stop: &AtomicBool,
) {
    let mut client = CamDecoderClient::auto();
    let video = room.video_rx();
    while !stop.load(Ordering::Acquire) {
        select! {
            recv(video) -> frame => {
                let Ok(frame) = frame else { thread::sleep(Duration::from_millis(50)); continue };
                for output in client.push(&frame) {
                    match output {
                        ClientOutput::Frame(f) => {
                            let _ = out.try_send(RemoteFrame { sender: f.sender, frame: Arc::new(f.frame) });
                        }
                        ClientOutput::RequestKeyframe(req) => {
                            let _ = room.request_keyframe(req);
                        }
                    }
                }
            },
            recv(cmds) -> cmd => if let Ok(DecodeCmd::Remove(id)) = cmd {
                client.remove(id);
            },
            default(Duration::from_millis(100)) => {}
        }
    }
}

/// An I420 self-view frame as a renderable video frame.
pub fn i420_to_frame(f: &I420Frame, pts: i64) -> VideoFrame {
    let (w, h) = (f.width, f.height);
    VideoFrame {
        #[cfg(target_os = "linux")]
        dmabuf: None,
        pts,
        width: w,
        height: h,
        format: PixelFormat::I420,
        color_space: ColorSpace::Bt601,
        color_range: ColorRange::Limited,
        planes: vec![
            Plane {
                data: Bytes::from(f.y.clone()),
                stride: w,
            },
            Plane {
                data: Bytes::from(f.u.clone()),
                stride: w / 2,
            },
            Plane {
                data: Bytes::from(f.v.clone()),
                stride: w / 2,
            },
        ],
    }
}

pub fn quality_of_route(rtt_ms: u32, loss: f32) -> u8 {
    if loss > 0.05 || rtt_ms > 300 {
        1
    } else if loss > 0.02 || rtt_ms > 150 {
        2
    } else {
        3
    }
}
