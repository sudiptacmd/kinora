//! Deterministic in-memory link simulator for loopback tests.
//!
//! Virtual time: the caller passes `now_us` to every call, so tests never sleep and results are
//! reproducible for a given seed. Models one direction of a path:
//!
//! * one-way **latency** plus uniform **jitter** (`0..=jitter`, so packets can reorder),
//! * independent random **loss**,
//! * a **token-bucket** bandwidth cap (policer: a packet that does not fit in the bucket is
//!   dropped, as on a rate-limited path).

use std::collections::BTreeMap;

/// Link parameters. `Default` is an ideal link.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SimConfig {
    /// Fixed one-way delay, microseconds.
    pub latency_us: u64,
    /// Extra uniformly random delay in `0..=jitter_us`.
    pub jitter_us: u64,
    /// Drop probability in `0.0..=1.0`.
    pub loss: f64,
    /// Rate cap in bits per second; `None` = unlimited.
    pub bandwidth_bps: Option<u64>,
    /// Bucket size in bytes (burst). Ignored without a bandwidth cap.
    pub burst_bytes: u64,
    /// RNG seed.
    pub seed: u64,
}

impl Default for SimConfig {
    fn default() -> Self {
        Self {
            latency_us: 0,
            jitter_us: 0,
            loss: 0.0,
            bandwidth_bps: None,
            burst_bytes: 16 * 1024,
            seed: 1,
        }
    }
}

/// Counters since creation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SimStats {
    pub sent: u64,
    pub delivered: u64,
    pub dropped_loss: u64,
    pub dropped_bandwidth: u64,
    pub bytes_accepted: u64,
}

/// SplitMix64: tiny, fast, deterministic.
#[derive(Debug, Clone)]
struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform in `[0, 1)`.
    fn next_f64(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// One direction of a simulated path carrying items of type `T`.
#[derive(Debug)]
pub struct SimLink<T> {
    cfg: SimConfig,
    rng: Rng,
    /// Keyed by (delivery time, send order) so equal times stay FIFO.
    queue: BTreeMap<(u64, u64), T>,
    order: u64,
    tokens: f64,
    last_refill_us: u64,
    stats: SimStats,
}

impl<T> SimLink<T> {
    pub fn new(cfg: SimConfig) -> Self {
        Self {
            rng: Rng(cfg.seed),
            queue: BTreeMap::new(),
            order: 0,
            tokens: cfg.burst_bytes as f64,
            last_refill_us: 0,
            stats: SimStats::default(),
            cfg,
        }
    }

    pub fn config(&self) -> &SimConfig {
        &self.cfg
    }

    /// Change parameters mid-test (e.g. throttle to 1 Mbps). Keeps queue and RNG state.
    pub fn set_config(&mut self, cfg: SimConfig) {
        self.tokens = self.tokens.min(cfg.burst_bytes as f64);
        self.cfg = cfg;
    }

    pub fn stats(&self) -> SimStats {
        self.stats
    }

    /// Items still in flight.
    pub fn in_flight(&self) -> usize {
        self.queue.len()
    }

    /// Offer one packet of `size_bytes` at `now_us`. Returns `false` if it was dropped.
    pub fn send(&mut self, now_us: u64, size_bytes: usize, item: T) -> bool {
        self.stats.sent += 1;
        if let Some(bps) = self.cfg.bandwidth_bps {
            let elapsed = now_us.saturating_sub(self.last_refill_us);
            self.last_refill_us = self.last_refill_us.max(now_us);
            let add = elapsed as f64 * bps as f64 / 8.0 / 1e6;
            self.tokens = (self.tokens + add).min(self.cfg.burst_bytes as f64);
            if self.tokens < size_bytes as f64 {
                self.stats.dropped_bandwidth += 1;
                return false;
            }
            self.tokens -= size_bytes as f64;
        }
        if self.cfg.loss > 0.0 && self.rng.next_f64() < self.cfg.loss {
            self.stats.dropped_loss += 1;
            return false;
        }
        let jitter = if self.cfg.jitter_us > 0 {
            self.rng.next_u64() % (self.cfg.jitter_us + 1)
        } else {
            0
        };
        let at = now_us + self.cfg.latency_us + jitter;
        self.queue.insert((at, self.order), item);
        self.order += 1;
        self.stats.bytes_accepted += size_bytes as u64;
        true
    }

    /// Take every item whose delivery time is `<= now_us`, in delivery order, with its
    /// delivery time.
    pub fn poll(&mut self, now_us: u64) -> Vec<(u64, T)> {
        let later = self.queue.split_off(&(now_us.saturating_add(1), 0));
        let ready = std::mem::replace(&mut self.queue, later);
        self.stats.delivered += ready.len() as u64;
        ready.into_iter().map(|((at, _), v)| (at, v)).collect()
    }

    /// Delivery time of the next in-flight item.
    pub fn next_delivery(&self) -> Option<u64> {
        self.queue.keys().next().map(|(at, _)| *at)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ideal_link_delivers_immediately_in_order() {
        let mut l = SimLink::new(SimConfig::default());
        for i in 0..5u32 {
            assert!(l.send(100, 10, i));
        }
        let got: Vec<u32> = l.poll(100).into_iter().map(|(_, v)| v).collect();
        assert_eq!(got, vec![0, 1, 2, 3, 4]);
        assert_eq!(l.stats().delivered, 5);
    }

    #[test]
    fn latency_delays_delivery() {
        let mut l = SimLink::new(SimConfig {
            latency_us: 50_000,
            ..SimConfig::default()
        });
        l.send(1_000, 10, "a");
        assert!(l.poll(50_999).is_empty());
        assert_eq!(l.next_delivery(), Some(51_000));
        let got = l.poll(51_000);
        assert_eq!(got, vec![(51_000, "a")]);
    }

    #[test]
    fn jitter_is_bounded_and_can_reorder() {
        let mut l = SimLink::new(SimConfig {
            latency_us: 10_000,
            jitter_us: 30_000,
            seed: 7,
            ..SimConfig::default()
        });
        for i in 0..200u32 {
            l.send(u64::from(i) * 1_000, 10, i);
        }
        let got = l.poll(u64::MAX - 1);
        assert_eq!(got.len(), 200);
        let mut reordered = false;
        for (at, i) in &got {
            let sent = u64::from(*i) * 1_000;
            assert!(*at >= sent + 10_000 && *at <= sent + 40_000);
        }
        for w in got.windows(2) {
            assert!(w[0].0 <= w[1].0);
            if w[0].1 > w[1].1 {
                reordered = true;
            }
        }
        assert!(reordered, "30 ms jitter at 1 ms spacing must reorder");
    }

    #[test]
    fn loss_rate_matches_and_is_deterministic() {
        let run = |seed| {
            let mut l = SimLink::new(SimConfig {
                loss: 0.1,
                seed,
                ..SimConfig::default()
            });
            for i in 0..20_000u32 {
                l.send(u64::from(i), 10, i);
            }
            l.stats()
        };
        let a = run(42);
        let rate = a.dropped_loss as f64 / a.sent as f64;
        assert!((rate - 0.1).abs() < 0.01, "loss rate {rate}");
        assert_eq!(a, run(42));
        assert_ne!(a.dropped_loss, run(43).dropped_loss);
    }

    #[test]
    fn bandwidth_cap_limits_throughput() {
        // 1 Mbps cap, offer 2 Mbps (1250 B every 5 ms) for 10 s.
        let mut l = SimLink::new(SimConfig {
            bandwidth_bps: Some(1_000_000),
            burst_bytes: 4_000,
            ..SimConfig::default()
        });
        let mut t = 0u64;
        while t < 10_000_000 {
            l.send(t, 1250, ());
            t += 5_000;
        }
        let s = l.stats();
        // 1 Mbps for 10 s = 1.25 MB, plus the initial burst.
        let max = 1_250_000 + 4_000;
        assert!(s.bytes_accepted <= max, "accepted {}", s.bytes_accepted);
        assert!(
            s.bytes_accepted >= max - 2_500,
            "accepted {}",
            s.bytes_accepted
        );
        assert!(s.dropped_bandwidth > 0);
        assert_eq!(s.dropped_loss, 0);
    }

    #[test]
    fn under_cap_nothing_is_dropped() {
        let mut l = SimLink::new(SimConfig {
            bandwidth_bps: Some(1_000_000),
            burst_bytes: 2_000,
            ..SimConfig::default()
        });
        // 0.4 Mbps offered.
        let mut t = 0u64;
        while t < 5_000_000 {
            assert!(l.send(t, 500, ()));
            t += 10_000;
        }
        assert_eq!(l.stats().dropped_bandwidth, 0);
    }
}
