//! Realtime-safe DSP: dialogue boost, night mode, 10-band EQ.
//!
//! The processors are plain structs with preallocated state; `process()` never allocates.
//! [`DspControls`] holds atomics the UI writes; [`DspChain`] lives in the audio callback and
//! picks up changes through a version counter.

mod biquad;
mod dialogue;
mod eq;
mod night;

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

pub use biquad::{BiquadCoeffs, BiquadState, MAX_CHANNELS};
pub use dialogue::DialogueBoost;
pub use eq::{EQ_BANDS, EQ_FREQUENCIES, EQ_MAX_GAIN_DB, Equalizer};
pub use night::{NightMode, NightParams};

#[derive(Debug)]
struct AtomicF32(AtomicU32);

impl AtomicF32 {
    fn new(v: f32) -> Self {
        Self(AtomicU32::new(v.to_bits()))
    }
    fn get(&self) -> f32 {
        f32::from_bits(self.0.load(Ordering::Relaxed))
    }
    fn set(&self, v: f32) {
        self.0.store(v.to_bits(), Ordering::Relaxed);
    }
}

/// Lock-free DSP settings shared between the UI and the audio callback.
#[derive(Debug)]
pub struct DspControls {
    version: AtomicU32,
    dialogue_enabled: AtomicBool,
    dialogue_amount: AtomicF32,
    night_enabled: AtomicBool,
    night_threshold: AtomicF32,
    night_ratio: AtomicF32,
    night_makeup: AtomicF32,
    night_ceiling: AtomicF32,
    eq_enabled: AtomicBool,
    eq_gains: [AtomicF32; EQ_BANDS],
}

impl Default for DspControls {
    fn default() -> Self {
        let n = NightParams::default();
        Self {
            version: AtomicU32::new(1),
            dialogue_enabled: AtomicBool::new(false),
            dialogue_amount: AtomicF32::new(0.6),
            night_enabled: AtomicBool::new(false),
            night_threshold: AtomicF32::new(n.threshold_db),
            night_ratio: AtomicF32::new(n.ratio),
            night_makeup: AtomicF32::new(n.makeup_db),
            night_ceiling: AtomicF32::new(n.ceiling_db),
            eq_enabled: AtomicBool::new(false),
            eq_gains: std::array::from_fn(|_| AtomicF32::new(0.0)),
        }
    }
}

impl DspControls {
    pub fn new() -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self::default())
    }

    fn bump(&self) {
        self.version.fetch_add(1, Ordering::Release);
    }

    pub fn set_dialogue_enabled(&self, on: bool) {
        self.dialogue_enabled.store(on, Ordering::Relaxed);
    }
    pub fn dialogue_enabled(&self) -> bool {
        self.dialogue_enabled.load(Ordering::Relaxed)
    }
    /// Dialogue boost strength `0.0..=1.0`.
    pub fn set_dialogue_amount(&self, amount: f32) {
        self.dialogue_amount.set(amount);
        self.bump();
    }
    pub fn dialogue_amount(&self) -> f32 {
        self.dialogue_amount.get()
    }

    pub fn set_night_enabled(&self, on: bool) {
        self.night_enabled.store(on, Ordering::Relaxed);
    }
    pub fn night_enabled(&self) -> bool {
        self.night_enabled.load(Ordering::Relaxed)
    }
    pub fn set_night_params(&self, p: NightParams) {
        self.night_threshold.set(p.threshold_db);
        self.night_ratio.set(p.ratio);
        self.night_makeup.set(p.makeup_db);
        self.night_ceiling.set(p.ceiling_db);
        self.bump();
    }
    pub fn night_params(&self) -> NightParams {
        NightParams {
            threshold_db: self.night_threshold.get(),
            ratio: self.night_ratio.get(),
            makeup_db: self.night_makeup.get(),
            ceiling_db: self.night_ceiling.get(),
        }
    }

    pub fn set_eq_enabled(&self, on: bool) {
        self.eq_enabled.store(on, Ordering::Relaxed);
    }
    pub fn eq_enabled(&self) -> bool {
        self.eq_enabled.load(Ordering::Relaxed)
    }
    pub fn set_eq_gain(&self, band: usize, db: f32) {
        if let Some(g) = self.eq_gains.get(band) {
            g.set(db);
            self.bump();
        }
    }
    pub fn set_eq_gains(&self, gains: &[f32; EQ_BANDS]) {
        for (a, g) in self.eq_gains.iter().zip(gains) {
            a.set(*g);
        }
        self.bump();
    }
    pub fn eq_gains(&self) -> [f32; EQ_BANDS] {
        std::array::from_fn(|i| self.eq_gains[i].get())
    }
}

/// The preallocated processing chain run inside the audio callback:
/// EQ -> dialogue boost -> night mode.
#[derive(Debug)]
pub struct DspChain {
    channels: usize,
    version: u32,
    pub equalizer: Equalizer,
    pub dialogue: DialogueBoost,
    pub night: NightMode,
}

impl DspChain {
    pub fn new(sample_rate: u32, channels: u16) -> Self {
        Self {
            channels: usize::from(channels),
            version: 0,
            equalizer: Equalizer::new(sample_rate, channels),
            dialogue: DialogueBoost::new(sample_rate, channels),
            night: NightMode::new(sample_rate, channels),
        }
    }

    /// Clear all filter/detector memory (after a flush or seek).
    pub fn reset(&mut self) {
        self.equalizer.reset();
        self.dialogue.reset();
        self.night.reset();
    }

    /// Pull changed settings from the controls. Allocation-free.
    pub fn sync(&mut self, c: &DspControls) {
        let v = c.version.load(Ordering::Acquire);
        if v == self.version {
            return;
        }
        self.version = v;
        self.equalizer.set_gains(&c.eq_gains());
        self.dialogue.set_amount(c.dialogue_amount());
        self.night.set_params(c.night_params());
    }

    /// Process interleaved samples in place according to the enabled flags.
    pub fn process(&mut self, buf: &mut [f32], c: &DspControls) {
        if self.channels == 0 || self.channels > MAX_CHANNELS {
            return;
        }
        self.sync(c);
        if c.eq_enabled() && !self.equalizer.is_flat() {
            self.equalizer.process(buf);
        }
        if c.dialogue_enabled() {
            self.dialogue.process(buf);
        }
        if c.night_enabled() {
            self.night.process(buf);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;

    const SR: u32 = 48_000;

    fn sine(freq: f32, amp: f32, frames: usize, ch: usize) -> Vec<f32> {
        let mut v = Vec::with_capacity(frames * ch);
        for i in 0..frames {
            let s = amp * (TAU * freq * i as f32 / SR as f32).sin();
            for _ in 0..ch {
                v.push(s);
            }
        }
        v
    }

    fn rms_tail(buf: &[f32], ch: usize, channel: usize) -> f32 {
        let frames = buf.len() / ch;
        let start = frames / 2;
        let sum: f32 = (start..frames).map(|f| buf[f * ch + channel].powi(2)).sum();
        (sum / (frames - start) as f32).sqrt()
    }

    fn noise(n: usize) -> Vec<f32> {
        let mut x = 0x1234_5678u32;
        (0..n)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                (x as f32 / u32::MAX as f32) * 2.0 - 1.0
            })
            .collect()
    }

    #[test]
    fn eq_flat_is_identity() {
        let mut eq = Equalizer::new(SR, 2);
        let orig = sine(1000.0, 0.5, 4800, 2);
        let mut buf = orig.clone();
        eq.process(&mut buf);
        assert_eq!(buf, orig);
    }

    #[test]
    fn eq_boosts_and_cuts_centre_band() {
        let mut eq = Equalizer::new(SR, 2);
        eq.set_gain_db(5, 12.0);
        let mut buf = sine(1000.0, 0.1, 48_000, 2);
        let before = rms_tail(&buf, 2, 0);
        eq.process(&mut buf);
        let ratio = rms_tail(&buf, 2, 0) / before;
        assert!((ratio - 3.98).abs() < 0.3, "ratio {ratio}");

        let mut eq = Equalizer::new(SR, 2);
        eq.set_gain_db(5, -12.0);
        let mut buf = sine(1000.0, 0.5, 48_000, 2);
        let before = rms_tail(&buf, 2, 1);
        eq.process(&mut buf);
        let ratio = rms_tail(&buf, 2, 1) / before;
        assert!((ratio - 0.251).abs() < 0.03, "ratio {ratio}");
    }

    #[test]
    fn eq_leaves_distant_band_alone_and_clamps() {
        let mut eq = Equalizer::new(SR, 1);
        eq.set_gain_db(0, 50.0);
        assert_eq!(eq.gains()[0], EQ_MAX_GAIN_DB);
        eq.set_gain_db(0, f32::NAN);
        assert_eq!(eq.gains()[0], 0.0);
        eq.set_gain_db(9, 12.0); // 16 kHz
        let mut buf = sine(200.0, 0.3, 48_000, 1);
        let before = rms_tail(&buf, 1, 0);
        eq.process(&mut buf);
        assert!((rms_tail(&buf, 1, 0) / before - 1.0).abs() < 0.02);
    }

    #[test]
    fn eq_no_nan_extreme_and_low_sample_rate() {
        for sr in [8_000u32, 22_050, 48_000, 192_000] {
            let mut eq = Equalizer::new(sr, 2);
            eq.set_gains(&[
                12.0, -12.0, 12.0, -12.0, 12.0, -12.0, 12.0, -12.0, 12.0, 12.0,
            ]);
            let mut buf = noise(20_000);
            eq.process(&mut buf);
            assert!(buf.iter().all(|x| x.is_finite()), "sr {sr}");
        }
    }

    #[test]
    fn dialogue_zero_is_bypass() {
        let mut d = DialogueBoost::new(SR, 2);
        let orig = noise(2000);
        let mut buf = orig.clone();
        d.process(&mut buf);
        assert_eq!(buf, orig);
    }

    #[test]
    fn dialogue_stereo_boosts_centre_reduces_side() {
        let mut d = DialogueBoost::new(SR, 2);
        d.set_amount(1.0);
        let mut centre = sine(3000.0, 0.2, 48_000, 2);
        let before = rms_tail(&centre, 2, 0);
        d.process(&mut centre);
        assert!(rms_tail(&centre, 2, 0) > before * 1.5);

        let mut d = DialogueBoost::new(SR, 2);
        d.set_amount(1.0);
        let mono = sine(1000.0, 0.2, 48_000, 1);
        let mut side: Vec<f32> = mono.iter().flat_map(|s| [*s, -*s]).collect();
        let before = rms_tail(&side, 2, 0);
        d.process(&mut side);
        assert!(rms_tail(&side, 2, 0) < before);
    }

    #[test]
    fn dialogue_51_boosts_centre_only() {
        let mut d = DialogueBoost::new(SR, 6);
        d.set_amount(1.0);
        let frames = 48_000;
        let mut buf = vec![0.0f32; frames * 6];
        for i in 0..frames {
            let s = 0.1 * (TAU * 3000.0 * i as f32 / SR as f32).sin();
            for c in 0..6 {
                buf[i * 6 + c] = s;
            }
        }
        let before = rms_tail(&buf, 6, 2);
        d.process(&mut buf);
        assert!(rms_tail(&buf, 6, 2) > before * 1.5);
        assert!(rms_tail(&buf, 6, 0) < before);
        assert!((rms_tail(&buf, 6, 4) - before).abs() < 1e-6);
        assert!(buf.iter().all(|x| x.is_finite()));
    }

    #[test]
    fn night_limiter_ceiling_holds() {
        let mut n = NightMode::new(SR, 2);
        n.set_params(NightParams {
            makeup_db: 24.0,
            ..NightParams::default()
        });
        let mut buf = sine(440.0, 1.0, 48_000, 2);
        // Add loud bursts to stress the limiter.
        for x in buf.iter_mut().step_by(777) {
            *x = 1.0;
        }
        n.process(&mut buf);
        let ceil = n.ceiling();
        assert!(buf.iter().all(|x| x.abs() <= ceil + 1e-5), "ceiling {ceil}");
        assert!((ceil - 0.891).abs() < 0.01);
    }

    #[test]
    fn night_compresses_dynamic_range_and_lifts_quiet() {
        let mut n = NightMode::new(SR, 2);
        let mut quiet = sine(500.0, 0.003, 96_000, 2); // about -50 dBFS
        let q_before = rms_tail(&quiet, 2, 0);
        n.process(&mut quiet);
        let q_gain = rms_tail(&quiet, 2, 0) / q_before;
        assert!((q_gain - 2.0).abs() < 0.2, "quiet gain {q_gain}");

        let mut n = NightMode::new(SR, 2);
        let mut loud = sine(500.0, 0.8, 96_000, 2);
        let l_before = rms_tail(&loud, 2, 0);
        n.process(&mut loud);
        let l_gain = rms_tail(&loud, 2, 0) / l_before;
        assert!(l_gain < 0.5, "loud gain {l_gain}");
        // Dynamic range shrinks.
        assert!(l_before / q_before > rms_tail(&loud, 2, 0) / rms_tail(&quiet, 2, 0));
    }

    #[test]
    fn night_silence_and_noise_no_nan() {
        let mut n = NightMode::new(SR, 6);
        let mut z = vec![0.0f32; 6000];
        n.process(&mut z);
        assert!(z.iter().all(|x| *x == 0.0));
        let mut r = noise(60_000);
        n.process(&mut r);
        assert!(
            r.iter()
                .all(|x| x.is_finite() && x.abs() <= n.ceiling() + 1e-5)
        );
    }

    #[test]
    fn chain_respects_enable_flags_and_versions() {
        let controls = DspControls::default();
        let mut chain = DspChain::new(SR, 2);
        let orig = sine(1000.0, 0.1, 4800, 2);
        let mut buf = orig.clone();
        chain.process(&mut buf, &controls);
        assert_eq!(buf, orig, "everything disabled => bypass");

        controls.set_eq_enabled(true);
        controls.set_eq_gain(5, 12.0);
        let mut buf = sine(1000.0, 0.1, 48_000, 2);
        let before = rms_tail(&buf, 2, 0);
        chain.process(&mut buf, &controls);
        assert!(rms_tail(&buf, 2, 0) > before * 3.0);

        controls.set_eq_enabled(false);
        controls.set_night_enabled(true);
        let mut buf = noise(9600);
        chain.process(&mut buf, &controls);
        assert!(buf.iter().all(|x| x.is_finite()));
    }
}
