//! Watch Together on Android: host or join a room, keep the player in sync, chat and react.
//!
//! The Kotlin UI calls `together_poll` a few times a second. Each poll drains network events, publishes the
//! host's playback state or corrects the guest's player (the same `SyncController` rules as the desktop app),
//! and returns one JSON document describing the room for the UI to draw.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use kinora_core::rt::{
    CamState, DeviceKind, MediaState, MediaTransport, MicState, ParticipantId, VoiceEngine,
    VoiceEvent,
};
use kinora_core::{Command, Micros, PlaybackState};
use kinora_player::engine::Engine;
use kinora_player::voicehub::{self, AppOutput};
use kinora_together::{
    ChangeKind, CodeStatus, DEFAULT_CODE_SERVER, GuestHandle, GuestUiEvent, HostHandle,
    HostUiEvent, JoinMode, LinkState, LocalPlayback, NetTuning, NetworkChange, NetworkMode, PeerId,
    Pending, PlaybackAction, PrefetchConfig, RelayChoice, SyncAction, TogetherService,
};
use kinora_voice::{CpalMicBackend, RtVoiceEngine, VoiceConfig};
use serde_json::{Value, json};

use crate::player::{Player, lock};

mod cam;

/// Host heartbeat: the state is re-published at least this often while playing.
const HEARTBEAT: Duration = Duration::from_secs(1);
/// Ignore host updates this long after a hard seek so a slow seek is not repeated.
const SEEK_COOLDOWN: Duration = Duration::from_millis(1500);
/// A position this far from the extrapolated one counts as a seek by the host.
const JUMP_US: Micros = 750_000;
/// Chat history sent to the UI per poll is only what is new; this caps one batch.
const BATCH: usize = 50;

/// Operations for `together_act`, shared with `NativePlayer.kt`.
pub mod op {
    pub const APPROVE: i32 = 0;
    pub const DENY: i32 = 1;
    pub const CHAT: i32 = 2;
    pub const REACTION: i32 = 3;
    pub const END: i32 = 4;
    pub const MIC: i32 = 5;
    pub const DEAFEN: i32 = 6;
    /// Host: `"1"` lets guests control playback, `"0"` takes it back.
    pub const ANYONE_CONTROLS: i32 = 7;
    /// Guest: `"play"`, `"pause"`, `"seek:<us>"` or `"skip:<us>"`.
    pub const REQUEST: i32 = 8;
    /// Fetch-ahead limit in minutes (`"0"` = the whole movie). Applies live to a joined guest.
    pub const PREFETCH: i32 = 9;
    /// `"relay"` (relay + direct) or `"direct"`. Applies live to a hosted room.
    pub const NET_MODE: i32 = 10;
    /// A relay key (`nearest`, `iroh`, `us-east`, `us-west`, `europe`, `asia-pacific`) or
    /// `custom:<url>`. Applies live to a hosted room.
    pub const NET_RELAY: i32 = 11;
}

/// How long a room waits for the player's audio device before voice opens one of its own.
const DEVICE_WAIT: Duration = Duration::from_secs(3);

/// Preferences that shape the service for the rooms started from now on (the app stores them).
#[derive(Debug, Clone, Default)]
struct Prefs {
    prefetch: PrefetchConfig,
    relay: RelayChoice,
    direct_only: bool,
}

impl Prefs {
    fn mode(&self) -> NetworkMode {
        if self.direct_only {
            NetworkMode::DirectOnly
        } else {
            NetworkMode::RelayAndDirect
        }
    }
}

/// The service with room codes pointed at the default rendezvous server (off until it is deployed).
#[derive(Clone)]
pub struct Service(TogetherService);

impl Service {
    fn build(prefs: &Prefs) -> Self {
        let tuning = NetTuning {
            relay: prefs.relay,
            ..NetTuning::default()
        };
        Self(
            TogetherService::with_network(prefs.mode())
                .with_tuning(tuning)
                .with_prefetch(prefs.prefetch)
                .with_auto_reconnect(true)
                .with_code_server(DEFAULT_CODE_SERVER),
        )
    }
}

impl Default for Service {
    fn default() -> Self {
        Self::build(&Prefs::default())
    }
}

fn relay_key(relay: &RelayChoice) -> &'static str {
    match relay {
        RelayChoice::Nearest => "nearest",
        RelayChoice::Iroh => "iroh",
        RelayChoice::UsEast => "us-east",
        RelayChoice::UsWest => "us-west",
        RelayChoice::Europe => "europe",
        RelayChoice::AsiaPacific => "asia-pacific",
        RelayChoice::Custom(_) => "custom",
    }
}

fn parse_relay(text: &str) -> Result<RelayChoice, String> {
    Ok(match text {
        "nearest" => RelayChoice::Nearest,
        "iroh" => RelayChoice::Iroh,
        "us-east" => RelayChoice::UsEast,
        "us-west" => RelayChoice::UsWest,
        "europe" => RelayChoice::Europe,
        "asia-pacific" => RelayChoice::AsiaPacific,
        other => match other.strip_prefix("custom:") {
            Some(url) => RelayChoice::custom(url.trim()).map_err(|e| e.to_string())?,
            None => return Err("Unknown relay.".into()),
        },
    })
}

impl std::ops::Deref for Service {
    type Target = TogetherService;
    fn deref(&self) -> &TogetherService {
        &self.0
    }
}

#[derive(Default)]
pub struct Together {
    service: Service,
    prefs: Prefs,
    /// Host: a relay or mode switch in flight.
    net_pending: Option<Pending<NetworkChange>>,
    /// Guest: the last `reconnect_epoch` handled.
    epoch: u64,
    reconnecting: bool,
    /// Guest: the prefetched ranges last sent to the UI.
    ranges_sent: Vec<(Micros, Micros)>,
    /// A reconnect rebuilt the voice engine: turn the microphone back on once it is ready.
    mic_resume: bool,
    starting: Option<Pending<HostHandle>>,
    joining: Option<(Pending<GuestHandle>, Option<PathBuf>)>,
    host: Option<HostHandle>,
    guest: Option<GuestHandle>,
    prompts: Vec<(PeerId, bool)>,
    people: Vec<(String, String)>,
    guest_count: u32,
    names: Vec<(PeerId, String)>,
    chat: Vec<Value>,
    reactions: Vec<String>,
    toast: Option<String>,
    opened: Option<String>,
    ended: Option<String>,
    sent: Option<Sent>,
    cooldown: Option<Instant>,
    rate: f64,
    in_sync: bool,
    room_name: String,
    sync_only: bool,
    voice: Option<Arc<RtVoiceEngine>>,
    voice_gen: u64,
    voice_started: Option<Instant>,
    voice_log: Option<Instant>,
    me: Option<ParticipantId>,
    mic: bool,
    deafened: bool,
    speaking: Vec<ParticipantId>,
    voice_error: Option<String>,
    cam: crate::camera::CamSlot,
    /// Validated guest requests waiting for the player: (guest's name, action).
    requests: Vec<(String, PlaybackAction)>,
}

#[derive(Debug, Clone, Copy)]
struct Sent {
    pos: Micros,
    at: Instant,
    playing: bool,
    rate: f64,
}

impl Together {
    fn phase(&self) -> &'static str {
        if self.starting.is_some() {
            "starting"
        } else if self.joining.is_some() {
            "joining"
        } else if self.host.is_some() {
            "hosting"
        } else if self.guest.is_some() {
            "guest"
        } else {
            "idle"
        }
    }

    fn name_of(&mut self, peer: PeerId) -> String {
        if let Some((_, name)) = self.names.iter().find(|(p, _)| *p == peer) {
            return name.clone();
        }
        let name = format!("Guest {}", self.names.len() + 1);
        self.names.push((peer, name.clone()));
        name
    }

    fn push_chat(&mut self, who: &str, you: bool, text: String) {
        self.chat
            .push(json!({"who": who, "you": you, "text": text}));
    }

    fn reset(&mut self) {
        if let Some(guest) = &self.guest
            && let Some(canceller) = guest.read_canceller()
        {
            canceller.cancel();
        }
        let (service, prefs) = (self.service.clone(), self.prefs.clone());
        *self = Self::default();
        self.service = service;
        self.prefs = prefs;
    }

    /// Rebuild the service from the preferences (new rooms use it; running rooms are untouched).
    fn rebuild_service(&mut self) {
        self.service = Service::build(&self.prefs);
    }
}

impl std::fmt::Debug for Together {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Together")
            .field("phase", &self.phase())
            .finish_non_exhaustive()
    }
}

fn playing_of(state: PlaybackState) -> bool {
    matches!(state, PlaybackState::Playing | PlaybackState::Buffering)
}

impl Player {
    /// Start hosting the file at `path` (a readable path; for content URIs a `/proc/self/fd/N` path).
    pub fn together_host(&self, path: &str, duration_us: i64) {
        let mut tg = lock(&self.together);
        tg.reset();
        match tg.service.host_async(PathBuf::from(path), duration_us) {
            Ok(pending) => tg.starting = Some(pending),
            Err(error) => tg.ended = Some(format!("Could not start the room. {error}")),
        }
    }

    /// Join a room by ticket. `local` is a file the guest may already own (sync-only join).
    pub fn together_join(&self, ticket: &str, local: Option<String>) {
        let mut tg = lock(&self.together);
        tg.reset();
        let candidate = local.map(PathBuf::from);
        match tg.service.join_async(ticket.trim(), candidate.clone()) {
            Ok(pending) => tg.joining = Some((pending, candidate)),
            Err(error) => tg.ended = Some(format!("That invite is not valid. {error}")),
        }
    }

    /// Answer a join prompt, send chat or a reaction, or end the room.
    pub fn together_act(&self, operation: i32, text: &str) {
        let mut tg = lock(&self.together);
        match operation {
            op::APPROVE | op::DENY => {
                let allow = operation == op::APPROVE;
                if let Some(index) = tg.prompts.iter().position(|(p, _)| p.to_string() == text) {
                    let (peer, _) = tg.prompts.remove(index);
                    if let Some(host) = &tg.host {
                        let _ = if allow {
                            host.approve(peer)
                        } else {
                            host.deny(peer)
                        };
                    }
                }
            }
            op::CHAT | op::REACTION => {
                let result = match (&tg.host, &tg.guest, operation) {
                    (Some(host), _, op::CHAT) => host.send_chat(text),
                    (Some(host), _, _) => host.send_reaction(text),
                    (_, Some(guest), op::CHAT) => guest.send_chat(text),
                    (_, Some(guest), _) => guest.send_reaction(text),
                    _ => return,
                };
                match result {
                    Ok(()) if operation == op::CHAT => tg.push_chat("You", true, text.to_owned()),
                    Ok(()) => {}
                    Err(error) => tg.toast = Some(format!("Not sent. {error}")),
                }
            }
            op::MIC => {
                tg.mic = text == "1";
                tg.voice_error = None;
                if tg.mic {
                    Self::ensure_voice(&mut tg);
                    if let Some(voice) = tg.voice.clone() {
                        match voice.start_capture() {
                            Ok(()) => voice.set_mic_state(MicState::Live),
                            Err(error) => {
                                tg.mic = false;
                                tg.voice_error =
                                    Some(format!("Could not start the microphone. {error}"));
                            }
                        }
                    } else {
                        tg.mic = false;
                        tg.voice_error = Some("Voice is not ready yet.".into());
                    }
                } else if let Some(voice) = &tg.voice {
                    voice.set_mic_state(MicState::Off);
                    voice.stop_capture();
                }
                Self::advertise(&tg);
            }
            op::DEAFEN => {
                tg.deafened = text == "1";
                if let Some(voice) = &tg.voice {
                    voice.set_deafened(tg.deafened);
                }
            }
            op::ANYONE_CONTROLS => {
                if let Some(host) = &tg.host
                    && let Err(error) = host.set_anyone_controls(text == "1")
                {
                    tg.toast = Some(format!("Could not change that. {error}"));
                }
            }
            op::REQUEST => {
                let action = match text.split_once(':') {
                    None if text == "play" => Some(PlaybackAction::Play),
                    None if text == "pause" => Some(PlaybackAction::Pause),
                    Some(("seek", us)) => us.parse().ok().map(PlaybackAction::Seek),
                    Some(("skip", us)) => us.parse().ok().map(PlaybackAction::Skip),
                    _ => None,
                };
                if let (Some(action), Some(guest)) = (action, &tg.guest)
                    && guest.request_playback(action).is_err()
                {
                    // The host turned control off while the tap was in flight.
                    tg.toast = Some("The host controls playback.".into());
                }
            }
            op::PREFETCH => {
                let minutes: u32 = text.parse().unwrap_or(0);
                tg.prefs.prefetch = if minutes == 0 {
                    PrefetchConfig::unlimited()
                } else {
                    PrefetchConfig::minutes(minutes)
                };
                tg.rebuild_service();
                if let Some(guest) = &tg.guest {
                    guest.set_prefetch(tg.prefs.prefetch);
                }
            }
            op::NET_MODE | op::NET_RELAY => {
                if operation == op::NET_MODE {
                    tg.prefs.direct_only = text == "direct";
                } else {
                    match parse_relay(text) {
                        Ok(relay) => tg.prefs.relay = relay,
                        Err(error) => {
                            tg.toast = Some(format!("Could not use that relay. {error}"));
                            return;
                        }
                    }
                }
                tg.rebuild_service();
                Self::apply_network(&mut tg);
            }
            op::END => {
                let guest = tg.guest.take();
                let host = tg.host.take();
                tg.reset();
                tg.ended = Some(String::new());
                let was_guest = guest.is_some();
                drop(tg);
                if let Some(guest) = guest {
                    // Leaving blocks briefly: do it off the caller's thread.
                    let _ = std::thread::Builder::new()
                        .name("kinora-leave".into())
                        .spawn(move || {
                            let _ = guest.leave();
                        });
                }
                if let Some(host) = host {
                    host.stop();
                }
                if was_guest {
                    self.close();
                }
            }
            _ => {}
        }
    }

    /// Host: move the running room to the preferred mode and relay.
    fn apply_network(tg: &mut Together) {
        let Some(host) = &tg.host else { return };
        let (mode, relay) = host.network();
        if mode == NetworkMode::Loopback || (tg.prefs.mode(), &tg.prefs.relay) == (mode, &relay) {
            return;
        }
        if tg.net_pending.is_some() {
            tg.toast = Some("Still applying the last network change.".into());
            return;
        }
        match host.set_network_async(tg.prefs.mode(), tg.prefs.relay) {
            Ok(pending) => tg.net_pending = Some(pending),
            Err(error) => tg.toast = Some(format!("Couldn't change the network. {error}")),
        }
    }

    fn poll_net(tg: &mut Together) {
        let Some(result) = tg.net_pending.as_ref().and_then(Pending::try_take) else {
            return;
        };
        tg.net_pending = None;
        if let Err(error) = result {
            tracing::warn!(%error, "watch together network change failed");
            tg.toast = Some(format!("Couldn't change the network. {error}"));
        }
    }

    /// Drain network events, keep the player in sync and describe the room as JSON. `None` when idle and
    /// there is nothing to report.
    pub fn together_poll(&self) -> Option<String> {
        let (state, position) = self.together_local();
        let mut tg = lock(&self.together);
        self.poll_starting(&mut tg);
        self.poll_joining(&mut tg);
        Self::drain_host(&mut tg);
        Self::poll_net(&mut tg);
        self.apply_requests(&mut tg);
        let reopen = Self::drain_guest(&mut tg) || self.track_link(&mut tg);
        if reopen {
            tg.toast = Some("The host ended the room.".into());
            tg.ended = Some("The host ended the room.".into());
            let guest = tg.guest.take();
            tg.reset();
            drop(tg);
            drop(guest);
            self.close();
            return Some(json!({"phase": "idle", "ended": "The host ended the room."}).to_string());
        }
        Self::tick_voice(&mut tg);
        self.publish_host(&mut tg, state, position);
        self.evaluate_guest(&mut tg, state, position);
        let phase = tg.phase();
        if phase == "idle" && tg.ended.is_none() && tg.toast.is_none() {
            return None;
        }
        let rtt = tg.guest.as_ref().map(|g| {
            let q = g.quality();
            json!({"rttMs": q.clock.rtt_us / 1000, "buffered": q.buffered_ahead_bytes, "downBps": q.download_bps})
        });
        let chat: Vec<Value> = tg.chat.drain(..).take(BATCH).collect();
        let reactions: Vec<String> = std::mem::take(&mut tg.reactions);
        let prompts: Vec<Value> = tg
            .prompts
            .iter()
            .map(|(peer, sync_only)| json!({"id": peer.to_string(), "syncOnly": sync_only}))
            .collect();
        let mut prompt_labels = Vec::new();
        for (index, prompt) in prompts.iter().enumerate() {
            let mut prompt = prompt.clone();
            prompt["label"] = json!(format!("Guest {}", tg.guest_count as usize + index + 1));
            prompt_labels.push(prompt);
        }
        let net = tg.host.as_ref().and_then(|h| {
            let (mode, relay) = h.network();
            (mode != NetworkMode::Loopback).then(|| {
                json!({
                    "direct": mode == NetworkMode::DirectOnly,
                    "relay": relay_key(&relay),
                    "custom": match &relay {
                        RelayChoice::Custom(c) => Some(c.as_str().to_owned()),
                        _ => None,
                    },
                    "busy": tg.net_pending.is_some(),
                })
            })
        });
        // The ranges change slowly: send them only when they do.
        let mut disk_limited = false;
        let ranges = match &tg.guest {
            Some(guest) if !tg.sync_only => {
                disk_limited = guest.prefetch_status().is_some_and(|s| s.disk_limited);
                let now = guest.buffered_ranges();
                (now != tg.ranges_sent).then(|| {
                    let json = now.iter().map(|&(a, b)| json!([a, b])).collect::<Vec<_>>();
                    tg.ranges_sent = now;
                    json
                })
            }
            _ => None,
        };
        let out = json!({
            "phase": phase,
            "net": net,
            "reconnecting": tg.reconnecting,
            "ranges": ranges,
            "diskLimited": disk_limited,
            "ticket": tg.host.as_ref().and_then(|h| h.current_ticket().ok().or_else(|| Some(h.ticket().to_owned()))),
            "code": tg.host.as_ref().and_then(|h| match h.code_status() {
                CodeStatus::Ready(code) => Some(code.to_string()),
                _ => None,
            }),
            "codeState": tg.host.as_ref().map(|h| match h.code_status() {
                CodeStatus::Off => "off",
                CodeStatus::Publishing => "pending",
                CodeStatus::Ready(_) => "ready",
                CodeStatus::Failed => "failed",
            }),
            "room": tg.room_name,
            "syncOnly": tg.sync_only,
            "guests": tg.host.as_ref().map(|h| h.guests().len()),
            "people": tg.people.iter().map(|(id, label)| json!({"id": id, "label": label})).collect::<Vec<_>>(),
            "prompts": prompt_labels,
            "chat": chat,
            "reactions": reactions,
            "toast": tg.toast.take(),
            "opened": tg.opened.take(),
            "ended": tg.ended.take(),
            "inSync": tg.in_sync,
            "mic": tg.mic,
            "deafened": tg.deafened,
            "voice": tg.voice.is_some(),
            "speaking": tg.speaking.iter().map(|p| p.0).collect::<Vec<_>>(),
            "voiceError": tg.voice_error.take(),
            // Host: the toggle. Guest: whether the host currently lets me play, pause and seek.
            "anyoneControls": tg.host.as_ref().is_some_and(HostHandle::anyone_controls),
            "canControl": tg.guest.as_ref().is_some_and(GuestHandle::can_control),
            "quality": rtt,
        });
        Some(out.to_string())
    }

    fn room(tg: &Together) -> Option<kinora_together::rt::Room> {
        tg.host
            .as_ref()
            .map(HostHandle::room)
            .or_else(|| tg.guest.as_ref().map(GuestHandle::room))
    }

    fn advertise(tg: &Together) {
        if let Some(room) = Self::room(tg) {
            let _ = room.set_my_media(MediaState {
                mic: if tg.mic {
                    MicState::Live
                } else {
                    MicState::Off
                },
                cam: if tg.cam.on {
                    CamState::On
                } else {
                    CamState::Off
                },
                speaking: false,
            });
        }
    }

    /// Create the voice engine on the room once the player's audio device is open (or after a short wait).
    fn ensure_voice(tg: &mut Together) {
        let Some(me) = tg.me else { return };
        if tg.voice.is_some() {
            return;
        }
        let Some(room) = Self::room(tg) else { return };
        let ready =
            voicehub::has_output() || tg.voice_started.is_some_and(|t| t.elapsed() >= DEVICE_WAIT);
        if !ready {
            return;
        }
        let transport: Arc<dyn MediaTransport> = Arc::new(room);
        let config = VoiceConfig {
            local: me,
            ..VoiceConfig::default()
        };
        match RtVoiceEngine::new(
            transport,
            Arc::new(CpalMicBackend),
            Arc::new(AppOutput),
            config,
        ) {
            Ok(voice) => {
                let voice = Arc::new(voice);
                voice.set_deafened(tg.deafened);
                tg.voice_gen = voicehub::generation();
                tg.voice = Some(voice);
                tracing::info!("watch together: voice engine installed");
            }
            Err(error) => tg.voice_error = Some(format!("Voice is unavailable. {error}")),
        }
    }

    fn tick_voice(tg: &mut Together) {
        if tg.host.is_none() && tg.guest.is_none() {
            return;
        }
        Self::ensure_voice(tg);
        if tg.mic_resume
            && let Some(voice) = &tg.voice
        {
            tg.mic_resume = false;
            match voice.start_capture() {
                Ok(()) => voice.set_mic_state(MicState::Live),
                Err(error) => {
                    tg.mic = false;
                    tg.voice_error = Some(format!("Could not start the microphone. {error}"));
                }
            }
            Self::advertise(tg);
        }
        if let Some(voice) = tg.voice.clone() {
            // The player opened a new output (new file, device change): move voice onto it.
            if voicehub::generation() != tg.voice_gen && voicehub::has_output() {
                tg.voice_gen = voicehub::generation();
                let _ = voice.select_device(DeviceKind::Output, None);
            }
            if tg
                .voice_log
                .is_none_or(|at| at.elapsed() >= Duration::from_secs(5))
            {
                tg.voice_log = Some(Instant::now());
                let stats = voice.stats();
                tracing::info!(
                    received = stats.packets_received,
                    sent = stats.packets_sent,
                    concealed = stats.plc_frames,
                    underruns = stats.aux_underruns,
                    "watch together: voice stats"
                );
            }
            let events = voice.events();
            while let Ok(event) = events.try_recv() {
                match event {
                    VoiceEvent::Speaking {
                        participant,
                        speaking,
                    } => {
                        tg.speaking.retain(|p| *p != participant);
                        if speaking {
                            tg.speaking.push(participant);
                        }
                    }
                    VoiceEvent::DeviceLost { .. } => {}
                    VoiceEvent::Error(error) => tg.voice_error = Some(error),
                    VoiceEvent::InputLevel(_) => {}
                }
            }
        }
    }

    fn together_local(&self) -> (PlaybackState, Micros) {
        let state = lock(&self.shared).state;
        let position = lock(&self.engine).position();
        (state, position)
    }

    fn poll_starting(&self, tg: &mut Together) {
        let Some(pending) = &tg.starting else { return };
        let Some(result) = pending.try_take() else {
            return;
        };
        tg.starting = None;
        match result {
            Ok(host) => {
                tg.room_name = host.file_meta().name.clone();
                tg.me = Some(ParticipantId::HOST);
                tg.voice_started = Some(Instant::now());
                tg.host = Some(host);
                tg.sent = None;
                tracing::info!("watch together: hosting");
            }
            Err(error) => tg.ended = Some(format!("Could not start the room. {error}")),
        }
    }

    fn poll_joining(&self, tg: &mut Together) {
        let Some((pending, _)) = &tg.joining else {
            return;
        };
        let Some(result) = pending.try_take() else {
            return;
        };
        let (_, candidate) = tg.joining.take().unwrap_or_else(|| unreachable!());
        let guest = match result {
            Ok(guest) => guest,
            Err(error) => {
                tg.ended = Some(format!("Could not join. {error}"));
                return;
            }
        };
        let meta = guest.file_meta().clone();
        tg.room_name = meta.name.clone();
        tg.rate = 1.0;
        tg.cooldown = None;
        tg.in_sync = false;
        tg.me = guest.room().participant_id();
        tg.voice_started = Some(Instant::now());
        match guest.mode() {
            JoinMode::SyncOnly => {
                tg.sync_only = true;
                let _ = candidate;
                tg.guest = Some(guest);
                tg.toast = Some("Joined. Playing your copy in sync with the host.".into());
            }
            JoinMode::Stream => {
                let Some(reader) = guest.take_remote_reader() else {
                    tg.ended = Some("The host's video could not be opened.".into());
                    return;
                };
                let cancel = guest
                    .read_canceller()
                    .map(|c| Box::new(move || c.cancel()) as Box<dyn Fn() + Send>);
                tg.sync_only = false;
                tg.guest = Some(guest);
                let path = remote_path(&meta.name);
                self.open_remote(&path, (Box::new(reader), Some(meta.size)), cancel);
                tg.opened = Some(meta.name);
            }
        }
        tracing::info!("watch together: joined");
    }

    fn drain_host(tg: &mut Together) {
        while let Some(event) = tg.host.as_ref().and_then(HostHandle::try_recv) {
            match event {
                HostUiEvent::JoinRequest { peer, mode } => {
                    tg.prompts.push((peer, mode == JoinMode::SyncOnly));
                }
                HostUiEvent::JoinCancelled { peer } => tg.prompts.retain(|(p, _)| *p != peer),
                HostUiEvent::Joined { peer, .. } => {
                    tg.guest_count += 1;
                    let name = tg.name_of(peer);
                    tg.people.push((peer.to_string(), name.clone()));
                    tg.toast = Some(format!("{name} joined"));
                    tg.sent = None;
                }
                HostUiEvent::Left { peer } => {
                    let name = tg.name_of(peer);
                    tg.people.retain(|(id, _)| *id != peer.to_string());
                    tg.toast = Some(format!("{name} left"));
                }
                HostUiEvent::Chat { peer, text } => {
                    let name = tg.name_of(peer);
                    tg.push_chat(&name, false, text);
                }
                HostUiEvent::Reaction { emoji, .. } => tg.reactions.push(emoji),
                // The poll reads the status directly.
                HostUiEvent::Code(_) => {}
                // The ticket in the poll is read live, so only say what happened.
                HostUiEvent::NetworkChanged(change) => {
                    tg.toast = Some(
                        match change.kind {
                            ChangeKind::Unchanged => "Network already set.",
                            ChangeKind::Rehomed => "Relay changed.",
                            ChangeKind::Rebound => {
                                "Network changed. Guests reconnect in a few seconds."
                            }
                            ChangeKind::AddressesChanged => "Network addresses updated.",
                        }
                        .to_owned(),
                    );
                }
                HostUiEvent::PlaybackRequest { peer, action, .. } => {
                    let name = tg.name_of(peer);
                    tg.requests.push((name, action));
                }
            }
        }
    }

    /// Host: do what allowed guests asked on this player. The next publish (position jump or
    /// state change) then moves everyone, so the host stays the clock.
    fn apply_requests(&self, tg: &mut Together) {
        for (who, action) in std::mem::take(&mut tg.requests) {
            let text = match action {
                PlaybackAction::Play => {
                    self.send_engine(Command::Play);
                    format!("{who} resumed")
                }
                PlaybackAction::Pause => {
                    self.send_engine(Command::Pause);
                    format!("{who} paused")
                }
                PlaybackAction::Seek(to) => {
                    self.send_engine(Command::Seek { to, exact: true });
                    format!("{who} jumped to {}", clock(to))
                }
                PlaybackAction::Skip(delta) => {
                    self.send_engine(Command::SeekRelative(delta));
                    let way = if delta < 0 { "back" } else { "forward" };
                    format!("{who} skipped {way} {} s", delta.abs() / 1_000_000)
                }
            };
            tg.toast = Some(text);
        }
    }

    /// True when the host disconnected.
    fn drain_guest(tg: &mut Together) -> bool {
        let mut gone = false;
        while let Some(event) = tg.guest.as_ref().and_then(GuestHandle::try_recv) {
            match event {
                GuestUiEvent::Sync(_) => {}
                GuestUiEvent::Chat(text) => tg.push_chat("Host", false, text),
                GuestUiEvent::Reaction(emoji) => tg.reactions.push(emoji),
                GuestUiEvent::Disconnected => gone = true,
            }
        }
        gone
    }

    /// Guest: note reconnecting, and after a reconnect hand the player the new reader. The movie
    /// reopens and the next host update seeks it to the synced position; the on-disk prefetch
    /// cache serves what was already fetched. True when the stream cannot continue.
    fn track_link(&self, tg: &mut Together) -> bool {
        let Some(guest) = &tg.guest else {
            return false;
        };
        let link = guest.link_state();
        tg.reconnecting = matches!(link, LinkState::Reconnecting { .. });
        let epoch = guest.reconnect_epoch();
        if epoch == tg.epoch || link != LinkState::Connected {
            return false;
        }
        tg.epoch = epoch;
        tg.ranges_sent.clear();
        // The voice engine holds the old room: build a new one and bring the microphone back.
        if tg.voice.take().is_some() {
            tg.speaking.clear();
            tg.voice_started = Some(Instant::now());
            tg.mic_resume = tg.mic;
        }
        if tg.sync_only {
            return false;
        }
        let meta = guest.file_meta().clone();
        let Some(reader) = guest.take_remote_reader() else {
            return true;
        };
        let cancel = guest
            .read_canceller()
            .map(|c| Box::new(move || c.cancel()) as Box<dyn Fn() + Send>);
        tg.cooldown = None;
        tg.in_sync = false;
        self.open_remote(
            &remote_path(&meta.name),
            (Box::new(reader), Some(meta.size)),
            cancel,
        );
        tg.opened = Some(meta.name);
        false
    }

    fn publish_host(&self, tg: &mut Together, state: PlaybackState, position: Micros) {
        let Some(host) = &tg.host else { return };
        if matches!(state, PlaybackState::Idle | PlaybackState::Loading) {
            return;
        }
        let rate = self.rate_milli.load(std::sync::atomic::Ordering::Relaxed) as f64 / 1000.0;
        let playing = playing_of(state);
        let now = Instant::now();
        let due = match tg.sent {
            None => true,
            Some(sent) => {
                let expected = if sent.playing {
                    sent.pos
                        + (now.duration_since(sent.at).as_micros() as f64 * sent.rate) as Micros
                } else {
                    sent.pos
                };
                sent.playing != playing
                    || (sent.rate - rate).abs() > f64::EPSILON
                    || (position - expected).abs() > JUMP_US
                    || (playing && now.duration_since(sent.at) >= HEARTBEAT)
            }
        };
        if !due {
            return;
        }
        let wire = match state {
            PlaybackState::Buffering => PlaybackState::Buffering,
            s if playing_of(s) => PlaybackState::Playing,
            _ => PlaybackState::Paused,
        };
        if host.broadcast_sync(wire, position, rate).is_ok() {
            tg.sent = Some(Sent {
                pos: position,
                at: now,
                playing,
                rate,
            });
        }
    }

    fn evaluate_guest(&self, tg: &mut Together, state: PlaybackState, position: Micros) {
        if tg.guest.is_none() || matches!(state, PlaybackState::Idle | PlaybackState::Loading) {
            return;
        }
        if tg.cooldown.is_some_and(|until| Instant::now() < until) {
            return;
        }
        tg.cooldown = None;
        let local = LocalPlayback {
            pos_us: position,
            playing: playing_of(state),
            rate: tg.rate,
        };
        let Some(guest) = &tg.guest else { return };
        let actions = guest.sync_actions(local);
        tg.in_sync = guest.latest_sync().is_some() && actions.is_empty();
        let mut rate = tg.rate;
        for action in actions {
            match action {
                SyncAction::HardSeek(to) => {
                    self.send_engine(Command::Seek { to, exact: true });
                    tg.cooldown = Some(Instant::now() + SEEK_COOLDOWN);
                }
                SyncAction::NudgeRate(r) | SyncAction::SetRate(r) => {
                    rate = r;
                    self.send_engine(Command::SetRate(r));
                }
                SyncAction::MirrorPlayback { playing } => {
                    self.send_engine(if playing {
                        Command::Play
                    } else {
                        Command::Pause
                    });
                }
            }
        }
        tg.rate = rate;
        self.rate_milli.store(
            (rate * 1000.0).round() as i64,
            std::sync::atomic::Ordering::Relaxed,
        );
    }
}

/// `m:ss`, or `h:mm:ss` from an hour on.
fn clock(us: Micros) -> String {
    let total = us.max(0) / 1_000_000;
    let (h, m, s) = (total / 3600, total / 60 % 60, total % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// Display path handed to the player for a remote stream. It is never saved anywhere.
fn remote_path(name: &str) -> PathBuf {
    let bare = std::path::Path::new(name).file_name().map_or_else(
        || "Shared video".to_owned(),
        |n| n.to_string_lossy().into_owned(),
    );
    let bare: String = bare.chars().filter(|c| !c.is_control()).take(120).collect();
    let mut path = PathBuf::from(format!("synthetic://together/{bare}"));
    if path.extension().is_none() {
        path.set_extension("");
    }
    path
}
