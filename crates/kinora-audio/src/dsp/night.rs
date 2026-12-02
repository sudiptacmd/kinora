//! Night mode: feed-forward RMS compressor followed by a peak limiter.

#[inline]
fn db_to_lin(db: f32) -> f32 {
    (db * (std::f32::consts::LN_10 / 20.0)).exp()
}

/// Night mode parameters.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NightParams {
    /// Level above which compression starts (dBFS, RMS).
    pub threshold_db: f32,
    /// Compression ratio (>= 1).
    pub ratio: f32,
    /// Make-up gain applied after compression (dB).
    pub makeup_db: f32,
    /// Peak limiter ceiling (dBFS, <= 0).
    pub ceiling_db: f32,
}

impl Default for NightParams {
    fn default() -> Self {
        Self {
            threshold_db: -30.0,
            ratio: 3.0,
            makeup_db: 6.0,
            ceiling_db: -1.0,
        }
    }
}

impl NightParams {
    fn sanitized(self) -> Self {
        let f = |v: f32, d: f32| if v.is_finite() { v } else { d };
        let d = Self::default();
        Self {
            threshold_db: f(self.threshold_db, d.threshold_db).clamp(-60.0, 0.0),
            ratio: f(self.ratio, d.ratio).clamp(1.0, 20.0),
            makeup_db: f(self.makeup_db, d.makeup_db).clamp(0.0, 24.0),
            ceiling_db: f(self.ceiling_db, d.ceiling_db).clamp(-12.0, 0.0),
        }
    }
}

const RMS_WINDOW_S: f32 = 0.05;
const ATTACK_S: f32 = 0.010;
const RELEASE_S: f32 = 0.250;
const LIMITER_RELEASE_S: f32 = 0.060;

#[inline]
fn coef(sample_rate: f32, time_s: f32) -> f32 {
    1.0 - (-1.0 / (time_s * sample_rate)).exp()
}

/// Compressor + limiter with channel-linked detection.
#[derive(Debug, Clone)]
pub struct NightMode {
    channels: usize,
    params: NightParams,
    ceiling_lin: f32,
    rms_c: f32,
    att_c: f32,
    rel_c: f32,
    lim_rel_c: f32,
    mean_square: f32,
    gr_db: f32,
    limiter_gain: f32,
}

impl NightMode {
    pub fn new(sample_rate: u32, channels: u16) -> Self {
        let sr = sample_rate.max(1) as f32;
        let mut s = Self {
            channels: usize::from(channels).max(1),
            params: NightParams::default(),
            ceiling_lin: 1.0,
            rms_c: coef(sr, RMS_WINDOW_S),
            att_c: coef(sr, ATTACK_S),
            rel_c: coef(sr, RELEASE_S),
            lim_rel_c: coef(sr, LIMITER_RELEASE_S),
            mean_square: 0.0,
            gr_db: 0.0,
            limiter_gain: 1.0,
        };
        s.set_params(NightParams::default());
        s
    }

    pub fn set_params(&mut self, p: NightParams) {
        let p = p.sanitized();
        self.params = p;
        self.ceiling_lin = db_to_lin(p.ceiling_db);
    }

    pub fn params(&self) -> NightParams {
        self.params
    }

    /// Hard output ceiling (linear).
    pub fn ceiling(&self) -> f32 {
        self.ceiling_lin
    }

    pub fn reset(&mut self) {
        self.mean_square = 0.0;
        self.gr_db = 0.0;
        self.limiter_gain = 1.0;
    }

    /// Process interleaved samples in place.
    pub fn process(&mut self, buf: &mut [f32]) {
        let ch = self.channels;
        let slope = 1.0 - 1.0 / self.params.ratio;
        let inv_ch = 1.0 / ch as f32;
        for frame in buf.chunks_exact_mut(ch) {
            // RMS detector (linked across channels).
            let energy: f32 = frame.iter().map(|x| x * x).sum::<f32>() * inv_ch;
            self.mean_square += self.rms_c * (energy - self.mean_square);
            let level_db = 10.0 * (self.mean_square + 1e-12).log10();
            let target_gr = ((level_db - self.params.threshold_db) * slope).max(0.0);
            let c = if target_gr > self.gr_db {
                self.att_c
            } else {
                self.rel_c
            };
            self.gr_db += c * (target_gr - self.gr_db);
            let gain = db_to_lin(self.params.makeup_db - self.gr_db);

            let mut peak = 0.0f32;
            for x in frame.iter_mut() {
                *x *= gain;
                peak = peak.max(x.abs());
            }
            // Limiter: instant attack, smooth release => output never exceeds the ceiling.
            let needed = if peak > self.ceiling_lin {
                self.ceiling_lin / peak
            } else {
                1.0
            };
            if needed < self.limiter_gain {
                self.limiter_gain = needed;
            } else {
                self.limiter_gain += self.lim_rel_c * (needed - self.limiter_gain);
                self.limiter_gain = self.limiter_gain.min(needed);
            }
            for x in frame.iter_mut() {
                *x *= self.limiter_gain;
            }
        }
    }
}
