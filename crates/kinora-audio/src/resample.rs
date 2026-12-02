//! Sample-rate conversion (rubato FFT resampler) and channel remapping.
//!
//! Used by the media pipeline on the audio *decode* thread, never inside the cpal callback.

use rubato::audioadapter_buffers::direct::InterleavedSlice;
use rubato::{Fft, FixedSync, Indexing, Resampler as RubatoResampler};

use crate::error::{AudioError, Result};

const CHUNK_FRAMES: usize = 1024;

/// Streaming interleaved-f32 sample-rate converter.
///
/// Feed arbitrary-sized interleaved blocks to [`Resampler::process`]; converted samples are
/// appended to the output vector. Call [`Resampler::finish`] at end of stream to drain the tail.
/// The resampler's start-up delay is trimmed so output stays time-aligned with the input.
pub struct Resampler {
    inner: Option<Fft<f32>>,
    channels: usize,
    in_rate: u32,
    out_rate: u32,
    pending: Vec<f32>,
    scratch: Vec<f32>,
    delay_left: usize,
    in_frames: u64,
    out_frames: u64,
}

impl std::fmt::Debug for Resampler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Resampler")
            .field("in_rate", &self.in_rate)
            .field("out_rate", &self.out_rate)
            .field("channels", &self.channels)
            .finish_non_exhaustive()
    }
}

impl Resampler {
    pub fn new(in_rate: u32, out_rate: u32, channels: u16) -> Result<Self> {
        if in_rate == 0 || out_rate == 0 || channels == 0 {
            return Err(AudioError::InvalidArgument(
                "rates and channels must be non-zero",
            ));
        }
        let ch = usize::from(channels);
        let (inner, scratch, delay_left) = if in_rate == out_rate {
            (None, Vec::new(), 0)
        } else {
            let r = Fft::<f32>::new(
                in_rate as usize,
                out_rate as usize,
                CHUNK_FRAMES,
                ch,
                FixedSync::Input,
            )
            .map_err(|e| AudioError::Resample(e.to_string()))?;
            let scratch = vec![0.0; r.output_frames_max() * ch];
            let delay = r.output_delay();
            (Some(r), scratch, delay)
        };
        Ok(Self {
            inner,
            channels: ch,
            in_rate,
            out_rate,
            pending: Vec::new(),
            scratch,
            delay_left,
            in_frames: 0,
            out_frames: 0,
        })
    }

    pub fn in_rate(&self) -> u32 {
        self.in_rate
    }
    pub fn out_rate(&self) -> u32 {
        self.out_rate
    }
    pub fn channels(&self) -> u16 {
        self.channels as u16
    }
    /// True when no conversion is needed (equal rates).
    pub fn is_passthrough(&self) -> bool {
        self.inner.is_none()
    }

    /// Convert `input` (interleaved) and append to `out`.
    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) -> Result<()> {
        if !input.len().is_multiple_of(self.channels) {
            return Err(AudioError::InvalidArgument(
                "input is not a whole number of frames",
            ));
        }
        if self.inner.is_none() {
            out.extend_from_slice(input);
            return Ok(());
        }
        self.in_frames += (input.len() / self.channels) as u64;
        self.pending.extend_from_slice(input);
        self.run_full_chunks(out)
    }

    fn run_full_chunks(&mut self, out: &mut Vec<f32>) -> Result<()> {
        let ch = self.channels;
        let Some(inner) = self.inner.as_mut() else {
            return Ok(());
        };
        let mut consumed = 0usize;
        loop {
            let need = inner.input_frames_next();
            if self.pending.len() - consumed < need * ch {
                break;
            }
            let out_max = self.scratch.len() / ch;
            let input =
                InterleavedSlice::new(&self.pending[consumed..consumed + need * ch], ch, need)
                    .map_err(|e| AudioError::Resample(e.to_string()))?;
            let mut output = InterleavedSlice::new_mut(&mut self.scratch[..], ch, out_max)
                .map_err(|e| AudioError::Resample(e.to_string()))?;
            let (nin, nout) = inner
                .process_into_buffer(&input, &mut output, None)
                .map_err(|e| AudioError::Resample(e.to_string()))?;
            consumed += nin * ch;
            let skip = self.delay_left.min(nout);
            self.delay_left -= skip;
            out.extend_from_slice(&self.scratch[skip * ch..nout * ch]);
            self.out_frames += (nout - skip) as u64;
        }
        self.pending.drain(..consumed);
        Ok(())
    }

    /// Drain the tail at end of stream so total output length matches `in * ratio`.
    pub fn finish(&mut self, out: &mut Vec<f32>) -> Result<()> {
        let ch = self.channels;
        if self.inner.is_none() {
            return Ok(());
        }
        let expected = ((self.in_frames as f64) * f64::from(self.out_rate)
            / f64::from(self.in_rate))
        .round() as u64;
        let start_len = out.len();
        let mut guard = 0;
        while self.out_frames < expected && guard < 64 {
            guard += 1;
            let Some(inner) = self.inner.as_mut() else {
                break;
            };
            let need = inner.input_frames_next();
            let have = (self.pending.len() / ch).min(need);
            self.pending.resize(need * ch, 0.0);
            let out_max = self.scratch.len() / ch;
            let input = InterleavedSlice::new(&self.pending[..], ch, need)
                .map_err(|e| AudioError::Resample(e.to_string()))?;
            let mut output = InterleavedSlice::new_mut(&mut self.scratch[..], ch, out_max)
                .map_err(|e| AudioError::Resample(e.to_string()))?;
            let idx = Indexing::new().partial_len(have);
            let (_, nout) = inner
                .process_into_buffer(&input, &mut output, Some(&idx))
                .map_err(|e| AudioError::Resample(e.to_string()))?;
            self.pending.clear();
            let skip = self.delay_left.min(nout);
            self.delay_left -= skip;
            out.extend_from_slice(&self.scratch[skip * ch..nout * ch]);
            self.out_frames += (nout - skip) as u64;
        }
        if self.out_frames > expected {
            let excess = (self.out_frames - expected) as usize * ch;
            let new_len = out.len().saturating_sub(excess).max(start_len);
            out.truncate(new_len);
            self.out_frames = expected;
        }
        Ok(())
    }

    /// Drop buffered input and filter state (use after a seek).
    pub fn reset(&mut self) {
        if let Some(r) = self.inner.as_mut() {
            r.reset();
            self.delay_left = r.output_delay();
        }
        self.pending.clear();
        self.in_frames = 0;
        self.out_frames = 0;
    }
}

/// Convert channel layout of interleaved f32 (`in_ch` -> `out_ch`), appending to `out`.
///
/// Handles mono -> N (duplicate), N -> mono (average), 5.1/7.1 -> stereo (ITU-style downmix with
/// normalisation to avoid clipping), stereo -> 5.1 (L/R only) and a generic copy/zero-fill
/// fallback. `input.len()` must be a multiple of `in_ch`.
pub fn remap_channels(input: &[f32], in_ch: u16, out_ch: u16, out: &mut Vec<f32>) {
    let (i, o) = (usize::from(in_ch), usize::from(out_ch));
    if i == 0 || o == 0 {
        return;
    }
    if i == o {
        out.extend_from_slice(input);
        return;
    }
    out.reserve(input.len() / i * o);
    for f in input.chunks_exact(i) {
        match (i, o) {
            (1, _) => out.extend(std::iter::repeat_n(f[0], o)),
            (_, 1) => out.push(f.iter().sum::<f32>() / i as f32),
            (6 | 8, 2) => {
                // FL FR FC LFE (BL BR) [SL SR]; LFE dropped. Centre/surround at -3 dB.
                let k = std::f32::consts::FRAC_1_SQRT_2;
                let (bl, br) = (f[4], f[5]);
                let (sl, sr) = if i == 8 { (f[6], f[7]) } else { (0.0, 0.0) };
                let norm = 1.0 / (1.0 + k + k + if i == 8 { k } else { 0.0 });
                out.push((f[0] + k * f[2] + k * bl + k * sl) * norm);
                out.push((f[1] + k * f[2] + k * br + k * sr) * norm);
            }
            _ => {
                out.extend((0..o).map(|c| f.get(c).copied().unwrap_or(0.0)));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;

    fn tone(rate: u32, freq: f32, frames: usize, ch: usize) -> Vec<f32> {
        (0..frames)
            .flat_map(|i| {
                let s = 0.5 * (TAU * freq * i as f32 / rate as f32).sin();
                std::iter::repeat_n(s, ch)
            })
            .collect()
    }

    #[test]
    fn passthrough_copies() {
        let mut r = Resampler::new(48_000, 48_000, 2).unwrap();
        assert!(r.is_passthrough());
        let input = tone(48_000, 440.0, 100, 2);
        let mut out = Vec::new();
        r.process(&input, &mut out).unwrap();
        assert_eq!(out, input);
    }

    #[test]
    fn upsample_length_and_level() {
        let mut r = Resampler::new(44_100, 48_000, 2).unwrap();
        let input = tone(44_100, 1000.0, 44_100, 2);
        let mut out = Vec::new();
        for block in input.chunks(2 * 1500) {
            r.process(block, &mut out).unwrap();
        }
        r.finish(&mut out).unwrap();
        let frames = out.len() / 2;
        assert!((frames as i64 - 48_000).abs() <= 2, "frames {frames}");
        assert!(out.iter().all(|x| x.is_finite()));
        let mid = &out[2 * 20_000..2 * 30_000];
        let rms = (mid.iter().map(|x| x * x).sum::<f32>() / mid.len() as f32).sqrt();
        assert!((rms - 0.5 / 2f32.sqrt()).abs() < 0.02, "rms {rms}");
    }

    #[test]
    fn downsample_works_and_reset() {
        let mut r = Resampler::new(96_000, 48_000, 1).unwrap();
        let input = tone(96_000, 500.0, 96_000, 1);
        let mut out = Vec::new();
        r.process(&input, &mut out).unwrap();
        r.finish(&mut out).unwrap();
        assert!((out.len() as i64 - 48_000).abs() <= 2, "len {}", out.len());
        r.reset();
        let mut out2 = Vec::new();
        r.process(&input[..4096], &mut out2).unwrap();
        assert!(out2.iter().all(|x| x.is_finite()));
    }

    #[test]
    fn rejects_bad_args() {
        assert!(Resampler::new(0, 48_000, 2).is_err());
        let mut r = Resampler::new(44_100, 48_000, 2).unwrap();
        assert!(r.process(&[0.0; 3], &mut Vec::new()).is_err());
    }

    #[test]
    fn remap() {
        let mut o = Vec::new();
        remap_channels(&[0.5, 0.25], 1, 2, &mut o);
        assert_eq!(o, [0.5, 0.5, 0.25, 0.25]);
        o.clear();
        remap_channels(&[1.0, 0.0], 2, 1, &mut o);
        assert_eq!(o, [0.5]);
        o.clear();
        remap_channels(&[1.0; 6], 6, 2, &mut o);
        assert_eq!(o.len(), 2);
        assert!(o[0] <= 1.0 + 1e-6 && o[0] > 0.5);
        o.clear();
        remap_channels(&[1.0, 2.0], 2, 4, &mut o);
        assert_eq!(o, [1.0, 2.0, 0.0, 0.0]);
    }
}
