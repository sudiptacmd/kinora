//! Fake microphone for CI and `KINORA_FAKE_MIC`: `sine:440`, `sweep`, `noise`, `silence`, or a
//! 16-bit PCM WAV file (looped). Runs in real time (produces what the wall clock says elapsed).

use std::fmt;
use std::time::Instant;

use kinora_core::rt::{DeviceInfo, DeviceKind, RtError, RtResult};

use crate::backend::{MicBackend, MicSource};

#[derive(Debug, Clone, PartialEq)]
pub enum FakeSignal {
    Sine(f32),
    /// 200 Hz to 3 kHz and back every 4 s.
    Sweep,
    Noise,
    Silence,
    /// Mono samples at 48 kHz, looped.
    Samples(std::sync::Arc<Vec<f32>>),
}

impl FakeSignal {
    /// Parse `sine:440`, `sweep`, `noise`, `silence` or a path to a 16-bit PCM WAV file.
    pub fn parse(spec: &str) -> RtResult<Self> {
        let spec = spec.trim();
        if let Some(hz) = spec.strip_prefix("sine:") {
            let hz: f32 = hz
                .parse()
                .map_err(|_| RtError::Other(format!("bad sine frequency {hz:?}")))?;
            return Ok(Self::Sine(hz));
        }
        match spec {
            "sine" => Ok(Self::Sine(440.0)),
            "sweep" => Ok(Self::Sweep),
            "noise" => Ok(Self::Noise),
            "silence" | "" => Ok(Self::Silence),
            path => Ok(Self::Samples(std::sync::Arc::new(read_wav(path)?))),
        }
    }

    /// Sample value at index `n` (48 kHz).
    pub fn sample(&self, n: u64, rng: &mut u64) -> f32 {
        match self {
            FakeSignal::Sine(hz) => {
                let t = n as f64 / 48_000.0;
                0.3 * (std::f64::consts::TAU * f64::from(*hz) * t).sin() as f32
            }
            FakeSignal::Sweep => {
                // Continuous chirp, 200 Hz -> 3 kHz -> 200 Hz over 4 s (6400 cycles per period).
                let t = n as f64 / 48_000.0;
                let p = t.rem_euclid(4.0);
                let cycles = if p < 2.0 {
                    200.0 * p + 700.0 * p * p
                } else {
                    let tau = p - 2.0;
                    3200.0 + 3000.0 * tau - 700.0 * tau * tau
                };
                0.3 * (std::f64::consts::TAU * cycles).sin() as f32
            }
            FakeSignal::Noise => {
                *rng = rng
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                ((*rng >> 40) as f32 / (1u64 << 24) as f32 - 0.5) * 0.4
            }
            FakeSignal::Silence => 0.0,
            FakeSignal::Samples(v) => {
                if v.is_empty() {
                    0.0
                } else {
                    v[(n % v.len() as u64) as usize]
                }
            }
        }
    }
}

fn read_wav(path: &str) -> RtResult<Vec<f32>> {
    let bytes = std::fs::read(path).map_err(|e| RtError::Other(format!("{path}: {e}")))?;
    let bad = || RtError::Other(format!("{path}: unsupported WAV (need 16-bit PCM)"));
    if bytes.len() < 44 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err(bad());
    }
    let (mut pos, mut channels, mut rate, mut data) = (12usize, 1usize, 48_000u32, None);
    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let len = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().unwrap()) as usize;
        let body = pos + 8;
        let end = (body + len).min(bytes.len());
        if id == b"fmt " && end - body >= 16 {
            let fmt = u16::from_le_bytes(bytes[body..body + 2].try_into().unwrap());
            channels = usize::from(u16::from_le_bytes(
                bytes[body + 2..body + 4].try_into().unwrap(),
            ));
            rate = u32::from_le_bytes(bytes[body + 4..body + 8].try_into().unwrap());
            let bits = u16::from_le_bytes(bytes[body + 14..body + 16].try_into().unwrap());
            if fmt != 1 || bits != 16 || channels == 0 {
                return Err(bad());
            }
        } else if id == b"data" {
            data = Some(&bytes[body..end]);
        }
        pos = body + len + (len & 1);
    }
    let data = data.ok_or_else(bad)?;
    let mono: Vec<f32> = data
        .chunks_exact(2 * channels)
        .map(|f| {
            f.as_chunks::<2>()
                .0
                .iter()
                .map(|s| f32::from(i16::from_le_bytes([s[0], s[1]])) / 32768.0)
                .sum::<f32>()
                / channels as f32
        })
        .collect();
    // Nearest-neighbour to 48 kHz is fine for a test signal.
    if rate == 48_000 {
        return Ok(mono);
    }
    let n = (mono.len() as u64 * 48_000 / u64::from(rate)) as usize;
    Ok((0..n)
        .map(|i| mono[(i as u64 * u64::from(rate) / 48_000) as usize])
        .collect())
}

/// A fake [`MicBackend`]. Also lists one fake device so the UI pickers have something to show.
#[derive(Debug, Clone)]
pub struct FakeMicBackend {
    pub signal: FakeSignal,
}

impl FakeMicBackend {
    pub fn new(signal: FakeSignal) -> Self {
        Self { signal }
    }

    /// Build from `KINORA_FAKE_MIC` when it is set.
    pub fn from_env() -> Option<Self> {
        let spec = std::env::var("KINORA_FAKE_MIC").ok()?;
        match FakeSignal::parse(&spec) {
            Ok(signal) => Some(Self { signal }),
            Err(e) => {
                tracing::warn!("KINORA_FAKE_MIC ignored: {e}");
                None
            }
        }
    }
}

struct FakeMic {
    signal: FakeSignal,
    started: Instant,
    produced: u64,
    rng: u64,
}

impl fmt::Debug for FakeMic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FakeMic")
            .field("signal", &self.signal)
            .finish_non_exhaustive()
    }
}

impl MicSource for FakeMic {
    fn sample_rate(&self) -> u32 {
        48_000
    }
    fn read(&mut self, out: &mut Vec<f32>) {
        let due = (self.started.elapsed().as_micros() as u64 * 48_000 / 1_000_000)
            .min(self.produced + 48_000);
        while self.produced < due {
            let s = self.signal.sample(self.produced, &mut self.rng);
            out.push(s);
            self.produced += 1;
        }
    }
    fn is_failed(&self) -> bool {
        false
    }
}

impl MicBackend for FakeMicBackend {
    fn list(&self) -> RtResult<Vec<DeviceInfo>> {
        Ok(vec![DeviceInfo {
            id: "fake".into(),
            name: "Fake microphone".into(),
            kind: DeviceKind::Input,
            is_default: true,
        }])
    }
    fn open(&self, _id: Option<&str>) -> RtResult<Box<dyn MicSource>> {
        Ok(Box::new(FakeMic {
            signal: self.signal.clone(),
            started: Instant::now(),
            produced: 0,
            rng: 0x1234_5678,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_specs() {
        assert_eq!(
            FakeSignal::parse("sine:1000").unwrap(),
            FakeSignal::Sine(1000.0)
        );
        assert_eq!(FakeSignal::parse("noise").unwrap(), FakeSignal::Noise);
        assert!(FakeSignal::parse("sine:abc").is_err());
        assert!(FakeSignal::parse("/definitely/not/here.wav").is_err());
    }

    #[test]
    fn produces_real_time_amounts() {
        let b = FakeMicBackend::new(FakeSignal::Sine(440.0));
        let mut m = b.open(None).unwrap();
        let mut v = Vec::new();
        let start = std::time::Instant::now();
        m.read(&mut v);
        std::thread::sleep(std::time::Duration::from_millis(100));
        m.read(&mut v);
        // Compare with the time that really passed: CI sleeps can overshoot a lot.
        let expected = start.elapsed().as_secs_f64() * 48_000.0;
        let got = v.len() as f64;
        assert!(
            got > expected * 0.5 && got < expected * 1.5 + 960.0,
            "{got} vs {expected}"
        );
        assert!(v.iter().any(|x| x.abs() > 0.2));
    }

    #[test]
    fn sweep_is_bounded() {
        let mut r = 0;
        for n in (0..400_000).step_by(37) {
            assert!(FakeSignal::Sweep.sample(n, &mut r).abs() <= 0.31);
        }
    }

    #[test]
    fn wav_roundtrip() {
        let dir = std::env::var("TMPDIR").unwrap_or_else(|_| ".".into());
        let path = format!("{dir}/kinora-voice-test.wav");
        let samples: Vec<i16> = (0..480).map(|i| (i * 20) as i16).collect();
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + 960u32).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&48_000u32.to_le_bytes());
        wav.extend_from_slice(&96_000u32.to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&960u32.to_le_bytes());
        for s in &samples {
            wav.extend_from_slice(&s.to_le_bytes());
        }
        std::fs::write(&path, wav).unwrap();
        let FakeSignal::Samples(v) = FakeSignal::parse(&path).unwrap() else {
            panic!()
        };
        assert_eq!(v.len(), 480);
        assert!((v[100] - 2000.0 / 32768.0).abs() < 1e-6);
        let _ = std::fs::remove_file(path);
    }
}
