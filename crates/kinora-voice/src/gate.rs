//! Microphone gate: open mic / voice activation (hang 400 ms) / push-to-talk (tail 80 ms).

use kinora_core::rt::{MicMode, consts};

/// Duration of one gate step (one 10 ms frame).
pub const STEP_MS: u32 = 10;

#[derive(Debug, Clone, Copy, Default)]
pub struct MicGate {
    hang_left_ms: u32,
    tail_left_ms: u32,
}

impl MicGate {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// One 10 ms frame. `vad` is the speech decision for this frame, `ptt` the key state.
    /// Returns whether the frame may be transmitted.
    pub fn step(&mut self, mode: MicMode, vad: bool, ptt: bool) -> bool {
        match mode {
            MicMode::OpenMic => true,
            MicMode::VoiceActivation => {
                if vad {
                    self.hang_left_ms = consts::VAD_HANG_MS;
                    true
                } else if self.hang_left_ms > 0 {
                    self.hang_left_ms = self.hang_left_ms.saturating_sub(STEP_MS);
                    true
                } else {
                    false
                }
            }
            MicMode::PushToTalk => {
                if ptt {
                    self.tail_left_ms = consts::PTT_RELEASE_TAIL_MS;
                    true
                } else if self.tail_left_ms > 0 {
                    self.tail_left_ms = self.tail_left_ms.saturating_sub(STEP_MS);
                    true
                } else {
                    false
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_mic_always_open() {
        let mut g = MicGate::new();
        for _ in 0..10 {
            assert!(g.step(MicMode::OpenMic, false, false));
        }
    }

    #[test]
    fn voice_activation_hangs_400ms() {
        let mut g = MicGate::new();
        assert!(!g.step(MicMode::VoiceActivation, false, false));
        assert!(g.step(MicMode::VoiceActivation, true, false));
        let open_after = (0..100)
            .take_while(|_| g.step(MicMode::VoiceActivation, false, false))
            .count();
        assert_eq!(open_after as u32 * STEP_MS, consts::VAD_HANG_MS);
        assert!(!g.step(MicMode::VoiceActivation, false, false));
    }

    #[test]
    fn ptt_tail_80ms_and_ignores_vad() {
        let mut g = MicGate::new();
        assert!(
            !g.step(MicMode::PushToTalk, true, false),
            "vad alone does not open PTT"
        );
        assert!(g.step(MicMode::PushToTalk, false, true));
        let tail = (0..50)
            .take_while(|_| g.step(MicMode::PushToTalk, false, false))
            .count();
        assert_eq!(tail as u32 * STEP_MS, consts::PTT_RELEASE_TAIL_MS);
    }

    #[test]
    fn mode_switch_does_not_leak_hang() {
        let mut g = MicGate::new();
        g.step(MicMode::VoiceActivation, true, false);
        assert!(!g.step(MicMode::PushToTalk, false, false));
    }
}
