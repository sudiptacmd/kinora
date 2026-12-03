use std::time::{Duration, Instant};

use kinora_core::rt::consts::KEYFRAME_REQUEST_MIN_INTERVAL_MS;

/// Rate limiter for keyframe requests (one per [`KEYFRAME_REQUEST_MIN_INTERVAL_MS`]).
///
/// Requests inside the window are not lost: they are remembered and granted by the first
/// [`take`](Self::take) after the window closes, so a burst of requests from many viewers costs
/// at most one extra keyframe per interval.
#[derive(Debug)]
pub struct KeyframeGate {
    min_interval: Duration,
    pending: bool,
    last: Option<Instant>,
}

impl Default for KeyframeGate {
    fn default() -> Self {
        Self::new(Duration::from_millis(u64::from(
            KEYFRAME_REQUEST_MIN_INTERVAL_MS,
        )))
    }
}

impl KeyframeGate {
    pub fn new(min_interval: Duration) -> Self {
        Self {
            min_interval,
            pending: false,
            last: None,
        }
    }

    /// Register a request.
    pub fn request(&mut self) {
        self.pending = true;
    }

    pub fn is_pending(&self) -> bool {
        self.pending
    }

    /// Call before encoding each frame: `true` means "make this frame a keyframe".
    pub fn take(&mut self, now: Instant) -> bool {
        if !self.pending {
            return false;
        }
        if self
            .last
            .is_some_and(|l| now.saturating_duration_since(l) < self.min_interval)
        {
            return false;
        }
        self.pending = false;
        self.last = Some(now);
        true
    }

    /// A keyframe was produced for another reason (start, tier change, GOP end): it satisfies
    /// any pending request and restarts the window.
    pub fn note_keyframe(&mut self, now: Instant) {
        self.pending = false;
        self.last = Some(now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_limits_and_defers() {
        let t0 = Instant::now();
        let mut g = KeyframeGate::new(Duration::from_millis(1000));
        assert!(!g.take(t0));
        g.request();
        assert!(g.take(t0));
        // Burst inside the window: remembered, not granted yet.
        g.request();
        g.request();
        assert!(!g.take(t0 + Duration::from_millis(400)));
        assert!(g.is_pending());
        assert!(g.take(t0 + Duration::from_millis(1000)));
        assert!(!g.take(t0 + Duration::from_millis(1100)));
    }

    #[test]
    fn natural_keyframe_satisfies_pending() {
        let t0 = Instant::now();
        let mut g = KeyframeGate::new(Duration::from_millis(1000));
        g.request();
        g.note_keyframe(t0);
        assert!(!g.take(t0 + Duration::from_secs(5)));
        g.request();
        assert!(!g.take(t0 + Duration::from_millis(500)));
        assert!(g.take(t0 + Duration::from_millis(1001)));
    }
}
