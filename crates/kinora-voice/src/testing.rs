//! Hardware-free helpers for tests (here and in other waves): a simulated output device and an
//! in-process [`MediaTransport`] pair.

use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, unbounded};
use kinora_audio::{DspControls, EngineHandle, engine_pair_voice};
use kinora_core::rt::{
    AudioPacket, DeviceInfo, DeviceKind, EncodedVideoFrame, KeyframeRequest, LinkStats,
    MediaTransport, RtError, RtResult, Subscription,
};
use kinora_core::{MasterClock, SharedAudioParams};

use crate::backend::{OutputBackend, VoiceOutput};

/// A simulated sound card: renders the real `OutputEngine` callback in real time and records
/// everything that would reach the speakers.
#[derive(Debug, Clone)]
pub struct SimOutput {
    rate: u32,
    channels: u16,
    played: Arc<Mutex<Vec<f32>>>,
    opens: Arc<AtomicU64>,
    handle: Arc<Mutex<Option<EngineHandle>>>,
}

impl SimOutput {
    pub fn new(rate: u32, channels: u16) -> Self {
        Self {
            rate,
            channels,
            played: Arc::default(),
            opens: Arc::default(),
            handle: Arc::default(),
        }
    }

    /// Interleaved samples rendered so far.
    pub fn played(&self) -> Vec<f32> {
        self.played.lock().map(|p| p.clone()).unwrap_or_default()
    }

    pub fn opens(&self) -> u64 {
        self.opens.load(Ordering::Relaxed)
    }

    pub fn render_tap_enabled(&self) -> bool {
        self.handle
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(EngineHandle::render_tap_enabled)
    }
}

struct Pump {
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Drop for Pump {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl OutputBackend for SimOutput {
    fn list(&self) -> RtResult<Vec<DeviceInfo>> {
        Ok(vec![DeviceInfo {
            id: "sim".into(),
            name: "Simulated output".into(),
            kind: DeviceKind::Output,
            is_default: true,
        }])
    }

    fn open(&self, _id: Option<&str>) -> RtResult<VoiceOutput> {
        self.opens.fetch_add(1, Ordering::Relaxed);
        let (_movie, mut engine, shared, voice) = engine_pair_voice(
            self.rate,
            self.channels,
            250,
            SharedAudioParams::new(),
            Arc::new(MasterClock::new()),
            DspControls::new(),
        )
        .map_err(|e| RtError::Other(e.to_string()))?;
        let handle = EngineHandle::new_for_tests(shared);
        *self.handle.lock().unwrap() = Some(handle.clone());
        let stop = Arc::new(AtomicBool::new(false));
        let (stop2, played, rate, ch) = (
            Arc::clone(&stop),
            Arc::clone(&self.played),
            self.rate,
            usize::from(self.channels),
        );
        let thread = thread::spawn(move || {
            let start = Instant::now();
            let mut done = 0u64;
            let mut buf = Vec::new();
            while !stop2.load(Ordering::Acquire) {
                let due = start.elapsed().as_micros() as u64 * u64::from(rate) / 1_000_000;
                let n = ((due - done) as usize).min(rate as usize);
                if n >= 240 {
                    buf.clear();
                    buf.resize(n * ch, 0.0f32);
                    engine.render(&mut buf, Duration::from_millis(10));
                    if let Ok(mut p) = played.lock() {
                        p.extend_from_slice(&buf);
                    }
                    done += n as u64;
                }
                thread::sleep(Duration::from_millis(5));
            }
        });
        Ok(VoiceOutput {
            aux: voice.aux,
            tap: voice.tap,
            handle,
            device_id: Some("sim".into()),
            keepalive: Box::new(Pump {
                stop,
                thread: Some(thread),
            }),
        })
    }
}

/// One end of an in-process voice link. Packets sent on one end arrive on the other (optionally
/// dropping every `drop_every`-th).
pub struct LoopTransport {
    peer_tx: Sender<AudioPacket>,
    rx: Receiver<AudioPacket>,
    drop_every: AtomicU64,
    sent: AtomicU64,
    keyframes: (Sender<KeyframeRequest>, Receiver<KeyframeRequest>),
    video: (Sender<EncodedVideoFrame>, Receiver<EncodedVideoFrame>),
}

impl fmt::Debug for LoopTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LoopTransport").finish_non_exhaustive()
    }
}

impl LoopTransport {
    pub fn pair() -> (Arc<Self>, Arc<Self>) {
        let (a_tx, a_rx) = unbounded();
        let (b_tx, b_rx) = unbounded();
        let mk = |peer_tx, rx| {
            Arc::new(Self {
                peer_tx,
                rx,
                drop_every: AtomicU64::new(0),
                sent: AtomicU64::new(0),
                keyframes: unbounded(),
                video: unbounded(),
            })
        };
        (mk(b_tx, a_rx), mk(a_tx, b_rx))
    }

    pub fn set_drop_every(&self, n: u64) {
        self.drop_every.store(n, Ordering::Relaxed);
    }
}

impl MediaTransport for LoopTransport {
    fn send_audio(&self, packet: AudioPacket) -> RtResult<()> {
        let n = self.sent.fetch_add(1, Ordering::Relaxed) + 1;
        let d = self.drop_every.load(Ordering::Relaxed);
        if d > 0 && n.is_multiple_of(d) {
            return Ok(());
        }
        self.peer_tx.send(packet).map_err(|_| RtError::Closed)
    }
    fn send_video(&self, _: EncodedVideoFrame) -> RtResult<()> {
        Err(RtError::Unsupported("voice-only transport".into()))
    }
    fn audio_rx(&self) -> Receiver<AudioPacket> {
        self.rx.clone()
    }
    fn video_rx(&self) -> Receiver<EncodedVideoFrame> {
        self.video.1.clone()
    }
    fn set_subscriptions(&self, _: Vec<Subscription>) -> RtResult<()> {
        Ok(())
    }
    fn request_keyframe(&self, _: KeyframeRequest) -> RtResult<()> {
        Ok(())
    }
    fn keyframe_requests(&self) -> Receiver<KeyframeRequest> {
        self.keyframes.1.clone()
    }
    fn stats(&self) -> LinkStats {
        LinkStats::default()
    }
}

/// Magnitude of `hz` in `x` (mono, 48 kHz).
pub fn goertzel(x: &[f32], hz: f32) -> f32 {
    let w = std::f64::consts::TAU * f64::from(hz) / 48_000.0;
    let (mut re, mut im) = (0.0f64, 0.0f64);
    for (i, s) in x.iter().enumerate() {
        let p = w * i as f64;
        re += f64::from(*s) * p.cos();
        im += f64::from(*s) * p.sin();
    }
    (2.0 * (re * re + im * im).sqrt() / x.len().max(1) as f64) as f32
}
