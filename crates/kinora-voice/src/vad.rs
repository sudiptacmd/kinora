//! Voice activity detection. `earshot` (16 kHz, 256-sample frames) is the default; the energy
//! detector exists for tests and for fake microphones (a sine is not speech to earshot).

use std::fmt;

use crate::FRAME_10MS;

pub trait VoiceDetector: Send + fmt::Debug {
    /// Feed one 10 ms 48 kHz mono frame; returns the current speech decision.
    fn push(&mut self, frame: &[f32]) -> bool;
    fn reset(&mut self);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VadKind {
    #[default]
    Earshot,
    Energy,
}

impl VadKind {
    pub fn build(self) -> Box<dyn VoiceDetector> {
        match self {
            VadKind::Earshot => Box::new(EarshotVad::new()),
            VadKind::Energy => Box::new(EnergyVad::default()),
        }
    }
}

/// RMS threshold detector.
#[derive(Debug, Clone, Copy)]
pub struct EnergyVad {
    pub threshold: f32,
}

impl Default for EnergyVad {
    fn default() -> Self {
        Self { threshold: 0.01 }
    }
}

impl VoiceDetector for EnergyVad {
    fn push(&mut self, frame: &[f32]) -> bool {
        if frame.is_empty() {
            return false;
        }
        let e = frame.iter().map(|x| x * x).sum::<f32>() / frame.len() as f32;
        e.sqrt() > self.threshold
    }
    fn reset(&mut self) {}
}

const EARSHOT: usize = earshot::FRAME_SIZE; // 256 samples @ 16 kHz = 16 ms

/// `earshot` fed with a 3:1 decimated (box filter) copy of the 48 kHz stream.
pub struct EarshotVad {
    det: Box<earshot::Detector>,
    buf: Vec<f32>,
    last: bool,
}

impl fmt::Debug for EarshotVad {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EarshotVad")
            .field("last", &self.last)
            .finish_non_exhaustive()
    }
}

impl EarshotVad {
    pub fn new() -> Self {
        Self {
            det: earshot::Detector::default_boxed(),
            buf: Vec::with_capacity(EARSHOT * 2),
            last: false,
        }
    }
}

impl Default for EarshotVad {
    fn default() -> Self {
        Self::new()
    }
}

impl VoiceDetector for EarshotVad {
    fn push(&mut self, frame: &[f32]) -> bool {
        debug_assert_eq!(frame.len(), FRAME_10MS);
        for tri in frame.as_chunks::<3>().0 {
            self.buf.push((tri[0] + tri[1] + tri[2]) / 3.0);
        }
        while self.buf.len() >= EARSHOT {
            let score = self.det.predict(&self.buf[..EARSHOT]);
            self.last = score.is_voice();
            self.buf.drain(..EARSHOT);
        }
        self.last
    }

    fn reset(&mut self) {
        self.det.reset();
        self.buf.clear();
        self.last = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn energy_vad_thresholds() {
        let mut v = EnergyVad::default();
        assert!(!v.push(&[0.0; FRAME_10MS]));
        assert!(!v.push(&[0.005; FRAME_10MS]));
        assert!(v.push(&[0.1; FRAME_10MS]));
    }

    #[test]
    fn earshot_runs_and_rejects_silence() {
        let mut v = EarshotVad::new();
        for _ in 0..100 {
            assert!(!v.push(&[0.0; FRAME_10MS]));
        }
        v.reset();
    }
}
