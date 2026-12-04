//! What the guest's link can carry right now, from bytes as they arrive.
//!
//! The per-fragment goodput in `RemoteStats` only changes when a fragment completes. On a link
//! that just collapsed a fragment takes seconds to finish, so that number stays high exactly when
//! it matters. The arrival rate over the last second or two does not lie: while the player is
//! short of data the host sends flat out, so what arrives is what the link carries.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use crate::rt::qos;

/// Arrival rate is taken over this much recent history.
const WINDOW: Duration = Duration::from_millis(1_800);
const SHORT_WINDOW: Duration = Duration::from_millis(900);
/// Less history than this gives no rate.
const MIN_SPAN: Duration = Duration::from_millis(700);
/// With at least this much of a transcoded tier buffered the host is pacing its own sends (it
/// holds fragments back until they are due), so the arrival rate says nothing about the link.
pub const HOST_PACED_BUFFER: Duration = Duration::from_secs(5);
/// Original byte ranges can arrive in bursts. The arrival rate only limits the estimate if
/// outstanding range requests go unanswered while the player needs data (`demand_unmet`).
pub const ORIGINAL_PACED_BUFFER: Duration = Duration::ZERO;

/// Sliding-window arrival rate and the goodput the ladder should plan with.
#[derive(Debug, Default)]
pub struct LinkEstimator {
    samples: VecDeque<(Instant, u64)>,
    /// Rate of the last fragment seen in flight: it stays the best news about the link until the
    /// next fragment is in flight, which on a paced stream can be seconds away.
    active: Option<(Instant, u64)>,
}

/// How long an in-flight fragment's rate is still believed.
const ACTIVE_LIFE: Duration = Duration::from_secs(6);

impl LinkEstimator {
    /// Record the running total of movie bytes received (`ConnectionQuality::received_bytes`) and
    /// the rate of the fragment in flight (`ConnectionQuality::active_bps`, 0 when none).
    pub fn observe(&mut self, now: Instant, received_bytes: u64, active_bps: u64) {
        if active_bps > 0 {
            self.active = Some((now, active_bps));
        }
        if self
            .samples
            .back()
            .is_some_and(|&(_, bytes)| bytes > received_bytes)
        {
            self.samples.clear();
        }
        self.samples.push_back((now, received_bytes));
        while self
            .samples
            .front()
            .is_some_and(|&(at, _)| now.duration_since(at) > WINDOW)
            && self.samples.len() > 2
        {
            self.samples.pop_front();
        }
    }

    /// Bits per second that arrived over the recent window, if there is enough history.
    pub fn arrival_bps(&self) -> Option<u64> {
        let long = self.rate_over(WINDOW)?;
        // The newest second counts too: after a collapse the long window still holds the
        // good times.
        Some(
            self.rate_over(SHORT_WINDOW)
                .map_or(long, |short| short.min(long)),
        )
    }

    fn rate_over(&self, window: Duration) -> Option<u64> {
        let (last_at, last) = *self.samples.back()?;
        let (first_at, first) = *self
            .samples
            .iter()
            .find(|(at, _)| last_at.duration_since(*at) <= window)?;
        let span = last_at.duration_since(first_at);
        (span >= MIN_SPAN)
            .then(|| (last.saturating_sub(first) as f64 * 8.0 / span.as_secs_f64()) as u64)
    }

    /// The goodput to plan with: the measured per-fragment rate, limited by the rate of the
    /// fragment in flight (0: none) and, when the player is short of data, by what is actually
    /// arriving. `measured_bps == 0` means unknown.
    pub fn goodput(
        &self,
        now: Instant,
        measured_bps: u64,
        buffer: Option<Duration>,
        host_paced_above: Duration,
        demand_unmet: bool,
    ) -> u64 {
        let active_bps = self
            .active
            .filter(|(at, _)| now.duration_since(*at) < ACTIVE_LIFE)
            .map_or(0, |(_, bps)| bps);
        let measured_bps = match (measured_bps, active_bps) {
            (0, active) => active,
            (measured, 0) => measured,
            (measured, active) => measured.min(active),
        };
        // Requests outstanding that the link is not answering are as good as an empty buffer.
        let starving = demand_unmet || buffer.is_some_and(|buffer| buffer < host_paced_above);
        match self.arrival_bps() {
            Some(arrival) if starving && measured_bps > 0 => measured_bps.min(arrival.max(1)),
            Some(arrival) if starving => arrival,
            _ => measured_bps,
        }
    }

    pub(super) fn original_goodput(
        &self,
        now: Instant,
        measured_bps: u64,
        cached: Option<Duration>,
        demand_unmet: bool,
    ) -> u64 {
        // When a healthy cache refills a few ranges at a time, a partial range can understate
        // capacity. Keep the completed-transfer estimate until a backlog goes unanswered.
        if measured_bps > 0
            && !demand_unmet
            && cached.is_some_and(|time| time >= Duration::from_secs(qos::URGENT_BUFFER_SECS))
        {
            return measured_bps;
        }
        self.goodput(
            now,
            measured_bps,
            cached,
            ORIGINAL_PACED_BUFFER,
            demand_unmet,
        )
    }

    /// Forget the history (a new stream or room).
    pub fn reset(&mut self) {
        self.samples.clear();
        self.active = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collapse_shows_within_two_seconds() {
        let start = Instant::now();
        let mut link = LinkEstimator::default();
        let mut bytes = 0;
        // 8 Mbit/s for 4 s, then 1 Mbit/s.
        for step in 0..40u64 {
            bytes += 100_000;
            link.observe(start + Duration::from_millis(step * 100), bytes, 0);
        }
        let fast = link.arrival_bps().unwrap();
        assert!(fast > 7_000_000, "{fast}");
        for step in 40..60u64 {
            bytes += 12_500;
            link.observe(start + Duration::from_millis(step * 100), bytes, 0);
        }
        let slow = link.arrival_bps().unwrap();
        assert!(slow < 1_200_000, "{slow}");
        let now = start + Duration::from_secs(6);
        let full = Some(Duration::from_secs(9));
        let low = Some(Duration::from_secs(2));
        // A well-fed player keeps the measured number: the host is pacing itself.
        assert_eq!(
            link.goodput(now, 8_000_000, full, HOST_PACED_BUFFER, false),
            8_000_000
        );
        assert!(link.goodput(now, 8_000_000, low, HOST_PACED_BUFFER, false) < 1_200_000);
    }

    #[test]
    fn a_fragment_crawling_in_is_remembered_between_fragments() {
        let start = Instant::now();
        let mut link = LinkEstimator::default();
        link.observe(start, 1_000, 900_000);
        link.observe(start + Duration::from_secs(1), 2_000, 0);
        let full = Some(Duration::from_secs(12));
        let soon = start + Duration::from_secs(3);
        assert_eq!(
            link.goodput(soon, 8_000_000, full, HOST_PACED_BUFFER, false),
            900_000
        );
        // Not for ever: a link that recovered is believed once the news is old.
        let later = start + Duration::from_secs(9);
        assert_eq!(
            link.goodput(later, 8_000_000, full, HOST_PACED_BUFFER, false),
            8_000_000
        );
    }

    #[test]
    fn the_original_trusts_the_arrival_rate_only_when_demand_goes_unmet() {
        let start = Instant::now();
        let mut link = LinkEstimator::default();
        for step in 0..20u64 {
            link.observe(start + Duration::from_millis(step * 100), step * 60_000, 0);
        }
        let now = start + Duration::from_secs(2);
        let goodput =
            |buffer, unmet| link.goodput(now, 9_000_000, buffer, ORIGINAL_PACED_BUFFER, unmet);
        // A read-ahead cache that is nearly empty is normal, and an unknown one is no emergency.
        assert_eq!(goodput(Some(Duration::from_millis(100)), false), 9_000_000);
        assert_eq!(goodput(None, false), 9_000_000);
        // Requests the link is not answering: believe what arrives.
        assert!(goodput(None, true) < 5_000_000);
    }

    #[test]
    fn a_buffered_original_ignores_partial_refills_but_detects_an_unanswered_backlog() {
        let start = Instant::now();
        let now = start + Duration::from_millis(800);
        let mut link = LinkEstimator::default();
        link.observe(start, 0, 3_600_000);
        link.observe(now, 90_000, 0);
        let full = Some(Duration::from_secs(12));
        let low = Some(Duration::from_secs(2));

        assert_eq!(
            link.original_goodput(now, 5_000_000, full, false),
            5_000_000
        );
        assert_eq!(link.original_goodput(now, 5_000_000, full, true), 900_000);
        assert_eq!(link.original_goodput(now, 5_000_000, low, false), 3_600_000);
    }

    #[test]
    fn no_history_keeps_the_measured_rate() {
        let mut link = LinkEstimator::default();
        let now = Instant::now();
        link.observe(now, 10, 0);
        let low = Some(Duration::ZERO);
        assert_eq!(
            link.goodput(now, 3_000_000, low, HOST_PACED_BUFFER, false),
            3_000_000
        );
        assert_eq!(link.goodput(now, 0, None, HOST_PACED_BUFFER, false), 0);
    }
}
