//! Pure host-authoritative playback decisions.

use kinora_core::{Micros, PlaybackState};

use crate::protocol::Sync;

const NUDGE_THRESHOLD_US: Micros = 50_000;
/// While a rate nudge is active, keep it until drift falls below this value so
/// the guest does not oscillate around the 50 ms trigger.
const NUDGE_RELEASE_US: Micros = 15_000;
const SEEK_THRESHOLD_US: Micros = 1_000_000;
const NUDGE_FRACTION: f64 = 0.03;

/// The guest player's current state, as sampled by the app.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LocalPlayback {
    /// Current media position in microseconds.
    pub pos_us: Micros,
    /// Whether the local player is playing (not paused).
    pub playing: bool,
    /// Current playback rate (1.0 is normal speed).
    pub rate: f64,
}

/// Apply returned actions in order. An empty list means no correction is needed.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SyncAction {
    /// Seek the local player to this position (drift above one second).
    HardSeek(Micros),
    /// Temporarily play at this rate (host rate +/- 3%) to absorb small drift.
    NudgeRate(f64),
    /// Restore this rate (the host's rate).
    SetRate(f64),
    /// Start (`true`) or pause (`false`) the local player.
    MirrorPlayback {
        /// Desired local play state.
        playing: bool,
    },
}

/// Use a new controller for each host session.
#[derive(Debug, Default)]
pub struct SyncController {
    last_seq: Option<u64>,
}

impl SyncController {
    /// Feed each incoming Sync once; duplicates and older updates yield no actions.
    /// Clock offset is host time minus guest time, both in microseconds.
    pub fn update(
        &mut self,
        local: LocalPlayback,
        host: Sync,
        local_time_us: Micros,
        clock_offset_us: Micros,
    ) -> Vec<SyncAction> {
        if host.validate().is_err() || self.last_seq.is_some_and(|seq| seq >= host.seq) {
            return Vec::new();
        }
        self.last_seq = Some(host.seq);
        Self::evaluate(local, host, local_time_us, clock_offset_us)
    }

    /// Where the host's playhead is now, extrapolated from its last update.
    pub fn host_position(host: Sync, local_time_us: Micros, clock_offset_us: Micros) -> Micros {
        if host.state != PlaybackState::Playing {
            return host.pos_us;
        }
        let elapsed = local_time_us
            .saturating_add(clock_offset_us)
            .saturating_sub(host.host_time_us)
            .max(0);
        host.pos_us
            .saturating_add((elapsed as f64 * host.rate).round() as Micros)
    }

    /// Stateless evaluation against the latest host state. Call this on a timer
    /// (a few times per second) to keep converging between host updates.
    pub fn evaluate(
        local: LocalPlayback,
        host: Sync,
        local_time_us: Micros,
        clock_offset_us: Micros,
    ) -> Vec<SyncAction> {
        if host.validate().is_err() {
            return Vec::new();
        }
        let playing = host.state == PlaybackState::Playing;
        let target = Self::host_position(host, local_time_us, clock_offset_us);
        let drift = target.saturating_sub(local.pos_us);
        let magnitude = drift.unsigned_abs();
        let hard_seek = magnitude > SEEK_THRESHOLD_US as u64
            || (!playing && magnitude >= NUDGE_THRESHOLD_US as u64);
        let mut actions = Vec::new();
        if !playing && local.playing {
            actions.push(SyncAction::MirrorPlayback { playing: false });
        }
        if hard_seek {
            actions.push(SyncAction::HardSeek(target));
        }
        let nudging = (local.rate - host.rate).abs() > 1e-6;
        let threshold = if nudging {
            NUDGE_RELEASE_US
        } else {
            NUDGE_THRESHOLD_US
        };
        if playing && !hard_seek && magnitude >= threshold as u64 {
            let rate =
                (host.rate * (1.0 + NUDGE_FRACTION * drift.signum() as f64)).clamp(0.25, 4.0);
            if (local.rate - rate).abs() > 1e-6 {
                actions.push(SyncAction::NudgeRate(rate));
            }
        } else if nudging {
            actions.push(SyncAction::SetRate(host.rate));
        }
        if playing && !local.playing {
            actions.push(SyncAction::MirrorPlayback { playing: true });
        }
        actions
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn playing(seq: u64) -> Sync {
        Sync {
            state: PlaybackState::Playing,
            pos_us: 5_000_000,
            rate: 1.0,
            host_time_us: 1_000_000,
            seq,
        }
    }

    #[test]
    fn extrapolates_and_uses_drift_boundaries_in_both_directions() {
        let mut controller = SyncController::default();
        let mut local = LocalPlayback {
            pos_us: 5_250_000,
            playing: true,
            rate: 1.0,
        };
        assert!(
            controller
                .update(local, playing(0), 1_100_000, 150_000)
                .is_empty()
        );
        local.pos_us -= 49_999;
        assert!(
            controller
                .update(local, playing(1), 1_100_000, 150_000)
                .is_empty()
        );
        local.pos_us -= 1;
        assert_eq!(
            controller.update(local, playing(2), 1_100_000, 150_000),
            [SyncAction::NudgeRate(1.03)]
        );
        local.pos_us = 6_250_000;
        assert_eq!(
            controller.update(local, playing(3), 1_100_000, 150_000),
            [SyncAction::NudgeRate(0.97)]
        );
        local.pos_us += 1;
        assert_eq!(
            controller.update(local, playing(4), 1_100_000, 150_000),
            [SyncAction::HardSeek(5_250_000)]
        );
        assert!(
            controller
                .update(local, playing(3), 1_100_000, 150_000)
                .is_empty()
        );
    }

    #[test]
    fn mirrors_pause_and_play_and_restores_host_rate() {
        let mut controller = SyncController::default();
        let paused = Sync {
            state: PlaybackState::Paused,
            rate: 1.25,
            ..playing(1)
        };
        let mut local = LocalPlayback {
            pos_us: 1_000_000,
            playing: true,
            rate: 1.03,
        };
        assert_eq!(
            controller.update(local, paused, 10_000_000, 0),
            [
                SyncAction::MirrorPlayback { playing: false },
                SyncAction::HardSeek(5_000_000),
                SyncAction::SetRate(1.25),
            ]
        );
        local = LocalPlayback {
            pos_us: 5_000_000,
            playing: false,
            rate: 1.25,
        };
        assert_eq!(
            controller.update(local, playing(2), 1_000_000, 0),
            [
                SyncAction::SetRate(1.0),
                SyncAction::MirrorPlayback { playing: true },
            ]
        );
    }

    #[test]
    fn converges_under_simulated_drift_with_clock_offset() {
        // Host clock runs 3 s ahead of the guest clock; the guest starts 600 ms
        // behind and its player runs 0.5% slow. Re-evaluate every 250 ms.
        let offset = 3_000_000;
        let host = Sync {
            state: PlaybackState::Playing,
            pos_us: 10_000_000,
            rate: 1.0,
            host_time_us: 50_000_000,
            seq: 1,
        };
        let mut guest_time = 47_000_000;
        let mut local = LocalPlayback {
            pos_us: 10_000_000 - 600_000,
            playing: true,
            rate: 1.0,
        };
        let step = 250_000;
        let mut worst_late = 0;
        for tick in 0..200 {
            for action in SyncController::evaluate(local, host, guest_time, offset) {
                match action {
                    SyncAction::NudgeRate(rate) | SyncAction::SetRate(rate) => local.rate = rate,
                    SyncAction::HardSeek(pos) => local.pos_us = pos,
                    SyncAction::MirrorPlayback { playing } => local.playing = playing,
                }
            }
            local.pos_us += (step as f64 * local.rate * 0.995) as Micros;
            guest_time += step;
            let target = host.pos_us + (guest_time + offset - host.host_time_us);
            if tick > 150 {
                worst_late = worst_late.max((target - local.pos_us).abs());
            }
        }
        // The sawtooth peaks just over the 50 ms trigger (one 250 ms tick of slow drift).
        assert!(worst_late < 55_000, "drift stayed at {worst_late} us");
    }

    #[test]
    fn large_jumps_seek_and_paused_drift_is_corrected_exactly() {
        let local = LocalPlayback {
            pos_us: 0,
            playing: true,
            rate: 1.0,
        };
        let actions = SyncController::evaluate(local, playing(1), 1_000_000, 0);
        assert_eq!(actions, [SyncAction::HardSeek(5_000_000)]);
        let paused = Sync {
            state: PlaybackState::Paused,
            ..playing(2)
        };
        let local = LocalPlayback {
            pos_us: 4_940_000,
            playing: false,
            rate: 1.0,
        };
        assert_eq!(
            SyncController::evaluate(local, paused, 0, 0),
            [SyncAction::HardSeek(5_000_000)]
        );
    }
}
