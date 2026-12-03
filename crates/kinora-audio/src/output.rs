//! cpal output: device/config selection and stream construction.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample, Stream, StreamConfig};
use kinora_core::{MasterClock, SharedAudioParams};

use crate::devices;
use crate::dsp::DspControls;
use crate::engine::{
    AudioProducer, DEFAULT_BUFFER_MS, EngineHandle, OutputEngine, Shared, VoiceIo,
    engine_pair_voice,
};
use crate::error::{AudioError, Result};

/// Options for [`AudioOutput::open_with`].
#[derive(Debug, Clone)]
pub struct OutputOptions {
    /// Ring buffer length in milliseconds (default 250).
    pub buffer_ms: u32,
    /// Shared DSP settings; a fresh set is created when `None`.
    pub dsp: Option<Arc<DspControls>>,
    /// Output device id (as listed by [`devices::list_output_devices`]) or name. `None` follows
    /// the system default. A device that cannot be found is an error
    /// ([`crate::AudioError::DeviceNotFound`]); the caller decides whether to fall back.
    pub device: Option<String>,
}

impl Default for OutputOptions {
    fn default() -> Self {
        Self {
            buffer_ms: DEFAULT_BUFFER_MS,
            dsp: None,
            device: None,
        }
    }
}

/// Handle to the running output stream. Keep it alive for as long as audio should play.
///
/// The player thread owns stream control. The [`AudioProducer`] returned by `open` can be
/// passed to the thread that feeds decoded samples.
pub struct AudioOutput {
    stream: Stream,
    suspended: AtomicBool,
    handle: EngineHandle,
    controls: Arc<DspControls>,
    sample_rate: u32,
    channels: u16,
    device_name: String,
    device_id: Option<String>,
    voice: std::sync::Mutex<Option<VoiceIo>>,
}

impl std::fmt::Debug for AudioOutput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AudioOutput")
            .field("device", &self.device_name)
            .field("sample_rate", &self.sample_rate)
            .field("channels", &self.channels)
            .finish_non_exhaustive()
    }
}

fn choose_config(device: &cpal::Device) -> Result<(StreamConfig, SampleFormat)> {
    let default = device.default_output_config()?;
    if default.sample_format() == SampleFormat::F32 {
        return Ok((default.config(), SampleFormat::F32));
    }
    // Prefer f32 at the default rate/channels when the device offers it.
    if let Ok(ranges) = device.supported_output_configs() {
        for r in ranges {
            if r.sample_format() == SampleFormat::F32
                && r.channels() == default.channels()
                && r.contains_rate(default.sample_rate())
                && let Some(c) = r.try_with_sample_rate(default.sample_rate())
            {
                return Ok((c.config(), SampleFormat::F32));
            }
        }
    }
    match default.sample_format() {
        f @ (SampleFormat::I16 | SampleFormat::U16 | SampleFormat::I32) => {
            Ok((default.config(), f))
        }
        _ => Err(AudioError::NoUsableConfig),
    }
}

fn build_stream<T>(
    device: &cpal::Device,
    config: &StreamConfig,
    mut engine: OutputEngine,
    shared: Arc<Shared>,
) -> Result<Stream>
where
    T: SizedSample + FromSample<f32>,
{
    let stream = device.build_output_stream(
        *config,
        move |data: &mut [T], info: &cpal::OutputCallbackInfo| {
            let ts = info.timestamp();
            let latency = ts
                .playback
                .saturating_duration_since(ts.callback)
                .min(Duration::from_millis(500));
            engine.render(data, latency);
        },
        move |err| {
            shared.set_failed();
            tracing::warn!("audio stream error: {err}");
        },
        None,
    )?;
    Ok(stream)
}

impl AudioOutput {
    /// Open the default output device with default options.
    pub fn open(
        params: Arc<SharedAudioParams>,
        clock: Arc<MasterClock>,
    ) -> Result<(Self, AudioProducer)> {
        Self::open_with(params, clock, OutputOptions::default())
    }

    /// Open the device while playback is being prepared, with the callback gated to silence.
    pub fn open_paused(
        params: Arc<SharedAudioParams>,
        clock: Arc<MasterClock>,
    ) -> Result<(Self, AudioProducer)> {
        Self::open_stream(params, clock, OutputOptions::default(), true)
    }

    /// [`Self::open_paused`] on a chosen device (`options.device`).
    pub fn open_paused_with(
        params: Arc<SharedAudioParams>,
        clock: Arc<MasterClock>,
        options: OutputOptions,
    ) -> Result<(Self, AudioProducer)> {
        Self::open_stream(params, clock, options, true)
    }

    /// Open the default output device. Returns the output handle and the producer to feed.
    ///
    /// f32 is preferred; i16/u16/i32 devices are converted in the callback. Playback starts
    /// immediately (silence until chunks are pushed). The master clock is *not* started or
    /// stopped here; the caller owns `clock.start()/pause()`, this crate only re-anchors it.
    pub fn open_with(
        params: Arc<SharedAudioParams>,
        clock: Arc<MasterClock>,
        options: OutputOptions,
    ) -> Result<(Self, AudioProducer)> {
        Self::open_stream(params, clock, options, false)
    }

    fn open_stream(
        params: Arc<SharedAudioParams>,
        clock: Arc<MasterClock>,
        options: OutputOptions,
        paused: bool,
    ) -> Result<(Self, AudioProducer)> {
        let device = match options.device.as_deref() {
            Some(wanted) => devices::find_output_device(wanted)?,
            None => cpal::default_host()
                .default_output_device()
                .ok_or(AudioError::NoDevice)?,
        };
        let device_name = device
            .description()
            .map(|d| d.name().to_string())
            .unwrap_or_default();
        let device_id = device.id().ok().map(|i| i.to_string());
        let (config, format) = choose_config(&device)?;
        let controls = options.dsp.unwrap_or_default();
        let (producer, engine, shared, voice) = engine_pair_voice(
            config.sample_rate,
            config.channels,
            options.buffer_ms,
            params,
            clock,
            Arc::clone(&controls),
        )?;
        let stream = match format {
            SampleFormat::F32 => {
                build_stream::<f32>(&device, &config, engine, Arc::clone(&shared))?
            }
            SampleFormat::I16 => {
                build_stream::<i16>(&device, &config, engine, Arc::clone(&shared))?
            }
            SampleFormat::U16 => {
                build_stream::<u16>(&device, &config, engine, Arc::clone(&shared))?
            }
            SampleFormat::I32 => {
                build_stream::<i32>(&device, &config, engine, Arc::clone(&shared))?
            }
            _ => return Err(AudioError::NoUsableConfig),
        };
        let handle = EngineHandle::new(shared);
        handle.set_paused(paused);
        stream.play()?;
        tracing::info!(device = %device_name, rate = config.sample_rate, channels = config.channels, ?format, "audio output opened");
        Ok((
            Self {
                stream,
                suspended: AtomicBool::new(false),
                handle,
                controls,
                sample_rate: config.sample_rate,
                channels: config.channels,
                device_name,
                device_id,
                voice: std::sync::Mutex::new(Some(voice)),
            },
            producer,
        ))
    }

    /// Device sample rate; decoded audio must be resampled to this.
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }
    /// Device channel count; decoded audio must be remapped to this.
    pub fn channels(&self) -> u16 {
        self.channels
    }
    pub fn device_name(&self) -> &str {
        &self.device_name
    }
    /// Stable id of the opened device (round-trips through [`OutputOptions::device`]).
    pub fn device_id(&self) -> Option<&str> {
        self.device_id.as_deref()
    }

    /// Take the voice ends (aux input and render tap) of this output. Returns `None` after the
    /// first call. Pair with [`EngineHandle::set_voice_active`] via [`Self::handle`].
    pub fn take_voice_io(&self) -> Option<VoiceIo> {
        self.voice.lock().ok().and_then(|mut v| v.take())
    }

    /// Restart a suspended stream (after [`Self::suspend_if_silent`]) so voice can play.
    pub fn ensure_running(&self) {
        if self.suspended.swap(false, Ordering::Relaxed)
            && let Err(error) = self.stream.play()
        {
            self.handle.shared.set_failed();
            tracing::warn!(%error, "could not resume audio output");
        }
    }

    /// Fade to silence without consuming queued audio (click-free).
    pub fn pause(&self) {
        self.handle.set_paused(true);
    }

    /// Stop device callbacks once the fade has completed. Backends that cannot
    /// suspend keep using the engine's silent callback.
    pub fn suspend_if_silent(&self) {
        if self.is_paused()
            && !self.handle.voice_active()
            && self.handle.shared.pause_silent.load(Ordering::Acquire)
            && self.stream.pause().is_ok()
        {
            self.suspended.store(true, Ordering::Relaxed);
        }
    }

    /// Fade back in and continue from where playback paused.
    pub fn resume(&self) {
        self.handle.set_paused(false);
        if self.suspended.swap(false, Ordering::Relaxed)
            && let Err(error) = self.stream.play()
        {
            self.handle.shared.set_failed();
            tracing::warn!(%error, "could not resume audio output");
        }
    }
    pub fn is_paused(&self) -> bool {
        self.handle.is_paused()
    }
    /// Drop all queued audio quickly (seek). Works while paused. Anything pushed after this
    /// call is kept.
    pub fn flush(&self) {
        self.handle.flush();
    }

    /// Dialogue/night/EQ settings (atomics; safe to call from any thread).
    pub fn dsp(&self) -> &Arc<DspControls> {
        &self.controls
    }
    /// Cloneable control/statistics handle.
    pub fn handle(&self) -> EngineHandle {
        self.handle.clone()
    }
    /// Callback underruns since open.
    pub fn underruns(&self) -> u64 {
        self.handle.underruns()
    }
    /// Last reported device latency.
    pub fn latency(&self) -> Duration {
        self.handle.latency()
    }
    /// True after a fatal stream error (e.g. device unplugged); reopen the output.
    pub fn is_failed(&self) -> bool {
        self.handle.is_failed()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kinora_core::AudioChunk;

    /// Needs a real output device: `cargo test -p kinora-audio -- --ignored`.
    #[test]
    #[ignore = "requires an audio output device"]
    fn plays_a_tone_on_default_device() {
        let params = SharedAudioParams::new();
        params.set_volume(0.2);
        let clock = Arc::new(MasterClock::new());
        let (out, mut prod) = AudioOutput::open(params, Arc::clone(&clock)).unwrap();
        let (rate, ch) = (out.sample_rate(), out.channels());
        assert!(rate > 0 && ch > 0);
        clock.start();
        let total = rate as usize; // one second
        let mut pos = 0usize;
        let step = 960usize;
        while pos < total {
            let frames = step.min(total - pos);
            let mut samples = Vec::with_capacity(frames * usize::from(ch));
            for i in 0..frames {
                let s =
                    (std::f32::consts::TAU * 440.0 * (pos + i) as f32 / rate as f32).sin() * 0.5;
                samples.extend(std::iter::repeat_n(s, usize::from(ch)));
            }
            let mut chunk = AudioChunk {
                pts: (pos as i64) * 1_000_000 / i64::from(rate),
                sample_rate: rate,
                channels: ch,
                samples,
            };
            loop {
                match prod.push(chunk).unwrap() {
                    crate::PushOutcome::Pushed => break,
                    crate::PushOutcome::WouldBlock(c) => {
                        chunk = c;
                        std::thread::sleep(Duration::from_millis(5));
                    }
                }
            }
            pos += frames;
        }
        std::thread::sleep(Duration::from_millis(400));
        assert!(clock.now() > 300_000, "clock advanced: {}", clock.now());
        out.pause();
        out.flush();
    }

    #[test]
    #[ignore = "requires an audio output device"]
    fn reports_format() {
        let (out, _p) =
            AudioOutput::open(SharedAudioParams::new(), Arc::new(MasterClock::new())).unwrap();
        assert!(out.sample_rate() >= 8000);
        assert!(out.channels() >= 1);
        assert!(!out.is_failed());
    }
}
