//! Threaded demux + decode pipeline with bounded queues, backpressure and seek generations.
//!
//! ```text
//!  demux thread --(Item queue)--> video decode thread --(Stamped<VideoFrame>, ~8)--> consumer
//!        \--------(Item queue)--> audio decode thread --(Stamped<AudioChunk>, ~0.5 s)--> consumer
//! ```
//!
//! * Every bounded `send` is a loop with a short timeout that re-checks the stop flag and the
//!   current serial, so a blocked thread notices `seek`/`stop` within ~10 ms.
//! * `seek` bumps the shared *serial*, drains the output queues, and sends the command to the
//!   demuxer, which repositions the source and injects an in-band `Flush` item into both packet
//!   queues. Decoders skip packets of an older serial and tag every output with their serial, so
//!   the consumer can also discard stale items (`Stamped::serial != Pipeline::serial()`).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, RecvTimeoutError, SendTimeoutError, Sender};
use kinora_core::{AudioChunk, MediaInfo, Micros, VideoFrame};

use crate::error::{MediaError, Result};
use crate::source::{AudioDecoder, AudioTarget, MediaSource, Packet, StreamKind, VideoDecoder};

const POLL: Duration = Duration::from_millis(10);
/// Generation of the first packets; fixed so late-starting threads cannot adopt a newer one.
const INITIAL_SERIAL: u64 = 1;

/// Queue sizing.
#[derive(Debug, Clone, Copy)]
pub struct PipelineConfig {
    /// Decoded video frames buffered ahead of the consumer.
    pub video_frames: usize,
    /// Decoded audio buffered ahead of the consumer, in milliseconds.
    pub audio_ms: u32,
    /// Compressed packets buffered between demuxer and each decoder.
    pub video_packets: usize,
    pub audio_packets: usize,
}

impl Default for PipelineConfig {
    fn default() -> Self {
        Self {
            video_frames: 8,
            audio_ms: 500,
            video_packets: 32,
            audio_packets: 64,
        }
    }
}

/// An output item tagged with the seek generation that produced it.
#[derive(Debug, Clone)]
pub struct Stamped<T> {
    pub serial: u64,
    pub item: T,
}

/// Out-of-band notifications from the pipeline threads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PipelineEvent {
    /// Fatal or seek error, ready to show to the user.
    Error(String),
    /// The video decoder emitted its last frame for `serial`.
    VideoEnded { serial: u64 },
    /// The audio decoder emitted its last chunk for `serial`.
    AudioEnded { serial: u64 },
}

impl PipelineEvent {
    /// The matching `kinora_core::Event`, for error notifications.
    pub fn to_core(&self) -> Option<kinora_core::Event> {
        match self {
            Self::Error(e) => Some(kinora_core::Event::Error(e.clone())),
            _ => None,
        }
    }
}

enum Item {
    Packet(Packet),
    Flush {
        serial: u64,
        discard_before: Option<Micros>,
    },
    Eof {
        serial: u64,
    },
}

enum Cmd {
    Seek {
        serial: u64,
        to: Micros,
        exact: bool,
    },
    Stop,
}

/// State shared by all pipeline threads.
struct Shared {
    serial: AtomicU64,
    stop: AtomicBool,
    events: Sender<PipelineEvent>,
}

impl Shared {
    fn serial(&self) -> u64 {
        self.serial.load(Ordering::Acquire)
    }
    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }
    fn emit(&self, e: PipelineEvent) {
        let _ = self.events.send(e);
    }
}

/// Send, retrying until `abort()` says to give up. Returns whether the message was delivered.
fn send_until<T>(tx: &Sender<T>, mut msg: T, abort: impl Fn() -> bool) -> bool {
    loop {
        match tx.send_timeout(msg, POLL) {
            Ok(()) => return true,
            Err(SendTimeoutError::Timeout(m)) => {
                if abort() {
                    return false;
                }
                msg = m;
            }
            Err(SendTimeoutError::Disconnected(_)) => return false,
        }
    }
}

/// A running demux/decode pipeline. Dropping it stops and joins all threads.
#[derive(Debug)]
pub struct Pipeline {
    info: MediaInfo,
    shared: Arc<Shared>,
    cmd_tx: Sender<Cmd>,
    video_rx: Receiver<Stamped<VideoFrame>>,
    audio_rx: Receiver<Stamped<AudioChunk>>,
    events_rx: Receiver<PipelineEvent>,
    has_video: bool,
    has_audio: bool,
    threads: Vec<JoinHandle<()>>,
}

impl std::fmt::Debug for Shared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Shared")
            .field("serial", &self.serial())
            .finish_non_exhaustive()
    }
}

impl Pipeline {
    /// Start the pipeline on `source` with the default queue sizes.
    pub fn start(source: Box<dyn MediaSource>, target: AudioTarget) -> Result<Self> {
        Self::start_with(source, target, PipelineConfig::default())
    }

    pub fn start_with(
        mut source: Box<dyn MediaSource>,
        target: AudioTarget,
        cfg: PipelineConfig,
    ) -> Result<Self> {
        let info = source.info().clone();
        let video_dec = source.video_decoder()?;
        let audio_dec = source.audio_decoder(target)?;

        let (events_tx, events_rx) = crossbeam_channel::unbounded();
        let shared = Arc::new(Shared {
            serial: AtomicU64::new(INITIAL_SERIAL),
            stop: AtomicBool::new(false),
            events: events_tx,
        });
        let (cmd_tx, cmd_rx) = crossbeam_channel::unbounded();
        let (video_tx, video_rx) = crossbeam_channel::bounded(cfg.video_frames.max(1));
        // Chunks are typically ~1024 frames; size the queue to hold `audio_ms` of those.
        let audio_cap = ((u64::from(target.sample_rate) * u64::from(cfg.audio_ms) / 1000 / 1024)
            as usize)
            .max(2);
        let (audio_tx, audio_rx) = crossbeam_channel::bounded(audio_cap);

        let has_video = video_dec.is_some();
        let has_audio = audio_dec.is_some();
        let mut threads = Vec::new();
        let spawn = |name: &str, f: Box<dyn FnOnce() + Send>| -> Result<JoinHandle<()>> {
            Ok(std::thread::Builder::new().name(name.into()).spawn(f)?)
        };

        let mut vq_tx = None;
        if let Some(dec) = video_dec {
            let (tx, rx) = crossbeam_channel::bounded(cfg.video_packets.max(1));
            vq_tx = Some(tx);
            let sh = Arc::clone(&shared);
            threads.push(spawn(
                "kinora-video-dec",
                Box::new(move || video_loop(dec, rx, video_tx, sh)),
            )?);
        }
        let mut aq_tx = None;
        if let Some(dec) = audio_dec {
            let (tx, rx) = crossbeam_channel::bounded(cfg.audio_packets.max(1));
            aq_tx = Some(tx);
            let sh = Arc::clone(&shared);
            threads.push(spawn(
                "kinora-audio-dec",
                Box::new(move || audio_loop(dec, rx, audio_tx, sh)),
            )?);
        }
        let sh = Arc::clone(&shared);
        let demux = spawn(
            "kinora-demux",
            Box::new(move || demux_loop(source, cmd_rx, vq_tx, aq_tx, sh)),
        );
        match demux {
            Ok(h) => threads.push(h),
            Err(e) => {
                shared.stop.store(true, Ordering::Release);
                for t in threads {
                    let _ = t.join();
                }
                return Err(e);
            }
        }

        Ok(Self {
            info,
            shared,
            cmd_tx,
            video_rx,
            audio_rx,
            events_rx,
            has_video,
            has_audio,
            threads,
        })
    }

    pub fn info(&self) -> &MediaInfo {
        &self.info
    }

    pub fn has_video(&self) -> bool {
        self.has_video
    }

    pub fn has_audio(&self) -> bool {
        self.has_audio
    }

    /// Current generation. Output with a different serial is stale and must be dropped.
    pub fn serial(&self) -> u64 {
        self.shared.serial()
    }

    /// Raw video queue (items may be stale; compare `serial` with [`Self::serial`]).
    pub fn video_rx(&self) -> &Receiver<Stamped<VideoFrame>> {
        &self.video_rx
    }

    /// Raw audio queue (items may be stale; compare `serial` with [`Self::serial`]).
    pub fn audio_rx(&self) -> &Receiver<Stamped<AudioChunk>> {
        &self.audio_rx
    }

    pub fn events(&self) -> &Receiver<PipelineEvent> {
        &self.events_rx
    }

    /// Next non-stale video frame, waiting up to `timeout`.
    pub fn recv_video_timeout(&self, timeout: Duration) -> Option<VideoFrame> {
        recv_fresh(&self.video_rx, &self.shared, timeout)
    }

    /// Next non-stale audio chunk, waiting up to `timeout`.
    pub fn recv_audio_timeout(&self, timeout: Duration) -> Option<AudioChunk> {
        recv_fresh(&self.audio_rx, &self.shared, timeout)
    }

    /// Reposition playback. Flushes both output queues, bumps the serial (returned) and tells the
    /// demuxer to seek. Output produced before the call is never delivered as fresh.
    pub fn seek(&self, to: Micros, exact: bool) -> u64 {
        let serial = self.shared.serial.fetch_add(1, Ordering::AcqRel) + 1;
        while self.video_rx.try_recv().is_ok() {}
        while self.audio_rx.try_recv().is_ok() {}
        let _ = self.cmd_tx.send(Cmd::Seek { serial, to, exact });
        serial
    }

    /// Stop all threads and wait for them. Idempotent.
    pub fn stop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        let _ = self.cmd_tx.send(Cmd::Stop);
        for t in self.threads.drain(..) {
            if t.join().is_err() {
                tracing::error!("pipeline thread panicked");
            }
        }
    }
}

impl Drop for Pipeline {
    fn drop(&mut self) {
        self.stop();
    }
}

fn recv_fresh<T>(rx: &Receiver<Stamped<T>>, sh: &Shared, timeout: Duration) -> Option<T> {
    let deadline = Instant::now() + timeout;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left) {
            Ok(s) if s.serial == sh.serial() => return Some(s.item),
            Ok(_) => continue,
            Err(_) => return None,
        }
    }
}

fn demux_loop(
    mut source: Box<dyn MediaSource>,
    cmd_rx: Receiver<Cmd>,
    vq: Option<Sender<Item>>,
    aq: Option<Sender<Item>>,
    sh: Arc<Shared>,
) {
    let mut serial = INITIAL_SERIAL;
    let mut eof = false;
    let mut pending: Option<(u64, Micros, bool)> = None;
    let mut stopping = false;
    fn apply(c: Cmd, pending: &mut Option<(u64, Micros, bool)>, stopping: &mut bool) {
        match c {
            Cmd::Seek { serial, to, exact } => *pending = Some((serial, to, exact)), // newest wins
            Cmd::Stop => *stopping = true,
        }
    }

    let broadcast = |make: &dyn Fn() -> Item| {
        for q in [&vq, &aq].into_iter().flatten() {
            send_until(q, make(), || sh.stopped());
        }
    };

    loop {
        while let Ok(c) = cmd_rx.try_recv() {
            apply(c, &mut pending, &mut stopping);
        }
        if stopping || sh.stopped() {
            break;
        }
        if let Some((s, to, exact)) = pending.take() {
            if let Err(e) = source.seek(to, exact) {
                sh.emit(PipelineEvent::Error(e.to_string()));
            }
            serial = s;
            eof = false;
            broadcast(&|| Item::Flush {
                serial: s,
                discard_before: exact.then_some(to),
            });
            continue;
        }
        if eof {
            if let Ok(c) = cmd_rx.recv_timeout(Duration::from_millis(20)) {
                apply(c, &mut pending, &mut stopping);
            }
            continue;
        }
        match source.read_packet() {
            Ok(Some(p)) => {
                let q = match p.stream {
                    StreamKind::Video => &vq,
                    StreamKind::Audio => &aq,
                };
                if let Some(q) = q {
                    // Abort the blocked send when a command arrives; a seek makes the packet moot.
                    send_until(q, Item::Packet(p), || sh.stopped() || !cmd_rx.is_empty());
                }
            }
            Ok(None) => {
                eof = true;
                broadcast(&|| Item::Eof { serial });
            }
            Err(e) => {
                sh.emit(PipelineEvent::Error(e.to_string()));
                eof = true;
                broadcast(&|| Item::Eof { serial });
            }
        }
    }
}

fn next_item(rx: &Receiver<Item>, sh: &Shared) -> Option<Item> {
    loop {
        match rx.recv_timeout(POLL) {
            Ok(i) => return Some(i),
            Err(RecvTimeoutError::Timeout) => {
                if sh.stopped() {
                    return None;
                }
            }
            Err(RecvTimeoutError::Disconnected) => return None,
        }
    }
}

fn video_loop(
    mut dec: Box<dyn VideoDecoder>,
    rx: Receiver<Item>,
    tx: Sender<Stamped<VideoFrame>>,
    sh: Arc<Shared>,
) {
    let mut serial = INITIAL_SERIAL;
    let mut discard: Option<Micros> = None;
    let mut out = Vec::new();
    while let Some(item) = next_item(&rx, &sh) {
        out.clear();
        let mut ended = false;
        match item {
            Item::Flush {
                serial: s,
                discard_before,
            } => {
                dec.flush();
                serial = s;
                discard = discard_before;
                continue;
            }
            Item::Packet(p) => {
                if sh.serial() != serial {
                    continue;
                }
                if let Err(e) = dec.decode(p, &mut out) {
                    tracing::warn!("video decode error: {e}");
                }
            }
            Item::Eof { serial: s } => {
                if s != serial {
                    continue;
                }
                ended = true;
                if let Err(e) = dec.drain(&mut out) {
                    tracing::warn!("video drain error: {e}");
                }
            }
        }
        for f in out.drain(..) {
            if discard.is_some_and(|d| f.pts < d) {
                continue;
            }
            if !send_until(&tx, Stamped { serial, item: f }, || {
                sh.stopped() || sh.serial() != serial
            }) {
                break;
            }
        }
        if ended && sh.serial() == serial {
            sh.emit(PipelineEvent::VideoEnded { serial });
        }
    }
}

fn audio_loop(
    mut dec: Box<dyn AudioDecoder>,
    rx: Receiver<Item>,
    tx: Sender<Stamped<AudioChunk>>,
    sh: Arc<Shared>,
) {
    let mut serial = INITIAL_SERIAL;
    let mut discard: Option<Micros> = None;
    let mut out = Vec::new();
    while let Some(item) = next_item(&rx, &sh) {
        out.clear();
        let mut ended = false;
        match item {
            Item::Flush {
                serial: s,
                discard_before,
            } => {
                dec.flush();
                serial = s;
                discard = discard_before;
                continue;
            }
            Item::Packet(p) => {
                if sh.serial() != serial {
                    continue;
                }
                if let Err(e) = dec.decode(p, &mut out) {
                    tracing::warn!("audio decode error: {e}");
                }
            }
            Item::Eof { serial: s } => {
                if s != serial {
                    continue;
                }
                ended = true;
                if let Err(e) = dec.drain(&mut out) {
                    tracing::warn!("audio drain error: {e}");
                }
            }
        }
        for mut c in out.drain(..) {
            if let Some(d) = discard
                && !trim_chunk(&mut c, d)
            {
                continue;
            }
            if !send_until(&tx, Stamped { serial, item: c }, || {
                sh.stopped() || sh.serial() != serial
            }) {
                break;
            }
        }
        if ended && sh.serial() == serial {
            sh.emit(PipelineEvent::AudioEnded { serial });
        }
    }
}

/// Drop the part of `c` that lies before `start`. Returns false if nothing remains.
fn trim_chunk(c: &mut AudioChunk, start: Micros) -> bool {
    if c.pts >= start {
        return true;
    }
    let ch = usize::from(c.channels.max(1));
    let rate = u128::from(c.sample_rate);
    let skip_frames = (((start - c.pts) as u128 * rate).div_ceil(1_000_000)) as usize;
    let skip = skip_frames * ch;
    if skip >= c.samples.len() {
        return false;
    }
    c.samples.drain(..skip);
    c.pts += (skip_frames as u128 * 1_000_000 / u128::from(c.sample_rate)) as Micros;
    true
}

impl Pipeline {
    /// Convenience: block until both decoders reported the end of the current serial, or timeout.
    /// Frames/chunks must be consumed concurrently or the decoders will stay blocked.
    pub fn wait_ended(&self, timeout: Duration) -> Result<()> {
        let deadline = Instant::now() + timeout;
        let (mut v, mut a) = (!self.has_video, !self.has_audio);
        while !(v && a) {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.events_rx.recv_timeout(left) {
                Ok(PipelineEvent::VideoEnded { serial }) if serial == self.serial() => v = true,
                Ok(PipelineEvent::AudioEnded { serial }) if serial == self.serial() => a = true,
                Ok(PipelineEvent::Error(e)) => return Err(MediaError::Decode(e)),
                Ok(_) => {}
                Err(_) => {
                    return Err(MediaError::Decode(
                        "timed out waiting for end of stream".into(),
                    ));
                }
            }
        }
        Ok(())
    }
}
