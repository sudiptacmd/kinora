//! Sandboxed real-time camera decode (`kinora --decoderd-rt`).
//!
//! Remote webcam streams are untrusted input. One worker process, running under the same
//! Landlock + seccomp lockdown as the playback decoder (plus a smaller address-space cap), decodes
//! every remote camera stream of a room:
//!
//! * **Parent side.** [`RtDecoder`] owns one supervisor thread (it also owns the child, because the
//!   Linux parent-death signal follows the spawning thread). [`SandboxedBackend`] is one stream's
//!   [`CamDecoderBackend`]: it queues a packet on a small bounded channel and waits for the answer.
//!   A full queue or a packet that waited too long is dropped, which the stream client turns into a
//!   keyframe request. The supervisor validates every reply and restarts the worker when it dies,
//!   hangs or sends garbage, with a back-off so a poisoned stream cannot make it spin.
//! * **Worker side.** [`run_worker`] locks itself down, then serves lock-step commands on
//!   stdin/stdout. Decoded I420 frames go back through the existing sealed-memfd slot scheme
//!   (`shared::linux`, one 16-slot ring per stream); other platforms stream the planes over the
//!   pipe.
//!
//! A restarted worker has no decoder state: every stream is re-opened and answers with
//! "keyframe needed" until the next keyframe, so [`CamDecoderClient`](crate::rt::CamDecoderClient)
//! asks each sender for one.

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use bytes::Bytes;
use crossbeam_channel::{Receiver, SendTimeoutError, Sender, TrySendError, bounded};
use kinora_core::rt::{VideoCodec, VideoFrameHeader, consts};
use kinora_core::{ColorRange, ColorSpace, PixelFormat, Plane, VideoFrame};
use serde::{Deserialize, Serialize};

use super::shared::Ring;
use super::wire::{self, Blob, Video};
use super::{policy, process};
use crate::rt::decoder::{CamDecoderBackend, DecodeError, InProcessBackend};

pub(super) const FLAG: &str = "--decoderd-rt";

/// Stream ids handed out by one [`RtDecoder`] (a room has at most 8 senders; the rest is slack for
/// a backend that is replaced before the old one is dropped).
const MAX_STREAMS: u8 = 16;
/// Packets waiting for the worker. Beyond this, new packets are dropped.
const QUEUE: usize = 8;
/// A packet that waited longer than this is stale for a live call and dropped unprocessed.
const STALE: Duration = Duration::from_millis(300);
/// The worker owes a reply within this long, or it is considered hung and replaced.
#[allow(dead_code)] // the read timeout is only applied on Unix pipes
const HANG: Duration = Duration::from_secs(2);
/// Time allowed for the worker to start and lock itself down.
const STARTUP: Duration = Duration::from_secs(10);
/// A backend gives up on the supervisor after this (never reached unless it is wedged).
const REPLY_WAIT: Duration = Duration::from_secs(4);
/// Slice threads per decoder inside the worker.
const WORKER_THREADS: usize = 2;
const BACKOFF_BASE: Duration = Duration::from_millis(250);
const BACKOFF_MAX: Duration = Duration::from_secs(4);
/// Good frames after which the crash back-off is forgotten.
const HEALTHY_FRAMES: u32 = 30;

// ---------------------------------------------------------------------------------------------
// Protocol
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize)]
enum Command {
    Open {
        stream: u8,
        codec: VideoCodec,
    },
    /// Followed on the pipe by exactly `len` payload bytes.
    Decode {
        stream: u8,
        header: VideoFrameHeader,
        len: u32,
    },
    Reset {
        stream: u8,
    },
    Close {
        stream: u8,
    },
    /// Policy test hook: make the worker break its own sandbox (debug builds only).
    #[cfg(debug_assertions)]
    Probe(u8),
}

#[derive(Debug, Serialize, Deserialize)]
enum Reply {
    Ready {
        warning: Option<String>,
    },
    Ok,
    /// One decoded picture; its bytes follow in shared memory (Linux) or on the pipe.
    Frame {
        stream: u8,
        video: Video,
    },
    NoFrame,
    Error(String),
}

// ---------------------------------------------------------------------------------------------
// Worker (runs in the sandboxed child)
// ---------------------------------------------------------------------------------------------

struct WorkerStream {
    backend: InProcessBackend,
    ring: Ring,
}

pub(super) fn run_worker(parent: u32) -> io::Result<()> {
    policy::prepare_camera(parent)?;
    // Cache CPU availability while OS queries are still allowed.
    crate::ffmpeg::video_threads();
    crate::ffmpeg::init().map_err(io::Error::other)?;
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: mallopt only sets an allocator tunable; no other thread exists yet. A few arenas
    // instead of one per thread keep the address-space cap meaningful.
    unsafe {
        libc::mallopt(libc::M_ARENA_MAX, 2);
    }
    let mut rx = io::stdin().lock();
    let mut tx = io::stdout().lock();
    let warning = policy::restrict(false, None)?;
    wire::write(&mut tx, &Reply::Ready { warning })?;

    let mut streams: HashMap<u8, WorkerStream> = HashMap::new();
    let mut payload = Vec::new();
    loop {
        let command = match wire::read::<Command>(&mut rx) {
            Ok(command) => command,
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(()),
            Err(error) => return Err(error),
        };
        match command {
            Command::Open { stream, codec } if stream < MAX_STREAMS => {
                match InProcessBackend::with_threads(codec, WORKER_THREADS) {
                    Ok(backend) => {
                        streams.insert(
                            stream,
                            WorkerStream {
                                backend,
                                ring: Ring::default(),
                            },
                        );
                        wire::write(&mut tx, &Reply::Ok)?;
                    }
                    Err(error) => send_error(&mut tx, &error)?,
                }
            }
            Command::Decode {
                stream,
                header,
                len,
            } => {
                let len = len as usize;
                if !(1..=consts::MAX_VIDEO_PAYLOAD).contains(&len) {
                    return Err(wire::invalid());
                }
                payload.resize(len, 0);
                rx.read_exact(&mut payload)?;
                let state = streams.get_mut(&stream).ok_or_else(wire::invalid)?;
                match state.backend.decode(&header, &payload) {
                    Ok(Some(frame)) => send_frame(&mut tx, &mut state.ring, stream, &frame)?,
                    Ok(None) => wire::write(&mut tx, &Reply::NoFrame)?,
                    Err(error) => send_error(&mut tx, &error)?,
                }
            }
            Command::Reset { stream } => {
                streams
                    .get_mut(&stream)
                    .ok_or_else(wire::invalid)?
                    .backend
                    .reset();
                wire::write(&mut tx, &Reply::Ok)?;
            }
            Command::Close { stream } => {
                streams.remove(&stream);
                wire::write(&mut tx, &Reply::Ok)?;
            }
            #[cfg(debug_assertions)]
            Command::Probe(kind) => {
                // SAFETY: valid arguments, no borrowed memory. The sandbox must kill this
                // process before either call returns.
                #[cfg(unix)]
                unsafe {
                    match kind {
                        0 => libc::openat(libc::AT_FDCWD, c"/etc/passwd".as_ptr(), libc::O_RDONLY),
                        _ => libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0),
                    };
                }
                #[cfg(not(unix))]
                let _ = kind;
                return Err(io::Error::other("sandbox allowed the probe"));
            }
            Command::Open { .. } => return Err(wire::invalid()),
        }
    }
}

fn send_error(tx: &mut impl Write, error: &impl std::fmt::Display) -> io::Result<()> {
    let mut message = error.to_string().replace('\0', "");
    if message.len() > 512 {
        message.truncate(message.floor_char_boundary(512));
    }
    wire::write(tx, &Reply::Error(message))
}

fn send_frame(
    tx: &mut io::StdoutLock<'_>,
    ring: &mut Ring,
    stream: u8,
    frame: &VideoFrame,
) -> io::Result<()> {
    let [y, u, v] = frame.planes.as_slice() else {
        return Err(wire::invalid());
    };
    if frame.format != PixelFormat::I420 {
        return Err(wire::invalid());
    }
    let parts: [&[u8]; 3] = [&y.data, &u.data, &v.data];
    let len: usize = parts.iter().map(|p| p.len()).sum();
    let slot = ring.next();
    let video = Video {
        // The parent substitutes the sender's capture time, which is outside the validated range
        // for arbitrary remote values.
        pts: 0,
        width: frame.width,
        height: frame.height,
        format: frame.format,
        space: frame.color_space,
        range: frame.color_range,
        strides: [y.stride, u.stride, v.stride],
        blob: Blob {
            len: len as u32,
            slot,
        },
    };
    video.layout()?;
    #[cfg(target_os = "linux")]
    {
        let file = super::shared::linux::publish(&parts)?;
        wire::write(tx, &Reply::Frame { stream, video })?;
        super::shared::linux::send(io::stdout(), &file, slot)
    }
    #[cfg(not(target_os = "linux"))]
    {
        wire::write(tx, &Reply::Frame { stream, video })?;
        for part in parts {
            tx.write_all(part)?;
        }
        tx.flush()
    }
}

// ---------------------------------------------------------------------------------------------
// Parent: handle, backend, supervisor
// ---------------------------------------------------------------------------------------------

type FrameResult = Result<Option<VideoFrame>, DecodeError>;

enum Req {
    Open {
        stream: u8,
        codec: VideoCodec,
    },
    Decode {
        stream: u8,
        header: VideoFrameHeader,
        payload: Vec<u8>,
        queued: Instant,
        reply: Sender<FrameResult>,
    },
    Reset {
        stream: u8,
    },
    Close {
        stream: u8,
    },
    #[cfg(debug_assertions)]
    Probe {
        kind: u8,
        reply: Sender<Option<i32>>,
    },
}

#[derive(Default)]
struct Shared {
    pid: AtomicU32,
    workers_started: AtomicU64,
    restarts: AtomicU64,
    frames: AtomicU64,
    dropped: AtomicU64,
    failures: AtomicU64,
    ids: Mutex<u32>,
}

/// Counters of one [`RtDecoder`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RtStats {
    /// Pid of the current worker (0 while none runs).
    pub worker_pid: u32,
    /// Workers started so far, including the first.
    pub workers_started: u64,
    /// Workers started after the first one died or was replaced.
    pub restarts: u64,
    /// Pictures returned.
    pub frames: u64,
    /// Packets dropped because the queue was full or they went stale.
    pub dropped: u64,
    /// Packets lost to a worker crash, hang or invalid reply, or refused while waiting for a
    /// keyframe after a restart.
    pub failures: u64,
}

/// Handle to the camera worker. Cheap to clone; the worker lives until the last clone and the last
/// [`SandboxedBackend`] are dropped.
#[derive(Clone)]
pub struct RtDecoder {
    tx: Sender<Req>,
    shared: Arc<Shared>,
}

impl std::fmt::Debug for RtDecoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RtDecoder")
            .field("stats", &self.stats())
            .finish_non_exhaustive()
    }
}

impl RtDecoder {
    /// Use this executable as the worker. It must call
    /// [`run_if_requested`](super::run_if_requested) first thing in `main`.
    pub fn new() -> Result<Self, DecodeError> {
        let exe = std::env::current_exe()
            .map_err(|e| DecodeError::Decoder(format!("cannot locate the executable: {e}")))?;
        Self::with_exe(exe)
    }

    /// Use another executable (tests).
    pub fn with_exe(exe: PathBuf) -> Result<Self, DecodeError> {
        let (tx, rx) = bounded(QUEUE);
        let shared = Arc::new(Shared::default());
        let actor = Supervisor {
            exe,
            rx,
            shared: Arc::clone(&shared),
            worker: None,
            streams: HashMap::new(),
            failures: 0,
            healthy: 0,
            retry_at: Instant::now(),
        };
        thread::Builder::new()
            .name("kinora-camera-decoder".into())
            .spawn(move || actor.run())
            .map_err(|e| DecodeError::Decoder(format!("cannot start the supervisor: {e}")))?;
        Ok(Self { tx, shared })
    }

    pub fn stats(&self) -> RtStats {
        let s = &self.shared;
        RtStats {
            worker_pid: s.pid.load(Ordering::Relaxed),
            workers_started: s.workers_started.load(Ordering::Relaxed),
            restarts: s.restarts.load(Ordering::Relaxed),
            frames: s.frames.load(Ordering::Relaxed),
            dropped: s.dropped.load(Ordering::Relaxed),
            failures: s.failures.load(Ordering::Relaxed),
        }
    }

    /// Pid of the current worker process (0 before the first frame starts one).
    pub fn worker_pid(&self) -> u32 {
        self.shared.pid.load(Ordering::Relaxed)
    }

    /// A decoder for one remote camera stream. The worker is started by the first packet.
    pub fn backend(&self, codec: VideoCodec) -> Result<SandboxedBackend, DecodeError> {
        if !matches!(codec, VideoCodec::Vp8 | VideoCodec::Vp9) {
            return Err(DecodeError::Unsupported(codec));
        }
        let stream = {
            let mut ids = self.shared.ids.lock().unwrap_or_else(|e| e.into_inner());
            let free = (0..MAX_STREAMS).find(|id| *ids & (1 << id) == 0);
            let id = free.ok_or_else(|| DecodeError::Decoder("too many camera streams".into()))?;
            *ids |= 1 << id;
            id
        };
        let (reply_tx, reply_rx) = bounded(1);
        let backend = SandboxedBackend {
            codec,
            stream,
            handle: self.clone(),
            reply_tx,
            reply_rx,
        };
        backend.control(Req::Open { stream, codec })?;
        Ok(backend)
    }

    /// Make the live worker attempt a forbidden operation (0 = open a file, 1 = open a socket) and
    /// return the signal that killed it. Policy tests only.
    #[cfg(debug_assertions)]
    pub fn debug_probe(&self, kind: u8) -> Option<i32> {
        let (reply, answer) = bounded(1);
        self.tx
            .send_timeout(Req::Probe { kind, reply }, REPLY_WAIT)
            .ok()?;
        answer.recv_timeout(STARTUP + REPLY_WAIT).ok().flatten()
    }
}

/// [`CamDecoderBackend`] for one stream, decoding in the shared sandboxed worker.
pub struct SandboxedBackend {
    codec: VideoCodec,
    stream: u8,
    handle: RtDecoder,
    reply_tx: Sender<FrameResult>,
    reply_rx: Receiver<FrameResult>,
}

impl std::fmt::Debug for SandboxedBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SandboxedBackend")
            .field("codec", &self.codec)
            .field("stream", &self.stream)
            .finish_non_exhaustive()
    }
}

impl SandboxedBackend {
    /// Queue a control request (these wait briefly for room instead of being dropped).
    fn control(&self, request: Req) -> Result<(), DecodeError> {
        self.handle
            .tx
            .send_timeout(request, Duration::from_millis(250))
            .map_err(|e| match e {
                SendTimeoutError::Timeout(_) => DecodeError::Decoder("decoder is busy".into()),
                SendTimeoutError::Disconnected(_) => gone(),
            })
    }
}

fn gone() -> DecodeError {
    DecodeError::Decoder("camera decoder stopped".into())
}

impl CamDecoderBackend for SandboxedBackend {
    fn decode(&mut self, header: &VideoFrameHeader, payload: &[u8]) -> FrameResult {
        if header.codec != self.codec {
            return Err(DecodeError::Invalid("codec changed mid-stream".into()));
        }
        if payload.is_empty() || payload.len() > consts::MAX_VIDEO_PAYLOAD {
            return Err(DecodeError::Invalid(format!(
                "payload of {} bytes",
                payload.len()
            )));
        }
        // An answer that arrived after an earlier timeout belongs to nobody.
        while self.reply_rx.try_recv().is_ok() {}
        let request = Req::Decode {
            stream: self.stream,
            header: *header,
            payload: payload.to_vec(),
            queued: Instant::now(),
            reply: self.reply_tx.clone(),
        };
        match self.handle.tx.try_send(request) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                self.handle.shared.dropped.fetch_add(1, Ordering::Relaxed);
                return Err(DecodeError::Decoder("camera decoder overloaded".into()));
            }
            Err(TrySendError::Disconnected(_)) => return Err(gone()),
        }
        self.reply_rx
            .recv_timeout(REPLY_WAIT)
            .map_err(|_| DecodeError::Decoder("camera decoder timed out".into()))?
    }

    fn reset(&mut self) {
        let _ = self.control(Req::Reset {
            stream: self.stream,
        });
    }
}

impl Drop for SandboxedBackend {
    fn drop(&mut self) {
        let _ = self.control(Req::Close {
            stream: self.stream,
        });
        let mut ids = self
            .handle
            .shared
            .ids
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *ids &= !(1 << self.stream);
    }
}

struct LiveWorker {
    /// Kept for its drop; only some platforms read it on shutdown.
    #[allow(dead_code)]
    child: process::Decoder,
    reader: process::Input,
    writer: process::Output,
    rings: HashMap<u8, Ring>,
}

struct StreamState {
    codec: VideoCodec,
    /// Nothing but a keyframe may reach the worker's decoder for this stream.
    need_key: bool,
}

struct Supervisor {
    exe: PathBuf,
    rx: Receiver<Req>,
    shared: Arc<Shared>,
    worker: Option<LiveWorker>,
    streams: HashMap<u8, StreamState>,
    failures: u32,
    healthy: u32,
    retry_at: Instant,
}

impl Supervisor {
    fn run(mut self) {
        while let Ok(request) = self.rx.recv() {
            match request {
                Req::Open { stream, codec } => {
                    self.streams.insert(
                        stream,
                        StreamState {
                            codec,
                            need_key: true,
                        },
                    );
                    // A live worker is told right away; a missing one learns at (re)start.
                    if self.worker.is_some()
                        && !matches!(
                            self.call(&Command::Open { stream, codec }, None),
                            Ok(Reply::Ok)
                        )
                    {
                        self.kill();
                    }
                }
                Req::Decode {
                    stream,
                    header,
                    payload,
                    queued,
                    reply,
                } => {
                    let result = self.decode(stream, &header, &payload, queued);
                    let _ = reply.send(result);
                }
                Req::Reset { stream } => {
                    if let Some(state) = self.streams.get_mut(&stream) {
                        state.need_key = true;
                    }
                    if self.worker.is_some()
                        && !matches!(self.call(&Command::Reset { stream }, None), Ok(Reply::Ok))
                    {
                        self.kill();
                    }
                }
                Req::Close { stream } => {
                    self.streams.remove(&stream);
                    if let Some(worker) = &mut self.worker {
                        worker.rings.remove(&stream);
                    }
                    if self.worker.is_some()
                        && !matches!(self.call(&Command::Close { stream }, None), Ok(Reply::Ok))
                    {
                        self.kill();
                    }
                }
                #[cfg(debug_assertions)]
                Req::Probe { kind, reply } => {
                    let signal = self.probe(kind);
                    let _ = reply.send(signal);
                }
            }
        }
        // Every handle is gone: dropping `self.worker` terminates the child.
    }

    #[cfg(debug_assertions)]
    fn probe(&mut self, kind: u8) -> Option<i32> {
        if self.worker.is_none() && self.start().is_err() {
            return None;
        }
        let _ = self.call(&Command::Probe(kind), None);
        let mut worker = self.worker.take()?;
        self.shared.pid.store(0, Ordering::Relaxed);
        exit_signal(&mut worker.child)
    }

    fn decode(
        &mut self,
        stream: u8,
        header: &VideoFrameHeader,
        payload: &[u8],
        queued: Instant,
    ) -> FrameResult {
        if queued.elapsed() > STALE {
            self.shared.dropped.fetch_add(1, Ordering::Relaxed);
            return Err(DecodeError::Decoder("camera frame went stale".into()));
        }
        if !self.streams.contains_key(&stream) {
            return Err(DecodeError::Invalid("unknown camera stream".into()));
        }
        if self.worker.is_none() {
            self.start().inspect_err(|_| self.count_failure())?;
        }
        let state = self.streams.get_mut(&stream).expect("checked above");
        if state.need_key && !header.keyframe {
            self.count_failure();
            return Err(DecodeError::Decoder(
                "keyframe needed after the camera decoder restarted".into(),
            ));
        }
        let header_for_worker = *header;
        let reply = self.call(
            &Command::Decode {
                stream,
                header: header_for_worker,
                len: payload.len() as u32,
            },
            Some(payload),
        );
        let reply = match reply {
            Ok(reply) => reply,
            Err(error) => {
                tracing::warn!(target: "kinora::decoderd", %error, "camera decoder failed; restarting");
                self.crashed();
                return Err(DecodeError::Decoder("camera decoder stopped".into()));
            }
        };
        let outcome = match reply {
            Reply::NoFrame => Ok(None),
            Reply::Frame { stream: s, video } if s == stream => {
                match self.receive_frame(stream, &video, header) {
                    Ok(frame) => Ok(Some(frame)),
                    Err(error) => {
                        tracing::warn!(target: "kinora::decoderd", %error, "invalid camera frame from the worker; restarting");
                        self.crashed();
                        return Err(DecodeError::Decoder("camera decoder stopped".into()));
                    }
                }
            }
            Reply::Error(message) if wire::text(&message, 512) => {
                return Err(DecodeError::Decoder(message));
            }
            _ => {
                self.crashed();
                return Err(DecodeError::Decoder("camera decoder stopped".into()));
            }
        };
        if let Some(state) = self.streams.get_mut(&stream)
            && header.keyframe
        {
            state.need_key = false;
        }
        if let Ok(Some(_)) = &outcome {
            self.shared.frames.fetch_add(1, Ordering::Relaxed);
            self.healthy += 1;
            if self.healthy >= HEALTHY_FRAMES {
                self.failures = 0;
            }
        }
        outcome
    }

    fn count_failure(&self) {
        self.shared.failures.fetch_add(1, Ordering::Relaxed);
    }

    /// The worker misbehaved: drop it, back off, and make every stream wait for a keyframe.
    fn crashed(&mut self) {
        self.count_failure();
        self.kill();
        self.failures = self.failures.saturating_add(1);
        self.healthy = 0;
        self.retry_at = Instant::now() + backoff(self.failures);
    }

    fn kill(&mut self) {
        // Dropping terminates and reaps the child.
        self.worker = None;
        self.shared.pid.store(0, Ordering::Relaxed);
        for state in self.streams.values_mut() {
            state.need_key = true;
        }
    }

    fn start(&mut self) -> Result<(), DecodeError> {
        let now = Instant::now();
        if now < self.retry_at {
            return Err(DecodeError::Decoder("camera decoder restarting".into()));
        }
        match self.try_start() {
            Ok(()) => Ok(()),
            Err(error) => {
                tracing::warn!(target: "kinora::decoderd", %error, "camera decoder did not start");
                self.worker = None;
                self.failures = self.failures.saturating_add(1);
                self.retry_at = Instant::now() + backoff(self.failures);
                Err(DecodeError::Decoder("camera decoder unavailable".into()))
            }
        }
    }

    fn try_start(&mut self) -> io::Result<()> {
        let (child, reader, writer, warning) = process::Decoder::start(&self.exe, FLAG)?;
        if let Some(warning) = warning {
            tracing::warn!(target: "kinora::decoderd", "{warning}");
        }
        #[cfg(unix)]
        reader.set_read_timeout(Some(STARTUP))?;
        let pid = child.id();
        let mut worker = LiveWorker {
            child,
            reader,
            writer,
            rings: HashMap::new(),
        };
        match wire::read::<Reply>(&mut worker.reader)? {
            Reply::Ready { warning } => {
                if let Some(warning) = warning.filter(|w| wire::text(w, 512)) {
                    tracing::warn!(target: "kinora::decoderd", "{warning}");
                }
            }
            _ => return Err(wire::invalid()),
        }
        #[cfg(unix)]
        worker.reader.set_read_timeout(Some(HANG))?;
        self.worker = Some(worker);
        // Everything the new worker does not know yet: every stream starts over at a keyframe.
        let streams: Vec<_> = self.streams.iter().map(|(id, s)| (*id, s.codec)).collect();
        for (stream, codec) in streams {
            if !matches!(
                self.call(&Command::Open { stream, codec }, None)?,
                Reply::Ok
            ) {
                return Err(wire::invalid());
            }
        }
        for state in self.streams.values_mut() {
            state.need_key = true;
        }
        let started = self.shared.workers_started.fetch_add(1, Ordering::Relaxed);
        if started > 0 {
            self.shared.restarts.fetch_add(1, Ordering::Relaxed);
        }
        self.shared.pid.store(pid, Ordering::Relaxed);
        Ok(())
    }

    fn call(&mut self, command: &Command, payload: Option<&[u8]>) -> io::Result<Reply> {
        let worker = self.worker.as_mut().ok_or_else(wire::invalid)?;
        wire::write(&mut worker.writer, command)?;
        if let Some(payload) = payload {
            worker.writer.write_all(payload)?;
            worker.writer.flush()?;
        }
        wire::read(&mut worker.reader)
    }

    /// Check a frame announcement and map its pixels. The worker is untrusted: its picture must
    /// be the I420 shape and size the receiver is prepared to upload.
    fn receive_frame(
        &mut self,
        stream: u8,
        video: &Video,
        header: &VideoFrameHeader,
    ) -> io::Result<VideoFrame> {
        let ranges = video.layout()?;
        let (w, h) = (video.width, video.height);
        if video.format != PixelFormat::I420
            || w < 2
            || h < 2
            || w > u32::from(consts::MAX_VIDEO_WIDTH)
            || h > u32::from(consts::MAX_VIDEO_HEIGHT)
            || video.pts != 0
        {
            return Err(wire::invalid());
        }
        let worker = self.worker.as_mut().ok_or_else(wire::invalid)?;
        worker.rings.entry(stream).or_default().accept(video.blob)?;
        let data = read_pixels(worker, video.blob)?;
        let planes = ranges
            .into_iter()
            .zip(video.strides)
            .map(|((start, end), stride)| Plane {
                data: data.slice(start..end),
                stride,
            })
            .collect();
        Ok(VideoFrame {
            #[cfg(target_os = "linux")]
            dmabuf: None,
            pts: header.timestamp_us,
            width: w,
            height: h,
            format: PixelFormat::I420,
            color_space: ColorSpace::Bt601,
            color_range: match video.range {
                ColorRange::Full => ColorRange::Full,
                _ => ColorRange::Limited,
            },
            planes,
        })
    }
}

#[cfg(target_os = "linux")]
fn read_pixels(worker: &mut LiveWorker, blob: Blob) -> io::Result<Bytes> {
    super::shared::linux::read(&worker.reader, blob)
}

#[cfg(not(target_os = "linux"))]
fn read_pixels(worker: &mut LiveWorker, blob: Blob) -> io::Result<Bytes> {
    let mut data = vec![0; blob.len as usize];
    worker.reader.read_exact(&mut data)?;
    Ok(data.into())
}

#[cfg(all(unix, debug_assertions))]
fn exit_signal(child: &mut process::Decoder) -> Option<i32> {
    child.wait_signal()
}

#[cfg(all(not(unix), debug_assertions))]
fn exit_signal(_: &mut process::Decoder) -> Option<i32> {
    None
}

fn backoff(failures: u32) -> Duration {
    BACKOFF_BASE
        .saturating_mul(1u32 << failures.saturating_sub(1).min(5))
        .min(BACKOFF_MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use kinora_core::rt::{CamTier, ParticipantId};

    #[test]
    fn protocol_round_trips_and_stays_small() {
        let header = VideoFrameHeader {
            sender: ParticipantId(3),
            seq: u32::MAX,
            timestamp_us: i64::MIN,
            keyframe: true,
            codec: VideoCodec::Vp9,
            width: 1280,
            height: 720,
            tier: CamTier::High,
        };
        let mut bytes = Vec::new();
        wire::write(
            &mut bytes,
            &Command::Decode {
                stream: 7,
                header,
                len: consts::MAX_VIDEO_PAYLOAD as u32,
            },
        )
        .unwrap();
        assert!(bytes.len() < 64, "{} bytes", bytes.len());
        match wire::read::<Command>(&mut &bytes[..]).unwrap() {
            Command::Decode {
                stream: 7,
                header: h,
                len,
            } => {
                assert_eq!(h, header);
                assert_eq!(len as usize, consts::MAX_VIDEO_PAYLOAD);
            }
            other => panic!("{other:?}"),
        }
        // Truncations and flipped bytes never panic.
        for n in 0..bytes.len() {
            assert!(wire::read::<Reply>(&mut &bytes[..n]).is_err());
        }
        let mut seed = 99u32;
        for _ in 0..2_000 {
            let mut noise = bytes.clone();
            for b in noise.iter_mut().skip(4) {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                *b = seed as u8;
            }
            let _ = wire::read::<Reply>(&mut &noise[..]);
        }
    }

    #[test]
    fn backoff_grows_and_caps() {
        assert_eq!(backoff(1), Duration::from_millis(250));
        assert_eq!(backoff(2), Duration::from_millis(500));
        assert_eq!(backoff(3), Duration::from_secs(1));
        assert_eq!(backoff(40), BACKOFF_MAX);
    }

    #[test]
    fn stream_ids_are_recycled_and_bounded() {
        // No executable is ever started: the first packet would do that.
        let decoder = RtDecoder::with_exe(PathBuf::from("/nonexistent")).unwrap();
        let mut held = Vec::new();
        for _ in 0..MAX_STREAMS {
            held.push(decoder.backend(VideoCodec::Vp8).unwrap());
        }
        assert!(decoder.backend(VideoCodec::Vp8).is_err());
        assert!(matches!(
            decoder.backend(VideoCodec::H264),
            Err(DecodeError::Unsupported(VideoCodec::H264))
        ));
        let freed = held.pop().unwrap().stream;
        assert_eq!(decoder.backend(VideoCodec::Vp9).unwrap().stream, freed);
    }

    #[test]
    fn a_missing_executable_fails_decoding_without_panicking() {
        let decoder = RtDecoder::with_exe(PathBuf::from("/nonexistent")).unwrap();
        let mut backend = decoder.backend(VideoCodec::Vp8).unwrap();
        let header = VideoFrameHeader {
            sender: ParticipantId(1),
            seq: 0,
            timestamp_us: 0,
            keyframe: true,
            codec: VideoCodec::Vp8,
            width: 640,
            height: 360,
            tier: CamTier::Standard,
        };
        for _ in 0..3 {
            assert!(backend.decode(&header, &[1, 2, 3]).is_err());
        }
        assert_eq!(decoder.stats().frames, 0);
        assert_eq!(decoder.worker_pid(), 0);
    }
}
