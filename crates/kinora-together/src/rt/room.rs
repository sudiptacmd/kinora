mod transport;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender};
use iroh::EndpointId;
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
    ClosedReason, Dialect, JoinMode, JoinRejectReason, Message, MovieStream, Participant, Profile,
    RoomState, RosterDelta, ViewerQuality, Welcome,
};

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
    movie_bps: u64,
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
    /// Bitrate of the movie tier this guest plays now (0 until it says; then the room's movie).
    movie_bps: u64,
    /// How much camera this guest's link affords after voice and the movie.
    cam: CamGovernor,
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
            }),
            changes,
            audio: Pipe::new(64),
            video: Pipe::new(8),
            keyframes: Pipe::new(MAX_PARTICIPANTS),
            movie_bps,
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
                movie_bps: 0,
                cam: CamGovernor::default(),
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

    pub(crate) fn update_link(&self, id: ParticipantId, stats: LinkStats) {
        let movie_default = self.0.movie_bps;
        let participants = self.data().snapshot.participants.len();
        let mut data = self.data();
        if let Ok(host) = data.authority()
            && let Some(peer) = host.peers.get_mut(&id)
        {
            let movie = if peer.mode == JoinMode::Stream {
                if peer.movie_bps > 0 {
                    peer.movie_bps
                } else {
                    movie_default
                }
            } else {
                0
            };
            let affordable = qos::video_tier(stats, movie, participants);
            peer.cam.update(Instant::now(), affordable);
            peer.participant.route_quality = LinkStats {
                cam_limit: match peer.cam.level() {
                    Some(CamTier::High) => CamLimit::Full,
                    Some(tier) => CamLimit::Tier(tier),
                    None => CamLimit::Paused,
                },
                ..stats
            };
            data.update_roster();
            self.publish(&data);
        }
    }

    /// The movie tier a guest plays now, so the camera budget counts what it really receives.
    pub(crate) fn set_peer_movie_bps(&self, id: ParticipantId, bps: u64) {
        let mut data = self.data();
        if let Ok(peer) = data.peer_mut(id) {
            peer.movie_bps = bps;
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
            // Video already in flight is rechecked on this wake-up.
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

    fn cam_budget(&self, id: ParticipantId) -> CamBudget {
        if id.is_host() {
            // The host sends one camera stream to everyone: it follows the guest whose link
            // affords least (a guest with no room for a camera at all is simply sent none).
            let tier = match &self.role {
                Role::Host(host) => host
                    .peers
                    .values()
                    .filter(|p| p.active)
                    .filter_map(|p| p.cam.level())
                    .min()
                    .unwrap_or(CamTier::High),
                Role::Guest(_) => CamTier::High,
            };
            return CamBudget {
                tier,
                max_kbps: None,
            };
        }
        let mut cap = self.snapshot.state.cam_budget;
        if let Some(tier) = self
            .participant(id)
            .and_then(|p| p.policy)
            .and_then(|p| p.cam_cap)
            && tier < cap.tier
        {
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
        subscriptions
            .iter()
            .rev()
            .find(|s| s.participant == sender && s.kind == kind)
            .is_none_or(|s| s.wanted)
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
