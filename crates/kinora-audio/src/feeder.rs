//! Producer-side speed control: [`StretchFeeder`] = [`AudioProducer`] + [`TimeStretcher`].
//!
//! Feed it device-format chunks at *media* speed (already resampled/remapped, rate 1.0). It
//! time-stretches according to [`SharedAudioParams::rate`], tags every output chunk with its
//! media pts and effective rate (so the callback keeps the master clock in media time) and
//! queues it in the lock-free ring. All allocation happens here, on the feeder thread.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use kinora_core::{AudioChunk, Micros, SharedAudioParams};

use crate::engine::{AudioProducer, PushOutcome};
use crate::error::Result;
use crate::stretch::{MediaSpan, TimeStretcher};

/// Input pts further than this from the expected continuation restarts the media-time origin.
const DISCONTINUITY_US: Micros = 20_000;

/// Pitch-preserving speed control in front of an [`AudioProducer`].
#[derive(Debug)]
pub struct StretchFeeder {
    producer: AudioProducer,
    params: Arc<SharedAudioParams>,
    stretcher: TimeStretcher,
    pending: VecDeque<(AudioChunk, f64)>,
    /// pts of input frame 0 since the last reset.
    origin: Option<Micros>,
    in_frames: u64,
}

impl StretchFeeder {
    pub fn new(producer: AudioProducer, params: Arc<SharedAudioParams>) -> Self {
        let stretcher = TimeStretcher::new(producer.sample_rate(), producer.channels());
        Self {
            producer,
            params,
            stretcher,
            pending: VecDeque::new(),
            origin: None,
            in_frames: 0,
        }
    }

    pub fn producer(&self) -> &AudioProducer {
        &self.producer
    }
    pub fn sample_rate(&self) -> u32 {
        self.producer.sample_rate()
    }
    pub fn channels(&self) -> u16 {
        self.producer.channels()
    }
    pub fn is_failed(&self) -> bool {
        self.producer.is_failed()
    }
    /// Frames queued in the ring (output side).
    pub fn queued_frames(&self) -> usize {
        self.producer.queued_frames()
    }
    /// True when nothing is waiting anywhere in the feeder or the ring.
    pub fn is_idle(&self) -> bool {
        self.pending.is_empty() && self.producer.queued_frames() == 0
    }

    /// Queue a chunk of media-speed, device-format audio. Returns [`PushOutcome::WouldBlock`]
    /// (chunk untouched) while earlier output is still waiting for ring space; retry after a
    /// short sleep.
    pub fn push(&mut self, chunk: AudioChunk) -> Result<PushOutcome> {
        if !self.pump()? {
            return Ok(PushOutcome::WouldBlock(chunk));
        }
        // Validate the format before touching any state.
        if chunk.sample_rate != self.producer.sample_rate()
            || chunk.channels != self.producer.channels()
        {
            return self.producer.push(chunk);
        }
        let ch = usize::from(chunk.channels);
        if !chunk.samples.len().is_multiple_of(ch) {
            return self.producer.push(chunk);
        }
        let sr = f64::from(chunk.sample_rate);
        let frames = (chunk.samples.len() / ch) as u64;
        match self.origin {
            None => self.origin = Some(chunk.pts),
            Some(o) => {
                let expected = o + (self.in_frames as f64 * 1e6 / sr).round() as Micros;
                if (chunk.pts - expected).abs() > DISCONTINUITY_US {
                    self.drain_tail();
                    self.origin = Some(chunk.pts);
                }
            }
        }
        self.stretcher.set_rate(self.params.rate());
        let (span, samples) = if let Some(span) = self.stretcher.advance_bypass(frames) {
            // The callback already sanitizes PCM before running effects.
            (Some(span), chunk.samples)
        } else {
            let mut samples = Vec::new();
            let span = self.stretcher.process(&chunk.samples, &mut samples);
            (span, samples)
        };
        self.in_frames += frames;
        self.enqueue(span, samples);
        self.pump()?;
        Ok(PushOutcome::Pushed)
    }

    /// Try to move pending output into the ring. Returns `true` when nothing is left pending.
    pub fn pump(&mut self) -> Result<bool> {
        while let Some((chunk, rate)) = self.pending.pop_front() {
            match self.producer.push_at_rate(chunk, rate)? {
                PushOutcome::Pushed => {}
                PushOutcome::WouldBlock(chunk) => {
                    self.pending.push_front((chunk, rate));
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }

    /// End of stream: push the stretcher's remaining tail. Call [`Self::pump`] until it returns
    /// `true` afterwards.
    pub fn finish(&mut self) -> Result<bool> {
        self.drain_tail();
        self.origin = None;
        self.pump()
    }

    /// Seek / track switch: drop stretch state, pending output and the ring contents. The
    /// callback fades out, drops stale audio, resets the DSP tails and fades back in
    /// (about 8 ms each way), so this is click-free and works while paused.
    pub fn flush(&mut self) {
        self.producer.flush();
        self.pending.clear();
        self.stretcher.reset();
        self.origin = None;
        self.in_frames = 0;
    }

    fn drain_tail(&mut self) {
        let mut samples = Vec::new();
        let span = self.stretcher.finish(&mut samples);
        self.enqueue(span, samples);
        // The stretcher restarts at zero.
        self.in_frames = 0;
    }

    fn enqueue(&mut self, span: Option<MediaSpan>, samples: Vec<f32>) {
        let ch = usize::from(self.producer.channels());
        let out_frames = samples.len() / ch;
        let (Some(span), Some(origin)) = (span, self.origin) else {
            return;
        };
        if out_frames == 0 {
            return;
        }
        let sr = f64::from(self.producer.sample_rate());
        // `origin` is the pts of the stretcher's frame 0; after drain_tail the stretcher
        // restarted, so spans from here on are relative to the *current* origin.
        let rate = span.len() / out_frames as f64;
        let rate = if rate.is_finite() && rate > 0.0 {
            rate
        } else {
            1.0
        };
        let pts0 = origin.saturating_add((span.start * 1e6 / sr).round() as Micros);
        let cap = self.producer.capacity_frames();
        if out_frames <= cap {
            self.pending.push_back((
                AudioChunk {
                    pts: pts0,
                    sample_rate: self.producer.sample_rate(),
                    channels: self.producer.channels(),
                    samples,
                },
                rate,
            ));
        } else {
            for (i, piece) in samples.chunks(cap * ch).enumerate() {
                let pts =
                    pts0.saturating_add(((i * cap) as f64 * rate * 1e6 / sr).round() as Micros);
                self.pending.push_back((
                    AudioChunk {
                        pts,
                        sample_rate: self.producer.sample_rate(),
                        channels: self.producer.channels(),
                        samples: piece.to_vec(),
                    },
                    rate,
                ));
            }
        }
    }

    /// Queued output (ring) as a duration.
    pub fn queued_duration(&self) -> Duration {
        self.producer.queued_duration()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::DspControls;
    use crate::engine::{EngineHandle, OutputEngine, engine_pair};
    use kinora_core::MasterClock;

    const SR: u32 = 48_000;
    const LEN_S: f64 = 20.0;

    struct Rig {
        feeder: StretchFeeder,
        eng: OutputEngine,
        handle: EngineHandle,
        clock: Arc<MasterClock>,
        params: Arc<SharedAudioParams>,
    }

    fn rig(ch: u16) -> Rig {
        let params = SharedAudioParams::new();
        let clock = Arc::new(MasterClock::new());
        let (prod, eng, shared) = engine_pair(
            SR,
            ch,
            250,
            Arc::clone(&params),
            Arc::clone(&clock),
            DspControls::new(),
        )
        .unwrap();
        Rig {
            feeder: StretchFeeder::new(prod, Arc::clone(&params)),
            eng,
            handle: EngineHandle::new(shared),
            clock,
            params,
        }
    }

    /// Signal whose value encodes media time: a slow ramp (0..0.6 over `LEN_S`) plus a 300 Hz
    /// tone so WSOLA has something to correlate.
    fn media_chunk(start_frame: usize, frames: usize, ch: u16) -> AudioChunk {
        let mut samples = Vec::with_capacity(frames * usize::from(ch));
        for i in start_frame..start_frame + frames {
            let t = i as f64 / f64::from(SR);
            let v = (t / LEN_S) * 0.6 + 0.2 * (std::f64::consts::TAU * 300.0 * t).sin();
            for _ in 0..ch {
                samples.push(v as f32);
            }
        }
        AudioChunk {
            pts: (start_frame as i64) * 1_000_000 / i64::from(SR),
            sample_rate: SR,
            channels: ch,
            samples,
        }
    }

    fn top_up(r: &mut Rig, next_in: &mut usize, ch: u16) {
        loop {
            if !r.feeder.pump().unwrap() || r.feeder.queued_frames() > SR as usize / 10 {
                break;
            }
            match r.feeder.push(media_chunk(*next_in, 960, ch)).unwrap() {
                PushOutcome::Pushed => *next_in += 960,
                PushOutcome::WouldBlock(_) => break,
            }
        }
    }

    #[test]
    fn clock_tracks_media_time_at_constant_rates() {
        for &rate in &[0.5, 1.0, 1.5, 2.0] {
            let mut r = rig(2);
            r.params.set_rate(rate);
            let mut next_in = 0;
            let mut out = vec![0.0f32; 2 * 480];
            let mut checked = 0;
            for k in 1..=600u32 {
                top_up(&mut r, &mut next_in, 2);
                r.eng.render(&mut out, Duration::ZERO);
                if k > 40 {
                    // The clock holds the media time of the first sample of this callback.
                    let expect_us = f64::from(k - 1) * 480.0 * rate / f64::from(SR) * 1e6;
                    let clock = r.clock.now() as f64;
                    assert!(
                        (clock - expect_us).abs() < 1_000.0,
                        "rate {rate} cb {k}: clock {clock} expected {expect_us}"
                    );
                    checked += 1;
                }
            }
            assert!(checked > 500);
            assert_eq!(r.handle.underruns(), 0, "rate {rate}");
        }
    }

    #[test]
    fn clock_matches_signal_content_through_rate_changes() {
        // The ramp value of the audio being played must agree with the clock (A/V sync) even
        // while the speed changes live.
        let mut r = rig(1);
        let mut worst = 0.0f64;
        let mut next_in = 0usize;
        let mut out = vec![0.0f32; 480];
        let plan = [(0.0, 1.0), (1.5, 2.0), (3.0, 0.5), (6.0, 1.5), (8.0, 1.0)];
        let mut t = 0.0;
        let mut idx = 0;
        let mut checks = 0;
        while t < 10.0 {
            if idx < plan.len() && t >= plan[idx].0 {
                r.params.set_rate(plan[idx].1);
                idx += 1;
            }
            top_up(&mut r, &mut next_in, 1);
            r.eng.render(&mut out, Duration::ZERO);
            t += 480.0 / f64::from(SR);
            if t > 1.0 {
                // Mean over the callback removes the 300 Hz tone (3 whole periods per 480).
                let mean: f64 = out.iter().map(|x| f64::from(*x)).sum::<f64>() / 480.0;
                let content_us = mean / 0.6 * LEN_S * 1e6;
                let clock_mid =
                    r.clock.now() as f64 + 240.0 / f64::from(SR) * 1e6 * r.params.rate();
                worst = worst.max((content_us - clock_mid).abs());
                checks += 1;
            }
        }
        assert!(checks > 300);
        // Content is within the search tolerance (8 ms) plus ramp/rounding slack; no drift.
        assert!(worst < 30_000.0, "worst clock/content mismatch {worst} us");
    }

    #[test]
    fn flush_resets_everything_and_fades_in() {
        let mut r = rig(2);
        r.params.set_rate(2.0);
        for k in 0..10 {
            let _ = r.feeder.push(media_chunk(k * 960, 960, 2)).unwrap();
        }
        let mut out = vec![0.0f32; 2 * 480];
        r.eng.render(&mut out, Duration::ZERO);
        r.feeder.flush();
        assert!(r.feeder.pump().unwrap());
        for k in 0..30 {
            let mut c = media_chunk(k * 960, 960, 2);
            c.pts += 7_000_000;
            c.samples.iter_mut().for_each(|s| *s = 0.25);
            let _ = r.feeder.push(c).unwrap();
        }
        let mut first_new = None;
        let mut prev = out[2 * 479];
        let mut max_step = 0.0f32;
        for cb in 0..10 {
            r.eng.render(&mut out, Duration::ZERO);
            for f in out.chunks(2) {
                max_step = max_step.max((f[0] - prev).abs());
                prev = f[0];
                if first_new.is_none() && f[0] > 0.0 && cb > 0 {
                    first_new = Some(f[0]);
                }
            }
        }
        let v = first_new.expect("new audio plays");
        assert!(v < 0.05, "starts from near silence: {v}");
        assert!(max_step < 0.05, "smooth transitions, step {max_step}");
        assert!(
            r.clock.now() >= 7_000_000,
            "clock re-anchored: {}",
            r.clock.now()
        );
    }

    #[test]
    fn audio_delay_shifts_clock_live() {
        let mut r = rig(2);
        r.feeder.push(media_chunk(0, 4800, 2)).unwrap();
        let mut out = vec![0.0f32; 2 * 480];
        r.eng.render(&mut out, Duration::ZERO);
        let base = r.clock.now();
        r.params.set_audio_delay_us(250_000);
        r.eng.render(&mut out, Duration::ZERO);
        // 10 ms of media passed between the two callbacks.
        assert!((r.clock.now() - base - 260_000).abs() <= 1);
        r.params.set_audio_delay_us(-1_000_000);
        r.eng.render(&mut out, Duration::ZERO);
        assert!((r.clock.now() - (base + 20_000 - 1_000_000)).abs() <= 1);
        r.params.set_audio_delay_us(99_000_000);
        assert_eq!(r.params.audio_delay_us(), 10_000_000);
    }

    #[test]
    fn pts_discontinuity_restarts_origin() {
        let mut r = rig(1);
        r.feeder.push(media_chunk(0, 960, 1)).unwrap();
        let mut c = media_chunk(0, 960, 1);
        c.pts = 30_000_000;
        r.feeder.push(c).unwrap();
        let mut out = vec![0.0f32; 480];
        for _ in 0..3 {
            r.eng.render(&mut out, Duration::ZERO);
        }
        assert_eq!(r.clock.now(), 30_000_000);
    }
}
