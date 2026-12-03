//! Speaking indicator smoothing: 120 ms attack, 300 ms release.

use kinora_core::rt::consts;

#[derive(Debug, Clone, Copy, Default)]
pub struct SpeakingTracker {
    speaking: bool,
    run_ms: u32,
}

impl SpeakingTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn speaking(&self) -> bool {
        self.speaking
    }

    /// One tick of `step_ms` with the raw (unsmoothed) decision. Returns `Some(new)` on a change.
    pub fn update(&mut self, raw: bool, step_ms: u32) -> Option<bool> {
        if raw == self.speaking {
            self.run_ms = 0;
            return None;
        }
        self.run_ms += step_ms;
        let need = if raw {
            consts::SPEAKING_ATTACK_MS
        } else {
            consts::SPEAKING_RELEASE_MS
        };
        if self.run_ms >= need {
            self.speaking = raw;
            self.run_ms = 0;
            Some(raw)
        } else {
            None
        }
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attack_and_release_times() {
        let mut t = SpeakingTracker::new();
        let mut on_at = None;
        for k in 1..=30 {
            if t.update(true, 10) == Some(true) {
                on_at = Some(k * 10);
                break;
            }
        }
        assert_eq!(on_at, Some(120));
        let mut off_at = None;
        for k in 1..=50 {
            if t.update(false, 10) == Some(false) {
                off_at = Some(k * 10);
                break;
            }
        }
        assert_eq!(off_at, Some(300));
    }

    #[test]
    fn blips_are_ignored() {
        let mut t = SpeakingTracker::new();
        for _ in 0..10 {
            assert_eq!(t.update(true, 10), None);
            assert_eq!(t.update(false, 10), None);
        }
        assert!(!t.speaking());
    }
}
