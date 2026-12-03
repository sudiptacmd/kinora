//! Two-instance real-network end-to-end tests: a host and guests in one process, talking over
//! real iroh endpoints in loopback mode, with the fake microphone (a 440 Hz tone), the fake
//! camera (frame-counter markers) and a simulated sound card. No audio or video hardware needed.
//!
//! * voice, mute, push-to-talk, policy, lock, kick and quality run everywhere;
//! * the camera test needs FFmpeg with libvpx: `--features ffmpeg-tests`.

use std::sync::Arc;
use std::time::{Duration, Instant};

use kinora_core::rt::{
    MediaState, MicMode, MicState, ParticipantId, PeerPolicy, RoomControl, RoomPolicy, Tier,
    VoiceEngine,
};
use kinora_together::rt::Room;
use kinora_together::{
    Error, GuestHandle, HostHandle, HostUiEvent, NetworkMode, TogetherService, protocol,
};
use kinora_voice::testing::{SimOutput, goertzel};
use kinora_voice::{FakeMicBackend, FakeSignal, RtVoiceEngine, VadKind, VoiceConfig};

fn clip() -> std::path::PathBuf {
    let path = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("e2e-room.bin");
    std::fs::write(&path, vec![7u8; 64 * 1024]).unwrap();
    path
}

fn wait_for(what: &str, secs: u64, mut f: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < end {
        if f() {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("timed out waiting for {what}");
}

struct Rig {
    service: TogetherService,
    host: HostHandle,
    guests: Vec<GuestHandle>,
}

fn join(service: &TogetherService, host: &HostHandle) -> Result<GuestHandle, Error> {
    let pending = service.join_async(host.ticket(), None).unwrap();
    let mut answered = false;
    let end = Instant::now() + Duration::from_secs(20);
    loop {
        if !answered && let Some(HostUiEvent::JoinRequest { peer, .. }) = host.try_recv() {
            host.approve(peer);
            answered = true;
        }
        if let Some(result) = pending.try_take() {
            return result;
        }
        assert!(Instant::now() < end, "join timed out");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn rig(guests: usize) -> Rig {
    let service = TogetherService::with_network(NetworkMode::Loopback);
    let host = service.host(clip(), 60_000_000).unwrap();
    let guests = (0..guests)
        .map(|_| join(&service, &host).unwrap())
        .collect();
    Rig {
        service,
        host,
        guests,
    }
}

fn voice(room: &Room, sine: bool) -> (Arc<RtVoiceEngine>, SimOutput) {
    let out = SimOutput::new(48_000, 1);
    let mic =
        FakeMicBackend::new(FakeSignal::parse(if sine { "sine:440" } else { "silence" }).unwrap());
    let cfg = VoiceConfig {
        local: room.participant_id().unwrap_or(ParticipantId::HOST),
        vad: VadKind::Energy,
        dtx: false,
        mic_mode: MicMode::OpenMic,
        ..VoiceConfig::default()
    };
    let engine = RtVoiceEngine::new(
        Arc::new(room.clone()),
        Arc::new(mic),
        Arc::new(out.clone()),
        cfg,
    )
    .unwrap();
    (Arc::new(engine), out)
}

fn tone(out: &SimOutput, last_ms: usize) -> f32 {
    let all = out.played();
    let n = all.len().min(last_ms * 48);
    goertzel(&all[all.len() - n..], 440.0)
}

fn go_live(room: &Room, v: &RtVoiceEngine) {
    v.start_capture().unwrap();
    v.set_mic_state(MicState::Live);
    room.set_my_media(MediaState {
        mic: MicState::Live,
        ..MediaState::default()
    })
    .unwrap();
}

#[test]
fn guests_hear_the_host_and_mute_ptt_policy_lock_kick_work() {
    let r = rig(2);
    let host_room = r.host.room();
    let g_rooms: Vec<Room> = r.guests.iter().map(GuestHandle::room).collect();
    assert!(g_rooms.iter().all(|g| g.participant_id().is_some()));
    wait_for("roster of three", 10, || {
        host_room.subscribe().borrow().participants.len() == 3
    });

    let (hv, _) = voice(&host_room, true);
    let guest_voices: Vec<_> = g_rooms.iter().map(|g| voice(g, false)).collect();

    // Voice: the host's tone reaches both guests through the host relay.
    go_live(&host_room, &hv);
    for (_, out) in &guest_voices {
        wait_for("host tone", 15, || {
            out.played().len() > 48_000 * 2 && tone(out, 500) > 0.05
        });
    }

    // Mute stops it.
    hv.set_mic_state(MicState::Muted);
    std::thread::sleep(Duration::from_millis(1200));
    for (_, out) in &guest_voices {
        assert!(tone(out, 400) < 0.01, "muted host still audible");
    }
    // Push to talk: silent until the key is held.
    hv.set_mic_mode(MicMode::PushToTalk);
    hv.set_mic_state(MicState::Live);
    std::thread::sleep(Duration::from_millis(1200));
    assert!(
        tone(&guest_voices[0].1, 400) < 0.01,
        "PTT open without the key"
    );
    hv.set_ptt_held(true);
    wait_for("PTT tone", 10, || tone(&guest_voices[0].1, 300) > 0.05);
    hv.set_ptt_held(false);

    // Policy: with microphones off a guest cannot publish a live mic.
    host_room
        .set_policy(RoomPolicy {
            allow_mic: false,
            ..RoomPolicy::default()
        })
        .unwrap();
    wait_for("policy at the guest", 10, || !g_rooms[0].policy().allow_mic);
    let denied = g_rooms[0].set_my_media(MediaState {
        mic: MicState::Live,
        ..MediaState::default()
    });
    assert!(denied.is_err(), "guest mic should be denied");
    // Per-peer override re-enables one guest.
    host_room.set_policy(RoomPolicy::default()).unwrap();
    let g0 = g_rooms[0].participant_id().unwrap();
    host_room
        .set_peer_policy(PeerPolicy {
            id: g0,
            allow_mic: false,
            allow_cam: true,
            cam_cap: None,
        })
        .unwrap();
    wait_for("peer policy", 10, || {
        host_room
            .subscribe()
            .borrow()
            .participants
            .iter()
            .any(|p| p.id == g0 && p.policy.is_some_and(|x| !x.allow_mic))
    });

    // Quality: a viewer's choice reaches the host and the host's cap reaches the viewer.
    g_rooms[1].set_my_quality(Tier::P480).unwrap();
    let g1 = g_rooms[1].participant_id().unwrap();
    wait_for("viewer choice", 10, || {
        host_room
            .subscribe()
            .borrow()
            .participants
            .iter()
            .any(|p| p.id == g1 && p.quality.choice == Tier::P480)
    });
    host_room.set_viewer_quality_cap(g1, Tier::P360).unwrap();
    wait_for("viewer cap", 10, || {
        g_rooms[1]
            .viewer_quality()
            .is_some_and(|q| q.cap == Tier::P360)
    });

    // Lock: a third guest is refused.
    host_room.set_locked(true).unwrap();
    wait_for("lock", 10, || host_room.policy().locked);
    match join(&r.service, &r.host) {
        Err(Error::JoinRefused(protocol::JoinRejectReason::Locked)) => {}
        other => panic!("expected a locked refusal, got {:?}", other.map(|_| ())),
    }

    // Kick: the guest is disconnected.
    host_room.kick(g1).unwrap();
    wait_for("kick", 15, || {
        !host_room
            .subscribe()
            .borrow()
            .participants
            .iter()
            .any(|p| p.id == g1)
    });
}

#[cfg(feature = "ffmpeg-tests")]
#[test]
fn guest_sees_the_hosts_camera_frames_in_order() {
    use kinora_capture::{FakeCamera, FakePattern, FakeSpec, I420Frame, decode_markers};
    use kinora_core::rt::{CamState, CameraEngine, MediaTransport};
    use kinora_media::rt::{CamDecoderClient, CameraEngineImpl, ClientOutput};

    let r = rig(1);
    let host_room = r.host.room();
    let guest_room = r.guests[0].room();
    wait_for("roster", 10, || {
        host_room.subscribe().borrow().participants.len() == 2
    });

    let camera = CameraEngineImpl::new(Arc::new(FakeCamera::new(FakeSpec {
        pattern: FakePattern::Motion,
        width: 640,
        height: 360,
        fps: 30,
    })));
    host_room
        .set_my_media(MediaState {
            cam: CamState::On,
            ..MediaState::default()
        })
        .unwrap();
    camera.start(None).unwrap();
    let frames = camera.frames();
    let key_requests = host_room.keyframe_requests();
    let video = guest_room.video_rx();
    let mut client = CamDecoderClient::in_process();
    let mut counters = Vec::new();
    let end = Instant::now() + Duration::from_secs(20);
    while counters.len() < 30 && Instant::now() < end {
        while let Ok(f) = frames.try_recv() {
            let _ = host_room.send_video(f);
        }
        if key_requests.try_recv().is_ok() {
            camera.request_keyframe();
        }
        while let Ok(f) = video.recv_timeout(Duration::from_millis(20)) {
            for out in client.push(&f) {
                match out {
                    ClientOutput::Frame(d) => {
                        let v = &d.frame;
                        let i420 = I420Frame {
                            width: v.width,
                            height: v.height,
                            y: v.planes[0].data.to_vec(),
                            u: v.planes[1].data.to_vec(),
                            v: v.planes[2].data.to_vec(),
                        };
                        if let Some((n, _)) = decode_markers(&i420) {
                            counters.push(n);
                        }
                    }
                    ClientOutput::RequestKeyframe(req) => {
                        let _ = guest_room.request_keyframe(req);
                    }
                }
            }
        }
    }
    camera.stop();
    assert!(
        counters.len() >= 30,
        "only {} frames reached the guest",
        counters.len()
    );
    assert!(
        counters
            .windows(2)
            .all(|w| w[1].wrapping_sub(w[0]) < 1000 && w[1] != w[0]),
        "frame markers not advancing: {counters:?}"
    );
}
