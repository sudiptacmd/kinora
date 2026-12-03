//! Turns what the guest can see (playhead, buffers, bytes arriving) into the numbers the ladder
//! decides on. The app calls this on every tick, and the slow-link test calls the same code.

use std::time::{Duration, Instant};

use kinora_core::Micros;
use kinora_core::rt::Tier;

use super::link::{HOST_PACED_BUFFER, LinkEstimator, ORIGINAL_PACED_BUFFER};
use crate::guest::ConnectionQuality;

/// After a source is opened or the playhead jumps, caches are empty and the link idle: the
/// ladder waits this long before it believes what it sees.
const QUIET_AFTER_OPEN: Duration = Duration::from_secs(5);
const QUIET_AFTER_JUMP: Duration = Duration::from_secs(4);

/// What the guest sees on one tick.
#[derive(Debug, Clone, Copy)]
pub struct Sighting<'a> {
    /// Current time.
    pub now: Instant,
    /// The player's position, movie microseconds.
    pub playhead_us: Micros,
    /// A tier or the original has been committed since the room was joined.
    pub started: bool,
    /// The tier that is playing.
    pub current: Tier,
    /// End of what has been received of the live tier that is playing, if one is.
    pub live_received_until_us: Option<Micros>,
    /// Size of the original file in bytes and the movie's length in microseconds.
    pub file: (u64, Micros),
    /// The connection's counters.
    pub quality: &'a ConnectionQuality,
}

/// The ladder's inputs for this tick.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Reading {
    /// Playable time buffered ahead of the playhead, if known.
    pub buffer: Option<Duration>,
    /// Goodput to plan with, bits per second (0: unknown).
    pub goodput_bps: u64,
    /// The source was just opened or jumped: take no decisions yet.
    pub quiet: bool,
}

impl Reading {
    /// The `(time, buffer)` sample the ladder wants while playing. With the buffer unknown (the
    /// original on a link much faster than the movie) it is taken to be ample, so that only
    /// a sustained collapse is acted on.
    pub fn sample(&self, elapsed: Duration) -> (Duration, Duration) {
        (elapsed, self.buffer.unwrap_or(UNKNOWN_BUFFER))
    }
}

/// Stand-in for an unknown buffer: enough that a collapse waits for a full window of evidence
/// (the estimate right after one still holds the good times) but is not left for long.
const UNKNOWN_BUFFER: Duration = Duration::from_secs(8);

/// Per-guest state behind [`Reading`]s.
#[derive(Debug, Default)]
pub struct Ladder {
    link: LinkEstimator,
    last_playhead: Option<(Instant, Micros)>,
    quiet_until: Option<Instant>,
}

impl Ladder {
    /// Interpret one tick.
    pub fn read(&mut self, s: Sighting<'_>) -> Reading {
        let Sighting {
            now,
            playhead_us,
            started,
            current,
            live_received_until_us,
            file: (size, duration_us),
            quality,
        } = s;
        if self.last_playhead.is_none() && !started {
            self.quiet_until = Some(now + QUIET_AFTER_OPEN);
        }
        if let Some((at, before)) = self.last_playhead.replace((now, playhead_us)) {
            let expected = now.duration_since(at).as_micros() as Micros;
            if (playhead_us - before - expected).abs() > 1_500_000 {
                self.link.reset();
                self.quiet_until = Some(now + QUIET_AFTER_JUMP);
            }
        }
        let source_bps =
            (duration_us > 0 && size > 0).then(|| size as f64 * 8.0 / (duration_us as f64 / 1e6));
        let buffer = match live_received_until_us {
            Some(until) => Some(Duration::from_micros((until - playhead_us).max(0) as u64)),
            None => source_bps
                // The range reader keeps only a short read-ahead, so its buffer says little
                // while the link is much faster than the movie.
                .filter(|bps| quality.download_bps as f64 <= bps * 3.0)
                .map(|bps| {
                    Duration::from_secs_f64(quality.buffered_ahead_bytes as f64 * 8.0 / bps)
                }),
        };
        self.link
            .observe(now, quality.received_bytes, quality.active_bps);
        let paced_above = if current == Tier::Original {
            ORIGINAL_PACED_BUFFER
        } else {
            HOST_PACED_BUFFER
        };
        // A backlog of range reads for the original, and what arrives is clearly under what
        // playback needs: the link is the limit. (A backlog on a machine that is merely busy
        // still delivers at playback speed and is left alone.)
        let demand_unmet = current == Tier::Original
            && quality.reads_in_flight >= 3
            && source_bps
                .zip(self.link.arrival_bps())
                .is_some_and(|(need, arrival)| (arrival as f64) < need * 0.7);
        let goodput_bps =
            self.link
                .goodput(now, quality.download_bps, buffer, paced_above, demand_unmet);
        Reading {
            buffer,
            goodput_bps,
            quiet: self.quiet_until.is_some_and(|until| now < until),
        }
    }

    /// Forget the history (a new stream or room).
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}
