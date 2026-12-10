//! Watch Together glue: host and guest flows on top of `kinora-together`, kept out of `app.rs`.
//!
//! Nothing here blocks the UI thread: sessions start with `host_async`/`join_async`, results and
//! events are collected with `try_take`/`try_recv` when the handle's wake channel fires, and the
//! only timers run while a room is active (1 s host heartbeat while playing, 400 ms guest sync).

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use iced::futures::StreamExt;
use iced::{Subscription, Task};
use kinora_core::{Command, PlaybackState};
use kinora_media::ReadSeek;
use kinora_together::CodeStatus;
use kinora_together::{
    ChangeKind, ConnectionQuality, GuestHandle, GuestUiEvent, HostHandle, HostUiEvent, JoinMode,
    LinkState, LocalPlayback, NetworkChange, NetworkMode, PeerId, Pending, PlaybackAction,
    PrefetchConfig, ReadCanceller, RelayChoice, Route, TogetherService,
};

use super::{App, Message, View};
use crate::room::{self, ChatError, CodeView, HostSync, Phase, Quality, Room, SEEK_COOLDOWN};
use crate::{bg, urls};

const HOST_HEARTBEAT: Duration = Duration::from_secs(1);
const GUEST_TICK: Duration = Duration::from_millis(400);
/// The guest checks the download rate every this many ticks.
const BANDWIDTH_EVERY: u32 = 12;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Wake {
    Starting,
    Joining,
    Host,
    Guest,
    /// A network change the host asked for finished.
    Net,
}

/// What the host changes about the network of the running room.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum NetEdit {
    Mode(NetworkMode),
    Relay(RelayChoice),
}

#[derive(Debug, Clone)]
pub enum Msg {
    /// The host switches relay or network mode while the room runs.
    Net(NetEdit),
    Wake(Wake),
    HostTick,
    GuestTick,
    /// The first fragment of a requested quality tier arrived (or failed).
    TierReady(kinora_together::rt::movie::MovieSwitch, super::tier::Slot),
    /// The joining guest measured its link and chose how to open the movie.
    StartPlanned(u64, super::tier::PlanSlot),
    Start,
    Join,
    TicketInput(String),
    Paste,
    Pasted(Option<String>),
    /// Copy the full `kinora1-...` ticket.
    CopyInvite,
    /// Copy the 8-digit room code.
    CopyCode,
    Allow(String),
    Deny(String),
    Send,
    React(usize),
    TogglePicker,
    /// End the room (host) or leave it (guest), also cancels a start or join in progress.
    End,
}

/// The remote file waiting to be handed to the engine.
pub(super) struct RemoteOpen {
    reader: Box<dyn ReadSeek + Send>,
    size: u64,
    pub(super) canceller: Option<ReadCanceller>,
    /// Open this transcoded tier instead of the original (a guest joining on a slow link).
    pub(super) live: Option<crate::engine::LiveOpen>,
}

/// What `KINORA_DEBUG_TOGETHER` asked for (debug builds only; used for two-instance tests).
#[cfg(debug_assertions)]
#[derive(Default)]
struct DebugPlan {
    host: bool,
    join: Option<String>,
    chat: Option<String>,
    chat_sent: bool,
    /// Send a reaction once playback reaches this position (seconds), so a screenshot catches it floating.
    react_at: Option<f64>,
    picker: bool,
    /// `fake-host` / `fake-guest`: a populated room with no network, for screenshots.
    fake: Option<bool>,
}

pub struct State {
    pub room: Room,
    pub ticket_input: String,
    pub error: Option<&'static str>,
    pub picker: bool,
    service: TogetherService,
    pub(super) generation: u64,
    starting: Option<Pending<HostHandle>>,
    joining: Option<(Pending<GuestHandle>, Option<PathBuf>)>,
    host: Option<HostHandle>,
    pub(super) guest: Option<GuestHandle>,
    peers: HashMap<String, PeerId>,
    host_sync: HostSync,
    /// The rate the local player really runs at (the host's rate plus temporary drift nudges).
    rate: f64,
    cooldown: Option<Instant>,
    pub(super) remote: Option<RemoteOpen>,
    /// The tier chosen at join would not open: reopen the original file.
    pub(super) fallback_original: bool,
    pub(super) tier: super::tier::TierState,
    /// Chat and reactions with their room-local author (v2 hosts).
    authored: Option<tokio::sync::broadcast::Receiver<kinora_together::protocol::AuthoredSocial>>,
    pub(super) ticks: u32,
    /// Guest: movie time already fetched, for the seek bar (empty outside a streaming guest room).
    pub prefetched: Vec<(kinora_core::Micros, kinora_core::Micros)>,
    /// Guest: the last `reconnect_epoch` handled.
    epoch: u64,
    /// Host: a relay or mode switch in flight.
    net_pending: Option<Pending<NetworkChange>>,
    /// Turns the connection's byte and packet counters into speeds and recent loss.
    link_meter: kinora_core::rt::LinkMeter,
    #[cfg(debug_assertions)]
    debug: DebugPlan,
}

// A manual impl: the handles must never print the ticket.
impl std::fmt::Debug for State {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("together::State")
            .field("phase", &self.room.phase)
            .finish_non_exhaustive()
    }
}

impl State {
    pub fn new(
        tuning: kinora_together::NetTuning,
        prefetch: PrefetchConfig,
        code_server: &str,
    ) -> Self {
        let network = if std::env::var_os("KINORA_TOGETHER_LOOPBACK").is_some_and(|v| v == "1") {
            NetworkMode::Loopback
        } else {
            NetworkMode::RelayAndDirect
        };
        Self {
            room: Room::default(),
            ticket_input: String::new(),
            error: None,
            picker: false,
            service: TogetherService::with_network(network)
                .with_tuning(tuning)
                .with_prefetch(prefetch)
                .with_auto_reconnect(true)
                .with_code_server(code_server),
            generation: 0,
            starting: None,
            joining: None,
            host: None,
            guest: None,
            peers: HashMap::new(),
            host_sync: HostSync::default(),
            rate: 1.0,
            cooldown: None,
            remote: None,
            fallback_original: false,
            tier: super::tier::TierState::default(),
            authored: None,
            ticks: 0,
            prefetched: Vec::new(),
            epoch: 0,
            net_pending: None,
            link_meter: kinora_core::rt::LinkMeter::default(),
            #[cfg(debug_assertions)]
            debug: debug_plan(),
        }
    }

    /// New rooms use `tuning`; a room being hosted also takes the new send cap at once.
    pub(super) fn apply_tuning(&mut self, tuning: kinora_together::NetTuning) {
        self.service = self.service.clone().with_tuning(tuning);
        if let Some(host) = &self.host {
            host.movie().set_send_cap(tuning);
        }
    }

    /// Debug screenshots: a populated room without any network.
    #[cfg(debug_assertions)]
    pub(super) fn debug_fake_room(&mut self, host: bool) {
        if self.debug.fake.is_none() {
            return;
        }
        let now = Instant::now();
        let ago = |s: u64| now.checked_sub(Duration::from_secs(s)).unwrap_or(now);
        let room = &mut self.room;
        if host {
            room.started("kinora1-debug".into(), "Movie Night.mkv".into());
            room.code = CodeView::Ready("4821-7730".into());
            room.guest_in("p1".into(), "p1", false);
            room.guest_in("p2".into(), "p2", true);
            room.request("p3".into(), "p3".into(), false);
            room.net = Some((NetworkMode::RelayAndDirect, RelayChoice::Europe));
        } else {
            room.joined("Movie Night.mkv".into(), false, "host".into());
            room.in_sync = true;
            // Two fetched stretches on the seek bar (the sample clip is 8 s long).
            self.prefetched = vec![(0, 3_200_000), (4_600_000, 6_400_000)];
            room.quality = Some(Quality {
                path: kinora_core::rt::LinkPath::Direct,
                direct: Some(true),
                rtt_ms: Some(42),
                buffered_bytes: 48 * 1_048_576,
                link: kinora_core::rt::LinkRates {
                    up_bps: 120_000,
                    down_bps: 6_400_000,
                    loss: 0.0,
                },
            });
        }
        for (who, you, text, secs) in [
            ("Guest 1", false, "Ready when you are", 190),
            ("You", true, "Starting now", 120),
            ("Guest 2", false, "This is the good part", 12),
        ] {
            room.chat.push(room::ChatLine {
                who: who.into(),
                you,
                text: text.into(),
                at: ago(secs),
            });
        }
    }

    /// New guest sessions fetch this far ahead, and one in progress changes at once.
    pub(super) fn apply_prefetch(&mut self, prefetch: PrefetchConfig) {
        self.service = self.service.clone().with_prefetch(prefetch);
        if let Some(guest) = &self.guest {
            guest.set_prefetch(prefetch);
        }
    }

    /// The panel should be visible from the start (scripted two-instance runs).
    #[cfg(debug_assertions)]
    pub fn debug_active(&self) -> bool {
        self.debug.host || self.debug.join.is_some() || self.debug.fake.is_some()
    }

    /// Debug screenshots wait until the room has what the scenario needs.
    #[cfg(debug_assertions)]
    pub fn shot_ready(&self) -> bool {
        if self.debug.fake.is_some() {
            !self.room.chat.is_empty()
        } else if self.debug.host {
            !self.room.people.is_empty() && !self.room.chat.is_empty()
        } else if self.debug.join.is_some() {
            self.room.guest() && self.room.in_sync && !self.room.chat.is_empty()
        } else {
            true
        }
    }
}

fn code_view(status: CodeStatus) -> CodeView {
    match status {
        CodeStatus::Off => CodeView::Off,
        CodeStatus::Publishing => CodeView::Pending,
        CodeStatus::Ready(code) => CodeView::Ready(code.to_string()),
        CodeStatus::Failed => CodeView::Failed,
    }
}

#[cfg(debug_assertions)]
fn debug_plan() -> DebugPlan {
    let mut plan = DebugPlan {
        chat: std::env::var("KINORA_DEBUG_CHAT").ok(),
        react_at: std::env::var("KINORA_DEBUG_REACT_AT")
            .ok()
            .and_then(|v| v.parse().ok()),
        picker: std::env::var_os("KINORA_DEBUG_PICKER").is_some(),
        ..DebugPlan::default()
    };
    match std::env::var("KINORA_DEBUG_TOGETHER").ok().as_deref() {
        Some("host") => plan.host = true,
        Some("fake-host") => plan.fake = Some(true),
        Some("fake-guest") => plan.fake = Some(false),
        Some(other) => plan.join = other.strip_prefix("join:").map(|t| t.trim().to_owned()),
        None => {}
    }
    plan
}

/// A wake channel as a subscription identity (one stream per handle and kind).
struct WakeRx {
    rx: async_channel::Receiver<()>,
    kind: Wake,
    pub(super) generation: u64,
}

impl Hash for WakeRx {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.kind.hash(state);
        self.generation.hash(state);
    }
}

fn wake_stream(
    rx: async_channel::Receiver<()>,
    kind: Wake,
    generation: u64,
) -> Subscription<Message> {
    Subscription::run_with(
        WakeRx {
            rx,
            kind,
            generation,
        },
        |w| {
            let kind = w.kind;
            w.rx.clone()
                .map(move |()| Message::Together(Msg::Wake(kind)))
        },
    )
}

fn quality_of(q: &ConnectionQuality) -> Quality {
    Quality {
        path: q.path,
        direct: match q.route {
            Route::Direct => Some(true),
            Route::Relay => Some(false),
            Route::Unknown => None,
        },
        rtt_ms: q
            .path_rtt
            .map(|d| u32::try_from(d.as_millis()).unwrap_or(u32::MAX))
            .or_else(|| {
                u32::try_from(q.clock.rtt_us / 1000)
                    .ok()
                    .filter(|ms| *ms > 0)
            }),
        buffered_bytes: q.buffered_ahead_bytes,
        link: kinora_core::rt::LinkRates::default(),
    }
}

fn mbps(bps: u64) -> f64 {
    bps as f64 / 1_000_000.0
}

/// Display path handed to the player for a remote stream. It is never saved anywhere.
fn remote_path(name: &str) -> PathBuf {
    let bare = Path::new(name).file_name().map_or_else(
        || "Shared video".to_owned(),
        |n| n.to_string_lossy().into_owned(),
    );
    let bare: String = bare.chars().filter(|c| !c.is_control()).take(120).collect();
    let mut path = PathBuf::from(format!("synthetic://together/{bare}"));
    // A shared file must not be routed to the photo viewer by its extension.
    if kinora_image::media_kind(&path) == Some(kinora_image::MediaKind::Photo)
        || path.extension().is_none()
    {
        path.set_extension("");
    }
    path
}

pub fn is_remote_path(path: &Path) -> bool {
    path.to_string_lossy().starts_with("synthetic://together/")
}

impl App {
    fn together_toast(&mut self, text: impl Into<String>) {
        self.toast = Some((text.into(), Instant::now()));
    }

    /// The local file the user is playing, if any (a candidate for sync-only joins and for hosting).
    fn local_file(&self) -> Option<PathBuf> {
        let path = self.current.clone()?;
        (self.view == View::Player
            && self.info.is_some()
            && !urls::is_url(&path)
            && !urls::looks_like_uri(&path)
            && path.is_file())
        .then_some(path)
    }

    /// The live room's handle and whether I host it (for the real-time engines).
    pub(super) fn room_handle(&self) -> Option<(kinora_together::rt::Room, bool)> {
        if let Some(host) = &self.tg.host {
            Some((host.room(), true))
        } else {
            self.tg.guest.as_ref().map(|g| (g.room(), false))
        }
    }

    pub(super) fn guest_movie(&self) -> Option<kinora_together::rt::movie::GuestMovie> {
        self.tg.guest.as_ref().and_then(GuestHandle::movie)
    }

    /// Host: serve per-viewer quality tiers from the shared file (probe off the UI thread).
    fn install_movie_encoder(&mut self) {
        let (Some(host), Some(path)) = (&self.tg.host, self.current.clone()) else {
            return;
        };
        let movie = host.movie();
        std::thread::spawn(
            move || match kinora_media::transcode::Transcoder::probe(&path) {
                Ok(t) => {
                    if let Err(error) = movie.install(std::sync::Arc::new(t)) {
                        tracing::warn!(%error, "movie tiers unavailable");
                    }
                }
                Err(error) => tracing::warn!(%error, "movie tiers unavailable"),
            },
        );
    }

    // ---- gates and hooks called from app.rs ----------------------------------------------------

    /// Guests follow the host, so their transport controls do nothing. True when `msg` was swallowed.
    pub(super) fn together_gate(&mut self, msg: &Message) -> bool {
        if !self.tg.room.view_only() {
            return false;
        }
        use crate::keymap::Action as A;
        if self.guest_may_control() {
            if let Some(action) = self.guest_request_for(msg) {
                self.send_playback_request(action);
                return true;
            }
            // The scrub preview is local; only releasing the bar asks the host to move.
            if matches!(msg, Message::SeekStart(_) | Message::SeekDrag(_)) {
                return false;
            }
        } else if let Message::SeekEnd(_, hover) = msg {
            // A scrub that began while control was on must not stay stuck when it is revoked.
            self.hover_seek = *hover;
            self.scrubbing = false;
        }
        let blocked = match msg {
            Message::TogglePause
            | Message::SeekStart(_)
            | Message::SeekDrag(_)
            | Message::SeekEnd(..)
            | Message::SeekChapter(_)
            | Message::SeekBy(_)
            | Message::SetRate(_)
            | Message::Next
            | Message::Prev => true,
            Message::Extra(m) => matches!(
                m,
                super::ExtraMsg::ChapterPrev
                    | super::ExtraMsg::ChapterNext
                    | super::ExtraMsg::AbLoop
                    | super::ExtraMsg::ResumeStartOver
            ),
            Message::Key(key, mods) if !self.kb_recording() => matches!(
                self.keymap.lookup(self.key_scope(), key, *mods),
                Some(
                    A::PlayPause
                        | A::SeekBack
                        | A::SeekForward
                        | A::SeekBackLarge
                        | A::SeekForwardLarge
                        | A::FrameBack
                        | A::FrameForward
                        | A::SpeedDown
                        | A::SpeedUp
                        | A::SpeedReset
                )
            ),
            _ => false,
        };
        if blocked {
            self.together_toast("The host controls playback.");
        }
        blocked
    }

    /// The host lets this guest play, pause and seek right now. Read from the live room, so a
    /// host turning it off takes effect on the next click.
    pub(crate) fn guest_may_control(&self) -> bool {
        self.tg.room.view_only() && self.tg.guest.as_ref().is_some_and(GuestHandle::can_control)
    }

    /// What a transport message means as a request to the host, if it is one.
    fn guest_request_for(&mut self, msg: &Message) -> Option<PlaybackAction> {
        use crate::keymap::Action as A;
        let skip = |seconds: i64| Some(PlaybackAction::Skip(seconds * 1_000_000));
        match msg {
            Message::TogglePause => Some(self.guest_toggle()),
            Message::SeekEnd(f, hover) => {
                self.hover_seek = *hover;
                self.scrubbing = false;
                let to = (f.clamp(0.0, 1.0) as f64 * self.duration() as f64) as i64;
                Some(PlaybackAction::Seek(to))
            }
            Message::SeekChapter(to) => Some(PlaybackAction::Seek(*to)),
            Message::SeekBy(seconds) => skip(*seconds),
            Message::Key(key, mods) if !self.kb_recording() => {
                match self.keymap.lookup(self.key_scope(), key, *mods)? {
                    A::PlayPause => Some(self.guest_toggle()),
                    A::SeekBack => skip(-5),
                    A::SeekForward => skip(5),
                    A::SeekBackLarge => skip(-60),
                    A::SeekForwardLarge => skip(60),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// Explicit play or pause from what the host last said, so two guests clicking together
    /// do not cancel each other out.
    fn guest_toggle(&self) -> PlaybackAction {
        let playing = self
            .tg
            .guest
            .as_ref()
            .and_then(GuestHandle::latest_sync)
            .map_or_else(
                || self.playing(),
                |sync| {
                    matches!(
                        sync.state,
                        PlaybackState::Playing | PlaybackState::Buffering
                    )
                },
            );
        if playing {
            PlaybackAction::Pause
        } else {
            PlaybackAction::Play
        }
    }

    fn send_playback_request(&mut self, action: PlaybackAction) {
        let Some(guest) = &self.tg.guest else { return };
        if let Err(error) = guest.request_playback(action) {
            tracing::debug!(%error, "playback request not sent");
            self.together_toast("The host controls playback.");
        }
    }

    /// Host: do what an allowed guest asked on the host's own player. The normal sync broadcast
    /// then moves every guest. Returns the toast text.
    fn apply_playback_request(&mut self, who: &str, action: PlaybackAction) -> String {
        match action {
            PlaybackAction::Play => {
                self.cmd(Command::Play);
                format!("{who} resumed")
            }
            PlaybackAction::Pause => {
                self.cmd(Command::Pause);
                format!("{who} paused")
            }
            PlaybackAction::Seek(to) => {
                let to = to.clamp(0, self.duration().max(0));
                self.cmd(Command::Seek { to, exact: true });
                format!("{who} jumped to {}", super::fmt_time(to))
            }
            PlaybackAction::Skip(delta) => {
                self.cmd(Command::SeekRelative(delta));
                let seconds = delta.abs() / 1_000_000;
                let way = if delta < 0 { "back" } else { "forward" };
                format!("{who} skipped {way} {seconds} s")
            }
        }
    }

    /// Opening something else would break the room. True when the request was refused.
    pub(super) fn together_block_open(&mut self) -> bool {
        if self.tg.room.hosting() || self.tg.room.guest() || self.tg.room.phase == Phase::Starting {
            let text = if self.tg.room.guest() {
                "Leave the room to open something else."
            } else {
                "End the room before opening another file."
            };
            self.together_toast(text);
            return true;
        }
        false
    }

    /// Called from `open_media` in place of `engine.open`: remote streams go through the reader hook.
    pub(super) fn together_engine_open(&mut self, path: &Path) {
        match self.tg.remote.take() {
            Some(remote) if is_remote_path(path) => {
                let cancel = remote
                    .canceller
                    .map(|c| Box::new(move || c.cancel()) as Box<dyn Fn() + Send>);
                match remote.live {
                    Some(live) => self.engine.open_live(path, live, cancel),
                    None => {
                        self.engine
                            .open_reader(path, (remote.reader, Some(remote.size)), cancel);
                    }
                }
            }
            _ => self.engine.open(path),
        }
    }

    /// A player option for the recents list: remote streams are never remembered.
    pub fn together_is_remote(&self) -> bool {
        self.current.as_deref().is_some_and(is_remote_path)
    }

    pub(super) fn together_on_opened(&mut self) {
        // A new file has new timing: publish again at once.
        self.tg.host_sync.reset();
        self.tier_on_opened();
        #[cfg(debug_assertions)]
        if self.tg.debug.host && self.tg.room.phase == Phase::Idle {
            self.start_room();
        }
    }

    pub(super) fn together_boot_task(&mut self) -> Task<Message> {
        #[cfg(debug_assertions)]
        {
            if self.tg.debug_active() {
                self.together_open = true;
            }
            if let Some(ticket) = self.tg.debug.join.take() {
                self.tg.ticket_input = ticket;
                return Task::done(Message::Together(Msg::Join));
            }
        }
        Task::none()
    }

    /// Runs after every update: prunes reactions and publishes host state changes.
    pub(super) fn together_post(&mut self) -> Task<Message> {
        if !self.tg.room.active() {
            return Task::none();
        }
        self.tg.room.prune(self.now);
        self.debug_chat();
        if self.tg.room.hosting() {
            self.host_publish(false);
        }
        Task::none()
    }

    pub(super) fn together_close(&mut self) {
        if let Some(guest) = &self.tg.guest
            && let Some(canceller) = guest.read_canceller()
        {
            canceller.cancel();
        }
        self.tg.host = None;
        self.tg.guest = None;
    }

    // ---- subscriptions -------------------------------------------------------------------------

    pub(super) fn together_subscription(&self) -> Vec<Subscription<Message>> {
        let tg = &self.tg;
        let mut subs = Vec::new();
        if let Some(pending) = &tg.starting {
            subs.push(wake_stream(pending.wake(), Wake::Starting, tg.generation));
        }
        if let Some((pending, _)) = &tg.joining {
            subs.push(wake_stream(pending.wake(), Wake::Joining, tg.generation));
        }
        if let Some(host) = &tg.host {
            subs.push(wake_stream(host.wake(), Wake::Host, tg.generation));
            if let Some(pending) = &tg.net_pending {
                subs.push(wake_stream(pending.wake(), Wake::Net, tg.generation));
            }
            if self.playing() {
                subs.push(
                    iced::time::every(HOST_HEARTBEAT).map(|_| Message::Together(Msg::HostTick)),
                );
            }
        }
        if let Some(guest) = &tg.guest {
            subs.push(wake_stream(guest.wake(), Wake::Guest, tg.generation));
            subs.push(iced::time::every(GUEST_TICK).map(|_| Message::Together(Msg::GuestTick)));
        }
        if !tg.room.reactions.is_empty() {
            subs.push(iced::time::every(Duration::from_millis(33)).map(Message::Tick));
        }
        subs
    }

    // ---- messages ------------------------------------------------------------------------------

    pub(super) fn update_together(&mut self, msg: Msg) -> Task<Message> {
        match msg {
            Msg::Wake(Wake::Starting) => self.finish_start(),
            Msg::Wake(Wake::Joining) => return self.finish_join(),
            Msg::Wake(Wake::Host) => self.drain_host(),
            Msg::Wake(Wake::Guest) => return self.drain_guest(),
            Msg::Wake(Wake::Net) => self.finish_net_change(),
            Msg::Net(edit) => self.change_network(edit),
            Msg::HostTick => self.host_publish(true),
            Msg::GuestTick => return self.guest_tick(),
            Msg::TierReady(request, slot) => self.tier_ready(request, slot),
            Msg::StartPlanned(generation, slot) => {
                return self.tier_start_planned(generation, slot);
            }
            Msg::Start => self.start_room(),
            Msg::Join => self.join_room(),
            Msg::TicketInput(text) => {
                self.tg.ticket_input = text;
                self.tg.error = None;
            }
            Msg::Paste => {
                return iced::clipboard::read().map(|text| Message::Together(Msg::Pasted(text)));
            }
            Msg::Pasted(text) => {
                if let Some(text) = text {
                    self.tg.ticket_input = text.trim().to_owned();
                    self.tg.error = None;
                }
            }
            Msg::CopyInvite => {
                if let Some(ticket) = self.tg.room.ticket.clone() {
                    self.together_toast("Invite copied. Send it to your friend.");
                    return iced::clipboard::write(ticket);
                }
            }
            Msg::CopyCode => {
                if let CodeView::Ready(code) = self.tg.room.code.clone() {
                    self.together_toast("Room code copied. Send it to your friend.");
                    return iced::clipboard::write(code);
                }
            }
            Msg::Allow(id) => self.answer_join(&id, true),
            Msg::Deny(id) => self.answer_join(&id, false),
            Msg::Send => self.send_chat(),
            Msg::React(i) => self.send_reaction(i),
            Msg::TogglePicker => self.tg.picker = !self.tg.picker,
            Msg::End => return self.end_room(None),
        }
        Task::none()
    }

    // ---- host ----------------------------------------------------------------------------------

    fn start_room(&mut self) {
        if self.tg.room.active() {
            return;
        }
        let Some(path) = self.local_file() else {
            self.together_toast("Open a video from your computer first, then start a room.");
            return;
        };
        match self.tg.service.host_async(&path, self.duration()) {
            Ok(pending) => {
                self.tg.generation += 1;
                self.tg.starting = Some(pending);
                self.tg.room.begin_start();
            }
            Err(error) => self.together_toast(format!("Couldn't start the room. {error}")),
        }
    }

    fn finish_start(&mut self) {
        let Some(result) = self.tg.starting.as_ref().and_then(Pending::try_take) else {
            return;
        };
        self.tg.starting = None;
        match result {
            Ok(host) => {
                let name = host.file_meta().name.clone();
                self.tg.room.started(host.ticket().to_owned(), name);
                self.tg.room.code = code_view(host.code_status());
                self.tg.room.net =
                    Some(host.network()).filter(|(mode, _)| *mode != NetworkMode::Loopback);
                self.tg.host_sync.reset();
                self.tg.generation += 1;
                #[cfg(debug_assertions)]
                if let Some(path) = std::env::var_os("KINORA_DEBUG_TICKET_FILE") {
                    // Debug builds only: lets a second instance pick the ticket up in scripted tests.
                    let _ = std::fs::write(path, host.ticket());
                    tracing::info!(ticket = host.ticket(), "debug: watch together ticket");
                }
                tracing::info!("watch together room started");
                self.tg.host = Some(host);
                self.install_movie_encoder();
                self.warn_host_bandwidth();
            }
            Err(error) => {
                tracing::warn!(%error, "watch together start failed");
                self.tg.room.reset();
                self.together_toast(format!("Couldn't start the room. {error}"));
            }
        }
    }

    /// Host: switch the relay or the network mode of the running room.
    fn change_network(&mut self, edit: NetEdit) {
        let Some(host) = &self.tg.host else { return };
        if self.tg.net_pending.is_some() {
            self.together_toast("Still applying the last network change.");
            return;
        }
        let (mode, relay) = host.network();
        if mode == NetworkMode::Loopback {
            return;
        }
        let (mode, relay) = match edit {
            NetEdit::Mode(mode) => (mode, relay),
            NetEdit::Relay(relay) => (mode, relay),
        };
        if (mode, relay) == host.network() {
            return;
        }
        match host.set_network_async(mode, relay) {
            Ok(pending) => {
                // A new generation so the wake subscription follows this pending result.
                self.tg.generation += 1;
                self.tg.net_pending = Some(pending);
                self.tg.room.net_busy = true;
            }
            Err(error) => self.together_toast(format!("Couldn't change the network. {error}")),
        }
    }

    fn finish_net_change(&mut self) {
        let Some(result) = self.tg.net_pending.as_ref().and_then(Pending::try_take) else {
            return;
        };
        self.tg.net_pending = None;
        self.tg.room.net_busy = false;
        match result {
            // `NetworkChanged` already refreshed the ticket and said what happened.
            Ok(change) => {
                self.tg.room.ticket = Some(change.ticket);
                self.tg.room.net = Some((change.network, change.relay));
            }
            Err(error) => {
                tracing::warn!(%error, "watch together network change failed");
                self.together_toast(format!("Couldn't change the network. {error}"));
            }
        }
    }

    fn warn_host_bandwidth(&mut self) {
        let (Some(host), Some(mbit)) = (&self.tg.host, self.cfg.together_upload_mbps) else {
            return;
        };
        self.tg.room.warning = host.bandwidth_warning((mbit * 1_000_000.0) as u64).map(|w| {
            format!(
                "Your upload ({:.1} Mbit/s) may be too slow for smooth streaming. About {:.1} Mbit/s is needed.",
                mbps(w.available_bps),
                mbps(w.required_bps)
            )
        });
    }

    fn drain_host(&mut self) {
        let mut toasts = Vec::new();
        let mut rejoin = false;
        let mut requests = Vec::new();
        {
            let State {
                host, room, peers, ..
            } = &mut self.tg;
            let Some(host) = host else { return };
            let now = Instant::now();
            while let Some(event) = host.try_recv() {
                match event {
                    HostUiEvent::JoinRequest { peer, mode } => {
                        let id = peer.to_string();
                        peers.insert(id.clone(), peer);
                        room.request(id, peer.short(), mode == JoinMode::SyncOnly);
                        #[cfg(debug_assertions)]
                        if std::env::var("KINORA_DEBUG_TOGETHER").as_deref() == Ok("host") {
                            host.approve(peer);
                            room.take_prompt(&peer.to_string());
                        }
                    }
                    HostUiEvent::JoinCancelled { peer } => {
                        let id = peer.to_string();
                        room.take_prompt(&id);
                        if !room.people.iter().any(|p| p.id == id) {
                            peers.remove(&id);
                        }
                    }
                    HostUiEvent::Joined { peer, mode } => {
                        let id = peer.to_string();
                        room.guest_in(id.clone(), &peer.short(), mode == JoinMode::SyncOnly);
                        peers.insert(id.clone(), peer);
                        toasts.push(format!("{} joined", room.label_of(&id, &peer.short())));
                        rejoin = true;
                    }
                    HostUiEvent::Left { peer } => {
                        let id = peer.to_string();
                        if let Some(label) = room.guest_out(&id) {
                            toasts.push(format!("{label} left"));
                        }
                        peers.remove(&id);
                    }
                    HostUiEvent::Chat { peer, text } => {
                        let label = room.label_of(&peer.to_string(), &peer.short());
                        room.push_chat(label, false, text, now);
                    }
                    HostUiEvent::Reaction { peer: _, emoji } => room.add_reaction(emoji, now),
                    HostUiEvent::Code(status) => room.code = code_view(status),
                    HostUiEvent::NetworkChanged(change) => {
                        // The old ticket is stale: guests need the one for the new addresses.
                        room.ticket = Some(change.ticket.clone());
                        room.net = Some((change.network, change.relay));
                        room.net_busy = false;
                        toasts.push(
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
                    HostUiEvent::PlaybackRequest {
                        peer,
                        participant,
                        action,
                    } => {
                        let who = self.rt.part(participant.0).map_or_else(
                            || room.label_of(&peer.to_string(), &peer.short()),
                            |p| p.name.clone(),
                        );
                        requests.push((who, action));
                    }
                }
            }
        }
        for (who, action) in requests {
            if self.view == View::Player && self.info.is_some() {
                let toast = self.apply_playback_request(&who, action);
                toasts.push(toast);
            }
        }
        if rejoin {
            // Give the newcomer the current state right away.
            self.tg.host_sync.reset();
        }
        if let Some(text) = toasts.pop() {
            self.together_toast(text);
        }
        self.debug_chat();
    }

    fn answer_join(&mut self, id: &str, allow: bool) {
        self.tg.room.take_prompt(id);
        let Some(peer) = self.tg.peers.get(id).copied() else {
            return;
        };
        let Some(host) = &self.tg.host else { return };
        let delivered = if allow {
            host.approve(peer)
        } else {
            host.deny(peer)
        };
        if !delivered {
            self.together_toast("That request is no longer waiting.");
        }
        if !allow {
            self.tg.peers.remove(id);
        }
    }

    /// Publish the host's playback state. `force` sends even when nothing changed (heartbeat).
    fn host_publish(&mut self, force: bool) {
        if self.view != View::Player || self.info.is_none() {
            return;
        }
        let (pos, rate, playing, now) = (
            self.engine.position(),
            self.rate,
            self.playing(),
            Instant::now(),
        );
        if !force && !self.tg.host_sync.changed(pos, playing, rate, now) {
            return;
        }
        let Some(host) = &self.tg.host else { return };
        let state = if playing {
            PlaybackState::Playing
        } else {
            PlaybackState::Paused
        };
        match host.broadcast_sync(state, pos, rate) {
            Ok(_) => self.tg.host_sync.record(pos, playing, rate, now),
            Err(error) => tracing::debug!(%error, "watch together sync not sent"),
        }
    }

    // ---- guest ---------------------------------------------------------------------------------

    fn join_room(&mut self) {
        if self.tg.room.active() {
            return;
        }
        let ticket = self.tg.ticket_input.trim().to_owned();
        if ticket.is_empty() {
            self.tg.error = Some("Enter the room code or paste the invite your friend sent you.");
            return;
        }
        if TogetherService::validate_ticket(&ticket).is_err() {
            self.tg.error =
                Some("That code doesn't look right. Check it or copy the invite again.");
            return;
        }
        let candidate = self.local_file();
        match self.tg.service.join_async(&ticket, candidate.clone()) {
            Ok(pending) => {
                self.tg.generation += 1;
                self.tg.joining = Some((pending, candidate));
                self.tg.room.begin_join();
                self.tg.ticket_input.clear();
                self.tg.error = None;
            }
            Err(error) => self.together_toast(format!("Couldn't join. {error}")),
        }
    }

    fn finish_join(&mut self) -> Task<Message> {
        let Some((result, candidate)) = self
            .tg
            .joining
            .as_ref()
            .and_then(|(p, c)| p.try_take().map(|r| (r, c.clone())))
        else {
            return Task::none();
        };
        self.tg.joining = None;
        let guest = match result {
            Ok(guest) => guest,
            Err(error) => {
                tracing::warn!(%error, "watch together join failed");
                self.tg.room.reset();
                self.together_toast(format!("Couldn't join the room. {error}"));
                return Task::none();
            }
        };
        let meta = guest.file_meta().clone();
        let mode = guest.mode();
        self.tg.authored = guest
            .legacy_notice()
            .is_none()
            .then(|| guest.subscribe_authored_social());
        self.tg.generation += 1;
        self.tier_reset();
        self.tg.epoch = 0;
        self.tg.prefetched.clear();
        self.tg.rate = self.rate;
        self.tg.cooldown = None;
        self.tg
            .room
            .joined(meta.name.clone(), mode == JoinMode::SyncOnly, "host".into());
        tracing::info!(
            sync_only = mode == JoinMode::SyncOnly,
            "joined a watch together room"
        );
        match mode {
            JoinMode::SyncOnly if self.local_file() == candidate && candidate.is_some() => {
                self.tg.guest = Some(guest);
                self.together_toast("Joined. Playing your copy in sync with the host.");
                Task::none()
            }
            JoinMode::SyncOnly => {
                self.tg.guest = Some(guest);
                self.together_toast("The file changed while joining.");
                self.end_room(None)
            }
            JoinMode::Stream => {
                let Some(reader) = guest.take_remote_reader() else {
                    self.tg.room.reset();
                    self.together_toast("The host's video could not be opened.");
                    return Task::none();
                };
                self.tg.remote = Some(RemoteOpen {
                    reader: Box::new(reader),
                    size: meta.size,
                    canceller: guest.read_canceller(),
                    live: None,
                });
                self.tg.guest = Some(guest);
                self.tg.tier.join_started = Some(Instant::now());
                // Measure the link first: on a slow one the original must never be opened.
                match self.tier_plan_start() {
                    Some(plan) => plan,
                    None => self.open_joined_stream(&meta.name),
                }
            }
        }
    }

    /// Hand the joined stream to the player: the tier chosen at join, or the original file.
    pub(super) fn open_joined_stream(&mut self, name: &str) -> Task<Message> {
        let task = self.open_media(remote_path(name));
        if self.tg.remote.take().is_some() {
            // The player refused to open it.
            return Task::batch([task, self.end_room(None)]);
        }
        task
    }

    /// The tier chosen at join would not open: stream the original instead.
    fn reopen_original(&mut self) -> Task<Message> {
        let Some(guest) = &self.tg.guest else {
            return Task::none();
        };
        let (Some(reader), name) = (guest.fresh_original(), guest.file_meta().name.clone()) else {
            return self.end_room(Some("The host's video could not be opened."));
        };
        self.tg.remote = Some(RemoteOpen {
            canceller: Some(reader.canceller()),
            size: reader.len(),
            reader: Box::new(reader),
            live: None,
        });
        self.open_joined_stream(&name)
    }

    fn drain_guest(&mut self) -> Task<Message> {
        let mut evaluate = false;
        let mut gone = false;
        {
            let State {
                guest,
                room,
                authored,
                ..
            } = &mut self.tg;
            let Some(guest) = guest else {
                return Task::none();
            };
            let now = Instant::now();
            while let Some(event) = guest.try_recv() {
                match event {
                    GuestUiEvent::Sync(_) => evaluate = true,
                    // A v2 host names the author; those arrive below with their names.
                    GuestUiEvent::Chat(text) if authored.is_none() => {
                        room.push_chat("Host", false, text, now);
                    }
                    GuestUiEvent::Reaction(emoji) if authored.is_none() => {
                        room.add_reaction(emoji, now);
                    }
                    GuestUiEvent::Chat(_) | GuestUiEvent::Reaction(_) => {}
                    GuestUiEvent::Disconnected => gone = true,
                }
            }
            if let Some(feed) = authored {
                use kinora_together::SocialMessage;
                loop {
                    let social = match feed.try_recv() {
                        Ok(social) => social,
                        Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => continue,
                        Err(_) => break,
                    };
                    match social.message {
                        SocialMessage::Chat(text) => {
                            let name = self
                                .rt
                                .part(social.author.0)
                                .map_or_else(|| "Guest".to_owned(), |p| p.name.clone());
                            room.push_chat(name, false, text, now);
                        }
                        SocialMessage::Reaction(emoji) => room.add_reaction(emoji, now),
                    }
                }
            }
        }
        if gone {
            return self.end_room(Some("The host ended the room."));
        }
        if evaluate {
            self.guest_evaluate();
        }
        self.debug_chat();
        Task::none()
    }

    fn guest_tick(&mut self) -> Task<Message> {
        if std::mem::take(&mut self.tg.fallback_original) {
            return self.reopen_original();
        }
        self.tg.ticks = self.tg.ticks.wrapping_add(1);
        self.guest_evaluate();
        let state = self.guest_movie().and_then(|m| m.state());
        if let Some(state) = state
            && let Some(toast) = self.rt.apply_movie_state(&state)
        {
            self.together_toast(toast);
        }
        let tier = self.tier_tick();
        let mut reopen = None;
        if let Some(guest) = &self.tg.guest {
            let link = guest.link_state();
            self.tg.room.reconnecting = matches!(link, LinkState::Reconnecting { .. });
            let epoch = guest.reconnect_epoch();
            if epoch != self.tg.epoch && link == LinkState::Connected {
                self.tg.epoch = epoch;
                reopen = Some(guest.file_meta().name.clone());
            }
            if !self.tg.room.sync_only {
                let ranges = guest.buffered_ranges();
                if ranges != self.tg.prefetched {
                    self.tg.prefetched = ranges;
                }
                self.tg.room.disk_limited = guest.prefetch_status().is_some_and(|s| s.disk_limited);
            }
            let conn = guest.quality();
            let mut quality = quality_of(&conn);
            quality.link = self.tg.link_meter.observe(
                std::time::Instant::now(),
                &kinora_core::rt::LinkStats {
                    tx_bytes: conn.tx_bytes,
                    rx_bytes: conn.rx_bytes,
                    sent_packets: conn.sent_packets,
                    lost_packets: conn.lost_packets,
                    ..Default::default()
                },
            );
            self.tg.room.quality = Some(quality);
            if self.tg.ticks.is_multiple_of(BANDWIDTH_EVERY) {
                // On a lower tier the movie needs less than the original: no warning.
                let original = self.tg.tier.is_original();
                self.tg.room.warning = guest.bandwidth_warning().filter(|_| original).map(|w| {
                    format!(
                        "Your connection ({:.1} Mbit/s) may be too slow for smooth playback. About {:.1} Mbit/s is needed.",
                        mbps(w.available_bps),
                        mbps(w.required_bps)
                    )
                });
            }
        }
        match reopen {
            Some(name) => Task::batch([tier, self.resume_after_reconnect(&name)]),
            None => tier,
        }
    }

    /// The connection came back on a new link: hand the player the new reader. The movie is
    /// reopened and the next host update seeks it to the synced position, so nobody has to press
    /// anything. What was already downloaded is served from the on-disk cache.
    fn resume_after_reconnect(&mut self, name: &str) -> Task<Message> {
        let Some(guest) = &self.tg.guest else {
            return Task::none();
        };
        self.tg.authored = guest
            .legacy_notice()
            .is_none()
            .then(|| guest.subscribe_authored_social());
        self.tg.prefetched.clear();
        if self.tg.room.sync_only {
            return Task::none();
        }
        let Some(reader) = guest.take_remote_reader() else {
            return self.end_room(Some("Lost the connection to the host."));
        };
        let remote = RemoteOpen {
            size: guest.file_meta().size,
            canceller: guest.read_canceller(),
            reader: Box::new(reader),
            live: None,
        };
        self.tg.remote = Some(remote);
        self.tier_reset();
        self.tg.cooldown = None;
        self.open_joined_stream(name)
    }

    /// Compare the local player with the host and apply the corrections in order.
    fn guest_evaluate(&mut self) {
        if self.view != View::Player || self.info.is_none() {
            return;
        }
        if self.tier_holding() {
            return;
        }
        if self.tg.cooldown.is_some_and(|until| Instant::now() < until) {
            return;
        }
        self.tg.cooldown = None;
        let Some(guest) = &self.tg.guest else { return };
        let local = LocalPlayback {
            pos_us: self.engine.position(),
            playing: self.playing(),
            rate: self.tg.rate,
        };
        let actions = guest.sync_actions(local);
        self.tg.room.in_sync = guest.latest_sync().is_some() && actions.is_empty();
        if actions.is_empty() {
            return;
        }
        let applied = room::translate(&actions, self.tg.rate);
        for command in applied.commands {
            self.engine.command(command);
        }
        if let Some(to) = applied.seek_to {
            self.position = to;
            self.tg.cooldown = Some(Instant::now() + SEEK_COOLDOWN);
        }
        self.tg.rate = applied.rate;
        if let Some(rate) = applied.host_rate {
            self.rate = rate;
        }
        self.sync_engine();
    }

    // ---- shared --------------------------------------------------------------------------------

    fn send_chat(&mut self) {
        let text = match Room::compose(&self.chat_input) {
            Ok(text) => text,
            Err(ChatError::Empty) => return,
            Err(ChatError::TooLong) => {
                self.together_toast(format!(
                    "Messages can be up to {} characters.",
                    room::CHAT_MAX
                ));
                return;
            }
        };
        let result = match (&self.tg.host, &self.tg.guest) {
            (Some(host), _) => host.send_chat(text.clone()),
            (_, Some(guest)) => guest.send_chat(text.clone()),
            _ => return,
        };
        match result {
            Ok(()) => {
                self.tg.room.push_chat("You", true, text, Instant::now());
                self.chat_input.clear();
            }
            Err(error) => self.together_toast(format!("Message not sent. {error}")),
        }
    }

    fn send_reaction(&mut self, index: usize) {
        let Some(emoji) = room::REACTIONS.get(index) else {
            return;
        };
        let result = match (&self.tg.host, &self.tg.guest) {
            (Some(host), _) => host.send_reaction(*emoji),
            (_, Some(guest)) => guest.send_reaction(*emoji),
            _ => return,
        };
        match result {
            Ok(()) => self
                .tg
                .room
                .add_reaction((*emoji).to_owned(), Instant::now()),
            Err(error) => self.together_toast(format!("Reaction not sent. {error}")),
        }
        self.tg.picker = false;
    }

    /// Debug scenario: send one chat message and a reaction once somebody is on the other end.
    fn debug_chat(&mut self) {
        #[cfg(debug_assertions)]
        {
            let connected = if self.tg.host.is_some() {
                !self.tg.room.people.is_empty()
            } else {
                self.tg.room.guest()
            };
            if connected
                && !self.tg.debug.chat_sent
                && let Some(text) = self.tg.debug.chat.clone()
            {
                self.tg.debug.chat_sent = true;
                self.chat_input = text;
                self.send_chat();
            }
            if let Some(at) = self.tg.debug.react_at
                && connected
                && self.position as f64 >= at * 1e6
            {
                self.tg.debug.react_at = None;
                self.send_reaction(5);
                self.tg.picker = self.tg.debug.picker;
            }
        }
    }

    /// Leave or end the room, or cancel a start or join in progress.
    fn end_room(&mut self, reason: Option<&str>) -> Task<Message> {
        let was_guest = self.tg.room.guest();
        let stream = was_guest && !self.tg.room.sync_only;
        let mut task = Task::none();
        if let Some(remote) = self.tg.remote.take()
            && let Some(canceller) = remote.canceller
        {
            canceller.cancel();
        }
        self.tg.starting = None;
        self.tg.joining = None;
        self.tg.host = None;
        self.tg.net_pending = None;
        self.tg.prefetched.clear();
        if let Some(guest) = self.tg.guest.take() {
            if let Some(canceller) = guest.read_canceller() {
                canceller.cancel();
            }
            task = Task::perform(bg::run(move || guest.leave()), |result| {
                if let Some(Err(error)) = result {
                    tracing::debug!(%error, "watch together leave");
                }
                Message::Noop
            });
        }
        self.tg.generation += 1;
        self.tier_reset();
        self.tg.authored = None;
        self.tg.peers.clear();
        self.tg.host_sync.reset();
        self.tg.cooldown = None;
        self.tg.picker = false;
        self.tg.room.reset();
        if stream {
            self.stop_stream();
        } else if was_guest {
            // The local copy keeps playing at the host's last speed; give the user their own back.
            self.engine.command(Command::SetRate(self.rate));
        }
        if let Some(reason) = reason {
            self.together_toast(reason);
        }
        task
    }

    /// The remote video is gone: back to the home screen.
    fn stop_stream(&mut self) {
        self.engine.close();
        self.state = PlaybackState::Idle;
        self.view = View::Home;
        self.current = None;
        self.info = None;
        self.frame_size = None;
        self.video_opened_at = None;
        self.title.clear();
        self.position = 0;
        self.buffered = 0;
        self.queue.clear();
        self.chapter_starts.clear();
        self.menu = super::Menu::None;
        self.refresh_timecode();
    }
}
