//! Quality ladders: movie tiers (section 8.2) and webcam tiers (section 3.2).

use serde::{Deserialize, Serialize};

use super::consts;

/// Movie quality tier. Order is by quality: `P360 < P480 < P720 < P1080 < Original < Auto`.
/// `Auto` sorts highest because it means "as high as conditions allow" (still bounded by the
/// room cap); it has no bitrate or height of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Tier {
    P360,
    P480,
    P720,
    P1080,
    /// Untranscoded range streaming (zero-transcode path, full local seek/tracks).
    Original,
    Auto,
}

impl Tier {
    /// Every tier, lowest quality first.
    pub const ALL: [Tier; 6] = [
        Tier::P360,
        Tier::P480,
        Tier::P720,
        Tier::P1080,
        Tier::Original,
        Tier::Auto,
    ];

    /// Concrete tiers (everything but `Auto`), best first.
    pub const LADDER: [Tier; 5] = [
        Tier::Original,
        Tier::P1080,
        Tier::P720,
        Tier::P480,
        Tier::P360,
    ];

    /// Output height of a transcoded tier.
    pub fn height(self) -> Option<u32> {
        match self {
            Tier::P360 => Some(360),
            Tier::P480 => Some(480),
            Tier::P720 => Some(720),
            Tier::P1080 => Some(1080),
            Tier::Original | Tier::Auto => None,
        }
    }

    /// Video bitrate in kbps for H.264 (hardware encoders).
    pub fn h264_kbps(self) -> Option<u32> {
        match self {
            Tier::P1080 => Some(5000),
            Tier::P720 => Some(2800),
            Tier::P480 => Some(1200),
            Tier::P360 => Some(700),
            Tier::Original | Tier::Auto => None,
        }
    }

    /// Video bitrate in kbps for VP9 (software fallback).
    pub fn vp9_kbps(self) -> Option<u32> {
        match self {
            Tier::P1080 => Some(3500),
            Tier::P720 => Some(1800),
            Tier::P480 => Some(800),
            Tier::P360 => Some(450),
            Tier::Original | Tier::Auto => None,
        }
    }

    pub fn is_transcoded(self) -> bool {
        self.height().is_some()
    }

    /// Tiers a viewer may choose, best first: transcoded tiers not above the source height,
    /// not above `cap`, and `Original` if `cap` allows it. Always non-empty (falls back to
    /// `Original`).
    pub fn available(source_height: u32, cap: Tier) -> Vec<Tier> {
        let cap = if cap == Tier::Auto {
            Tier::Original
        } else {
            cap
        };
        let mut out: Vec<Tier> = Tier::LADDER
            .into_iter()
            .filter(|t| *t <= cap)
            .filter(|t| t.height().is_none_or(|h| h <= source_height))
            .collect();
        if out.is_empty() {
            out.push(Tier::Original);
        }
        out
    }

    /// Highest tier whose bitrate is below [`consts::ABR_GOODPUT_FRACTION`] of `goodput_bps`
    /// (initial selection for Auto). `Original` counts when `source_bps` is known and fits.
    /// Returns the lowest available tier if nothing fits.
    pub fn highest_under_goodput(
        goodput_bps: u64,
        source_height: u32,
        source_bps: Option<u64>,
        cap: Tier,
    ) -> Tier {
        let budget = goodput_bps as f64 * consts::ABR_GOODPUT_FRACTION;
        let avail = Tier::available(source_height, cap);
        for t in &avail {
            let bps = match t {
                Tier::Original => match source_bps {
                    Some(b) => b as f64,
                    None => continue,
                },
                t => f64::from(t.h264_kbps().unwrap_or(0)) * 1000.0,
            };
            if bps < budget {
                return *t;
            }
        }
        // Nothing fits: lowest available. If Original is the only option it is returned.
        *avail.last().unwrap_or(&Tier::Original)
    }

    /// One step down the ladder from `self` within `avail` (best first); `None` at the bottom.
    pub fn step_down(self, avail: &[Tier]) -> Option<Tier> {
        let i = avail.iter().position(|t| *t == self)?;
        avail.get(i + 1).copied()
    }

    /// One step up within `avail`; `None` at the top.
    pub fn step_up(self, avail: &[Tier]) -> Option<Tier> {
        let i = avail.iter().position(|t| *t == self)?;
        i.checked_sub(1).and_then(|j| avail.get(j)).copied()
    }

    /// Nearest tier in `active` (quality distance) for the "at most 2 concurrent tiers" snap.
    pub fn nearest(self, active: &[Tier]) -> Option<Tier> {
        let rank = |t: Tier| Tier::LADDER.iter().position(|x| *x == t).unwrap_or(0) as i32;
        let me = rank(if self == Tier::Auto {
            Tier::Original
        } else {
            self
        });
        active
            .iter()
            .copied()
            .min_by_key(|t| ((rank(*t) - me).abs(), rank(*t)))
    }
}

/// Webcam tier. Order: `Low < Standard < High`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum CamTier {
    /// 320x180 @15, 100 kbps.
    Low,
    /// 640x360 @15, 250 kbps (default).
    Standard,
    /// 960x540 @24, 600 kbps (host opt-in).
    High,
}

/// Tier plus an optional bitrate ceiling chosen by room size.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CamBudget {
    pub tier: CamTier,
    pub max_kbps: Option<u32>,
}

impl CamTier {
    pub const ALL: [CamTier; 3] = [CamTier::Low, CamTier::Standard, CamTier::High];

    pub fn width(self) -> u16 {
        match self {
            CamTier::Low => 320,
            CamTier::Standard => 640,
            CamTier::High => 960,
        }
    }

    pub fn height(self) -> u16 {
        match self {
            CamTier::Low => 180,
            CamTier::Standard => 360,
            CamTier::High => 540,
        }
    }

    pub fn fps(self) -> u32 {
        match self {
            CamTier::Low | CamTier::Standard => 15,
            CamTier::High => 24,
        }
    }

    /// Target payload bitrate.
    pub fn target_kbps(self) -> u32 {
        match self {
            CamTier::Low => 100,
            CamTier::Standard => 250,
            CamTier::High => 600,
        }
    }

    /// Bitrate on the wire including QUIC/UDP/IP overhead.
    pub fn wire_kbps(self) -> u32 {
        (f64::from(self.target_kbps()) * consts::WIRE_OVERHEAD).round() as u32
    }

    /// Host-side enforcement ceiling (frames above this are dropped).
    pub fn enforce_kbps(self) -> u32 {
        (f64::from(self.target_kbps()) * consts::CAM_CAP_ENFORCE_FACTOR).round() as u32
    }

    /// Auto tier by room size: <= 3 Standard, 4-5 Standard capped at 180 kbps, 6-8 Low.
    pub fn auto_for_room_size(participants: usize) -> CamBudget {
        match participants {
            0..=3 => CamBudget {
                tier: CamTier::Standard,
                max_kbps: None,
            },
            4..=5 => CamBudget {
                tier: CamTier::Standard,
                max_kbps: Some(180),
            },
            _ => CamBudget {
                tier: CamTier::Low,
                max_kbps: None,
            },
        }
    }

    /// Highest tier whose wire bitrate fits in `budget_bps`, never above `cap`; `Low` if none.
    pub fn highest_under(budget_bps: u64, cap: CamTier) -> CamTier {
        CamTier::ALL
            .into_iter()
            .rev()
            .filter(|t| *t <= cap)
            .find(|t| u64::from(t.wire_kbps()) * 1000 <= budget_bps)
            .unwrap_or(CamTier::Low)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tier_ordering() {
        let mut v = Tier::ALL;
        v.reverse();
        v.sort();
        assert_eq!(v, Tier::ALL);
        assert!(Tier::P360 < Tier::P480 && Tier::P1080 < Tier::Original);
        assert!(CamTier::Low < CamTier::Standard && CamTier::Standard < CamTier::High);
    }

    #[test]
    fn bitrates_match_doc() {
        assert_eq!(Tier::P1080.h264_kbps(), Some(5000));
        assert_eq!(Tier::P1080.vp9_kbps(), Some(3500));
        assert_eq!(Tier::P720.h264_kbps(), Some(2800));
        assert_eq!(Tier::P720.vp9_kbps(), Some(1800));
        assert_eq!(Tier::P480.h264_kbps(), Some(1200));
        assert_eq!(Tier::P480.vp9_kbps(), Some(800));
        assert_eq!(Tier::P360.h264_kbps(), Some(700));
        assert_eq!(Tier::P360.vp9_kbps(), Some(450));
        assert_eq!(Tier::Original.h264_kbps(), None);
        // Every tier's VP9 rate is below its H.264 rate and the ladder is monotonic.
        let h: Vec<u32> = Tier::LADDER.iter().filter_map(|t| t.h264_kbps()).collect();
        assert!(h.windows(2).all(|w| w[0] > w[1]));
    }

    #[test]
    fn cam_tiers_match_doc() {
        assert_eq!(
            (
                CamTier::Low.width(),
                CamTier::Low.height(),
                CamTier::Low.fps()
            ),
            (320, 180, 15)
        );
        assert_eq!(CamTier::Standard.target_kbps(), 250);
        assert_eq!(CamTier::Standard.wire_kbps(), 268);
        assert_eq!(CamTier::Low.wire_kbps(), 107);
        assert_eq!(CamTier::High.wire_kbps(), 642);
        assert_eq!(CamTier::Standard.enforce_kbps(), 375);
    }

    #[test]
    fn cam_auto_by_room_size() {
        assert_eq!(CamTier::auto_for_room_size(2).tier, CamTier::Standard);
        assert_eq!(CamTier::auto_for_room_size(3).max_kbps, None);
        assert_eq!(CamTier::auto_for_room_size(5).max_kbps, Some(180));
        assert_eq!(CamTier::auto_for_room_size(6).tier, CamTier::Low);
        assert_eq!(CamTier::auto_for_room_size(8).tier, CamTier::Low);
    }

    #[test]
    fn cam_highest_under() {
        assert_eq!(
            CamTier::highest_under(10_000_000, CamTier::High),
            CamTier::High
        );
        assert_eq!(
            CamTier::highest_under(10_000_000, CamTier::Standard),
            CamTier::Standard
        );
        assert_eq!(
            CamTier::highest_under(300_000, CamTier::High),
            CamTier::Standard
        );
        assert_eq!(CamTier::highest_under(200_000, CamTier::High), CamTier::Low);
        assert_eq!(CamTier::highest_under(1, CamTier::High), CamTier::Low);
    }

    #[test]
    fn available_hides_tiers_above_source_and_cap() {
        use Tier::*;
        assert_eq!(
            Tier::available(1080, Original),
            vec![Original, P1080, P720, P480, P360]
        );
        assert_eq!(
            Tier::available(720, Original),
            vec![Original, P720, P480, P360]
        );
        assert_eq!(Tier::available(1080, P720), vec![P720, P480, P360]);
        assert_eq!(Tier::available(1080, Auto), Tier::available(1080, Original));
        assert_eq!(Tier::available(240, Original), vec![Original]);
        assert_eq!(Tier::available(240, P360), vec![Tier::Original]);
    }

    #[test]
    fn highest_under_goodput_selection() {
        use Tier::*;
        // 10 Mbps goodput: 70% = 7 Mbps; Original (8 Mbps file) does not fit, 1080 (5) does.
        assert_eq!(
            Tier::highest_under_goodput(10_000_000, 1080, Some(8_000_000), Original),
            P1080
        );
        // 20 Mbps: Original fits.
        assert_eq!(
            Tier::highest_under_goodput(20_000_000, 1080, Some(8_000_000), Original),
            Original
        );
        // Unknown source bitrate: Original is skipped.
        assert_eq!(
            Tier::highest_under_goodput(20_000_000, 1080, None, Original),
            P1080
        );
        // 1 Mbps: 0.7 Mbps budget; even 360p (0.7 Mbps) is not strictly below -> lowest.
        assert_eq!(
            Tier::highest_under_goodput(1_000_000, 1080, Some(8_000_000), Original),
            P360
        );
        // 2 Mbps: 1.4 Mbps budget -> 480p.
        assert_eq!(
            Tier::highest_under_goodput(2_000_000, 1080, Some(8_000_000), Original),
            P480
        );
        // Host cap 720.
        assert_eq!(
            Tier::highest_under_goodput(100_000_000, 1080, Some(8_000_000), P720),
            P720
        );
        // Source below 480p.
        assert_eq!(
            Tier::highest_under_goodput(100_000, 360, None, Original),
            P360
        );
        assert_eq!(
            Tier::highest_under_goodput(100_000, 240, None, Original),
            Original
        );
    }

    #[test]
    fn stepping_and_nearest() {
        use Tier::*;
        let avail = Tier::available(1080, Original);
        assert_eq!(P720.step_down(&avail), Some(P480));
        assert_eq!(P360.step_down(&avail), None);
        assert_eq!(P720.step_up(&avail), Some(P1080));
        assert_eq!(Original.step_up(&avail), None);
        assert_eq!(Auto.step_up(&avail), None);
        assert_eq!(P1080.nearest(&[P480, P720]), Some(P720));
        assert_eq!(P360.nearest(&[P480, P720]), Some(P480));
        assert_eq!(Auto.nearest(&[P720]), Some(P720));
        assert_eq!(P720.nearest(&[]), None);
    }
}
