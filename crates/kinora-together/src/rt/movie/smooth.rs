//! Slow links must feel smooth: a repeatable, window-less check of the guest's quality ladder.
//!
//! A real host (real transcoder, real fragmented MP4, production QUIC loopback) serves a short
//! generated movie to a real guest session. The host paces the guest's movie bytes like a link of
//! a given speed (the same token-bucket idea as `SimLink`, applied where the bytes leave). A
//! playout model stands in for the player: it plays the received timeline in real time, stalls
//! when the playhead catches up with what has arrived, and switches tiers at the boundary the
//! ladder asked for, exactly as the engine does. The decisions are the app's own: the same
//! `GuestMovie::plan_start`, `LinkEstimator` and `update_with_goodput` it calls every tick.
//!
//! Run with `KINORA_TRANSCODE_NO_HW=1 cargo test -p kinora-together --features ffmpeg-tests
//! --lib smooth -- --nocapture` (needs the `ffmpeg` CLI for the fixture).

use std::io::Read;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use kinora_core::Micros;
use kinora_core::PlaybackState;
use kinora_core::rt::Tier;

use super::{GuestMovie, LinkEstimator, LiveProgress, MovieSwitch, PendingMovie, StartPlan};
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

/// What the player has: the tier it plays and the media time received for it.
struct Source {
    tier: Tier,
    progress: LiveProgress,
    stop: Arc<AtomicBool>,
}

/// Drain a tier reader the way the decoder's demuxer does: as fast as bytes arrive.
fn drain(mut reader: super::LiveMovieReader) -> (Arc<AtomicBool>, LiveProgress) {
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
    (stop, progress)
}

#[derive(Default, Debug)]
struct Report {
    /// Time from the join to the first picture, milliseconds.
    start_ms: u64,
    tiers: Vec<(f64, Tier)>,
    /// Stalls as (seconds into playback, length in ms).
    stalls: Vec<(f64, u64)>,
}

impl Report {
    fn longest_after(&self, secs: f64) -> u64 {
        self.stalls
            .iter()
            .filter(|(at, _)| *at >= secs)
            .map(|(_, ms)| *ms)
            .max()
            .unwrap_or(0)
    }
}

struct Run {
    movie: GuestMovie,
    guest: GuestSession,
    link: LinkEstimator,
    report: Report,
    source: Option<Source>,
    /// Movie time at the playhead, microseconds.
    playhead: f64,
    playing_since: Option<Instant>,
    stalled_since: Option<Instant>,
    switching: Option<tokio::task::JoinHandle<crate::Result<PendingMovie>>>,
    staged: Option<PendingMovie>,
    started: Option<Instant>,
    ticks: u32,
}

impl Run {
    fn buffer(&self) -> Duration {
        self.source.as_ref().map_or(Duration::ZERO, |source| {
            Duration::from_micros(
                (source.progress.received_until_us() as f64 - self.playhead).max(0.0) as u64,
            )
        })
    }

    /// Advance the player by `dt`: play what has arrived, stall at the end of it.
    fn advance(&mut self, now: Instant, dt: Duration) {
        let Some(source) = &self.source else { return };
        let received = source.progress.received_until_us() as f64;
        let advance = dt.as_micros() as f64;
        if self.playhead + advance <= received {
            self.playhead += advance;
            if let Some(since) = self.stalled_since.take() {
                let at = self.started.map_or(0.0, |s| (since - s).as_secs_f64());
                self.report
                    .stalls
                    .push((at, (now - since).as_millis() as u64));
            }
        } else {
            self.playhead = self.playhead.max(received.min(self.playhead + advance));
            self.stalled_since.get_or_insert(now - dt);
        }
    }

    /// The old tier plays on until the boundary the new one starts at.
    fn handover(&mut self, now: Instant) {
        let Some(pending) = &self.staged else { return };
        let start = pending.start.start_us as f64;
        let old_runs_dry = self
            .source
            .as_ref()
            .is_none_or(|old| (old.progress.received_until_us() as f64) <= self.playhead + 1_000.0);
        if self.playhead + 50_000.0 < start && !old_runs_dry {
            return;
        }
        let mut pending = self.staged.take().expect("staged");
        if self.movie.commit(&pending).unwrap_or(false)
            && let Some(reader) = pending.reader.take()
        {
            let (stop, progress) = drain(reader);
            if let Some(old) = self.source.replace(Source {
                tier: pending.start.tier,
                progress,
                stop,
            }) {
                old.stop.store(true, Ordering::Relaxed);
            }
            // A late switch skips what the clock has passed; waiting for the new tier is a stall.
            self.playhead = self.playhead.max(start);
            let at = self.started.map_or(0.0, |s| (now - s).as_secs_f64());
            self.report.tiers.push((at, pending.start.tier));
        }
    }

    async fn sample(&mut self, now: Instant) {
        let received = self.guest.quality().received_bytes;
        self.link
            .observe(now, received, self.guest.quality().active_bps);
        let quality = self.guest.quality();
        let buffer = self.buffer();
        let goodput = self.link.goodput(
            now,
            quality.download_bps,
            Some(buffer),
            super::HOST_PACED_BUFFER,
            0,
        );
        self.ticks += 1;
        if self.ticks.is_multiple_of(5) {
            eprintln!(
                "  t={:.1}s tier={:?} buffer={:.1}s measured={}k arrival={:?}k goodput={}k",
                self.started.map_or(0.0, |s| s.elapsed().as_secs_f64()),
                self.source.as_ref().map(|s| s.tier),
                buffer.as_secs_f64(),
                quality.download_bps / 1000,
                self.link.arrival_bps().map(|b| b / 1000),
                goodput / 1000
            );
        }
        if self.ticks.is_multiple_of(5) {
            eprintln!(
                "    state {:?} switching={} staged={}",
                self.movie.state().map(|s| (s.current, s.pending)),
                self.switching.is_some(),
                self.staged.is_some()
            );
        }
        if self.switching.is_none() && self.staged.is_none() {
            let playing = self.source.is_some();
            let sample = playing.then_some((TICK, buffer));
            if let Some(request) =
                self.movie
                    .update_with_goodput(self.playhead as Micros, sample, goodput)
            {
                self.begin(request, buffer);
            }
        }
        if let Some(source) = &self.source {
            source
                .progress
                .set_hold(self.switching.is_some() || self.staged.is_some());
        }
        if let Some(task) = &self.switching
            && task.is_finished()
        {
            let task = self.switching.take().expect("task");
            let done = task.await;
            eprintln!(
                "  first fragment ready: ok={} at t={:.1}s",
                matches!(done, Ok(Ok(_))),
                self.started.map_or(0.0, |s| s.elapsed().as_secs_f64())
            );
            if let Ok(Ok(pending)) = done {
                self.staged = Some(pending);
            }
        }
    }

    fn begin(&mut self, request: MovieSwitch, buffer: Duration) {
        let movie = self.movie.clone();
        let downshift = self
            .source
            .as_ref()
            .is_some_and(|source| request.tier < source.tier);
        let urgent = buffer < Duration::from_secs(6) || downshift;
        eprintln!(
            "  request {:?} at media {:.1}s (playhead {:.1}s, buffer {:.1}s, urgent {urgent}) at t={:.1}s",
            request.tier,
            request.start_us as f64 / 1e6,
            self.playhead / 1e6,
            buffer.as_secs_f64(),
            self.started.map_or(0.0, |s| s.elapsed().as_secs_f64())
        );
        self.switching = Some(tokio::spawn(
            async move { movie.prepare(request, urgent).await },
        ));
    }
}

async fn rig(secs: u32, name: &str) -> Option<(Fixture, HostSession, GuestSession)> {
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
    let guest = GuestSession::connect(
        &host.ticket().unwrap(),
        GuestOptions {
            network: NetworkMode::Loopback,
            ..GuestOptions::default()
        },
    )
    .await
    .unwrap();
    Some((clip, host, guest))
}

/// Join, play for `secs` of wall time with the link at `rates` (bits per second, switched at the
/// given seconds into playback), and report what the viewer experienced.
#[allow(clippy::too_many_arguments)]
async fn play(
    host: &HostSession,
    guest: GuestSession,
    began: Instant,
    host_origin: Instant,
    secs: f64,
    rates: &[(f64, u64)],
    choice: Option<Tier>,
    auto_at: Option<f64>,
) -> Report {
    let movie = guest.movie().unwrap();
    movie.subscribe().wait_for(Option::is_some).await.unwrap();
    if let Some(choice) = choice {
        movie.set_choice(choice).unwrap();
    }
    let host_pos = host_origin.elapsed().as_micros() as Micros;
    let StartPlan::Tier {
        mut pending,
        link_bps,
    } = movie.plan_start(host_pos).await.unwrap()
    else {
        panic!("a slow link must start on a quality tier, never the original");
    };
    let first_picture = began.elapsed();
    let first_start = pending.start.start_us as f64;
    let reader = pending.reader.take().expect("live reader");
    let (stop, progress) = drain(reader);
    let mut run = Run {
        movie: movie.clone(),
        guest,
        link: LinkEstimator::default(),
        report: Report {
            start_ms: first_picture.as_millis() as u64,
            ..Report::default()
        },
        source: Some(Source {
            tier: pending.start.tier,
            progress,
            stop,
        }),
        playhead: pending.start.start_us as f64,
        playing_since: None,
        stalled_since: None,
        switching: None,
        staged: None,
        started: None,
        ticks: 0,
    };
    assert!(movie.commit(&pending).unwrap());
    run.report.tiers.push((0.0, pending.start.tier));
    eprintln!(
        "start: {:?} at {} ms, link probe {} kbps",
        pending.start.tier,
        run.report.start_ms,
        link_bps / 1000
    );
    // The player holds the first picture until the host reaches it.
    let wait = Duration::from_micros(pending.start.start_us.max(0) as u64)
        .saturating_sub(host_origin.elapsed());
    tokio::time::sleep(wait).await;
    let started = Instant::now();
    run.started = Some(started);
    run.playing_since = Some(started);
    let mut rate = rates[0].1;
    host.movie().set_test_rate(rate);
    let mut last = Instant::now();
    let mut next_tick = Instant::now() + TICK;
    while started.elapsed().as_secs_f64() < secs {
        tokio::time::sleep(Duration::from_millis(20)).await;
        let now = Instant::now();
        run.advance(now, now - last);
        last = now;
        let due = rates
            .iter()
            .rev()
            .find(|(at, _)| started.elapsed().as_secs_f64() >= *at)
            .map_or(rate, |&(_, bps)| bps);
        if due != rate {
            rate = due;
            host.movie().set_test_rate(rate);
            eprintln!(
                "link now {} kbps at {:.1} s",
                rate / 1000,
                started.elapsed().as_secs_f64()
            );
        }
        if let Some(at) = auto_at
            && started.elapsed().as_secs_f64() >= at
        {
            movie.set_choice(Tier::Auto).unwrap();
        }
        run.handover(now);
        if now >= next_tick {
            next_tick = now + TICK;
            run.sample(now).await;
        }
    }
    eprintln!("tiers {:?}", run.report.tiers);
    eprintln!("stalls {:?}", run.report.stalls);
    if let Some(source) = &run.source {
        source.stop.store(true, Ordering::Relaxed);
        let media = source.progress.received_until_us() as f64 - first_start;
        eprintln!(
            "ended on {:?}; average received {} kbps over {:.0} s of media",
            source.tier,
            (run.guest.quality().received_bytes as f64 * 8.0 / (media / 1e6) / 1000.0) as u64,
            media / 1e6
        );
    }
    run.report
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn joining_on_a_one_megabit_link_starts_fast_and_plays_without_stalls() {
    let Some((_clip, host, guest)) = rig(40, "join").await else {
        eprintln!("ffmpeg CLI cannot make a fixture: skipping");
        return;
    };
    host.movie().set_test_rate(1_000_000);
    let origin = Instant::now();
    host.broadcast_sync(PlaybackState::Playing, 0, 1.0, local_time_us())
        .unwrap();
    let report = play(
        &host,
        guest,
        origin,
        origin,
        22.0,
        &[(0.0, 1_000_000)],
        None,
        None,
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
    let Some((_clip, host, guest)) = rig(60, "collapse").await else {
        eprintln!("ffmpeg CLI cannot make a fixture: skipping");
        return;
    };
    // Start on 720p (the viewer's own pick), then let Auto take over when the link collapses.
    host.movie().set_test_rate(4_000_000);
    let origin = Instant::now();
    host.broadcast_sync(PlaybackState::Playing, 0, 1.0, local_time_us())
        .unwrap();
    let report = play(
        &host,
        guest,
        origin,
        origin,
        40.0,
        &[(0.0, 4_000_000), (14.0, 1_000_000)],
        Some(Tier::P720),
        Some(4.0),
    )
    .await;
    eprintln!(
        "SMOOTH collapse 4 -> 1 Mbit/s at 14 s: tiers {:?}, stalls {:?}",
        report.tiers, report.stalls
    );
    // The new tier takes over once it has a few fragments in hand (the old one's buffer pays for
    // the wait), well before that buffer runs out.
    let collapse = report
        .tiers
        .iter()
        .find(|(at, tier)| *at > 14.0 && *tier == Tier::P360);
    let (at, _) = collapse.expect("the ladder must drop to 360p");
    assert!(*at < 14.0 + 14.0, "dropped to 360p only at {at:.1} s");
    assert!(
        report.longest_after(14.0) <= 500,
        "stalls {:?}",
        report.stalls
    );
}
