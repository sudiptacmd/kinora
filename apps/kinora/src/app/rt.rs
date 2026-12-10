//! Watch Together v2 UI state: microphone, camera, devices, roster media, floating tiles,
//! room policy and the viewer's movie quality (`docs/TOGETHER_V2.md` section 9).
//!
//! Everything talks to `kinora_core::rt` traits. In a real room the engines come from
//! `live.rs` (the room transport, voice over the player's audio device, the webcam encoder and the
//! sandboxed camera decoder); the fakes in `fakert.rs` only back the unit tests and the debug-only
//! `KINORA_FAKE_ROOM`. The state is plain data and methods (no iced), so it is unit tested; the
//! `impl App` glue at the bottom connects it to messages, keys, subscriptions and debug actions.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use iced::keyboard::{Key, Modifiers, key::Named};
use iced::{Subscription, Task};
use kinora_core::VideoFrame;
use kinora_core::rt::{
    CamLimit, CamState, CamTier, CameraEngine, CameraEvent, DeviceInfo, DeviceKind, MediaState,
    MicMode, MicState, ParticipantId, PeerPolicy, RoomControl, RoomPolicy, RtError, Tier,
    VoiceEngine, VoiceEvent,
};
use kinora_media::rt::CameraEngineImpl;
use kinora_together::rt::{Room, RoomSnapshot};
use kinora_voice::{CpalOutputBackend, MicTest};

use super::live::{self, Live};
use super::{App, Menu, Message, View};
use crate::bg;
use crate::config::RtConfig;
use crate::fakert::{self, FakeCamera, FakeRoom, FakeVoice};
use crate::keymap::Action;
use crate::tiles::{self, Guide, Preset, Rect, Size, TileSet};
use crate::ui::tiles::TileEvent;

/// How long the "Hold T to talk" hint stays after the mode is chosen.
const PTT_HINT: Duration = Duration::from_secs(5);
/// Speaking ring fade, matching the 120 ms hover motion token.
const RING_FADE: f32 = 0.12;
/// Fake camera frame interval (15 fps).
const FRAME_EVERY: Duration = Duration::from_millis(66);
/// "Test mic" length.
const TEST_MIC: Duration = Duration::from_secs(5);

/// A person in the room as the UI sees them.
#[derive(Debug, Clone)]
pub struct Participant {
    pub id: ParticipantId,
    pub name: String,
    pub host: bool,
    pub you: bool,
    pub media: MediaState,
    /// Connection bars, 0 to 3.
    pub signal: u8,
    pub rtt_ms: u32,
    /// The movie tier this person watches (the host sees it as a badge).
    pub tier: Tier,
    /// Per-person voice gain for me, 0.0 to 2.0.
    pub gain: f32,
    /// Local only: do not play this person's voice.
    pub muted_local: bool,
    /// Local only: do not show or even receive this person's camera.
    pub hide_cam: bool,
    /// Host policy for this person.
    pub mic_allowed: bool,
    pub cam_allowed: bool,
    pub cam_cap: Option<CamTier>,
    pub cam_limit: CamLimit,
    /// Host only: speed and loss of this guest's connection to me.
    pub link: kinora_core::rt::LinkRates,
    /// Host only: how this guest's connection reaches me.
    pub path: kinora_core::rt::LinkPath,
    /// Smoothed speaking ring, 0.0 to 1.0.
    pub ring: f32,
}

impl Participant {
    fn new(id: ParticipantId, name: &str, you: bool) -> Self {
        Self {
            id,
            name: name.to_owned(),
            host: id.is_host(),
            you,
            media: MediaState::default(),
            signal: 3,
            rtt_ms: 30,
            tier: Tier::Auto,
            gain: 1.0,
            muted_local: false,
            hide_cam: false,
            mic_allowed: true,
            cam_allowed: true,
            cam_cap: None,
            cam_limit: CamLimit::Full,
            link: kinora_core::rt::LinkRates::default(),
            path: kinora_core::rt::LinkPath::Unknown,
            ring: 0.0,
        }
    }

    /// Short accessible description: name plus mic and camera state as text.
    #[cfg(test)]
    pub fn describe(&self) -> String {
        let mic = match (self.mic_allowed, self.media.mic) {
            (false, _) => "microphone disabled by the host",
            (_, MicState::Live) => "microphone on",
            (_, MicState::Muted) => "muted",
            (_, MicState::Off) => "microphone off",
        };
        let cam = match (self.cam_allowed, self.media.cam) {
            (false, _) => "camera disabled by the host",
            (_, CamState::On) => "camera on",
            (_, CamState::Off) => "camera off",
        };
        format!("{}, {mic}, {cam}", self.name)
    }
}

/// The three engines the UI drives. Fakes in tests and `KINORA_FAKE_ROOM`; otherwise idle
/// stand-ins until a room exists, then the real engines (`State::attach`).
pub struct Services {
    pub voice: Arc<dyn VoiceEngine>,
    pub camera: Arc<dyn CameraEngine>,
    pub room: Arc<dyn RoomControl>,
    sim: Option<Sim>,
    /// The real webcam engine (self view, budget); `None` with fakes.
    cam_engine: Option<Arc<CameraEngineImpl>>,
}

struct Sim {
    voice: Arc<FakeVoice>,
    camera: Arc<FakeCamera>,
}

impl Services {
    pub fn fake(me: ParticipantId, host: bool) -> Self {
        let voice = Arc::new(FakeVoice::new(me));
        let camera = Arc::new(FakeCamera::new(me));
        Self {
            voice: voice.clone(),
            camera: camera.clone(),
            room: Arc::new(FakeRoom::new(host)),
            sim: Some(Sim { voice, camera }),
            cam_engine: None,
        }
    }

    /// No room yet: device lists and the saved choices work, nothing is captured.
    pub fn idle(rt: &RtConfig) -> Self {
        let cam = Arc::new(CameraEngineImpl::new(kinora_capture::default_source()));
        Self {
            voice: Arc::new(live::IdleVoice::new(
                rt.mic_device.clone(),
                rt.speaker_device.clone(),
            )),
            camera: cam.clone(),
            room: Arc::new(live::IdleRoom),
            sim: None,
            cam_engine: Some(cam),
        }
    }
}

#[derive(Debug, Default, Clone)]
pub struct Devices {
    pub input: Vec<DeviceInfo>,
    pub output: Vec<DeviceInfo>,
    pub camera: Vec<DeviceInfo>,
}

/// Which side of the controls a request came from; used by toasts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TileAct {
    MuteLocal,
    HideCam,
    Spotlight,
    Reset,
    /// Host: cycle the camera cap for this person.
    LimitCam,
    DisableCam,
    DisableMic,
    Remove,
    /// Self: hide my own tile (still sending).
    HideSelf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Capture {
    Mic,
    Cam,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PolicyEdit {
    Lock(bool),
    AllowMic(bool),
    AllowCam(bool),
    MaxQuality(Tier),
    CamCap(Option<CamTier>),
    /// Guests may play, pause and seek (sent to guests as `RoomState::anyone_controls`).
    AnyoneControls(bool),
}

#[derive(Debug, Clone)]
pub enum Msg {
    Pump(Instant),
    Mic,
    Cam,
    /// The microphone or camera finished starting (it runs off the UI thread: the first start
    /// can wait on an operating system permission prompt).
    Started(Capture, Result<(), RtError>),
    Deafen,
    PttDown,
    PttUp,
    Mode(MicMode),
    Mirror(bool),
    /// Open or close the device popover.
    Devices,
    Pick(DeviceKind, Option<String>),
    /// Open or close the quality popover.
    QualityMenu,
    SetQuality(Tier),
    Tile(TileEvent),
    CloseTileMenu,
    TileAct(u8, TileAct),
    Gain(u8, f32),
    GainReset(u8),
    ToggleTiles,
    Arrange,
    Collapse,
    RowHover(Option<u8>),
    Settings(bool),
    Policy(PolicyEdit),
    PeerMic(u8),
    PeerCam(u8),
    Kick(u8),
    ViewerCap(u8, Tier),
    TestMic,
    /// First-run answer: `Some(true)` headphones, `Some(false)` speakers, `None` ask later.
    Headphones(Option<bool>),
}

pub struct State {
    /// Synthetic room (`KINORA_FAKE_ROOM`), debug builds only.
    pub fake: bool,
    pub svc: Services,
    pub parts: Vec<Participant>,
    /// One meter per guest connection, for the host's per-guest speeds.
    link_meters: std::collections::HashMap<u8, kinora_core::rt::LinkMeter>,
    pub tiles: TileSet,
    pub tiles_hidden: bool,
    /// Voice-only mode: every tile is an avatar chip.
    pub collapsed: bool,
    pub sel: Option<u8>,
    pub hover_tile: Option<u8>,
    pub tile_menu: Option<u8>,
    pub guides: Vec<Guide>,
    pub row_hover: Option<u8>,
    pub mic_mode: MicMode,
    pub ptt_held: bool,
    pub ptt_hint_until: Option<Instant>,
    pub deafened: bool,
    pub mirror: bool,
    pub hide_self: bool,
    pub level: f32,
    pub devices: Devices,
    pub mic_device: Option<String>,
    pub speaker_device: Option<String>,
    pub camera_device: Option<String>,
    /// The viewer's own movie quality choice and what Auto resolved to.
    pub quality: Tier,
    pub quality_active: Tier,
    /// Menu items from the guest ABR (tier, why it cannot be picked); empty until the host has
    /// advertised its capabilities.
    pub quality_options: Vec<(Tier, Option<String>)>,
    pub policy: RoomPolicy,
    /// The host lets guests control playback.
    pub anyone_controls: bool,
    pub settings_open: bool,
    pub test_mic: Option<Instant>,
    /// First-run headphones / speakers card is showing.
    pub prompt: bool,
    pub headphones: Option<bool>,
    /// Synthetic role; real rooms read it from the room phase.
    pub fake_host: bool,
    booted: bool,
    /// A microphone or camera start is running in the background.
    pub starting_mic: bool,
    pub starting_cam: bool,
    /// A camera pick stopped the camera; restart it on the new device in the background.
    pub restart_cam: bool,
    /// Width of a docked side panel; new tiles are placed beside it.
    pub reserved_right: f32,
    frames: HashMap<u8, (Arc<VideoFrame>, u64)>,
    frame_serial: u64,
    /// The real room (transport, voice, camera, decoder); `None` before joining and with fakes.
    pub live: Option<Live>,
    mic_test: Option<MicTest>,
    /// Hide-camera set last sent to the room.
    hidden_sent: Vec<ParticipantId>,
    last_frame: Option<Instant>,
    last_pump: Option<Instant>,
    t0: Instant,
}

impl std::fmt::Debug for State {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("rt::State")
            .field("fake", &self.fake)
            .field("participants", &self.parts.len())
            .finish_non_exhaustive()
    }
}

fn mode_of(name: &str) -> MicMode {
    match name {
        "open" => MicMode::OpenMic,
        "ptt" => MicMode::PushToTalk,
        _ => MicMode::VoiceActivation,
    }
}

pub fn mode_id(mode: MicMode) -> &'static str {
    match mode {
        MicMode::OpenMic => "open",
        MicMode::VoiceActivation => "voice",
        MicMode::PushToTalk => "ptt",
    }
}

pub fn mode_label(mode: MicMode) -> &'static str {
    match mode {
        MicMode::OpenMic => "Open mic",
        MicMode::VoiceActivation => "Voice activation",
        MicMode::PushToTalk => "Push to talk",
    }
}

/// The camera engine and device to start in the background.
pub type CamStart = (Arc<dyn CameraEngine>, Option<String>);

/// Where to allow a device in the operating system's own settings.
fn permission_hint(device: &str) -> String {
    let (os_path, label) = if cfg!(target_os = "macos") {
        (
            format!("Open System Settings > Privacy & Security > {device} and turn Kinora on."),
            "macOS",
        )
    } else if cfg!(target_os = "windows") {
        (
            format!(
                "Open Settings > Privacy & security > {device} and allow desktop apps to use it."
            ),
            "Windows",
        )
    } else {
        (
            format!(
                "Check your system's privacy settings, and that your user can use the {} (for a Flatpak or Snap, allow it in the app's permissions).",
                device.to_lowercase()
            ),
            "Linux",
        )
    };
    tracing::debug!(os = label, "permission hint");
    os_path
}

/// Toast for a microphone that could not start.
pub fn mic_error(error: RtError) -> String {
    match error {
        RtError::PermissionDenied => format!(
            "Microphone access was denied. {}",
            permission_hint("Microphone")
        ),
        RtError::NoDevice(_) => {
            "No microphone found. Plug one in or pick another from the mic menu.".to_owned()
        }
        other => format!("Could not start the microphone: {other}"),
    }
}

/// Toast for a camera that could not start.
pub fn cam_error(error: RtError) -> String {
    match error {
        RtError::PermissionDenied => {
            format!("Camera access was denied. {}", permission_hint("Camera"))
        }
        RtError::NoDevice(_) => {
            "No camera found. Plug one in or pick another from the camera menu.".to_owned()
        }
        other => format!("Could not start the camera: {other}"),
    }
}

fn start_camera(camera: Arc<dyn CameraEngine>, device: Option<String>) -> Task<Message> {
    Task::perform(bg::run(move || camera.start(device)), |r| {
        Message::Rt(Msg::Started(
            Capture::Cam,
            r.unwrap_or(Err(RtError::Closed)),
        ))
    })
}

pub fn tier_label(tier: Tier) -> &'static str {
    match tier {
        Tier::Auto => "Auto",
        Tier::Original => "Original",
        Tier::P1080 => "1080p",
        Tier::P720 => "720p",
        Tier::P480 => "480p",
        Tier::P360 => "360p",
    }
}

pub fn cam_tier_label(tier: Option<CamTier>) -> &'static str {
    match tier {
        None => "Auto",
        Some(CamTier::Low) => "Low",
        Some(CamTier::Standard) => "Standard",
        Some(CamTier::High) => "High",
    }
}

/// Projected host upload (kbps) for cameras: every camera is relayed to every other person.
/// `cap` limits guest cameras; the host's own camera is exempt.
pub fn projected_upload_kbps(people: usize, cams: &[bool], cap: Option<CamTier>) -> u32 {
    let tier = cap.unwrap_or_else(|| CamTier::auto_for_room_size(people).tier);
    let mut total = 0;
    for (i, on) in cams.iter().enumerate() {
        if !on {
            continue;
        }
        let per = if i == 0 {
            CamTier::auto_for_room_size(people).tier.wire_kbps()
        } else {
            tier.wire_kbps()
        };
        total += per * (people.saturating_sub(1)) as u32;
    }
    total
}

impl State {
    pub fn new(rt: &RtConfig) -> Self {
        Self::build(rt, false)
    }

    /// State on the fake services (unit tests).
    #[cfg(test)]
    pub fn new_fake(rt: &RtConfig) -> Self {
        Self::build(rt, true)
    }

    fn build(rt: &RtConfig, fake_services: bool) -> Self {
        let fake_n = Self::fake_count();
        let fake_services = fake_services || fake_n.is_some();
        let fake = fake_n.is_some();
        let fake_host = !std::env::var("KINORA_FAKE_ROLE").is_ok_and(|v| v == "guest");
        let me = if fake && !fake_host {
            ParticipantId(1)
        } else {
            ParticipantId::HOST
        };
        let svc = if fake_services {
            Services::fake(me, fake_host)
        } else {
            crate::voicehub::set_desired_device(rt.speaker_device.clone());
            Services::idle(rt)
        };
        let preset = Preset::from_id(&rt.tile_preset).unwrap_or_default();
        let mic_mode = mode_of(&rt.mic_mode);
        let mut state = Self {
            fake,
            svc,
            parts: vec![Participant::new(me, "You", true)],
            link_meters: Default::default(),
            tiles: TileSet::new(preset),
            tiles_hidden: false,
            collapsed: false,
            sel: None,
            hover_tile: None,
            tile_menu: None,
            guides: Vec::new(),
            row_hover: None,
            mic_mode,
            ptt_held: false,
            ptt_hint_until: None,
            deafened: false,
            mirror: rt.mirror_self,
            hide_self: false,
            level: 0.0,
            devices: Devices::default(),
            mic_device: rt.mic_device.clone(),
            speaker_device: rt.speaker_device.clone(),
            camera_device: rt.camera_device.clone(),
            quality: Tier::Auto,
            quality_active: Tier::P480,
            quality_options: Vec::new(),
            policy: RoomPolicy::default(),
            anyone_controls: false,
            settings_open: false,
            test_mic: None,
            prompt: false,
            headphones: rt.headphones,
            fake_host,
            booted: false,
            starting_mic: false,
            starting_cam: false,
            restart_cam: false,
            reserved_right: 0.0,
            frames: HashMap::new(),
            frame_serial: 0,
            live: None,
            mic_test: None,
            hidden_sent: Vec::new(),
            last_frame: None,
            last_pump: None,
            t0: Instant::now(),
        };
        state.parts[0].host = me.is_host();
        state.svc.voice.set_mic_mode(mic_mode);
        // Saved device choices are applied now; an id that no longer exists is ignored.
        let _ = state
            .svc
            .voice
            .select_device(DeviceKind::Input, rt.mic_device.clone());
        let _ = state
            .svc
            .voice
            .select_device(DeviceKind::Output, rt.speaker_device.clone());
        if let Some(n) = fake_n {
            state.populate_fake(n);
        }
        state
    }

    /// `KINORA_FAKE_ROOM=<n>`: how many synthetic guests to spawn (debug builds only).
    fn fake_count() -> Option<usize> {
        if !cfg!(debug_assertions) {
            return None;
        }
        std::env::var("KINORA_FAKE_ROOM")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .map(|n| n.clamp(1, tiles_max_remote()))
    }

    /// Fill the room with synthetic people. You are the host unless `KINORA_FAKE_ROLE=guest`.
    fn populate_fake(&mut self, remote: usize) {
        let me = self.parts[0].id;
        let mut parts = vec![self.parts[0].clone()];
        let mut next_id = 0u8;
        let mut k = 0usize;
        while parts.len() < remote + 1 {
            if ParticipantId(next_id) == me {
                next_id += 1;
                continue;
            }
            let id = ParticipantId(next_id);
            next_id += 1;
            let mut p = Participant::new(id, fakert::NAMES[1 + k % 7], false);
            p.media.mic = if k % 3 == 2 {
                MicState::Muted
            } else {
                MicState::Live
            };
            p.media.cam = if k % 4 == 2 {
                CamState::Off
            } else {
                CamState::On
            };
            p.signal = fakert::sim_signal(k);
            p.rtt_ms = 24 + (k as u32) * 13;
            p.tier = [Tier::Auto, Tier::P720, Tier::Auto, Tier::P480, Tier::P360][k % 5];
            parts.push(p);
            k += 1;
        }
        self.parts = parts;
        self.parts.sort_by_key(|p| p.id);
        // Everyone but the host starts with their camera on or off per the pattern above;
        // the viewer's own camera starts off until they turn it on.
        for p in &mut self.parts {
            if p.you {
                p.media = MediaState::default();
            }
        }
        self.quality_active = Tier::P480;
    }

    // ---- lookups -------------------------------------------------------------------------

    pub fn me(&self) -> &Participant {
        self.parts.iter().find(|p| p.you).unwrap_or(&self.parts[0])
    }

    pub(super) fn me_mut(&mut self) -> &mut Participant {
        let i = self.parts.iter().position(|p| p.you).unwrap_or(0);
        &mut self.parts[i]
    }

    pub fn part(&self, id: u8) -> Option<&Participant> {
        self.parts.iter().find(|p| p.id.0 == id)
    }

    fn part_mut(&mut self, id: u8) -> Option<&mut Participant> {
        self.parts.iter_mut().find(|p| p.id.0 == id)
    }

    pub fn mic(&self) -> MicState {
        self.me().media.mic
    }

    pub fn cam(&self) -> CamState {
        self.me().media.cam
    }

    /// Host powers: in a synthetic room the configured role, else decided by the caller.
    pub fn you_host(&self) -> bool {
        self.me().host
    }

    pub fn frame(&self, id: u8) -> Option<&(Arc<VideoFrame>, u64)> {
        self.frames.get(&id)
    }

    /// People whose camera shows as a tile, you first (the self view starts lowest).
    pub fn tile_ids(&self) -> Vec<u8> {
        if self.collapsed {
            return Vec::new();
        }
        let mut ids: Vec<u8> = Vec::new();
        for p in self.parts.iter().filter(|p| p.you) {
            if p.media.cam == CamState::On && !self.hide_self {
                ids.push(p.id.0);
            }
        }
        for p in self.parts.iter().filter(|p| !p.you) {
            if p.media.cam == CamState::On && p.cam_allowed && !p.hide_cam {
                ids.push(p.id.0);
            }
        }
        ids
    }

    /// People shown as avatar chips: camera off (or everyone in voice-only mode).
    pub fn chip_ids(&self) -> Vec<u8> {
        self.parts
            .iter()
            .filter(|p| {
                !p.you
                    && (self.collapsed
                        || p.media.cam == CamState::Off
                        || !p.cam_allowed
                        || p.hide_cam)
            })
            .map(|p| p.id.0)
            .collect()
    }

    pub fn sync_tiles(&mut self, area: Size) {
        let ids = self.tile_ids();
        let usable = Size::new((area.w - self.reserved_right).max(area.w * 0.4), area.h);
        self.tiles.sync_in(&ids, area, usable);
    }

    /// Anything on screen moves without input (simulated speakers, meters, camera frames).
    /// Needs the 30 Hz pump: tiles, rings or meters are moving.
    pub fn animating_fast(&self) -> bool {
        self.fake
            || self.test_mic.is_some()
            || self.cam() == CamState::On
            || self.mic() != MicState::Off
            || self.parts.iter().any(|p| p.media.speaking || p.ring > 0.0)
            || (self.live.is_some() && self.parts.iter().any(|p| p.media.cam == CamState::On))
    }

    // ---- microphone ----------------------------------------------------------------------

    fn check_mic_allowed(&self) -> Result<(), String> {
        if !self.you_host() && !self.policy.allow_mic {
            return Err("The host has turned microphones off.".into());
        }
        if !self.me().mic_allowed {
            return Err("The host has turned your microphone off.".into());
        }
        Ok(())
    }

    /// Toggle the mic, starting capture on this thread. `Err` is a toast. The app uses
    /// [`Self::begin_mic`] so a permission prompt cannot freeze the window.
    pub fn toggle_mic(&mut self) -> Result<(), String> {
        self.check_mic_allowed()?;
        let next = match self.mic() {
            MicState::Live => MicState::Muted,
            MicState::Muted => MicState::Live,
            MicState::Off => {
                self.svc.voice.start_capture().map_err(mic_error)?;
                MicState::Live
            }
        };
        self.set_mic_live(next);
        Ok(())
    }

    fn set_mic_live(&mut self, next: MicState) {
        self.svc.voice.set_mic_state(next);
        self.me_mut().media.mic = next;
        if next != MicState::Live {
            self.me_mut().media.speaking = false;
        }
    }

    /// Mute or unmute at once; or, when the mic is off, return the engine to start in the
    /// background (answer with [`Self::finish_mic`]).
    pub fn begin_mic(&mut self) -> Result<Option<Arc<dyn VoiceEngine>>, String> {
        self.check_mic_allowed()?;
        if self.mic() != MicState::Off {
            return self.toggle_mic().map(|()| None);
        }
        if self.starting_mic {
            return Ok(None);
        }
        self.starting_mic = true;
        Ok(Some(Arc::clone(&self.svc.voice)))
    }

    pub fn finish_mic(&mut self, started: Result<(), RtError>) -> Result<(), String> {
        self.starting_mic = false;
        started.map_err(mic_error)?;
        self.set_mic_live(MicState::Live);
        Ok(())
    }

    pub fn set_mode(&mut self, mode: MicMode, now: Instant) {
        self.mic_mode = mode;
        self.svc.voice.set_mic_mode(mode);
        self.ptt_hint_until = (mode == MicMode::PushToTalk).then_some(now + PTT_HINT);
        if mode != MicMode::PushToTalk {
            self.ptt_held = false;
            self.svc.voice.set_ptt_held(false);
        }
    }

    /// Push-to-talk pressed. `Err` is a toast.
    pub fn ptt(&mut self, down: bool) -> Result<(), String> {
        if self.mic_mode != MicMode::PushToTalk {
            return Ok(());
        }
        if down && self.mic() == MicState::Muted {
            return Err("Your microphone is muted. Unmute it to use push to talk.".into());
        }
        if down && self.mic() == MicState::Off {
            self.toggle_mic()?;
        }
        self.ptt_held = down;
        self.svc.voice.set_ptt_held(down);
        Ok(())
    }

    pub fn toggle_deafen(&mut self) {
        self.deafened = !self.deafened;
        self.svc.voice.set_deafened(self.deafened);
    }

    // ---- camera --------------------------------------------------------------------------

    fn check_cam_allowed(&self) -> Result<(), String> {
        if !self.you_host() && !self.policy.allow_cam {
            return Err("The host has turned cameras off.".into());
        }
        if !self.me().cam_allowed {
            return Err("The host has turned your camera off.".into());
        }
        Ok(())
    }

    /// Toggle the camera, starting it on this thread (tests, scripted runs). The app uses
    /// [`Self::begin_cam`].
    pub fn toggle_cam(&mut self) -> Result<(), String> {
        self.check_cam_allowed()?;
        if self.cam() == CamState::On {
            self.svc.camera.stop();
            self.me_mut().media.cam = CamState::Off;
            return Ok(());
        }
        self.svc
            .camera
            .start(self.camera_device.clone())
            .map_err(cam_error)?;
        self.finish_cam(Ok(()))
    }

    /// Turn the camera off at once; or return the engine and device to start in the background
    /// (answer with [`Self::finish_cam`]).
    pub fn begin_cam(&mut self) -> Result<Option<CamStart>, String> {
        self.check_cam_allowed()?;
        if self.cam() == CamState::On {
            return self.toggle_cam().map(|()| None);
        }
        if self.starting_cam {
            return Ok(None);
        }
        self.starting_cam = true;
        Ok(Some((
            Arc::clone(&self.svc.camera),
            self.camera_device.clone(),
        )))
    }

    pub fn finish_cam(&mut self, started: Result<(), RtError>) -> Result<(), String> {
        self.starting_cam = false;
        started.map_err(cam_error)?;
        self.me_mut().media.cam = CamState::On;
        self.hide_self = false;
        Ok(())
    }

    // ---- devices -------------------------------------------------------------------------

    pub fn refresh_devices(&mut self) {
        self.devices = Devices {
            input: self
                .svc
                .voice
                .list_devices(DeviceKind::Input)
                .unwrap_or_default(),
            output: self
                .svc
                .voice
                .list_devices(DeviceKind::Output)
                .unwrap_or_default(),
            camera: self.svc.camera.enumerate().unwrap_or_default(),
        };
    }

    /// Select a device (`None` = system default). Returns the toast on failure.
    pub fn pick(&mut self, kind: DeviceKind, id: Option<String>) -> Result<(), String> {
        match kind {
            DeviceKind::Input | DeviceKind::Output => self
                .svc
                .voice
                .select_device(kind, id.clone())
                .map_err(|e| format!("Could not switch device: {e}"))?,
            DeviceKind::Camera => {
                if self.cam() == CamState::On {
                    // The new device starts in the background (`restart_cam`).
                    self.svc.camera.stop();
                    self.me_mut().media.cam = CamState::Off;
                    self.restart_cam = true;
                }
            }
        }
        match kind {
            DeviceKind::Input => self.mic_device = id,
            DeviceKind::Output => {
                // The player opens its next output on it; voice follows the player's output.
                crate::voicehub::set_desired_device(id.clone());
                self.speaker_device = id;
            }
            DeviceKind::Camera => self.camera_device = id,
        }
        Ok(())
    }

    pub fn selected(&self, kind: DeviceKind) -> Option<&str> {
        match kind {
            DeviceKind::Input => self.mic_device.as_deref(),
            DeviceKind::Output => self.speaker_device.as_deref(),
            DeviceKind::Camera => self.camera_device.as_deref(),
        }
    }

    // ---- quality -------------------------------------------------------------------------

    /// Mirror the guest's ABR state into the chip. Returns the toast when Auto stepped down.
    pub fn apply_movie_state(
        &mut self,
        st: &kinora_together::rt::movie::QualityState,
    ) -> Option<String> {
        let before = self.quality_active;
        self.quality = st.choice;
        self.quality_active = st.current;
        self.quality_options = st
            .options
            .iter()
            .map(|o| (o.tier, o.disabled_reason.clone()))
            .collect();
        let stepped_down = st.choice == Tier::Auto && st.current < before && st.reason.is_some();
        let encoder_failed = st.current == Tier::Original
            && before.is_transcoded()
            && st
                .reason
                .is_some_and(|reason| reason.starts_with("Host encoder"));
        (stepped_down || encoder_failed).then(|| st.reason.unwrap_or_default().to_owned())
    }

    /// Choices in the quality chip: tiers not above the source and not above the host's cap.
    pub fn quality_choices(&self, source_height: u32) -> Vec<Tier> {
        if !self.quality_options.is_empty() {
            // The ladder's own list already starts with Auto.
            let mut out: Vec<Tier> = self.quality_options.iter().map(|(t, _)| *t).collect();
            if !out.contains(&Tier::Auto) {
                out.insert(0, Tier::Auto);
            }
            return out;
        }
        let mut out = vec![Tier::Auto];
        out.extend(Tier::available(
            source_height,
            self.policy.max_guest_quality,
        ));
        out
    }

    /// The chip label: "Auto · 480p" or the chosen tier.
    pub fn quality_label(&self) -> String {
        match self.quality {
            Tier::Auto => format!("Auto · {}", tier_label(self.quality_active)),
            t => tier_label(t).to_owned(),
        }
    }

    pub fn quality_label_auto(&self) -> String {
        format!("Auto · {}", tier_label(self.quality_active))
    }

    pub fn set_quality(&mut self, tier: Tier) {
        let clamped = self.policy.clamp_viewer_choice(tier);
        self.quality = clamped;
        if clamped != Tier::Auto {
            self.quality_active = clamped;
        }
        let _ = self.svc.room.set_my_quality(clamped);
    }

    /// Auto stepped down because the buffer ran low. Returns the toast.
    // Only the debug scenarios and tests step down by hand; the real ladder reports its own state.
    #[cfg_attr(not(any(debug_assertions, test)), allow(dead_code))]
    pub fn auto_step_down(&mut self, source_height: u32) -> Option<String> {
        if self.quality != Tier::Auto {
            return None;
        }
        let avail = Tier::available(source_height, self.policy.max_guest_quality);
        let next = self.quality_active.step_down(&avail)?;
        self.quality_active = next;
        Some("Lower quality to keep playing smoothly".into())
    }

    // ---- host policy ---------------------------------------------------------------------

    pub fn edit_policy(&mut self, edit: PolicyEdit) -> Result<(), String> {
        if !self.you_host() {
            return Err("Only the host can change the room.".into());
        }
        if let PolicyEdit::AnyoneControls(allow) = edit {
            // Not part of `RoomPolicy` on the wire: it lives in the room state beside it.
            if let Some(live) = &self.live {
                live.room
                    .set_anyone_controls(allow)
                    .map_err(|e| format!("Could not apply: {e}"))?;
            }
            self.anyone_controls = allow;
            return Ok(());
        }
        let mut policy = self.policy;
        match edit {
            PolicyEdit::Lock(v) => policy.locked = v,
            PolicyEdit::AllowMic(v) => policy.allow_mic = v,
            PolicyEdit::AllowCam(v) => policy.allow_cam = v,
            PolicyEdit::MaxQuality(t) => policy.max_guest_quality = t,
            PolicyEdit::CamCap(c) => policy.guest_cam_cap = c,
            PolicyEdit::AnyoneControls(_) => unreachable!("handled above"),
        }
        self.svc
            .room
            .set_policy(policy)
            .map_err(|e| format!("Could not apply: {e}"))?;
        self.apply_policy(policy);
        Ok(())
    }

    /// Apply a policy (from the host's own edit, or from the host over the wire).
    pub fn apply_policy(&mut self, policy: RoomPolicy) {
        self.policy = policy;
        let you_host = self.you_host();
        for p in &mut self.parts {
            if p.host {
                continue;
            }
            if !policy.allow_mic && p.media.mic == MicState::Live {
                p.media.mic = MicState::Muted;
                p.media.speaking = false;
            }
            if !policy.allow_cam && p.media.cam == CamState::On && !p.you {
                p.media.cam = CamState::Off;
            }
            p.tier = policy.clamp_viewer_choice(p.tier);
        }
        if !you_host {
            if !policy.allow_mic && self.mic() == MicState::Live {
                self.svc.voice.set_mic_state(MicState::Muted);
            }
            if !policy.allow_cam && self.cam() == CamState::On {
                self.svc.camera.stop();
                self.me_mut().media.cam = CamState::Off;
            }
            if self.quality != Tier::Auto {
                let q = policy.clamp_viewer_choice(self.quality);
                self.quality = q;
                self.quality_active = q;
            }
        }
        if policy.max_guest_quality < self.quality_active && self.quality_active != Tier::Auto {
            self.quality_active = policy.clamp_viewer_choice(self.quality_active);
        }
    }

    fn peer_policy(&mut self, id: u8, f: impl FnOnce(&mut Participant)) -> Result<(), String> {
        if !self.you_host() {
            return Err("Only the host can change the room.".into());
        }
        let Some(p) = self.part_mut(id) else {
            return Ok(());
        };
        f(p);
        let policy = PeerPolicy {
            id: p.id,
            allow_mic: p.mic_allowed,
            allow_cam: p.cam_allowed,
            cam_cap: p.cam_cap,
        };
        if !p.mic_allowed && p.media.mic == MicState::Live {
            p.media.mic = MicState::Muted;
            p.media.speaking = false;
        }
        if !p.cam_allowed {
            p.media.cam = CamState::Off;
        }
        self.svc
            .room
            .set_peer_policy(policy)
            .map_err(|e| format!("Could not apply: {e}"))
    }

    pub fn toggle_peer_mic(&mut self, id: u8) -> Result<(), String> {
        self.peer_policy(id, |p| p.mic_allowed = !p.mic_allowed)
    }

    pub fn toggle_peer_cam(&mut self, id: u8) -> Result<(), String> {
        self.peer_policy(id, |p| p.cam_allowed = !p.cam_allowed)
    }

    pub fn cycle_peer_cam_cap(&mut self, id: u8) -> Result<(), String> {
        self.peer_policy(id, |p| {
            p.cam_cap = match p.cam_cap {
                None => Some(CamTier::Low),
                Some(CamTier::Low) => Some(CamTier::Standard),
                Some(CamTier::Standard) => Some(CamTier::High),
                Some(CamTier::High) => None,
            }
        })
    }

    pub fn kick(&mut self, id: u8) -> Result<String, String> {
        if !self.you_host() {
            return Err("Only the host can remove people.".into());
        }
        let name = self.part(id).map(|p| p.name.clone()).unwrap_or_default();
        self.svc
            .room
            .kick(ParticipantId(id))
            .map_err(|e| format!("Could not remove {name}: {e}"))?;
        self.parts.retain(|p| p.id.0 != id);
        self.frames.remove(&id);
        if self.sel == Some(id) {
            self.sel = None;
        }
        if self.tile_menu == Some(id) {
            self.tile_menu = None;
        }
        Ok(format!("{name} was removed from the room."))
    }

    pub fn set_viewer_cap(&mut self, id: u8, cap: Tier) -> Result<(), String> {
        if !self.you_host() {
            return Err("Only the host can change the room.".into());
        }
        self.svc
            .room
            .set_viewer_quality_cap(ParticipantId(id), cap)
            .map_err(|e| format!("Could not apply: {e}"))?;
        if let Some(p) = self.part_mut(id) {
            p.tier = if cap < p.tier || p.tier == Tier::Auto {
                cap.min(Tier::Original)
            } else {
                p.tier
            };
        }
        Ok(())
    }

    // ---- per-person (local) --------------------------------------------------------------

    pub fn set_gain(&mut self, id: u8, gain: f32) {
        let gain = gain.clamp(0.0, kinora_core::rt::consts::MAX_PARTICIPANT_GAIN);
        if let Some(p) = self.part_mut(id) {
            p.gain = gain;
            let eff = if p.muted_local { 0.0 } else { gain };
            let pid = p.id;
            self.svc.voice.set_participant_gain(pid, eff);
        }
    }

    pub fn toggle_mute_local(&mut self, id: u8) {
        if let Some(p) = self.part_mut(id) {
            p.muted_local = !p.muted_local;
            let (pid, eff) = (p.id, if p.muted_local { 0.0 } else { p.gain });
            self.svc.voice.set_participant_gain(pid, eff);
        }
    }

    /// Hide a person's camera for me only (unsubscribes their video).
    pub fn toggle_hide_cam(&mut self, id: u8) {
        if let Some(p) = self.part_mut(id) {
            p.hide_cam = !p.hide_cam;
        }
        if !self.part(id).is_some_and(|p| p.hide_cam) {
            return;
        }
        self.frames.remove(&id);
    }

    // ---- tile events ---------------------------------------------------------------------

    pub fn tile_event(&mut self, event: TileEvent) {
        match event {
            TileEvent::Focus(id) => {
                self.tiles.raise(id);
                self.sel = Some(id);
                self.tile_menu = None;
            }
            TileEvent::Move {
                id,
                rect,
                area,
                alt,
            } => {
                let r = tiles::clamp(rect, area);
                let others: Vec<Rect> = self
                    .tiles
                    .rects(area)
                    .into_iter()
                    .filter(|(o, _)| *o != id)
                    .map(|(_, r)| r)
                    .collect();
                let snapped = tiles::snap(r, area, &others, alt);
                self.tiles.set_rect(id, snapped.rect, area);
                self.guides = snapped.guides;
            }
            TileEvent::Resize { id, rect, area } => {
                self.tiles.set_rect(id, rect, area);
                self.guides.clear();
            }
            TileEvent::Release(_) => self.guides.clear(),
            TileEvent::Menu(id) => {
                self.tiles.raise(id);
                self.sel = Some(id);
                self.tile_menu = if self.tile_menu == Some(id) {
                    None
                } else {
                    Some(id)
                };
            }
            TileEvent::Spotlight(id) => {
                // Needs the area; the glue passes it through `spotlight`.
                self.sel = Some(id);
            }
            TileEvent::Hover(id) => self.hover_tile = id,
        }
    }

    // ---- simulation and pumping ----------------------------------------------------------

    /// Seconds since the state was created (drives the simulations).
    pub fn clock(&self, now: Instant) -> f32 {
        now.saturating_duration_since(self.t0).as_secs_f32()
    }

    /// Advance engines and simulations. Returns toasts to show.
    pub fn pump(&mut self, now: Instant) -> Vec<String> {
        let mut toasts = Vec::new();
        let t = self.clock(now);
        let dt = self
            .last_pump
            .map_or(0.033, |l| now.saturating_duration_since(l).as_secs_f32())
            .clamp(0.0, 0.25);
        self.last_pump = Some(now);

        if let Some(sim) = &self.svc.sim {
            sim.voice.pump(t);
            sim.camera.pump((t * 1_000_000.0) as i64);
        }
        let events: Vec<VoiceEvent> = self.svc.voice.events().try_iter().collect();
        let me = self.me().id;
        for event in events {
            match event {
                VoiceEvent::Speaking {
                    participant,
                    speaking,
                } => {
                    if let Some(p) = self.parts.iter_mut().find(|p| p.id == participant) {
                        p.media.speaking = speaking;
                    }
                }
                VoiceEvent::InputLevel(level) => {
                    // Fast attack, slow release, like a real meter.
                    self.level = if level > self.level {
                        level
                    } else {
                        self.level * 0.85 + level * 0.15
                    };
                }
                VoiceEvent::DeviceLost { kind } => {
                    match kind {
                        DeviceKind::Input => self.mic_device = None,
                        DeviceKind::Output => self.speaker_device = None,
                        DeviceKind::Camera => self.camera_device = None,
                    }
                    toasts.push(
                        match kind {
                            DeviceKind::Input => {
                                "Microphone disconnected. Using the system default."
                            }
                            DeviceKind::Output => {
                                "Speakers disconnected. Using the system default."
                            }
                            DeviceKind::Camera => "Camera disconnected. Using the system default.",
                        }
                        .to_owned(),
                    );
                }
                VoiceEvent::Error(e) => toasts.push(e),
            }
        }
        if self.mic() == MicState::Off && self.test_mic.is_none() {
            self.level *= 0.8;
            if self.level < 0.01 {
                self.level = 0.0;
            }
        }
        let cam_events: Vec<CameraEvent> = self.svc.camera.events().try_iter().collect();
        for event in cam_events {
            match event {
                CameraEvent::PermissionDenied => {
                    self.me_mut().media.cam = CamState::Off;
                    toasts.push(
                        "Camera access was denied. Allow Kinora in your system privacy settings."
                            .to_owned(),
                    );
                }
                CameraEvent::DeviceLost => {
                    self.me_mut().media.cam = CamState::Off;
                    toasts.push("Your camera was disconnected.".to_owned());
                }
                CameraEvent::Error(e) => toasts.push(e),
                CameraEvent::Started | CameraEvent::Stopped => {}
            }
        }
        // Frames drain: nothing sends them in the fake.
        if self.fake {
            while self.svc.camera.frames().try_recv().is_ok() {}
        }
        if self.live.is_some() {
            toasts.extend(self.pump_live());
        }
        if let Some(test) = &self.mic_test {
            for event in test.events().try_iter() {
                if let VoiceEvent::InputLevel(level) = event {
                    self.level = if level > self.level {
                        level
                    } else {
                        self.level * 0.85 + level * 0.15
                    };
                }
            }
        }

        if self.fake {
            let mut k = 0;
            for p in self.parts.iter_mut().filter(|p| !p.you) {
                k += 1;
                p.media.speaking =
                    p.media.mic == MicState::Live && p.mic_allowed && fakert::sim_speaking(k, t);
            }
        }
        let step = dt / RING_FADE;
        for p in &mut self.parts {
            let target = if p.media.speaking { 1.0 } else { 0.0 };
            p.ring = if p.ring < target {
                (p.ring + step).min(target)
            } else {
                (p.ring - step).max(target)
            };
        }
        let _ = me;

        if self.test_mic.is_some_and(|until| now >= until) {
            self.test_mic = None;
            self.mic_test = None;
            if self.mic() == MicState::Off {
                self.svc.voice.stop_capture();
            }
            toasts.push("Mic test finished.".to_owned());
        }

        // Camera tiles: regenerate the test patterns at 15 fps, only while they are on screen.
        let due = self
            .last_frame
            .is_none_or(|l| now.saturating_duration_since(l) >= FRAME_EVERY);
        if due && !self.tiles_hidden && self.fake {
            self.last_frame = Some(now);
            self.frame_serial += 1;
            let serial = self.frame_serial;
            let ids = self.tile_ids();
            self.frames.retain(|id, _| ids.contains(id));
            for id in ids {
                let frame = fakert::pattern_frame(id, t, serial);
                self.frames.insert(id, (Arc::new(frame), serial));
            }
        }
        toasts
    }

    pub fn start_test_mic(&mut self, now: Instant) -> Result<(), String> {
        if self.test_mic.is_some() {
            self.test_mic = None;
            self.mic_test = None;
            if self.mic() == MicState::Off {
                self.svc.voice.stop_capture();
                self.level = 0.0;
            }
            return Ok(());
        }
        if self.svc.sim.is_none() {
            // The real thing: hear yourself on the chosen devices (no echo cancellation), with a
            // meter. It has its own streams, so it works outside a room and never touches the room.
            let test = MicTest::start(
                live::mic_backend(),
                self.mic_device.clone(),
                Arc::new(CpalOutputBackend),
                self.speaker_device.clone(),
                TEST_MIC,
            )
            .map_err(|e| match e {
                RtError::PermissionDenied => {
                    "Microphone access was denied. Allow Kinora in your system privacy settings."
                        .to_owned()
                }
                RtError::NoDevice(_) => "No microphone found.".to_owned(),
                other => format!("Could not start the microphone: {other}"),
            })?;
            self.mic_test = Some(test);
        } else if self.mic() == MicState::Off {
            self.svc
                .voice
                .start_capture()
                .map_err(|e| format!("Could not start the microphone: {e}"))?;
            // Capture is open for the test only; the mic stays "off" for the room.
            self.svc.voice.set_mic_state(MicState::Muted);
        }
        self.test_mic = Some(now + TEST_MIC);
        Ok(())
    }

    // ---- the real room -------------------------------------------------------------------

    /// A room is up: start the engines on it. False when this is not a v2 room (older host) or
    /// the build has no real engines.
    pub fn attach(&mut self, room: Room, host: bool) -> bool {
        let Some(me) = room
            .participant_id()
            .or(host.then_some(ParticipantId::HOST))
        else {
            return false;
        };
        let Some(camera) = self.svc.cam_engine.clone() else {
            return false;
        };
        let live = Live::new(room.clone(), me, host, camera);
        self.svc.room = Arc::new(room);
        let snapshot = live.current();
        self.live = Some(live);
        self.parts = vec![Participant::new(me, "You", true)];
        self.parts[0].host = me.is_host();
        self.sync_roster(&snapshot);
        true
    }

    /// The room ended: stop everything and go back to the idle services.
    pub fn detach(&mut self, rt: &RtConfig) {
        if self.live.take().is_none() {
            return;
        }
        self.svc.camera.stop();
        self.svc.voice = Arc::new(live::IdleVoice::new(
            self.mic_device.clone().or(rt.mic_device.clone()),
            self.speaker_device.clone(),
        ));
        self.svc.room = Arc::new(live::IdleRoom);
        self.parts = vec![Participant::new(ParticipantId::HOST, "You", true)];
        self.frames.clear();
        self.hidden_sent.clear();
        self.level = 0.0;
        self.sel = None;
        self.tile_menu = None;
        self.policy = RoomPolicy::default();
        self.anyone_controls = false;
    }

    /// Rebuild the roster from the room's snapshot, keeping my local choices per person.
    pub fn sync_roster(&mut self, snap: &RoomSnapshot) -> Vec<String> {
        let Some(me) = self.live.as_ref().map(|l| l.me) else {
            return Vec::new();
        };
        let old = std::mem::take(&mut self.parts);
        let download = snap
            .participants
            .iter()
            .find(|p| p.id == me)
            .map_or(CamLimit::Full, |p| p.route_quality.cam_limit);
        let mut parts = Vec::with_capacity(snap.participants.len());
        for p in &snap.participants {
            let prev = old.iter().find(|o| o.id == p.id);
            let you = p.id == me;
            let guest;
            let name = if you {
                "You"
            } else if p.profile.name.is_empty() {
                // Never a raw network id: the room-local number is stable for the session.
                guest = format!("Guest {}", p.id.0);
                guest.as_str()
            } else {
                p.profile.name.as_str()
            };
            let mut part = Participant::new(p.id, name, you);
            part.host = p.id.is_host();
            part.signal = live::quality_of_route(p.route_quality.rtt_ms, p.route_quality.loss);
            part.rtt_ms = p.route_quality.rtt_ms;
            part.path = p.route_quality.path;
            if !you && !p.id.is_host() {
                part.link = self
                    .link_meters
                    .entry(p.id.0)
                    .or_default()
                    .observe(std::time::Instant::now(), &p.route_quality);
            }
            part.tier = p.quality.choice;
            part.mic_allowed = p.policy.is_none_or(|x| x.allow_mic);
            part.cam_allowed = p.policy.is_none_or(|x| x.allow_cam);
            part.cam_cap = p.policy.and_then(|x| x.cam_cap);
            part.cam_limit = p.route_quality.cam_send_limit;
            if !you {
                part.cam_limit = part.cam_limit.min(download);
            }
            let normal_tier = if part.host {
                CamTier::High
            } else {
                snap.state
                    .cam_budget
                    .tier
                    .min(part.cam_cap.unwrap_or(CamTier::High))
            };
            if part.cam_limit.allows(normal_tier) {
                part.cam_limit = CamLimit::Full;
            }
            if !you && prev.is_some_and(|old| old.cam_limit != part.cam_limit) {
                self.frames.remove(&p.id.0);
            }
            part.media = p.media;
            if let Some(prev) = prev {
                part.gain = prev.gain;
                part.muted_local = prev.muted_local;
                part.hide_cam = prev.hide_cam;
                part.ring = prev.ring;
                part.media.speaking = prev.media.speaking;
                if you {
                    // My own devices are authoritative for my state.
                    part.media = prev.media;
                }
            } else if you {
                part.media = MediaState::default();
            }
            parts.push(part);
        }
        if !parts.iter().any(|p| p.you) {
            // Not in the roster yet (just joined): keep a placeholder for myself.
            let mut mine = Participant::new(me, "You", true);
            mine.host = me.is_host();
            if let Some(prev) = old.iter().find(|o| o.you) {
                mine.media = prev.media;
            }
            parts.push(mine);
        }
        parts.sort_by_key(|p| p.id);
        for gone in old.iter().filter(|o| !parts.iter().any(|p| p.id == o.id)) {
            self.frames.remove(&gone.id.0);
            if let Some(live) = &self.live {
                live.forget_peer(gone.id);
            }
            if self.sel == Some(gone.id.0) {
                self.sel = None;
            }
            if self.tile_menu == Some(gone.id.0) {
                self.tile_menu = None;
            }
        }
        self.parts = parts;
        self.policy = snap.state.policy;
        self.anyone_controls = snap.state.anyone_controls;
        self.enforce_local_policy()
    }

    /// What the host's policy means for my own mic and camera: they stop at once.
    fn enforce_local_policy(&mut self) -> Vec<String> {
        let mut toasts = Vec::new();
        if self.you_host() {
            return toasts;
        }
        let (mic_ok, cam_ok) = (
            self.policy.allow_mic && self.me().mic_allowed,
            self.policy.allow_cam && self.me().cam_allowed,
        );
        if !mic_ok && self.mic() == MicState::Live {
            self.svc.voice.set_mic_state(MicState::Muted);
            let me = self.me_mut();
            me.media.mic = MicState::Muted;
            me.media.speaking = false;
            toasts.push("The host turned your microphone off.".to_owned());
        }
        if !cam_ok && self.cam() == CamState::On {
            self.svc.camera.stop();
            self.me_mut().media.cam = CamState::Off;
            let id = self.me().id.0;
            self.frames.remove(&id);
            toasts.push("The host turned your camera off.".to_owned());
        }
        toasts
    }

    /// One tick of the real room: roster, decoded frames, self view, voice install, my media.
    fn pump_live(&mut self) -> Vec<String> {
        let mut toasts = Vec::new();
        let Some(live) = self.live.as_mut() else {
            return toasts;
        };
        let snapshot = live.changed();
        let frames = live.drain_frames();
        let due = live.voice_due();
        let _ = due;
        if let Some(snap) = snapshot {
            toasts.extend(self.sync_roster(&snap));
        }
        let visible = self.tile_ids();
        for f in frames {
            // Frames of people whose tile is not on screen are dropped (hidden, off, left).
            if visible.contains(&f.sender.0)
                && self
                    .parts
                    .iter()
                    .any(|p| p.id == f.sender && p.cam_limit != CamLimit::Paused)
            {
                self.frame_serial += 1;
                self.frames.insert(f.sender.0, (f.frame, self.frame_serial));
            }
        }
        if self.cam() == CamState::On
            && let Some(engine) = self.svc.cam_engine.clone()
            && let Some(frame) = engine.preview().try_iter().last()
        {
            self.frame_serial += 1;
            let id = self.me().id.0;
            let t = self.clock(Instant::now());
            self.frames.insert(
                id,
                (
                    Arc::new(live::i420_to_frame(&frame, (t * 1_000_000.0) as i64)),
                    self.frame_serial,
                ),
            );
        }
        let ids = self.tile_ids();
        self.frames.retain(|id, _| ids.contains(id));
        // Cameras I hid are unsubscribed (their video is not even sent to me).
        let hidden: Vec<ParticipantId> = self
            .parts
            .iter()
            .filter(|p| !p.you && p.hide_cam)
            .map(|p| p.id)
            .collect();
        let media = MediaState {
            mic: self.mic(),
            cam: self.cam(),
            speaking: false,
        };
        let (input, output) = (self.mic_device.clone(), self.speaker_device.clone());
        let mut install = None;
        if let Some(live) = self.live.as_mut() {
            live.subscribe_cameras(&hidden);
            if let Some(err) = live.advertise(media) {
                tracing::debug!(%err, "room refused my media state");
            }
            if live.voice_due() {
                install = Some(live.install_voice(input, output));
            }
        }
        match install {
            Some(Ok(voice)) => {
                tracing::info!("voice engine installed on the player output");
                if self.svc.voice.events().same_channel(&voice.events()) {
                    // Already installed: the output moved to the player's new device.
                } else {
                    let voice: Arc<dyn VoiceEngine> = voice;
                    voice.set_mic_mode(self.mic_mode);
                    voice.set_deafened(self.deafened);
                    for p in self.parts.iter().filter(|p| !p.you) {
                        let eff = if p.muted_local { 0.0 } else { p.gain };
                        if (eff - 1.0).abs() > f32::EPSILON {
                            voice.set_participant_gain(p.id, eff);
                        }
                    }
                    self.svc.voice = voice;
                }
            }
            Some(Err(e)) => {
                tracing::warn!(error = %e, "voice engine failed to start");
                toasts.push(format!("Voice is unavailable. {e}"));
            }
            None => {}
        }
        let _ = &self.hidden_sent;
        toasts
    }
}

/// Synthetic guests at most (8 people in the room including you).
fn tiles_max_remote() -> usize {
    kinora_core::rt::consts::MAX_PARTICIPANTS - 1
}

// ---- App glue ----------------------------------------------------------------------------

impl App {
    /// A room is on screen: hosting or in one as a guest.
    pub fn rt_live(&self) -> bool {
        self.tg.room.hosting() || self.tg.room.guest()
    }

    /// Whole app content area, the space tiles float in.
    pub fn rt_area(&self) -> Size {
        Size::new(self.win_size.width, self.win_size.height)
    }

    /// Tiles show in the player (not Home, Photos or Settings) and not in Mini.
    pub fn rt_tiles_visible(&self) -> bool {
        self.rt_live()
            && self.view == View::Player
            && !self.settings_open
            && !(self.frameless() && !self.fullscreen && !self.maximized)
            && !self.rt.tiles_hidden
    }

    /// The synthetic room starts once media is open (opening a file inside a room is refused).
    fn rt_boot(&mut self) {
        if !self.rt.fake || self.rt.booted || self.view != View::Player {
            return;
        }
        self.rt.booted = true;
        let guest = !self.rt.fake_host;
        if guest {
            self.tg
                .room
                .joined("Afterimage.mp4".into(), false, "host".into());
            self.tg.room.in_sync = true;
            self.tg.room.quality = Some(crate::room::Quality {
                direct: Some(true),
                path: kinora_core::rt::LinkPath::Direct,
                rtt_ms: Some(34),
                buffered_bytes: 14 * 1_048_576,
                link: kinora_core::rt::LinkRates {
                    up_bps: 410_000,
                    down_bps: 3_200_000,
                    loss: 0.01,
                },
            });
        } else {
            self.tg
                .room
                .started("kinora://fake-room".into(), "Afterimage.mp4".into());
        }
        #[cfg(debug_assertions)]
        self.tg.debug_fake_room(self.rt.fake_host);
        self.together_open = true;
        self.rt.reserved_right = if self.win_size.width - 320.0 >= 480.0 {
            320.0
        } else {
            0.0
        };
        let area = self.rt_area();
        self.rt.sync_tiles(area);
    }

    pub(super) fn rt_toast(&mut self, text: impl Into<String>) {
        self.toast = Some((text.into(), Instant::now()));
    }

    fn rt_try(&mut self, result: Result<(), String>) {
        if let Err(e) = result {
            self.rt_toast(e);
        }
    }

    #[cfg_attr(not(any(debug_assertions, test)), allow(dead_code))]
    fn source_height(&self) -> u32 {
        self.frame_size.map_or(1080, |(_, h)| h)
    }

    /// Show the first-run headphones card when the mic goes on for the first time.
    fn rt_first_run(&mut self) {
        if self.rt.headphones.is_none() && self.rt.mic() != MicState::Off {
            self.rt.prompt = true;
        }
    }

    pub(super) fn update_rt(&mut self, msg: Msg) -> Task<Message> {
        let now = Instant::now();
        let area = self.rt_area();
        match msg {
            Msg::Pump(at) => {
                #[cfg(debug_assertions)]
                self.debug_show();
                let toasts = self.rt.pump(at);
                if let Some(t) = toasts.into_iter().next() {
                    self.rt_toast(t);
                }
            }
            Msg::Mic => match self.rt.begin_mic() {
                Ok(Some(voice)) => {
                    return Task::perform(bg::run(move || voice.start_capture()), |r| {
                        Message::Rt(Msg::Started(
                            Capture::Mic,
                            r.unwrap_or(Err(RtError::Closed)),
                        ))
                    });
                }
                Ok(None) => self.rt_first_run(),
                Err(e) => self.rt_toast(e),
            },
            Msg::Cam => match self.rt.begin_cam() {
                Ok(Some((camera, device))) => return start_camera(camera, device),
                Ok(None) => self.rt.sync_tiles(area),
                Err(e) => self.rt_toast(e),
            },
            Msg::Started(Capture::Mic, result) => {
                let r = self.rt.finish_mic(result);
                self.rt_try(r);
                self.rt_first_run();
            }
            Msg::Started(Capture::Cam, result) => {
                let r = self.rt.finish_cam(result);
                self.rt_try(r);
                self.rt.sync_tiles(area);
            }
            Msg::Deafen => {
                self.rt.toggle_deafen();
                let text = if self.rt.deafened {
                    "Everyone is muted for you."
                } else {
                    "You can hear everyone again."
                };
                self.rt_toast(text);
            }
            Msg::PttDown => {
                let r = self.rt.ptt(true);
                self.rt_try(r);
            }
            Msg::PttUp => {
                let _ = self.rt.ptt(false);
            }
            Msg::Mode(mode) => {
                self.rt.set_mode(mode, now);
                self.cfg.rt.mic_mode = mode_id(mode).into();
                return self.save_config();
            }
            Msg::Mirror(on) => {
                self.rt.mirror = on;
                self.cfg.rt.mirror_self = on;
                return self.save_config();
            }
            Msg::Devices => {
                self.menu = if self.menu == Menu::Devices {
                    Menu::None
                } else {
                    self.rt.refresh_devices();
                    Menu::Devices
                };
            }
            Msg::Pick(kind, id) => {
                let r = self.rt.pick(kind, id.clone());
                let mut restart = None;
                if r.is_ok() {
                    match kind {
                        DeviceKind::Input => self.cfg.rt.mic_device = id,
                        DeviceKind::Output => {
                            self.cfg.rt.speaker_device = id;
                            // The movie's own output moves now; voice follows it.
                            self.engine.reopen_audio();
                        }
                        DeviceKind::Camera => {
                            self.cfg.rt.camera_device = id;
                            if std::mem::take(&mut self.rt.restart_cam) {
                                restart = self.rt.begin_cam().ok().flatten();
                            }
                        }
                    }
                    self.rt_try(r);
                    let save = self.save_config();
                    return match restart {
                        Some((camera, device)) => Task::batch([save, start_camera(camera, device)]),
                        None => save,
                    };
                }
                self.rt_try(r);
            }
            Msg::QualityMenu => {
                self.menu = if self.menu == Menu::Quality {
                    Menu::None
                } else {
                    Menu::Quality
                };
            }
            Msg::SetQuality(tier) => {
                self.rt.set_quality(tier);
                if let Some(movie) = self.guest_movie() {
                    let _ = movie.set_choice(tier);
                }
                self.menu = Menu::None;
            }
            Msg::Tile(TileEvent::Spotlight(id)) => {
                self.rt.sel = Some(id);
                self.rt.tiles.toggle_spotlight(id, area);
            }
            Msg::Tile(event) => self.rt.tile_event(event),
            Msg::CloseTileMenu => self.rt.tile_menu = None,
            Msg::TileAct(id, act) => return self.rt_tile_act(id, act),
            Msg::Gain(id, g) => self.rt.set_gain(id, g),
            Msg::GainReset(id) => self.rt.set_gain(id, 1.0),
            Msg::ToggleTiles => {
                self.rt.tiles_hidden = !self.rt.tiles_hidden;
                let text = if self.rt.tiles_hidden {
                    "Video tiles hidden. Press H to show them."
                } else {
                    "Video tiles shown."
                };
                self.rt_toast(text);
            }
            Msg::Arrange => {
                self.rt.sync_tiles(area);
                let next = if self.rt.tiles.is_empty() {
                    self.rt.tiles.preset
                } else {
                    self.rt.tiles.preset.next()
                };
                let usable = Size::new((area.w - self.rt.reserved_right).max(area.w * 0.4), area.h);
                self.rt.tiles.arrange_in(Some(next), area, usable);
                self.rt.tiles_hidden = false;
                self.cfg.rt.tile_preset = next.id().into();
                self.rt_toast(format!("Tiles: {}", next.label()));
                return self.save_config();
            }
            Msg::Collapse => {
                self.rt.collapsed = !self.rt.collapsed;
                self.rt.tile_menu = None;
                self.rt.sync_tiles(area);
            }
            Msg::RowHover(id) => self.rt.row_hover = id,
            Msg::Settings(open) => self.rt.settings_open = open,
            Msg::Policy(edit) => {
                let r = self.rt.edit_policy(edit);
                self.rt_try(r);
                self.rt.sync_tiles(area);
            }
            Msg::PeerMic(id) => {
                let r = self.rt.toggle_peer_mic(id);
                self.rt_try(r);
            }
            Msg::PeerCam(id) => {
                let r = self.rt.toggle_peer_cam(id);
                self.rt_try(r);
                self.rt.sync_tiles(area);
            }
            Msg::Kick(id) => match self.rt.kick(id) {
                Ok(text) => {
                    self.rt.sync_tiles(area);
                    self.rt_toast(text);
                }
                Err(e) => self.rt_toast(e),
            },
            Msg::ViewerCap(id, cap) => {
                let r = self.rt.set_viewer_cap(id, cap);
                self.rt_try(r);
            }
            Msg::TestMic => {
                let r = self.rt.start_test_mic(now);
                self.rt_try(r);
            }
            Msg::Headphones(answer) => {
                self.rt.prompt = false;
                if answer.is_some() {
                    self.rt.headphones = answer;
                    self.cfg.rt.headphones = answer;
                    return self.save_config();
                }
            }
        }
        Task::none()
    }

    fn rt_tile_act(&mut self, id: u8, act: TileAct) -> Task<Message> {
        let area = self.rt_area();
        match act {
            TileAct::MuteLocal => self.rt.toggle_mute_local(id),
            TileAct::HideCam => {
                self.rt.toggle_hide_cam(id);
                self.rt.sync_tiles(area);
                self.rt.tile_menu = None;
            }
            TileAct::Spotlight => {
                self.rt.tiles.toggle_spotlight(id, area);
                self.rt.tile_menu = None;
            }
            TileAct::Reset => {
                self.rt.tiles.reset_position(id, area);
                self.rt.tile_menu = None;
            }
            TileAct::LimitCam => {
                let r = self.rt.cycle_peer_cam_cap(id);
                self.rt_try(r);
            }
            TileAct::DisableCam => {
                let r = self.rt.toggle_peer_cam(id);
                self.rt_try(r);
                self.rt.sync_tiles(area);
            }
            TileAct::DisableMic => {
                let r = self.rt.toggle_peer_mic(id);
                self.rt_try(r);
            }
            TileAct::Remove => {
                self.rt.tile_menu = None;
                match self.rt.kick(id) {
                    Ok(text) => {
                        self.rt.sync_tiles(area);
                        self.rt_toast(text);
                    }
                    Err(e) => self.rt_toast(e),
                }
            }
            TileAct::HideSelf => {
                self.rt.hide_self = true;
                self.rt.tile_menu = None;
                self.rt.sync_tiles(area);
                self.rt_toast("Your view is hidden. You are still sending video.");
            }
        }
        Task::none()
    }

    /// After every update: keep tiles in step with who has a camera on, release a stuck PTT key
    /// when the window loses focus, and clear everything when the room ends.
    pub(super) fn rt_post(&mut self) {
        self.rt_boot();
        if self.settings_open && self.tab == super::Tab::Audio && self.rt.devices.input.is_empty() {
            self.rt.refresh_devices();
        }
        if !self.rt_live() {
            if self.rt.live.is_some() {
                let cfg = self.cfg.rt.clone();
                self.rt.detach(&cfg);
            }
            if self.rt.mic() != MicState::Off && !self.rt.fake {
                self.rt.svc.voice.stop_capture();
                self.rt.parts[0].media.mic = MicState::Off;
            }
            if self.rt.cam() == CamState::On && !self.rt.fake {
                self.rt.svc.camera.stop();
                self.rt.parts[0].media.cam = CamState::Off;
            }
            self.rt.tile_menu = None;
            self.rt.settings_open = false;
            if self.menu == Menu::Devices || self.menu == Menu::Quality {
                self.menu = Menu::None;
            }
            return;
        }
        if !self.rt.fake
            && self.rt.live.is_none()
            && let Some((room, host)) = self.room_handle()
            && !self.rt.attach(room, host)
        {
            tracing::info!("this room has no real-time audio or video (older host)");
        }
        #[cfg(debug_assertions)]
        tracing::debug!(
            voice = self.rt.live.as_ref().map(|l| l.voice.is_some()),
            auto = ?std::env::var("KINORA_DEBUG_RT_AUTO"),
            "rt auto check"
        );
        #[cfg(debug_assertions)]
        if self.rt.live.as_ref().is_some_and(|l| l.voice.is_some())
            && let Ok(auto) = std::env::var("KINORA_DEBUG_RT_AUTO")
            && !AUTO_DONE.swap(true, std::sync::atomic::Ordering::AcqRel)
        {
            // Scripted two-instance runs: turn the mic and camera on once the room has its engines.
            // Headphones answer is preset so the first-run card does not cover the screenshot.
            if auto.contains("mic") {
                tracing::info!(result = ?self.rt.toggle_mic(), "debug auto mic");
            }
            if auto.contains("cam") {
                tracing::info!(result = ?self.rt.toggle_cam(), "debug auto cam");
            }
            if self.rt.headphones.is_none() {
                self.rt.headphones = Some(true);
            }
        }
        if self.rt.ptt_held && !self.window_focused {
            let _ = self.rt.ptt(false);
        }
        if self.settings_open && self.tab == super::Tab::Audio && self.rt.devices.input.is_empty() {
            self.rt.refresh_devices();
        }
        self.rt.reserved_right = if self.together_open && self.win_size.width - 320.0 >= 480.0 {
            320.0
        } else {
            0.0
        };
        let area = self.rt_area();
        self.rt.sync_tiles(area);
        if !self.together_open {
            self.rt.settings_open = false;
        }
    }

    pub(super) fn rt_subscription(&self) -> Option<Subscription<Message>> {
        let live = self.rt_live() || self.menu == Menu::Devices;
        let on_screen = self.view == View::Player && !self.settings_open;
        let fast = (live && on_screen && self.rt.animating_fast())
            || (self.settings_open && self.tab == super::Tab::Audio && self.rt.test_mic.is_some());
        // A quiet room (nobody has a camera or mic on) only needs the roster, voice events and the
        // device wait looked at a few times a second.
        let slow = self.rt.live.is_some() || (self.rt_live() && !self.rt.fake);
        let every = if fast {
            Duration::from_millis(33)
        } else if slow {
            Duration::from_millis(250)
        } else {
            return None;
        };
        Some(iced::time::every(every).map(|at| Message::Rt(Msg::Pump(at))))
    }

    /// Keyboard handling for tiles: with a tile selected, Alt+arrows move it (Shift for big
    /// steps), Alt with `+`/`-` resizes, Enter opens its menu.
    pub(super) fn rt_key(&mut self, key: &Key, mods: Modifiers) -> Option<Task<Message>> {
        if !self.rt_tiles_visible() {
            return None;
        }
        let id = self.rt.sel.filter(|id| self.rt.tiles.contains(*id))?;
        let area = self.rt_area();
        let step = if mods.shift() {
            tiles::NUDGE_BIG
        } else {
            tiles::NUDGE
        };
        if mods.alt() {
            match key {
                Key::Named(Named::ArrowLeft) => self.rt.tiles.nudge(id, -step, 0.0, area),
                Key::Named(Named::ArrowRight) => self.rt.tiles.nudge(id, step, 0.0, area),
                Key::Named(Named::ArrowUp) => self.rt.tiles.nudge(id, 0.0, -step, area),
                Key::Named(Named::ArrowDown) => self.rt.tiles.nudge(id, 0.0, step, area),
                Key::Character(c) if c.as_str() == "=" || c.as_str() == "+" => {
                    self.rt.tiles.resize_by(id, 16.0, area);
                }
                Key::Character(c) if c.as_str() == "-" => {
                    self.rt.tiles.resize_by(id, -16.0, area);
                }
                _ => return None,
            }
            return Some(Task::none());
        }
        if *key == Key::Named(Named::Enter) {
            self.rt.tile_menu = if self.rt.tile_menu == Some(id) {
                None
            } else {
                Some(id)
            };
            return Some(Task::none());
        }
        None
    }

    /// The Watch Together v2 actions. Returns `None` when the action is not one of them.
    pub(super) fn rt_action(&mut self, action: Action) -> Option<Task<Message>> {
        let live = self.rt_live();
        let msg = match action {
            Action::TogetherPanel => return Some(self.update(Message::ToggleTogether)),
            Action::TogetherMic if live => Msg::Mic,
            Action::TogetherCam if live => Msg::Cam,
            Action::TogetherPushToTalk if live => Msg::PttDown,
            Action::TogetherTiles if live => Msg::ToggleTiles,
            Action::TogetherArrange if live => Msg::Arrange,
            Action::TogetherMuteAll if live => Msg::Deafen,
            Action::TogetherNextTile if live => {
                let area = self.rt_area();
                self.rt.sync_tiles(area);
                let next = self.rt.tiles.next_after(self.rt.sel);
                self.rt.sel = next;
                if let Some(id) = next {
                    self.rt.tiles.raise(id);
                    let name = self.rt.part(id).map(|p| p.name.clone()).unwrap_or_default();
                    self.rt_toast(format!(
                        "Selected {name}'s tile. Alt+arrows move it, Alt +/- resize, Enter opens its menu."
                    ));
                }
                return Some(Task::none());
            }
            Action::TogetherMic
            | Action::TogetherCam
            | Action::TogetherPushToTalk
            | Action::TogetherTiles
            | Action::TogetherArrange
            | Action::TogetherMuteAll
            | Action::TogetherNextTile => return Some(Task::none()),
            _ => return None,
        };
        Some(self.update(Message::Rt(msg)))
    }

    /// Key released: ends push-to-talk.
    pub(super) fn rt_key_up(&mut self, key: &Key, mods: Modifiers) {
        if self.rt.ptt_held
            && self.keymap.lookup(self.key_scope(), key, mods) == Some(Action::TogetherPushToTalk)
        {
            let _ = self.rt.ptt(false);
        }
    }

    /// Scripted states for screenshots (`KINORA_DEBUG_ACTIONS`), debug builds only.
    #[cfg(debug_assertions)]
    /// Debug builds: `KINORA_DEBUG_SHOW=quality|quick|toast|settings` opens that UI shortly before the
    /// screenshot (`KINORA_SCREENSHOT_AT`), after the room's own state changes have settled.
    #[cfg(debug_assertions)]
    fn debug_show(&mut self) {
        let Ok(what) = std::env::var("KINORA_DEBUG_SHOW") else {
            return;
        };
        let at = std::env::var("KINORA_SCREENSHOT_AT")
            .ok()
            .and_then(|v| v.parse::<f64>().ok())
            .unwrap_or(0.0);
        if self.view != View::Player || (self.position as f64) < (at - 3.0) * 1e6 {
            return;
        }
        match what.as_str() {
            "quality" => self.menu = Menu::Quality,
            "quick" => self.menu = Menu::Quick,
            "toast" => {
                // Held while the screenshot is taken, as a step-down toast would be.
                self.toast = Some((
                    "Lower quality to keep playing smoothly".into(),
                    Instant::now(),
                ));
            }
            "settings" => {
                self.together_open = true;
                self.rt.settings_open = true;
            }
            _ => {}
        }
    }

    #[cfg_attr(not(any(debug_assertions, test)), allow(dead_code))]
    pub(crate) fn rt_debug_action(&mut self, name: &str, value: &str) -> Option<Task<Message>> {
        let area = self.rt_area();
        let m = |s: &mut Self, m: Msg| Some(s.update(Message::Rt(m)));
        match name {
            "rt_mic" => {
                if self.rt.mic() == MicState::Off {
                    return m(self, Msg::Mic);
                }
                None
            }
            "rt_muted" => {
                let _ = self.rt.toggle_mic();
                let _ = self.rt.toggle_mic();
                None
            }
            "rt_cam" => m(self, Msg::Cam),
            "rt_ptt" => {
                self.rt.set_mode(MicMode::PushToTalk, Instant::now());
                self.cfg.rt.mic_mode = "ptt".into();
                None
            }
            "rt_devices" => {
                self.rt.refresh_devices();
                self.menu = Menu::Devices;
                None
            }
            "rt_quality" => {
                self.menu = Menu::Quality;
                None
            }
            "rt_stepdown" => {
                let h = self.source_height();
                if let Some(t) = self.rt.auto_step_down(h) {
                    self.rt_toast(t);
                }
                None
            }
            "rt_viewer_quality" => {
                let tier = match value {
                    "1080" => Tier::P1080,
                    "720" => Tier::P720,
                    "480" => Tier::P480,
                    "360" => Tier::P360,
                    "original" => Tier::Original,
                    _ => Tier::Auto,
                };
                self.rt.set_quality(tier);
                None
            }
            "rt_settings" => {
                self.together_open = true;
                self.rt.settings_open = true;
                None
            }
            "rt_menu" => {
                let id = value.parse::<u8>().unwrap_or(1);
                self.rt.sync_tiles(area);
                self.rt.sel = Some(id);
                self.rt.tile_menu = Some(id);
                None
            }
            "rt_chips" => m(self, Msg::Collapse),
            "rt_arrange" => {
                let preset = Preset::from_id(value).unwrap_or_default();
                self.rt.sync_tiles(area);
                self.rt.tiles.arrange(Some(preset), area);
                None
            }
            "rt_spotlight" => {
                let id = value.parse::<u8>().unwrap_or(1);
                self.rt.sync_tiles(area);
                self.rt.tiles.toggle_spotlight(id, area);
                None
            }
            "rt_hide_tiles" => m(self, Msg::ToggleTiles),
            "rt_answer" => m(self, Msg::Headphones(Some(true))),
            "rt_prompt" => {
                self.rt.prompt = true;
                None
            }
            "rt_policy" => {
                // Simulate the host changing policy: `nomic`, `nocam`, `lock`, `cap720`.
                let mut p = self.rt.policy;
                match value {
                    "nomic" => p.allow_mic = false,
                    "nocam" => p.allow_cam = false,
                    "lock" => p.locked = true,
                    "cap720" => p.max_guest_quality = Tier::P720,
                    _ => {}
                }
                if self.rt.you_host() {
                    let _ = self.rt.edit_policy(match value {
                        "nomic" => PolicyEdit::AllowMic(false),
                        "nocam" => PolicyEdit::AllowCam(false),
                        "lock" => PolicyEdit::Lock(true),
                        _ => PolicyEdit::MaxQuality(Tier::P720),
                    });
                } else {
                    self.rt.apply_policy(p);
                }
                None
            }
            "rt_peer_nomic" => {
                let _ = self.rt.toggle_peer_mic(value.parse().unwrap_or(1));
                None
            }
            "rt_gain" => {
                let (id, g) = value.split_once(':').unwrap_or(("1", "1"));
                self.rt
                    .set_gain(id.parse().unwrap_or(1), g.parse().unwrap_or(1.0));
                self.rt.row_hover = id.parse().ok();
                None
            }
            "rt_mute_local" => {
                self.rt.toggle_mute_local(value.parse().unwrap_or(1));
                None
            }
            "rt_hide_cam" => {
                let id = value.parse().unwrap_or(1);
                self.rt.toggle_hide_cam(id);
                self.rt.sync_tiles(area);
                None
            }
            "rt_test_mic" => m(self, Msg::TestMic),
            "rt_move" => {
                // `id:x:y` in normalised units, for placing tiles in screenshots.
                let mut it = value.split(':');
                let id: u8 = it.next().and_then(|v| v.parse().ok()).unwrap_or(1);
                let x: f32 = it.next().and_then(|v| v.parse().ok()).unwrap_or(0.5);
                let y: f32 = it.next().and_then(|v| v.parse().ok()).unwrap_or(0.5);
                self.rt.sync_tiles(area);
                if let Some(r) = self.rt.tiles.rect(id, area) {
                    self.rt
                        .tiles
                        .set_rect(id, Rect::new(x * area.w, y * area.h, r.w, r.h), area);
                }
                None
            }
            "rt_guides" => {
                self.rt.guides = vec![Guide {
                    vertical: true,
                    at: area.w / 2.0,
                }];
                None
            }
            _ => None,
        }
    }
}

/// `KINORA_DEBUG_RT_AUTO` fires once.
#[cfg(debug_assertions)]
static AUTO_DONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(test)]
mod tests {
    use super::*;
    use kinora_core::rt::{CamBudget, Tier};

    fn state() -> State {
        State::new_fake(&RtConfig::default())
    }

    fn with_guests(n: usize, host: bool) -> State {
        let mut s = state();
        s.fake = true;
        s.fake_host = host;
        if !host {
            s.parts[0].id = ParticipantId(1);
            s.parts[0].host = false;
        }
        s.populate_fake(n);
        s
    }

    #[test]
    fn mic_cycles_off_live_muted_live() {
        let mut s = state();
        assert_eq!(s.mic(), MicState::Off);
        s.toggle_mic().unwrap();
        assert_eq!(s.mic(), MicState::Live);
        s.toggle_mic().unwrap();
        assert_eq!(s.mic(), MicState::Muted);
        s.toggle_mic().unwrap();
        assert_eq!(s.mic(), MicState::Live);
    }

    #[test]
    fn guest_mic_and_cam_respect_host_policy() {
        let mut s = with_guests(2, false);
        assert!(!s.you_host());
        s.apply_policy(RoomPolicy {
            allow_mic: false,
            allow_cam: false,
            ..RoomPolicy::default()
        });
        assert!(s.toggle_mic().unwrap_err().contains("microphones off"));
        assert!(s.toggle_cam().unwrap_err().contains("cameras off"));
        assert_eq!(s.mic(), MicState::Off);
    }

    #[test]
    fn policy_change_mutes_live_guests_and_turns_cameras_off() {
        let mut s = with_guests(3, true);
        assert!(s.you_host());
        let live_before = s
            .parts
            .iter()
            .filter(|p| !p.you && p.media.mic == MicState::Live)
            .count();
        assert!(live_before > 0);
        s.edit_policy(PolicyEdit::AllowMic(false)).unwrap();
        assert!(
            s.parts
                .iter()
                .filter(|p| !p.you)
                .all(|p| p.media.mic != MicState::Live)
        );
        s.edit_policy(PolicyEdit::AllowCam(false)).unwrap();
        assert!(
            s.parts
                .iter()
                .filter(|p| !p.you)
                .all(|p| p.media.cam == CamState::Off)
        );
        // The host is exempt.
        s.toggle_mic().unwrap();
        assert_eq!(s.mic(), MicState::Live);
    }

    #[test]
    fn only_the_host_edits_policy_and_kicks() {
        let mut s = with_guests(2, false);
        assert!(s.edit_policy(PolicyEdit::Lock(true)).is_err());
        assert!(s.kick(0).is_err());
        let mut h = with_guests(2, true);
        h.edit_policy(PolicyEdit::Lock(true)).unwrap();
        assert!(h.policy.locked);
        let before = h.parts.len();
        let msg = h.kick(1).unwrap();
        assert!(msg.contains("removed"));
        assert_eq!(h.parts.len(), before - 1);
    }

    #[test]
    fn peer_policy_disables_that_persons_media() {
        let mut s = with_guests(3, true);
        let id = s.parts.iter().find(|p| !p.you).unwrap().id.0;
        s.toggle_peer_cam(id).unwrap();
        let p = s.part(id).unwrap();
        assert!(!p.cam_allowed);
        assert_eq!(p.media.cam, CamState::Off);
        s.toggle_peer_mic(id).unwrap();
        assert!(!s.part(id).unwrap().mic_allowed);
        assert!(
            s.part(id)
                .unwrap()
                .describe()
                .contains("disabled by the host")
        );
    }

    #[test]
    fn ptt_requires_an_unmuted_mic_and_mode() {
        let mut s = state();
        // Not in PTT mode: ignored.
        assert!(s.ptt(true).is_ok());
        assert!(!s.ptt_held);
        s.set_mode(MicMode::PushToTalk, Instant::now());
        s.ptt(true).unwrap();
        assert!(s.ptt_held);
        assert_eq!(
            s.mic(),
            MicState::Live,
            "pressing the key arms a closed mic"
        );
        s.ptt(false).unwrap();
        s.toggle_mic().unwrap();
        assert_eq!(s.mic(), MicState::Muted);
        assert!(s.ptt(true).is_err(), "a hard mute wins over push to talk");
        assert!(s.ptt_hint_until.is_some());
    }

    #[test]
    fn camera_permission_denied_is_reported_and_stays_off() {
        let mut s = state();
        // Build a denied camera engine the way `KINORA_FAKE_CAMERA=denied` would.
        struct Denied;
        impl CameraEngine for Denied {
            fn enumerate(&self) -> kinora_core::rt::RtResult<Vec<DeviceInfo>> {
                Ok(vec![])
            }
            fn start(&self, _: Option<String>) -> kinora_core::rt::RtResult<()> {
                Err(RtError::PermissionDenied)
            }
            fn stop(&self) {}
            fn set_tier(&self, _: CamTier) -> kinora_core::rt::RtResult<()> {
                Ok(())
            }
            fn request_keyframe(&self) {}
            fn frames(&self) -> kinora_core::rt::Receiver<kinora_core::rt::EncodedVideoFrame> {
                crossbeam_channel::unbounded().1
            }
            fn events(&self) -> kinora_core::rt::Receiver<CameraEvent> {
                crossbeam_channel::unbounded().1
            }
        }
        s.svc.camera = Arc::new(Denied);
        let e = s.toggle_cam().unwrap_err();
        assert!(e.contains("denied"));
        assert_eq!(s.cam(), CamState::Off);
    }

    #[test]
    fn camera_toggle_adds_and_removes_the_self_tile() {
        let mut s = state();
        s.toggle_cam().unwrap();
        assert_eq!(s.tile_ids(), vec![s.me().id.0]);
        s.hide_self = true;
        assert!(s.tile_ids().is_empty());
        s.hide_self = false;
        s.toggle_cam().unwrap();
        assert!(s.tile_ids().is_empty());
    }

    #[test]
    fn hidden_cameras_leave_the_tile_set_but_become_chips() {
        let mut s = with_guests(4, true);
        let area = Size::new(1100.0, 650.0);
        s.sync_tiles(area);
        let with_cam: Vec<u8> = s
            .parts
            .iter()
            .filter(|p| !p.you && p.media.cam == CamState::On)
            .map(|p| p.id.0)
            .collect();
        assert!(!with_cam.is_empty());
        let target = with_cam[0];
        s.toggle_hide_cam(target);
        s.sync_tiles(area);
        assert!(!s.tiles.contains(target));
        assert!(s.chip_ids().contains(&target));
        s.toggle_hide_cam(target);
        s.sync_tiles(area);
        assert!(s.tiles.contains(target));
    }

    #[test]
    fn collapse_turns_everyone_into_chips() {
        let mut s = with_guests(3, true);
        s.collapsed = true;
        assert!(s.tile_ids().is_empty());
        assert_eq!(s.chip_ids().len(), 3);
    }

    #[test]
    fn quality_choices_hide_tiers_above_source_and_cap() {
        let mut s = state();
        let all = s.quality_choices(1080);
        assert_eq!(all[0], Tier::Auto);
        assert!(all.contains(&Tier::Original) && all.contains(&Tier::P1080));
        let small = s.quality_choices(480);
        assert!(!small.contains(&Tier::P720) && small.contains(&Tier::P480));
        s.apply_policy(RoomPolicy {
            max_guest_quality: Tier::P720,
            ..RoomPolicy::default()
        });
        let capped = s.quality_choices(1080);
        assert!(!capped.contains(&Tier::P1080) && !capped.contains(&Tier::Original));
        assert!(capped.contains(&Tier::P720));
    }

    #[test]
    fn quality_label_shows_what_auto_resolved_to() {
        let mut s = state();
        s.quality_active = Tier::P480;
        assert_eq!(s.quality_label(), "Auto · 480p");
        s.set_quality(Tier::P720);
        assert_eq!(s.quality_label(), "720p");
    }

    #[test]
    fn auto_steps_down_with_a_toast_and_stops_at_the_floor() {
        let mut s = state();
        s.quality_active = Tier::P720;
        let t = s.auto_step_down(1080).unwrap();
        assert!(t.contains("Lower quality"));
        assert_eq!(s.quality_active, Tier::P480);
        s.auto_step_down(1080).unwrap();
        assert_eq!(s.quality_active, Tier::P360);
        assert!(s.auto_step_down(1080).is_none());
        // A manual choice never steps down by itself.
        s.set_quality(Tier::P1080);
        assert!(s.auto_step_down(1080).is_none());
    }

    #[test]
    fn host_cap_clamps_a_viewers_choice() {
        let mut s = with_guests(2, false);
        s.set_quality(Tier::Original);
        s.apply_policy(RoomPolicy {
            max_guest_quality: Tier::P720,
            ..RoomPolicy::default()
        });
        assert_eq!(s.quality, Tier::P720);
        s.set_quality(Tier::P1080);
        assert_eq!(s.quality, Tier::P720);
    }

    #[test]
    fn gains_clamp_and_mute_for_me_is_local() {
        let mut s = with_guests(2, true);
        let id = s.parts.iter().find(|p| !p.you).unwrap().id.0;
        s.set_gain(id, 5.0);
        assert_eq!(s.part(id).unwrap().gain, 2.0);
        s.toggle_mute_local(id);
        assert!(s.part(id).unwrap().muted_local);
        s.toggle_mute_local(id);
        assert!(!s.part(id).unwrap().muted_local);
    }

    #[test]
    fn device_pick_validates_and_remembers() {
        let mut s = state();
        s.refresh_devices();
        assert_eq!(s.devices.input.len(), 3);
        s.pick(DeviceKind::Input, Some("fake-in-1".into())).unwrap();
        assert_eq!(s.selected(DeviceKind::Input), Some("fake-in-1"));
        assert!(s.pick(DeviceKind::Output, Some("nope".into())).is_err());
        assert_eq!(s.selected(DeviceKind::Output), None);
        s.pick(DeviceKind::Input, None).unwrap();
        assert_eq!(s.selected(DeviceKind::Input), None);
    }

    #[test]
    fn test_mic_opens_capture_only_for_the_test() {
        let mut s = state();
        let now = Instant::now();
        s.start_test_mic(now).unwrap();
        assert!(s.test_mic.is_some());
        assert_eq!(s.mic(), MicState::Off, "the room mic stays off");
        s.pump(now + Duration::from_secs(6));
        assert!(s.test_mic.is_none());
    }

    #[test]
    fn pump_simulates_speakers_and_animates_the_ring() {
        let mut s = with_guests(4, true);
        let start = Instant::now();
        let mut saw = false;
        for i in 0..400 {
            s.pump(start + Duration::from_millis(33 * i));
            if s.parts.iter().any(|p| !p.you && p.ring > 0.99) {
                saw = true;
            }
        }
        assert!(saw, "someone reached a full speaking ring");
        assert!(s.parts.iter().all(|p| (0.0..=1.0).contains(&p.ring)));
    }

    #[test]
    fn eight_people_fit_in_a_room() {
        let s = with_guests(7, true);
        assert_eq!(s.parts.len(), 8);
        let mut ids: Vec<u8> = s.parts.iter().map(|p| p.id.0).collect();
        ids.dedup();
        assert_eq!(ids.len(), 8);
        // Self first in the roster.
        assert!(s.parts[0].you);
    }

    #[test]
    fn projected_upload_scales_with_room_and_cap() {
        let none = projected_upload_kbps(4, &[false; 4], None);
        assert_eq!(none, 0);
        let four = projected_upload_kbps(4, &[true; 4], None);
        let low = projected_upload_kbps(4, &[true; 4], Some(CamTier::Low));
        assert!(low < four);
        let eight = projected_upload_kbps(8, &[true; 8], Some(CamTier::Low));
        assert!(eight > low);
        let _ = CamBudget {
            tier: CamTier::Low,
            max_kbps: None,
        };
    }

    /// Per-mouse-move cost of dragging a tile among 8 (clamp, snap against 7 others, store).
    /// Everything else per frame is iced's view and draw. Printed with `--nocapture`.
    #[test]
    fn drag_step_cost_with_eight_tiles() {
        let mut s = with_guests(7, true);
        for p in &mut s.parts {
            p.media.cam = CamState::On;
        }
        let area = Size::new(1280.0, 720.0);
        s.sync_tiles(area);
        let ids = s.tile_ids();
        assert_eq!(ids.len(), 8);
        let steps = 20_000;
        let start = Instant::now();
        for i in 0..steps {
            let x = 100.0 + (i % 900) as f32;
            let y = 80.0 + ((i / 7) % 400) as f32;
            s.tile_event(TileEvent::Move {
                id: ids[3],
                rect: Rect::tile(x, y, 200.0),
                area,
                alt: false,
            });
        }
        let per = start.elapsed().as_secs_f64() * 1e6 / f64::from(steps);
        println!("drag step: {per:.1} us (debug build, 8 tiles)");
        assert!(per < 500.0, "{per} us per drag step");
    }

    #[test]
    fn modes_round_trip_through_config_ids() {
        for m in [
            MicMode::OpenMic,
            MicMode::VoiceActivation,
            MicMode::PushToTalk,
        ] {
            assert_eq!(mode_of(mode_id(m)), m);
        }
        assert_eq!(mode_of("garbage"), MicMode::VoiceActivation);
    }
}
