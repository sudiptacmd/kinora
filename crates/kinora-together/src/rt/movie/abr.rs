//! Guest-side adaptive bitrate based on the playable buffer and measured link goodput.

use std::time::Duration;

use kinora_core::rt::Tier;
use kinora_core::rt::consts::{
    ABR_DOWN_AFTER_SECS, ABR_GOODPUT_FRACTION, ABR_LOW_BUFFER_SECS, ABR_UP_AFTER_SECS,
};

use super::MovieCatalog;
use crate::rt::qos;

const LOW: Duration = Duration::from_secs(ABR_LOW_BUFFER_SECS as u64);
const DOWN: Duration = Duration::from_secs(ABR_DOWN_AFTER_SECS as u64);
const UP: Duration = Duration::from_secs(ABR_UP_AFTER_SECS as u64);
/// Below this much buffered playback the link must carry the current tier, or play stops soon:
/// the replacement is requested at once, with no confirmation window.
const CRITICAL: Duration = Duration::from_secs(3);
/// While the buffer is under this, a link that cannot carry the tier is confirmed within
/// `COLLAPSE_CONFIRM`; with more buffered the usual `DOWN` window applies.
const WARN: Duration = Duration::from_secs(8);
const COLLAPSE_CONFIRM: Duration = Duration::from_millis(600);
/// A buffer this low on a tier the link should carry means the host cannot keep up.
const STARVED: Duration = Duration::from_millis(1_500);
/// Right after joining the ladder climbs quickly (straight to the tier the link supports)
/// until the first time it has to step down.
const RAMP_UP_AFTER: Duration = Duration::from_secs(4);
const RAMP_BUFFER: Duration = Duration::from_secs(6);
const ORIGINAL_GOODPUT_FRACTION: f64 = 0.85;
/// Switching back has to fund range warm-up while the current tier is still playing.
const ORIGINAL_UP_FRACTION: f64 = 0.70;
const ORIGINAL_UP_AFTER: Duration = Duration::from_secs(6);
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
    original_healthy: Duration,
    reason: Option<&'static str>,
    restarting: bool,
    accepted_request: Option<Tier>,
    /// Climb straight to the supported tier after a short healthy window (join, until a step down).
    ramp: bool,
    starved: Duration,
    /// Best goodput seen lately (bits per second), decaying: a collapse is a fall from it.
    peak_bps: f64,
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
        self.observe_with_budget(catalog, choice, cap, goodput_bps, (source_bps, 0), sample)
    }

    pub(super) fn observe_with_budget(
        &mut self,
        catalog: &MovieCatalog,
        choice: Tier,
        cap: Tier,
        goodput_bps: u64,
        (source_bps, av_bps): (u64, u64),
        sample: Option<(Duration, Duration)>,
    ) -> Option<Tier> {
        let seconds = sample.map_or(0.0, |(elapsed, _)| elapsed.as_secs_f64());
        self.peak_bps = (self.peak_bps * (1.0 - 0.1 * seconds)).max(goodput_bps as f64);
        // The estimate right after a collapse still holds some of the good times, so what it
        // says is too high: going down while it is falling goes all the way, and the ladder
        // climbs back quickly if the link turns out to carry more.
        let falling = goodput_bps > 0 && (goodput_bps as f64) < self.peak_bps * 0.6;
        let available = available(catalog, cap);
        let cap_changed = self.pending.is_some_and(|tier| !available.contains(&tier));
        if self.choice != Some(choice) || cap_changed {
            self.reject();
            self.choice = Some(choice);
            self.accepted_request = None;
            self.reason = None;
        }
        let fits = |tier: Tier, margin: f64| {
            // Once Original is playing, judge it by the link needed to sustain it.
            let (bps, fraction) = if tier == Tier::Original {
                (
                    (source_bps > 0).then_some(source_bps),
                    ORIGINAL_GOODPUT_FRACTION,
                )
            } else {
                (catalog.bitrate(tier), ABR_GOODPUT_FRACTION * margin)
            };
            bps.is_some_and(|bps| (bps as f64) < goodput_bps as f64 * fraction)
        };
        let best = |include_original: bool| {
            available
                .iter()
                .copied()
                .find(|&tier| (include_original || tier != Tier::Original) && fits(tier, 1.0))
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
                .map_or_else(|| best(true), |tier| tier.min(best(true)))
        } else if let Some(index) =
            current.and_then(|tier| available.iter().position(|&t| t == tier))
        {
            let (elapsed, buffer) = sample?;
            let current_tier = available[index];
            let original_room = source_bps > 0
                && (qos::movie_wire_bps(source_bps).saturating_add(av_bps) as f64)
                    < goodput_bps as f64 * ORIGINAL_UP_FRACTION;
            self.original_healthy = if original_room && buffer >= RAMP_BUFFER {
                self.original_healthy.saturating_add(elapsed)
            } else {
                Duration::ZERO
            };
            let fit = best(current_tier == Tier::Original || original_room);
            if fit < current_tier {
                // The link cannot carry what is playing. How long it may wait depends on how
                // much is buffered; the target is the tier that fits, however far down.
                self.healthy = Duration::ZERO;
                self.starved = Duration::ZERO;
                self.low = self.low.saturating_add(elapsed);
                let confirm = if buffer < CRITICAL {
                    Duration::ZERO
                } else if buffer < WARN {
                    COLLAPSE_CONFIRM
                } else {
                    DOWN
                };
                if self.low < confirm {
                    return None;
                }
                self.ramp = falling;
                self.reason = Some(DOWN_REASON);
                if falling {
                    *available.last().expect("quality ladder")
                } else {
                    fit
                }
            } else if buffer < LOW && current_tier.is_transcoded() {
                // The link looks fast enough, yet playback is running dry: the host's encoder
                // or the decoder is the slow part. One tier lower relieves it.
                self.healthy = Duration::ZERO;
                self.low = Duration::ZERO;
                self.starved = self.starved.saturating_add(elapsed);
                let wait = if buffer < Duration::from_secs(1) {
                    STARVED
                } else {
                    DOWN
                };
                if self.starved < wait {
                    return None;
                }
                let down = available.get(index + 1).copied()?;
                self.ramp = false;
                self.reason = Some(DOWN_REASON);
                down
            } else {
                self.low = Duration::ZERO;
                self.starved = Duration::ZERO;
                let (window, floor) = if self.ramp {
                    (RAMP_UP_AFTER, RAMP_BUFFER)
                } else {
                    (UP, LOW)
                };
                if buffer < floor {
                    self.healthy = Duration::ZERO;
                    return None;
                }
                self.healthy = self.healthy.saturating_add(elapsed);
                if self.healthy < window || fit <= current_tier {
                    return None;
                }
                // Going up needs clear room, or a link that only just carries the higher tier
                // makes the ladder flap.
                let up_target = if self.ramp { fit } else { available[index - 1] };
                let ready = if up_target == Tier::Original {
                    self.original_healthy >= ORIGINAL_UP_AFTER
                } else {
                    fits(up_target, 0.8)
                };
                if !ready {
                    return None;
                }
                self.reason = Some("Connection is ready for higher quality");
                up_target
            }
        } else {
            best(true)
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
        self.original_healthy = Duration::ZERO;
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
        if self.current.is_none() {
            self.ramp = actual != Tier::Original;
        }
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
        self.original_healthy = Duration::ZERO;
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

    fn sample_at(
        abr: &mut AutoQuality,
        catalog: &MovieCatalog,
        cap: Tier,
        bps: u64,
        millis: u64,
        buffer_secs: u64,
    ) -> Option<Tier> {
        abr.observe(
            catalog,
            Tier::Auto,
            cap,
            bps,
            5_000_000,
            Some((
                Duration::from_millis(millis),
                Duration::from_secs(buffer_secs),
            )),
        )
    }

    #[test]
    fn throughput_and_buffer_trace() {
        let catalog = catalog();
        let mut abr = AutoQuality::default();
        let sample = |abr: &mut AutoQuality, cap, bps: u64, secs: u64, buffer: u64| {
            sample_at(abr, &catalog, cap, bps, secs * 1000, buffer)
        };
        assert_eq!(
            sample(&mut abr, Tier::Original, 10_000_000, 0, 0),
            Some(Tier::Original)
        );
        abr.commit(Tier::Original);
        // The link got slow (a decline, not a collapse: see the falling-estimate test) and little
        // is buffered: straight down to what fits, no waiting.
        abr.peak_bps = 0.0;
        assert_eq!(
            sample(&mut abr, Tier::Original, 1_000_000, 1, 2),
            Some(Tier::P360)
        );
        let pending = abr.state(&catalog, Tier::Original);
        assert_eq!(pending.current, Tier::Original);
        assert_eq!(pending.reason, Some(DOWN_REASON));
        abr.commit(Tier::P360);
        // Upgrades are one tier per healthy window once the join ramp is over.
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
        assert_eq!(sample(&mut abr, Tier::Original, 10_000_000, 19, 7), None);
        assert_eq!(
            sample(&mut abr, Tier::Original, 10_000_000, 1, 7),
            Some(Tier::Original)
        );
    }

    #[test]
    fn a_falling_estimate_goes_all_the_way_down_and_climbs_back_fast() {
        let catalog = catalog();
        let mut abr = AutoQuality::default();
        abr.observe(
            &catalog,
            Tier::Auto,
            Tier::Original,
            20_000_000,
            5_000_000,
            None,
        );
        abr.commit(Tier::Original);
        // The estimate is on its way down from 20 Mbit/s: 2.5 Mbit/s would fit 480p, but it is
        // not the bottom yet.
        assert_eq!(
            sample_at(&mut abr, &catalog, Tier::Original, 2_500_000, 400, 1),
            Some(Tier::P360)
        );
        abr.commit(Tier::P360);
        assert_eq!(
            sample_at(&mut abr, &catalog, Tier::Original, 2_500_000, 4_000, 7),
            Some(Tier::P480)
        );
    }

    #[test]
    fn collapse_jumps_straight_to_the_tier_that_fits() {
        let catalog = catalog();
        let mut abr = AutoQuality::default();
        abr.observe(
            &catalog,
            Tier::Auto,
            Tier::Original,
            20_000_000,
            5_000_000,
            None,
        );
        abr.commit(Tier::Original);
        // Plenty buffered: a short dip is not acted on, a sustained one is, without stepping.
        assert_eq!(
            sample_at(&mut abr, &catalog, Tier::Original, 900_000, 400, 12),
            None
        );
        let mut got = None;
        for _ in 0..8 {
            got = got.or(sample_at(
                &mut abr,
                &catalog,
                Tier::Original,
                900_000,
                400,
                12,
            ));
        }
        assert_eq!(got, Some(Tier::P360));
        abr.commit(Tier::P360);

        // Under the warning level the confirmation is a fraction of a second.
        let mut abr = AutoQuality::default();
        abr.observe(
            &catalog,
            Tier::Auto,
            Tier::Original,
            20_000_000,
            5_000_000,
            None,
        );
        abr.commit(Tier::P720);
        assert_eq!(
            sample_at(&mut abr, &catalog, Tier::Original, 1_000_000, 400, 6),
            None
        );
        assert_eq!(
            sample_at(&mut abr, &catalog, Tier::Original, 1_000_000, 400, 6),
            Some(Tier::P360)
        );
    }

    #[test]
    fn a_starved_player_on_a_fast_link_steps_down_once() {
        let catalog = catalog();
        let mut abr = AutoQuality::default();
        abr.observe(
            &catalog,
            Tier::Auto,
            Tier::Original,
            20_000_000,
            5_000_000,
            None,
        );
        abr.commit(Tier::P720);
        let mut got = None;
        for _ in 0..4 {
            got = got.or(sample_at(
                &mut abr,
                &catalog,
                Tier::Original,
                20_000_000,
                500,
                0,
            ));
        }
        assert_eq!(got, Some(Tier::P480));
        // The original has no buffer estimate worth acting on without link evidence.
        let mut abr = AutoQuality::default();
        abr.commit(Tier::Original);
        for _ in 0..8 {
            assert_eq!(
                sample_at(&mut abr, &catalog, Tier::Original, 20_000_000, 500, 0),
                None
            );
        }
    }

    #[test]
    fn joining_low_climbs_quickly_to_what_the_link_carries() {
        let catalog = catalog();
        let mut abr = AutoQuality::default();
        assert_eq!(
            abr.observe(
                &catalog,
                Tier::Auto,
                Tier::Original,
                900_000,
                5_000_000,
                None
            ),
            Some(Tier::P360)
        );
        abr.commit(Tier::P360);
        // Original needs six healthy seconds with a few seconds of buffer.
        assert_eq!(
            sample_at(&mut abr, &catalog, Tier::Original, 10_000_000, 2_000, 7),
            None
        );
        assert_eq!(
            sample_at(&mut abr, &catalog, Tier::Original, 10_000_000, 4_000, 7),
            Some(Tier::Original)
        );
        abr.commit(Tier::Original);
        // A collapse goes all the way down, and if the link recovers the climb back is quick.
        assert_eq!(
            sample_at(&mut abr, &catalog, Tier::Original, 1_000_000, 400, 1),
            Some(Tier::P360)
        );
        abr.commit(Tier::P360);
        assert_eq!(
            sample_at(&mut abr, &catalog, Tier::Original, 10_000_000, 6_000, 8),
            Some(Tier::Original)
        );
    }

    #[test]
    fn original_upgrade_needs_sustained_headroom_after_the_av_budget() {
        let catalog = catalog();
        let mut abr = AutoQuality::default();
        abr.commit(Tier::P720);
        let av = qos::voice_budget_bps(1)
            + u64::from(kinora_core::rt::CamTier::Standard.wire_kbps()) * 1_000;
        let sample = |abr: &mut AutoQuality, bps, secs| {
            abr.observe_with_budget(
                &catalog,
                Tier::Auto,
                Tier::Original,
                bps,
                (5_000_000, av),
                Some((Duration::from_secs(secs), Duration::from_secs(7))),
            )
        };
        assert_eq!(sample(&mut abr, 8_000_000, 20), None);
        assert_eq!(sample(&mut abr, 9_000_000, 5), None);
        assert_eq!(sample(&mut abr, 8_000_000, 1), None);
        assert_eq!(sample(&mut abr, 9_000_000, 5), None);
        assert_eq!(sample(&mut abr, 9_000_000, 1), Some(Tier::Original));
        abr.reject();
        assert_eq!(abr.current(), Some(Tier::P720));
        assert_eq!(sample(&mut abr, 9_000_000, 1), None);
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
