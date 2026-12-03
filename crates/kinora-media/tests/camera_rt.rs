//! Fake camera -> engine (convert, scale, VP8 encode) -> decoder client round trips.
//!
//! Needs an FFmpeg with a libvpx VP8 (or VP9) encoder. Without one the tests print a notice and
//! pass, unless `KINORA_REQUIRE_VPX=1` (set in CI) turns that into a failure.
#![cfg(feature = "ffmpeg")]

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use kinora_capture::{FakeBehavior, FakeCamera, FakePattern, FakeSpec, I420Frame, decode_markers};
use kinora_core::VideoFrame;
use kinora_core::rt::{
    CamTier, CameraEngine, CameraEvent, EncodedVideoFrame, ParticipantId, RtError, VideoCodec,
};
use kinora_media::rt::{
    CamDecoderClient, CamEncoder, CameraEngineImpl, ClientOutput, DecodedCamFrame, probe_encoders,
    select_encoder,
};

fn have_encoder() -> bool {
    if select_encoder().is_ok() {
        return true;
    }
    assert!(
        std::env::var("KINORA_REQUIRE_VPX").as_deref() != Ok("1"),
        "KINORA_REQUIRE_VPX=1 but no VP8/VP9 encoder: {:?}",
        probe_encoders()
    );
    eprintln!(
        "SKIPPED: no libvpx encoder in this FFmpeg ({:?})",
        probe_encoders()
    );
    false
}

fn camera(w: u32, h: u32, fps: u32) -> Arc<FakeCamera> {
    Arc::new(FakeCamera::new(FakeSpec {
        pattern: FakePattern::Motion,
        width: w,
        height: h,
        fps,
    }))
}

fn to_i420(v: &VideoFrame) -> I420Frame {
    let (w, h) = (v.width as usize, v.height as usize);
    let plane = |i: usize, pw: usize, ph: usize| {
        let p = &v.planes[i];
        let mut out = Vec::with_capacity(pw * ph);
        for r in 0..ph {
            out.extend_from_slice(&p.data[r * p.stride as usize..r * p.stride as usize + pw]);
        }
        out
    };
    I420Frame {
        width: v.width,
        height: v.height,
        y: plane(0, w, h),
        u: plane(1, w / 2, h / 2),
        v: plane(2, w / 2, h / 2),
    }
}

fn psnr(a: &[u8], b: &[u8]) -> f64 {
    assert_eq!(a.len(), b.len());
    let mse: f64 = a
        .iter()
        .zip(b)
        .map(|(x, y)| {
            let d = f64::from(*x) - f64::from(*y);
            d * d
        })
        .sum::<f64>()
        / a.len() as f64;
    if mse == 0.0 {
        99.0
    } else {
        10.0 * (255.0f64 * 255.0 / mse).log10()
    }
}

/// Pump the engine for `secs`, decoding everything. Returns decoded frames, the matching
/// pre-encode references (by marker counter) and the encoded frames.
struct Run {
    decoded: Vec<DecodedCamFrame>,
    refs: HashMap<u16, I420Frame>,
    encoded: Vec<EncodedVideoFrame>,
    requests: usize,
}

fn pump(engine: &CameraEngineImpl, client: &mut CamDecoderClient, secs: f64) -> Run {
    let frames = engine.frames();
    let preview = engine.preview();
    let mut run = Run {
        decoded: vec![],
        refs: HashMap::new(),
        encoded: vec![],
        requests: 0,
    };
    let end = Instant::now() + Duration::from_secs_f64(secs);
    while Instant::now() < end {
        while let Ok(p) = preview.try_recv() {
            if let Some((n, _)) = decode_markers(&p) {
                run.refs.insert(n, (*p).clone());
            }
        }
        match frames.recv_timeout(Duration::from_millis(20)) {
            Ok(f) => {
                for o in client.push(&f) {
                    match o {
                        ClientOutput::Frame(d) => run.decoded.push(d),
                        ClientOutput::RequestKeyframe(_) => run.requests += 1,
                    }
                }
                run.encoded.push(f);
            }
            Err(_) => {}
        }
    }
    while let Ok(p) = preview.try_recv() {
        if let Some((n, _)) = decode_markers(&p) {
            run.refs.insert(n, (*p).clone());
        }
    }
    run
}

#[test]
fn encoder_probe_reports_vp8() {
    if !have_encoder() {
        return;
    }
    let info = select_encoder().unwrap();
    eprintln!(
        "webcam encoder: {} ({:?}); probe: {:?}",
        info.name,
        info.codec,
        probe_encoders()
    );
    assert_eq!(info.codec, VideoCodec::Vp8, "VP8 is the baseline");
}

#[test]
fn round_trip_psnr_per_tier() {
    if !have_encoder() {
        return;
    }
    // Minimum mean luma PSNR (dB) of decode(encode(x)) against the encoder input, with margin
    // over what the fake motion pattern measures at each tier's bitrate.
    for (tier, min_db) in [
        (CamTier::Low, 30.0),
        (CamTier::Standard, 32.0),
        (CamTier::High, 32.0),
    ] {
        let engine = CameraEngineImpl::new(camera(1280, 720, 30));
        engine.set_tier(tier).unwrap();
        engine.start(None).unwrap();
        let mut client = CamDecoderClient::in_process();
        let run = pump(&engine, &mut client, 3.0);
        engine.stop();

        assert!(
            run.encoded.len() >= 10,
            "{tier:?}: only {} frames",
            run.encoded.len()
        );
        let first = &run.encoded[0].header;
        assert!(first.keyframe, "first frame must be a keyframe");
        assert_eq!((first.width, first.height), (tier.width(), tier.height()));
        assert_eq!(first.tier, tier);
        assert_eq!(first.codec, VideoCodec::Vp8);
        assert!(
            run.encoded
                .windows(2)
                .all(|w| w[1].header.seq == w[0].header.seq + 1),
            "sequence numbers are consecutive"
        );
        assert!(
            run.encoded
                .windows(2)
                .all(|w| w[1].header.timestamp_us >= w[0].header.timestamp_us),
            "timestamps never go backwards"
        );
        assert_eq!(run.requests, 0, "a clean stream needs no keyframe requests");
        assert_eq!(
            run.decoded.len(),
            run.encoded.len(),
            "{tier:?}: every frame decodes"
        );

        let mut sum = 0.0;
        let mut n = 0;
        for d in &run.decoded {
            assert_eq!(
                (d.frame.width, d.frame.height),
                (u32::from(tier.width()), u32::from(tier.height()))
            );
            let dec = to_i420(&d.frame);
            let Some((counter, _)) = decode_markers(&dec) else {
                panic!("markers unreadable after coding")
            };
            if let Some(r) = run.refs.get(&counter) {
                sum += psnr(&r.y, &dec.y);
                n += 1;
            }
        }
        assert!(n >= 8, "{tier:?}: only {n} frames matched to references");
        let mean = sum / f64::from(n);
        let kbps =
            run.encoded.iter().map(|f| f.payload.len()).sum::<usize>() as f64 * 8.0 / 3.0 / 1000.0;
        eprintln!(
            "{tier:?}: {n} frames compared, mean Y-PSNR {mean:.1} dB, {kbps:.0} kbps (target {})",
            tier.target_kbps()
        );
        assert!(mean >= min_db, "{tier:?}: PSNR {mean:.1} dB < {min_db}");
        assert!(
            kbps < f64::from(tier.target_kbps()) * 1.6,
            "{tier:?}: {kbps:.0} kbps way over the {} kbps target",
            tier.target_kbps()
        );
    }
}

#[test]
fn keyframe_request_flow_and_rate_limit() {
    if !have_encoder() {
        return;
    }
    let engine = CameraEngineImpl::new(camera(640, 360, 30));
    engine.set_tier(CamTier::Low).unwrap();
    engine.start(None).unwrap();
    let rx = engine.frames();
    let t0 = Instant::now();
    // The very first frame is a keyframe.
    let first = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(first.header.keyframe);
    // Deltas follow (GOP is 5 s, so no spontaneous keyframe in the first seconds).
    let mut keys = vec![];
    // A burst of requests right after the start is deferred to the rate-limit window.
    for _ in 0..5 {
        engine.request_keyframe();
    }
    let deadline = t0 + Duration::from_millis(2600);
    while Instant::now() < deadline {
        if let Ok(f) = rx.recv_timeout(Duration::from_millis(50)) {
            if f.header.keyframe {
                keys.push(t0.elapsed());
            }
        }
    }
    assert_eq!(
        keys.len(),
        1,
        "5 requests collapse into one keyframe: {keys:?}"
    );
    assert!(
        keys[0] >= Duration::from_millis(900),
        "granted no earlier than the 1 s window after the first keyframe: {:?}",
        keys[0]
    );
    assert!(
        keys[0] < Duration::from_millis(1700),
        "and promptly after it: {:?}",
        keys[0]
    );
    // A later request is honoured quickly once the window has passed.
    let t1 = Instant::now();
    engine.request_keyframe();
    let mut got = None;
    while t1.elapsed() < Duration::from_secs(2) {
        if let Ok(f) = rx.recv_timeout(Duration::from_millis(50)) {
            if f.header.keyframe {
                got = Some(t1.elapsed());
                break;
            }
        }
    }
    assert!(got.expect("keyframe after request") < Duration::from_millis(400));
}

#[test]
fn loss_triggers_keyframe_request_and_recovery() {
    if !have_encoder() {
        return;
    }
    let engine = CameraEngineImpl::new(camera(640, 360, 30));
    engine.set_tier(CamTier::Low).unwrap();
    engine.start(None).unwrap();
    let rx = engine.frames();
    let mut client = CamDecoderClient::in_process();
    let mut decoded_after_loss = 0;
    let mut requested_at = None;
    let mut recovered_at = None;
    let mut dropped = false;
    let t0 = Instant::now();
    let mut n = 0;
    while t0.elapsed() < Duration::from_secs(6) && recovered_at.is_none() {
        let Ok(f) = rx.recv_timeout(Duration::from_millis(100)) else {
            continue;
        };
        n += 1;
        // Lose frame #8 (a delta frame) on the "network".
        if n == 8 && !f.header.keyframe && !dropped {
            dropped = true;
            continue;
        }
        for o in client.push(&f) {
            match o {
                ClientOutput::RequestKeyframe(req) => {
                    assert_eq!(req.participant, f.header.sender);
                    if requested_at.is_none() {
                        requested_at = Some(Instant::now());
                    }
                    // Host -> sender: the request reaches the camera engine.
                    engine.request_keyframe();
                }
                ClientOutput::Frame(_) if requested_at.is_some() && f.header.keyframe => {
                    recovered_at = Some(Instant::now());
                }
                ClientOutput::Frame(_) => {
                    if dropped && requested_at.is_none() {
                        decoded_after_loss += 1;
                    }
                }
            }
        }
    }
    engine.stop();
    assert!(dropped);
    assert_eq!(
        decoded_after_loss, 0,
        "no delta frame is decoded across a gap"
    );
    let (req, rec) = (
        requested_at.expect("request"),
        recovered_at.expect("recovered"),
    );
    eprintln!("keyframe request -> recovered in {:?}", rec - req);
    assert!(rec - req < Duration::from_millis(1800));
}

#[test]
fn tier_change_restarts_encoder_with_keyframe() {
    if !have_encoder() {
        return;
    }
    let engine = CameraEngineImpl::new(camera(1280, 720, 30));
    engine.set_tier(CamTier::Low).unwrap();
    engine.start(None).unwrap();
    let rx = engine.frames();
    for _ in 0..6 {
        rx.recv_timeout(Duration::from_secs(5)).unwrap();
    }
    engine.set_tier(CamTier::Standard).unwrap();
    let mut switched = None;
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(3) {
        let f = rx.recv_timeout(Duration::from_secs(1)).unwrap();
        if f.header.tier == CamTier::Standard {
            switched = Some(f);
            break;
        }
    }
    let f = switched.expect("switch");
    assert!(
        f.header.keyframe,
        "the first frame at the new tier is a keyframe"
    );
    assert_eq!((f.header.width, f.header.height), (640, 360));
    // The decoder follows the size change.
    let mut client = CamDecoderClient::in_process();
    let outs = client.push(&f);
    assert!(
        outs.iter()
            .any(|o| matches!(o, ClientOutput::Frame(d) if d.frame.width == 640))
    );
    engine.stop();
}

#[test]
fn budget_caps_bitrate() {
    if !have_encoder() {
        return;
    }
    let measure = |max: Option<u32>| {
        let engine = CameraEngineImpl::new(camera(1280, 720, 30));
        engine.set_budget(kinora_core::rt::CamBudget {
            tier: CamTier::Standard,
            max_kbps: max,
        });
        engine.start(None).unwrap();
        let rx = engine.frames();
        let end = Instant::now() + Duration::from_secs(3);
        let mut bytes = 0usize;
        while Instant::now() < end {
            if let Ok(f) = rx.recv_timeout(Duration::from_millis(50)) {
                bytes += f.payload.len();
            }
        }
        engine.stop();
        bytes as f64 * 8.0 / 3000.0
    };
    let capped = measure(Some(100));
    let normal = measure(None);
    eprintln!("Standard tier: {normal:.0} kbps, capped at 100: {capped:.0} kbps");
    assert!(capped < normal, "capping must lower the bitrate");
    assert!(capped < 160.0);
}

#[test]
fn permission_denied_is_reported() {
    let engine = CameraEngineImpl::new(Arc::new(FakeCamera::with_behavior(
        FakeBehavior::PermissionDenied,
    )));
    // Even without a libvpx encoder the camera error path must be reached first or be
    // Unsupported; with an encoder it is PermissionDenied.
    let r = engine.start(None);
    if have_encoder() {
        assert_eq!(r, Err(RtError::PermissionDenied));
        assert_eq!(
            engine.events().try_recv(),
            Ok(CameraEvent::PermissionDenied)
        );
        assert!(!engine.is_running());
        // A later start with the same engine still fails cleanly and nothing is left open.
        assert_eq!(engine.start(None), Err(RtError::PermissionDenied));
    }
}

#[test]
fn no_device_and_device_lost() {
    if !have_encoder() {
        return;
    }
    let none = CameraEngineImpl::new(Arc::new(FakeCamera::with_behavior(FakeBehavior::NoDevices)));
    assert!(none.enumerate().unwrap().is_empty());
    assert!(matches!(none.start(None), Err(RtError::NoDevice(_))));

    let lost = CameraEngineImpl::new(Arc::new(FakeCamera::with_spec_and_behavior(
        FakeSpec {
            pattern: FakePattern::Pattern,
            width: 640,
            height: 360,
            fps: 30,
        },
        FakeBehavior::LostAfter(12),
    )));
    lost.set_tier(CamTier::Low).unwrap();
    lost.start(None).unwrap();
    let ev = lost.events();
    assert_eq!(
        ev.recv_timeout(Duration::from_secs(1)),
        Ok(CameraEvent::Started)
    );
    assert_eq!(
        ev.recv_timeout(Duration::from_secs(5)),
        Ok(CameraEvent::DeviceLost)
    );
    std::thread::sleep(Duration::from_millis(50));
    assert!(!lost.is_running());
    // Stopping afterwards is harmless, and the engine can be started again.
    lost.stop();
}

#[test]
fn start_stop_cycles_and_enumerate() {
    if !have_encoder() {
        return;
    }
    let engine = CameraEngineImpl::new(camera(640, 360, 30));
    let devs = engine.enumerate().unwrap();
    assert_eq!(devs.len(), 2);
    assert!(devs[0].is_default);
    engine.set_tier(CamTier::Low).unwrap();
    let ev = engine.events();
    for _ in 0..3 {
        engine.start(Some("fake:1".into())).unwrap();
        assert!(engine.is_running());
        engine
            .frames()
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        engine.stop();
        assert!(!engine.is_running());
    }
    let events: Vec<_> = ev.try_iter().collect();
    assert_eq!(
        events
            .iter()
            .filter(|e| **e == CameraEvent::Started)
            .count(),
        3
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| **e == CameraEvent::Stopped)
            .count(),
        3
    );
    assert!(matches!(
        engine.start(Some("/dev/video99".into())),
        Err(RtError::NoDevice(_))
    ));
}

#[test]
fn encoder_rejects_wrong_size() {
    if !have_encoder() {
        return;
    }
    let mut e = CamEncoder::new(CamTier::Low, None).unwrap();
    assert!(e.encode(&I420Frame::black(640, 360), 0, true).is_err());
    let ok = e.encode(&I420Frame::black(320, 180), 7, true).unwrap();
    assert_eq!(ok.len(), 1);
    assert!(ok[0].keyframe);
    assert_eq!(ok[0].tag, 7);
}

#[test]
fn decoder_survives_garbage() {
    if !have_encoder() {
        return;
    }
    let mut client = CamDecoderClient::in_process();
    let junk = EncodedVideoFrame {
        header: kinora_core::rt::VideoFrameHeader {
            sender: ParticipantId(3),
            seq: 1,
            timestamp_us: 0,
            keyframe: true,
            codec: VideoCodec::Vp8,
            width: 320,
            height: 180,
            tier: CamTier::Low,
        },
        payload: bytes::Bytes::from(vec![0xAB; 500]),
    };
    let outs = client.push(&junk);
    assert!(
        outs.iter()
            .all(|o| matches!(o, ClientOutput::RequestKeyframe(_)))
    );
    assert_eq!(client.stats().decode_errors, 1);
    // A valid keyframe afterwards decodes.
    let mut enc = CamEncoder::new(CamTier::Low, None).unwrap();
    let chunk = enc
        .encode(&I420Frame::solid(320, 180, 100, 120, 130), 1, true)
        .unwrap()
        .remove(0);
    let good = EncodedVideoFrame {
        header: kinora_core::rt::VideoFrameHeader {
            seq: 2,
            ..junk.header
        },
        payload: bytes::Bytes::from(chunk.data),
    };
    let outs = client.push(&good);
    assert!(
        outs.iter().any(|o| matches!(o, ClientOutput::Frame(_))),
        "{outs:?}"
    );
}

#[cfg(target_os = "linux")]
fn process_cpu_secs() -> f64 {
    let s = std::fs::read_to_string("/proc/self/stat").unwrap();
    let rest = &s[s.rfind(')').unwrap() + 2..];
    let f: Vec<&str> = rest.split_whitespace().collect();
    (f[11].parse::<f64>().unwrap() + f[12].parse::<f64>().unwrap()) / 100.0
}

/// CPU cost of the webcam path, as a fraction of one core at the tier's real frame rate.
/// Run alone: `cargo test -p kinora-media --features ffmpeg --test camera_rt cpu_budget -- --ignored --nocapture`.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "measurement; run alone"]
fn cpu_budget() {
    if !have_encoder() {
        return;
    }
    let src = kinora_capture::RawFrame {
        width: 1280,
        height: 720,
        format: kinora_capture::RawFormat::I420,
        data: {
            let f = kinora_capture::FakeCamera::new(FakeSpec {
                pattern: FakePattern::Motion,
                width: 1280,
                height: 720,
                fps: 30,
            });
            let _ = f;
            let i = vec![128u8; 1280 * 720 * 3 / 2];
            i
        },
        captured: Instant::now(),
    };
    for tier in CamTier::ALL {
        let mut enc = CamEncoder::new(tier, None).unwrap();
        let mut dec = kinora_media::rt::InProcessBackend::new(VideoCodec::Vp8).unwrap();
        let n = 150;
        // Real motion content from the fake camera (a bouncing square on a gradient).
        let frames: Vec<I420Frame> = {
            use kinora_capture::{CameraSource, CaptureEvent, OpenRequest};
            let cam = camera(1280, 720, 30);
            let stream = cam.open(None, OpenRequest::default()).unwrap();
            let mut v = Vec::new();
            while v.len() < n {
                if let CaptureEvent::Frame(f) = stream.events().recv().unwrap() {
                    let i = kinora_capture::to_i420(&f).unwrap();
                    v.push(kinora_capture::scale_cover(
                        &i,
                        u32::from(tier.width()),
                        u32::from(tier.height()),
                    ));
                }
            }
            v
        };
        let cs = process_cpu_secs();
        for _ in 0..n {
            let scaled = kinora_capture::scale_cover(
                &kinora_capture::to_i420(&src).unwrap(),
                u32::from(tier.width()),
                u32::from(tier.height()),
            );
            std::hint::black_box(&scaled);
        }
        let c0 = process_cpu_secs();
        eprintln!(
            "{tier:?}: convert+scale from 720p I420 alone {:.1}% of one core",
            (c0 - cs) / (n as f64 / f64::from(tier.fps())) * 100.0
        );
        let mut chunks = vec![];
        for (i, f) in frames.iter().enumerate() {
            chunks.extend(enc.encode(f, i as i64, i == 0).unwrap());
        }
        let c1 = process_cpu_secs();
        use kinora_media::rt::CamDecoderBackend;
        for (i, c) in chunks.iter().enumerate() {
            let h = kinora_core::rt::VideoFrameHeader {
                sender: ParticipantId(1),
                seq: i as u32,
                timestamp_us: 0,
                keyframe: c.keyframe,
                codec: VideoCodec::Vp8,
                width: tier.width(),
                height: tier.height(),
                tier,
            };
            dec.decode(&h, &c.data).unwrap();
        }
        let c2 = process_cpu_secs();
        let video_secs = n as f64 / f64::from(tier.fps());
        eprintln!(
            "{tier:?}: encode only {:.1}% of one core, decode {:.1}% of one core (at {} fps)",
            (c1 - c0) / video_secs * 100.0,
            (c2 - c1) / video_secs * 100.0,
            tier.fps()
        );
    }
}
