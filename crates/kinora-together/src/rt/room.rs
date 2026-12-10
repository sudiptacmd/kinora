mod transport;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender};
use iroh::EndpointId;
use kinora_core::Micros;
use kinora_core::rt::consts::{KEYFRAME_REQUEST_MIN_INTERVAL_MS, MAX_PARTICIPANTS};
use kinora_core::rt::{
    AudioPacket, CamBudget, CamLimit, CamState, CamTier, EncodedVideoFrame, KeyframeRequest,
    LinkStats, MediaKind, MediaState, MicState, ParticipantId, PeerPolicy, RoomControl, RoomPolicy,
    RtError, RtResult, Subscription, Tier, VideoCodec, VideoFrameHeader,
};
use tokio::sync::{mpsc, watch};

use super::media::PeerLink;
use super::qos::{self, Bucket, CamGovernor};
use crate::protocol::{
    CameraLimits, ClosedReason, Dialect, JoinMode, JoinRejectReason, MAX_SKIP_US, Message,
    MovieStream, Participant, PlaybackAction, Profile, RoomState, RosterDelta, ViewerQuality,
    Welcome,
};

/// A guest may send this many playback requests at once, then this many per second.
const PLAYBACK_BURST: f64 = 5.0;
const PLAYBACK_PER_SECOND: f64 = 5.0;

const REJOIN_WINDOW: Duration = Duration::from_secs(60);
const KEYFRAME_INTERVAL: Duration = Duration::from_millis(KEYFRAME_REQUEST_MIN_INTERVAL_MS as u64);

/// Latest room settings and roster, shared by the transport and UI.
#[derive(Debug, Clone, PartialEq)]
pub struct RoomSnapshot {
    /// Latest host room-policy revision.
    pub state: RoomState,
    /// Ordered by the room-local participant ID.
    pub participants: Vec<Participant>,
}

/// Cloneable handle implementing the W0 media and room-control contracts.
/// Capture engines are started by the application independently of this handle.
#[derive(Debug, Clone)]
pub struct Room(Arc<Inner>);

#[derive(Debug)]
struct Inner {
    data: Mutex<Data>,
    changes: watch::Sender<RoomSnapshot>,
    audio: Pipe<AudioPacket>,
    video: Pipe<EncodedVideoFrame>,
    keyframes: Pipe<KeyframeRequest>,
    received_av_wire_bytes: AtomicU64,
    #[cfg(test)]
    test_link: Arc<qos::TestLink>,
    #[cfg(all(test, feature = "ffmpeg-tests"))]
    test_voice: Mutex<(u64, u64, Option<tokio::time::Instant>)>,
}

#[derive(Debug)]
struct Pipe<T> {
    tx: Sender<T>,
    rx: Receiver<T>,
}

impl<T> Pipe<T> {
    fn new(cap: usize) -> Self {
        let (tx, rx) = crossbeam_channel::bounded(cap);
        Self { tx, rx }
    }

    fn push(&self, item: T) {
        if let Err(crossbeam_channel::TrySendError::Full(item)) = self.tx.try_send(item) {
            let _ = self.rx.try_recv();
            let _ = self.tx.try_send(item);
        }
    }
}

#[derive(Debug)]
enum Role {
    Host(Authority),
    Guest(GuestRoom),
}

#[derive(Debug)]
struct Data {
    role: Role,
    snapshot: RoomSnapshot,
    local: MediaState,
    subscriptions: Vec<Subscription>,
    keyframes: HashMap<ParticipantId, Instant>,
    closed: bool,
    camera_budget_supported: bool,
    movie_bps: u64,
}

#[derive(Debug, Default)]
struct Authority {
    peers: BTreeMap<ParticipantId, Peer>,
    recent: HashMap<EndpointId, Recent>,
    banned: HashSet<EndpointId>,
    last_id: u8,
}

#[derive(Debug)]
struct Recent {
    until: Instant,
    participant: Participant,
    viewer_cap: Tier,
}

#[derive(Debug)]
struct Peer {
    endpoint: EndpointId,
    link: PeerLink,
    participant: Participant,
    viewer_cap: Tier,
    subscriptions: Vec<Subscription>,
    active: bool,
    mode: JoinMode,
    voice: Bucket,
    voice_frames: Bucket,
    video: Bucket,
    frames: Bucket,
    movie: MovieBudget,
    cam: CamGovernor,
    upload: CamGovernor,
    uplink_probe: Option<(Instant, u64)>,
    downlink_probe: Option<(Instant, u64)>,
    upload_limit: CamLimit,
    camera_budget_supported: bool,
    last_probe: Option<Instant>,
    /// The guest advertised `PLAYBACK_CONTROL_FEATURE`.
    control_capable: bool,
    control_tokens: f64,
    control_at: Option<Instant>,
}

#[derive(Debug)]
pub(crate) struct GuestRoom {
    pub id: Option<ParticipantId>,
    pub link: PeerLink,
    pub control: mpsc::Sender<Message>,
}

/// Cleans up admission on handshake failure, task cancellation, or disconnect.
#[derive(Debug)]
pub(crate) struct Admission {
    room: Room,
    pub id: ParticipantId,
    pub welcome: Welcome,
}

impl Drop for Admission {
    fn drop(&mut self) {
        self.room.remove(self.id);
    }
}

pub(crate) struct MovieReservation {
    room: Room,
    id: ParticipantId,
    rate: MovieRate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MovieRate {
    Original,
    Transcoded(u64),
}

#[derive(Debug, Default)]
struct MovieBudget {
    playing: Option<MovieRate>,
    opening_tiers: Vec<u64>,
    original_ranges: usize,
}

impl Drop for MovieReservation {
    fn drop(&mut self) {
        let mut data = self.room.data();
        if let Ok(peer) = data.peer_mut(self.id)
            && peer.movie.release(self.rate)
        {
            data.update_roster();
            self.room.publish(&data);
        }
    }
}

impl Room {
    fn new(role: Role, snapshot: RoomSnapshot, movie_bps: u64) -> Self {
        let changes = watch::channel(snapshot.clone()).0;
        Self(Arc::new(Inner {
            data: Mutex::new(Data {
                role,
                snapshot,
                local: MediaState::default(),
                subscriptions: Vec::new(),
                keyframes: HashMap::new(),
                closed: false,
                camera_budget_supported: false,
                movie_bps,
            }),
            changes,
            audio: Pipe::new(64),
            video: Pipe::new(8),
            keyframes: Pipe::new(MAX_PARTICIPANTS),
            received_av_wire_bytes: AtomicU64::new(0),
            #[cfg(test)]
            test_link: Arc::default(),
            #[cfg(all(test, feature = "ffmpeg-tests"))]
            test_voice: Mutex::default(),
        }))
    }

    pub(crate) fn host(movie_bps: u64) -> Self {
        Self::new(Role::Host(Authority::default()), defaults(), movie_bps)
    }

    pub(crate) fn guest(guest: GuestRoom, welcome: Option<Welcome>) -> Self {
        let snapshot = welcome.map_or_else(defaults, |w| RoomSnapshot {
            state: w.room,
            participants: w.roster,
        });
        Self::new(Role::Guest(guest), snapshot, 0)
    }

    #[cfg(test)]
    pub(crate) fn test_link(&self) -> &Arc<qos::TestLink> {
        &self.0.test_link
    }

    #[cfg(all(test, feature = "ffmpeg-tests"))]
    pub(crate) fn record_test_voice(&self, now: tokio::time::Instant) {
        let mut sample = self.0.test_voice.lock().expect("test voice");
        if let Some(last) = sample.2.replace(now) {
            sample.1 = sample.1.max(now.duration_since(last).as_millis() as u64);
        }
        sample.0 += 1;
    }

    #[cfg(all(test, feature = "ffmpeg-tests"))]
    pub(crate) fn test_voice(&self) -> (u64, u64) {
        let sample = self.0.test_voice.lock().expect("test voice");
        let trailing = sample.2.map_or(0, |at| at.elapsed().as_millis() as u64);
        (sample.0, sample.1.max(trailing))
    }

    pub(crate) fn received_av_wire_bytes(&self) -> u64 {
        self.0.received_av_wire_bytes.load(Ordering::Relaxed)
    }

    pub(crate) fn record_received_av(&self, wire_bytes: u64) {
        self.0
            .received_av_wire_bytes
            .fetch_add(wire_bytes, Ordering::Relaxed);
    }

    fn data(&self) -> MutexGuard<'_, Data> {
        self.0.data.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn publish(&self, data: &Data) {
        self.0.changes.send_if_modified(|current| {
            if *current == data.snapshot {
                return false;
            }
            current.clone_from(&data.snapshot);
            true
        });
    }

    /// Subscribe to coalesced room and roster changes.
    pub fn subscribe(&self) -> watch::Receiver<RoomSnapshot> {
        self.0.changes.subscribe()
    }

    /// ID assigned by the host, or None on a legacy guest connection.
    pub fn participant_id(&self) -> Option<ParticipantId> {
        self.data().id()
    }

    /// Change the local microphone and camera status advertised to the room.
    /// Devices remain owned by the caller. A denied device is advertised Off.
    pub fn set_my_media(&self, media: MediaState) -> RtResult<()> {
        let mut data = self.data();
        data.check_open()?;
        let id = data.id().ok_or_else(legacy)?;
        let actual = data.allowed_media(id, media);
        match &data.role {
            Role::Host(_) => {
                data.snapshot.participants[0].media = actual;
                data.local = actual;
                data.update_roster();
                self.publish(&data);
            }
            Role::Guest(guest) => {
                guest_message(guest, Message::MyMedia(actual))?;
                data.local = actual;
            }
        }
        if media.mic != actual.mic || media.cam != actual.cam {
            return Err(RtError::Denied("host disabled a requested device".into()));
        }
        Ok(())
    }

    /// Effective camera tier and optional bitrate ceiling for the local sender.
    pub fn camera_budget(&self) -> Option<CamBudget> {
        let data = self.data();
        data.id().map(|id| data.cam_budget(id))
    }

    /// Whether the local camera can be sent at all. Capture can continue for self view.
    pub fn camera_paused(&self) -> bool {
        let data = self.data();
        data.id()
            .is_some_and(|id| data.camera_limits(id).upload == CamLimit::Paused)
    }

    /// Effective movie preference and ceiling for the local viewer.
    pub fn viewer_quality(&self) -> Option<ViewerQuality> {
        let data = self.data();
        data.id()
            .and_then(|id| data.participant(id))
            .map(|p| p.quality)
    }

    /// Set the display profile of the host.
    pub fn set_host_profile(&self, mut profile: Profile) -> RtResult<()> {
        let mut data = self.data();
        data.authority()?;
        profile.sanitize("Host");
        data.snapshot.participants[0].profile = profile;
        self.publish(&data);
        Ok(())
    }

    pub(crate) fn check_admission(&self, endpoint: EndpointId) -> Result<bool, JoinRejectReason> {
        let mut data = self.data();
        if data.closed {
            return Err(JoinRejectReason::Declined);
        }
        let locked = data.snapshot.state.policy.locked;
        let Role::Host(host) = &mut data.role else {
            unreachable!()
        };
        host.check(endpoint, locked)
    }

    pub(crate) fn admit(
        &self,
        endpoint: EndpointId,
        link: PeerLink,
        dialect: Dialect,
        mut profile: Profile,
        mode: JoinMode,
        approved: bool,
    ) -> Result<Admission, JoinRejectReason> {
        let mut data = self.data();
        if data.closed {
            return Err(JoinRejectReason::Declined);
        }
        let locked = data.snapshot.state.policy.locked;
        let room_cap = data.snapshot.state.policy.max_guest_quality;
        let Role::Host(host) = &mut data.role else {
            unreachable!()
        };
        let returning = host.check(endpoint, locked)?;
        if !returning && !approved {
            return Err(JoinRejectReason::Declined);
        }
        let id = host
            .recent
            .get(&endpoint)
            .map(|recent| recent.participant.id);
        let id = id.unwrap_or_else(|| host.next_id());
        let previous = host.recent.get(&endpoint);
        profile.sanitize(&format!("Guest {}", id.0));
        let viewer_cap = previous.map_or(Tier::Original, |r| r.viewer_cap);
        let legacy = dialect == Dialect::Legacy;
        let participant = Participant {
            id,
            profile,
            legacy,
            policy: previous.and_then(|r| r.participant.policy),
            quality: ViewerQuality {
                choice: if legacy {
                    Tier::Original
                } else {
                    previous.map_or(Tier::Auto, |r| r.participant.quality.choice)
                },
                cap: movie_cap(mode, legacy, room_cap, viewer_cap),
            },
            media: MediaState::default(),
            route_quality: LinkStats::default(),
        };
        host.peers.insert(
            id,
            Peer {
                endpoint,
                link,
                participant: participant.clone(),
                viewer_cap,
                active: false,
                mode,
                subscriptions: Vec::new(),
                voice: Bucket::default(),
                voice_frames: Bucket::default(),
                video: Bucket::default(),
                frames: Bucket::default(),
                movie: MovieBudget::default(),
                cam: CamGovernor::default(),
                upload: CamGovernor::default(),
                uplink_probe: None,
                downlink_probe: None,
                upload_limit: CamLimit::Full,
                camera_budget_supported: false,
                last_probe: None,
                control_capable: false,
                control_tokens: PLAYBACK_BURST,
                control_at: None,
            },
        );
        let mut roster = data.snapshot.participants.clone();
        roster.push(participant);
        roster.sort_by_key(|p| p.id);
        let welcome = Welcome {
            participant_id: id,
            room: data.snapshot.state,
            roster,
        };
        Ok(Admission {
            room: self.clone(),
            id,
            welcome,
        })
    }

    pub(crate) fn activate(&self, id: ParticipantId) -> bool {
        let mut data = self.data();
        if data.closed {
            return false;
        }
        let Role::Host(host) = &mut data.role else {
            unreachable!()
        };
        let Some(peer) = host.peers.get_mut(&id) else {
            return false;
        };
        if host.banned.contains(&peer.endpoint) {
            return false;
        }
        peer.active = true;
        host.recent.remove(&peer.endpoint);
        data.update_roster();
        self.publish(&data);
        true
    }

    pub(crate) fn is_active(&self, id: ParticipantId) -> bool {
        let data = self.data();
        !data.closed && data.participant(id).is_some()
    }

    fn remove(&self, id: ParticipantId) {
        let mut data = self.data();
        let Role::Host(host) = &mut data.role else {
            unreachable!()
        };
        if let Some(peer) = host.peers.remove(&id) {
            if peer.active && !host.banned.contains(&peer.endpoint) {
                host.recent.insert(
                    peer.endpoint,
                    Recent {
                        until: Instant::now() + REJOIN_WINDOW,
                        participant: peer.participant,
                        viewer_cap: peer.viewer_cap,
                    },
                );
            }
            // Room-local IDs can be reused after the reconnect window.
            for peer in host.peers.values_mut() {
                peer.subscriptions.retain(|entry| entry.participant != id);
            }
            data.subscriptions.retain(|entry| entry.participant != id);
            data.keyframes.remove(&id);
            data.update_roster();
            self.publish(&data);
        }
    }

    pub(crate) fn close(&self) {
        let mut data = self.data();
        data.closed = true;
        if let Role::Host(host) = &data.role {
            for peer in host.peers.values() {
                peer.link.close(ClosedReason::Ended);
            }
        }
        self.0.changes.send_modify(|_| {});
    }

    /// A peer that is already seated dialled again (its network changed or the old path died, so
    /// the host has not noticed yet). The newcomer proved the same key, so close the old
    /// connection to let the seat go; returns whether there was a seat to evict.
    pub(crate) fn evict_stale(&self, endpoint: EndpointId) -> bool {
        let data = self.data();
        let Role::Host(host) = &data.role else {
            return false;
        };
        let mut evicted = false;
        for peer in host.peers.values().filter(|p| p.endpoint == endpoint) {
            peer.link
                .connection
                .close(0u8.into(), b"replaced by a newer connection");
            evicted = true;
        }
        evicted
    }

    /// Whether a peer with this endpoint id currently holds a seat (host only).
    pub(crate) fn is_seated(&self, endpoint: EndpointId) -> bool {
        let data = self.data();
        match &data.role {
            Role::Host(host) => host.peers.values().any(|p| p.endpoint == endpoint),
            Role::Guest(_) => false,
        }
    }

    /// Route of the connection to the guest with this endpoint id (host only).
    pub(crate) fn path_of(&self, endpoint: EndpointId) -> crate::path::PathKind {
        let data = self.data();
        match &data.role {
            Role::Host(host) => host
                .peers
                .values()
                .find(|peer| peer.endpoint == endpoint)
                .map_or(crate::path::PathKind::Unknown, |peer| {
                    crate::path::path_kind(&peer.link.connection)
                }),
            _ => crate::path::PathKind::Unknown,
        }
    }

    pub(crate) fn update_link(&self, id: ParticipantId, mut stats: LinkStats) {
        let mut data = self.data();
        if let Ok(peer) = data.peer_mut(id) {
            stats.cam_limit = peer.participant.route_quality.cam_limit;
            peer.participant.route_quality = stats;
            data.update_roster();
            self.publish(&data);
        }
    }

    pub(crate) fn set_peer_movie_bps(&self, id: ParticipantId, bps: Option<u64>) {
        let mut data = self.data();
        if let Ok(peer) = data.peer_mut(id) {
            peer.movie.playing = Some(bps.map_or(MovieRate::Original, MovieRate::Transcoded));
            data.update_roster();
            self.publish(&data);
        }
    }

    /// Reserve the assigned tier or Original range traffic before it competes with cameras.
    pub(crate) fn reserve_movie(&self, id: ParticipantId, bps: Option<u64>) -> MovieReservation {
        let mut data = self.data();
        let rate = bps.map_or(MovieRate::Original, MovieRate::Transcoded);
        if let Ok(peer) = data.peer_mut(id)
            && peer.movie.reserve(rate)
        {
            data.update_roster();
            self.publish(&data);
        }
        MovieReservation {
            room: self.clone(),
            id,
            rate,
        }
    }

    /// Voice and camera allowance for a guest considering a higher movie quality.
    pub(crate) fn incoming_av_budget_bps(&self) -> u64 {
        let data = self.data();
        let Some(id) = data.id() else { return 0 };
        let others = data
            .snapshot
            .participants
            .iter()
            .filter(|p| p.id != id && !p.legacy);
        let voice = qos::voice_budget_bps(others.clone().count());
        let cameras = others
            .filter(|p| p.media.cam == CamState::On && data.accepts(id, p.id, MediaKind::Camera))
            .count() as u64;
        voice + cameras * u64::from(data.snapshot.state.cam_budget.tier.wire_kbps()) * 1_000
    }

    /// Host only. Let guests drive playback (`true`) or return control to the host alone.
    /// Mirrored to guests like the rest of the room state.
    pub fn set_anyone_controls(&self, allow: bool) -> RtResult<()> {
        let mut data = self.data();
        data.authority()?;
        if data.snapshot.state.anyone_controls != allow {
            data.snapshot.state.anyone_controls = allow;
            data.snapshot.state.epoch += 1;
            self.publish(&data);
        }
        Ok(())
    }

    /// Whether the host currently lets guests control playback. A guest only sends
    /// requests while this is true, which no host without the feature ever reports.
    pub fn anyone_controls(&self) -> bool {
        self.data().snapshot.state.anyone_controls
    }

    pub(crate) fn enable_playback_control(&self, id: ParticipantId) {
        if let Ok(peer) = self.data().peer_mut(id) {
            peer.control_capable = true;
        }
    }

    /// Guest side: ask the host to play, pause or seek. Errors when the room does not allow it
    /// (including every host that predates the feature) so nothing unknown reaches an old host.
    pub fn request_playback(&self, action: PlaybackAction) -> RtResult<()> {
        let data = self.data();
        data.check_open()?;
        match &data.role {
            Role::Guest(guest) if data.snapshot.state.anyone_controls => {
                guest_message(guest, Message::PlaybackRequest(action))
            }
            Role::Guest(_) => Err(RtError::Denied("the host controls playback".into())),
            Role::Host(_) => Err(RtError::Denied("the host plays the file itself".into())),
        }
    }

    /// Host side validation of a guest's request. `None` means drop it silently: the policy is
    /// off, the sender is unknown, removed or never advertised the feature, or it is sending
    /// faster than a burst of 5 and 5 per second. Seeks are clamped to the movie.
    pub(crate) fn accept_playback(
        &self,
        id: ParticipantId,
        action: PlaybackAction,
        now: Instant,
        duration_us: Micros,
    ) -> Option<PlaybackAction> {
        let mut data = self.data();
        if data.closed || !data.snapshot.state.anyone_controls {
            return None;
        }
        let Role::Host(host) = &mut data.role else {
            return None;
        };
        let peer = host.peers.get_mut(&id)?;
        if !peer.active || !peer.control_capable {
            return None;
        }
        let elapsed = peer
            .control_at
            .map_or(0.0, |at| now.saturating_duration_since(at).as_secs_f64());
        peer.control_tokens =
            (peer.control_tokens + elapsed * PLAYBACK_PER_SECOND).min(PLAYBACK_BURST);
        peer.control_at = Some(now);
        if peer.control_tokens < 1.0 {
            return None;
        }
        peer.control_tokens -= 1.0;
        Some(match action {
            PlaybackAction::Seek(pos) => PlaybackAction::Seek(pos.clamp(0, duration_us.max(0))),
            PlaybackAction::Skip(delta) => {
                PlaybackAction::Skip(delta.clamp(-MAX_SKIP_US, MAX_SKIP_US))
            }
            other => other,
        })
    }

    pub(crate) fn enable_camera_budget(&self, id: ParticipantId) {
        if let Ok(peer) = self.data().peer_mut(id) {
            peer.camera_budget_supported = true;
        }
    }

    pub(crate) fn receive_camera_limits(&self, limits: Vec<CameraLimits>) {
        let mut data = self.data();
        data.camera_budget_supported = true;
        for p in &mut data.snapshot.participants {
            if let Some(limit) = limits.iter().find(|limit| limit.id == p.id) {
                p.route_quality.cam_limit = limit.download;
                p.route_quality.cam_send_limit = limit.upload;
            }
        }
        self.publish(&data);
    }

    pub(crate) fn should_probe(&self, remote: Option<ParticipantId>) -> bool {
        let data = self.data();
        match (&data.role, remote) {
            (Role::Guest(_), None) => {
                data.camera_budget_supported && data.local.cam == CamState::On
            }
            (Role::Host(host), Some(id)) => host.peers.get(&id).is_some_and(|peer| {
                peer.camera_budget_supported
                    && (peer.mode == JoinMode::SyncOnly
                        || peer.participant.route_quality.goodput_bps == 0
                        || peer.movie_is_paced(data.movie_bps))
                    && data.snapshot.participants.iter().any(|p| {
                        p.media.cam == CamState::On && data.accepts(id, p.id, MediaKind::Camera)
                    })
            }),
            _ => false,
        }
    }

    pub(crate) fn accept_probe(&self, remote: Option<ParticipantId>) -> bool {
        let mut data = self.data();
        let Some(id) = remote else {
            return data.camera_budget_supported;
        };
        let Ok(peer) = data.peer_mut(id) else {
            return false;
        };
        let now = Instant::now();
        if !peer.camera_budget_supported
            || peer
                .last_probe
                .is_some_and(|at| now.duration_since(at) < Duration::from_secs(2))
        {
            return false;
        }
        peer.last_probe = Some(now);
        true
    }

    pub(crate) fn camera_probe(&self, remote: Option<ParticipantId>, bps: u64) {
        let mut data = self.data();
        if let Some(id) = remote {
            if let Ok(peer) = data.peer_mut(id) {
                peer.uplink_probe = Some(smooth_probe(peer.uplink_probe, bps));
                data.update_roster();
                self.publish(&data);
            }
        } else if let Role::Guest(guest) = &data.role {
            let _ = guest_message(guest, Message::CameraProbeReport(bps));
        }
    }

    pub(crate) fn downlink_probe(&self, id: ParticipantId, bps: u64) {
        let mut data = self.data();
        if let Ok(peer) = data.peer_mut(id) {
            peer.downlink_probe = Some(smooth_probe(peer.downlink_probe, bps));
            data.update_roster();
            self.publish(&data);
        }
    }

    pub(crate) fn update_guest_media(&self, id: ParticipantId, media: MediaState) {
        let mut data = self.data();
        let mut media = data.allowed_media(id, media);
        media.speaking = false;
        if let Ok(peer) = data.peer_mut(id) {
            peer.participant.media = media;
            data.update_roster();
            self.publish(&data);
        }
    }

    pub(crate) fn movie_cap(&self, id: ParticipantId) -> Tier {
        self.data()
            .participant(id)
            .map_or(Tier::P360, |p| p.quality.cap)
    }

    /// The viewer's last reported downlink goodput (0 before the first report).
    ///
    /// A fresh downlink probe (measured outside the paced movie) raises it, as for the camera
    /// budget: a paced movie alone cannot show that a link has room.
    pub(crate) fn viewer_goodput(&self, id: ParticipantId) -> u64 {
        let mut data = self.data();
        let Ok(peer) = data.peer_mut(id) else {
            return 0;
        };
        let reported = peer.participant.route_quality.goodput_bps;
        let probe = peer
            .downlink_probe
            .filter(|(at, _)| at.elapsed() <= Duration::from_secs(6))
            .map_or(0, |(_, bps)| bps);
        reported.max(probe)
    }

    /// Voice streams this viewer receives: every other modern participant.
    pub(crate) fn viewer_voice_streams(&self, id: ParticipantId) -> usize {
        self.data()
            .snapshot
            .participants
            .iter()
            .filter(|p| p.id != id && !p.legacy)
            .count()
    }

    pub(crate) fn viewer_choice(&self, id: ParticipantId, choice: Tier) {
        let mut data = self.data();
        if let Ok(peer) = data.peer_mut(id) {
            peer.participant.quality.choice = choice;
            data.update_roster();
            self.publish(&data);
        }
    }

    pub(crate) fn guest_subscriptions(&self, id: ParticipantId, items: Vec<Subscription>) {
        let mut data = self.data();
        let items = data.validate_subscriptions(items);
        if let Ok(peer) = data.peer_mut(id) {
            peer.subscriptions = items;
            data.update_roster();
            self.publish(&data);
            // In-flight video also needs to recheck subscriptions when the caps stay the same.
            self.0.changes.send_modify(|_| {});
        }
    }

    pub(crate) fn receive_room(&self, state: RoomState) {
        let mut data = self.data();
        if state.epoch > data.snapshot.state.epoch {
            data.snapshot.state = state;
            data.apply_local_permissions();
            self.publish(&data);
        }
    }

    pub(crate) fn receive_roster(&self, delta: RosterDelta) -> bool {
        let mut data = self.data();
        let roster = &mut data.snapshot.participants;
        match delta {
            RosterDelta::Left(id) => {
                if id.is_host() || Some(id) == data.id() {
                    return false;
                }
                data.snapshot.participants.retain(|p| p.id != id);
                data.subscriptions.retain(|entry| entry.participant != id);
            }
            RosterDelta::Joined(p)
                if roster.len() < MAX_PARTICIPANTS && !roster.iter().any(|old| old.id == p.id) =>
            {
                roster.push(p);
                roster.sort_by_key(|p| p.id);
            }
            RosterDelta::Updated(p) => {
                let Some(old) = roster.iter_mut().find(|old| old.id == p.id) else {
                    return false;
                };
                let mut p = p;
                p.route_quality.cam_limit = old.route_quality.cam_limit;
                p.route_quality.cam_send_limit = old.route_quality.cam_send_limit;
                *old = p;
            }
            _ => return false,
        }
        data.apply_local_permissions();
        self.publish(&data);
        true
    }

    pub(crate) fn receive_policy(&self, policy: PeerPolicy) -> bool {
        let mut data = self.data();
        if Some(policy.id) != data.id() {
            return false;
        }
        if let Some(participant) = data
            .snapshot
            .participants
            .iter_mut()
            .find(|p| p.id == policy.id)
        {
            participant.policy = Some(policy);
        }
        data.apply_local_permissions();
        self.publish(&data);
        true
    }

    pub(crate) fn keyframe(&self, from: ParticipantId, req: KeyframeRequest) {
        let mut data = self.data();
        if req.participant == from
            || !data.accepts(from, req.participant, MediaKind::Camera)
            || !data.camera_enabled(req.participant)
        {
            return;
        }
        let now = Instant::now();
        if data
            .keyframes
            .get(&req.participant)
            .is_some_and(|t| now.duration_since(*t) < KEYFRAME_INTERVAL)
        {
            return;
        }
        match &data.role {
            Role::Host(_) if req.participant.is_host() => self.0.keyframes.push(req),
            Role::Host(host) => {
                let Some(peer) = host.peers.get(&req.participant) else {
                    return;
                };
                if peer.link.keyframes.try_send(req).is_err() {
                    return;
                }
            }
            Role::Guest(_) => return,
        }
        data.keyframes.insert(req.participant, now);
    }

    pub(crate) fn receive_keyframe(&self, req: KeyframeRequest) -> bool {
        if self.participant_id() != Some(req.participant) {
            return false;
        }
        self.0.keyframes.push(req);
        true
    }
}

impl MovieBudget {
    // Recompute camera limits on the first/last range only. Parallel reads belong to one movie.
    fn reserve(&mut self, rate: MovieRate) -> bool {
        match rate {
            MovieRate::Original => {
                self.original_ranges += 1;
                self.original_ranges == 1
            }
            MovieRate::Transcoded(bps) => {
                self.opening_tiers.push(bps);
                true
            }
        }
    }

    fn release(&mut self, rate: MovieRate) -> bool {
        match rate {
            MovieRate::Original => {
                self.original_ranges = self.original_ranges.saturating_sub(1);
                self.original_ranges == 0
            }
            MovieRate::Transcoded(bps) => {
                let Some(index) = self.opening_tiers.iter().position(|rate| *rate == bps) else {
                    return false;
                };
                self.opening_tiers.swap_remove(index);
                true
            }
        }
    }

    fn bps(&self, original_bps: u64) -> u64 {
        let playing_tier = match self.playing {
            Some(MovieRate::Transcoded(bps)) => Some(bps),
            _ => None,
        };
        let transcoded = playing_tier
            .into_iter()
            .chain(self.opening_tiers.iter().copied())
            .max();
        match self.playing {
            // During a down-switch the guest pauses Original reads, even if some range
            // handlers are still winding down. Budget for the tier that is opening.
            Some(MovieRate::Original) => transcoded.unwrap_or(original_bps),
            _ if self.original_ranges > 0 => original_bps.saturating_add(transcoded.unwrap_or(0)),
            _ => transcoded.unwrap_or(original_bps),
        }
    }
}

/// Fold a new camera-probe result into the last one. The probe is a few KiB, so on a slow or
/// laggy link one result swings wildly (and a timeout reports 1 bit/s): a single bad sample
/// halves the estimate instead of zeroing it, and a good one recovers it at once.
fn smooth_probe(prev: Option<(Instant, u64)>, bps: u64) -> (Instant, u64) {
    let now = Instant::now();
    let fresh = prev.filter(|(at, _)| now.duration_since(*at) <= Duration::from_secs(12));
    let bps = match fresh {
        Some((_, old)) if bps <= 1 => (old / 2).max(1),
        Some((_, old)) => bps.max(old / 4 * 3),
        None => bps,
    };
    (now, bps)
}

impl Peer {
    fn movie_bps(&self, original_bps: u64) -> u64 {
        if self.mode == JoinMode::SyncOnly {
            return 0;
        }
        self.movie.bps(original_bps)
    }

    fn movie_is_paced(&self, original_bps: u64) -> bool {
        let bps = self.movie_bps(original_bps);
        bps > 0
            && bps <= qos::SLOW_LINK_TIER_BPS
            && self.participant.route_quality.goodput_bps >= bps * 2
    }

    fn update_camera_budget(
        &mut self,
        now: Instant,
        original_bps: u64,
        voice: usize,
        cameras: usize,
    ) {
        let mut stats = self.participant.route_quality;
        if let Some((at, bps)) = self.downlink_probe
            && now.duration_since(at) <= Duration::from_secs(6)
        {
            if self.mode == JoinMode::SyncOnly || stats.goodput_bps == 0 {
                stats.goodput_bps = bps;
            } else if self.movie_is_paced(original_bps) {
                // A paced movie alone can't show that a fast link has room for a larger camera.
                stats.goodput_bps = stats.goodput_bps.max(bps);
            }
        }
        let down = qos::video_tier(stats, self.movie_bps(original_bps), voice, cameras);
        self.participant.route_quality.cam_limit = self.cam.update(now, down);
        stats.goodput_bps = self
            .uplink_probe
            .filter(|(at, _)| now.duration_since(*at) <= Duration::from_secs(6))
            .map_or(0, |(_, bps)| bps);
        self.upload_limit = self.upload.update(now, qos::video_tier(stats, 0, 1, 1));
    }
}

impl Authority {
    fn check(&mut self, endpoint: EndpointId, locked: bool) -> Result<bool, JoinRejectReason> {
        let now = Instant::now();
        self.recent.retain(|_, recent| recent.until > now);
        if self.banned.contains(&endpoint) {
            return Err(JoinRejectReason::Kicked);
        }
        let returning = self.recent.contains_key(&endpoint);
        if locked && !returning {
            return Err(JoinRejectReason::Locked);
        }
        if self.peers.values().any(|p| p.endpoint == endpoint) {
            return Err(JoinRejectReason::Declined);
        }
        if self.peers.len() >= MAX_PARTICIPANTS - 1 {
            return Err(JoinRejectReason::Full);
        }
        Ok(returning)
    }

    fn next_id(&mut self) -> ParticipantId {
        loop {
            self.last_id = self.last_id.wrapping_add(1).max(1);
            let id = ParticipantId(self.last_id);
            if !self.peers.contains_key(&id) {
                // Keep the reconnect cache bounded even under extreme churn.
                self.recent.retain(|_, v| v.participant.id != id);
                return id;
            }
        }
    }
}

impl Data {
    fn id(&self) -> Option<ParticipantId> {
        match &self.role {
            Role::Host(_) => Some(ParticipantId::HOST),
            Role::Guest(g) => g.id,
        }
    }

    fn check_open(&self) -> RtResult<()> {
        if self.closed {
            Err(RtError::Closed)
        } else {
            Ok(())
        }
    }

    fn authority(&mut self) -> RtResult<&mut Authority> {
        self.check_open()?;
        match &mut self.role {
            Role::Host(host) => Ok(host),
            Role::Guest(_) => Err(RtError::Denied(
                "only the host can change room settings".into(),
            )),
        }
    }

    fn peer_mut(&mut self, id: ParticipantId) -> RtResult<&mut Peer> {
        self.authority()?
            .peers
            .get_mut(&id)
            .ok_or_else(|| RtError::Other("unknown participant".into()))
    }

    fn participant(&self, id: ParticipantId) -> Option<&Participant> {
        self.snapshot.participants.iter().find(|p| p.id == id)
    }

    fn update_roster(&mut self) {
        let Role::Host(host) = &mut self.role else {
            return;
        };
        let previous = self.snapshot.state.cam_budget;
        self.snapshot.state.cam_budget = self.snapshot.state.policy.guest_cam_cap.map_or_else(
            || CamTier::auto_for_room_size(host.peers.values().filter(|p| p.active).count() + 1),
            |tier| CamBudget {
                tier,
                max_kbps: None,
            },
        );
        if previous != self.snapshot.state.cam_budget {
            self.snapshot.state.epoch += 1;
        }
        self.snapshot.participants.truncate(1);
        self.snapshot.participants.extend(
            host.peers
                .values()
                .filter(|p| p.active)
                .map(|p| p.participant.clone()),
        );
        let now = Instant::now();
        for peer in host
            .peers
            .values_mut()
            .filter(|p| p.active && !p.participant.legacy)
        {
            let others = self
                .snapshot
                .participants
                .iter()
                .filter(|p| p.id != peer.participant.id && !p.legacy);
            let voice = others.clone().count();
            let cameras = others
                .filter(|p| {
                    p.media.cam == CamState::On
                        && wants(&peer.subscriptions, p.id, MediaKind::Camera)
                })
                .count();
            peer.update_camera_budget(now, self.movie_bps, voice, cameras);
        }
        for participant in self.snapshot.participants.iter_mut().skip(1) {
            participant.route_quality = host.peers[&participant.id].participant.route_quality;
        }
        // Each source encodes one stream. Use the lowest tier of the routes that still
        // receive it, so forwarded guest cameras can step down as well as the host camera.
        let limits: Vec<_> = self
            .snapshot
            .participants
            .iter()
            .map(|p| {
                let Role::Host(host) = &self.role else {
                    unreachable!()
                };
                let sender = host.peers.get(&p.id);
                if sender.is_some_and(|peer| !peer.camera_budget_supported) {
                    return CamLimit::Full;
                }
                let uplink = sender.map_or(CamLimit::Full, |peer| peer.upload_limit);
                let receive_limit = host
                    .peers
                    .values()
                    .filter(|peer| self.accepts(peer.participant.id, p.id, MediaKind::Camera))
                    .map(|peer| peer.participant.route_quality.cam_limit)
                    .filter(|limit| *limit != CamLimit::Paused)
                    .min()
                    .unwrap_or(CamLimit::Full);
                uplink.min(receive_limit)
            })
            .collect();
        for (p, limit) in self.snapshot.participants.iter_mut().zip(limits) {
            p.route_quality.cam_send_limit = limit;
        }
    }

    fn allowed_media(&self, id: ParticipantId, mut media: MediaState) -> MediaState {
        if !id.is_host() {
            let room = self.snapshot.state.policy;
            let peer = self.participant(id).and_then(|p| p.policy);
            if !room.allow_mic || peer.is_some_and(|p| !p.allow_mic) {
                media.mic = MicState::Off;
                media.speaking = false;
            }
            if !room.allow_cam || peer.is_some_and(|p| !p.allow_cam) {
                media.cam = CamState::Off;
            }
        }
        media
    }

    fn apply_local_permissions(&mut self) {
        if let Some(id) = self.id() {
            self.local = self.allowed_media(id, self.local);
        }
    }

    fn camera_limits(&self, id: ParticipantId) -> CameraLimits {
        let stats = self
            .participant(id)
            .map_or(LinkStats::default(), |p| p.route_quality);
        CameraLimits {
            id,
            download: stats.cam_limit,
            upload: stats.cam_send_limit,
        }
    }

    fn cam_budget(&self, id: ParticipantId) -> CamBudget {
        let mut cap = if id.is_host() {
            CamBudget {
                tier: CamTier::High,
                max_kbps: None,
            }
        } else {
            self.snapshot.state.cam_budget
        };
        let policy_tier = self
            .participant(id)
            .and_then(|p| p.policy)
            .and_then(|p| p.cam_cap);
        let link_tier = match self.camera_limits(id).upload {
            CamLimit::Full => CamTier::High,
            CamLimit::Tier(tier) => tier,
            CamLimit::Paused => CamTier::Low,
        };
        let tier = policy_tier.unwrap_or(CamTier::High).min(link_tier);
        if tier < cap.tier {
            cap = CamBudget {
                tier,
                max_kbps: None,
            };
        }
        cap
    }

    fn camera_enabled(&self, id: ParticipantId) -> bool {
        self.allowed_media(
            id,
            MediaState {
                cam: CamState::On,
                ..MediaState::default()
            },
        )
        .cam == CamState::On
    }

    fn can_publish(&self, id: ParticipantId, kind: MediaKind) -> bool {
        let media = if self.id() == Some(id) {
            Some(self.local)
        } else {
            self.participant(id).filter(|p| !p.legacy).map(|p| p.media)
        };
        !self.closed
            && media.is_some_and(|media| {
                let allowed = self.allowed_media(id, media);
                match kind {
                    MediaKind::Voice => allowed.mic == MicState::Live,
                    MediaKind::Camera => allowed.cam == CamState::On,
                    MediaKind::Movie => false,
                }
            })
    }

    fn valid_video(&self, h: &VideoFrameHeader) -> bool {
        self.can_publish(h.sender, MediaKind::Camera)
            && h.codec == VideoCodec::Vp8
            && self.camera_limits(h.sender).upload.allows(h.tier)
            && h.tier <= self.cam_budget(h.sender).tier
            && h.width <= h.tier.width()
            && h.height <= h.tier.height()
    }

    fn accepts(&self, viewer: ParticipantId, sender: ParticipantId, kind: MediaKind) -> bool {
        if viewer == sender {
            return false;
        }
        let subscriptions = match &self.role {
            Role::Host(host) if !viewer.is_host() => {
                let Some(p) = host
                    .peers
                    .get(&viewer)
                    .filter(|p| p.active && !p.participant.legacy)
                else {
                    return false;
                };
                &p.subscriptions
            }
            _ => &self.subscriptions,
        };
        wants(subscriptions, sender, kind)
    }

    fn validate_subscriptions(&self, mut items: Vec<Subscription>) -> Vec<Subscription> {
        items.retain(|s| self.participant(s.participant).is_some());
        items
    }
}

impl RoomControl for Room {
    fn policy(&self) -> RoomPolicy {
        self.data().snapshot.state.policy
    }

    fn set_policy(&self, policy: RoomPolicy) -> RtResult<()> {
        self.change_policy(|p| *p = policy)
    }

    fn set_locked(&self, locked: bool) -> RtResult<()> {
        self.change_policy(|p| p.locked = locked)
    }

    fn set_peer_policy(&self, policy: PeerPolicy) -> RtResult<()> {
        let mut data = self.data();
        let room = data.snapshot.state.policy;
        let peer = data.peer_mut(policy.id)?;
        peer.participant.policy = Some(policy);
        apply_guest_policy(peer, room);
        data.update_roster();
        self.publish(&data);
        Ok(())
    }

    fn kick(&self, id: ParticipantId) -> RtResult<()> {
        let mut data = self.data();
        let host = data.authority()?;
        let peer = host
            .peers
            .get_mut(&id)
            .ok_or_else(|| RtError::Other("unknown participant".into()))?;
        host.banned.insert(peer.endpoint);
        peer.active = false;
        peer.link.close(ClosedReason::Kicked);
        data.update_roster();
        self.publish(&data);
        Ok(())
    }

    fn set_viewer_quality_cap(&self, id: ParticipantId, cap: Tier) -> RtResult<()> {
        let mut data = self.data();
        let room_cap = data.snapshot.state.policy.max_guest_quality;
        let peer = data.peer_mut(id)?;
        peer.viewer_cap = ceiling(cap);
        peer.participant.quality.cap = movie_cap(
            peer.mode,
            peer.participant.legacy,
            room_cap,
            peer.viewer_cap,
        );
        data.update_roster();
        self.publish(&data);
        Ok(())
    }

    fn set_my_quality(&self, choice: Tier) -> RtResult<()> {
        let data = self.data();
        data.check_open()?;
        match &data.role {
            Role::Guest(guest) => guest_message(guest, Message::ViewerChoice(choice)),
            Role::Host(_) => Err(RtError::Denied("the host plays the original file".into())),
        }
    }
}

impl Room {
    fn change_policy(&self, update: impl FnOnce(&mut RoomPolicy)) -> RtResult<()> {
        let mut data = self.data();
        let mut policy = data.snapshot.state.policy;
        update(&mut policy);
        let host = data.authority()?;
        for peer in host.peers.values_mut() {
            apply_guest_policy(peer, policy);
        }
        if policy != data.snapshot.state.policy {
            data.snapshot.state.policy = policy;
            data.snapshot.state.epoch += 1;
            data.update_roster();
            self.publish(&data);
        }
        Ok(())
    }
}

fn apply_guest_policy(peer: &mut Peer, room: RoomPolicy) {
    let policy = peer.participant.policy;
    let media = &mut peer.participant.media;
    if !room.allow_mic || policy.is_some_and(|p| !p.allow_mic) {
        media.mic = MicState::Off;
        media.speaking = false;
    }
    if !room.allow_cam || policy.is_some_and(|p| !p.allow_cam) {
        media.cam = CamState::Off;
    }
    peer.participant.quality.cap = movie_cap(
        peer.mode,
        peer.participant.legacy,
        room.max_guest_quality,
        peer.viewer_cap,
    );
}

fn movie_cap(mode: JoinMode, legacy: bool, room_cap: Tier, viewer_cap: Tier) -> Tier {
    if mode == JoinMode::SyncOnly || legacy {
        return Tier::Original;
    }
    ceiling(room_cap).min(viewer_cap)
}

fn ceiling(tier: Tier) -> Tier {
    if tier == Tier::Auto {
        Tier::Original
    } else {
        tier
    }
}

fn defaults() -> RoomSnapshot {
    RoomSnapshot {
        state: RoomState {
            epoch: 0,
            policy: RoomPolicy::default(),
            cam_budget: CamTier::auto_for_room_size(1),
            movie_stream: MovieStream::Original,
            anyone_controls: false,
        },
        participants: vec![Participant {
            id: ParticipantId::HOST,
            profile: Profile {
                name: "Host".into(),
                color: [0x82, 0x8d, 0xd6],
            },
            media: MediaState::default(),
            route_quality: LinkStats::default(),
            legacy: false,
            quality: ViewerQuality {
                choice: Tier::Original,
                cap: Tier::Original,
            },
            policy: None,
        }],
    }
}

fn wants(subscriptions: &[Subscription], sender: ParticipantId, kind: MediaKind) -> bool {
    subscriptions
        .iter()
        .rev()
        .find(|s| s.participant == sender && s.kind == kind)
        .is_none_or(|s| s.wanted)
}

fn legacy() -> RtError {
    RtError::Unsupported("Host runs an older Kinora; voice and video are unavailable".into())
}

fn guest_message(guest: &GuestRoom, message: Message) -> RtResult<()> {
    guest.id.ok_or_else(legacy)?;
    guest
        .control
        .try_send(message)
        .map_err(|error| match error {
            mpsc::error::TrySendError::Closed(_) => RtError::Closed,
            mpsc::error::TrySendError::Full(_) => RtError::Other("room control queue full".into()),
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn original_ranges_reserve_one_movie_alongside_the_playing_tier() {
        let mut budget = MovieBudget {
            playing: Some(MovieRate::Transcoded(900_000)),
            ..MovieBudget::default()
        };
        let original_bps = 3_000_000;
        assert!(budget.reserve(MovieRate::Transcoded(900_000)));
        assert_eq!(budget.bps(original_bps), 900_000);
        assert!(budget.reserve(MovieRate::Original));
        assert!(!budget.reserve(MovieRate::Original));
        assert_eq!(budget.bps(original_bps), 3_900_000);
        assert!(!budget.release(MovieRate::Original));
        assert_eq!(budget.bps(original_bps), 3_900_000);
        assert!(budget.release(MovieRate::Original));
        assert_eq!(budget.bps(original_bps), 900_000);

        budget.playing = Some(MovieRate::Original);
        assert!(budget.release(MovieRate::Transcoded(900_000)));
        assert_eq!(budget.bps(original_bps), original_bps);
    }

    #[test]
    fn opening_a_tier_replaces_the_original_budget_until_it_ends() {
        let mut budget = MovieBudget {
            playing: Some(MovieRate::Original),
            ..MovieBudget::default()
        };
        let original_bps = 3_000_000;
        assert!(budget.reserve(MovieRate::Original));
        assert_eq!(budget.bps(original_bps), original_bps);
        assert!(budget.reserve(MovieRate::Transcoded(546_000)));
        assert_eq!(budget.bps(original_bps), 546_000);
        assert!(budget.release(MovieRate::Original));
        assert_eq!(budget.bps(original_bps), 546_000);
        assert!(budget.release(MovieRate::Transcoded(546_000)));
        assert_eq!(budget.bps(original_bps), original_bps);
    }

    #[test]
    fn lock_reconnect_window_and_ban_are_checked_before_admission() {
        let endpoint = iroh::SecretKey::from_bytes(&[9; 32]).public();
        let mut host = Authority::default();
        assert_eq!(host.check(endpoint, true), Err(JoinRejectReason::Locked));
        let participant = defaults().participants.remove(0);
        host.recent.insert(
            endpoint,
            Recent {
                until: Instant::now() + REJOIN_WINDOW,
                participant,
                viewer_cap: Tier::Original,
            },
        );
        assert_eq!(host.check(endpoint, true), Ok(true));
        host.recent.get_mut(&endpoint).unwrap().until = Instant::now();
        assert_eq!(host.check(endpoint, true), Err(JoinRejectReason::Locked));
        assert_eq!(host.check(endpoint, false), Ok(false));
        host.banned.insert(endpoint);
        assert_eq!(host.check(endpoint, false), Err(JoinRejectReason::Kicked));
    }

    #[test]
    fn guest_permissions_can_only_narrow_room_policy_and_leave_host_exempt() {
        let room = Room::host(0);
        let mut data = room.data();
        data.snapshot.state.policy.allow_mic = false;
        let id = ParticipantId(1);
        let mut viewer = data.snapshot.participants[0].clone();
        viewer.id = id;
        viewer.policy = Some(PeerPolicy {
            id,
            allow_mic: true,
            allow_cam: false,
            cam_cap: Some(CamTier::Low),
        });
        data.snapshot.participants.push(viewer);
        let active = MediaState {
            mic: MicState::Live,
            cam: CamState::On,
            speaking: true,
        };
        assert_eq!(data.allowed_media(id, active), MediaState::default());
        assert_eq!(data.allowed_media(ParticipantId::HOST, active), active);
        assert_eq!(data.cam_budget(id).tier, CamTier::Low);
        assert_eq!(
            movie_cap(JoinMode::Stream, false, Tier::P480, Tier::P720),
            Tier::P480
        );
        assert_eq!(
            movie_cap(JoinMode::SyncOnly, false, Tier::P480, Tier::P720),
            Tier::Original
        );
    }

    #[test]
    fn playback_requests_need_the_policy_and_a_known_guest() {
        let room = Room::host(0);
        let now = Instant::now();
        let who = ParticipantId(3);
        assert!(
            room.accept_playback(who, PlaybackAction::Play, now, 10)
                .is_none()
        );
        room.set_anyone_controls(true).unwrap();
        assert!(room.anyone_controls());
        assert!(
            room.accept_playback(who, PlaybackAction::Play, now, 10)
                .is_none()
        );
        assert!(
            room.accept_playback(ParticipantId::HOST, PlaybackAction::Play, now, 10)
                .is_none()
        );
    }

    #[test]
    fn stale_policy_epochs_do_not_roll_back_room_settings() {
        let room = Room::host(0);
        let initial = room.subscribe().borrow().state;
        room.set_locked(true).unwrap();
        let locked = room.subscribe().borrow().state;
        assert!(locked.epoch > initial.epoch);
        room.receive_room(initial);
        assert_eq!(room.subscribe().borrow().state, locked);
        room.set_locked(true).unwrap();
        assert_eq!(room.subscribe().borrow().state.epoch, locked.epoch);
    }
}
