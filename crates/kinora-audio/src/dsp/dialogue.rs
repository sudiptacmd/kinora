//! Dialogue enhancement: centre/mid emphasis plus a gentle presence peak.
//!
//! * Stereo: mid/side. The mid (centre-panned, mostly dialogue) is boosted with a presence
//!   peak around 3 kHz while the side signal is slightly reduced.
//! * 5.1 / 7.1 (FL FR FC LFE ...): the centre channel gets the presence peak and a boost,
//!   the front L/R are ducked slightly.
//! * Mono gets the presence peak; other layouts pass through untouched.

use super::biquad::{BiquadCoeffs, BiquadState};

const PRESENCE_HZ: f64 = 3000.0;
const PRESENCE_Q: f64 = 0.8;

#[inline]
fn db_to_lin(db: f64) -> f32 {
    10f64.powf(db / 20.0) as f32
}

#[derive(Debug, Clone)]
pub struct DialogueBoost {
    sample_rate: f64,
    channels: usize,
    amount: f32,
    peak: BiquadCoeffs,
    peak_state: BiquadState,
    centre_gain: f32,
    side_gain: f32,
    front_duck: f32,
}

impl DialogueBoost {
    pub fn new(sample_rate: u32, channels: u16) -> Self {
        let mut s = Self {
            sample_rate: f64::from(sample_rate),
            channels: usize::from(channels),
            amount: 0.0,
            peak: BiquadCoeffs::IDENTITY,
            peak_state: BiquadState::default(),
            centre_gain: 1.0,
            side_gain: 1.0,
            front_duck: 1.0,
        };
        s.set_amount(0.0);
        s
    }

    /// Strength in `0.0..=1.0`. 0 is exact bypass; 1 is about +3 dB centre, +5 dB at 3 kHz.
    pub fn set_amount(&mut self, amount: f32) {
        let a = if amount.is_finite() {
            amount.clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.amount = a;
        let a = f64::from(a);
        self.peak = BiquadCoeffs::peaking(self.sample_rate, PRESENCE_HZ, PRESENCE_Q, 5.0 * a);
        self.centre_gain = db_to_lin(3.0 * a);
        self.side_gain = db_to_lin(-2.5 * a);
        self.front_duck = db_to_lin(-1.5 * a);
    }

    pub fn amount(&self) -> f32 {
        self.amount
    }

    pub fn reset(&mut self) {
        self.peak_state.reset();
    }

    /// Process interleaved samples in place.
    pub fn process(&mut self, buf: &mut [f32]) {
        if self.amount < 1e-3 {
            return;
        }
        match self.channels {
            1 => {
                for x in buf.iter_mut() {
                    *x = self.peak_state.tick(&self.peak, *x) * self.centre_gain;
                }
            }
            2 => {
                let (frames, _) = buf.as_chunks_mut::<2>();
                for f in frames {
                    let m = 0.5 * (f[0] + f[1]);
                    let s = 0.5 * (f[0] - f[1]);
                    let m = self.peak_state.tick(&self.peak, m) * self.centre_gain;
                    let s = s * self.side_gain;
                    f[0] = m + s;
                    f[1] = m - s;
                }
            }
            6 | 8 => {
                let ch = self.channels;
                for f in buf.chunks_exact_mut(ch) {
                    f[2] = self.peak_state.tick(&self.peak, f[2]) * self.centre_gain;
                    f[0] *= self.front_duck;
                    f[1] *= self.front_duck;
                }
            }
            _ => {}
        }
        self.peak_state.flush_denormals();
    }
}
