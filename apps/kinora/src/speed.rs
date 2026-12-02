//! Playback speed steps, labels and keyboard nudging.

pub const MIN: f64 = 0.25;
pub const MAX: f64 = 4.0;
/// Step of the `[` / `]` keys.
pub const NUDGE: f64 = 0.1;

/// Entries of the speed menu.
pub const MENU: [(f64, &str); 10] = [
    (0.25, "0.25×"),
    (0.5, "0.5×"),
    (0.75, "0.75×"),
    (1.0, "1×"),
    (1.25, "1.25×"),
    (1.5, "1.5×"),
    (1.75, "1.75×"),
    (2.0, "2×"),
    (3.0, "3×"),
    (4.0, "4×"),
];

/// `rate + delta`, kept on a 0.05 grid and inside the supported range.
pub fn step(rate: f64, delta: f64) -> f64 {
    let next = ((rate + delta) * 20.0).round() / 20.0;
    next.clamp(MIN, MAX)
}

pub fn label(rate: f64) -> String {
    let text = format!("{rate:.2}");
    format!("{}×", text.trim_end_matches('0').trim_end_matches('.'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_by_a_tenth_and_stays_in_range() {
        assert_eq!(step(1.0, NUDGE), 1.1);
        assert_eq!(step(1.1, NUDGE), 1.2);
        assert_eq!(step(1.0, -NUDGE), 0.9);
        assert_eq!(step(0.3, -NUDGE), MIN);
        assert_eq!(step(3.95, NUDGE), MAX);
        assert_eq!(step(4.0, NUDGE), MAX);
        // Accumulated float error does not drift off the grid.
        let mut rate = 1.0;
        for _ in 0..10 {
            rate = step(rate, NUDGE);
        }
        assert_eq!(rate, 2.0);
    }

    #[test]
    fn labels_are_compact() {
        assert_eq!(label(1.0), "1×");
        assert_eq!(label(1.25), "1.25×");
        assert_eq!(label(0.5), "0.5×");
        assert_eq!(label(1.1), "1.1×");
        assert_eq!(label(4.0), "4×");
    }

    #[test]
    fn every_menu_entry_has_its_own_label() {
        for (rate, text) in MENU {
            assert_eq!(label(rate), text);
        }
    }
}
