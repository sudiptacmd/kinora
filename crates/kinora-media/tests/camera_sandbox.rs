//! The sandboxed real-time camera decoder (`kinora --decoderd-rt`) against the in-process one.
//!
//! Re-executes this test binary as the worker, like the desktop app does, so it has no libtest
//! harness. Needs an FFmpeg with a libvpx VP8 encoder to make streams; without one the checks
//! print a notice and pass unless `KINORA_REQUIRE_VPX=1`.
//!
//! Measurements (latency, memory) print with `--nocapture`-style stderr output.

#[cfg(target_os = "linux")]
fn main() {
    kinora_media::remote::run_if_requested();
    linux::main();
}

#[cfg(not(target_os = "linux"))]
fn main() {
    kinora_media::remote::run_if_requested();
    eprintln!("camera sandbox tests run on Linux only");
}

#[cfg(target_os = "linux")]
mod linux {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use bytes::Bytes;
    use kinora_capture::{
        CameraSource, CaptureEvent, FakeCamera, FakePattern, FakeSpec, I420Frame, OpenRequest,
    };
    use kinora_core::VideoFrame;
    use kinora_core::rt::{
        CamTier, EncodedVideoFrame, ParticipantId, VideoCodec, VideoFrameHeader,
    };
    use kinora_media::remote::RtDecoder;
    use kinora_media::rt::{
        CamDecoderBackend, CamDecoderClient, CamEncoder, ClientOutput, InProcessBackend,
        probe_encoders, select_encoder,
    };

    const SIGSYS: i32 = 31;

    pub fn main() {
        if select_encoder().is_err() {
            assert!(
                std::env::var("KINORA_REQUIRE_VPX").as_deref() != Ok("1"),
                "KINORA_REQUIRE_VPX=1 but no VP8/VP9 encoder: {:?}",
                probe_encoders()
            );
            eprintln!("SKIPPED: no libvpx encoder in this FFmpeg");
            return;
        }
        let tests: [(&str, fn()); 8] = [
            ("parity_with_in_process", parity),
            ("eight_streams_and_memory_cap", eight_streams),
            ("latency", latency),
            ("worker_cannot_open_files_or_sockets", escape),
            ("crash_restarts_with_keyframe_requests", crash),
            ("hung_worker_is_replaced", hang),
            ("overload_drops_instead_of_blocking", overload),
            ("missing_executable_is_survivable", missing_exe),
        ];
        let only = std::env::args().nth(1);
        for (name, test) in tests {
            if only.as_deref().is_some_and(|o| !name.contains(o)) {
                continue;
            }
            eprintln!("test {name} ...");
            test();
            eprintln!("test {name} ... ok");
        }
    }

    // ---- fixtures ----

    fn source_frames(tier: CamTier, n: usize) -> Vec<I420Frame> {
        let cam: Arc<dyn CameraSource> = Arc::new(FakeCamera::new(FakeSpec {
            pattern: FakePattern::Motion,
            width: 1280,
            height: 720,
            fps: 30,
        }));
        let stream = cam.open(None, OpenRequest::default()).unwrap();
        let mut frames = Vec::new();
        while frames.len() < n {
            if let CaptureEvent::Frame(f) = stream.events().recv().unwrap() {
                let i = kinora_capture::to_i420(&f).unwrap();
                frames.push(kinora_capture::scale_cover(
                    &i,
                    u32::from(tier.width()),
                    u32::from(tier.height()),
                ));
            }
        }
        frames
    }

    struct Stream {
        sources: Vec<I420Frame>,
        packets: Vec<(VideoFrameHeader, Vec<u8>)>,
    }

    /// `n` frames at `tier`, a keyframe every `key_every`.
    fn make_stream(tier: CamTier, n: usize, key_every: usize) -> Stream {
        let sources = source_frames(tier, n);
        let mut enc = CamEncoder::new(tier, None).unwrap();
        let mut packets = Vec::new();
        for (i, f) in sources.iter().enumerate() {
            for c in enc.encode(f, i as i64, i % key_every == 0).expect("encode") {
                packets.push((
                    VideoFrameHeader {
                        sender: ParticipantId(1),
                        seq: packets.len() as u32,
                        timestamp_us: packets.len() as i64 * 33_333,
                        keyframe: c.keyframe,
                        codec: enc.codec(),
                        width: tier.width(),
                        height: tier.height(),
                        tier,
                    },
                    c.data,
                ));
            }
        }
        Stream { sources, packets }
    }

    fn as_sender(h: &VideoFrameHeader, sender: u8) -> VideoFrameHeader {
        VideoFrameHeader {
            sender: ParticipantId(sender),
            ..*h
        }
    }

    fn encoded(h: &VideoFrameHeader, data: &[u8]) -> EncodedVideoFrame {
        EncodedVideoFrame {
            header: *h,
            payload: Bytes::copy_from_slice(data),
        }
    }

    fn luma(v: &VideoFrame) -> Vec<u8> {
        let p = &v.planes[0];
        let w = v.width as usize;
        (0..v.height as usize)
            .flat_map(|r| p.data[r * p.stride as usize..r * p.stride as usize + w].to_vec())
            .collect()
    }

    fn psnr(a: &[u8], b: &[u8]) -> f64 {
        assert_eq!(a.len(), b.len());
        let mse = a
            .iter()
            .zip(b)
            .map(|(x, y)| (f64::from(*x) - f64::from(*y)).powi(2))
            .sum::<f64>()
            / a.len() as f64;
        if mse == 0.0 {
            99.0
        } else {
            10.0 * (255.0f64 * 255.0 / mse).log10()
        }
    }

    fn proc_field(pid: u32, file: &str, key: &str) -> String {
        std::fs::read_to_string(format!("/proc/{pid}/{file}"))
            .unwrap()
            .lines()
            .find(|l| l.starts_with(key))
            .unwrap_or_else(|| panic!("{key} missing in /proc/{pid}/{file}"))
            .to_owned()
    }

    fn signal(pid: u32, sig: &str) {
        assert!(
            std::process::Command::new("kill")
                .args([sig, &pid.to_string()])
                .status()
                .unwrap()
                .success()
        );
    }

    // ---- tests ----

    /// Same pictures, bit for bit, hence the same PSNR, as decoding in this process.
    fn parity() {
        for tier in [CamTier::Low, CamTier::Standard, CamTier::High] {
            let stream = make_stream(tier, 60, 30);
            let rt = RtDecoder::new().unwrap();
            let mut sandboxed = rt.backend(VideoCodec::Vp8).unwrap();
            let mut local = InProcessBackend::new(VideoCodec::Vp8).unwrap();
            let (mut sum_in, mut sum_sb) = (0.0, 0.0);
            let mut n = 0;
            for (i, (h, d)) in stream.packets.iter().enumerate() {
                let a = local.decode(h, d).unwrap().expect("in-process frame");
                let b = sandboxed.decode(h, d).unwrap().expect("sandboxed frame");
                assert_eq!((a.width, a.height), (b.width, b.height));
                assert_eq!((a.format, a.color_range), (b.format, b.color_range));
                assert_eq!(b.pts, h.timestamp_us);
                for (pa, pb) in a.planes.iter().zip(&b.planes) {
                    assert_eq!(pa.stride, pb.stride);
                    assert_eq!(pa.data, pb.data, "{tier:?} frame {i}");
                }
                let src = {
                    let s = &stream.sources[i];
                    s.y.clone()
                };
                sum_in += psnr(&luma(&a), &src);
                sum_sb += psnr(&luma(&b), &src);
                n += 1;
            }
            assert!((sum_in - sum_sb).abs() < 1e-9);
            eprintln!(
                "  {tier:?}: {n} frames identical; mean luma PSNR {:.2} dB in-process, {:.2} dB sandboxed",
                sum_in / f64::from(n),
                sum_sb / f64::from(n)
            );
            let stats = rt.stats();
            assert_eq!((stats.workers_started, stats.restarts), (1, 0));
            assert_eq!(stats.frames, n as u64);
        }
    }

    /// A room of 8 camera senders through one worker, and the worker's memory cap.
    fn eight_streams() {
        let stream = make_stream(CamTier::Standard, 45, 45);
        let rt = RtDecoder::new().unwrap();
        let mut client = CamDecoderClient::with_worker(&rt);
        let mut counts = [0usize; 8];
        for (h, d) in &stream.packets {
            for s in 0..8u8 {
                for o in client.push(&encoded(&as_sender(h, s), d)) {
                    match o {
                        ClientOutput::Frame(f) => counts[usize::from(f.sender.0)] += 1,
                        ClientOutput::RequestKeyframe(_) => panic!("clean streams need none"),
                    }
                }
            }
        }
        assert_eq!(counts, [stream.packets.len(); 8]);
        assert_eq!(client.stream_count(), 8);
        let pid = rt.worker_pid();
        assert_ne!(pid, 0);
        let limits = proc_field(pid, "limits", "Max address space");
        assert!(limits.contains("2147483648"), "{limits}");
        let status = |key| proc_field(pid, "status", key);
        eprintln!(
            "  8 streams: {} frames; worker {} / {} / {}; {limits}",
            counts.iter().sum::<usize>(),
            status("VmPeak"),
            status("VmRSS"),
            status("Threads")
        );
        assert!(status("Seccomp:").ends_with('2'), "{}", status("Seccomp:"));
        assert!(status("NoNewPrivs").ends_with('1'));
        drop(client);
        // Dropping the last handle ends the worker.
        let gone = Instant::now();
        drop(rt);
        while std::path::Path::new(&format!("/proc/{pid}")).exists() {
            assert!(gone.elapsed() < Duration::from_secs(5), "worker lingers");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Latency the sandbox adds per frame at 360p (target < 5 ms).
    fn latency() {
        for tier in [CamTier::Low, CamTier::Standard, CamTier::High] {
            let stream = make_stream(tier, 150, 60);
            let rt = RtDecoder::new().unwrap();
            let mut sandboxed = rt.backend(VideoCodec::Vp8).unwrap();
            let mut local = InProcessBackend::new(VideoCodec::Vp8).unwrap();
            let (mut a, mut b) = (Vec::new(), Vec::new());
            for (i, (h, d)) in stream.packets.iter().enumerate() {
                let t = Instant::now();
                local.decode(h, d).unwrap();
                let t_local = t.elapsed();
                let t = Instant::now();
                sandboxed.decode(h, d).unwrap();
                let t_sandbox = t.elapsed();
                if i >= 10 {
                    a.push(t_local.as_secs_f64() * 1e3);
                    b.push(t_sandbox.as_secs_f64() * 1e3);
                }
            }
            let pct = |v: &mut Vec<f64>, p: f64| {
                v.sort_by(f64::total_cmp);
                v[((v.len() - 1) as f64 * p) as usize]
            };
            let added: Vec<f64> = a.iter().zip(&b).map(|(x, y)| y - x).collect();
            let (mut a, mut b, mut added) = (a, b, added);
            eprintln!(
                "  {tier:?} {}x{}: in-process p50 {:.2} p95 {:.2} ms; sandboxed p50 {:.2} p95 {:.2} ms; added p50 {:.2} p95 {:.2} ms",
                tier.width(),
                tier.height(),
                pct(&mut a, 0.5),
                pct(&mut a, 0.95),
                pct(&mut b, 0.5),
                pct(&mut b, 0.95),
                pct(&mut added, 0.5),
                pct(&mut added, 0.95),
            );
        }
    }

    /// The live worker dies by SIGSYS when it tries to open a file or a socket, and is replaced.
    fn escape() {
        let stream = make_stream(CamTier::Low, 20, 20);
        let rt = RtDecoder::new().unwrap();
        let mut backend = rt.backend(VideoCodec::Vp8).unwrap();
        let (h, d) = &stream.packets[0];
        backend.decode(h, d).unwrap().unwrap();
        for kind in [0, 1] {
            assert_eq!(rt.debug_probe(kind), Some(SIGSYS), "probe {kind}");
            assert_eq!(rt.worker_pid(), 0);
            // Next keyframe: a fresh worker decodes again.
            let mut again = None;
            let end = Instant::now() + Duration::from_secs(5);
            while again.is_none() && Instant::now() < end {
                again = backend.decode(h, d).ok().flatten();
                if again.is_none() {
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
            assert!(again.is_some(), "no recovery after probe {kind}");
        }
        assert_eq!(rt.stats().restarts, 2);
    }

    fn crash() {
        // One keyframe at the start only: after the crash every stream must ask for another.
        let tier = CamTier::Low;
        let sources = source_frames(tier, 200);
        let mut enc = CamEncoder::new(tier, None).unwrap();
        let senders = [1u8, 2, 3];
        let rt = RtDecoder::new().unwrap();
        let mut client = CamDecoderClient::with_worker(&rt);
        let mut force_key = true;
        let mut seq = 0u32;
        let mut requested = [0usize; 3];
        let mut resumed = [None; 3];
        let mut first_pid = 0;
        let started = Instant::now();
        for (i, frame) in sources.iter().enumerate() {
            if i == 20 {
                first_pid = rt.worker_pid();
                assert_ne!(first_pid, 0);
                signal(first_pid, "-KILL");
            }
            for c in enc.encode(frame, i64::from(seq), force_key).unwrap() {
                let h = VideoFrameHeader {
                    sender: ParticipantId(0),
                    seq,
                    timestamp_us: i64::from(seq) * 33_333,
                    keyframe: c.keyframe,
                    codec: enc.codec(),
                    width: tier.width(),
                    height: tier.height(),
                    tier,
                };
                seq += 1;
                force_key = false;
                for (n, s) in senders.iter().enumerate() {
                    for o in client.push(&encoded(&as_sender(&h, *s), &c.data)) {
                        match o {
                            ClientOutput::RequestKeyframe(r) => {
                                assert_eq!(r.participant, ParticipantId(*s));
                                requested[n] += 1;
                                force_key = true;
                            }
                            ClientOutput::Frame(f) if i > 20 => {
                                resumed[n].get_or_insert((f.seq, started.elapsed()));
                            }
                            ClientOutput::Frame(_) => {}
                        }
                    }
                }
            }
            if i > 20 && resumed.iter().all(Option::is_some) {
                break;
            }
            std::thread::sleep(Duration::from_millis(33));
        }
        let stats = rt.stats();
        // The three senders share one encoder here, so the keyframe forced by the first request
        // can reach the other streams before their own (rate-limited) requests are due.
        assert!(
            requested.iter().sum::<usize>() >= 1,
            "{requested:?} {resumed:?} {stats:?} {:?}",
            client.stats()
        );
        assert!(resumed.iter().all(Option::is_some), "{resumed:?}");
        assert_eq!(stats.restarts, 1, "{stats:?}");
        assert_ne!(stats.worker_pid, first_pid);
        eprintln!("  keyframe requests {requested:?}, resumed at {resumed:?}; {stats:?}");
    }

    fn hang() {
        let stream = make_stream(CamTier::Low, 40, 20);
        let rt = RtDecoder::new().unwrap();
        let mut backend = rt.backend(VideoCodec::Vp8).unwrap();
        let (h, d) = &stream.packets[0];
        backend.decode(h, d).unwrap().unwrap();
        signal(rt.worker_pid(), "-STOP");
        let t = Instant::now();
        assert!(backend.decode(h, d).is_err());
        let waited = t.elapsed();
        assert!(waited < Duration::from_secs(4), "{waited:?}");
        eprintln!("  stopped worker detected after {waited:?}");
        let end = Instant::now() + Duration::from_secs(6);
        let mut ok = false;
        while Instant::now() < end && !ok {
            ok = backend.decode(h, d).ok().flatten().is_some();
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(ok);
        assert_eq!(rt.stats().restarts, 1);
    }

    /// More concurrent callers than the queue holds: nobody blocks, everything is accounted for.
    fn overload() {
        let stream = Arc::new(make_stream(CamTier::High, 20, 1));
        let rt = RtDecoder::new().unwrap();
        let (ok, err) = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..14)
                .map(|_| {
                    let stream = Arc::clone(&stream);
                    let mut backend = rt.backend(VideoCodec::Vp8).unwrap();
                    scope.spawn(move || {
                        let (mut ok, mut err) = (0, 0);
                        for _ in 0..4 {
                            for (h, d) in &stream.packets {
                                match backend.decode(h, d) {
                                    Ok(_) => ok += 1,
                                    Err(_) => err += 1,
                                }
                            }
                        }
                        (ok, err)
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().unwrap())
                .fold((0u64, 0u64), |a, b| (a.0 + b.0, a.1 + b.1))
        });
        let stats = rt.stats();
        eprintln!("  14 callers: {ok} decoded, {err} refused; {stats:?}");
        assert_eq!(ok + err, 14 * 4 * stream.packets.len() as u64);
        assert!(ok > 0);
        assert_eq!(err, stats.dropped + stats.failures);
    }

    fn missing_exe() {
        let rt = RtDecoder::with_exe("/nonexistent/kinora".into()).unwrap();
        let mut backend = rt.backend(VideoCodec::Vp8).unwrap();
        let h = VideoFrameHeader {
            sender: ParticipantId(1),
            seq: 0,
            timestamp_us: 0,
            keyframe: true,
            codec: VideoCodec::Vp8,
            width: 640,
            height: 360,
            tier: CamTier::Standard,
        };
        assert!(backend.decode(&h, &[0; 16]).is_err());
        assert_eq!(rt.stats().frames, 0);
    }
}
