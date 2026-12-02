//! Master playback clock.
//!
//! The audio output advances the clock (samples actually played). When there is no audio,
//! the clock free-runs on the monotonic system clock. All reads are lock-free.

use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::time::Instant;

use crate::Micros;

#[derive(Debug)]
pub struct MasterClock {
    epoch: Instant,
    /// Media position (µs) at `anchor_wall` (µs since epoch).
    anchor_pos: AtomicI64,
    anchor_wall: AtomicI64,
    /// Playback rate × 1_000_000.
    rate_ppm: AtomicI64,
    running: AtomicBool,
}

impl Default for MasterClock {
    fn default() -> Self {
        Self::new()
    }
}

impl MasterClock {
    pub fn new() -> Self {
        Self {
            epoch: Instant::now(),
            anchor_pos: AtomicI64::new(0),
            anchor_wall: AtomicI64::new(0),
            rate_ppm: AtomicI64::new(1_000_000),
            running: AtomicBool::new(false),
        }
    }

    fn wall(&self) -> Micros {
        self.epoch.elapsed().as_micros() as Micros
    }

    /// Current media position in µs.
    pub fn now(&self) -> Micros {
        let pos = self.anchor_pos.load(Ordering::Acquire);
        if !self.running.load(Ordering::Acquire) {
            return pos;
        }
        let dt = self.wall() - self.anchor_wall.load(Ordering::Acquire);
        pos + dt * self.rate_ppm.load(Ordering::Relaxed) / 1_000_000
    }

    /// Re-anchor the clock to a known media position (called by audio output or on seek).
    pub fn set(&self, pos: Micros) {
        self.anchor_wall.store(self.wall(), Ordering::Release);
        self.anchor_pos.store(pos, Ordering::Release);
    }

    pub fn start(&self) {
        let p = self.now();
        self.set(p);
        self.running.store(true, Ordering::Release);
    }

    pub fn pause(&self) {
        let p = self.now();
        self.running.store(false, Ordering::Release);
        self.set(p);
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::Acquire)
    }

    pub fn set_rate(&self, rate: f64) {
        let p = self.now();
        self.set(p);
        self.rate_ppm
            .store((rate * 1_000_000.0) as i64, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn paused_clock_holds() {
        let c = MasterClock::new();
        c.set(5_000_000);
        assert_eq!(c.now(), 5_000_000);
    }
    #[test]
    fn running_clock_advances() {
        let c = MasterClock::new();
        c.start();
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert!(c.now() >= 15_000);
    }
}
