//! Audio processing module: high-pass, AEC3, noise suppression, AGC2 (pure-Rust `sonora`).
//!
//! 48 kHz mono, 10 ms frames. The render reference is the **final device mix** (movie + friends)
//! delivered through the `kinora-audio` render tap.

use std::fmt;

use sonora::config::{
    AdaptiveDigital, EchoCanceller, GainController2, HighPassFilter, NoiseSuppression,
    NoiseSuppressionLevel,
};
use sonora::{AudioProcessing, Config, StreamConfig};

use crate::FRAME_10MS;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NoiseLevel {
    Off,
    Low,
    #[default]
    Moderate,
    High,
    VeryHigh,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ApmConfig {
    pub high_pass: bool,
    pub echo_cancellation: bool,
    pub noise_suppression: NoiseLevel,
    pub auto_gain: bool,
}

impl Default for ApmConfig {
    fn default() -> Self {
        Self {
            high_pass: true,
            echo_cancellation: true,
            noise_suppression: NoiseLevel::Moderate,
            auto_gain: true,
        }
    }
}

impl ApmConfig {
    /// Nothing enabled: the pipeline passes audio through untouched.
    pub fn passthrough() -> Self {
        Self {
            high_pass: false,
            echo_cancellation: false,
            noise_suppression: NoiseLevel::Off,
            auto_gain: false,
        }
    }

    pub fn is_passthrough(&self) -> bool {
        *self == Self::passthrough()
    }
}

pub trait Apm: Send + fmt::Debug {
    /// Far-end (what the speakers play) for one 10 ms frame; call before `process_capture`.
    fn process_render(&mut self, render: &[f32]);
    /// Clean one 10 ms microphone frame in place.
    fn process_capture(&mut self, capture: &mut [f32]);
    /// Hint for the render-to-capture delay.
    fn set_delay_hint_ms(&mut self, ms: u32);
    fn set_config(&mut self, cfg: ApmConfig);
    /// Echo return loss enhancement in dB, once the canceller has an estimate.
    fn erle_db(&self) -> Option<f64>;
}

pub struct SonoraApm {
    apm: AudioProcessing,
    cfg: ApmConfig,
    dst: Vec<f32>,
    render_dst: Vec<f32>,
}

impl fmt::Debug for SonoraApm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SonoraApm")
            .field("cfg", &self.cfg)
            .finish_non_exhaustive()
    }
}

fn to_sonora(cfg: ApmConfig) -> Config {
    Config {
        high_pass_filter: cfg.high_pass.then(HighPassFilter::default),
        echo_canceller: cfg.echo_cancellation.then(EchoCanceller::default),
        noise_suppression: match cfg.noise_suppression {
            NoiseLevel::Off => None,
            l => Some(NoiseSuppression {
                level: match l {
                    NoiseLevel::Low => NoiseSuppressionLevel::Low,
                    NoiseLevel::Moderate | NoiseLevel::Off => NoiseSuppressionLevel::Moderate,
                    NoiseLevel::High => NoiseSuppressionLevel::High,
                    NoiseLevel::VeryHigh => NoiseSuppressionLevel::VeryHigh,
                },
                ..NoiseSuppression::default()
            }),
        },
        gain_controller2: cfg.auto_gain.then(|| GainController2 {
            adaptive_digital: Some(AdaptiveDigital::default()),
            ..GainController2::default()
        }),
        ..Config::default()
    }
}

impl SonoraApm {
    pub fn new(cfg: ApmConfig) -> Self {
        let stream = StreamConfig::new(crate::RATE, 1);
        let apm = AudioProcessing::builder()
            .config(to_sonora(cfg))
            .capture_config(stream)
            .render_config(stream)
            .build();
        Self {
            apm,
            cfg,
            dst: vec![0.0; FRAME_10MS],
            render_dst: vec![0.0; FRAME_10MS],
        }
    }
}

impl Apm for SonoraApm {
    fn process_render(&mut self, render: &[f32]) {
        if !self.cfg.echo_cancellation || render.len() != FRAME_10MS {
            return;
        }
        let _ = self
            .apm
            .process_render_f32(&[render], &mut [&mut self.render_dst[..]]);
    }

    fn process_capture(&mut self, capture: &mut [f32]) {
        if self.cfg.is_passthrough() || capture.len() != FRAME_10MS {
            return;
        }
        if self
            .apm
            .process_capture_f32(&[&*capture], &mut [&mut self.dst[..]])
            .is_ok()
        {
            capture.copy_from_slice(&self.dst);
        }
    }

    fn set_delay_hint_ms(&mut self, ms: u32) {
        let _ = self.apm.set_stream_delay_ms(ms.min(500) as i32);
    }

    fn set_config(&mut self, cfg: ApmConfig) {
        self.cfg = cfg;
        self.apm.apply_config(to_sonora(cfg));
    }

    fn erle_db(&self) -> Option<f64> {
        self.apm.statistics().echo_return_loss_enhancement
    }
}

/// Does nothing; used when processing is disabled in tests.
#[derive(Debug, Default)]
pub struct NullApm;

impl Apm for NullApm {
    fn process_render(&mut self, _: &[f32]) {}
    fn process_capture(&mut self, _: &mut [f32]) {}
    fn set_delay_hint_ms(&mut self, _: u32) {}
    fn set_config(&mut self, _: ApmConfig) {}
    fn erle_db(&self) -> Option<f64> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passthrough_leaves_samples_alone() {
        let mut a = SonoraApm::new(ApmConfig::passthrough());
        let mut f: Vec<f32> = (0..FRAME_10MS)
            .map(|i| (i as f32 * 0.01).sin() * 0.3)
            .collect();
        let orig = f.clone();
        a.process_render(&f);
        a.process_capture(&mut f);
        assert_eq!(f, orig);
    }

    #[test]
    fn full_config_runs_and_stays_finite() {
        let mut a = SonoraApm::new(ApmConfig::default());
        a.set_delay_hint_ms(60);
        for k in 0..300 {
            let mut f: Vec<f32> = (0..FRAME_10MS)
                .map(|i| ((i + k * FRAME_10MS) as f32 * 0.05).sin() * 0.2)
                .collect();
            a.process_render(&f.clone());
            a.process_capture(&mut f);
            assert!(f.iter().all(|x| x.is_finite() && x.abs() <= 1.5));
        }
    }
}
