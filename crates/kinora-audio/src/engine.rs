//! Device-independent audio engine: the lock-free ring between the decoder and the output
//! callback, plus the realtime render function. Everything here is testable without hardware.
//!
//! Data flow:
//!
//! ```text
//! decode thread                         audio callback (realtime)
//! AudioProducer::push --samples ring--> OutputEngine::render
//!                     --marker ring---> (pts of the chunk at the ring head -> MasterClock)
//! ```
//!
//! Each pushed chunk is described by a small [`Marker`] (frame count, pts, flush epoch) sent
//! through a second SPSC ring *before* its samples. The callback walks the markers in lock-step
//! with the samples it consumes, so it always knows the pts of the sample it is playing.
//!
//! Flush (seek) is a single atomic epoch increment. The callback notices it, fades the output
//! to silence, discards every sample/marker belonging to an older epoch and fades back in
//! once data of the new epoch arrives. Nothing blocks, and the producer never has to wait.
//!
//! Pause is a fade to silence inside the (still running) callback, so pause/resume/flush are all
//! click-free and flush also works while paused.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering};
use std::time::Duration;

use cpal::{FromSample, Sample};
use kinora_core::{AudioChunk, MasterClock, Micros, SharedAudioParams};
use ringbuf::traits::{Consumer, Observer, Producer, Split};
use ringbuf::{HeapCons, HeapProd, HeapRb};

use crate::dsp::{DspChain, DspControls};
use crate::error::{AudioError, Result};

/// Ring capacity used by default (milliseconds of audio).
pub const DEFAULT_BUFFER_MS: u32 = 250;
/// Capacity of the aux voice ring (milliseconds of audio).
pub const AUX_BUFFER_MS: u32 = 200;
/// Capacity of the render-tap ring (milliseconds of mono audio).
pub const TAP_BUFFER_MS: u32 = 400;
/// Above this level the voice+movie sum is soft-limited instead of hard-clipped.
const LIMIT_KNEE: f32 = 0.8;
const MARKER_CAPACITY: usize = 1024;
const BLOCK_FRAMES: usize = 1024;
/// Volume/mute gain ramp.
const VOLUME_RAMP_S: f32 = 0.010;
/// Pause/flush fade ramp.
const GATE_RAMP_S: f32 = 0.008;

#[derive(Debug, Clone, Copy)]
struct Marker {
    frames: u32,
    epoch: u32,
    pts: Micros,
    rate: f64,
}

/// State shared between control thread, producer and callback. All lock-free.
#[derive(Debug, Default)]
pub struct Shared {
    paused: AtomicBool,
    pub(crate) pause_silent: AtomicBool,
    epoch: AtomicU32,
    failed: AtomicBool,
    underruns: AtomicU64,
    latency_us: AtomicI64,
    played_frames: AtomicU64,
    /// Voice is attached: the callback keeps running (and mixing the aux input) while the movie
    /// is paused, and the output must not be suspended.
    voice_active: AtomicBool,
    /// Write the final device mix (mono) to the render tap. Off unless an echo canceller needs it.
    tap_enabled: AtomicBool,
    aux_underruns: AtomicU64,
    tap_overruns: AtomicU64,
}

impl Shared {
    pub(crate) fn set_failed(&self) {
        self.failed.store(true, Ordering::Release);
    }
}

/// Result of [`AudioProducer::push`].
#[derive(Debug)]
pub enum PushOutcome {
    /// The whole chunk was queued.
    Pushed,
    /// Not enough room right now; the chunk is handed back untouched so the caller can retry
    /// after a short sleep (about one callback period is plenty).
    WouldBlock(AudioChunk),
}

impl PushOutcome {
    pub fn is_pushed(&self) -> bool {
        matches!(self, Self::Pushed)
    }
}

/// Producer half: lives on the audio decode thread.
pub struct AudioProducer {
    samples: HeapProd<f32>,
    markers: HeapProd<Marker>,
    shared: Arc<Shared>,
    sample_rate: u32,
    channels: u16,
    capacity: usize,
}

impl std::fmt::Debug for AudioProducer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AudioProducer")
            .field("sample_rate", &self.sample_rate)
            .field("channels", &self.channels)
            .field("capacity", &self.capacity)
            .finish_non_exhaustive()
    }
}

impl AudioProducer {
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }
    pub fn channels(&self) -> u16 {
        self.channels
    }
    /// Ring capacity in frames.
    pub fn capacity_frames(&self) -> usize {
        self.capacity / usize::from(self.channels)
    }
    /// Frames currently queued (includes audio already scheduled for discard after a flush).
    pub fn queued_frames(&self) -> usize {
        self.samples.occupied_len() / usize::from(self.channels)
    }
    /// Frames of free space.
    pub fn free_frames(&self) -> usize {
        self.samples.vacant_len() / usize::from(self.channels)
    }
    /// Queued audio as a duration.
    pub fn queued_duration(&self) -> Duration {
        Duration::from_secs_f64(self.queued_frames() as f64 / f64::from(self.sample_rate))
    }

    /// Queue a chunk (all-or-nothing). Returns `WouldBlock(chunk)` if the ring is too full.
    ///
    /// Errors if the chunk's rate/channels differ from the device format (resample first, see
    /// [`crate::Resampler`] and [`crate::remap_channels`]) or if it can never fit.
    pub fn push(&mut self, chunk: AudioChunk) -> Result<PushOutcome> {
        self.push_at_rate(chunk, 1.0)
    }

    /// Queue device-format samples already converted to `rate` media seconds per output second.
    pub fn push_at_rate(&mut self, chunk: AudioChunk, rate: f64) -> Result<PushOutcome> {
        if !rate.is_finite() || rate <= 0.0 {
            return Err(AudioError::InvalidArgument(
                "playback rate must be finite and positive",
            ));
        }
        if chunk.sample_rate != self.sample_rate || chunk.channels != self.channels {
            return Err(AudioError::FormatMismatch {
                rate: self.sample_rate,
                channels: self.channels,
                got_rate: chunk.sample_rate,
                got_channels: chunk.channels,
            });
        }
        let ch = usize::from(self.channels);
        let len = chunk.samples.len();
        if len == 0 {
            return Ok(PushOutcome::Pushed);
        }
        if !len.is_multiple_of(ch) {
            return Err(AudioError::PartialFrame {
                samples: len,
                channels: self.channels,
            });
        }
        if len > self.capacity {
            return Err(AudioError::ChunkTooLarge {
                samples: len,
                capacity: self.capacity,
            });
        }
        if self.samples.vacant_len() < len || self.markers.vacant_len() == 0 {
            return Ok(PushOutcome::WouldBlock(chunk));
        }
        let marker = Marker {
            frames: (len / ch) as u32,
            epoch: self.shared.epoch.load(Ordering::Acquire),
            pts: chunk.pts,
            rate,
        };
        // Marker first: the consumer may then see a marker whose samples are still arriving,
        // but never samples without a marker.
        let _ = self.markers.try_push(marker);
        let n = self.samples.push_slice(&chunk.samples);
        debug_assert_eq!(n, len);
        Ok(PushOutcome::Pushed)
    }

    /// Discard everything queued so far (seek). See module docs.
    pub fn flush(&self) {
        self.shared.epoch.fetch_add(1, Ordering::AcqRel);
    }

    /// True if the output device reported a fatal stream error.
    pub fn is_failed(&self) -> bool {
        self.shared.failed.load(Ordering::Acquire)
    }
}

/// Consumer half: owned by the cpal callback.
pub struct OutputEngine {
    samples: HeapCons<f32>,
    markers: HeapCons<Marker>,
    shared: Arc<Shared>,
    params: Arc<SharedAudioParams>,
    clock: Arc<MasterClock>,
    controls: Arc<DspControls>,
    dsp: DspChain,
    scratch: Vec<f32>,
    sample_rate: u32,
    channels: usize,
    vol: f32,
    gate: f32,
    vol_step: f32,
    gate_step: f32,
    epoch_seen: u32,
    discard_frames: u64,
    chunk_remaining: u64,
    chunk_pts0: Micros,
    chunk_off: u64,
    chunk_rate: f64,
    aux: HeapCons<f32>,
    aux_buf: Vec<f32>,
    aux_primed: bool,
    tap: HeapProd<f32>,
    tap_buf: Vec<f32>,
}

impl std::fmt::Debug for OutputEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OutputEngine")
            .field("sample_rate", &self.sample_rate)
            .field("channels", &self.channels)
            .finish_non_exhaustive()
    }
}

/// Create a connected producer/engine pair for a given output format.
pub fn engine_pair(
    sample_rate: u32,
    channels: u16,
    buffer_ms: u32,
    params: Arc<SharedAudioParams>,
    clock: Arc<MasterClock>,
    controls: Arc<DspControls>,
) -> Result<(AudioProducer, OutputEngine, Arc<Shared>)> {
    let (producer, engine, shared, _voice) =
        engine_pair_voice(sample_rate, channels, buffer_ms, params, clock, controls)?;
    Ok((producer, engine, shared))
}

/// Like [`engine_pair`], additionally returning the [`VoiceIo`] ends (aux voice input and render
/// tap) of the same engine.
pub fn engine_pair_voice(
    sample_rate: u32,
    channels: u16,
    buffer_ms: u32,
    params: Arc<SharedAudioParams>,
    clock: Arc<MasterClock>,
    controls: Arc<DspControls>,
) -> Result<(AudioProducer, OutputEngine, Arc<Shared>, VoiceIo)> {
    if sample_rate == 0 || channels == 0 {
        return Err(AudioError::InvalidArgument(
            "sample rate and channels must be non-zero",
        ));
    }
    let ch = usize::from(channels);
    let frames = (u64::from(sample_rate) * u64::from(buffer_ms.max(10)) / 1000) as usize;
    let capacity = frames.max(BLOCK_FRAMES) * ch;
    let (sp, sc) = HeapRb::<f32>::new(capacity).split();
    let (mp, mc) = HeapRb::<Marker>::new(MARKER_CAPACITY).split();
    let shared = Arc::new(Shared::default());
    let aux_frames = (u64::from(sample_rate) * u64::from(AUX_BUFFER_MS) / 1000) as usize;
    let (auxp, auxc) = HeapRb::<f32>::new(aux_frames.max(BLOCK_FRAMES) * ch).split();
    let tap_frames = (u64::from(sample_rate) * u64::from(TAP_BUFFER_MS) / 1000) as usize;
    let (tapp, tapc) = HeapRb::<f32>::new(tap_frames.max(BLOCK_FRAMES)).split();
    let sr = sample_rate as f32;
    let vol = if params.muted() { 0.0 } else { params.volume() };
    let engine = OutputEngine {
        samples: sc,
        markers: mc,
        shared: Arc::clone(&shared),
        params,
        clock,
        controls,
        dsp: DspChain::new(sample_rate, channels),
        scratch: vec![0.0; BLOCK_FRAMES * ch],
        sample_rate,
        channels: ch,
        vol,
        gate: 0.0,
        vol_step: 1.0 / (VOLUME_RAMP_S * sr),
        gate_step: 1.0 / (GATE_RAMP_S * sr),
        epoch_seen: 0,
        discard_frames: 0,
        chunk_remaining: 0,
        chunk_pts0: 0,
        chunk_off: 0,
        chunk_rate: 1.0,
        aux: auxc,
        aux_buf: vec![0.0; BLOCK_FRAMES * ch],
        aux_primed: false,
        tap: tapp,
        tap_buf: vec![0.0; BLOCK_FRAMES],
    };
    let voice = VoiceIo {
        aux: AuxProducer {
            prod: auxp,
            channels: ch,
            sample_rate,
        },
        tap: RenderTap {
            cons: tapc,
            sample_rate,
        },
    };
    let producer = AudioProducer {
        samples: sp,
        markers: mp,
        shared: Arc::clone(&shared),
        sample_rate,
        channels,
        capacity,
    };
    Ok((producer, engine, shared, voice))
}

impl OutputEngine {
    /// Fill one device buffer. **Realtime-safe**: no allocation, locks, logging or syscalls.
    ///
    /// `latency` is the time until the first sample written now is audible
    /// (`OutputCallbackInfo` playback - callback timestamps).
    pub fn render<T: Sample + FromSample<f32>>(&mut self, out: &mut [T], latency: Duration) {
        let ch = self.channels;
        let epoch = self.shared.epoch.load(Ordering::Acquire);
        let mut flushing = epoch != self.epoch_seen;
        let paused = self.shared.paused.load(Ordering::Relaxed);
        if paused && self.gate <= 0.0 {
            if flushing {
                self.complete_flush(epoch);
            } else {
                self.discard_stale();
            }
            self.shared.pause_silent.store(true, Ordering::Release);
            self.render_aux_only(out);
            return;
        }
        self.shared.pause_silent.store(false, Ordering::Relaxed);
        let gate_target = if paused || flushing { 0.0 } else { 1.0 };
        let vol_target = {
            let v = self.params.volume();
            if self.params.muted() || !v.is_finite() {
                0.0
            } else {
                v.clamp(0.0, 2.0)
            }
        };
        let latency_us = latency.as_micros() as Micros;
        self.shared.latency_us.store(latency_us, Ordering::Relaxed);

        let mut clock_set = false;
        let mut done_frames: u64 = 0;
        for block in out.chunks_mut(BLOCK_FRAMES * ch) {
            let frames = block.len() / ch;
            let n = frames * ch;
            for o in &mut block[n..] {
                *o = T::from_sample(0.0);
            }
            let block = &mut block[..n];

            let silent = self.gate <= 0.0 && gate_target <= 0.0;
            if silent {
                self.discard_stale();
                self.scratch[..n].fill(0.0);
                self.finish_block(block, frames);
            } else {
                let (got, first_pts) = self.fill(frames);
                if got < frames {
                    self.scratch[got * ch..n].fill(0.0);
                    if gate_target > 0.0 && self.discard_frames == 0 {
                        self.shared.underruns.fetch_add(1, Ordering::Relaxed);
                    }
                }
                for s in &mut self.scratch[..got * ch] {
                    if !s.is_finite() {
                        *s = 0.0;
                    }
                }
                self.dsp.process(&mut self.scratch[..n], &self.controls);
                self.apply_gain(n, vol_target, gate_target);
                self.finish_block(block, frames);
                if let Some((pts, rate)) = first_pts
                    && !clock_set
                    && gate_target > 0.0
                    && self.shared.epoch.load(Ordering::Acquire) == epoch
                    && !self.shared.paused.load(Ordering::Acquire)
                {
                    let offset_us = done_frames as f64 * 1_000_000.0 / f64::from(self.sample_rate);
                    // Positive audio delay: the clock leads the audio, so video is shown earlier.
                    let delay = self.params.audio_delay_us();
                    self.clock.set(
                        pts.saturating_sub(((offset_us + latency_us as f64) * rate) as Micros)
                            .saturating_add(delay),
                    );
                    clock_set = true;
                }
                self.shared
                    .played_frames
                    .fetch_add(got as u64, Ordering::Relaxed);
            }
            done_frames += frames as u64;

            if flushing && self.gate <= 0.0 {
                self.complete_flush(epoch);
                flushing = false;
            }
        }
    }

    /// Movie volume/mute and fade gate, applied in place on `scratch[..n]`.
    fn apply_gain(&mut self, n: usize, vol_target: f32, gate_target: f32) {
        let ch = self.channels;
        let settled = self.vol == vol_target && self.gate == gate_target;
        if settled {
            let g = self.vol * self.gate;
            if g != 1.0 {
                for s in &mut self.scratch[..n] {
                    *s *= g;
                }
            }
            return;
        }
        let (vs, gs) = (self.vol_step, self.gate_step);
        for sf in self.scratch[..n].chunks_exact_mut(ch) {
            let g = self.vol * self.gate;
            for s in sf {
                *s *= g;
            }
            self.vol += (vol_target - self.vol).clamp(-vs, vs);
            self.gate += (gate_target - self.gate).clamp(-gs, gs);
        }
    }

    /// Pop up to `frames` frames of the aux voice input into `aux_buf` (zero-padded). Returns
    /// true when any voice audio was available.
    fn take_aux(&mut self, frames: usize) -> bool {
        let ch = self.channels;
        let n = frames * ch;
        let avail = self.aux.occupied_len() / ch * ch;
        let take = avail.min(n);
        if take > 0 {
            self.aux.pop_slice(&mut self.aux_buf[..take]);
            self.aux_primed = true;
            self.aux_buf[take..n].fill(0.0);
        }
        if take < n && self.aux_primed && self.shared.voice_active.load(Ordering::Relaxed) {
            self.shared.aux_underruns.fetch_add(1, Ordering::Relaxed);
        }
        take > 0
    }

    /// Mix the aux voice input into `scratch` (the movie, already gained), write the render tap
    /// and convert to the device sample type.
    fn finish_block<T: Sample + FromSample<f32>>(&mut self, block: &mut [T], frames: usize) {
        let ch = self.channels;
        let n = frames * ch;
        if self.take_aux(frames) {
            for (s, a) in self.scratch[..n].iter_mut().zip(&self.aux_buf[..n]) {
                *s = soft_limit(*s + *a);
            }
        }
        if self.shared.tap_enabled.load(Ordering::Relaxed) {
            let inv = 1.0 / ch as f32;
            for (t, f) in self.tap_buf[..frames]
                .iter_mut()
                .zip(self.scratch[..n].chunks_exact(ch))
            {
                *t = f.iter().sum::<f32>() * inv;
            }
            let pushed = self.tap.push_slice(&self.tap_buf[..frames]);
            if pushed < frames {
                self.shared.tap_overruns.fetch_add(1, Ordering::Relaxed);
            }
        }
        for (o, s) in block.iter_mut().zip(&self.scratch[..n]) {
            *o = T::from_sample(s.clamp(-1.0, 1.0));
        }
    }

    /// Movie paused or silent: output only the voice aux input (and feed the tap).
    fn render_aux_only<T: Sample + FromSample<f32>>(&mut self, out: &mut [T]) {
        let ch = self.channels;
        for block in out.chunks_mut(BLOCK_FRAMES * ch) {
            let frames = block.len() / ch;
            let n = frames * ch;
            for o in &mut block[n..] {
                *o = T::from_sample(0.0);
            }
            self.scratch[..n].fill(0.0);
            self.finish_block(&mut block[..n], frames);
        }
    }

    /// Pop up to `frames` frames into `scratch`, tracking chunk pts. Returns frames written and
    /// the pts of the first one.
    fn fill(&mut self, frames: usize) -> (usize, Option<(Micros, f64)>) {
        let ch = self.channels;
        let mut got = 0usize;
        let mut first = None;
        while got < frames {
            self.discard_stale();
            if self.discard_frames > 0 {
                break;
            }
            if self.chunk_remaining == 0 {
                let Some(m) = self.markers.try_peek().copied() else {
                    break;
                };
                if m.epoch != self.epoch_seen {
                    break; // belongs to a flush we have not completed yet
                }
                let _ = self.markers.try_pop();
                self.chunk_remaining = u64::from(m.frames);
                self.chunk_pts0 = m.pts;
                self.chunk_rate = m.rate;
                self.chunk_off = 0;
                continue;
            }
            let avail = (self.samples.occupied_len() / ch) as u64;
            let take = ((frames - got) as u64).min(avail).min(self.chunk_remaining) as usize;
            if take == 0 {
                break;
            }
            self.samples
                .pop_slice(&mut self.scratch[got * ch..(got + take) * ch]);
            if first.is_none() {
                let elapsed = self.chunk_off as f64
                    * (1_000_000.0 * self.chunk_rate / f64::from(self.sample_rate));
                first = Some((
                    self.chunk_pts0.saturating_add(elapsed.round() as Micros),
                    self.chunk_rate,
                ));
            }
            self.chunk_off += take as u64;
            self.chunk_remaining -= take as u64;
            got += take;
        }
        (got, first)
    }

    fn discard_stale(&mut self) {
        if self.chunk_remaining == 0 {
            while let Some(marker) = self.markers.try_peek().copied()
                && (marker.epoch.wrapping_sub(self.epoch_seen) as i32) < 0
            {
                let _ = self.markers.try_pop();
                self.discard_frames += u64::from(marker.frames);
            }
        }
        if self.discard_frames == 0 {
            return;
        }
        let avail = (self.samples.occupied_len() / self.channels) as u64;
        let discarded = avail.min(self.discard_frames);
        self.samples.skip(discarded as usize * self.channels);
        self.discard_frames -= discarded;
    }

    fn complete_flush(&mut self, epoch: u32) {
        self.epoch_seen = epoch;
        self.discard_frames += self.chunk_remaining;
        self.chunk_remaining = 0;
        self.discard_stale();
        self.dsp.reset();
    }
}

/// Gentle limiter for the voice+movie sum: identity below the knee, `tanh` shoulder above.
fn soft_limit(x: f32) -> f32 {
    let a = x.abs();
    if a <= LIMIT_KNEE {
        x
    } else {
        let room = 1.0 - LIMIT_KNEE;
        x.signum() * (LIMIT_KNEE + room * ((a - LIMIT_KNEE) / room).tanh())
    }
}

/// The voice-side ends of an output engine: where the voice mixer writes and where the echo
/// canceller reads the reference.
#[derive(Debug)]
pub struct VoiceIo {
    pub aux: AuxProducer,
    pub tap: RenderTap,
}

/// Producer for the aux voice input: interleaved device-format samples that the output callback
/// mixes with the movie. Sits next to (not inside) the movie's 250 ms ring, so voice keeps its
/// own small buffer and latency.
pub struct AuxProducer {
    prod: HeapProd<f32>,
    channels: usize,
    sample_rate: u32,
}

impl std::fmt::Debug for AuxProducer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuxProducer")
            .field("sample_rate", &self.sample_rate)
            .field("channels", &self.channels)
            .finish_non_exhaustive()
    }
}

impl AuxProducer {
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }
    pub fn channels(&self) -> u16 {
        self.channels as u16
    }
    /// Frames queued but not yet played.
    pub fn queued_frames(&self) -> usize {
        self.prod.occupied_len() / self.channels
    }
    pub fn free_frames(&self) -> usize {
        self.prod.vacant_len() / self.channels
    }
    /// Queue whole interleaved frames; returns the number of frames accepted (excess dropped).
    pub fn push(&mut self, samples: &[f32]) -> usize {
        let frames = (samples.len() / self.channels).min(self.free_frames());
        self.prod.push_slice(&samples[..frames * self.channels]);
        frames
    }
}

/// Consumer of the render tap: the final device mix, downmixed to mono, at the device rate.
pub struct RenderTap {
    cons: HeapCons<f32>,
    sample_rate: u32,
}

impl std::fmt::Debug for RenderTap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RenderTap")
            .field("sample_rate", &self.sample_rate)
            .finish_non_exhaustive()
    }
}

impl RenderTap {
    /// Device sample rate of the tapped samples.
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }
    pub fn available(&self) -> usize {
        self.cons.occupied_len()
    }
    /// Move everything available into `out` (appending). Returns the number of samples.
    pub fn drain_into(&mut self, out: &mut Vec<f32>) -> usize {
        let n = self.cons.occupied_len();
        let start = out.len();
        out.resize(start + n, 0.0);
        let got = self.cons.pop_slice(&mut out[start..]);
        out.truncate(start + got);
        got
    }
    /// Drop everything queued.
    pub fn clear(&mut self) {
        self.cons.clear();
    }
}

/// Control-side handle to the engine's shared state (pause, stats). Cheap to clone.
#[derive(Debug, Clone)]
pub struct EngineHandle {
    pub(crate) shared: Arc<Shared>,
}

impl EngineHandle {
    pub(crate) fn new(shared: Arc<Shared>) -> Self {
        Self { shared }
    }
    /// Wrap the [`Shared`] of an [`engine_pair_voice`] engine that is driven without a device
    /// (simulated outputs in tests).
    pub fn new_for_tests(shared: Arc<Shared>) -> Self {
        Self { shared }
    }
    pub fn set_paused(&self, paused: bool) {
        self.shared.paused.store(paused, Ordering::Release);
    }
    pub fn is_paused(&self) -> bool {
        self.shared.paused.load(Ordering::Acquire)
    }
    pub fn flush(&self) {
        self.shared.epoch.fetch_add(1, Ordering::AcqRel);
    }
    pub fn underruns(&self) -> u64 {
        self.shared.underruns.load(Ordering::Relaxed)
    }
    pub fn played_frames(&self) -> u64 {
        self.shared.played_frames.load(Ordering::Relaxed)
    }
    /// Last reported output latency (callback -> audible).
    pub fn latency(&self) -> Duration {
        Duration::from_micros(self.shared.latency_us.load(Ordering::Relaxed).max(0) as u64)
    }
    pub fn is_failed(&self) -> bool {
        self.shared.failed.load(Ordering::Acquire)
    }
    /// Tell the engine that voice is attached: the movie being paused no longer silences the
    /// callback, and [`crate::AudioOutput::suspend_if_silent`] keeps the stream running.
    pub fn set_voice_active(&self, active: bool) {
        self.shared.voice_active.store(active, Ordering::Release);
    }
    pub fn voice_active(&self) -> bool {
        self.shared.voice_active.load(Ordering::Acquire)
    }
    /// Enable the render tap (final-mix reference for echo cancellation). Costs a little in the
    /// callback, so leave it off while the microphone is off.
    pub fn set_render_tap(&self, enabled: bool) {
        self.shared.tap_enabled.store(enabled, Ordering::Release);
    }
    /// Whether the output callback is filling the echo-cancellation reference tap.
    pub fn render_tap_enabled(&self) -> bool {
        self.shared.tap_enabled.load(Ordering::Acquire)
    }
    /// Callbacks where the aux voice ring ran dry after voice had started playing.
    pub fn aux_underruns(&self) -> u64 {
        self.shared.aux_underruns.load(Ordering::Relaxed)
    }
    /// Callbacks where the render-tap ring was full (the reader fell behind).
    pub fn tap_overruns(&self) -> u64 {
        self.shared.tap_overruns.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: u32 = 48_000;

    struct Rig {
        prod: AudioProducer,
        eng: OutputEngine,
        handle: EngineHandle,
        clock: Arc<MasterClock>,
        params: Arc<SharedAudioParams>,
        controls: Arc<DspControls>,
    }

    fn rig(channels: u16, buffer_ms: u32) -> Rig {
        let params = SharedAudioParams::new();
        let clock = Arc::new(MasterClock::new());
        let controls = DspControls::new();
        let (prod, eng, shared) = engine_pair(
            SR,
            channels,
            buffer_ms,
            Arc::clone(&params),
            Arc::clone(&clock),
            Arc::clone(&controls),
        )
        .unwrap();
        Rig {
            prod,
            eng,
            handle: EngineHandle::new(shared),
            clock,
            params,
            controls,
        }
    }

    fn chunk(pts: Micros, value: f32, frames: usize, ch: u16) -> AudioChunk {
        AudioChunk {
            pts,
            sample_rate: SR,
            channels: ch,
            samples: vec![value; frames * usize::from(ch)],
        }
    }

    fn render(r: &mut Rig, frames: usize, ch: usize, latency: Duration) -> Vec<f32> {
        let mut out = vec![0.0f32; frames * ch];
        r.eng.render(&mut out, latency);
        out
    }

    #[test]
    fn plays_pushed_audio_after_fade_in() {
        let mut r = rig(2, 250);
        assert!(r.prod.push(chunk(0, 0.5, 4800, 2)).unwrap().is_pushed());
        let out = render(&mut r, 4800, 2, Duration::ZERO);
        assert_eq!(out[0], 0.0, "starts from silence (fade-in)");
        assert!(out[2 * 2000] > 0.499 && out[2 * 2000] < 0.501);
        assert!(out.iter().all(|x| (0.0..=0.5001).contains(x)));
        // Monotonic fade-in without jumps.
        let mut prev = 0.0;
        for f in out.chunks(2).take(400) {
            assert!(f[0] >= prev && f[0] - prev < 0.01);
            prev = f[0];
        }
        assert_eq!(r.handle.played_frames(), 4800);
    }

    #[test]
    fn push_blocks_when_full_and_returns_chunk() {
        let mut r = rig(2, 100); // 4800 frames
        let cap = r.prod.capacity_frames();
        assert_eq!(cap, 4800);
        assert!(r.prod.push(chunk(0, 0.1, 3000, 2)).unwrap().is_pushed());
        match r.prod.push(chunk(1, 0.1, 3000, 2)).unwrap() {
            PushOutcome::WouldBlock(c) => assert_eq!(c.samples.len(), 6000),
            PushOutcome::Pushed => panic!("should block"),
        }
        assert_eq!(r.prod.queued_frames(), 3000);
        let _ = render(&mut r, 2048, 2, Duration::ZERO);
        assert!(r.prod.push(chunk(1, 0.1, 3000, 2)).unwrap().is_pushed());
    }

    #[test]
    fn push_validates_format() {
        let mut r = rig(2, 100);
        let mut c = chunk(0, 0.0, 10, 2);
        c.sample_rate = 44_100;
        assert!(matches!(
            r.prod.push(c),
            Err(AudioError::FormatMismatch { .. })
        ));
        let mut c = chunk(0, 0.0, 10, 2);
        c.samples.push(0.0);
        assert!(matches!(
            r.prod.push(c),
            Err(AudioError::PartialFrame { .. })
        ));
        assert!(matches!(
            r.prod.push(chunk(0, 0.0, 100_000, 2)),
            Err(AudioError::ChunkTooLarge { .. })
        ));
    }

    #[test]
    fn clock_follows_pts_and_latency() {
        let mut r = rig(2, 250);
        r.prod.push(chunk(1_000_000, 0.3, 2400, 2)).unwrap();
        r.prod.push(chunk(1_050_000, 0.3, 2400, 2)).unwrap();
        let _ = render(&mut r, 1200, 2, Duration::from_millis(20));
        assert_eq!(r.clock.now(), 1_000_000 - 20_000);
        let _ = render(&mut r, 1200, 2, Duration::from_millis(20));
        // 1200 frames = 25 ms into the first chunk.
        assert_eq!(r.clock.now(), 1_025_000 - 20_000);
        let _ = render(&mut r, 1200, 2, Duration::ZERO);
        assert_eq!(r.clock.now(), 1_050_000);
    }

    #[test]
    fn clock_scales_sample_offsets_and_device_latency_at_faster_rate() {
        let mut r = rig(2, 250);
        r.prod
            .push_at_rate(chunk(1_000_000, 0.3, 2400, 2), 2.0)
            .unwrap();
        let latency = Duration::from_millis(20);
        let _ = render(&mut r, 1200, 2, latency);
        assert_eq!(r.clock.now(), 960_000);
        let _ = render(&mut r, 1200, 2, latency);
        assert_eq!(r.clock.now(), 1_010_000);
    }

    #[test]
    fn clock_spans_chunk_boundary_inside_one_callback() {
        let mut r = rig(1, 250);
        r.prod.push(chunk(0, 0.2, 500, 1)).unwrap();
        r.prod.push(chunk(777_000, 0.2, 500, 1)).unwrap();
        let out = render(&mut r, 1000, 1, Duration::ZERO);
        assert_eq!(out.len(), 1000);
        assert_eq!(r.clock.now(), 0);
        let _ = render(&mut r, 100, 1, Duration::ZERO);
        // underrun now; no data -> clock untouched
        assert_eq!(r.clock.now(), 0);
        assert_eq!(r.handle.underruns(), 1);
    }

    #[test]
    fn underrun_outputs_silence_without_nan() {
        let mut r = rig(2, 250);
        r.prod.push(chunk(0, 0.5, 100, 2)).unwrap();
        let out = render(&mut r, 2000, 2, Duration::ZERO);
        assert!(out.iter().all(|x| x.is_finite()));
        assert!(out[2 * 1000..].iter().all(|x| *x == 0.0));
    }

    #[test]
    fn pause_fades_out_keeps_queue_and_resume_continues() {
        let mut r = rig(2, 250);
        r.prod.push(chunk(0, 0.5, 9600, 2)).unwrap();
        let _ = render(&mut r, 1000, 2, Duration::ZERO);
        r.handle.set_paused(true);
        let out = render(&mut r, 1000, 2, Duration::ZERO);
        assert!(out[0] > 0.4, "still audible at start of fade");
        assert!(
            out[2 * 600..].iter().all(|x| *x == 0.0),
            "silent after ramp"
        );
        let queued = r.prod.queued_frames();
        let _ = render(&mut r, 1000, 2, Duration::ZERO);
        assert_eq!(
            r.prod.queued_frames(),
            queued,
            "paused callback must not drain the ring"
        );
        r.handle.set_paused(false);
        let out = render(&mut r, 1000, 2, Duration::ZERO);
        assert!(out[2 * 999] > 0.49);
    }

    #[test]
    fn flush_drops_old_audio_and_reanchors_clock() {
        let mut r = rig(2, 250);
        r.prod.push(chunk(0, 0.5, 8000, 2)).unwrap();
        let _ = render(&mut r, 1000, 2, Duration::ZERO);
        r.prod.flush();
        // New data of the new epoch queued right away (old data still in the ring).
        assert!(
            r.prod
                .push(chunk(5_000_000, 0.25, 4800, 2))
                .unwrap()
                .is_pushed()
        );
        let mut seen_new = false;
        for _ in 0..20 {
            let out = render(&mut r, 480, 2, Duration::ZERO);
            for f in out.chunks(2) {
                // Never old-level audio once the new epoch plays.
                if seen_new {
                    assert!(f[0] <= 0.2501, "old audio leaked: {}", f[0]);
                }
                if (f[0] - 0.25).abs() < 1e-3 {
                    seen_new = true;
                }
            }
        }
        assert!(seen_new, "new audio must play");
        assert!(r.clock.now() >= 5_000_000, "clock {}", r.clock.now());
        assert!(r.prod.queued_frames() < 4800);
    }

    #[test]
    fn flush_while_paused_discards_immediately() {
        let mut r = rig(2, 250);
        r.prod.push(chunk(0, 0.5, 9000, 2)).unwrap();
        let _ = render(&mut r, 480, 2, Duration::ZERO);
        r.handle.set_paused(true);
        let _ = render(&mut r, 2000, 2, Duration::ZERO);
        r.handle.flush();
        r.prod.push(chunk(2_000_000, 0.1, 1000, 2)).unwrap();
        let _ = render(&mut r, 480, 2, Duration::ZERO);
        let _ = render(&mut r, 480, 2, Duration::ZERO);
        assert_eq!(
            r.prod.queued_frames(),
            1000,
            "only the new epoch remains queued"
        );
        r.handle.set_paused(false);
        let out = render(&mut r, 2000, 2, Duration::ZERO);
        assert!(out[2 * 1500..].iter().all(|x| *x <= 0.1001));
        assert!(out[2 * 600] > 0.09 && out[2 * 600] < 0.11);
        assert_eq!(r.clock.now(), 2_000_000);
    }

    #[test]
    fn flush_straggler_with_stale_epoch_is_discarded() {
        let mut r = rig(1, 250);
        // Simulate a chunk pushed with an old epoch after the flush completed.
        r.prod.push(chunk(0, 0.5, 500, 1)).unwrap();
        r.prod.flush();
        for _ in 0..4 {
            let _ = render(&mut r, 480, 1, Duration::ZERO);
        }
        assert_eq!(r.prod.queued_frames(), 0);
        r.prod.push(chunk(10_000, 0.2, 2000, 1)).unwrap();
        let out = render(&mut r, 1000, 1, Duration::ZERO);
        assert!((out[900] - 0.2).abs() < 1e-3);
    }

    #[test]
    fn volume_and_mute_ramp_without_clicks() {
        let mut r = rig(1, 250);
        r.prod.push(chunk(0, 0.5, 9000, 1)).unwrap();
        let _ = render(&mut r, 2000, 1, Duration::ZERO);
        r.params.set_volume(0.0);
        let out = render(&mut r, 1000, 1, Duration::ZERO);
        let mut prev = 0.5;
        for x in &out {
            assert!(prev - x < 0.01, "step {} -> {}", prev, x);
            prev = *x;
        }
        assert_eq!(*out.last().unwrap(), 0.0);
        r.params.set_volume(1.0);
        r.params.set_muted(true);
        let out = render(&mut r, 1000, 1, Duration::ZERO);
        assert_eq!(*out.last().unwrap(), 0.0);
        r.params.set_muted(false);
        let out = render(&mut r, 1000, 1, Duration::ZERO);
        assert!((out.last().unwrap() - 0.5).abs() < 1e-3);
    }

    #[test]
    fn dsp_runs_in_chain_and_output_is_clamped() {
        let mut r = rig(2, 250);
        r.params.set_volume(2.0);
        let mut r2 = rig(2, 250);
        r2.controls.set_night_enabled(true);
        r.prod.push(chunk(0, 0.9, 4800, 2)).unwrap();
        r2.prod.push(chunk(0, 0.9, 4800, 2)).unwrap();
        let out = render(&mut r, 4800, 2, Duration::ZERO);
        assert!(out.iter().all(|x| x.abs() <= 1.0));
        let out2 = render(&mut r2, 4800, 2, Duration::ZERO);
        assert!(out2.iter().all(|x| x.abs() <= 0.8913 && x.is_finite()));
    }

    #[test]
    fn nan_input_is_sanitised() {
        let mut r = rig(2, 250);
        let mut c = chunk(0, 0.5, 2000, 2);
        c.samples[10] = f32::NAN;
        c.samples[11] = f32::INFINITY;
        r.controls.set_eq_enabled(true);
        r.controls.set_eq_gain(3, 6.0);
        r.prod.push(c).unwrap();
        let out = render(&mut r, 2000, 2, Duration::ZERO);
        assert!(out.iter().all(|x| x.is_finite()));
    }

    #[test]
    fn converts_to_i16() {
        let mut r = rig(1, 250);
        r.prod.push(chunk(0, 0.5, 2000, 1)).unwrap();
        let mut out = vec![0i16; 2000];
        r.eng.render(&mut out, Duration::ZERO);
        assert!((i32::from(out[1999]) - 16384).abs() < 4);
    }

    fn voice_rig(channels: u16) -> (Rig, VoiceIo) {
        let params = SharedAudioParams::new();
        let clock = Arc::new(MasterClock::new());
        let controls = DspControls::new();
        let (prod, eng, shared, voice) = engine_pair_voice(
            SR,
            channels,
            250,
            Arc::clone(&params),
            Arc::clone(&clock),
            Arc::clone(&controls),
        )
        .unwrap();
        (
            Rig {
                prod,
                eng,
                handle: EngineHandle::new(shared),
                clock,
                params,
                controls,
            },
            voice,
        )
    }

    #[test]
    fn aux_voice_mixes_with_the_movie_and_plays_while_paused() {
        let (mut r, mut v) = voice_rig(2);
        r.handle.set_voice_active(true);
        r.prod.push(chunk(0, 0.2, 4800, 2)).unwrap();
        v.aux.push(&vec![0.1; 4800 * 2]);
        let out = render(&mut r, 4800, 2, Duration::ZERO);
        assert!((out[2 * 3000] - 0.3).abs() < 1e-3, "sum {}", out[2 * 3000]);
        // Pause the movie: the callback keeps running and voice stays audible.
        r.handle.set_paused(true);
        let _ = render(&mut r, 2000, 2, Duration::ZERO);
        v.aux.push(&vec![0.1; 4800 * 2]);
        let out = render(&mut r, 2000, 2, Duration::ZERO);
        assert!(out.iter().all(|x| (x - 0.1).abs() < 1e-3), "voice only");
    }

    #[test]
    fn voice_sum_is_soft_limited_not_clipped() {
        let (mut r, mut v) = voice_rig(1);
        r.prod.push(chunk(0, 0.9, 4800, 1)).unwrap();
        v.aux.push(&vec![0.9; 4800]);
        let out = render(&mut r, 4800, 1, Duration::ZERO);
        let x = out[4000];
        assert!(x > 0.9 && x < 1.0, "limited {x}");
        assert!(out.iter().all(|s| s.abs() <= 1.0));
    }

    #[test]
    fn render_tap_carries_the_final_mono_mix() {
        let (mut r, mut v) = voice_rig(2);
        r.prod.push(chunk(0, 0.2, 4800, 2)).unwrap();
        v.aux.push(&vec![0.1; 4800 * 2]);
        let _ = render(&mut r, 480, 2, Duration::ZERO);
        let mut got = Vec::new();
        assert_eq!(v.tap.drain_into(&mut got), 0, "tap is off by default");
        r.handle.set_render_tap(true);
        let _ = render(&mut r, 2400, 2, Duration::ZERO);
        v.tap.drain_into(&mut got);
        assert_eq!(got.len(), 2400);
        assert!((got[2000] - 0.3).abs() < 1e-3);
        // Silence is tapped too, so the reference stays time-aligned.
        let _ = render(&mut r, 4800, 2, Duration::ZERO);
        got.clear();
        v.tap.drain_into(&mut got);
        assert_eq!(got.len(), 4800);
    }

    #[test]
    fn aux_underruns_are_counted_only_while_voice_is_active() {
        let (mut r, mut v) = voice_rig(1);
        v.aux.push(&[0.1; 100]);
        let _ = render(&mut r, 480, 1, Duration::ZERO);
        assert_eq!(r.handle.aux_underruns(), 0);
        r.handle.set_voice_active(true);
        let _ = render(&mut r, 480, 1, Duration::ZERO);
        assert_eq!(r.handle.aux_underruns(), 1);
    }

    #[test]
    fn producer_works_across_threads() {
        let mut r = rig(2, 250);
        let mut prod = r.prod;
        let t = std::thread::spawn(move || {
            let mut sent = 0u32;
            while sent < 40 {
                match prod
                    .push(chunk(i64::from(sent) * 10_000, 0.1, 480, 2))
                    .unwrap()
                {
                    PushOutcome::Pushed => sent += 1,
                    PushOutcome::WouldBlock(_) => std::thread::yield_now(),
                }
            }
        });
        let mut total = 0;
        while total < 40 * 480 {
            let mut out = vec![0.0f32; 960];
            r.eng.render(&mut out, Duration::ZERO);
            total = r.handle.played_frames() as usize;
            std::thread::yield_now();
        }
        t.join().unwrap();
        assert!(r.clock.now() > 0);
    }
}
