//! Bandwidth guard: warn when the link cannot sustain the media bitrate.

use kinora_core::Micros;

/// The link must exceed the media bitrate by this factor.
pub const HEADROOM: f64 = 1.2;

/// A link that is too slow to stream the shared file smoothly.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BandwidthWarning {
    /// Measured or configured available throughput, in bits per second.
    pub available_bps: u64,
    /// Average media bitrate times [`HEADROOM`], in bits per second.
    pub required_bps: u64,
}

/// Average bitrate of a file in bits per second, or `None` without a duration.
pub fn media_bitrate_bps(size: u64, duration_us: Micros) -> Option<u64> {
    if duration_us <= 0 {
        return None;
    }
    let bits = u128::from(size) * 8 * 1_000_000;
    Some((bits / duration_us as u128).min(u128::from(u64::MAX)) as u64)
}

/// Warn when `available_bps` is below the media bitrate times 1.2. Used with
/// the host's upload speed and with a guest's measured download throughput.
pub fn check(available_bps: u64, size: u64, duration_us: Micros) -> Option<BandwidthWarning> {
    let required = (media_bitrate_bps(size, duration_us)? as f64 * HEADROOM).ceil() as u64;
    (available_bps < required).then_some(BandwidthWarning {
        available_bps,
        required_bps: required,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warns_below_one_point_two_times_bitrate() {
        // 100 MB over 100 s is 8 Mbit/s; the threshold is 9.6 Mbit/s.
        let (size, duration) = (100_000_000, 100_000_000);
        assert_eq!(media_bitrate_bps(size, duration), Some(8_000_000));
        assert!(check(9_600_000, size, duration).is_none());
        let warning = check(9_599_999, size, duration).unwrap();
        assert_eq!(warning.required_bps, 9_600_000);
        assert!(check(1, size, 0).is_none());
    }
}
