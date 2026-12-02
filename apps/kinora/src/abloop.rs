//! A-B loop state machine: `L` sets A, then B, then clears.

use kinora_core::Micros;

/// B must be at least this far past A.
pub const MIN_SPAN: Micros = 500_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AbLoop {
    pub a: Option<Micros>,
    pub b: Option<Micros>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    SetA(Micros),
    SetB(Micros),
    Cleared,
    /// B was too close to A; nothing changed.
    TooClose,
}

impl AbLoop {
    /// Advances the cycle at playback position `pos`.
    pub fn press(&mut self, pos: Micros) -> Step {
        match (self.a, self.b) {
            (None, _) => {
                self.a = Some(pos);
                self.b = None;
                Step::SetA(pos)
            }
            (Some(a), None) => {
                if pos < a + MIN_SPAN {
                    return Step::TooClose;
                }
                self.b = Some(pos);
                Step::SetB(pos)
            }
            (Some(_), Some(_)) => {
                *self = Self::default();
                Step::Cleared
            }
        }
    }

    /// The loop range once both ends are set.
    pub fn range(&self) -> Option<(Micros, Micros)> {
        Some((self.a?, self.b?))
    }

    /// Where to seek if playback at `pos` has reached the end of the loop.
    pub fn jump_target(&self, pos: Micros) -> Option<Micros> {
        let (a, b) = self.range()?;
        (pos >= b).then_some(a)
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// Marker positions as fractions of `duration`, for the seek bar.
    pub fn fractions(&self, duration: Micros) -> [Option<f32>; 2] {
        let frac = |t: Option<Micros>| {
            t.filter(|_| duration > 0)
                .map(|t| (t as f64 / duration as f64).clamp(0.0, 1.0) as f32)
        };
        [frac(self.a), frac(self.b)]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cycles_a_b_clear() {
        let mut ab = AbLoop::default();
        assert_eq!(ab.press(10_000_000), Step::SetA(10_000_000));
        assert_eq!(ab.range(), None);
        assert_eq!(ab.press(10_100_000), Step::TooClose);
        assert_eq!(ab.b, None);
        assert_eq!(ab.press(20_000_000), Step::SetB(20_000_000));
        assert_eq!(ab.range(), Some((10_000_000, 20_000_000)));
        assert_eq!(ab.press(25_000_000), Step::Cleared);
        assert_eq!(ab, AbLoop::default());
        assert_eq!(ab.press(1), Step::SetA(1));
    }

    #[test]
    fn jumps_back_only_at_or_after_b() {
        let mut ab = AbLoop::default();
        ab.press(10_000_000);
        assert_eq!(ab.jump_target(50_000_000), None, "A only: no looping");
        ab.press(20_000_000);
        assert_eq!(ab.jump_target(19_999_999), None);
        assert_eq!(ab.jump_target(20_000_000), Some(10_000_000));
        assert_eq!(ab.jump_target(20_300_000), Some(10_000_000));
        assert_eq!(ab.jump_target(5_000_000), None, "before A is left alone");
    }

    #[test]
    fn marker_fractions() {
        let mut ab = AbLoop::default();
        ab.press(25_000_000);
        ab.press(75_000_000);
        assert_eq!(ab.fractions(100_000_000), [Some(0.25), Some(0.75)]);
        assert_eq!(ab.fractions(0), [None, None]);
    }
}
