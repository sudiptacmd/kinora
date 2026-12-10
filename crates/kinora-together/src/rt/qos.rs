//! Shared pacing and budget calculations for media and range streams.

use std::time::{Duration, Instant};

use kinora_core::rt::consts::VIDEO_DELTA_DEADLINE_MS;
use kinora_core::rt::movie::MOVIE_GOP_US;
use kinora_core::rt::{CamLimit, CamTier, LinkStats, PriorityClass};

use crate::path::PathKind;
use crate::tuning::{NetTuning, SendCap};

pub(crate) const RANGE_CHUNK_BYTES: usize = 4 * 1024;
pub(crate) const URGENT_BUFFER_SECS: u64 = 6;

/// Estimate on-wire bytes for streams and datagrams at the application boundary.
pub(crate) fn stream_wire_bytes(payload: u64) -> u64 {
    payload.saturating_mul(107).div_ceil(100)
}

pub(crate) const VOICE_WIRE_OVERHEAD_BYTES: u64 = 61;

pub(crate) fn movie_bps(size: u64, duration_us: i64) -> u64 {
    if duration_us <= 0 {
        return 0;
    }
    ((u128::from(size) * 8_000_000) / duration_us as u128).min(u128::from(u64::MAX)) as u64
}

pub(crate) fn range_bps(movie_bps: u64) -> u64 {
    movie_bps.saturating_mul(2).max(8_000_000)
}

/// Tiers up to this bitrate are the ones slow links play (360p and 480p).
pub(crate) const SLOW_LINK_TIER_BPS: u64 = 1_200_000;

/// How many upcoming fragments can be buffered per viewer. Small tiers cost little to cache,
/// and viewers who use them benefit most from the extra time to ride out a dip.
pub(crate) fn prefetch_fragments(tuning: &NetTuning, tier_bps: u64) -> usize {
    let count = if tier_bps <= SLOW_LINK_TIER_BPS {
        tuning.prefetch_fragments_slow
    } else {
        tuning.prefetch_fragments
    };
    count as usize
}

/// How far ahead of the host's playhead a tier stream is sent, in movie microseconds. Tiers
/// that small links play get a deeper buffer: it is cheap in bytes and is what rides out a dip.
pub(crate) fn prefetch_us(tuning: &NetTuning, tier_bps: u64) -> kinora_core::Micros {
    prefetch_fragments(tuning, tier_bps) as kinora_core::Micros * MOVIE_GOP_US
}

/// Rate at which the first fragment of a tier is sent: the guest is waiting on it.
pub(crate) fn opening_fragment_bps(tuning: &NetTuning) -> u64 {
    (tuning.opening_burst_mbps * 1_000_000.0) as u64
}

/// What the host knows about one viewer's route when it paces a movie stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ViewerRoute {
    pub path: PathKind,
    /// The viewer's reported downlink goodput; 0 until its first report.
    pub goodput_bps: u64,
    /// Voice streams the viewer receives (reserved first).
    pub voice_streams: usize,
}

/// Upper bound on the rate at which movie bytes may be sent to one viewer, or `None` for no
/// extra cap.
///
/// * `Off`: never.
/// * `Auto`: only on a relayed path, where the relay's single TCP stream queues datagrams behind
///   a burst. The budget is the viewer's reported goodput plus probe headroom, less the voice reserve (the same
///   order as the camera budget: voice, then movie, then cameras). Before the first report the
///   goodput is unknown: send at the steady range rate, without the opening burst. The budget
///   never goes below the tier's own wire need, so a link that cannot carry the tier is left to
///   the viewer's quality ladder rather than starved here. Direct and unknown paths are not
///   capped.
/// * `Fixed`: that rate for every viewer, but not below `floor_bps` (the wire need of the
///   lowest tier on offer), so the bottom of the ladder always keeps playing. A cap under the
///   current tier's need makes the viewer measure a slow link and step down the ladder.
pub(crate) fn send_ceiling(
    cap: SendCap,
    route: &ViewerRoute,
    tier_bps: u64,
    floor_bps: u64,
) -> Option<u64> {
    match cap {
        SendCap::Off => None,
        SendCap::Fixed(mbps) => Some(((mbps * 1_000_000.0) as u64).max(floor_bps)),
        SendCap::Auto if !route.path.is_relayed() => None,
        SendCap::Auto if route.goodput_bps == 0 => Some(range_bps(tier_bps)),
        SendCap::Auto => {
            let capacity = route.goodput_bps.saturating_mul(PROBE_HEADROOM_PERCENT) / 100;
            let budget = capacity.saturating_sub(voice_budget_bps(route.voice_streams));
            Some(budget.max(movie_wire_bps(tier_bps)))
        }
    }
}

/// The send rate for one fragment: the tier's pacing rate, raised to the opening burst for the
/// first fragment, then limited by the viewer's ceiling.
pub(crate) fn fragment_rate(tier_rate: u64, opening: Option<u64>, ceiling: Option<u64>) -> u64 {
    let rate = opening.map_or(tier_rate, |burst| tier_rate.max(burst));
    ceiling.map_or(rate, |ceiling| rate.min(ceiling))
}

pub(crate) fn range_priority(urgent: bool) -> PriorityClass {
    if urgent {
        PriorityClass::MovieUrgent
    } else {
        PriorityClass::MoviePrefetch
    }
}

/// Voice reserved per incoming voice stream on a guest's downlink (Opus plus overhead).
const VOICE_RESERVE_BPS: u64 = 48_000;
/// A relayed viewer's movie is paced to its last reported goodput plus this headroom. The report
/// is measured on the paced stream itself, so without headroom the cap could only ratchet down
/// and a link that has room could never show it.
pub(crate) const PROBE_HEADROOM_PERCENT: u64 = 125;
/// Share of the measured goodput the budget plans with: the rest absorbs overhead and swings.
const BUDGET_SHARE_PERCENT: u64 = 90;

pub(crate) fn voice_budget_bps(streams: usize) -> u64 {
    VOICE_RESERVE_BPS * streams as u64
}

pub(crate) fn movie_wire_bps(payload_bps: u64) -> u64 {
    // Allow for transport overhead and variation between fragments at the same tier.
    payload_bps.saturating_mul(110) / 100
}

/// Camera tiers that fit after reserving voice and the movie, including wire overhead.
pub(crate) fn video_tier(
    stats: LinkStats,
    movie_bps: u64,
    voice_streams: usize,
    cameras: usize,
) -> Option<CamLimit> {
    if stats.relayed && stats.rtt_ms > 300 {
        // A laggy relay path swings across this line all the time on home wifi: shrink the
        // camera instead of switching it off.
        return Some(CamLimit::Tier(CamTier::Low));
    }
    if stats.goodput_bps == 0 {
        return None;
    }
    let capacity = stats.goodput_bps / 100 * BUDGET_SHARE_PERCENT;
    let reserved = movie_wire_bps(movie_bps) + voice_budget_bps(voice_streams);
    let per_camera = capacity.saturating_sub(reserved) / cameras.max(1) as u64;
    let tier = CamTier::ALL
        .into_iter()
        .rev()
        .find(|tier| u64::from(tier.wire_kbps()) * 1000 <= per_camera);
    Some(match tier {
        Some(CamTier::High) => CamLimit::Full,
        Some(tier) => CamLimit::Tier(tier),
        None => CamLimit::Paused,
    })
}

const CAM_UP_AFTER: Duration = Duration::from_secs(10);
/// Switching a camera off must be a steady verdict: one slow probe on a busy wifi link says
/// little, and each flip off and on is seen by every viewer as the picture coming and going.
const CAM_PAUSE_AFTER: Duration = Duration::from_secs(8);

/// Lower the camera ceiling quickly, but pause it only when the link stays too slow for even
/// the smallest tier. Recover one tier at a time.
#[derive(Debug, Default)]
pub(crate) struct CamGovernor {
    level: CamLimit,
    better_since: Option<Instant>,
    worse_since: Option<Instant>,
}

impl CamGovernor {
    pub(crate) fn update(&mut self, now: Instant, affordable: Option<CamLimit>) -> CamLimit {
        let Some(affordable) = affordable else {
            self.better_since = None;
            return self.level;
        };
        if affordable != CamLimit::Paused || self.level == CamLimit::Paused {
            self.worse_since = None;
        }
        match affordable.cmp(&self.level) {
            std::cmp::Ordering::Less => {
                self.better_since = None;
                let mut target = affordable;
                if affordable == CamLimit::Paused {
                    let since = *self.worse_since.get_or_insert(now);
                    if now.duration_since(since) < CAM_PAUSE_AFTER {
                        // Not yet: hold the smallest tier meanwhile.
                        target = CamLimit::Tier(CamTier::Low);
                    }
                }
                // Never skip below the smallest tier before the pause is confirmed.
                self.level = target.min(self.level);
            }
            std::cmp::Ordering::Equal => self.better_since = None,
            std::cmp::Ordering::Greater => {
                let since = *self.better_since.get_or_insert(now);
                if now.duration_since(since) >= CAM_UP_AFTER {
                    self.level = match self.level {
                        CamLimit::Paused => CamLimit::Tier(CamTier::Low),
                        CamLimit::Tier(CamTier::Low) => CamLimit::Tier(CamTier::Standard),
                        _ => CamLimit::Full,
                    };
                    self.better_since = None;
                }
            }
        }
        self.level
    }
}

pub(crate) fn video_deadline(keyframe: bool) -> tokio::time::Instant {
    tokio::time::Instant::now() + video_lifetime(keyframe)
}

pub(crate) fn video_lifetime(keyframe: bool) -> Duration {
    Duration::from_millis(if keyframe {
        750
    } else {
        u64::from(VIDEO_DELTA_DEADLINE_MS)
    })
}

/// No initial range burst. A slow read or a long stall does not bank credit, but a wake-up up to
/// one timer tick late is made up: Windows sleeps in ~15.6 ms steps, and without this every short
/// sleep loses time and the stream runs far below its rate.
#[derive(Debug)]
pub(crate) struct Pacer(pub(crate) tokio::time::Instant);

/// Lateness the pacer catches up on (one Windows timer tick).
const PACER_SLACK: Duration = Duration::from_millis(16);

impl Pacer {
    pub(crate) fn reserve(
        &mut self,
        now: tokio::time::Instant,
        bytes: usize,
        bps: u64,
    ) -> tokio::time::Instant {
        let floor = now.checked_sub(PACER_SLACK).unwrap_or(now);
        self.0 =
            self.0.max(floor) + Duration::from_secs_f64(bytes as f64 * 8.0 / bps.max(1) as f64);
        self.0
    }
}

/// Shared simulated wire for the camera-on loopback test. Camera and movie data reserve
/// serialization time on the same link. Voice is sent immediately and charged to the link.
#[cfg(test)]
#[derive(Debug, Default)]
pub(crate) struct TestLink {
    rate: std::sync::atomic::AtomicU64,
    next: std::sync::Mutex<Option<Pacer>>,
}

#[cfg(test)]
impl TestLink {
    #[cfg(feature = "ffmpeg-tests")]
    pub(crate) fn set_rate(&self, rate: u64) {
        self.rate.store(rate, std::sync::atomic::Ordering::Relaxed);
    }

    pub(crate) fn reserve(&self, bytes: usize) -> Option<tokio::time::Instant> {
        let rate = self.rate.load(std::sync::atomic::Ordering::Relaxed);
        if rate == 0 {
            return None;
        }
        let now = tokio::time::Instant::now();
        let mut next = self.next.lock().expect("test link");
        Some(next.get_or_insert(Pacer(now)).reserve(now, bytes, rate))
    }

    pub(crate) async fn pace(&self, bytes: usize) -> bool {
        if let Some(ready) = self.reserve(stream_wire_bytes(bytes as u64) as usize) {
            tokio::time::sleep_until(ready).await;
            return true;
        }
        false
    }
}

/// Token bucket for rate limits, including when an in-progress room policy changes its ceiling.
#[derive(Debug, Default)]
pub(crate) struct Bucket {
    last: Option<Instant>,
    tokens: f64,
}

impl Bucket {
    pub(crate) fn allow(&mut self, rate: f64, burst: f64, amount: f64, now: Instant) -> bool {
        self.tokens = match self.last.replace(now) {
            None => burst,
            Some(last) => {
                (self.tokens + now.saturating_duration_since(last).as_secs_f64() * rate).min(burst)
            }
        };
        if amount > self.tokens {
            return false;
        }
        self.tokens -= amount;
        true
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use kinora_core::rt::sim::{SimConfig, SimLink};

    use super::*;

    fn route(path: PathKind, goodput_bps: u64, voice_streams: usize) -> ViewerRoute {
        ViewerRoute {
            path,
            goodput_bps,
            voice_streams,
        }
    }

    fn relayed() -> PathKind {
        PathKind::Relayed {
            region: "aps1".into(),
        }
    }

    #[test]
    fn auto_caps_only_relayed_viewers_to_their_goodput_after_voice() {
        let tier = 1_900_000;
        let auto = |path, goodput, voice| {
            send_ceiling(SendCap::Auto, &route(path, goodput, voice), tier, 600_000)
        };
        // Direct and unknown paths: v0.5 behaviour.
        assert_eq!(auto(PathKind::Direct, 3_000_000, 1), None);
        assert_eq!(auto(PathKind::Unknown, 3_000_000, 1), None);
        // Relayed: 6 Mbit/s plus probe headroom, minus two voice reserves.
        assert_eq!(
            auto(relayed(), 6_000_000, 2),
            Some(7_500_000 - 2 * VOICE_RESERVE_BPS)
        );
        // Voice is taken off the top: more voice streams, less movie.
        assert!(auto(relayed(), 6_000_000, 7) < auto(relayed(), 6_000_000, 1));
        // A link slower than the tier is not starved below its wire need.
        assert_eq!(auto(relayed(), 1_000_000, 1), Some(movie_wire_bps(tier)));
        // No report yet: no opening burst, the steady range rate at most.
        assert_eq!(auto(relayed(), 0, 1), Some(range_bps(tier)));
    }

    #[test]
    fn off_never_caps_and_fixed_caps_every_path_but_keeps_the_lowest_tier_playing() {
        let tier = 1_900_000;
        for path in [PathKind::Direct, PathKind::Unknown, relayed()] {
            let r = route(path, 3_000_000, 1);
            assert_eq!(send_ceiling(SendCap::Off, &r, tier, 600_000), None);
            assert_eq!(
                send_ceiling(SendCap::Fixed(4.0), &r, tier, 600_000),
                Some(4_000_000)
            );
        }
        let r = route(PathKind::Direct, 0, 0);
        assert_eq!(
            send_ceiling(SendCap::Fixed(0.3), &r, tier, 636_000),
            Some(636_000)
        );
    }

    #[test]
    fn ceiling_limits_the_opening_burst_and_steady_rate() {
        let burst = opening_fragment_bps(&NetTuning::default());
        assert_eq!(burst, 40_000_000);
        // v0.5: no ceiling, the opening fragment goes at the burst rate.
        assert_eq!(fragment_rate(4_000_000, Some(burst), None), 40_000_000);
        assert_eq!(fragment_rate(4_000_000, None, None), 4_000_000);
        // A relayed viewer's ceiling holds the burst down too.
        assert_eq!(
            fragment_rate(4_000_000, Some(burst), Some(2_500_000)),
            2_500_000
        );
        assert_eq!(fragment_rate(4_000_000, None, Some(2_500_000)), 2_500_000);
        // A burst setting below the tier rate never slows the tier.
        assert_eq!(fragment_rate(4_000_000, Some(1_000_000), None), 4_000_000);
    }

    #[test]
    fn prefetch_follows_the_tuning_and_defaults_match_v05() {
        let t = NetTuning::default();
        assert_eq!(prefetch_fragments(&t, 578_000), 9);
        assert_eq!(prefetch_fragments(&t, 1_928_000), 6);
        let t = NetTuning {
            prefetch_fragments_slow: 4,
            prefetch_fragments: 3,
            ..t
        };
        assert_eq!(prefetch_fragments(&t, 928_000), 4);
        assert_eq!(prefetch_fragments(&t, 1_928_000), 3);
        assert_eq!(prefetch_us(&t, 1_928_000), 3 * MOVIE_GOP_US);
    }

    #[test]
    fn buckets_refill_and_a_new_cap_takes_effect_immediately() {
        let mut bucket = Bucket::default();
        let at = Instant::now();
        assert!(bucket.allow(8_000.0, 1_600.0, 1_600.0, at));
        assert!(!bucket.allow(8_000.0, 1_600.0, 1.0, at));
        assert!(bucket.allow(8_000.0, 1_600.0, 800.0, at + Duration::from_millis(100)));
        assert!(!bucket.allow(8_000.0, 400.0, 401.0, at + Duration::from_secs(1)));
    }

    #[test]
    fn one_megabit_guest_gets_voice_and_the_movie_first_then_a_small_camera() {
        let stats = |goodput_bps| LinkStats {
            goodput_bps,
            ..LinkStats::default()
        };
        assert_eq!(
            video_tier(stats(1_000_000), 546_000, 1, 1),
            Some(CamLimit::Tier(CamTier::Low))
        );
        assert_eq!(
            video_tier(stats(800_000), 546_000, 1, 1),
            Some(CamLimit::Paused)
        );
        assert_eq!(
            video_tier(stats(2_000_000), 546_000, 1, 1),
            Some(CamLimit::Full)
        );
        assert_eq!(
            video_tier(stats(1_000_000), 546_000, 2, 2),
            Some(CamLimit::Paused)
        );
        // Guest upload carries a single camera and a single voice stream.
        assert_eq!(
            video_tier(stats(350_000), 0, 1, 1),
            Some(CamLimit::Tier(CamTier::Low))
        );
        assert_eq!(video_tier(stats(160_000), 0, 1, 1), Some(CamLimit::Paused));
    }

    #[test]
    fn cameras_step_down_at_once_and_up_one_tier_after_a_sustained_margin() {
        use CamLimit::{Full, Paused, Tier};
        let start = Instant::now();
        let mut gov = CamGovernor::default();
        let low = Tier(CamTier::Low);
        let standard = Tier(CamTier::Standard);
        let mut update = |secs, limit| gov.update(start + Duration::from_secs(secs), limit);
        assert_eq!(update(0, Some(low)), low);
        assert_eq!(update(1, Some(Full)), low);
        assert_eq!(update(10, Some(Full)), low);
        assert_eq!(update(11, Some(Full)), standard);
        // A pause needs a steady verdict: the smallest tier is held meanwhile.
        assert_eq!(update(12, Some(Paused)), low);
        assert_eq!(update(15, Some(low)), low);
        assert_eq!(update(16, Some(Paused)), low);
        assert_eq!(update(23, Some(Paused)), low);
        assert_eq!(update(24, Some(Paused)), Paused);
        assert_eq!(update(25, Some(low)), Paused);
        assert_eq!(update(30, None), Paused);
        assert_eq!(update(32, Some(low)), Paused);
        assert_eq!(update(42, Some(low)), low);
    }

    #[test]
    fn governor_keeps_voice_on_slow_paths_and_prefers_lower_camera_tiers() {
        let stats = LinkStats {
            goodput_bps: 10_000_000,
            ..LinkStats::default()
        };
        assert_eq!(video_tier(stats, 3_000_000, 7, 7), Some(CamLimit::Full));
        assert_eq!(
            video_tier(stats, 4_000_000, 7, 7),
            Some(CamLimit::Tier(CamTier::Standard))
        );
        assert_eq!(
            video_tier(stats, 7_100_000, 7, 7),
            Some(CamLimit::Tier(CamTier::Low))
        );
        assert_eq!(video_tier(stats, 8_000_000, 7, 7), Some(CamLimit::Paused));
        assert_eq!(
            video_tier(
                LinkStats {
                    relayed: true,
                    rtt_ms: 301,
                    ..stats
                },
                0,
                1,
                1,
            ),
            Some(CamLimit::Tier(CamTier::Low)),
        );
    }

    #[test]
    fn voice_and_movie_play_under_saturating_av_with_simlink() {
        const LINK: u64 = 20_000_000;
        const MOVIE: u64 = 12_000_000;
        const WINDOW_US: u64 = 30_000_000;
        const MTU: usize = 1_200;
        const TICK_US: u64 = 1_000;

        #[derive(Clone, Copy)]
        struct Packet {
            class: PriorityClass,
            queued_us: u64,
            bytes: usize,
        }

        let mut link = SimLink::<Packet>::new(SimConfig {
            latency_us: 10_000,
            jitter_us: 8_000,
            bandwidth_bps: Some(LINK),
            burst_bytes: LINK / 8 / 10, // 100 ms capacity
            seed: 71,
            ..SimConfig::default()
        });
        let mut queues = [
            (PriorityClass::Voice, VecDeque::<Packet>::new()),
            (PriorityClass::MovieUrgent, VecDeque::new()),
            (PriorityClass::CamKeyframe, VecDeque::new()),
            (PriorityClass::CamDelta, VecDeque::new()),
            (PriorityClass::MoviePrefetch, VecDeque::new()),
        ];
        queues.sort_by_key(|(class, _)| std::cmp::Reverse(class.value()));
        let origin = tokio::time::Instant::now();
        let mut pacer = Pacer(origin);
        let mut next_movie = 0;
        let mut next_wire = 0;
        let mut movie_bytes = (MOVIE / 8 * 2) as usize;
        let mut minimum_buffer = movie_bytes;
        let mut stalled_ms = 0;
        let mut voice_delays = Vec::new();
        let mut voice_interarrival = Vec::new();
        let mut previous_voice = None;
        let mut dropped_camera = 0;
        let mut offered = 0u64;

        for now in (0..WINDOW_US).step_by(TICK_US as usize) {
            for (at, packet) in link.poll(now) {
                match packet.class {
                    PriorityClass::Voice => {
                        voice_delays.push(at - packet.queued_us);
                        if let Some(previous) = previous_voice {
                            let interval: u64 = at - previous;
                            voice_interarrival.push(interval.abs_diff(20_000));
                        }
                        previous_voice = Some(at);
                    }
                    PriorityClass::MovieUrgent | PriorityClass::MoviePrefetch => {
                        movie_bytes += packet.bytes
                    }
                    _ => {}
                }
            }

            let consumption = (MOVIE / 8 / 1_000) as usize;
            stalled_ms += usize::from(movie_bytes < consumption);
            movie_bytes = movie_bytes.saturating_sub(consumption);
            minimum_buffer = minimum_buffer.min(movie_bytes);

            if now % 20_000 == 0 {
                queues
                    .iter_mut()
                    .find(|(class, _)| *class == PriorityClass::Voice)
                    .unwrap()
                    .1
                    .push_back(Packet {
                        class: PriorityClass::Voice,
                        queued_us: now,
                        bytes: 121,
                    });
                offered += 121;
            }
            if now % 100_000 == 0 {
                // Multiple camera frames arrive together from different senders.
                for i in 0..130 {
                    let class = if i < 5 {
                        PriorityClass::CamKeyframe
                    } else {
                        PriorityClass::CamDelta
                    };
                    let queue = &mut queues
                        .iter_mut()
                        .find(|(item, _)| *item == class)
                        .unwrap()
                        .1;
                    queue.push_back(Packet {
                        class,
                        queued_us: now,
                        bytes: MTU,
                    });
                    offered += MTU as u64;
                }
            }
            while next_movie <= now {
                let class = range_priority(movie_bytes < (MOVIE / 8 * URGENT_BUFFER_SECS) as usize);
                // Only outstanding range traffic enters the bottleneck queue.
                if movie_bytes < (MOVIE / 8 * 7) as usize {
                    let queue = &mut queues
                        .iter_mut()
                        .find(|(item, _)| *item == class)
                        .unwrap()
                        .1;
                    if queue.len() < 200 {
                        queue.push_back(Packet {
                            class,
                            queued_us: now,
                            bytes: MTU,
                        });
                        offered += MTU as u64;
                    }
                }
                next_movie = pacer
                    .reserve(
                        origin + Duration::from_micros(next_movie),
                        MTU,
                        range_bps(MOVIE),
                    )
                    .duration_since(origin)
                    .as_micros() as u64;
            }

            for (class, queue) in &mut queues {
                if matches!(class, PriorityClass::CamKeyframe | PriorityClass::CamDelta) {
                    let lifetime =
                        video_lifetime(*class == PriorityClass::CamKeyframe).as_micros() as u64;
                    while queue.front().is_some_and(|p| now - p.queued_us >= lifetime) {
                        queue.pop_front();
                        dropped_camera += 1;
                    }
                }
            }
            next_wire = next_wire.max(now);
            while next_wire < now + TICK_US {
                // Match QUIC's class order. For ties, keep the oldest packet.
                let Some(packet) = queues.iter_mut().find_map(|(_, queue)| queue.pop_front())
                else {
                    break;
                };
                let serialization = (packet.bytes as u64 * 8_000_000).div_ceil(LINK);
                next_wire += serialization;
                assert!(link.send(next_wire, packet.bytes, packet));
            }
        }

        let p95 = |values: &mut Vec<u64>| {
            values.sort_unstable();
            values[(values.len() * 95).div_ceil(100) - 1]
        };
        let delay = p95(&mut voice_delays);
        let jitter = p95(&mut voice_interarrival);
        let min_ms = minimum_buffer as u64 * 8_000 / MOVIE;
        eprintln!(
            "SimLink 20 Mbps, 20 ms RTT, 100 ms bucket: p95 voice delay {delay} us, p95 interarrival jitter {jitter} us, movie stalls {stalled_ms} ms, minimum buffer {min_ms} ms, camera packets dropped {dropped_camera}"
        );
        assert!(offered * 8_000_000 / WINDOW_US > LINK);
        assert!(dropped_camera > 0);
        assert!(voice_delays.len() >= 1_498);
        assert!(jitter < 40_000);
        assert_eq!(stalled_ms, 0);
    }
}
