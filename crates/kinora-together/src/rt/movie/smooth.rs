//! Slow links must feel smooth: a repeatable, window-less check of the guest's quality ladder.
//!
//! A real host (real transcoder, real fragmented MP4, production QUIC loopback) serves a short
//! generated movie to a real guest session. The host paces the guest's movie bytes like a link of
//! a given speed. The camera-on scenario shares that link across movie, camera and voice. A
//! playout model stands in for the player: it plays the received timeline in real time, stalls
//! when the playhead catches up with what has arrived, and switches tiers at the boundary the
//! ladder asked for, exactly as the engine does. The decisions are the app's own: the same
//! `GuestMovie::plan_start`, `Ladder` and `update_with_goodput` it calls every tick.
//!
//! The playhead free-runs, as the engine's clock does: when data is missing the picture freezes
//! (a stall) but time moves on, so a source that lands late has to catch up. The original file is
//! played through a real `RemoteFile`, read at the pace of the playhead.
//!
//! Run with `KINORA_TRANSCODE_NO_HW=1 cargo test -p kinora-together --features ffmpeg-tests
//! --lib smooth -- --nocapture --test-threads=1` (needs the `ffmpeg` CLI for the fixture).

use std::io::Read;
use std::io::{Seek, SeekFrom};
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use kinora_capture::FakeCamera;
use kinora_core::Micros;
use kinora_core::PlaybackState;
use kinora_core::rt::{
    CamLimit, CamState, CamTier, CameraEngine, MediaState, MediaTransport, MicState, ParticipantId,
    Tier, VoiceEngine,
};
use kinora_media::rt::CameraEngineImpl;
use kinora_voice::testing::SimOutput;
use kinora_voice::{FakeMicBackend, FakeSignal, RtVoiceEngine, VoiceConfig};

use super::{
    GuestMovie, Ladder, LiveProgress, MovieSwitch, ORIGINAL_CUT_MARGIN_US, ORIGINAL_PREROLL_BUFFER,
    ORIGINAL_PREROLL_TIMEOUT, PendingMovie, Sighting, StartPlan,
};
use crate::{GuestOptions, GuestSession, HostSession, NetworkMode, local_time_us};

const TICK: Duration = Duration::from_millis(400);

struct Fixture(PathBuf);

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn fixture(name: &str, secs: u32) -> Option<Fixture> {
    let path =
        std::env::temp_dir().join(format!("kinora-smooth-{name}-{}.mp4", std::process::id()));
    let made = Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-nostdin", "-f", "lavfi", "-i"])
        // Noise keeps the encoders at their bitrate caps, as film grain and motion do.
        .arg(format!(
            "testsrc2=size=1280x720:rate=25:duration={secs},noise=alls=40:allf=t+u"
        ))
        .args(["-f", "lavfi", "-i"])
        .arg(format!(
            "sine=frequency=440:sample_rate=48000:duration={secs}"
        ))
        .args([
            "-c:v", "libx264", "-preset", "veryfast", "-b:v", "3M", "-g", "50",
        ])
        .args([
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-movflags",
            "+faststart",
        ])
        .arg(&path)
        .status()
        .map(|status| status.success())
        .unwrap_or(false);
    made.then_some(Fixture(path))
}

/// What the player plays: a tier stream, or the original file read at the playhead's pace.
enum Kind {
    Tier {
        progress: LiveProgress,
        /// First movie time the stream has.
        start_us: Micros,
    },
    Original {
        /// Bytes the player has read.
        pos: Arc<AtomicU64>,
        cancel: crate::ReadCanceller,
    },
}

struct Source {
    tier: Tier,
    kind: Kind,
    stop: Arc<AtomicBool>,
}

/// File geometry of the original, for the playout model.
#[derive(Clone, Copy)]
struct File {
    size: u64,
    duration_us: Micros,
}

impl File {
    fn bytes_at(self, playhead_us: f64) -> u64 {
        (self.size as f64 * playhead_us.max(0.0) / self.duration_us as f64) as u64
    }
}

/// Drain a tier reader the way the decoder's demuxer does: as fast as bytes arrive.
fn drain(mut reader: super::LiveMovieReader, start_us: Micros) -> Source {
    let stop = Arc::new(AtomicBool::new(false));
    let progress = reader.progress();
    let flag = Arc::clone(&stop);
    std::thread::spawn(move || {
        let mut buf = vec![0; 64 * 1024];
        while !flag.load(Ordering::Relaxed) {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
        }
    });
    Source {
        tier: Tier::Auto,
        kind: Kind::Tier { progress, start_us },
        stop,
    }
}

/// Play the original through a real range reader: read what the playhead needs, as the demuxer
/// does, and no more than a fraction of a second ahead of it.
fn play_original(
    mut file: crate::RemoteFile,
    geometry: File,
    playhead: Arc<AtomicI64>,
    warm: Option<(Micros, Instant)>,
) -> Source {
    let stop = Arc::new(AtomicBool::new(false));
    let pos = Arc::new(AtomicU64::new(0));
    let cancel = file.canceller();
    let (flag, done) = (Arc::clone(&stop), Arc::clone(&pos));
    std::thread::spawn(move || {
        let start = warm.map_or_else(|| playhead.load(Ordering::Relaxed), |(start, _)| start);
        let head = geometry.bytes_at(start as f64);
        if file.seek(SeekFrom::Start(head)).is_err() {
            return;
        }
        if let Some((_, deadline)) = warm
            && file
                .buffer_ahead(ORIGINAL_PREROLL_BUFFER, deadline)
                .is_err()
        {
            return;
        }
        done.store(head, Ordering::Relaxed);
        let mut buf = vec![0; 16 * 1024];
        while !flag.load(Ordering::Relaxed) {
            let want = geometry
                .bytes_at(playhead.load(Ordering::Relaxed) as f64 + 300_000.0)
                .min(geometry.size);
            let at = done.load(Ordering::Relaxed);
            if at >= want {
                std::thread::sleep(Duration::from_millis(10));
                continue;
            }
            let len = ((want - at) as usize).min(buf.len());
            match file.read(&mut buf[..len]) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    done.store(at + n as u64, Ordering::Relaxed);
                }
            }
        }
    });
    Source {
        tier: Tier::Original,
        kind: Kind::Original { pos, cancel },
        stop,
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Kind::Original { cancel, .. } = &self.kind {
            cancel.cancel();
        }
    }
}

#[derive(Default, Debug)]
struct Report {
    /// Time from the join to the first picture, milliseconds.
    start_ms: u64,
    /// Tier changes as (seconds into playback, tier), the first being the start.
    tiers: Vec<(f64, Tier)>,
    /// Stalls as (seconds into playback, length in ms).
    stalls: Vec<(f64, u64)>,
    /// Longest silence between two voice packets reaching the guest (from the host), milliseconds.
    voice_gap_ms: u64,
    /// Likewise reaching the host from the guest (0 when the guest is not talking).
    voice_gap_up_ms: u64,
    /// The camera limit the guest was last told (the host's budget for its link).
    cam_limit: CamLimit,
    /// Highest tier actually delivered before and after the link slows down.
    camera_before: Option<CamTier>,
    camera_after: Option<CamTier>,
    low_frames_after: usize,
    /// Voice packet count and gap on this connection, separately for each end.
    voice_down: (u64, u64),
    voice_up: (u64, u64),
}

impl Report {
    fn longest_after(&self, secs: f64) -> u64 {
        self.stalls
            .iter()
            .map(|(at, ms)| ms.saturating_sub(((secs - at).max(0.0) * 1_000.0) as u64))
            .max()
            .unwrap_or(0)
    }

    fn switches(&self) -> usize {
        self.tiers.len().saturating_sub(1)
    }
}

struct Run {
    movie: GuestMovie,
    guest: GuestSession,
    ladder: Ladder,
    file: File,
    report: Report,
    source: Option<Source>,
    /// Movie time at the playhead, microseconds (shared with the original's reader).
    playhead: Arc<AtomicI64>,
    stalled_since: Option<Instant>,
    switching: Option<tokio::task::JoinHandle<crate::Result<PendingMovie>>>,
    staged: Option<Staged>,
    started: Option<Instant>,
    ticks: u32,
}

struct Staged {
    pending: PendingMovie,
    original: Option<Source>,
    /// Cleared once the Original cache is warm and can meet the requested boundary.
    deadline: Option<Instant>,
}

impl Run {
    fn head(&self) -> f64 {
        self.playhead.load(Ordering::Relaxed) as f64
    }

    /// Is there a picture for the playhead?
    fn covered(&self, source: &Source) -> bool {
        let head = self.head();
        match &source.kind {
            Kind::Tier { progress, start_us } => {
                head >= *start_us as f64 && head < progress.received_until_us() as f64
            }
            Kind::Original { pos, .. } => pos.load(Ordering::Relaxed) >= self.file.bytes_at(head),
        }
    }

    /// Playable time ahead of the playhead, as the app estimates it.
    fn since(&self) -> f64 {
        self.started.map_or(0.0, |s| s.elapsed().as_secs_f64())
    }

    /// Move the clock by `dt` and note whether the picture froze.
    fn advance(&mut self, now: Instant, dt: Duration) {
        let moved = self.head() + dt.as_micros() as f64;
        self.playhead.store(moved as i64, Ordering::Relaxed);
        let covered = self
            .source
            .as_ref()
            .is_some_and(|source| self.covered(source));
        if covered {
            self.finish_stall(now);
        } else {
            self.stalled_since.get_or_insert(now - dt);
        }
    }

    fn finish_stall(&mut self, now: Instant) {
        if let Some(since) = self.stalled_since.take() {
            let at = self.started.map_or(0.0, |s| (since - s).as_secs_f64());
            self.report
                .stalls
                .push((at, (now - since).as_millis() as u64));
        }
    }

    /// The old source plays on until the boundary the new one starts at, or until it has nothing.
    fn handover(&mut self) {
        let head = self.head();
        let Some(staged) = &mut self.staged else {
            return;
        };
        let pending = &staged.pending;
        let original_upgrade = pending.request().original_upgrade;
        let start = pending.start.start_us as f64;
        if let Some(deadline) = staged.deadline {
            if Instant::now() >= deadline || head + ORIGINAL_CUT_MARGIN_US as f64 >= start {
                self.movie.reject(pending.request());
                self.staged = None;
                return;
            }
            if let Some(Source {
                kind: Kind::Original { pos, .. },
                ..
            }) = &staged.original
                && pos.load(Ordering::Relaxed) >= self.file.bytes_at(start)
            {
                staged.deadline = None;
            } else {
                return;
            }
        }
        let old_dry = self.source.as_ref().is_none_or(|old| !self.covered(old));
        if head + 50_000.0 < start && (original_upgrade || !old_dry) {
            return;
        }
        let Staged {
            mut pending,
            original,
            ..
        } = self.staged.take().expect("staged");
        if self.movie.commit(&pending).unwrap_or(false) {
            let tier = pending.start.tier;
            let mut next = match (pending.reader.take(), original) {
                (Some(reader), _) => drain(reader, pending.start.start_us),
                (None, Some(original)) => original,
                (None, None) => match self.guest.fresh_original() {
                    Some(file) => play_original(file, self.file, Arc::clone(&self.playhead), None),
                    None => return,
                },
            };
            next.tier = tier;
            self.source = Some(next);
            self.report.tiers.push((self.since(), tier));
        }
    }

    async fn sample(&mut self, now: Instant) {
        let Some(source) = &self.source else { return };
        let quality = self.guest.quality();
        let state = self.movie.state();
        let current = state.as_ref().map_or(source.tier, |s| s.current);
        let reading = self.ladder.read(Sighting {
            now,
            playhead_us: self.head() as Micros,
            started: self.started.is_some(),
            current,
            live_received_until_us: match &source.kind {
                Kind::Tier { progress, .. } => Some(progress.received_until_us()),
                Kind::Original { .. } => None,
            },
            file: (self.file.size, self.file.duration_us),
            quality: &quality,
        });
        self.guest.set_playback_buffer(reading.buffer);
        self.ticks += 1;
        if self.ticks.is_multiple_of(5) {
            eprintln!(
                "  t={:.1}s tier={:?} buffer={:?}s measured={}k active={}k goodput={}k quiet={}",
                self.since(),
                current,
                reading
                    .buffer
                    .map(|b| (b.as_secs_f64() * 10.0).round() / 10.0),
                quality.download_bps / 1000,
                quality.active_bps / 1000,
                reading.goodput_bps / 1000,
                reading.quiet
            );
        }
        let switching = self.switching.is_some() || self.staged.is_some();
        if let Kind::Tier { progress, .. } = &source.kind {
            let warming_original = state.as_ref().and_then(|s| s.pending) == Some(Tier::Original);
            progress.set_hold(switching && !warming_original);
        }
        self.movie
            .hold_original(switching && matches!(source.kind, Kind::Original { .. }));
        if let Some(task) = &self.switching
            && task.is_finished()
        {
            let task = self.switching.take().expect("task");
            let done = task.await;
            eprintln!(
                "  first fragment ready: ok={} at t={:.1}s",
                matches!(done, Ok(Ok(_))),
                self.since()
            );
            if let Ok(Ok(pending)) = done {
                let deadline = pending
                    .request()
                    .original_upgrade
                    .then(|| now + ORIGINAL_PREROLL_TIMEOUT);
                let original = deadline.map(|deadline| {
                    play_original(
                        self.guest.fresh_original().expect("original reader"),
                        self.file,
                        Arc::clone(&self.playhead),
                        Some((pending.start.start_us, deadline)),
                    )
                });
                self.staged = Some(Staged {
                    pending,
                    original,
                    deadline,
                });
            }
        }
        if reading.quiet || self.switching.is_some() || self.staged.is_some() {
            return;
        }
        let sample = Some(reading.sample(TICK));
        if let Some(request) =
            self.movie
                .update_with_goodput(self.head() as Micros, sample, reading.goodput_bps)
        {
            self.begin(request, reading.buffer, current);
        }
    }

    fn begin(&mut self, request: MovieSwitch, buffer: Option<Duration>, current: Tier) {
        let movie = self.movie.clone();
        let urgent = buffer.is_none_or(|b| b < Duration::from_secs(6)) || request.tier < current;
        eprintln!(
            "  request {:?} at media {:.1}s (playhead {:.1}s, buffer {:?}, urgent {urgent}) at t={:.1}s",
            request.tier,
            request.start_us as f64 / 1e6,
            self.head() / 1e6,
            buffer.map(|b| b.as_secs_f64()),
            self.since()
        );
        self.switching = Some(tokio::spawn(
            async move { movie.prepare(request, urgent).await },
        ));
    }
}

/// Someone talks: a 440 Hz fake microphone through the real voice engine, over the room's own
/// connection, for the whole run.
fn talks(room: &crate::rt::Room, local: ParticipantId) -> Arc<RtVoiceEngine> {
    let engine = RtVoiceEngine::new(
        Arc::new(room.clone()),
        Arc::new(FakeMicBackend::new(FakeSignal::parse("sine:440").unwrap())),
        Arc::new(SimOutput::new(48_000, 1)),
        VoiceConfig::fake_mic(local),
    )
    .unwrap();
    engine.start_capture().unwrap();
    engine.set_mic_state(MicState::Live);
    room.set_my_media(MediaState {
        mic: MicState::Live,
        ..MediaState::default()
    })
    .unwrap();
    Arc::new(engine)
}

async fn rig(
    secs: u32,
    name: &str,
) -> Option<(Fixture, HostSession, GuestSession, Arc<RtVoiceEngine>)> {
    let clip = fixture(name, secs)?;
    let host = HostSession::bind(
        &clip.0,
        i64::from(secs) * 1_000_000,
        NetworkMode::Loopback,
        |_| async { true },
    )
    .await
    .unwrap();
    let path = clip.0.clone();
    let transcoder =
        tokio::task::spawn_blocking(move || kinora_media::transcode::Transcoder::probe(&path))
            .await
            .unwrap()
            .expect("transcoder probe");
    host.movie().install(Arc::new(transcoder)).unwrap();
    host.broadcast_sync(PlaybackState::Playing, 0, 1.0, local_time_us())
        .unwrap();
    let voice = talks(&host.room(), ParticipantId::HOST);
    let guest = GuestSession::connect(
        &host.ticket().unwrap(),
        GuestOptions {
            network: NetworkMode::Loopback,
            ..GuestOptions::default()
        },
    )
    .await
    .unwrap();
    Some((clip, host, guest, voice))
}

fn camera_on(room: crate::rt::Room) -> tokio::task::JoinHandle<()> {
    let camera = CameraEngineImpl::new(Arc::new(FakeCamera::parse("motion:640x360@30").unwrap()));
    camera.set_budget(room.camera_budget().unwrap());
    camera.start(None).unwrap();
    room.set_my_media(MediaState {
        mic: MicState::Live,
        cam: CamState::On,
        ..MediaState::default()
    })
    .unwrap();
    tokio::spawn(async move {
        let frames = camera.frames();
        let mut last_budget = None;
        loop {
            let budget = (room.camera_budget().unwrap(), room.camera_paused());
            if last_budget != Some(budget) {
                last_budget = Some(budget);
                camera.set_budget(budget.0);
                camera.request_keyframe();
            }
            for frame in frames.try_iter() {
                let _ = room.send_video(frame);
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
}

fn apply_rate(host: &HostSession, rate: u64, host_camera: bool) {
    if host_camera {
        host.room().test_link().set_rate(rate);
    } else {
        host.movie().set_test_rate(rate);
    }
}

/// What a scenario does.
struct Scenario {
    /// Seconds of playback to run.
    secs: f64,
    /// Link speed in bits per second from the given second of playback on.
    rates: &'static [(f64, u64)],
    /// The viewer's own pick at the start (Auto when `None`).
    choice: Option<Tier>,
    /// Go back to Auto at this second.
    auto_at: Option<f64>,
    /// The guest talks too (voice both ways).
    guest_talks: bool,
    host_camera: bool,
}

/// Join, play, and report what the viewer experienced.
async fn play(host: &HostSession, guest: GuestSession, scenario: Scenario) -> Report {
    let host_room = host.room();
    let guest_room = guest.room();
    let camera = scenario.host_camera.then(|| camera_on(host_room.clone()));
    let camera_rx = guest_room.video_rx();
    let origin = Instant::now();
    apply_rate(host, scenario.rates[0].1, scenario.host_camera);
    host.broadcast_sync(PlaybackState::Playing, 0, 1.0, local_time_us())
        .unwrap();
    let movie = guest.movie().unwrap();
    movie.subscribe().wait_for(Option::is_some).await.unwrap();
    if let Some(choice) = scenario.choice {
        movie.set_choice(choice).unwrap();
    }
    let meta = guest.file_meta().clone();
    let file = File {
        size: meta.size,
        duration_us: meta.duration_us,
    };
    let host_pos = origin.elapsed().as_micros() as Micros;
    let plan = movie.plan_start(host_pos).await.unwrap();
    let first_picture = origin.elapsed();
    let playhead = Arc::new(AtomicI64::new(0));
    let (source, start_us) = match plan {
        StartPlan::Tier {
            mut pending,
            link_bps,
        } => {
            eprintln!(
                "start: {:?} at {} ms, link probe {} kbps",
                pending.start.tier,
                first_picture.as_millis(),
                link_bps / 1000
            );
            let reader = pending.reader.take().expect("live reader");
            let start = pending.start.start_us;
            let mut source = drain(reader, start);
            source.tier = pending.start.tier;
            assert!(movie.commit(&pending).unwrap());
            (source, start)
        }
        StartPlan::Original => {
            eprintln!("start: Original at {} ms", first_picture.as_millis());
            let head = origin.elapsed().as_micros() as i64;
            playhead.store(head, Ordering::Relaxed);
            let source = play_original(
                guest.fresh_original().expect("original reader"),
                file,
                Arc::clone(&playhead),
                None,
            );
            let request = movie
                .update_with_goodput(head, None, 50_000_000)
                .expect("the ladder confirms the original");
            let pending = movie.prepare(request, false).await.unwrap();
            assert!(movie.commit(&pending).unwrap());
            (source, head)
        }
    };
    playhead.store(start_us, Ordering::Relaxed);
    // The player holds the first picture until the host reaches it.
    tokio::time::sleep(
        Duration::from_micros(start_us.max(0) as u64).saturating_sub(origin.elapsed()),
    )
    .await;
    let started = Instant::now();
    let mut run = Run {
        movie: movie.clone(),
        guest,
        ladder: Ladder::default(),
        file,
        report: Report {
            start_ms: first_picture.as_millis() as u64,
            tiers: vec![(0.0, source.tier)],
            ..Report::default()
        },
        source: Some(source),
        playhead,
        stalled_since: None,
        switching: None,
        staged: None,
        started: Some(started),
        ticks: 0,
    };
    let mut rate = scenario.rates[0].1;
    let mut last = Instant::now();
    let _ = crate::rt::voice_arrivals_by_direction();
    let _guest_voice = scenario.guest_talks.then(|| {
        let room = run.guest.room();
        let me = room.participant_id().expect("guest id");
        talks(&room, me)
    });
    let mut next_tick = Instant::now() + TICK;
    let mut auto_at = scenario.auto_at;
    while started.elapsed().as_secs_f64() < scenario.secs {
        tokio::time::sleep(Duration::from_millis(20)).await;
        let now = Instant::now();
        run.advance(now, now - last);
        last = now;
        if scenario.host_camera {
            let me = guest_room.participant_id().expect("guest id");
            run.report.cam_limit = guest_room
                .subscribe()
                .borrow()
                .participants
                .iter()
                .find(|p| p.id == me)
                .map_or(CamLimit::Full, |p| p.route_quality.cam_limit);
            let collapse = scenario.rates[1].0;
            for frame in camera_rx.try_iter() {
                assert_eq!(frame.header.sender, ParticipantId::HOST);
                let tier = Some(frame.header.tier);
                if run.since() < collapse {
                    run.report.camera_before = run.report.camera_before.max(tier);
                } else if run.since() >= collapse + 20.0 {
                    run.report.camera_after = run.report.camera_after.max(tier);
                    run.report.low_frames_after += usize::from(frame.header.tier == CamTier::Low);
                }
            }
        }
        let (down, up) = crate::rt::voice_arrivals_by_direction();
        if down.packets > 20 {
            run.report.voice_gap_ms = run.report.voice_gap_ms.max(down.max_gap_ms);
        }
        if up.packets > 20 {
            run.report.voice_gap_up_ms = run.report.voice_gap_up_ms.max(up.max_gap_ms);
        }
        let due = scenario
            .rates
            .iter()
            .rev()
            .find(|(at, _)| run.since() >= *at)
            .map_or(rate, |&(_, bps)| bps);
        if due != rate {
            rate = due;
            apply_rate(host, rate, scenario.host_camera);
            eprintln!("link now {} kbps at {:.1} s", rate / 1000, run.since());
        }
        if auto_at.is_some_and(|at| run.since() >= at) {
            movie.set_choice(Tier::Auto).unwrap();
            auto_at = None;
        }
        run.handover();
        if now >= next_tick {
            next_tick = now + TICK;
            run.sample(now).await;
        }
    }
    run.finish_stall(Instant::now());
    if let Some(camera) = camera {
        camera.abort();
        run.report.voice_down = guest_room.test_voice();
        run.report.voice_up = host_room.test_voice();
    }
    eprintln!(
        "voice: longest gap host to guest {} ms, guest to host {} ms",
        run.report.voice_gap_ms, run.report.voice_gap_up_ms
    );
    assert!(
        run.report.voice_gap_ms <= 200,
        "voice gap {} ms",
        run.report.voice_gap_ms
    );
    assert!(
        run.report.voice_gap_up_ms <= 200,
        "voice gap up {} ms",
        run.report.voice_gap_up_ms
    );
    eprintln!("tiers {:?}", run.report.tiers);
    eprintln!("stalls {:?}", run.report.stalls);
    run.report
}

/// A real-time movie that keeps the encoders at their caps.
const LENGTH: u32 = 60;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn joining_on_a_one_megabit_link_starts_fast_and_plays_without_stalls() {
    let Some((_clip, host, guest, _voice)) = rig(LENGTH, "join").await else {
        eprintln!("ffmpeg CLI cannot make a fixture: skipping");
        return;
    };
    let report = play(
        &host,
        guest,
        Scenario {
            secs: 22.0,
            rates: &[(0.0, 1_000_000)],
            choice: None,
            auto_at: None,
            guest_talks: false,
            host_camera: false,
        },
    )
    .await;
    eprintln!(
        "SMOOTH join 1 Mbit/s: first picture {} ms, longest stall {} ms, tiers {:?}",
        report.start_ms,
        report.longest_after(0.0),
        report.tiers
    );
    assert!(
        report.start_ms <= 3_000,
        "movie took {} ms to start",
        report.start_ms
    );
    assert_eq!(report.tiers[0].1, Tier::P360, "{:?}", report.tiers);
    assert!(
        report.longest_after(0.0) <= 500,
        "stalls {:?}",
        report.stalls
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sudden_collapse_to_one_megabit_switches_once_and_keeps_playing() {
    let Some((_clip, host, guest, _voice)) = rig(LENGTH, "collapse").await else {
        eprintln!("ffmpeg CLI cannot make a fixture: skipping");
        return;
    };
    // Start on a tier (the viewer's own pick), then let Auto take over when the link collapses.
    let report = play(
        &host,
        guest,
        Scenario {
            secs: 40.0,
            rates: &[(0.0, 4_000_000), (14.0, 1_000_000)],
            choice: Some(Tier::P720),
            auto_at: Some(4.0),
            guest_talks: false,
            host_camera: false,
        },
    )
    .await;
    eprintln!(
        "SMOOTH collapse 4 -> 1 Mbit/s at 14 s: tiers {:?}, stalls {:?}",
        report.tiers, report.stalls
    );
    // The new tier takes over once it has a few fragments in hand (the old one's buffer pays for
    // the wait), well before that buffer runs out.
    let (at, _) = report
        .tiers
        .iter()
        .find(|(at, tier)| *at > 14.0 && *tier == Tier::P360)
        .expect("the ladder must drop to 360p");
    assert!(*at < 14.0 + 14.0, "dropped to 360p only at {at:.1} s");
    assert!(
        report.longest_after(14.0) <= 500,
        "stalls {:?}",
        report.stalls
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_collapse_while_playing_the_original_lands_ahead_and_plays_on() {
    let Some((_clip, host, guest, _voice)) = rig(LENGTH, "original").await else {
        eprintln!("ffmpeg CLI cannot make a fixture: skipping");
        return;
    };
    let report = play(
        &host,
        guest,
        Scenario {
            secs: 45.0,
            rates: &[(0.0, 20_000_000), (15.0, 1_000_000)],
            choice: None,
            auto_at: None,
            guest_talks: false,
            host_camera: false,
        },
    )
    .await;
    eprintln!(
        "SMOOTH original collapse 20 -> 1 Mbit/s at 15 s: tiers {:?}, stalls {:?}",
        report.tiers, report.stalls
    );
    assert_eq!(report.tiers[0].1, Tier::Original, "{:?}", report.tiers);
    let (landed, tier) = report
        .tiers
        .iter()
        .find(|(at, tier)| *at > 15.0 && tier.is_transcoded())
        .expect("the ladder must leave the original");
    assert_eq!(*tier, Tier::P360, "{:?}", report.tiers);
    assert!(*landed < 15.0 + 12.0, "landed at {landed:.1} s");
    // Whatever froze before the new tier took over, once it has, playback must be smooth.
    assert!(
        report.longest_after(*landed) <= 500,
        "stalls {:?}",
        report.stalls
    );
    assert_eq!(report.switches(), 1, "{:?}", report.tiers);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_healthy_link_never_switches_and_never_stalls() {
    let Some((_clip, host, guest, _voice)) = rig(LENGTH, "healthy").await else {
        eprintln!("ffmpeg CLI cannot make a fixture: skipping");
        return;
    };
    // Good links of different speeds, with dips that are still good.
    let report = play(
        &host,
        guest,
        Scenario {
            secs: 55.0,
            rates: &[
                (0.0, 20_000_000),
                (15.0, 8_000_000),
                (30.0, 12_000_000),
                (40.0, 5_000_000),
            ],
            choice: None,
            auto_at: None,
            guest_talks: false,
            host_camera: false,
        },
    )
    .await;
    eprintln!(
        "SMOOTH healthy 20/8/12/5 Mbit/s: tiers {:?}, stalls {:?}",
        report.tiers, report.stalls
    );
    assert_eq!(report.switches(), 0, "{:?}", report.tiers);
    assert!(
        report.longest_after(0.0) <= 500,
        "stalls {:?}",
        report.stalls
    );
}

/// Voice must outlive everything the movie does: a minute of talking both ways over the real
/// connection while the ladder switches tiers (the link falls, then recovers). Regression for a
/// voice stream that went silent a few seconds in.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn voice_stays_continuous_both_ways_while_the_movie_switches_tiers() {
    let Some((_clip, host, guest, _voice)) = rig(80, "voice").await else {
        eprintln!("ffmpeg CLI cannot make a fixture: skipping");
        return;
    };
    let report = play(
        &host,
        guest,
        Scenario {
            secs: 65.0,
            rates: &[(0.0, 4_000_000), (15.0, 1_000_000), (40.0, 6_000_000)],
            choice: Some(Tier::P720),
            auto_at: Some(4.0),
            guest_talks: true,
            host_camera: false,
        },
    )
    .await;
    eprintln!(
        "SMOOTH voice both ways: tiers {:?}, up {} ms, down {} ms",
        report.tiers, report.voice_gap_up_ms, report.voice_gap_ms
    );
    assert!(report.switches() >= 2, "{:?}", report.tiers);
    assert!(
        report.longest_after(report.tiers[1].0) <= 500,
        "stalls {:?}",
        report.stalls
    );
    assert!(
        report.voice_gap_up_ms > 0,
        "the guest's voice never arrived"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stepping_up_to_original_is_seamless() {
    let Some((_clip, host, guest, _voice)) = rig(LENGTH, "step-up-original").await else {
        eprintln!("ffmpeg CLI cannot make a fixture: skipping");
        return;
    };
    let report = play(
        &host,
        guest,
        Scenario {
            secs: 42.0,
            rates: &[(0.0, 4_000_000), (10.0, 14_000_000)],
            choice: Some(Tier::P480),
            auto_at: Some(10.0),
            guest_talks: false,
            host_camera: true,
        },
    )
    .await;
    assert_eq!(report.tiers[0].1, Tier::P480);
    let (index, &(landed, _)) = report
        .tiers
        .iter()
        .enumerate()
        .find(|(_, (_, tier))| *tier == Tier::Original)
        .expect("the recovered link must switch to Original");
    assert!((10.0..32.0).contains(&landed), "landed at {landed:.1} s");
    assert_eq!(index + 1, report.tiers.len(), "{:?}", report.tiers);
    assert!(
        report.longest_after(10.0) <= 500,
        "stalls {:?}",
        report.stalls
    );
}

/// A real camera feed shares the movie's 1 Mbit/s link after the collapse.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_one_megabit_guest_gets_voice_and_the_movie_first_and_a_small_camera() {
    let Some((_clip, host, guest, _voice)) = rig(LENGTH, "budget").await else {
        eprintln!("ffmpeg CLI cannot make a fixture: skipping");
        return;
    };
    let report = play(
        &host,
        guest,
        Scenario {
            secs: 46.0,
            rates: &[(0.0, 8_000_000), (14.0, 1_000_000)],
            choice: Some(Tier::P480),
            auto_at: Some(14.0),
            guest_talks: true,
            host_camera: true,
        },
    )
    .await;
    eprintln!("SMOOTH camera-on budget: {report:?}");
    assert_eq!(report.tiers[0].1, Tier::P480);
    let (landed, _) = report
        .tiers
        .get(1)
        .expect("the movie must switch after collapse");
    assert_eq!(report.tiers[1].1, Tier::P360, "{:?}", report.tiers);
    assert!(*landed >= 14.0 && *landed < 28.0, "switched at {landed}");
    assert!(
        report.longest_after(*landed) <= 500,
        "stalls {:?}",
        report.stalls
    );
    assert!(
        report.camera_before > Some(CamTier::Low),
        "no full-size camera frames"
    );
    assert_eq!(report.cam_limit, CamLimit::Tier(CamTier::Low));
    assert_eq!(report.camera_after, Some(CamTier::Low));
    assert!(
        report.low_frames_after >= 30,
        "camera did not resume at Low"
    );
    for (packets, max_gap_ms) in [report.voice_down, report.voice_up] {
        assert!(packets >= 1_500, "only {packets} voice packets arrived");
        assert!(max_gap_ms <= 200, "voice gap of {max_gap_ms} ms");
    }
}
