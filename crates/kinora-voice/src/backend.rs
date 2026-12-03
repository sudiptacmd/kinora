//! Device backends: where microphone samples come from and where mixed voice goes.
//!
//! Both are traits so the engine (and the app) can swap real devices for fakes. The cpal
//! implementations keep their `Stream` on a dedicated thread (streams are not `Send` on every
//! platform) and talk to the engine through lock-free rings.

use std::any::Any;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat, SizedSample};
use kinora_audio::devices;
use kinora_audio::{AudioOutput, AuxProducer, EngineHandle, OutputOptions, RenderTap};
use kinora_core::rt::{DeviceInfo, DeviceKind, RtError, RtResult};
use kinora_core::{MasterClock, SharedAudioParams};
use ringbuf::traits::{Consumer, Observer, Producer, Split};
use ringbuf::{HeapCons, HeapRb};

/// A running microphone. Samples are mono f32 at [`MicSource::sample_rate`].
pub trait MicSource: Send + fmt::Debug {
    fn sample_rate(&self) -> u32;
    /// Append every sample captured since the last call (non-blocking).
    fn read(&mut self, out: &mut Vec<f32>);
    /// The device disappeared or the stream died.
    fn is_failed(&self) -> bool;
}

pub trait MicBackend: Send + Sync + fmt::Debug {
    fn list(&self) -> RtResult<Vec<DeviceInfo>>;
    /// Open `id` (device id or name), or the system default for `None`.
    fn open(&self, id: Option<&str>) -> RtResult<Box<dyn MicSource>>;
}

/// The voice side of an opened output device.
pub struct VoiceOutput {
    pub aux: AuxProducer,
    pub tap: RenderTap,
    pub handle: EngineHandle,
    /// Id of the device that was actually opened.
    pub device_id: Option<String>,
    /// Dropping this closes the device.
    pub keepalive: Box<dyn Any + Send>,
}

impl fmt::Debug for VoiceOutput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VoiceOutput")
            .field("device_id", &self.device_id)
            .finish_non_exhaustive()
    }
}

pub trait OutputBackend: Send + Sync + fmt::Debug {
    fn list(&self) -> RtResult<Vec<DeviceInfo>>;
    /// Open `id` (device id or name), or the system default for `None`. The movie player (or this
    /// crate's [`CpalOutputBackend`]) decides what "open" means for the shared output stream.
    fn open(&self, id: Option<&str>) -> RtResult<VoiceOutput>;
}

fn map_cpal(e: &cpal::Error) -> RtError {
    match e.kind() {
        cpal::ErrorKind::PermissionDenied => RtError::PermissionDenied,
        cpal::ErrorKind::DeviceNotAvailable => RtError::NoDevice(e.to_string()),
        _ => RtError::Other(e.to_string()),
    }
}

fn map_audio(e: kinora_audio::AudioError) -> RtError {
    match e {
        kinora_audio::AudioError::DeviceNotFound(d) => RtError::NoDevice(d),
        kinora_audio::AudioError::NoDevice => RtError::NoDevice("no default device".into()),
        kinora_audio::AudioError::Backend(c) => map_cpal(&c),
        other => RtError::Other(other.to_string()),
    }
}

// ---------------------------------------------------------------------------------------------
// cpal microphone
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Default, Clone, Copy)]
pub struct CpalMicBackend;

struct CpalMic {
    cons: HeapCons<f32>,
    rate: u32,
    failed: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl fmt::Debug for CpalMic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CpalMic")
            .field("rate", &self.rate)
            .finish_non_exhaustive()
    }
}

impl Drop for CpalMic {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            t.thread().unpark();
            let _ = t.join();
        }
    }
}

impl MicSource for CpalMic {
    fn sample_rate(&self) -> u32 {
        self.rate
    }
    fn read(&mut self, out: &mut Vec<f32>) {
        let n = self.cons.occupied_len();
        let start = out.len();
        out.resize(start + n, 0.0);
        let got = self.cons.pop_slice(&mut out[start..]);
        out.truncate(start + got);
    }
    fn is_failed(&self) -> bool {
        self.failed.load(Ordering::Acquire)
    }
}

fn input_stream<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    mut prod: ringbuf::HeapProd<f32>,
    failed: Arc<AtomicBool>,
) -> Result<cpal::Stream, cpal::Error>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let ch = usize::from(config.channels.max(1));
    let inv = 1.0 / ch as f32;
    let mut mono = Vec::<f32>::with_capacity(4096);
    device.build_input_stream(
        *config,
        move |data: &[T], _| {
            mono.clear();
            for frame in data.chunks_exact(ch) {
                let s: f32 = frame.iter().map(|x| f32::from_sample(*x)).sum();
                mono.push(s * inv);
            }
            let _ = prod.push_slice(&mono);
        },
        move |err| {
            tracing::warn!("microphone stream error: {err}");
            if matches!(
                err.kind(),
                cpal::ErrorKind::DeviceNotAvailable | cpal::ErrorKind::StreamInvalidated
            ) {
                failed.store(true, Ordering::Release);
            }
        },
        None,
    )
}

impl MicBackend for CpalMicBackend {
    fn list(&self) -> RtResult<Vec<DeviceInfo>> {
        devices::list_input_devices().map_err(map_audio)
    }

    fn open(&self, id: Option<&str>) -> RtResult<Box<dyn MicSource>> {
        let wanted = id.map(str::to_owned);
        let failed = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel::<RtResult<(HeapCons<f32>, u32)>>();
        let (failed2, stop2) = (Arc::clone(&failed), Arc::clone(&stop));
        let thread = thread::Builder::new()
            .name("kinora-voice-mic".into())
            .spawn(move || {
                let setup = || -> RtResult<(cpal::Stream, HeapCons<f32>, u32)> {
                    let device = match wanted.as_deref() {
                        Some(w) => devices::find_input_device(w).map_err(map_audio)?,
                        None => cpal::default_host()
                            .default_input_device()
                            .ok_or_else(|| RtError::NoDevice("no microphone".into()))?,
                    };
                    let cfg = device.default_input_config().map_err(|e| map_cpal(&e))?;
                    let rate = cfg.sample_rate();
                    let config = cfg.config();
                    let (prod, cons) = HeapRb::<f32>::new(rate as usize).split();
                    let stream = match cfg.sample_format() {
                        SampleFormat::F32 => input_stream::<f32>(&device, &config, prod, failed2),
                        SampleFormat::I16 => input_stream::<i16>(&device, &config, prod, failed2),
                        SampleFormat::U16 => input_stream::<u16>(&device, &config, prod, failed2),
                        SampleFormat::I32 => input_stream::<i32>(&device, &config, prod, failed2),
                        other => {
                            return Err(RtError::Unsupported(format!("sample format {other:?}")));
                        }
                    }
                    .map_err(|e| map_cpal(&e))?;
                    stream.play().map_err(|e| map_cpal(&e))?;
                    Ok((stream, cons, rate))
                };
                match setup() {
                    Ok((stream, cons, rate)) => {
                        let _ = tx.send(Ok((cons, rate)));
                        while !stop2.load(Ordering::Acquire) {
                            thread::park_timeout(Duration::from_millis(250));
                        }
                        drop(stream);
                    }
                    Err(e) => {
                        let _ = tx.send(Err(e));
                    }
                }
            })
            .map_err(|e| RtError::Other(e.to_string()))?;
        match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok((cons, rate))) => Ok(Box::new(CpalMic {
                cons,
                rate,
                failed,
                stop,
                thread: Some(thread),
            })),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => {
                stop.store(true, Ordering::Release);
                Err(RtError::Other("microphone open timed out".into()))
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// cpal output (standalone: no movie, voice only)
// ---------------------------------------------------------------------------------------------

/// Opens its own output stream with an idle movie ring. The app can instead implement
/// [`OutputBackend`] on top of the movie player's stream (one device, shared callback).
#[derive(Debug, Default, Clone, Copy)]
pub struct CpalOutputBackend;

struct Keepalive {
    stop: mpsc::Sender<()>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Drop for Keepalive {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl OutputBackend for CpalOutputBackend {
    fn list(&self) -> RtResult<Vec<DeviceInfo>> {
        devices::list_output_devices().map_err(map_audio)
    }

    fn open(&self, id: Option<&str>) -> RtResult<VoiceOutput> {
        let wanted = id.map(str::to_owned);
        let (tx, rx) =
            mpsc::channel::<RtResult<(AuxProducer, RenderTap, EngineHandle, Option<String>)>>();
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        let thread = thread::Builder::new()
            .name("kinora-voice-out".into())
            .spawn(move || {
                let opened = AudioOutput::open_with(
                    SharedAudioParams::new(),
                    Arc::new(MasterClock::new()),
                    OutputOptions {
                        device: wanted,
                        ..OutputOptions::default()
                    },
                );
                match opened {
                    Ok((out, _movie)) => {
                        let Some(io) = out.take_voice_io() else {
                            let _ = tx.send(Err(RtError::Other("no voice io".into())));
                            return;
                        };
                        let _ = tx.send(Ok((
                            io.aux,
                            io.tap,
                            out.handle(),
                            out.device_id().map(str::to_owned),
                        )));
                        let _ = stop_rx.recv();
                        drop(out);
                    }
                    Err(e) => {
                        let _ = tx.send(Err(map_audio(e)));
                    }
                }
            })
            .map_err(|e| RtError::Other(e.to_string()))?;
        match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok((aux, tap, handle, device_id))) => Ok(VoiceOutput {
                aux,
                tap,
                handle,
                device_id,
                keepalive: Box::new(Keepalive {
                    stop: stop_tx,
                    thread: Some(thread),
                }),
            }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => Err(RtError::Other("output open timed out".into())),
        }
    }
}

/// Resolve a saved device selection against the current device list; `None` when it vanished.
pub fn selection_exists(list: &[DeviceInfo], id: &str, kind: DeviceKind) -> bool {
    list.iter()
        .any(|d| d.kind == kind && (d.id == id || d.name == id))
}
