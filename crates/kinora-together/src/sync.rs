//! Pure host-authoritative playback decisions.

use kinora_core::{Micros, PlaybackState};

use crate::protocol::Sync;

const NUDGE_THRESHOLD_US: Micros = 50_000;
const SEEK_THRESHOLD_US: Micros = 1_000_000;
const NUDGE_FRACTION: f64 = 0.03;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LocalPlayback {
    pub pos_us: Micros,
    pub playing: bool,
    pub rate: f64,
}

/// Apply returned actions in order. An empty list means no correction is needed.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SyncAction {
    HardSeek(Micros),
    NudgeRate(f64),
    SetRate(f64),
    MirrorPlayback { playing: bool },
}

/// Use a new controller for each host session. Feed it each incoming Sync once.
#[derive(Debug, Default)]
pub struct SyncController {
    last_seq: Option<u64>,
}

impl SyncController {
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

        let playing = host.state == PlaybackState::Playing;
        let elapsed = local_time_us
            .saturating_add(clock_offset_us)
            .saturating_sub(host.host_time_us)
            .max(0);
        let target = if playing {
            host.pos_us
                .saturating_add((elapsed as f64 * host.rate).round() as Micros)
        } else {
            host.pos_us
        };
        let drift = target.saturating_sub(local.pos_us);
        let magnitude = drift.unsigned_abs();
        let hard_seek = magnitude > SEEK_THRESHOLD_US as u64;
        let mut actions = Vec::new();
        if !playing && local.playing {
            actions.push(SyncAction::MirrorPlayback { playing: false });
        }
        if hard_seek {
            actions.push(SyncAction::HardSeek(target));
        }
        if playing && !hard_seek && magnitude >= NUDGE_THRESHOLD_US as u64 {
            let rate =
                (host.rate * (1.0 + NUDGE_FRACTION * drift.signum() as f64)).clamp(0.25, 4.0);
            if (local.rate - rate).abs() > 1e-6 {
                actions.push(SyncAction::NudgeRate(rate));
            }
        } else if (local.rate - host.rate).abs() > 1e-6 {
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
}
