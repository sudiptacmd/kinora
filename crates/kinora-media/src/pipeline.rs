//! Threaded demux + decode pipeline with bounded queues, backpressure and seek generations.
//!
//! ```text
//!  demux thread --(Item queue)--> video decode thread --(Stamped<VideoFrame>, ~8)--> consumer
//!        \--------(Item queue)--> audio decode thread --(Stamped<AudioChunk>, ~0.5 s)--> consumer
//!         \-------(Item queue)--> subtitle thread ------(SubtitleEvent, bounded)------> consumer
//! ```
//!
//! * Queue waits block until data, a control message, or shutdown. A seek also frees space in
//!   the output queues so a blocked decoder can drop its stale output.
//! * `seek` bumps the shared *serial*, drains the output queues, and sends the command to the
//!   demuxer, which repositions the source and injects an in-band `Flush` item into every packet
//!   queue. Decoders skip packets of an older serial and tag every output with their serial, so
//!   the consumer can also discard stale items (`Stamped::serial != Pipeline::serial()`).
//! * Track switches ride the same in-band mechanism: the new decoder travels through the packet
//!   queue (`Swap*` items) just before the `Flush` of a seek to the current position, so
//!   playback continues seamlessly at the same position on the new track. Switching subtitles
//!   needs no seek; stale cues are filtered by a separate subtitle generation.
//! * Blocking network reads are aborted through the source's [`InterruptHandle`]: `stop` aborts
//!   permanently, `seek` aborts only the read in flight.

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, TrySendError, select_biased};
use kinora_core::{AudioChunk, MediaInfo, Micros, SubtitleEvent, TrackKind, VideoFrame};

use crate::error::{MediaError, Result};
use crate::source::{
    AudioDecoder, AudioTarget, InterruptHandle, MediaSource, Packet, StreamKind, SubtitleDecoder,
    TrackSwitch, VideoDecoder,
};

/// Generation of the first packets; fixed so late-starting threads cannot adopt a newer one.
const INITIAL_SERIAL: u64 = 1;
/// Frame duration assumed when the container does not report a frame rate.
const DEFAULT_FRAME_US: Micros = 33_333;
const NO_POS: i64 = i64::MIN;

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
    /// Decoded subtitle cues buffered ahead of the consumer. When full the oldest cue is
    /// dropped, so a consumer that ignores subtitles can never stall playback.
    pub subtitle_events: usize,
    /// Compressed subtitle packets buffered between demuxer and the subtitle decoder.
    pub subtitle_packets: usize,
}

impl Default for PipelineConfig {
    fn default() -> Self {
        Self {
            video_frames: 8,
            audio_ms: 500,
            video_packets: 32,
            audio_packets: 64,
            subtitle_events: 256,
            subtitle_packets: 64,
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
    /// Network buffering state: `Buffering(0)` when a read stalls (rebuffering started),
    /// `Buffering(100)` when data flows again.
    Buffering(u8),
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
        /// Drop output (frames/samples) before this position.
        discard_before: Option<Micros>,
        /// Video only: deliver just the last frame before this position (frame step back),
        /// then continue normally. Overrides `discard_before` for video.
        hold_before: Option<Micros>,
    },
    Eof {
        serial: u64,
    },
    SwapVideo(Option<Box<dyn VideoDecoder>>),
    SwapAudio(Option<Box<dyn AudioDecoder>>),
    SwapSubtitle(Option<Box<dyn SubtitleDecoder>>, u64),
}

#[derive(Debug, Clone, Copy)]
struct SeekReq {
    serial: u64,
    to: Micros,
    exact: bool,
    hold: Option<Micros>,
    audio_discard: Option<Micros>,
}

enum Cmd {
    Seek(SeekReq),
    Select {
        kind: TrackKind,
        index: Option<u32>,
        /// Audio/video: seek to the current position so the new track starts there.
        seek: Option<(u64, Micros)>,
        sub_gen: u64,
    },
}

/// A cue stamped with both generations that can invalidate it.
struct SubStamped {
    serial: u64,
    gen_: u64,
    event: SubtitleEvent,
}

/// State shared by all pipeline threads.
struct Shared {
    serial: AtomicU64,
    /// Bumped when the subtitle track changes without a seek.
    sub_gen: AtomicU64,
    stop: AtomicBool,
    shutdown: Receiver<()>,
    events: Sender<PipelineEvent>,
    /// Selected track ids (`-1` = none), indexed by [`kind_slot`].
    selected: [AtomicI64; 3],
    sub_header: Mutex<Option<String>>,
    last_video_pts: AtomicI64,
    last_audio_end: AtomicI64,
}

fn kind_slot(k: &TrackKind) -> usize {
    match k {
        TrackKind::Video => 0,
        TrackKind::Audio => 1,
        TrackKind::Subtitle => 2,
    }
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
    fn set_selected(&self, kind: &TrackKind, id: Option<u32>) {
        self.selected[kind_slot(kind)].store(id.map_or(-1, i64::from), Ordering::Release);
    }

    fn send<T>(&self, tx: &Sender<T>, msg: T) -> bool {
        select_biased! {
            recv(self.shutdown) -> _ => false,
            send(tx, msg) -> result => result.is_ok(),
        }
    }
}

/// A running demux/decode pipeline. Dropping it stops and joins all threads.
#[derive(Debug)]
pub struct Pipeline {
    info: MediaInfo,
    shared: Arc<Shared>,
    cmd_tx: Sender<Cmd>,
    shutdown: Option<Sender<()>>,
    video_rx: Receiver<Stamped<VideoFrame>>,
    audio_rx: Receiver<Stamped<AudioChunk>>,
    sub_rx: Receiver<SubStamped>,
    events_rx: Receiver<PipelineEvent>,
    interrupt: Option<InterruptHandle>,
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

impl std::fmt::Debug for SubStamped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SubStamped")
            .field("serial", &self.serial)
            .field("event", &self.event)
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
        let has_track = |k: TrackKind| info.tracks.iter().any(|t| t.kind == k);
        let (events_tx, events_rx) = crossbeam_channel::unbounded();
        source.set_event_sink(events_tx.clone());
        let interrupt = source.interrupt_handle();
        let video_dec = source.video_decoder()?;
        let audio_dec = source.audio_decoder(target)?;
        let sub_dec = source.subtitle_decoder()?;

        let (shutdown, stopped) = crossbeam_channel::bounded(0);
        let shared = Arc::new(Shared {
            serial: AtomicU64::new(INITIAL_SERIAL),
            sub_gen: AtomicU64::new(0),
            stop: AtomicBool::new(false),
            shutdown: stopped,
            events: events_tx,
            selected: [
                AtomicI64::new(
                    source
                        .selected_track(TrackKind::Video)
                        .map_or(-1, i64::from),
                ),
                AtomicI64::new(
                    source
                        .selected_track(TrackKind::Audio)
                        .map_or(-1, i64::from),
                ),
                AtomicI64::new(
                    source
                        .selected_track(TrackKind::Subtitle)
                        .map_or(-1, i64::from),
                ),
            ],
            sub_header: Mutex::new(None),
            last_video_pts: AtomicI64::new(NO_POS),
            last_audio_end: AtomicI64::new(NO_POS),
        });
        let (cmd_tx, cmd_rx) = crossbeam_channel::unbounded();
        let (video_tx, video_rx) = crossbeam_channel::bounded(cfg.video_frames.max(1));
        // Chunks are typically ~1024 frames; size the queue to hold `audio_ms` of those.
        let audio_cap = ((u64::from(target.sample_rate) * u64::from(cfg.audio_ms) / 1000 / 1024)
            as usize)
            .max(2);
        let (audio_tx, audio_rx) = crossbeam_channel::bounded(audio_cap);
        let (sub_tx, sub_rx) = crossbeam_channel::bounded(cfg.subtitle_events.max(1));

        let has_video = video_dec.is_some();
        let has_audio = audio_dec.is_some();
        let mut threads = Vec::new();
        let spawn = |name: &str, f: Box<dyn FnOnce() + Send>| -> Result<JoinHandle<()>> {
            Ok(std::thread::Builder::new().name(name.into()).spawn(f)?)
        };

        // Any failure below must stop the threads spawned so far.
        let fail =
            |shutdown: Sender<()>, shared: &Shared, threads: Vec<JoinHandle<()>>, e: MediaError| {
                shared.stop.store(true, Ordering::Release);
                drop(shutdown);
                for t in threads {
                    let _ = t.join();
                }
                e
            };

        let mut vq_tx = None;
        if video_dec.is_some() || has_track(TrackKind::Video) {
            let (tx, rx) = crossbeam_channel::bounded(cfg.video_packets.max(1));
            vq_tx = Some(tx);
            let sh = Arc::clone(&shared);
            match spawn(
                "kinora-video-dec",
                Box::new(move || video_loop(video_dec, rx, video_tx, sh)),
            ) {
                Ok(h) => threads.push(h),
                Err(e) => return Err(fail(shutdown, &shared, threads, e)),
            }
        }
        let mut aq_tx = None;
        if audio_dec.is_some() || has_track(TrackKind::Audio) {
            let (tx, rx) = crossbeam_channel::bounded(cfg.audio_packets.max(1));
            aq_tx = Some(tx);
            let sh = Arc::clone(&shared);
            match spawn(
                "kinora-audio-dec",
                Box::new(move || audio_loop(audio_dec, rx, audio_tx, sh)),
            ) {
                Ok(h) => threads.push(h),
                Err(e) => return Err(fail(shutdown, &shared, threads, e)),
            }
        }
        let mut sq_tx = None;
        if sub_dec.is_some() || has_track(TrackKind::Subtitle) {
            let (tx, rx) = crossbeam_channel::bounded(cfg.subtitle_packets.max(1));
            sq_tx = Some(tx);
            let sh = Arc::clone(&shared);
            let evict = sub_rx.clone();
            match spawn(
                "kinora-sub-dec",
                Box::new(move || subtitle_loop(sub_dec, rx, sub_tx, evict, sh)),
            ) {
                Ok(h) => threads.push(h),
                Err(e) => return Err(fail(shutdown, &shared, threads, e)),
            }
        }
        let sh = Arc::clone(&shared);
        let queues = Queues {
            video: vq_tx,
            audio: aq_tx,
            subtitle: sq_tx,
        };
        match spawn(
            "kinora-demux",
            Box::new(move || demux_loop(source, cmd_rx, queues, sh)),
        ) {
            Ok(h) => threads.push(h),
            Err(e) => return Err(fail(shutdown, &shared, threads, e)),
        }

        Ok(Self {
            info,
            shared,
            cmd_tx,
            shutdown: Some(shutdown),
            video_rx,
            audio_rx,
            sub_rx,
            events_rx,
            interrupt,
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
        let f = recv_fresh(&self.video_rx, &self.shared, timeout)?;
        self.shared.last_video_pts.store(f.pts, Ordering::Release);
        Some(f)
    }

    /// Next non-stale audio chunk, waiting up to `timeout`.
    pub fn recv_audio_timeout(&self, timeout: Duration) -> Option<AudioChunk> {
        let c = recv_fresh(&self.audio_rx, &self.shared, timeout)?;
        let dur = (c.samples.len() / usize::from(c.channels.max(1))) as i64 * 1_000_000
            / i64::from(c.sample_rate.max(1));
        self.shared
            .last_audio_end
            .store(c.pts + dur, Ordering::Release);
        Some(c)
    }

    /// Next subtitle cue that belongs to the current seek generation and subtitle track.
    pub fn recv_subtitle_timeout(&self, timeout: Duration) -> Option<SubtitleEvent> {
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.sub_rx.recv_timeout(left) {
                Ok(s) if self.sub_fresh(&s) => return Some(s.event),
                Ok(_) => {}
                Err(_) => return None,
            }
        }
    }

    /// Non-blocking [`Self::recv_subtitle_timeout`].
    pub fn try_recv_subtitle(&self) -> Option<SubtitleEvent> {
        self.recv_subtitle_timeout(Duration::ZERO)
    }

    /// Cues waiting in the subtitle queue (may include stale ones).
    pub fn subtitle_queue_len(&self) -> usize {
        self.sub_rx.len()
    }

    /// Codec header of the active subtitle track (ASS script header with styles), if any.
    pub fn subtitle_header(&self) -> Option<String> {
        self.shared.sub_header.lock().ok().and_then(|h| h.clone())
    }

    fn sub_fresh(&self, s: &SubStamped) -> bool {
        s.serial == self.shared.serial() && s.gen_ == self.shared.sub_gen.load(Ordering::Acquire)
    }

    /// Track id currently selected for `kind` (`None` = disabled). Updated by the demux thread
    /// once a [`Self::select_track`] request has been processed.
    pub fn selected_track(&self, kind: TrackKind) -> Option<u32> {
        let v = self.shared.selected[kind_slot(&kind)].load(Ordering::Acquire);
        u32::try_from(v).ok()
    }

    /// Best guess of the consumer's position: the pts of the last frame handed out by
    /// [`Self::recv_video_timeout`] (or the end of the last audio chunk for audio-only media).
    pub fn position_hint(&self) -> Option<Micros> {
        let v = self.shared.last_video_pts.load(Ordering::Acquire);
        let a = self.shared.last_audio_end.load(Ordering::Acquire);
        let (v, a) = ((v != NO_POS).then_some(v), (a != NO_POS).then_some(a));
        if self.has_video { v.or(a) } else { a }
    }

    fn reset_queues(&self) {
        while self.video_rx.try_recv().is_ok() {}
        while self.audio_rx.try_recv().is_ok() {}
        while self.sub_rx.try_recv().is_ok() {}
    }

    fn abort_blocked_read(&self) {
        if let Some(h) = &self.interrupt {
            h.cancel_current();
        }
    }

    /// Reposition playback. Flushes both output queues, bumps the serial (returned) and tells the
    /// demuxer to seek. Output produced before the call is never delivered as fresh.
    pub fn seek(&self, to: Micros, exact: bool) -> u64 {
        self.seek_req(SeekReq {
            serial: 0,
            to,
            exact,
            hold: None,
            audio_discard: None,
        })
    }

    fn seek_req(&self, mut req: SeekReq) -> u64 {
        let serial = self.shared.serial.fetch_add(1, Ordering::AcqRel) + 1;
        req.serial = serial;
        self.shared.last_video_pts.store(NO_POS, Ordering::Release);
        self.shared.last_audio_end.store(NO_POS, Ordering::Release);
        self.reset_queues();
        let _ = self.cmd_tx.send(Cmd::Seek(req));
        self.abort_blocked_read();
        serial
    }

    /// Switch the `kind` track to `index` (`None` disables it), continuing at the current
    /// position ([`Self::position_hint`], `0` if nothing was delivered yet).
    ///
    /// Audio/video switches flush and bump the serial (returned) like a seek; subtitle switches
    /// leave playback untouched and return the current serial.
    pub fn select_track(&self, kind: TrackKind, index: Option<u32>) -> Result<u64> {
        let pos = self.position_hint().unwrap_or(0);
        self.select_track_at(kind, index, pos)
    }

    /// Like [`Self::select_track`] with an explicit continuation position.
    pub fn select_track_at(
        &self,
        kind: TrackKind,
        index: Option<u32>,
        position: Micros,
    ) -> Result<u64> {
        if let Some(i) = index
            && !self.info.tracks.iter().any(|t| t.id == i && t.kind == kind)
        {
            return Err(MediaError::Unsupported(format!(
                "no {kind:?} track with id {i}"
            )));
        }
        if kind == TrackKind::Subtitle {
            let gen_ = self.shared.sub_gen.fetch_add(1, Ordering::AcqRel) + 1;
            while self.sub_rx.try_recv().is_ok() {}
            let _ = self.cmd_tx.send(Cmd::Select {
                kind,
                index,
                seek: None,
                sub_gen: gen_,
            });
            return Ok(self.serial());
        }
        let serial = self.shared.serial.fetch_add(1, Ordering::AcqRel) + 1;
        self.shared.last_video_pts.store(NO_POS, Ordering::Release);
        self.shared.last_audio_end.store(NO_POS, Ordering::Release);
        self.reset_queues();
        let _ = self.cmd_tx.send(Cmd::Select {
            kind,
            index,
            seek: Some((serial, position.max(0))),
            sub_gen: self.shared.sub_gen.load(Ordering::Acquire),
        });
        self.abort_blocked_read();
        Ok(serial)
    }

    /// Duration of one video frame in microseconds.
    pub fn frame_duration(&self) -> Micros {
        self.info
            .frame_rate
            .filter(|r| *r > 0.0)
            .map_or(DEFAULT_FRAME_US, |r| (1_000_000.0 / r).round() as Micros)
    }

    /// Step one frame forward: the next decoded frame (waits up to 2 s).
    pub fn step_forward(&self) -> Option<VideoFrame> {
        self.recv_video_timeout(Duration::from_secs(2))
    }

    /// Step one frame back from the last frame delivered through [`Self::recv_video_timeout`].
    /// Returns the new serial, or `None` if no frame has been delivered yet.
    ///
    /// The pipeline seeks to the keyframe before the previous frame, decodes forward and
    /// delivers exactly the frame preceding the current one, followed by the current frame and
    /// everything after it.
    pub fn step_back(&self) -> Option<u64> {
        let cur = self.shared.last_video_pts.load(Ordering::Acquire);
        (cur != NO_POS).then(|| self.step_back_from(cur))
    }

    /// [`Self::step_back`] relative to an explicit current frame pts.
    pub fn step_back_from(&self, current_pts: Micros) -> u64 {
        let dur = self.frame_duration();
        self.seek_req(SeekReq {
            serial: 0,
            // Keyframe at or before the previous frame (half a frame of slack for rounding).
            to: (current_pts - dur - dur / 2).max(0),
            exact: false,
            hold: Some(current_pts),
            audio_discard: Some((current_pts - dur).max(0)),
        })
    }

    /// Stop all threads and wait for them. Idempotent.
    pub fn stop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        if let Some(h) = &self.interrupt {
            h.interrupt();
        }
        drop(self.shutdown.take());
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

struct Queues {
    video: Option<Sender<Item>>,
    audio: Option<Sender<Item>>,
    subtitle: Option<Sender<Item>>,
}

impl Queues {
    fn all(&self) -> impl Iterator<Item = &Sender<Item>> {
        [&self.video, &self.audio, &self.subtitle]
            .into_iter()
            .flatten()
    }
}

#[derive(Default)]
struct DemuxState {
    seek: Option<SeekReq>,
    selects: Vec<(TrackKind, Option<u32>, u64)>,
}

impl DemuxState {
    fn apply(&mut self, c: Cmd) {
        match c {
            Cmd::Seek(r) => self.seek = Some(r), // newest wins
            Cmd::Select {
                kind,
                index,
                seek,
                sub_gen,
            } => {
                self.selects.push((kind, index, sub_gen));
                if let Some((serial, to)) = seek {
                    self.seek = Some(SeekReq {
                        serial,
                        to,
                        exact: true,
                        hold: None,
                        audio_discard: None,
                    });
                }
            }
        }
    }
}

fn demux_loop(
    mut source: Box<dyn MediaSource>,
    cmd_rx: Receiver<Cmd>,
    queues: Queues,
    sh: Arc<Shared>,
) {
    let seekable = source.info().seekable;
    let mut serial = INITIAL_SERIAL;
    let mut eof = false;
    let mut st = DemuxState::default();
    let mut pending = None::<Packet>;

    let broadcast = |make: &dyn Fn() -> Item| {
        for q in queues.all() {
            sh.send(q, make());
        }
    };

    loop {
        while let Ok(c) = cmd_rx.try_recv() {
            st.apply(c);
        }
        if sh.stopped() {
            break;
        }
        for (kind, index, sub_gen) in std::mem::take(&mut st.selects) {
            match source.select_track(kind.clone(), index) {
                Ok(switch) => {
                    sh.set_selected(&kind, index);
                    let (q, item) = match switch {
                        TrackSwitch::Video(d) => (&queues.video, Item::SwapVideo(d)),
                        TrackSwitch::Audio(d) => (&queues.audio, Item::SwapAudio(d)),
                        TrackSwitch::Subtitle(d) => {
                            if pending
                                .as_ref()
                                .is_some_and(|p| p.stream == StreamKind::Subtitle)
                            {
                                pending = None;
                            }
                            (&queues.subtitle, Item::SwapSubtitle(d, sub_gen))
                        }
                    };
                    if let Some(q) = q {
                        sh.send(q, item);
                    }
                }
                Err(e) => sh.emit(PipelineEvent::Error(e.to_string())),
            }
        }
        if let Some(r) = st.seek.take() {
            pending = None;
            if seekable && let Err(e) = source.seek(r.to, r.exact) {
                // A newer command makes this failure moot (e.g. the seek was cancelled).
                if cmd_rx.is_empty() {
                    sh.emit(PipelineEvent::Error(e.to_string()));
                }
            }
            serial = r.serial;
            eof = false;
            let discard = if seekable {
                r.audio_discard.or(r.exact.then_some(r.to))
            } else {
                None
            };
            broadcast(&|| Item::Flush {
                serial: r.serial,
                discard_before: discard,
                hold_before: r.hold,
            });
            continue;
        }
        if eof {
            select_biased! {
                recv(sh.shutdown) -> _ => break,
                recv(cmd_rx) -> command => match command {
                    Ok(command) => st.apply(command),
                    Err(_) => break,
                }
            }
            continue;
        }
        if let Some(packet) = &pending {
            let q = match packet.stream {
                StreamKind::Video => &queues.video,
                StreamKind::Audio => &queues.audio,
                StreamKind::Subtitle => &queues.subtitle,
            };
            let Some(q) = q else {
                pending = None;
                continue;
            };
            // The send expression is evaluated only when the queue is ready. A control
            // wake leaves the packet pending until the command has been applied.
            select_biased! {
                recv(sh.shutdown) -> _ => break,
                recv(cmd_rx) -> command => match command {
                    Ok(command) => st.apply(command),
                    Err(_) => break,
                },
                send(q, Item::Packet(pending.take().expect("pending packet"))) -> _ => {},
            }
            continue;
        }
        match source.read_packet() {
            Ok(Some(packet)) => pending = Some(packet),
            Ok(None) => {
                eof = true;
                broadcast(&|| Item::Eof { serial });
            }
            Err(_) if !cmd_rx.is_empty() || sh.stopped() => {
                // Read aborted by a seek/stop request: handled at the top of the loop.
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
    select_biased! {
        recv(sh.shutdown) -> _ => None,
        recv(rx) -> item => item.ok(),
    }
}

fn video_loop(
    mut dec: Option<Box<dyn VideoDecoder>>,
    rx: Receiver<Item>,
    tx: Sender<Stamped<VideoFrame>>,
    sh: Arc<Shared>,
) {
    let mut serial = INITIAL_SERIAL;
    let mut discard: Option<Micros> = None;
    let mut hold: Option<Micros> = None;
    let mut held: Option<VideoFrame> = None;
    let mut out = Vec::new();
    while let Some(item) = next_item(&rx, &sh) {
        out.clear();
        let mut ended = false;
        match item {
            Item::Flush {
                serial: s,
                discard_before,
                hold_before,
            } => {
                if let Some(d) = dec.as_mut() {
                    d.flush();
                }
                serial = s;
                hold = hold_before;
                discard = if hold.is_some() { None } else { discard_before };
                held = None;
                continue;
            }
            Item::SwapVideo(d) => {
                dec = d;
                continue;
            }
            Item::SwapAudio(_) | Item::SwapSubtitle(..) => continue,
            Item::Packet(p) => {
                if sh.serial() != serial {
                    continue;
                }
                let Some(d) = dec.as_mut() else { continue };
                if let Err(e) = d.decode(p, &mut out) {
                    tracing::warn!("video decode error: {e}");
                }
            }
            Item::Eof { serial: s } => {
                if s != serial {
                    continue;
                }
                ended = true;
                if let Some(d) = dec.as_mut()
                    && let Err(e) = d.drain(&mut out)
                {
                    tracing::warn!("video drain error: {e}");
                }
            }
        }
        let send = |item| sh.serial() == serial && sh.send(&tx, Stamped { serial, item });
        let mut alive = true;
        for f in out.drain(..) {
            if let Some(h) = hold {
                if f.pts < h {
                    held = Some(f); // keep only the latest frame before the hold position
                    continue;
                }
                hold = None;
                if let Some(prev) = held.take() {
                    alive = send(prev);
                }
            } else if discard.is_some_and(|d| f.pts < d) {
                continue;
            }
            if !alive || !send(f) {
                alive = false;
                break;
            }
        }
        if ended {
            // End of stream while still holding: the held frame is the last one.
            if alive
                && hold.take().is_some()
                && let Some(prev) = held.take()
            {
                send(prev);
            }
            if sh.serial() == serial {
                sh.emit(PipelineEvent::VideoEnded { serial });
            }
        }
    }
}

fn audio_loop(
    mut dec: Option<Box<dyn AudioDecoder>>,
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
                ..
            } => {
                if let Some(d) = dec.as_mut() {
                    d.flush();
                }
                serial = s;
                discard = discard_before;
                continue;
            }
            Item::SwapAudio(d) => {
                dec = d;
                continue;
            }
            Item::SwapVideo(_) | Item::SwapSubtitle(..) => continue,
            Item::Packet(p) => {
                if sh.serial() != serial {
                    continue;
                }
                let Some(d) = dec.as_mut() else { continue };
                if let Err(e) = d.decode(p, &mut out) {
                    tracing::warn!("audio decode error: {e}");
                }
            }
            Item::Eof { serial: s } => {
                if s != serial {
                    continue;
                }
                ended = true;
                if let Some(d) = dec.as_mut()
                    && let Err(e) = d.drain(&mut out)
                {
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
            if sh.serial() != serial || !sh.send(&tx, Stamped { serial, item: c }) {
                break;
            }
        }
        if ended && sh.serial() == serial {
            sh.emit(PipelineEvent::AudioEnded { serial });
        }
    }
}

fn subtitle_loop(
    mut dec: Option<Box<dyn SubtitleDecoder>>,
    rx: Receiver<Item>,
    tx: Sender<SubStamped>,
    evict: Receiver<SubStamped>,
    sh: Arc<Shared>,
) {
    let mut serial = INITIAL_SERIAL;
    let mut gen_ = sh.sub_gen.load(Ordering::Acquire);
    let publish_header = |dec: &Option<Box<dyn SubtitleDecoder>>| {
        if let Ok(mut h) = sh.sub_header.lock() {
            *h = dec.as_ref().and_then(|d| d.header());
        }
    };
    publish_header(&dec);
    let mut out = Vec::new();
    while let Some(item) = next_item(&rx, &sh) {
        out.clear();
        match item {
            Item::Flush { serial: s, .. } => {
                if let Some(d) = dec.as_mut() {
                    d.flush();
                }
                serial = s;
                continue;
            }
            Item::SwapSubtitle(d, g) => {
                dec = d;
                gen_ = g;
                publish_header(&dec);
                continue;
            }
            Item::SwapVideo(_) | Item::SwapAudio(_) | Item::Eof { .. } => continue,
            Item::Packet(p) => {
                if sh.serial() != serial {
                    continue;
                }
                let Some(d) = dec.as_mut() else { continue };
                if let Err(e) = d.decode(p, &mut out) {
                    tracing::warn!("subtitle decode error: {e}");
                }
            }
        }
        for event in out.drain(..) {
            // Never block: when the consumer is not draining, drop the oldest cue instead.
            let mut msg = SubStamped {
                serial,
                gen_,
                event,
            };
            loop {
                match tx.try_send(msg) {
                    Ok(()) | Err(TrySendError::Disconnected(_)) => break,
                    Err(TrySendError::Full(m)) => {
                        let _ = evict.try_recv();
                        msg = m;
                    }
                }
            }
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
