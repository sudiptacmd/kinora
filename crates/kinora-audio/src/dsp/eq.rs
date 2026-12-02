//! 10-band graphic equalizer built from peaking biquads.

use super::biquad::{BiquadCoeffs, BiquadState, MAX_CHANNELS};

/// Number of EQ bands.
pub const EQ_BANDS: usize = 10;
/// Centre frequencies (Hz) of the ISO octave bands.
pub const EQ_FREQUENCIES: [f32; EQ_BANDS] = [
    31.25, 62.5, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0,
];
/// Maximum boost/cut per band in dB.
pub const EQ_MAX_GAIN_DB: f32 = 12.0;
const EQ_Q: f64 = 1.414;

/// 10-band graphic equalizer operating on interleaved f32.
#[derive(Debug, Clone)]
pub struct Equalizer {
    sample_rate: f64,
    channels: usize,
    gains_db: [f32; EQ_BANDS],
    coeffs: [BiquadCoeffs; EQ_BANDS],
    state: [[BiquadState; MAX_CHANNELS]; EQ_BANDS],
}

impl Equalizer {
    pub fn new(sample_rate: u32, channels: u16) -> Self {
        Self {
            sample_rate: f64::from(sample_rate),
            channels: usize::from(channels).min(MAX_CHANNELS),
            gains_db: [0.0; EQ_BANDS],
            coeffs: [BiquadCoeffs::IDENTITY; EQ_BANDS],
            state: [[BiquadState::default(); MAX_CHANNELS]; EQ_BANDS],
        }
    }

    /// Set one band's gain in dB (clamped to +-12). Out-of-range bands are ignored.
    pub fn set_gain_db(&mut self, band: usize, db: f32) {
        if band >= EQ_BANDS {
            return;
        }
        let db = if db.is_finite() {
            db.clamp(-EQ_MAX_GAIN_DB, EQ_MAX_GAIN_DB)
        } else {
            0.0
        };
        self.gains_db[band] = db;
        self.coeffs[band] = BiquadCoeffs::peaking(
            self.sample_rate,
            f64::from(EQ_FREQUENCIES[band]),
            EQ_Q,
            f64::from(db),
        );
    }

    /// Set all band gains (dB). Only bands that changed are recomputed.
    pub fn set_gains(&mut self, gains: &[f32; EQ_BANDS]) {
        for (i, g) in gains.iter().enumerate() {
            if (self.gains_db[i] - g).abs() > f32::EPSILON {
                self.set_gain_db(i, *g);
            }
        }
    }

    pub fn gains(&self) -> [f32; EQ_BANDS] {
        self.gains_db
    }

    /// True if every band is flat (processing is then a no-op).
    pub fn is_flat(&self) -> bool {
        self.gains_db.iter().all(|g| g.abs() < 1e-4)
    }

    pub fn reset(&mut self) {
        for b in &mut self.state {
            for s in b {
                s.reset();
            }
        }
    }

    /// Process interleaved samples in place.
    pub fn process(&mut self, buf: &mut [f32]) {
        let ch = self.channels;
        if ch == 0 {
            return;
        }
        for band in 0..EQ_BANDS {
            if self.gains_db[band].abs() < 1e-4 {
                continue;
            }
            let c = self.coeffs[band];
            for (c_idx, st) in self.state[band].iter_mut().take(ch).enumerate() {
                for x in buf.iter_mut().skip(c_idx).step_by(ch) {
                    *x = st.tick(&c, *x);
                }
                st.flush_denormals();
            }
        }
    }
}
