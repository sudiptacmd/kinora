//! Shared pacing and budget calculations for media and range streams.

use std::time::{Duration, Instant};

use kinora_core::rt::consts::VIDEO_DELTA_DEADLINE_MS;
use kinora_core::rt::{CamTier, LinkStats, PriorityClass};

pub(crate) const RANGE_CHUNK_BYTES: usize = 4 * 1024;
pub(crate) const URGENT_BUFFER_SECS: u64 = 6;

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

/// Rate at which the first fragment of a tier is sent: the guest is waiting on it.
pub(crate) const OPENING_FRAGMENT_BPS: u64 = 40_000_000;

/// How far ahead of the host's playhead a tier stream is sent, in movie microseconds. Tiers
/// that small links play get a deeper buffer: it is cheap in bytes and is what rides out a dip.
pub(crate) fn prefetch_us(tier_bps: u64) -> kinora_core::Micros {
    if tier_bps <= SLOW_LINK_TIER_BPS {
        14_000_000
    } else {
        8_000_000
    }
}

pub(crate) fn range_priority(urgent: bool) -> PriorityClass {
    if urgent {
        PriorityClass::MovieUrgent
    } else {
        PriorityClass::MoviePrefetch
    }
}

pub(crate) fn video_tier(stats: LinkStats, movie_bps: u64, participants: usize) -> Option<CamTier> {
    if stats.relayed && stats.rtt_ms > 300 {
        return None;
    }
    if stats.goodput_bps == 0 {
        return Some(CamTier::High);
    }
    let streams = participants.saturating_sub(1).max(1) as u64;
    let reserved = movie_bps.saturating_mul(12) / 10 + 48_000 * streams;
    let per_camera = stats.goodput_bps.saturating_sub(reserved) / streams;
    CamTier::ALL
        .into_iter()
        .rev()
        .find(|tier| u64::from(tier.wire_kbps()) * 1000 <= per_camera)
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

/// No initial range burst. A slow read or a missed scheduling tick does not bank credit.
#[derive(Debug)]
pub(crate) struct Pacer(pub(crate) tokio::time::Instant);

impl Pacer {
    pub(crate) fn reserve(
        &mut self,
        now: tokio::time::Instant,
        bytes: usize,
        bps: u64,
    ) -> tokio::time::Instant {
        self.0 = self.0.max(now) + Duration::from_secs_f64(bytes as f64 * 8.0 / bps.max(1) as f64);
        self.0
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
    fn governor_keeps_voice_on_slow_paths_and_prefers_lower_camera_tiers() {
        let stats = LinkStats {
            goodput_bps: 10_000_000,
            ..LinkStats::default()
        };
        assert_eq!(video_tier(stats, 4_000_000, 8), Some(CamTier::High));
        assert_eq!(video_tier(stats, 7_300_000, 8), Some(CamTier::Low));
        assert_eq!(video_tier(stats, 8_000_000, 8), None);
        assert_eq!(
            video_tier(
                LinkStats {
                    relayed: true,
                    rtt_ms: 301,
                    ..stats
                },
                0,
                2
            ),
            None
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
