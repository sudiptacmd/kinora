//! Guest-side adaptive bitrate based on the playable buffer and measured link goodput.

use std::time::Duration;

use kinora_core::rt::Tier;
use kinora_core::rt::consts::{
    ABR_DOWN_AFTER_SECS, ABR_GOODPUT_FRACTION, ABR_LOW_BUFFER_SECS, ABR_UP_AFTER_SECS,
};

use super::MovieCatalog;

const LOW: Duration = Duration::from_secs(ABR_LOW_BUFFER_SECS as u64);
const DOWN: Duration = Duration::from_secs(ABR_DOWN_AFTER_SECS as u64);
const UP: Duration = Duration::from_secs(ABR_UP_AFTER_SECS as u64);
const DOWN_REASON: &str = "Lower quality to keep playing smoothly";

/// One quality-chip menu item. Unknown source dimensions hide transcode options.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QualityTier {
    /// Choice shown in the quality menu.
    pub tier: Tier,
    /// Why the item cannot be selected, if applicable.
    pub disabled_reason: Option<String>,
}

/// The configured choice, the active tier and a switch that is being prepared.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QualityState {
    /// The viewer's Auto or manual preference.
    pub choice: Tier,
    /// Tier currently playing.
    pub current: Tier,
    /// Requested tier while the replacement reader is being prepared.
    pub pending: Option<Tier>,
    /// Explanation of the latest quality decision, suitable for a toast.
    pub reason: Option<&'static str>,
    /// Options applicable to the source, with host policy and encoder availability.
    pub options: Vec<QualityTier>,
}

/// The decoder keeps playing the current tier until the caller commits a prepared switch.
/// Feed samples only while playback is advancing, and call `reject` if preparation fails.
#[derive(Debug, Default)]
pub struct AutoQuality {
    current: Option<Tier>,
    pending: Option<Tier>,
    choice: Option<Tier>,
    low: Duration,
    healthy: Duration,
    reason: Option<&'static str>,
    restarting: bool,
    accepted_request: Option<Tier>,
}

impl AutoQuality {
    /// Observe time spent at the sampled buffer level. Return a new requested tier, if any.
    /// A zero goodput sample is unknown. Unknown goodput starts at the lowest encoded tier.
    pub fn observe(
        &mut self,
        catalog: &MovieCatalog,
        choice: Tier,
        cap: Tier,
        goodput_bps: u64,
        source_bps: u64,
        sample: Option<(Duration, Duration)>,
    ) -> Option<Tier> {
        let available = available(catalog, cap);
        let cap_changed = self.pending.is_some_and(|tier| !available.contains(&tier));
        if self.choice != Some(choice) || cap_changed {
            self.reject();
            self.choice = Some(choice);
            self.accepted_request = None;
            self.reason = None;
        }
        let best = || {
            available
                .iter()
                .copied()
                .find(|&tier| {
                    let bps = if tier == Tier::Original {
                        (source_bps > 0).then_some(source_bps)
                    } else {
                        catalog.bitrate(tier)
                    };
                    bps.is_some_and(|bps| (bps as f64) < goodput_bps as f64 * ABR_GOODPUT_FRACTION)
                })
                .unwrap_or_else(|| *available.last().expect("quality ladder"))
        };
        if self.pending.is_some() {
            return None;
        }
        let current = self.current;
        let target = if catalog.failed {
            self.reason = Some("Host encoder stopped. Playing Original quality");
            Tier::Original
        } else if choice != Tier::Auto {
            available
                .iter()
                .copied()
                .find(|&tier| tier <= choice)
                .unwrap_or_else(|| *available.last().expect("quality ladder"))
        } else if self.restarting {
            // Reopening after a seek or a failed stream: the same tier, unless the link has
            // since stopped being able to carry it.
            current
                .filter(|tier| available.contains(tier))
                .map_or_else(best, |tier| tier.min(best()))
        } else if let Some(index) =
            current.and_then(|tier| available.iter().position(|&t| t == tier))
        {
            let (elapsed, buffer) = sample?;
            if buffer < LOW {
                self.low = self.low.saturating_add(elapsed);
                self.healthy = Duration::ZERO;
                if self.low < DOWN {
                    return None;
                }
                let down = available.get(index + 1).copied()?;
                self.reason = Some(DOWN_REASON);
                // A falling buffer can skip tiers that cannot sustain playback. Upgrades
                // always traverse one tier and require a fresh healthy window.
                down.min(best())
            } else {
                self.healthy = self.healthy.saturating_add(elapsed);
                self.low = Duration::ZERO;
                if self.healthy < UP {
                    return None;
                }
                let up = index.checked_sub(1).map(|index| available[index])?;
                if up > best() {
                    return None;
                }
                self.reason = Some("Connection is ready for higher quality");
                up
            }
        } else {
            best()
        };
        if !self.restarting
            && (Some(target) == current
                || (choice != Tier::Auto
                    && self.accepted_request == Some(target)
                    && current.is_some_and(|tier| available.contains(&tier))))
        {
            return None;
        }
        self.pending = Some(target);
        self.low = Duration::ZERO;
        self.healthy = Duration::ZERO;
        Some(target)
    }

    pub(super) fn restart(&mut self) {
        self.restarting = self.current.is_some_and(Tier::is_transcoded);
        self.reject();
    }

    pub(super) fn current(&self) -> Option<Tier> {
        self.current
    }

    pub(super) fn pending(&self) -> Option<Tier> {
        self.pending
    }

    /// Commit only after the replacement decoder can supply the boundary frame.
    pub fn commit(&mut self, actual: Tier) {
        self.current = Some(actual);
        self.restarting = false;
        self.accepted_request = self.pending;
        if self.pending.is_some_and(|requested| requested != actual) {
            self.reason = Some("Playing the nearest available quality");
        }
        self.reject();
    }

    /// Cancel preparation. The next sample may request a new tier.
    pub fn reject(&mut self) {
        self.pending = None;
        self.low = Duration::ZERO;
        self.healthy = Duration::ZERO;
    }

    /// Stable state on which the UI chip and toast can be based.
    pub fn state(&self, catalog: &MovieCatalog, cap: Tier) -> QualityState {
        let available = available(catalog, cap);
        let mut options = vec![QualityTier {
            tier: Tier::Auto,
            disabled_reason: None,
        }];
        for tier in Tier::LADDER {
            if tier
                .height()
                .is_some_and(|height| height > catalog.source_height)
            {
                continue;
            }
            let disabled_reason = if catalog.failed && tier.is_transcoded() {
                Some("Host encoder stopped".into())
            } else if !catalog.failed && tier > cap && !available.contains(&tier) {
                Some("Limited by the host".into())
            } else if tier.is_transcoded() {
                catalog
                    .tiers
                    .iter()
                    .find(|item| item.tier == tier)
                    .and_then(|item| item.bitrate_bps.as_ref().err().cloned())
                    .or_else(|| {
                        catalog
                            .bitrate(tier)
                            .is_none()
                            .then(|| "Host encoder unavailable".into())
                    })
            } else {
                None
            };
            options.push(QualityTier {
                tier,
                disabled_reason,
            });
        }
        QualityState {
            choice: self.choice.unwrap_or(Tier::Auto),
            current: self.current.unwrap_or(Tier::Original),
            pending: self.pending,
            reason: self.reason,
            options,
        }
    }
}

pub(super) fn available(catalog: &MovieCatalog, cap: Tier) -> Vec<Tier> {
    let mut tiers = Tier::LADDER
        .into_iter()
        .filter(|&tier| {
            tier <= cap
                && if tier == Tier::Original {
                    true
                } else {
                    catalog.bitrate(tier).is_some()
                }
        })
        .collect::<Vec<_>>();
    if tiers.is_empty() || catalog.failed {
        tiers = vec![Tier::Original];
    }
    tiers
}

#[cfg(test)]
mod tests {
    use kinora_core::rt::movie::MovieTier;

    use super::*;

    fn catalog() -> MovieCatalog {
        MovieCatalog {
            epoch: 1,
            origin_us: 0,
            source_height: 1080,
            failed: false,
            tiers: [
                (Tier::P360, Ok(578_000)),
                (Tier::P480, Ok(928_000)),
                (Tier::P720, Ok(1_928_000)),
                (Tier::P1080, Err("No HW encoder".into())),
            ]
            .into_iter()
            .map(|(tier, bitrate_bps)| MovieTier { tier, bitrate_bps })
            .collect(),
        }
    }

    #[test]
    fn throughput_and_buffer_trace() {
        let catalog = catalog();
        let mut abr = AutoQuality::default();
        let sample = |abr: &mut AutoQuality, cap, bps, secs, buffer| {
            abr.observe(
                &catalog,
                Tier::Auto,
                cap,
                bps,
                5_000_000,
                Some((Duration::from_secs(secs), Duration::from_secs(buffer))),
            )
        };
        assert_eq!(
            sample(&mut abr, Tier::Original, 10_000_000, 0, 0),
            Some(Tier::Original)
        );
        abr.commit(Tier::Original);
        assert_eq!(sample(&mut abr, Tier::Original, 1_000_000, 1, 2), None);
        assert_eq!(
            sample(&mut abr, Tier::Original, 1_000_000, 1, 2),
            Some(Tier::P360)
        );
        let pending = abr.state(&catalog, Tier::Original);
        assert_eq!(pending.current, Tier::Original);
        assert_eq!(pending.reason, Some(DOWN_REASON));
        abr.commit(Tier::P360);
        assert_eq!(sample(&mut abr, Tier::P480, 10_000_000, 19, 4), None);
        assert_eq!(
            sample(&mut abr, Tier::P480, 10_000_000, 1, 4),
            Some(Tier::P480)
        );
        abr.commit(Tier::P480);
        assert_eq!(sample(&mut abr, Tier::P480, 10_000_000, 20, 4), None);
        assert_eq!(
            sample(&mut abr, Tier::Original, 10_000_000, 0, 4),
            Some(Tier::P720)
        );
        abr.commit(Tier::P720);
        assert_eq!(sample(&mut abr, Tier::Original, 10_000_000, 19, 4), None);
        assert_eq!(
            sample(&mut abr, Tier::Original, 10_000_000, 1, 4),
            Some(Tier::Original)
        );
    }

    #[test]
    fn manual_caps_unavailable_tiers_and_encoder_fallback() {
        let mut catalog = catalog();
        let mut abr = AutoQuality::default();
        assert_eq!(
            abr.observe(&catalog, Tier::P1080, Tier::P720, 0, 0, None),
            Some(Tier::P720)
        );
        abr.commit(Tier::P720);
        assert_eq!(
            abr.observe(&catalog, Tier::P1080, Tier::P480, 0, 0, None),
            Some(Tier::P480)
        );
        catalog.failed = true;
        assert_eq!(
            abr.observe(&catalog, Tier::P1080, Tier::P480, 0, 0, None),
            Some(Tier::Original)
        );
        assert_eq!(
            abr.state(&catalog, Tier::P480).reason,
            Some("Host encoder stopped. Playing Original quality")
        );
    }
    #[test]
    fn downshift_keeps_playing_on_simlink() {
        use kinora_core::rt::movie::MOVIE_GOP_US;
        use kinora_core::rt::sim::{SimConfig, SimLink};

        const LINK_BPS: u64 = 1_000_000;
        const PACKET_BYTES: usize = 1_200;
        const TICK: u64 = 1_000;
        const ENCODE_US: u64 = 400_000;
        let catalog = catalog();
        let mut auto = AutoQuality::default();
        assert_eq!(
            auto.observe(
                &catalog,
                Tier::Auto,
                Tier::Original,
                2_000_000,
                5_000_000,
                None
            ),
            Some(Tier::P480)
        );
        auto.commit(Tier::P480);
        let low = Some((Duration::from_secs(2), Duration::from_secs(2)));
        assert_eq!(
            auto.observe(
                &catalog,
                Tier::Auto,
                Tier::Original,
                LINK_BPS,
                5_000_000,
                low
            ),
            Some(Tier::P360)
        );

        let size = (catalog.bitrate(Tier::P360).unwrap() / 4) as usize;
        let mut link = SimLink::new(SimConfig {
            latency_us: 20_000,
            jitter_us: 8_000,
            bandwidth_bps: Some(LINK_BPS),
            burst_bytes: LINK_BPS / 80,
            seed: 16,
            ..SimConfig::default()
        });
        let mut old_until = MOVIE_GOP_US as u64;
        let mut next_packet = 0;
        let mut sent = 0;
        let mut arrived = 0;
        let mut stalls = 0;
        let mut longest_stall = 0;
        let mut switched = false;
        let mut index = 0;
        let mut old_prefetch = (catalog.bitrate(Tier::P480).unwrap() / 4) as usize;
        for now in (0..18_000_000).step_by(TICK as usize) {
            for (_, bytes) in link.poll(now) {
                arrived += bytes;
            }
            if arrived == size && now >= old_until {
                if !switched {
                    assert_eq!(auto.state(&catalog, Tier::Original).current, Tier::P480);
                    auto.commit(Tier::P360);
                    switched = true;
                }
                index += 1;
                old_until += MOVIE_GOP_US as u64;
                arrived = 0;
                sent = 0;
                next_packet = now;
            }
            if now < ENCODE_US && now >= next_packet && old_prefetch > 0 {
                // The old reader keeps fetching while the host prepares the new tier.
                // Once its first fragment is ready the switch has transfer priority.
                let bytes = old_prefetch.min(PACKET_BYTES);
                assert!(link.send(now, bytes, 0));
                old_prefetch -= bytes;
                next_packet = now + (bytes as u64 * 8_000_000).div_ceil(LINK_BPS);
            } else if now >= ENCODE_US && now >= next_packet && sent < size {
                let bytes = (size - sent).min(PACKET_BYTES);
                assert!(link.send(now, bytes, bytes));
                sent += bytes;
                next_packet = now + (bytes as u64 * 8_000_000).div_ceil(LINK_BPS);
            }
            if now >= old_until {
                stalls += TICK;
                longest_stall = longest_stall.max(stalls);
            } else {
                stalls = 0;
            }
        }
        assert!(old_prefetch < (catalog.bitrate(Tier::P480).unwrap() / 4) as usize);
        assert!(switched);
        assert!(index >= 8);
        assert_eq!(longest_stall, 0);
    }
}
