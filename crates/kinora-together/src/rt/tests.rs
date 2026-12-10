use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use bytes::Bytes;
use iroh::endpoint::{PortmapperConfig, presets};
use iroh::{Endpoint, RelayMode};
use kinora_core::rt::{
    AudioFlags, AudioPacket, CamState, CamTier, EncodedVideoFrame, KeyframeRequest, MediaKind,
    MediaState, MediaTransport, MicState, ParticipantId, PeerPolicy, RoomControl, RtError,
    Subscription, Tier, VideoCodec, VideoFrameHeader,
};
use tokio::sync::watch;
use tokio::time::{sleep, timeout};

use super::{Room, RoomSnapshot};
use crate::protocol::media::{encode_audio, encode_video_header};
use crate::protocol::{
    ALPN, CAMERA_BUDGET_FEATURE, ClosedReason, Dialect, FileMeta, JoinMode, JoinRejectReason,
    JoinRequestV2, LEGACY_ALPN, MOVED_CLOSE_CODE, Message, PLAYBACK_CONTROL_FEATURE,
    PREFETCH_FEATURE, PlaybackAction, Profile, Range, SocialMessage, TICKET_FEATURE,
};
use crate::rt::movie::MOVIE_FEATURE;
use crate::session::{CLOCK_SAMPLES, bind_endpoint, decode_ticket, encode_ticket};
use crate::{Error, GuestOptions, GuestSession, HostEvent, HostSession, NetworkMode};

const TIMEOUT: Duration = Duration::from_secs(3);
const LIVE: MediaState = MediaState {
    mic: MicState::Live,
    cam: CamState::On,
    speaking: false,
};

struct Clip(PathBuf);

impl Clip {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let name = format!(
            "kinora-rt-{}-{}.bin",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let path = std::env::temp_dir().join(name);
        fs::write(&path, b"fake movie bytes").unwrap();
        Self(path)
    }
}

impl Drop for Clip {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn options() -> GuestOptions {
    GuestOptions {
        network: NetworkMode::Loopback,
        ..GuestOptions::default()
    }
}

async fn latest(room: &Room, predicate: impl Fn(&RoomSnapshot) -> bool) -> RoomSnapshot {
    let mut snapshots = room.subscribe();
    snapshot_when(&mut snapshots, predicate).await
}

async fn snapshot_when(
    snapshots: &mut watch::Receiver<RoomSnapshot>,
    predicate: impl Fn(&RoomSnapshot) -> bool,
) -> RoomSnapshot {
    timeout(TIMEOUT, snapshots.wait_for(predicate))
        .await
        .unwrap()
        .unwrap()
        .clone()
}

async fn receive<T: Send + 'static>(queue: crossbeam_channel::Receiver<T>) -> T {
    tokio::task::spawn_blocking(move || queue.recv_timeout(TIMEOUT).unwrap())
        .await
        .unwrap()
}

fn audio(sender: ParticipantId, seq: u16) -> AudioPacket {
    AudioPacket {
        sender,
        seq,
        ts_20ms: 3,
        flags: AudioFlags {
            vad: true,
            ..AudioFlags::default()
        },
        opus: vec![1; 60],
    }
}

fn video(sender: ParticipantId, seq: u32) -> EncodedVideoFrame {
    EncodedVideoFrame {
        header: VideoFrameHeader {
            sender,
            seq,
            timestamp_us: 10,
            codec: VideoCodec::Vp8,
            keyframe: false,
            tier: CamTier::Low,
            width: 320,
            height: 180,
        },
        payload: Bytes::from_static(b"opaque image"),
    }
}

#[tokio::test]
async fn lock_reconnect_kick_and_quality_choices() {
    let clip = Clip::new();
    let approvals = Arc::new(AtomicUsize::new(0));
    let approve = Arc::clone(&approvals);
    let host = HostSession::bind(&clip.0, 1_000_000, NetworkMode::Loopback, move |_| {
        approve.fetch_add(1, Ordering::Relaxed);
        async { true }
    })
    .await
    .unwrap();
    let mut events = host.subscribe_events();
    let room = host.room();
    let ticket = host.ticket().unwrap();
    let profile = Profile {
        name: format!("  viewer\n{}  ", "é".repeat(40)),
        color: [1, 2, 3],
    };

    room.set_locked(true).unwrap();
    assert!(matches!(
        GuestSession::connect(&ticket, options()).await,
        Err(Error::JoinRefused(JoinRejectReason::Locked))
    ));
    assert_eq!(approvals.load(Ordering::Relaxed), 0);
    room.set_locked(false).unwrap();
    let viewer = GuestSession::connect_with_profile(&ticket, options(), profile.clone(), None)
        .await
        .unwrap();
    assert_eq!(viewer.dialect(), Dialect::V2);
    let id = viewer.room().participant_id().unwrap();
    let key = viewer.reconnect_key();
    assert!(matches!(
        timeout(TIMEOUT, events.recv()).await.unwrap().unwrap(),
        HostEvent::Joined(_)
    ));
    let initial = latest(&room, |s| s.participants.iter().any(|p| p.id == id)).await;
    let name = &initial
        .participants
        .iter()
        .find(|p| p.id == id)
        .unwrap()
        .profile
        .name;
    assert_eq!(name.chars().count(), 32);
    assert!(!name.contains('\n'));

    room.set_locked(true).unwrap();
    room.set_viewer_quality_cap(id, Tier::P720).unwrap();
    viewer.room().set_my_quality(Tier::P1080).unwrap();
    let snapshot = latest(&viewer.room(), |s| {
        s.state.policy.locked
            && s.participants.iter().any(|p| {
                p.id == id && p.quality.choice == Tier::P1080 && p.quality.cap == Tier::P720
            })
    })
    .await;
    assert!(snapshot.state.epoch > initial.state.epoch);
    assert_eq!(
        viewer.room().viewer_quality().unwrap().selection(),
        Tier::P720
    );
    assert!(matches!(
        viewer.room().set_locked(false),
        Err(RtError::Denied(_))
    ));
    assert!(viewer.legacy_notice().is_none());

    viewer.leave().await.unwrap();
    assert!(matches!(
        timeout(TIMEOUT, events.recv()).await.unwrap().unwrap(),
        HostEvent::Left(_)
    ));
    let viewer =
        GuestSession::connect_with_profile(&ticket, options(), profile.clone(), Some(key.clone()))
            .await
            .unwrap();
    assert_eq!(viewer.room().participant_id(), Some(id));
    assert_eq!(
        viewer.room().viewer_quality().unwrap().selection(),
        Tier::P720
    );
    assert_eq!(approvals.load(Ordering::Relaxed), 1);
    latest(&room, |s| s.participants.iter().any(|p| p.id == id)).await;
    room.kick(id).unwrap();
    timeout(TIMEOUT, viewer.disconnected()).await.unwrap();
    assert_eq!(viewer.closed_reason(), Some(ClosedReason::Kicked));
    assert!(matches!(
        GuestSession::connect_with_profile(&ticket, options(), profile, Some(key)).await,
        Err(Error::JoinRefused(JoinRejectReason::Kicked))
    ));
    assert_eq!(approvals.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn relays_to_subscribers_and_enforces_sender_identity_and_policy() {
    let clip = Clip::new();
    let host = HostSession::bind(&clip.0, 1_000_000, NetworkMode::Loopback, |_| async {
        true
    })
    .await
    .unwrap();
    let ticket = host.ticket().unwrap();
    let alice = GuestSession::connect(&ticket, options()).await.unwrap();
    let bob = GuestSession::connect(&ticket, options()).await.unwrap();
    let host_room = host.room();
    let source = alice.room();
    let subscriber = bob.room();
    let from = source.participant_id().unwrap();
    let to = subscriber.participant_id().unwrap();
    latest(&host_room, |s| s.participants.len() == 3).await;

    source.set_my_media(LIVE).unwrap();
    let live = |snapshot: &RoomSnapshot| {
        snapshot
            .participants
            .iter()
            .any(|p| p.id == from && p.media == LIVE)
    };
    latest(&subscriber, live).await;

    source.send_audio(audio(ParticipantId::HOST, 1)).unwrap();
    source.send_video(video(ParticipantId::HOST, 1)).unwrap();
    assert_eq!(receive(subscriber.audio_rx()).await, audio(from, 1));
    assert_eq!(receive(subscriber.video_rx()).await, video(from, 1));
    assert_eq!(receive(host_room.audio_rx()).await, audio(from, 1));
    assert_eq!(receive(host_room.video_rx()).await, video(from, 1));
    assert!(source.audio_rx().is_empty());

    // A valid header cannot impersonate another participant. Guest chat author is host-assigned.
    alice
        .connection()
        .send_datagram(encode_audio(&audio(to, 2)).unwrap())
        .unwrap();
    let mut authored = bob.subscribe_authored_social();
    let message = SocialMessage::Chat("ready".into());
    alice.send_social(message.clone()).unwrap();
    let event = timeout(TIMEOUT, authored.recv()).await.unwrap().unwrap();
    assert_eq!((event.author, event.message), (from, message));
    assert!(subscriber.audio_rx().is_empty());

    let req = KeyframeRequest { participant: from };
    subscriber.request_keyframe(req).unwrap();
    host_room.request_keyframe(req).unwrap();
    assert_eq!(receive(source.keyframe_requests()).await, req);
    sleep(Duration::from_millis(100)).await;
    assert!(source.keyframe_requests().is_empty());

    subscriber
        .set_subscriptions(vec![Subscription {
            participant: from,
            kind: MediaKind::Camera,
            wanted: false,
        }])
        .unwrap();
    // The authored chat arrives after the ordered subscription update is processed.
    let mut source_social = alice.subscribe_authored_social();
    bob.send_social(SocialMessage::Chat("hide camera".into()))
        .unwrap();
    timeout(TIMEOUT, source_social.recv())
        .await
        .unwrap()
        .unwrap();
    source.send_audio(audio(from, 6)).unwrap();
    assert_eq!(receive(subscriber.audio_rx()).await.seq, 6);
    assert_eq!(receive(host_room.audio_rx()).await.seq, 6);
    source.send_video(video(from, 2)).unwrap();
    assert_eq!(receive(host_room.video_rx()).await.header.seq, 2);
    sleep(Duration::from_millis(80)).await;
    assert!(subscriber.video_rx().is_empty());

    host_room
        .set_peer_policy(PeerPolicy {
            id: from,
            allow_mic: false,
            allow_cam: true,
            cam_cap: Some(CamTier::Low),
        })
        .unwrap();
    let off = |s: &RoomSnapshot| {
        s.participants
            .iter()
            .any(|p| p.id == from && p.media.mic == MicState::Off)
    };
    latest(&source, off).await;
    assert!(matches!(
        source.send_audio(audio(from, 3)),
        Err(RtError::Denied(_))
    ));
    alice
        .connection()
        .send_datagram(encode_audio(&audio(from, 4)).unwrap())
        .unwrap();
    source.send_video(video(from, 3)).unwrap();
    assert_eq!(receive(host_room.video_rx()).await.header.seq, 3);
    assert!(subscriber.audio_rx().is_empty());

    // Revoke permission after the stream header has been sent and before its payload arrives.
    let conn = alice.connection();
    let mut stream = conn.open_uni().await.unwrap();
    let pending = video(from, 4);
    stream
        .write_all(&encode_video_header(&pending.header, pending.payload.len()).unwrap())
        .await
        .unwrap();
    sleep(Duration::from_millis(40)).await;
    let mut policy = host_room.policy();
    policy.allow_cam = false;
    policy.allow_mic = false;
    host_room.set_policy(policy).unwrap();
    latest(&source, |s| !s.state.policy.allow_cam).await;
    assert!(
        timeout(TIMEOUT, stream.stopped())
            .await
            .unwrap()
            .unwrap()
            .is_some()
    );
    assert!(host_room.video_rx().is_empty());
    assert!(matches!(
        source.send_video(pending),
        Err(RtError::Denied(_))
    ));

    host_room.set_my_media(LIVE).unwrap();
    latest(&subscriber, |s| {
        s.participants
            .iter()
            .any(|p| p.id.is_host() && p.media == LIVE)
    })
    .await;
    host_room.send_audio(audio(ParticipantId::HOST, 5)).unwrap();
    host_room.send_video(video(ParticipantId::HOST, 5)).unwrap();
    assert_eq!(receive(subscriber.audio_rx()).await.seq, 5);
    assert_eq!(receive(subscriber.video_rx()).await.header.seq, 5);
}

#[tokio::test]
async fn legacy_guest_gets_original_movie_and_chat_from_v2_host() {
    let clip = Clip::new();
    let host = HostSession::bind(&clip.0, 1_000_000, NetworkMode::Loopback, |_| async {
        true
    })
    .await
    .unwrap();
    let endpoint = bind_endpoint(
        NetworkMode::Loopback,
        false,
        None,
        crate::tuning::NetTuning::default(),
    )
    .await
    .unwrap()
    .0;
    let addr = decode_ticket(&host.ticket().unwrap()).unwrap();
    let connection = endpoint.connect(addr.clone(), LEGACY_ALPN).await.unwrap();
    let (mut send, mut recv) = connection.open_bi().await.unwrap();
    let dialect = Dialect::Legacy;
    dialect
        .write(&mut send, &Message::JoinRequest { local_file: None })
        .await
        .unwrap();
    assert!(matches!(
        dialect.read(&mut recv).await.unwrap(),
        Message::Hello { .. }
    ));
    assert_eq!(
        dialect.read(&mut recv).await.unwrap(),
        Message::JoinAccept {
            mode: JoinMode::Stream
        }
    );
    for _ in 0..CLOCK_SAMPLES {
        dialect
            .write(&mut send, &Message::Ping { guest_send_us: 0 })
            .await
            .unwrap();
        assert!(matches!(
            dialect.read(&mut recv).await.unwrap(),
            Message::Pong { .. }
        ));
    }
    let room = host.room();
    latest(&room, |s| s.participants.iter().any(|p| p.legacy)).await;
    room.set_locked(true).unwrap();
    room.set_my_media(LIVE).unwrap();
    room.send_audio(audio(ParticipantId::HOST, 1)).unwrap();
    room.send_video(video(ParticipantId::HOST, 1)).unwrap();
    host.send_social(SocialMessage::Chat("legacy".into()))
        .unwrap();
    assert_eq!(
        dialect.read(&mut recv).await.unwrap(),
        Message::Chat("legacy".into())
    );
    let (mut range_send, mut range_recv) = connection.open_bi().await.unwrap();
    dialect
        .write(
            &mut range_send,
            &Message::Range(Range { offset: 5, len: 5 }),
        )
        .await
        .unwrap();
    range_send.finish().unwrap();
    assert_eq!(range_recv.read_to_end(5).await.unwrap(), b"movie");
    assert!(
        timeout(Duration::from_millis(100), connection.read_datagram())
            .await
            .is_err()
    );
    assert!(
        timeout(Duration::from_millis(100), connection.accept_uni())
            .await
            .is_err()
    );

    let outsider = bind_endpoint(
        NetworkMode::Loopback,
        false,
        None,
        crate::tuning::NetTuning::default(),
    )
    .await
    .unwrap()
    .0;
    let other = outsider.connect(addr, LEGACY_ALPN).await.unwrap();
    let (mut send, mut recv) = other.open_bi().await.unwrap();
    dialect
        .write(&mut send, &Message::JoinRequest { local_file: None })
        .await
        .unwrap();
    assert_eq!(dialect.read(&mut recv).await.unwrap(), Message::JoinReject);
}

#[tokio::test]
async fn v2_guest_falls_back_to_a_v1_only_endpoint() {
    let endpoint = Endpoint::builder(presets::N0)
        .relay_mode(RelayMode::Disabled)
        .clear_address_lookup()
        .portmapper_config(PortmapperConfig::Disabled)
        .clear_ip_transports()
        .bind_addr("127.0.0.1:0".parse::<std::net::SocketAddr>().unwrap())
        .unwrap()
        .alpns(vec![LEGACY_ALPN.to_vec()])
        .bind()
        .await
        .unwrap();
    let addr = endpoint.addr().with_ip_addr(endpoint.bound_sockets()[0]);
    let ticket = encode_ticket(&addr).unwrap();
    let server = tokio::spawn(async move {
        let connection = endpoint.accept().await.unwrap().await.unwrap();
        let (mut send, mut recv) = connection.accept_bi().await.unwrap();
        let dialect = Dialect::Legacy;
        assert_eq!(
            dialect.read(&mut recv).await.unwrap(),
            Message::JoinRequest { local_file: None }
        );
        let file_meta = FileMeta {
            name: "fixture.mkv".into(),
            size: 10,
            duration_us: 1_000_000,
            fingerprint: [0; 32],
        };
        dialect
            .write(&mut send, &Message::Hello { file_meta })
            .await
            .unwrap();
        dialect
            .write(
                &mut send,
                &Message::JoinAccept {
                    mode: JoinMode::Stream,
                },
            )
            .await
            .unwrap();
        for _ in 0..CLOCK_SAMPLES {
            let Message::Ping { guest_send_us } = dialect.read(&mut recv).await.unwrap() else {
                panic!("expected Ping")
            };
            dialect
                .write(
                    &mut send,
                    &Message::Pong {
                        guest_send_us,
                        host_recv_us: 0,
                        host_send_us: 0,
                    },
                )
                .await
                .unwrap();
        }
        assert_eq!(
            dialect.read(&mut recv).await.unwrap(),
            Message::Chat("hello".into())
        );
        dialect
            .write(&mut send, &Message::Chat("back".into()))
            .await
            .unwrap();
        connection.closed().await;
    });
    let guest = GuestSession::connect(&ticket, options()).await.unwrap();
    assert_eq!(guest.dialect(), Dialect::Legacy);
    assert!(guest.legacy_notice().unwrap().contains("older Kinora"));
    assert!(matches!(
        guest.room().send_audio(audio(ParticipantId::HOST, 1)),
        Err(RtError::Unsupported(_))
    ));
    let mut chats = guest.subscribe_social();
    guest
        .send_social(SocialMessage::Chat("hello".into()))
        .unwrap();
    assert_eq!(
        timeout(TIMEOUT, chats.recv()).await.unwrap().unwrap(),
        SocialMessage::Chat("back".into())
    );
    drop(guest);
    timeout(TIMEOUT, server).await.unwrap().unwrap();
}

#[tokio::test]
async fn a_lock_that_races_with_approval_rejects_the_pending_guest() {
    let clip = Clip::new();
    let (prompts, mut requests) = tokio::sync::mpsc::channel(1);
    let host = HostSession::bind(&clip.0, 1_000_000, NetworkMode::Loopback, move |_| {
        let prompts = prompts.clone();
        async move {
            let (approve, decision) = tokio::sync::oneshot::channel();
            prompts.send(approve).await.unwrap();
            decision.await.unwrap_or(false)
        }
    })
    .await
    .unwrap();
    let ticket = host.ticket().unwrap();
    let joining = tokio::spawn(async move { GuestSession::connect(&ticket, options()).await });
    let decision = timeout(TIMEOUT, requests.recv()).await.unwrap().unwrap();
    host.room().set_locked(true).unwrap();
    assert!(matches!(
        timeout(TIMEOUT, joining).await.unwrap().unwrap(),
        Err(Error::JoinRefused(JoinRejectReason::Locked))
    ));
    assert!(decision.send(true).is_err());
    assert_eq!(host.room().subscribe().borrow().participants.len(), 1);
}

#[tokio::test]
async fn stale_video_is_stopped_without_closing_the_room() {
    let clip = Clip::new();
    let host = HostSession::bind(&clip.0, 1_000_000, NetworkMode::Loopback, |_| async {
        true
    })
    .await
    .unwrap();
    let guest = GuestSession::connect(&host.ticket().unwrap(), options())
        .await
        .unwrap();
    let sender = guest.room();
    let host_room = host.room();
    let id = sender.participant_id().unwrap();
    sender.set_my_media(LIVE).unwrap();
    latest(&host_room, |s| {
        s.participants.iter().any(|p| p.id == id && p.media == LIVE)
    })
    .await;
    let frame = video(id, 1);
    let conn = guest.connection();
    let mut stalled = conn.open_uni().await.unwrap();
    stalled
        .write_all(&encode_video_header(&frame.header, frame.payload.len()).unwrap())
        .await
        .unwrap();
    // The camera stream exceeded the delta deadline and was stopped.
    assert!(
        timeout(TIMEOUT, stalled.stopped())
            .await
            .unwrap()
            .unwrap()
            .is_some()
    );
    assert!(host_room.video_rx().is_empty());
    sender.send_audio(audio(id, 2)).unwrap();
    assert_eq!(receive(host_room.audio_rx()).await.seq, 2);
    drop(host);
    timeout(TIMEOUT, guest.disconnected()).await.unwrap();
    assert_eq!(guest.closed_reason(), Some(ClosedReason::Ended));
}

async fn next_event(events: &mut tokio::sync::broadcast::Receiver<HostEvent>) -> HostEvent {
    timeout(TIMEOUT, events.recv()).await.unwrap().unwrap()
}

#[tokio::test]
async fn guests_control_playback_only_while_the_host_allows_it() {
    let clip = Clip::new();
    let host = HostSession::bind(&clip.0, 1_000_000, NetworkMode::Loopback, |_| async {
        true
    })
    .await
    .unwrap();
    let mut events = host.subscribe_events();
    let room = host.room();
    let ticket = host.ticket().unwrap();
    let viewer = GuestSession::connect(&ticket, options()).await.unwrap();
    let guest = viewer.room();
    let id = guest.participant_id().unwrap();
    assert!(matches!(
        next_event(&mut events).await,
        HostEvent::Joined(_)
    ));
    latest(&room, |s| s.participants.iter().any(|p| p.id == id)).await;

    // Off by default: a guest has nothing to send, exactly as against a host without the feature.
    assert!(!guest.anyone_controls());
    assert!(matches!(
        guest.request_playback(PlaybackAction::Play),
        Err(RtError::Denied(_))
    ));
    assert!(matches!(
        guest.set_anyone_controls(true),
        Err(RtError::Denied(_))
    ));
    assert!(matches!(
        room.request_playback(PlaybackAction::Play),
        Err(RtError::Denied(_))
    ));

    let before = room.subscribe().borrow().state.epoch;
    room.set_anyone_controls(true).unwrap();
    assert_eq!(room.subscribe().borrow().state.epoch, before + 1);
    room.set_anyone_controls(true).unwrap();
    assert_eq!(room.subscribe().borrow().state.epoch, before + 1);
    latest(&guest, |s| s.state.anyone_controls).await;

    // Seeks are clamped to the 1 s movie; skips stay relative; the sender is the roster id.
    for action in [
        PlaybackAction::Pause,
        PlaybackAction::Seek(9_000_000),
        PlaybackAction::Skip(-10_000_000),
        PlaybackAction::Play,
    ] {
        guest.request_playback(action).unwrap();
    }
    for expected in [
        PlaybackAction::Pause,
        PlaybackAction::Seek(1_000_000),
        PlaybackAction::Skip(-10_000_000),
        PlaybackAction::Play,
    ] {
        match next_event(&mut events).await {
            HostEvent::PlaybackRequest {
                participant,
                action,
                ..
            } => assert_eq!((participant, action), (id, expected)),
            other => panic!("unexpected {other:?}"),
        }
    }

    // The host turns it off: guests revert at once and send nothing more.
    room.set_anyone_controls(false).unwrap();
    latest(&guest, |s| !s.state.anyone_controls).await;
    assert!(guest.request_playback(PlaybackAction::Play).is_err());
}

#[tokio::test]
async fn host_drops_requests_that_arrive_after_the_policy_is_off_or_too_fast() {
    let clip = Clip::new();
    let host = HostSession::bind(&clip.0, 1_000_000, NetworkMode::Loopback, |_| async {
        true
    })
    .await
    .unwrap();
    let mut events = host.subscribe_events();
    let room = host.room();
    let ticket = host.ticket().unwrap();
    let viewer = GuestSession::connect(&ticket, options()).await.unwrap();
    let guest = viewer.room();
    let id = guest.participant_id().unwrap();
    assert!(matches!(
        next_event(&mut events).await,
        HostEvent::Joined(_)
    ));
    latest(&room, |s| s.participants.iter().any(|p| p.id == id)).await;

    // Simulate a request that crosses the host's toggle-off on the wire: the guest still
    // believes the policy is on, the host knows it is off.
    let mut stale = guest.subscribe().borrow().state;
    stale.epoch += 100;
    stale.anyone_controls = true;
    guest.receive_room(stale);
    guest.request_playback(PlaybackAction::Pause).unwrap();
    viewer
        .send_social(SocialMessage::Chat("still here".into()))
        .unwrap();
    // The dropped request produced no event and did not end the connection.
    assert!(matches!(
        next_event(&mut events).await,
        HostEvent::Social { .. }
    ));

    // With the policy on, a flood is limited to the burst plus a trickle.
    room.set_anyone_controls(true).unwrap();
    for _ in 0..12 {
        guest
            .request_playback(PlaybackAction::Skip(1_000_000))
            .unwrap();
    }
    viewer
        .send_social(SocialMessage::Chat("done".into()))
        .unwrap();
    let mut accepted = 0;
    loop {
        match next_event(&mut events).await {
            HostEvent::PlaybackRequest { .. } => accepted += 1,
            HostEvent::Social { .. } => break,
            other => panic!("unexpected {other:?}"),
        }
    }
    assert!((5..=6).contains(&accepted), "accepted {accepted}");

    // A removed guest is ignored by the room-level check.
    let when = std::time::Instant::now();
    assert!(
        room.accept_playback(ParticipantId(200), PlaybackAction::Play, when, 1)
            .is_none()
    );
}

#[tokio::test]
async fn a_returning_guest_takes_over_its_stale_seat_without_a_second_prompt() {
    let clip = Clip::new();
    let prompts = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&prompts);
    let host = HostSession::bind(&clip.0, 1_000_000, NetworkMode::Loopback, move |_| {
        counted.fetch_add(1, Ordering::Relaxed);
        async { true }
    })
    .await
    .unwrap();
    let ticket = host.ticket().unwrap();
    let first = GuestSession::connect(&ticket, options()).await.unwrap();
    let id = first.room().participant_id().unwrap();
    // The host still holds the first seat (as it does for a guest whose path died silently).
    let second = GuestSession::connect_with_profile(
        &ticket,
        options(),
        Profile::default(),
        Some(first.reconnect_key()),
    )
    .await
    .unwrap();
    assert_eq!(second.room().participant_id(), Some(id));
    assert_eq!(
        prompts.load(Ordering::Relaxed),
        1,
        "the takeover must not ask the host again"
    );
    timeout(TIMEOUT, first.disconnected()).await.unwrap();
    latest(&host.room(), |s| {
        s.participants.iter().filter(|p| p.id == id).count() == 1
    })
    .await;
}

/// Join as a raw v2 guest that advertises `features`; returns what the host sends afterwards
/// (until the connection ends) and how the connection ended.
async fn raw_guest_across_a_move(
    features: u64,
) -> (Vec<Message>, Option<iroh::endpoint::ConnectionError>) {
    let clip = Clip::new();
    let host = HostSession::bind(&clip.0, 1_000_000, NetworkMode::Loopback, |_| async {
        true
    })
    .await
    .unwrap();
    let endpoint = bind_endpoint(
        NetworkMode::Loopback,
        false,
        None,
        crate::tuning::NetTuning::default(),
    )
    .await
    .unwrap()
    .0;
    let addr = decode_ticket(&host.ticket().unwrap()).unwrap();
    let connection = endpoint.connect(addr, ALPN).await.unwrap();
    let (mut send, mut recv) = connection.open_bi().await.unwrap();
    let dialect = Dialect::V2;
    dialect
        .write(
            &mut send,
            &Message::JoinRequestV2(JoinRequestV2 {
                local_file: None,
                profile: Profile::default(),
                client_version: "0.6.1".into(),
                features,
            }),
        )
        .await
        .unwrap();
    assert!(matches!(
        dialect.read(&mut recv).await.unwrap(),
        Message::Hello { .. }
    ));
    assert!(matches!(
        dialect.read(&mut recv).await.unwrap(),
        Message::JoinAcceptV2(..)
    ));
    for _ in 0..CLOCK_SAMPLES {
        dialect
            .write(&mut send, &Message::Ping { guest_send_us: 0 })
            .await
            .unwrap();
        assert!(matches!(
            dialect.read(&mut recv).await.unwrap(),
            Message::Pong { .. }
        ));
    }
    latest(&host.room(), |s| {
        s.participants.iter().any(|p| !p.id.is_host())
    })
    .await;
    host.restart_endpoint().await.unwrap();
    let mut seen = Vec::new();
    while let Ok(Ok(message)) = timeout(TIMEOUT, dialect.read(&mut recv)).await {
        seen.push(message);
    }
    (seen, connection.close_reason())
}

#[tokio::test]
async fn a_v06_guest_is_moved_by_close_code_and_never_pushed_a_ticket() {
    let old = MOVIE_FEATURE | CAMERA_BUDGET_FEATURE | PLAYBACK_CONTROL_FEATURE;
    let (seen, end) = raw_guest_across_a_move(old).await;
    assert!(
        !seen
            .iter()
            .any(|m| matches!(m, Message::HostTicket(_) | Message::HostCaps(_))),
        "{seen:?}"
    );
    let Some(iroh::endpoint::ConnectionError::ApplicationClosed(close)) = end else {
        panic!("{end:?}");
    };
    assert_eq!(close.error_code, MOVED_CLOSE_CODE.into());
    assert!(decode_ticket(std::str::from_utf8(&close.reason).unwrap()).is_ok());

    // A guest that knows prefetch but not tickets is told only about prefetch.
    let (seen, _) = raw_guest_across_a_move(old | PREFETCH_FEATURE).await;
    assert!(
        seen.contains(&Message::HostCaps(PREFETCH_FEATURE)),
        "{seen:?}"
    );
    assert!(!seen.iter().any(|m| matches!(m, Message::HostTicket(_))));

    // One that knows tickets gets the capability and then the pushed ticket before the close.
    let (seen, _) = raw_guest_across_a_move(old | PREFETCH_FEATURE | TICKET_FEATURE).await;
    assert!(
        seen.contains(&Message::HostCaps(PREFETCH_FEATURE | TICKET_FEATURE)),
        "{seen:?}"
    );
}

#[tokio::test]
async fn a_relay_change_edits_the_running_endpoint_and_a_mode_change_keeps_the_node_id() {
    use crate::host::ChangeKind;
    use crate::tuning::{NetTuning, RelayChoice};
    // Relays nobody listens on: nothing here touches a public relay, and the guest dials the
    // host's loopback address directly.
    let a = RelayChoice::custom("http://127.0.0.1:1").unwrap();
    let b = RelayChoice::custom("http://127.0.0.1:2").unwrap();
    let url = |text: &str| -> iroh::RelayUrl { text.parse().unwrap() };
    let clip = Clip::new();
    let host = HostSession::bind_tuned(
        &clip.0,
        1_000_000,
        NetworkMode::RelayAndDirect,
        NetTuning {
            relay: a,
            ..NetTuning::default()
        },
        |_| async { true },
    )
    .await
    .unwrap();
    assert_eq!(host.network(), (NetworkMode::RelayAndDirect, a));
    assert_eq!(host.test_relays(), vec![url("http://127.0.0.1:1")]);
    let endpoint = host.test_endpoint();
    let port = endpoint.bound_sockets()[0].port();
    let direct = iroh::EndpointAddr::new(endpoint.id()).with_ip_addr(std::net::SocketAddr::from((
        std::net::Ipv4Addr::LOCALHOST,
        port,
    )));
    let guest = GuestSession::connect(
        &encode_ticket(&direct).unwrap(),
        GuestOptions {
            network: NetworkMode::RelayAndDirect,
            tuning: NetTuning {
                relay: a,
                ..NetTuning::default()
            },
            ..GuestOptions::default()
        },
    )
    .await
    .unwrap();

    // Same mode, other relay: the relay map is edited in place and the guest never notices.
    let change = host
        .set_network(NetworkMode::RelayAndDirect, b)
        .await
        .unwrap();
    assert_eq!(change.kind, ChangeKind::Rehomed);
    assert_eq!(host.network(), (NetworkMode::RelayAndDirect, b));
    assert_eq!(host.test_relays(), vec![url("http://127.0.0.1:2")]);
    assert!(
        guest.connection().close_reason().is_none(),
        "a relay swap must not drop peers"
    );
    let mut chat = guest.subscribe_social();
    host.send_social(SocialMessage::Chat("still here".into()))
        .unwrap();
    assert_eq!(
        timeout(TIMEOUT, chat.recv()).await.unwrap().unwrap(),
        SocialMessage::Chat("still here".into())
    );
    let again = host
        .set_network(NetworkMode::RelayAndDirect, b)
        .await
        .unwrap();
    assert_eq!(again.kind, ChangeKind::Unchanged);

    // The ticket pushed in-band is accepted when it names this host and ignored otherwise.
    let ticket = host.ticket().unwrap();
    host.test_push_ticket(ticket.clone());
    timeout(TIMEOUT, async {
        while guest.host_ticket().is_none() {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(guest.host_ticket(), Some(ticket));
    let stranger = encode_ticket(
        &iroh::EndpointAddr::new(iroh::SecretKey::from_bytes(&[9; 32]).public())
            .with_ip_addr("127.0.0.1:9".parse().unwrap()),
    )
    .unwrap();
    host.test_push_ticket(stranger.clone());
    sleep(Duration::from_millis(200)).await;
    assert_ne!(guest.host_ticket(), Some(stranger));

    // Relay to direct-only needs a new endpoint, but it keeps the node id.
    let id = endpoint.id();
    let change = host.set_network(NetworkMode::DirectOnly, b).await.unwrap();
    assert_eq!(change.kind, ChangeKind::Rebound);
    assert_eq!(host.test_endpoint().id(), id);
    assert!(host.test_relays().is_empty());
    let moved = decode_ticket(&change.ticket).unwrap();
    assert_eq!(moved.id, id);
    assert!(moved.relay_urls().next().is_none());
    timeout(TIMEOUT, guest.disconnected()).await.unwrap();
    let carried = guest
        .host_ticket()
        .expect("the move carries the new ticket");
    assert_eq!(decode_ticket(&carried).unwrap().id, id);
}
