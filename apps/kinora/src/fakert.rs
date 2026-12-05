//! Fake Watch Together v2 services: [`FakeVoice`], [`FakeCamera`] and [`FakeRoom`] implement the
//! `kinora_core::rt` traits with no hardware and no network, plus synthetic participants,
//! animated test-pattern frames and simulated speaking.
//!
//! The UI was built against these so it did not wait for the real engines. Integration (W6)
//! swaps the three `Box<dyn ...>` services in `app::rt::State::new` for the real ones; the
//! synthetic participants are only created when `KINORA_FAKE_ROOM=<n>` is set (debug builds).

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};

use bytes::Bytes;
use crossbeam_channel::{Receiver, Sender, unbounded};
use kinora_core::rt::{
    CamTier, CameraEngine, CameraEvent, DeviceInfo, DeviceKind, EncodedVideoFrame, MicMode,
    MicState, ParticipantId, PeerPolicy, RoomControl, RoomPolicy, RtError, RtResult, Tier,
    VideoCodec, VideoFrameHeader, VoiceEngine, VoiceEvent,
};
use kinora_core::{ColorRange, ColorSpace, PixelFormat, VideoFrame};

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn device(id: &str, name: &str, kind: DeviceKind, is_default: bool) -> DeviceInfo {
    DeviceInfo {
        id: id.into(),
        name: name.into(),
        kind,
        is_default,
    }
}

// ---- voice ---------------------------------------------------------------------------------

#[derive(Debug)]
struct VoiceInner {
    capture: bool,
    mic: MicState,
    mode: MicMode,
    ptt: bool,
    deafened: bool,
    gains: HashMap<ParticipantId, f32>,
    input: Option<String>,
    output: Option<String>,
    speaking: bool,
    /// Whole seconds of simulated talking so the meter has something to show.
    talk: bool,
}

/// A voice engine with three input and three output devices and a simulated talker.
pub struct FakeVoice {
    me: ParticipantId,
    inner: Mutex<VoiceInner>,
    tx: Sender<VoiceEvent>,
    rx: Receiver<VoiceEvent>,
}

impl FakeVoice {
    pub fn new(me: ParticipantId) -> Self {
        let (tx, rx) = unbounded();
        Self {
            me,
            inner: Mutex::new(VoiceInner {
                capture: false,
                mic: MicState::Off,
                mode: MicMode::VoiceActivation,
                ptt: false,
                deafened: false,
                gains: HashMap::new(),
                input: None,
                output: None,
                speaking: false,
                talk: true,
            }),
            tx,
            rx,
        }
    }

    #[cfg(test)]
    pub fn mic_state(&self) -> MicState {
        lock(&self.inner).mic
    }

    #[cfg(test)]
    pub fn gain(&self, p: ParticipantId) -> f32 {
        lock(&self.inner).gains.get(&p).copied().unwrap_or(1.0)
    }

    #[allow(dead_code)]
    pub fn deafened(&self) -> bool {
        lock(&self.inner).deafened
    }

    #[allow(dead_code)]
    pub fn capturing(&self) -> bool {
        lock(&self.inner).capture
    }

    #[cfg(test)]
    pub fn selected(&self, kind: DeviceKind) -> Option<String> {
        let inner = lock(&self.inner);
        match kind {
            DeviceKind::Output => inner.output.clone(),
            _ => inner.input.clone(),
        }
    }

    /// Drive the simulation: emits the input level while the device is open and a smoothed
    /// speaking change when the gate opens or closes. `t` is seconds since the app started.
    pub fn pump(&self, t: f32) {
        let mut inner = lock(&self.inner);
        if !inner.capture || inner.mic == MicState::Off {
            if inner.speaking {
                inner.speaking = false;
                let _ = self.tx.send(VoiceEvent::Speaking {
                    participant: self.me,
                    speaking: false,
                });
            }
            return;
        }
        let level = talk_level(t);
        let _ = self.tx.send(VoiceEvent::InputLevel(level));
        let gate_open = match inner.mode {
            MicMode::OpenMic => true,
            MicMode::VoiceActivation => level > 0.2,
            MicMode::PushToTalk => inner.ptt,
        };
        let speaking = inner.mic == MicState::Live && inner.talk && level > 0.2 && gate_open;
        if speaking != inner.speaking {
            inner.speaking = speaking;
            let _ = self.tx.send(VoiceEvent::Speaking {
                participant: self.me,
                speaking,
            });
        }
    }
}

/// A pseudo speech envelope: syllable bursts with pauses, 0.0..=1.0.
pub fn talk_level(t: f32) -> f32 {
    let syllable = (t * 7.3).sin() * 0.5 + 0.5;
    let phrase = ((t * 0.9).sin() * 0.5 + 0.5).powf(0.6);
    (syllable * phrase * 1.15).clamp(0.0, 1.0)
}

impl VoiceEngine for FakeVoice {
    fn start_capture(&self) -> RtResult<()> {
        let mut inner = lock(&self.inner);
        inner.capture = true;
        if inner.mic == MicState::Off {
            inner.mic = MicState::Muted;
        }
        Ok(())
    }

    fn stop_capture(&self) {
        let mut inner = lock(&self.inner);
        inner.capture = false;
        inner.mic = MicState::Off;
    }

    fn set_mic_state(&self, state: MicState) {
        lock(&self.inner).mic = state;
    }

    fn set_mic_mode(&self, mode: MicMode) {
        lock(&self.inner).mode = mode;
    }

    fn set_ptt_held(&self, held: bool) {
        lock(&self.inner).ptt = held;
    }

    fn set_participant_gain(&self, participant: ParticipantId, gain: f32) {
        lock(&self.inner).gains.insert(
            participant,
            gain.clamp(0.0, kinora_core::rt::consts::MAX_PARTICIPANT_GAIN),
        );
    }

    fn set_deafened(&self, deafened: bool) {
        lock(&self.inner).deafened = deafened;
    }

    fn events(&self) -> Receiver<VoiceEvent> {
        self.rx.clone()
    }

    fn list_devices(&self, kind: DeviceKind) -> RtResult<Vec<DeviceInfo>> {
        match kind {
            DeviceKind::Input => Ok(vec![
                device("fake-in-0", "Built-in microphone", kind, true),
                device("fake-in-1", "USB headset microphone", kind, false),
                device("fake-in-2", "Studio condenser microphone", kind, false),
            ]),
            DeviceKind::Output => Ok(vec![
                device("fake-out-0", "Built-in speakers", kind, true),
                device("fake-out-1", "USB headset", kind, false),
                device("fake-out-2", "HDMI display audio", kind, false),
            ]),
            DeviceKind::Camera => Err(RtError::Unsupported(
                "cameras belong to the camera engine".into(),
            )),
        }
    }

    fn select_device(&self, kind: DeviceKind, id: Option<String>) -> RtResult<()> {
        if let Some(wanted) = &id {
            let known = self.list_devices(kind)?;
            if !known.iter().any(|d| &d.id == wanted) {
                return Err(RtError::NoDevice(wanted.clone()));
            }
        }
        let mut inner = lock(&self.inner);
        match kind {
            DeviceKind::Output => inner.output = id,
            _ => inner.input = id,
        }
        Ok(())
    }
}

// ---- camera --------------------------------------------------------------------------------

/// A camera engine with three devices; "denied" (`KINORA_FAKE_CAMERA=denied`) refuses to start,
/// as an OS permission prompt answered with No would.
pub struct FakeCamera {
    me: ParticipantId,
    denied: bool,
    state: Mutex<(bool, Option<String>, CamTier)>,
    frames_tx: Sender<EncodedVideoFrame>,
    frames_rx: Receiver<EncodedVideoFrame>,
    ev_tx: Sender<CameraEvent>,
    ev_rx: Receiver<CameraEvent>,
    keyframes: AtomicU32,
    seq: AtomicU32,
}

impl FakeCamera {
    pub fn new(me: ParticipantId) -> Self {
        let (frames_tx, frames_rx) = unbounded();
        let (ev_tx, ev_rx) = unbounded();
        Self {
            me,
            denied: std::env::var("KINORA_FAKE_CAMERA").is_ok_and(|v| v == "denied"),
            state: Mutex::new((false, None, CamTier::Standard)),
            frames_tx,
            frames_rx,
            ev_tx,
            ev_rx,
            keyframes: AtomicU32::new(0),
            seq: AtomicU32::new(0),
        }
    }

    pub fn running(&self) -> bool {
        lock(&self.state).0
    }

    #[allow(dead_code)]
    pub fn selected(&self) -> Option<String> {
        lock(&self.state).1.clone()
    }

    pub fn tier(&self) -> CamTier {
        lock(&self.state).2
    }

    /// Emit one tiny placeholder frame while running (what the transport would carry).
    pub fn pump(&self, now_us: i64) {
        if !self.running() {
            return;
        }
        let seq = self.seq.fetch_add(1, Ordering::Relaxed);
        let keyframe = seq.is_multiple_of(75) || self.keyframes.swap(0, Ordering::Relaxed) > 0;
        let tier = self.tier();
        let _ = self.frames_tx.send(EncodedVideoFrame {
            header: VideoFrameHeader {
                sender: self.me,
                seq,
                timestamp_us: now_us,
                keyframe,
                codec: VideoCodec::Vp8,
                width: 640,
                height: 360,
                tier,
            },
            payload: Bytes::from_static(&[0; 16]),
        });
        // Nothing consumes the placeholder frames in the fake; keep the queue short.
        while self.frames_rx.len() > 8 {
            let _ = self.frames_rx.try_recv();
        }
    }
}

impl CameraEngine for FakeCamera {
    fn enumerate(&self) -> RtResult<Vec<DeviceInfo>> {
        let k = DeviceKind::Camera;
        Ok(vec![
            device("fake-cam-0", "Integrated camera", k, true),
            device("fake-cam-1", "USB webcam", k, false),
            device("fake-cam-2", "OBS virtual camera", k, false),
        ])
    }

    fn start(&self, device_id: Option<String>) -> RtResult<()> {
        if self.denied {
            let _ = self.ev_tx.send(CameraEvent::PermissionDenied);
            return Err(RtError::PermissionDenied);
        }
        if let Some(id) = &device_id
            && !self.enumerate()?.iter().any(|d| &d.id == id)
        {
            return Err(RtError::NoDevice(id.clone()));
        }
        let mut state = lock(&self.state);
        state.0 = true;
        state.1 = device_id;
        let _ = self.ev_tx.send(CameraEvent::Started);
        Ok(())
    }

    fn stop(&self) {
        let mut state = lock(&self.state);
        if state.0 {
            let _ = self.ev_tx.send(CameraEvent::Stopped);
        }
        state.0 = false;
    }

    fn set_tier(&self, tier: CamTier) -> RtResult<()> {
        lock(&self.state).2 = tier;
        self.keyframes.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    fn request_keyframe(&self) {
        self.keyframes.fetch_add(1, Ordering::Relaxed);
    }

    fn frames(&self) -> Receiver<EncodedVideoFrame> {
        self.frames_rx.clone()
    }

    fn events(&self) -> Receiver<CameraEvent> {
        self.ev_rx.clone()
    }
}

// ---- room control --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub enum RoomCall {
    SetPolicy(RoomPolicy),
    SetLocked(bool),
    PeerPolicy(PeerPolicy),
    Kick(ParticipantId),
    ViewerCap(ParticipantId, Tier),
    MyQuality(Tier),
}

#[derive(Debug)]
struct RoomInner {
    policy: RoomPolicy,
    log: Vec<RoomCall>,
}

/// Room administration that applies instantly and records every call.
pub struct FakeRoom {
    host: bool,
    inner: Mutex<RoomInner>,
}

impl FakeRoom {
    pub fn new(host: bool) -> Self {
        Self {
            host,
            inner: Mutex::new(RoomInner {
                policy: RoomPolicy::default(),
                log: Vec::new(),
            }),
        }
    }

    /// Calls made so far (tests and the debug overlay).
    #[cfg(test)]
    pub fn calls(&self) -> Vec<RoomCall> {
        lock(&self.inner).log.clone()
    }

    fn host_only(&self) -> RtResult<()> {
        if self.host {
            Ok(())
        } else {
            Err(RtError::Denied("only the host can change the room".into()))
        }
    }

    fn record(&self, call: RoomCall) {
        lock(&self.inner).log.push(call);
    }
}

impl RoomControl for FakeRoom {
    fn policy(&self) -> RoomPolicy {
        lock(&self.inner).policy
    }

    fn set_policy(&self, policy: RoomPolicy) -> RtResult<()> {
        self.host_only()?;
        lock(&self.inner).policy = policy;
        self.record(RoomCall::SetPolicy(policy));
        Ok(())
    }

    fn set_locked(&self, locked: bool) -> RtResult<()> {
        self.host_only()?;
        lock(&self.inner).policy.locked = locked;
        self.record(RoomCall::SetLocked(locked));
        Ok(())
    }

    fn set_peer_policy(&self, policy: PeerPolicy) -> RtResult<()> {
        self.host_only()?;
        self.record(RoomCall::PeerPolicy(policy));
        Ok(())
    }

    fn kick(&self, participant: ParticipantId) -> RtResult<()> {
        self.host_only()?;
        self.record(RoomCall::Kick(participant));
        Ok(())
    }

    fn set_viewer_quality_cap(&self, participant: ParticipantId, cap: Tier) -> RtResult<()> {
        self.host_only()?;
        self.record(RoomCall::ViewerCap(participant, cap));
        Ok(())
    }

    fn set_my_quality(&self, choice: Tier) -> RtResult<()> {
        self.record(RoomCall::MyQuality(choice));
        Ok(())
    }
}

// ---- synthetic participants and pictures ----------------------------------------------------

/// Names of the synthetic guests, in join order.
pub const NAMES: [&str; 8] = [
    "You", "Maya", "Jonas", "Priya", "Leo", "Sana", "Omar", "Ines",
];

/// Whether synthetic participant `index` (1-based among guests) is talking at time `t`.
/// Each has its own rhythm; one or two talk at any moment.
pub fn sim_speaking(index: usize, t: f32) -> bool {
    let i = index as f32;
    let slot = ((t / (2.6 + i * 0.37) + i * 1.7).floor() as i64).rem_euclid(5);
    slot < 2 && talk_level(t + i * 3.1) > 0.25
}

/// Number of bars (0-3) a synthetic participant's connection shows.
pub fn sim_signal(index: usize) -> u8 {
    [3, 3, 2, 3, 1, 2, 3, 3][index % 8]
}

fn hue_rgb(h: f32) -> [f32; 3] {
    let h = h.rem_euclid(1.0) * 6.0;
    let x = 1.0 - (h % 2.0 - 1.0).abs();
    let (r, g, b) = match h as u32 {
        0 => (1.0, x, 0.0),
        1 => (x, 1.0, 0.0),
        2 => (0.0, 1.0, x),
        3 => (0.0, x, 1.0),
        4 => (x, 0.0, 1.0),
        _ => (1.0, 0.0, x),
    };
    [r, g, b]
}

/// Stable per-participant hue for avatar discs and test patterns.
pub fn hue_of(id: u8) -> f32 {
    (f32::from(id) * 0.137 + 0.08).rem_euclid(1.0)
}

/// An animated 16:9 test pattern in RGBA: a coloured gradient, a bobbing "face", a sweeping
/// bar and a frame-counter strip, so motion, freezes and drops are all visible.
pub fn pattern_frame(id: u8, t: f32, frame_no: u64) -> VideoFrame {
    const W: usize = 96;
    const H: usize = 54;
    let hue = hue_of(id);
    let base = hue_rgb(hue);
    let accent = hue_rgb(hue + 0.5);
    let mut data = vec![0u8; W * H * 4];
    let cx = W as f32 / 2.0 + (t * 1.3 + f32::from(id)).sin() * 13.0;
    let cy = H as f32 * 0.46 + (t * 2.1 + f32::from(id)).cos() * 2.5;
    let bar = ((t * 0.6 + f32::from(id) * 0.2).fract() * (W as f32 + 20.0)) - 10.0;
    for y in 0..H {
        for x in 0..W {
            let (fx, fy) = (x as f32, y as f32);
            let g = 0.18 + 0.32 * (fy / H as f32);
            let mut c = [base[0] * g, base[1] * g, base[2] * g];
            // Head and shoulders.
            let dh = ((fx - cx).powi(2) + (fy - cy).powi(2)).sqrt();
            let ds = ((fx - cx).powi(2) / 2.6 + (fy - (cy + 23.0)).powi(2)).sqrt();
            if dh < 10.0 {
                c = [0.93, 0.76, 0.64];
            } else if ds < 17.0 {
                c = [accent[0] * 0.7, accent[1] * 0.7, accent[2] * 0.7];
            }
            // Sweeping highlight bar.
            if (fx - bar).abs() < 2.5 {
                for v in &mut c {
                    *v = (*v + 0.18).min(1.0);
                }
            }
            // Counter strip: 8 blocks showing the low bits of the frame number.
            if y >= H - 3 && x < 8 * 3 {
                let bit = (frame_no >> (x / 3)) & 1;
                c = if bit == 1 { [1.0; 3] } else { [0.05; 3] };
            }
            let o = (y * W + x) * 4;
            data[o] = (c[0] * 255.0) as u8;
            data[o + 1] = (c[1] * 255.0) as u8;
            data[o + 2] = (c[2] * 255.0) as u8;
            data[o + 3] = 255;
        }
    }
    VideoFrame {
        #[cfg(target_os = "linux")]
        dmabuf: None,
        pts: (t * 1_000_000.0) as i64,
        width: W as u32,
        height: H as u32,
        format: PixelFormat::Rgba8,
        color_space: ColorSpace::Bt709,
        color_range: ColorRange::Full,
        planes: vec![kinora_core::Plane {
            data: Bytes::from(data),
            stride: (W * 4) as u32,
        }],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fake_voice_gates_by_mode_and_emits_speaking() {
        let v = FakeVoice::new(ParticipantId(1));
        v.start_capture().unwrap();
        assert_eq!(v.mic_state(), MicState::Muted);
        v.set_mic_state(MicState::Live);
        v.set_mic_mode(MicMode::PushToTalk);
        let mut spoke = false;
        for step in 0..400 {
            v.pump(step as f32 * 0.02);
        }
        for e in v.events().try_iter() {
            if matches!(e, VoiceEvent::Speaking { speaking: true, .. }) {
                spoke = true;
            }
        }
        assert!(!spoke, "push to talk stays quiet until the key is held");
        v.set_ptt_held(true);
        for step in 0..400 {
            v.pump(step as f32 * 0.02);
        }
        spoke = v
            .events()
            .try_iter()
            .any(|e| matches!(e, VoiceEvent::Speaking { speaking: true, .. }));
        assert!(spoke);
        v.stop_capture();
        assert_eq!(v.mic_state(), MicState::Off);
    }

    #[test]
    fn device_selection_validates_ids() {
        let v = FakeVoice::new(ParticipantId(1));
        assert!(
            v.select_device(DeviceKind::Input, Some("fake-in-1".into()))
                .is_ok()
        );
        assert_eq!(v.selected(DeviceKind::Input).as_deref(), Some("fake-in-1"));
        assert!(matches!(
            v.select_device(DeviceKind::Output, Some("nope".into())),
            Err(RtError::NoDevice(_))
        ));
        v.select_device(DeviceKind::Input, None).unwrap();
        assert_eq!(v.selected(DeviceKind::Input), None);
    }

    #[test]
    fn gain_is_clamped() {
        let v = FakeVoice::new(ParticipantId(0));
        v.set_participant_gain(ParticipantId(3), 9.0);
        assert_eq!(v.gain(ParticipantId(3)), 2.0);
        v.set_participant_gain(ParticipantId(3), -1.0);
        assert_eq!(v.gain(ParticipantId(3)), 0.0);
    }

    #[test]
    fn camera_start_stop_and_frames() {
        let c = FakeCamera::new(ParticipantId(2));
        c.start(None).unwrap();
        assert!(c.running());
        c.pump(0);
        let frame = c.frames().try_recv().unwrap();
        assert!(frame.header.keyframe);
        assert!(matches!(c.events().try_recv(), Ok(CameraEvent::Started)));
        c.stop();
        assert!(!c.running());
        assert!(c.start(Some("missing".into())).is_err());
    }

    #[test]
    fn room_control_is_host_only_and_records() {
        let guest = FakeRoom::new(false);
        assert!(guest.set_locked(true).is_err());
        assert!(guest.set_my_quality(Tier::P480).is_ok());
        let host = FakeRoom::new(true);
        host.set_locked(true).unwrap();
        host.kick(ParticipantId(3)).unwrap();
        assert!(host.policy().locked);
        assert_eq!(host.calls().len(), 2);
    }

    #[test]
    fn pattern_frames_are_valid_and_animate() {
        let a = pattern_frame(1, 0.0, 0);
        let b = pattern_frame(1, 1.0, 15);
        assert_eq!((a.width, a.height), (96, 54));
        assert_eq!(a.planes[0].data.len(), 96 * 54 * 4);
        assert_ne!(a.planes[0].data, b.planes[0].data);
        let other = pattern_frame(2, 0.0, 0);
        assert_ne!(a.planes[0].data, other.planes[0].data);
    }

    #[test]
    fn simulated_speakers_are_sparse_but_present() {
        let mut talking = 0;
        let mut samples = 0;
        let mut t = 0.0;
        while t < 120.0 {
            let n = (1..8).filter(|i| sim_speaking(*i, t)).count();
            assert!(n <= 7);
            talking += n;
            samples += 1;
            t += 0.1;
        }
        let avg = talking as f32 / samples as f32;
        assert!(avg > 0.3 && avg < 3.0, "avg simultaneous speakers {avg}");
    }
}
