//! [`RtVoiceEngine`]: threads around the pure pipelines, implementing
//! [`kinora_core::rt::VoiceEngine`].
//!
//! * **capture thread**: blocked (0 % CPU, device closed) while the mic is `Off`; with `Muted` it
//!   keeps the device open and throws frames away *before any processing*; with `Live` it runs
//!   resample -> APM (render reference from the output tap) -> VAD/gate -> Opus -> transport.
//! * **play-out thread**: receives packets, drives the jitter buffers, mixes 10 ms blocks and
//!   keeps the `kinora-audio` aux ring filled; sleeps while nobody talks.

use std::any::Any;
use std::collections::VecDeque;
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, bounded, unbounded};
use kinora_audio::{EngineHandle, RenderTap, Resampler, remap_channels};
use kinora_core::rt::{
    AudioPacket, DeviceInfo, DeviceKind, MediaTransport, MicMode, MicState, ParticipantId, RtError,
    RtResult, VoiceEngine, VoiceEvent, consts,
};

use crate::apm::{ApmConfig, SonoraApm};
use crate::backend::{
    CpalMicBackend, CpalOutputBackend, MicBackend, MicSource, OutputBackend, VoiceOutput,
};
use crate::capture::CapturePipeline;
use crate::codec::{RopusCodec, VoiceCodec};
use crate::fake::FakeMicBackend;
use crate::mixer::Mixer;
use crate::speaking::SpeakingTracker;
use crate::vad::VadKind;
use crate::{FRAME_10MS, RATE};

#[derive(Debug, Clone)]
pub struct VoiceConfig {
    pub local: ParticipantId,
    pub bitrate_bps: u32,
    pub apm: ApmConfig,
    pub vad: VadKind,
    pub mic_mode: MicMode,
    /// Opus discontinuous transmission (off for fake microphones).
    pub dtx: bool,
    /// Initial aux-ring fill target (grows automatically after underruns).
    pub playout_fill_ms: u32,
    pub master_volume: f32,
}

impl VoiceConfig {
    /// For a fake (synthetic tone) microphone, as the scripted two-instance runs and tests use.
    /// Every instance plays the same tone, so the echo canceller would remove each one's
    /// microphone as the other's echo and noise suppression would learn a steady tone as noise:
    /// voice would fall silent a few seconds in. The signal is left alone.
    pub fn fake_mic(local: kinora_core::rt::ParticipantId) -> Self {
        Self {
            local,
            vad: VadKind::Energy,
            dtx: false,
            mic_mode: MicMode::OpenMic,
            apm: ApmConfig {
                high_pass: false,
                echo_cancellation: false,
                noise_suppression: crate::apm::NoiseLevel::Off,
                auto_gain: false,
            },
            ..Self::default()
        }
    }
}

impl Default for VoiceConfig {
    fn default() -> Self {
        Self {
            local: ParticipantId::HOST,
            bitrate_bps: consts::VOICE_BITRATE_BPS,
            apm: ApmConfig::default(),
            vad: VadKind::Earshot,
            mic_mode: MicMode::VoiceActivation,
            dtx: true,
            playout_fill_ms: 30,
            master_volume: 1.0,
        }
    }
}

/// Counters for the debug stats (`KINORA_DEBUG_TOGETHER`) and tests.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct VoiceStats {
    pub packets_sent: u64,
    pub bytes_sent: u64,
    pub packets_received: u64,
    pub plc_frames: u64,
    pub aux_underruns: u64,
    pub jitter_target_ms: f32,
    /// 10 ms frames that went through APM/VAD/Opus.
    pub frames_processed: u64,
    /// 10 ms frames discarded while `Muted` (no processing).
    pub frames_dropped_muted: u64,
    /// Times the capture thread woke to read the device.
    pub capture_wakeups: u64,
}

#[derive(Debug, Default)]
struct Stats {
    packets_sent: AtomicU64,
    bytes_sent: AtomicU64,
    packets_received: AtomicU64,
    plc_frames: AtomicU64,
    aux_underruns: AtomicU64,
    jitter_target_x10: AtomicU32,
    frames_processed: AtomicU64,
    frames_dropped_muted: AtomicU64,
    capture_wakeups: AtomicU64,
}

enum CapCmd {
    Tap {
        tap: RenderTap,
        handle: EngineHandle,
    },
}

enum PlayCmd {
    Output {
        aux: kinora_audio::AuxProducer,
        handle: EngineHandle,
    },
    Gain(ParticipantId, f32),
    Deafen(bool),
    Master(f32),
    Remove(ParticipantId),
}

struct Shared {
    transport: Arc<dyn MediaTransport>,
    mic: Arc<dyn MicBackend>,
    out: Arc<dyn OutputBackend>,
    codec: Arc<dyn VoiceCodec>,
    start: Instant,
    host_clock: Box<dyn Fn() -> i64 + Send + Sync>,
    local: AtomicU8,
    mic_state: AtomicU8,
    mic_mode: AtomicU8,
    ptt: AtomicBool,
    deafened: AtomicBool,
    apm_cfg: Mutex<ApmConfig>,
    apm_version: AtomicU32,
    bitrate: AtomicU32,
    vad: VadKind,
    input_sel: Mutex<Option<String>>,
    input_version: AtomicU32,
    output_sel: Mutex<Option<String>>,
    shutdown: AtomicBool,
    wake: (Mutex<()>, Condvar),
    events_tx: Sender<VoiceEvent>,
    events_rx: Receiver<VoiceEvent>,
    cap_tx: Sender<CapCmd>,
    play_tx: Sender<PlayCmd>,
    open_tx: Sender<RtResult<()>>,
    open_rx: Receiver<RtResult<()>>,
    keepalive: Mutex<Option<Box<dyn Any + Send>>>,
    stats: Stats,
}

fn state_to_u8(s: MicState) -> u8 {
    match s {
        MicState::Off => 0,
        MicState::Muted => 1,
        MicState::Live => 2,
    }
}
fn state_from_u8(v: u8) -> MicState {
    match v {
        1 => MicState::Muted,
        2 => MicState::Live,
        _ => MicState::Off,
    }
}
fn mode_to_u8(m: MicMode) -> u8 {
    match m {
        MicMode::OpenMic => 0,
        MicMode::VoiceActivation => 1,
        MicMode::PushToTalk => 2,
    }
}
fn mode_from_u8(v: u8) -> MicMode {
    match v {
        0 => MicMode::OpenMic,
        2 => MicMode::PushToTalk,
        _ => MicMode::VoiceActivation,
    }
}

impl Shared {
    fn wake(&self) {
        let _g = self.wake.0.lock();
        self.wake.1.notify_all();
    }

    fn emit(&self, e: VoiceEvent) {
        let _ = self.events_tx.try_send(e);
    }

    fn state(&self) -> MicState {
        state_from_u8(self.mic_state.load(Ordering::Acquire))
    }

    fn set_state(&self, s: MicState) {
        self.mic_state.store(state_to_u8(s), Ordering::Release);
    }

    fn now_us(&self) -> i64 {
        self.start.elapsed().as_micros() as i64
    }

    fn local(&self) -> ParticipantId {
        ParticipantId(self.local.load(Ordering::Relaxed))
    }

    /// Sleep until woken (or `timeout`); `None` waits indefinitely.
    fn park(&self, timeout: Option<Duration>, still_waiting: impl Fn() -> bool) {
        let Ok(mut g) = self.wake.0.lock() else {
            return;
        };
        while still_waiting() && !self.shutdown.load(Ordering::Acquire) {
            match timeout {
                Some(t) => {
                    let _ = self.wake.1.wait_timeout(g, t);
                    return;
                }
                None => match self.wake.1.wait(g) {
                    Ok(ng) => g = ng,
                    Err(_) => return,
                },
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// capture thread
// ---------------------------------------------------------------------------------------------

struct Capture {
    sh: Arc<Shared>,
    cmds: Receiver<CapCmd>,
    source: Option<Box<dyn MicSource>>,
    in_resampler: Option<Resampler>,
    raw: Vec<f32>,
    r48: Vec<f32>,
    pipeline: CapturePipeline,
    tap: Option<RenderTap>,
    out_handle: Option<EngineHandle>,
    tap_resampler: Option<Resampler>,
    tap_raw: Vec<f32>,
    tap_48: Vec<f32>,
    ref_buf: VecDeque<f32>,
    frames_read: u64,
    start_host_us: i64,
    input_version: u32,
    apm_version: u32,
    prev_state: MicState,
    speaking: SpeakingTracker,
    live_frames: u64,
    link_meter: kinora_core::rt::LinkMeter,
}

impl Capture {
    fn drain_cmds(&mut self) {
        while let Ok(CapCmd::Tap { tap, handle }) = self.cmds.try_recv() {
            self.tap_resampler = Resampler::new(tap.sample_rate(), RATE, 1).ok();
            self.tap = Some(tap);
            self.out_handle = Some(handle);
            self.ref_buf.clear();
            self.sync_tap(self.sh.state() == MicState::Live);
        }
    }

    /// The tap costs the output callback a little, so only run it while the AEC needs it.
    fn sync_tap(&mut self, on: bool) {
        let on = on && self.sh.apm_cfg.lock().is_ok_and(|c| c.echo_cancellation);
        if let Some(h) = &self.out_handle {
            h.set_render_tap(on);
        }
        if !on {
            if let Some(t) = &mut self.tap {
                t.clear();
            }
            self.ref_buf.clear();
        }
    }

    fn close_source(&mut self) {
        self.source = None;
        self.in_resampler = None;
        self.raw.clear();
        self.r48.clear();
        self.sync_tap(false);
        if self.speaking.speaking() {
            self.speaking.reset();
            self.sh.emit(VoiceEvent::Speaking {
                participant: self.sh.local(),
                speaking: false,
            });
        }
    }

    /// Open the microphone; reports the result to a waiting `start_capture`.
    fn open_source(&mut self) {
        let sel = self.sh.input_sel.lock().ok().and_then(|s| s.clone());
        self.input_version = self.sh.input_version.load(Ordering::Acquire);
        let mut result = self.sh.mic.open(sel.as_deref());
        if result.is_err() && sel.is_some() {
            // The chosen device is gone: fall back to the system default.
            self.sh.emit(VoiceEvent::DeviceLost {
                kind: DeviceKind::Input,
            });
            if let Ok(mut s) = self.sh.input_sel.lock() {
                *s = None;
            }
            result = self.sh.mic.open(None);
        }
        match result {
            Ok(src) => {
                match Resampler::new(src.sample_rate(), RATE, 1) {
                    Ok(r) => self.in_resampler = Some(r),
                    Err(e) => {
                        self.fail_open(RtError::Other(e.to_string()));
                        return;
                    }
                }
                self.source = Some(src);
                self.frames_read = 0;
                self.start_host_us = (self.sh.host_clock)();
                self.pipeline.reset();
                self.speaking.reset();
                // Reopening an input can leave the mic Live while close_source stopped the tap.
                self.sync_tap(self.sh.state() == MicState::Live);
                let _ = self.sh.open_tx.try_send(Ok(()));
            }
            Err(e) => self.fail_open(e),
        }
    }

    fn fail_open(&mut self, e: RtError) {
        self.sh.set_state(MicState::Off);
        self.sh.emit(VoiceEvent::Error(e.to_string()));
        let _ = self.sh.open_tx.try_send(Err(e));
    }

    fn next_reference(&mut self) -> [f32; FRAME_10MS] {
        let mut r = [0.0f32; FRAME_10MS];
        for slot in &mut r {
            match self.ref_buf.pop_front() {
                Some(v) => *slot = v,
                None => break,
            }
        }
        r
    }

    fn refill_reference(&mut self) {
        let Some(tap) = self.tap.as_mut() else {
            return;
        };
        self.tap_raw.clear();
        tap.drain_into(&mut self.tap_raw);
        if self.tap_raw.is_empty() {
            return;
        }
        self.tap_48.clear();
        match self.tap_resampler.as_mut() {
            Some(rs) => {
                let _ = rs.process(&self.tap_raw, &mut self.tap_48);
            }
            None => self.tap_48.extend_from_slice(&self.tap_raw),
        }
        self.ref_buf.extend(self.tap_48.iter().copied());
        // Never let the reference lag by more than 100 ms (the reader stalled).
        let excess = self.ref_buf.len().saturating_sub(4800);
        self.ref_buf.drain(..excess);
    }

    fn run(&mut self) {
        let sh = Arc::clone(&self.sh);
        while !sh.shutdown.load(Ordering::Acquire) {
            self.drain_cmds();
            let state = sh.state();
            if state == MicState::Off {
                if self.source.is_some() {
                    self.close_source();
                }
                self.prev_state = MicState::Off;
                // Fully blocked: no polling, no device.
                sh.park(None, || sh.state() == MicState::Off && self.cmds.is_empty());
                continue;
            }
            if self.source.is_some()
                && self.input_version != sh.input_version.load(Ordering::Acquire)
            {
                self.close_source();
            }
            if self.source.as_ref().is_some_and(|s| s.is_failed()) {
                sh.emit(VoiceEvent::DeviceLost {
                    kind: DeviceKind::Input,
                });
                if let Ok(mut s) = sh.input_sel.lock() {
                    *s = None;
                }
                self.close_source();
            }
            if self.source.is_none() {
                self.open_source();
                if self.source.is_none() {
                    continue;
                }
            }
            if state != self.prev_state {
                if state == MicState::Live {
                    self.pipeline.reset();
                    self.ref_buf.clear();
                    if let Some(t) = &mut self.tap {
                        t.clear();
                    }
                    self.sync_tap(true);
                } else {
                    self.sync_tap(false);
                    if self.speaking.speaking() {
                        self.speaking.reset();
                        sh.emit(VoiceEvent::Speaking {
                            participant: sh.local(),
                            speaking: false,
                        });
                    }
                }
                self.prev_state = state;
            }
            let v = sh.apm_version.load(Ordering::Acquire);
            if v != self.apm_version {
                self.apm_version = v;
                if let Ok(cfg) = sh.apm_cfg.lock() {
                    self.pipeline.apm_mut().set_config(*cfg);
                }
                self.sync_tap(state == MicState::Live);
            }

            sh.stats.capture_wakeups.fetch_add(1, Ordering::Relaxed);
            self.raw.clear();
            if let Some(src) = self.source.as_mut() {
                src.read(&mut self.raw);
            }
            if let Some(rs) = self.in_resampler.as_mut() {
                let _ = rs.process(&self.raw, &mut self.r48);
            }
            let frames = self.r48.len() / FRAME_10MS;
            if frames == 0 {
                sh.park(Some(Duration::from_millis(5)), || true);
                continue;
            }
            if state == MicState::Live {
                self.refill_reference();
            }
            let mode = mode_from_u8(sh.mic_mode.load(Ordering::Relaxed));
            let ptt = sh.ptt.load(Ordering::Relaxed);
            for k in 0..frames {
                let mut frame_buf = [0.0f32; FRAME_10MS];
                frame_buf.copy_from_slice(&self.r48[k * FRAME_10MS..(k + 1) * FRAME_10MS]);
                let frame = &frame_buf[..];
                let time_us = self.start_host_us + (self.frames_read as i64) * 10_000;
                self.frames_read += 1;
                if state != MicState::Live {
                    sh.stats
                        .frames_dropped_muted
                        .fetch_add(1, Ordering::Relaxed);
                    continue;
                }
                let render = self.next_reference();
                let (info, packet) = self.pipeline.process(frame, &render, time_us, mode, ptt);
                sh.stats.frames_processed.fetch_add(1, Ordering::Relaxed);
                self.live_frames += 1;
                if self.live_frames.is_multiple_of(5) {
                    sh.emit(VoiceEvent::InputLevel(info.level));
                }
                if let Some(s) = self.speaking.update(info.vad && info.gate_open, 10) {
                    sh.emit(VoiceEvent::Speaking {
                        participant: sh.local(),
                        speaking: s,
                    });
                }
                if let Some(mut p) = packet {
                    p.sender = sh.local();
                    let len = p.opus.len() as u64;
                    if sh.transport.send_audio(p).is_ok() {
                        sh.stats.packets_sent.fetch_add(1, Ordering::Relaxed);
                        sh.stats.bytes_sent.fetch_add(len, Ordering::Relaxed);
                    }
                }
                if self.live_frames.is_multiple_of(100) {
                    // Loss over the last seconds, not the lifetime ratio: the FEC the encoder
                    // spends follows the link as it is now, in both directions.
                    let link = sh.transport.stats();
                    let loss = f64::from(self.link_meter.observe(Instant::now(), &link).loss);
                    self.pipeline
                        .set_loss_perc((loss * 100.0 * 2.0).clamp(8.0, 30.0) as u8);
                    if let Some(h) = &self.out_handle {
                        let ms = h.latency().as_millis() as u32 + 20;
                        self.pipeline.apm_mut().set_delay_hint_ms(ms);
                    }
                    let b = sh.bitrate.load(Ordering::Relaxed);
                    self.pipeline.set_bitrate(b);
                }
            }
            self.r48.drain(..frames * FRAME_10MS);
        }
        self.close_source();
    }
}

// ---------------------------------------------------------------------------------------------
// play-out thread
// ---------------------------------------------------------------------------------------------

struct PlayOut {
    aux: kinora_audio::AuxProducer,
    handle: EngineHandle,
    resampler: Resampler,
    channels: u16,
    rate: u32,
    last_underruns: u64,
    fill_ms: u32,
}

fn play_loop(
    sh: Arc<Shared>,
    cmds: Receiver<PlayCmd>,
    audio_rx: Receiver<AudioPacket>,
    fill_ms: u32,
) {
    let mut mixer = Mixer::new(Arc::clone(&sh.codec));
    let mut out: Option<PlayOut> = None;
    let mut block = [0.0f32; FRAME_10MS];
    let mut changes = Vec::new();
    let mut dev: Vec<f32> = Vec::new();
    let mut inter: Vec<f32> = Vec::new();
    let mut health = Instant::now();
    while !sh.shutdown.load(Ordering::Acquire) {
        while let Ok(cmd) = cmds.try_recv() {
            match cmd {
                PlayCmd::Output { aux, handle } => {
                    let ch = aux.channels();
                    let rate = aux.sample_rate();
                    handle.set_voice_active(true);
                    if let Ok(resampler) = Resampler::new(RATE, rate, 1) {
                        out = Some(PlayOut {
                            last_underruns: handle.aux_underruns(),
                            aux,
                            handle,
                            resampler,
                            channels: ch,
                            rate,
                            fill_ms,
                        });
                    }
                }
                PlayCmd::Gain(id, g) => mixer.set_gain(id, g),
                PlayCmd::Deafen(d) => mixer.set_deafened(d),
                PlayCmd::Master(v) => mixer.set_master(v),
                PlayCmd::Remove(id) => mixer.remove(id),
            }
        }
        let active = mixer.needs_tick();
        let timeout = Duration::from_millis(if active { 4 } else { 20 });
        let local = sh.local();
        let handle_pkt = |p: AudioPacket, mixer: &mut Mixer| {
            if p.sender == local {
                return;
            }
            sh.stats.packets_received.fetch_add(1, Ordering::Relaxed);
            mixer.push_packet(&p, sh.now_us());
        };
        match audio_rx.recv_timeout(timeout) {
            Ok(p) => {
                handle_pkt(p, &mut mixer);
                for p in audio_rx.try_iter() {
                    handle_pkt(p, &mut mixer);
                }
            }
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => thread::sleep(timeout),
        }

        if let Some(o) = out.as_mut() {
            // Adapt the fill target after underruns (slow callback / busy machine).
            let u = o.handle.aux_underruns();
            if u > o.last_underruns {
                o.last_underruns = u;
                o.fill_ms = (o.fill_ms + 10).min(80);
            }
            sh.stats.aux_underruns.store(u, Ordering::Relaxed);
            let target = (u64::from(o.rate) * u64::from(o.fill_ms) / 1000) as usize;
            let mut guard = 0;
            while mixer.needs_tick() && o.aux.queued_frames() < target && guard < 12 {
                guard += 1;
                changes.clear();
                mixer.mix(sh.now_us(), &mut block, &mut changes);
                for &(participant, speaking) in &changes {
                    sh.emit(VoiceEvent::Speaking {
                        participant,
                        speaking,
                    });
                }
                dev.clear();
                let _ = o.resampler.process(&block, &mut dev);
                inter.clear();
                remap_channels(&dev, 1, o.channels, &mut inter);
                o.aux.push(&inter);
            }
        } else if mixer.needs_tick() {
            // No output device: keep the jitter state and speaking indicators running.
            changes.clear();
            mixer.mix(sh.now_us(), &mut block, &mut changes);
            for &(participant, speaking) in &changes {
                sh.emit(VoiceEvent::Speaking {
                    participant,
                    speaking,
                });
            }
            thread::sleep(Duration::from_millis(8));
        }

        if health.elapsed() >= Duration::from_millis(250) {
            health = Instant::now();
            sh.stats
                .plc_frames
                .store(mixer.plc_frames(), Ordering::Relaxed);
            sh.stats
                .jitter_target_x10
                .store((mixer.max_target_ms() * 10.0) as u32, Ordering::Relaxed);
            if out.as_ref().is_some_and(|o| o.handle.is_failed()) {
                out = None;
                sh.emit(VoiceEvent::DeviceLost {
                    kind: DeviceKind::Output,
                });
                if let Ok(mut s) = sh.output_sel.lock() {
                    *s = None;
                }
                match sh.out.open(None) {
                    Ok(o) => {
                        install_output(&sh, o);
                    }
                    Err(e) => sh.emit(VoiceEvent::Error(format!("output lost: {e}"))),
                }
            }
        }
    }
    if let Some(o) = out {
        o.handle.set_voice_active(false);
    }
}

/// Hand a freshly opened output to both threads and keep the device alive.
fn install_output(sh: &Arc<Shared>, o: VoiceOutput) {
    let VoiceOutput {
        aux,
        tap,
        handle,
        device_id,
        keepalive,
    } = o;
    let _ = sh.cap_tx.send(CapCmd::Tap {
        tap,
        handle: handle.clone(),
    });
    let _ = device_id;
    let _ = sh.play_tx.send(PlayCmd::Output { aux, handle });
    sh.wake();
    if let Ok(mut k) = sh.keepalive.lock() {
        *k = Some(keepalive);
    }
}

// ---------------------------------------------------------------------------------------------
// public engine
// ---------------------------------------------------------------------------------------------

pub struct RtVoiceEngine {
    sh: Arc<Shared>,
    threads: Mutex<Vec<thread::JoinHandle<()>>>,
}

impl fmt::Debug for RtVoiceEngine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RtVoiceEngine")
            .field("mic", &self.sh.state())
            .finish_non_exhaustive()
    }
}

impl RtVoiceEngine {
    /// Build an engine on explicit backends (tests, or an app-provided output).
    pub fn new(
        transport: Arc<dyn MediaTransport>,
        mic: Arc<dyn MicBackend>,
        out: Arc<dyn OutputBackend>,
        cfg: VoiceConfig,
    ) -> RtResult<Self> {
        Self::with_codec(transport, mic, out, Arc::new(RopusCodec), cfg)
    }

    pub fn with_codec(
        transport: Arc<dyn MediaTransport>,
        mic: Arc<dyn MicBackend>,
        out: Arc<dyn OutputBackend>,
        codec: Arc<dyn VoiceCodec>,
        cfg: VoiceConfig,
    ) -> RtResult<Self> {
        let (events_tx, events_rx) = bounded(512);
        let (cap_tx, cap_rx) = unbounded();
        let (play_tx, play_rx) = unbounded();
        let (open_tx, open_rx) = bounded(4);
        let start = Instant::now();
        let sh = Arc::new(Shared {
            transport,
            mic,
            out,
            codec,
            start,
            host_clock: Box::new(move || start.elapsed().as_micros() as i64),
            local: AtomicU8::new(cfg.local.0),
            mic_state: AtomicU8::new(0),
            mic_mode: AtomicU8::new(mode_to_u8(cfg.mic_mode)),
            ptt: AtomicBool::new(false),
            deafened: AtomicBool::new(false),
            apm_cfg: Mutex::new(cfg.apm),
            apm_version: AtomicU32::new(0),
            bitrate: AtomicU32::new(cfg.bitrate_bps),
            vad: cfg.vad,
            input_sel: Mutex::new(None),
            input_version: AtomicU32::new(0),
            output_sel: Mutex::new(None),
            shutdown: AtomicBool::new(false),
            wake: (Mutex::new(()), Condvar::new()),
            events_tx,
            events_rx,
            cap_tx,
            play_tx,
            open_tx,
            open_rx,
            keepalive: Mutex::new(None),
            stats: Stats::default(),
        });
        let pipeline = CapturePipeline::new(
            sh.codec.as_ref(),
            Box::new(SonoraApm::new(cfg.apm)),
            sh.vad.build(),
            cfg.local,
            cfg.bitrate_bps,
        )
        .map_err(|e| RtError::Other(e.to_string()))?;
        let mut pipeline = pipeline;
        pipeline.set_dtx(cfg.dtx);
        let mut capture = Capture {
            sh: Arc::clone(&sh),
            cmds: cap_rx,
            source: None,
            in_resampler: None,
            raw: Vec::new(),
            r48: Vec::new(),
            pipeline,
            tap: None,
            out_handle: None,
            tap_resampler: None,
            tap_raw: Vec::new(),
            tap_48: Vec::new(),
            ref_buf: VecDeque::new(),
            frames_read: 0,
            start_host_us: 0,
            input_version: 0,
            apm_version: 0,
            prev_state: MicState::Off,
            speaking: SpeakingTracker::new(),
            live_frames: 0,
            link_meter: kinora_core::rt::LinkMeter::default(),
        };
        let mut threads = Vec::new();
        threads.push(
            thread::Builder::new()
                .name("kinora-voice-capture".into())
                .spawn(move || capture.run())
                .map_err(|e| RtError::Other(e.to_string()))?,
        );
        let (sh2, audio_rx, fill) = (
            Arc::clone(&sh),
            sh.transport.audio_rx(),
            cfg.playout_fill_ms.clamp(10, 80),
        );
        threads.push(
            thread::Builder::new()
                .name("kinora-voice-play".into())
                .spawn(move || play_loop(sh2, play_rx, audio_rx, fill))
                .map_err(|e| RtError::Other(e.to_string()))?,
        );
        let engine = Self {
            sh,
            threads: Mutex::new(threads),
        };
        engine.set_master_volume(cfg.master_volume);
        match engine.sh.out.open(None) {
            Ok(o) => install_output(&engine.sh, o),
            Err(e) => engine
                .sh
                .emit(VoiceEvent::Error(format!("no audio output: {e}"))),
        }
        Ok(engine)
    }

    /// Real devices (cpal), or the fake microphone when `KINORA_FAKE_MIC` is set.
    pub fn with_system_devices(
        transport: Arc<dyn MediaTransport>,
        mut cfg: VoiceConfig,
    ) -> RtResult<Self> {
        let mic: Arc<dyn MicBackend> = match FakeMicBackend::from_env() {
            Some(f) => {
                // A synthetic tone is not speech to the VAD, and has nothing to echo-cancel.
                cfg.vad = VadKind::Energy;
                cfg.dtx = false;
                Arc::new(f)
            }
            None => Arc::new(CpalMicBackend),
        };
        Self::new(transport, mic, Arc::new(CpalOutputBackend), cfg)
    }

    pub fn mic_state(&self) -> MicState {
        self.sh.state()
    }

    pub fn set_local_participant(&self, id: ParticipantId) {
        self.sh.local.store(id.0, Ordering::Relaxed);
    }

    /// Master voice volume (0..=2), separate from the movie volume.
    pub fn set_master_volume(&self, v: f32) {
        let _ = self.sh.play_tx.send(PlayCmd::Master(v));
        self.sh.wake();
    }

    /// A participant left: drop their jitter buffer and decoder.
    pub fn remove_participant(&self, id: ParticipantId) {
        let _ = self.sh.play_tx.send(PlayCmd::Remove(id));
        self.sh.wake();
    }

    pub fn set_apm_config(&self, cfg: ApmConfig) {
        if let Ok(mut c) = self.sh.apm_cfg.lock() {
            *c = cfg;
        }
        self.sh.apm_version.fetch_add(1, Ordering::AcqRel);
        self.sh.wake();
    }

    pub fn set_bitrate(&self, bps: u32) {
        self.sh.bitrate.store(
            bps.clamp(consts::VOICE_BITRATE_MIN_BPS, consts::VOICE_BITRATE_MAX_BPS),
            Ordering::Relaxed,
        );
    }

    pub fn stats(&self) -> VoiceStats {
        let s = &self.sh.stats;
        VoiceStats {
            packets_sent: s.packets_sent.load(Ordering::Relaxed),
            bytes_sent: s.bytes_sent.load(Ordering::Relaxed),
            packets_received: s.packets_received.load(Ordering::Relaxed),
            plc_frames: s.plc_frames.load(Ordering::Relaxed),
            aux_underruns: s.aux_underruns.load(Ordering::Relaxed),
            jitter_target_ms: s.jitter_target_x10.load(Ordering::Relaxed) as f32 / 10.0,
            frames_processed: s.frames_processed.load(Ordering::Relaxed),
            frames_dropped_muted: s.frames_dropped_muted.load(Ordering::Relaxed),
            capture_wakeups: s.capture_wakeups.load(Ordering::Relaxed),
        }
    }
}

impl Drop for RtVoiceEngine {
    fn drop(&mut self) {
        self.sh.shutdown.store(true, Ordering::Release);
        self.sh.wake();
        if let Ok(mut t) = self.threads.lock() {
            for h in t.drain(..) {
                let _ = h.join();
            }
        }
        if let Ok(mut k) = self.sh.keepalive.lock() {
            *k = None;
        }
    }
}

impl VoiceEngine for RtVoiceEngine {
    fn start_capture(&self) -> RtResult<()> {
        if self.sh.state() != MicState::Off {
            return Ok(());
        }
        while self.sh.open_rx.try_recv().is_ok() {}
        self.sh.set_state(MicState::Muted);
        self.sh.wake();
        match self.sh.open_rx.recv_timeout(Duration::from_secs(8)) {
            Ok(r) => r,
            Err(_) => {
                self.sh.set_state(MicState::Off);
                Err(RtError::Other("microphone did not open".into()))
            }
        }
    }

    fn stop_capture(&self) {
        self.sh.set_state(MicState::Off);
        self.sh.wake();
    }

    fn set_mic_state(&self, state: MicState) {
        self.sh.set_state(state);
        self.sh.wake();
    }

    fn set_mic_mode(&self, mode: MicMode) {
        self.sh.mic_mode.store(mode_to_u8(mode), Ordering::Relaxed);
    }

    fn set_ptt_held(&self, held: bool) {
        self.sh.ptt.store(held, Ordering::Relaxed);
    }

    fn set_participant_gain(&self, participant: ParticipantId, gain: f32) {
        let _ = self.sh.play_tx.send(PlayCmd::Gain(participant, gain));
        self.sh.wake();
    }

    fn set_deafened(&self, deafened: bool) {
        self.sh.deafened.store(deafened, Ordering::Relaxed);
        let _ = self.sh.play_tx.send(PlayCmd::Deafen(deafened));
        self.sh.wake();
    }

    fn events(&self) -> Receiver<VoiceEvent> {
        self.sh.events_rx.clone()
    }

    fn list_devices(&self, kind: DeviceKind) -> RtResult<Vec<DeviceInfo>> {
        match kind {
            DeviceKind::Input => self.sh.mic.list(),
            DeviceKind::Output => self.sh.out.list(),
            DeviceKind::Camera => Err(RtError::Unsupported("cameras are listed by W3".into())),
        }
    }

    fn select_device(&self, kind: DeviceKind, id: Option<String>) -> RtResult<()> {
        match kind {
            DeviceKind::Input => {
                if let Some(wanted) = id.as_deref()
                    && let Ok(list) = self.sh.mic.list()
                    && !crate::backend::selection_exists(&list, wanted, DeviceKind::Input)
                {
                    return Err(RtError::NoDevice(wanted.to_string()));
                }
                if let Ok(mut s) = self.sh.input_sel.lock() {
                    *s = id;
                }
                self.sh.input_version.fetch_add(1, Ordering::AcqRel);
                self.sh.wake();
                Ok(())
            }
            DeviceKind::Output => {
                let o = self.sh.out.open(id.as_deref())?;
                if let Ok(mut s) = self.sh.output_sel.lock() {
                    *s = id;
                }
                install_output(&self.sh, o);
                Ok(())
            }
            DeviceKind::Camera => Err(RtError::Unsupported("cameras are selected by W3".into())),
        }
    }
}
