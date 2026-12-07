//! The desktop decoder worker and its hostile-child IPC client.
#![cfg_attr(
    target_os = "android",
    allow(unused_imports, dead_code, unused_variables)
)]

mod camera;
mod policy;
mod process;
mod reader;
mod shared;
mod wire;
mod worker;

use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crossbeam_channel::Sender;
use kinora_core::{
    AudioChunk, MediaInfo, Micros, Plane, RgbaImage, SubtitleEvent, SubtitlePayload, SubtitleRect,
    TrackKind, VideoFrame,
};

use crate::{
    AudioDecoder, AudioTarget, InterruptHandle, MediaError, MediaSource, Packet, PacketPayload,
    PipelineEvent, ReadSeek, Result, StreamKind, SubtitleDecoder, TrackSwitch, UriKind,
    VideoDecoder, classify_uri,
};
pub use camera::{RtDecoder, RtStats, SandboxedBackend};
use wire::{Blob, Command, Input, Mode, Reply, SubtitleData};

const FLAG: &str = "--decoderd";
const KINDS: [TrackKind; 3] = [TrackKind::Video, TrackKind::Audio, TrackKind::Subtitle];
const STALL: Duration = Duration::from_millis(400);
const DEADLINE: Duration = Duration::from_secs(45);

/// User-facing playback failure, also used by the desktop Retry affordance.
pub const DECODER_STOPPED: &str = "The decoder stopped unexpectedly";

/// Intercept the worker mode before app logging or GUI initialization. The same executable is
/// shipped for both roles, and the worker's stdout belongs exclusively to the protocol.
pub fn run_if_requested() {
    let mut args = std::env::args_os().skip(1);
    let flag = args.next();
    #[cfg(all(target_os = "linux", debug_assertions))]
    if flag.as_deref() == Some("--decoderd-policy-test".as_ref()) {
        let status = args
            .next()
            .and_then(|p| p.to_str()?.parse().ok())
            .zip(args.next())
            .map_or(2, |(parent, probe)| {
                if policy::prepare(parent)
                    .and_then(|()| policy::probe(&probe))
                    .is_ok()
                {
                    0
                } else {
                    2
                }
            });
        std::process::exit(status);
    }
    if flag.as_deref() == Some(camera::FLAG.as_ref()) {
        let parent = args.next().and_then(|id| id.to_str()?.parse().ok());
        let status = parent.map_or(2, |parent| {
            if camera::run_worker(parent).is_ok() {
                0
            } else {
                2
            }
        });
        std::process::exit(status);
    }
    if flag.as_deref() == Some(FLAG.as_ref()) {
        let parent = args.next().and_then(|id| id.to_str()?.parse().ok());
        let status = parent.map_or(2, |parent| if worker::run(parent).is_ok() { 0 } else { 2 });
        std::process::exit(status);
    }
}

/// Whether standalone network playback and previews should use the isolated worker.
pub fn enabled() -> bool {
    // Android's app sandbox replaces the decoder worker.
    !cfg!(target_os = "android")
        && std::env::var_os("KINORA_NO_SANDBOX").as_deref() != Some("1".as_ref())
}

/// Local playback uses hardware decoding by default. Users can opt into the isolated
/// software decoder while keeping the same playback controls and file access.
pub fn local_enabled() -> bool {
    enabled() && std::env::var_os("KINORA_SANDBOX_LOCAL").as_deref() == Some("1".as_ref())
}

struct WarmWorker {
    spare: Arc<Mutex<Option<WorkerProcess>>>,
    replenish: Sender<()>,
}

static WARM_WORKER: OnceLock<WarmWorker> = OnceLock::new();

/// Keep one process ready for local playback. Call after presenting the first window.
/// Each process gets one input and installs its usual policy before probing that input.
pub fn warm_local_decoder() {
    if !local_enabled() {
        return;
    }
    WARM_WORKER.get_or_init(|| {
        let (replenish, demand) = crossbeam_channel::bounded(1);
        let spare = Arc::new(Mutex::new(None));
        let slot = Arc::clone(&spare);
        let _ = thread::Builder::new()
            .name("kinora-decoder-spare".into())
            .spawn(move || {
                while demand.recv().is_ok() {
                    if slot.lock().unwrap_or_else(|e| e.into_inner()).is_some() {
                        continue;
                    }
                    match std::env::current_exe().map_err(MediaError::from).and_then(|exe| WorkerProcess::start(&exe)) {
                        Ok(worker) => {
                            tracing::debug!(target: "kinora::decoderd", pid = worker.child.id(), "local decoder pre-spawned");
                            *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(worker);
                        }
                        Err(error) => tracing::debug!(%error, "could not pre-spawn a decoder"),
                    }
                }
            });
        let _ = replenish.try_send(());
        WarmWorker { spare, replenish }
    });
}

fn input(uri: &str) -> Result<Input> {
    match classify_uri(uri) {
        UriKind::File(path) => Ok(Input::file(&path)),
        UriKind::Network { .. } => Ok(Input::Network(uri.to_owned())),
        _ => Err(MediaError::Unsupported("unsupported decoder source".into())),
    }
}

/// Client for playback in a separate Kinora decoder process.
pub struct SandboxedSource {
    connection: Connection,
    info: MediaInfo,
    selected: [Option<u32>; 3],
    target: AudioTarget,
}

impl std::fmt::Debug for SandboxedSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SandboxedSource")
            .field("info", &self.info)
            .finish_non_exhaustive()
    }
}

impl SandboxedSource {
    /// The interrupt handle can abort a stalled open as well as subsequent playback.
    pub fn open(uri: &str, interrupt: InterruptHandle) -> Result<Self> {
        Self::open_with(input(uri)?, interrupt, &std::env::current_exe()?, None)
    }

    /// Open a native local path without converting it to a URL.
    pub fn open_file(path: &Path, interrupt: InterruptHandle) -> Result<Self> {
        Self::open_with(
            Input::file(path),
            interrupt,
            &std::env::current_exe()?,
            None,
        )
    }

    /// Decode bytes served by `reader` (Watch Together guest streams, in-memory data). The parent
    /// keeps the reader and answers the sandboxed child's bounded read/seek requests from its own
    /// thread; the child never touches files or the network. `Pipeline::stop`, the interrupt
    /// handle or closing the source tear the child down without waiting for a blocked read.
    /// With `size == None` the length is probed by seeking to the end once, on this thread.
    pub fn open_reader(
        mut reader: Box<dyn ReadSeek + Send>,
        name_hint: Option<&str>,
        size: Option<u64>,
        interrupt: InterruptHandle,
    ) -> Result<Self> {
        let size = match size {
            Some(size) => Some(size),
            None => {
                let start = reader.stream_position()?;
                let end = reader.seek(io::SeekFrom::End(0))?;
                reader.seek(io::SeekFrom::Start(start))?;
                Some(end)
            }
        };
        let name = name_hint.filter(|n| wire::text(n, 4096)).map(str::to_owned);
        Self::open_with(
            Input::Reader { name, size },
            interrupt,
            &std::env::current_exe()?,
            Some(reader::Source::Seekable(reader, size)),
        )
    }

    /// Decode a sequential fragmented MP4 stream in the local-file sandbox. The first
    /// fragment starts at `start_us` on the shared movie timeline. The reader must block
    /// until bytes arrive or the stream ends. Give it a canceller if reads can stall.
    pub fn open_live_reader(
        reader: Box<dyn io::Read + Send>,
        start_us: Micros,
        interrupt: InterruptHandle,
    ) -> Result<Self> {
        if !(0..=wire::MAX_TIME).contains(&start_us) {
            return Err(MediaError::Open("invalid live movie timestamp".into()));
        }
        Self::open_with(
            Input::LiveReader { start_us },
            interrupt,
            &std::env::current_exe()?,
            Some(reader::Source::Live(reader)),
        )
    }

    /// Worker process ID for diagnostics.
    pub fn child_pid(&self) -> u32 {
        self.connection.pid
    }

    fn open_with(
        input: Input,
        interrupt: InterruptHandle,
        executable: &Path,
        reader: Option<reader::Source>,
    ) -> Result<Self> {
        let network = matches!(input, Input::Network(_));
        // Remote bytes can stall like a network read: show buffering.
        let slow = network || reader.is_some();
        if interrupt.is_interrupted() {
            return Err(MediaError::DecoderStopped);
        }
        let warm = if network { None } else { WARM_WORKER.get() };
        let worker = warm.and_then(|warm| {
            let worker = warm.spare.lock().unwrap_or_else(|e| e.into_inner()).take();
            let _ = warm.replenish.try_send(());
            worker
        });
        let worker = if let Some(mut worker) = worker
            && worker.child.running().unwrap_or(false)
        {
            tracing::debug!(target: "kinora::decoderd", pid = worker.child.id(), "using pre-spawned decoder");
            worker
        } else {
            WorkerProcess::start(executable)?
        };
        let mut connection = Connection::attach(worker, interrupt, slow, reader)?;
        match connection.request(Command::Open(input, Mode::Playback))? {
            Reply::Opened(opened) => {
                connection.check(opened.validate())?;
                log_warning(opened.warning.as_deref());
                Ok(Self {
                    connection,
                    info: opened.info,
                    selected: opened.selected,
                    target: AudioTarget::default(),
                })
            }
            _ => Err(connection.fail()),
        }
    }

    fn subtitle(&mut self, event: wire::Subtitle) -> io::Result<SubtitleEvent> {
        if !wire::time(event.start)
            || (event.end != Micros::MAX && !wire::time(event.end))
            || event.end < event.start
        {
            return Err(wire::invalid());
        }
        let payload = match event.payload {
            SubtitleData::Text(text, ass) if wire::text(&text, 64 * 1024) => {
                SubtitlePayload::Text(text, ass)
            }
            SubtitleData::Bitmap {
                canvas_w,
                canvas_h,
                rects,
                blob,
            } => {
                if !wire::dimensions(canvas_w, canvas_h) || rects.len() > 256 {
                    return Err(wire::invalid());
                }
                let mut size = 0usize;
                let mut ranges = Vec::with_capacity(rects.len());
                for r in &rects {
                    if r.x.checked_add(r.w).is_none_or(|end| end > canvas_w)
                        || r.y.checked_add(r.h).is_none_or(|end| end > canvas_h)
                    {
                        return Err(wire::invalid());
                    }
                    let start = size;
                    size = size
                        .checked_add(wire::rgba_len(r.w, r.h)?)
                        .ok_or_else(wire::invalid)?;
                    ranges.push(start..size);
                }
                let pixels = match blob {
                    Some(blob) if size > 0 && size == blob.len as usize => {
                        self.connection.blob(blob)?
                    }
                    None if size == 0 => bytes::Bytes::new(),
                    _ => return Err(wire::invalid()),
                };
                let rects = rects
                    .into_iter()
                    .zip(ranges)
                    .map(|(r, range)| SubtitleRect {
                        x: r.x,
                        y: r.y,
                        w: r.w,
                        h: r.h,
                        rgba: pixels[range].to_vec(),
                    })
                    .collect();
                SubtitlePayload::Bitmap {
                    rects,
                    canvas_w,
                    canvas_h,
                }
            }
            _ => return Err(wire::invalid()),
        };
        Ok(SubtitleEvent {
            start: event.start,
            end: event.end,
            payload,
        })
    }

    fn packet(&mut self, reply: Reply) -> io::Result<Option<Packet>> {
        let (stream, pts, payload) = match reply {
            Reply::Video(v) => {
                if self.selected[0].is_none() {
                    return Err(wire::invalid());
                }
                let ranges = v.layout()?;
                let data = self.connection.blob(v.blob)?;
                let planes = ranges
                    .into_iter()
                    .zip(v.strides)
                    .map(|((start, end), stride)| Plane {
                        data: data.slice(start..end),
                        stride,
                    })
                    .collect();
                let frame = VideoFrame {
                    #[cfg(target_os = "linux")]
                    dmabuf: None,
                    pts: v.pts,
                    width: v.width,
                    height: v.height,
                    format: v.format,
                    color_space: v.space,
                    color_range: v.range,
                    planes,
                };
                (StreamKind::Video, v.pts, PacketPayload::DecodedVideo(frame))
            }
            Reply::Audio(a) => {
                if self.selected[1].is_none() {
                    return Err(wire::invalid());
                }
                a.validate(self.target)?;
                let chunk = AudioChunk {
                    pts: a.pts,
                    sample_rate: a.sample_rate,
                    channels: a.channels,
                    samples: a.samples,
                };
                (StreamKind::Audio, a.pts, PacketPayload::DecodedAudio(chunk))
            }
            Reply::Subtitle(sub) => {
                if self.selected[2].is_none() {
                    return Err(wire::invalid());
                }
                let sub = self.subtitle(sub)?;
                (
                    StreamKind::Subtitle,
                    sub.start,
                    PacketPayload::DecodedSubtitle(sub),
                )
            }
            Reply::Eof => return Ok(None),
            _ => return Err(wire::invalid()),
        };
        Ok(Some(Packet {
            stream,
            pts,
            payload,
        }))
    }
}

fn kind_index(kind: &TrackKind) -> usize {
    match kind {
        TrackKind::Video => 0,
        TrackKind::Audio => 1,
        TrackKind::Subtitle => 2,
    }
}

impl MediaSource for SandboxedSource {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn read_packet(&mut self) -> Result<Option<Packet>> {
        let reply = self.connection.request(Command::Read)?;
        let packet = self.packet(reply);
        self.connection.check(packet)
    }

    fn seek(&mut self, to: Micros, exact: bool) -> Result<()> {
        self.connection.ready(Command::Seek(to, exact))
    }

    fn video_decoder(&mut self) -> Result<Option<Box<dyn VideoDecoder>>> {
        Ok(self.selected[0].map(|_| Box::new(Decoded) as Box<dyn VideoDecoder>))
    }

    fn audio_decoder(&mut self, target: AudioTarget) -> Result<Option<Box<dyn AudioDecoder>>> {
        if self.selected[1].is_none() {
            return Ok(None);
        }
        self.connection.ready(Command::AudioTarget {
            sample_rate: target.sample_rate,
            channels: target.channels,
        })?;
        self.target = target;
        Ok(Some(Box::new(Decoded)))
    }

    fn subtitle_decoder(&mut self) -> Result<Option<Box<dyn SubtitleDecoder>>> {
        Ok(None) // FFmpeg starts with embedded subtitles disabled.
    }

    fn select_track(&mut self, kind: TrackKind, id: Option<u32>) -> Result<TrackSwitch> {
        if id.is_some_and(|id| {
            !self
                .info
                .tracks
                .iter()
                .any(|t| t.id == id && t.kind == kind)
        }) {
            return Err(MediaError::Unsupported("unknown decoder track".into()));
        }
        let Reply::Track(header) = self.connection.request(Command::Select(kind.clone(), id))?
        else {
            return Err(self.connection.fail());
        };
        if header.as_ref().is_some_and(|h| !wire::text(h, 64 * 1024)) {
            return Err(self.connection.fail());
        }
        self.selected[kind_index(&kind)] = id;
        Ok(match kind {
            TrackKind::Video => {
                TrackSwitch::Video(id.map(|_| Box::new(Decoded) as Box<dyn VideoDecoder>))
            }
            TrackKind::Audio => {
                TrackSwitch::Audio(id.map(|_| Box::new(Decoded) as Box<dyn AudioDecoder>))
            }
            TrackKind::Subtitle => TrackSwitch::Subtitle(
                id.map(|_| Box::new(DecodedSubtitle(header)) as Box<dyn SubtitleDecoder>),
            ),
        })
    }

    fn selected_track(&self, kind: TrackKind) -> Option<u32> {
        self.selected[kind_index(&kind)]
    }

    fn interrupt_handle(&self) -> Option<InterruptHandle> {
        Some(self.connection.interrupt.clone())
    }

    fn set_event_sink(&mut self, sink: Sender<PipelineEvent>) {
        self.connection
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .sink = Some(sink);
    }
}

struct Decoded;
struct DecodedSubtitle(Option<String>);

macro_rules! decoded_proxy {
    ($decoder:ident, $proxy:ident, $kind:ident, $output:ty, $($rest:item)*) => {
        impl $decoder for $proxy {
            fn decode(&mut self, packet: Packet, out: &mut Vec<$output>) -> Result<()> {
                let PacketPayload::$kind(value) = packet.payload else {
                    return Err(MediaError::DecoderStopped);
                };
                out.push(value);
                Ok(())
            }

            fn flush(&mut self) {} // Seek and drain are performed by the child before sending packets.
            $($rest)*
        }
    };
}

decoded_proxy!(
    VideoDecoder,
    Decoded,
    DecodedVideo,
    VideoFrame,
    fn drain(&mut self, _out: &mut Vec<VideoFrame>) -> Result<()> {
        Ok(())
    }
);
decoded_proxy!(
    AudioDecoder,
    Decoded,
    DecodedAudio,
    AudioChunk,
    fn drain(&mut self, _out: &mut Vec<AudioChunk>) -> Result<()> {
        Ok(())
    }
);
decoded_proxy!(
    SubtitleDecoder,
    DecodedSubtitle,
    DecodedSubtitle,
    SubtitleEvent,
    fn header(&self) -> Option<String> {
        self.0.clone()
    }
);

/// Preview extractor that keeps background FFmpeg work out of the desktop process too.
#[derive(Debug)]
pub struct SandboxedThumbnail {
    connection: Connection,
}

impl SandboxedThumbnail {
    pub fn open(uri: &str, width: u32) -> Result<Self> {
        Self::open_input(input(uri)?, width, InterruptHandle::new())
    }

    /// Opens a local preview with a handle that can cancel an in-flight extraction.
    pub fn open_file(path: &Path, width: u32, interrupt: InterruptHandle) -> Result<Self> {
        Self::open_input(Input::file(path), width, interrupt)
    }

    fn open_input(input: Input, width: u32, interrupt: InterruptHandle) -> Result<Self> {
        let mut connection = Connection::start(
            &std::env::current_exe()?,
            interrupt,
            matches!(&input, Input::Network(_)),
        )?;
        match connection.request(Command::Open(input, Mode::Thumbnail(width)))? {
            Reply::PreviewOpened(warning) => {
                if warning.as_ref().is_some_and(|s| !wire::text(s, 4096)) {
                    return Err(connection.fail());
                }
                log_warning(warning.as_deref());
                Ok(Self { connection })
            }
            _ => Err(connection.fail()),
        }
    }

    pub fn thumbnail_at(&mut self, time: Micros) -> Result<RgbaImage> {
        self.image(Command::Thumbnail(time))
    }

    pub fn poster(&mut self) -> Result<RgbaImage> {
        self.image(Command::Poster)
    }

    fn image(&mut self, cmd: Command) -> Result<RgbaImage> {
        let Reply::Image {
            width,
            height,
            blob,
        } = self.connection.request(cmd)?
        else {
            return Err(self.connection.fail());
        };
        let len = self.connection.check(wire::rgba_len(width, height))?;
        if len != blob.len as usize {
            return Err(self.connection.fail());
        }
        let data = self.connection.blob(blob);
        Ok(RgbaImage {
            width,
            height,
            data: self.connection.check(data)?.to_vec(),
        })
    }
}

fn log_warning(warning: Option<&str>) {
    if let Some(warning) = warning {
        tracing::warn!(target: "kinora::decoderd", "{warning}");
    }
}

#[derive(Clone, Copy)]
struct Operation {
    started: Instant,
    cancel_epoch: u64,
    read: bool,
}

#[derive(Default)]
struct Progress {
    active: Option<Operation>,
    sink: Option<Sender<PipelineEvent>>,
    buffering: bool,
}

impl Progress {
    fn set_buffering(&mut self, buffering: bool) {
        if std::mem::replace(&mut self.buffering, buffering) != buffering
            && let Some(sink) = &self.sink
        {
            let _ = sink.send(PipelineEvent::Buffering(if buffering { 0 } else { 100 }));
        }
    }

    fn stop(&self) {
        if let Some(sink) = &self.sink {
            let _ = sink.send(PipelineEvent::Error(DECODER_STOPPED.into()));
        }
    }
}

struct Connection {
    reader: process::Input,
    writer: Arc<Mutex<process::Output>>,
    state: Arc<Mutex<Progress>>,
    interrupt: InterruptHandle,
    ring: shared::Ring,
    monitor: Option<JoinHandle<()>>,
    /// Byte service for `Input::Reader` sources.
    serve: Option<reader::ReaderServer>,
    #[cfg(target_os = "linux")]
    notify_monitor: std::os::unix::net::UnixStream,
    pid: u32,
    #[cfg(windows)]
    mapping: process::MappingReader,
    #[cfg(target_os = "macos")]
    frame_memory: std::fs::File,
}

struct WorkerProcess {
    child: process::Decoder,
    reader: process::Input,
    writer: process::Output,
    #[cfg(windows)]
    mapping: process::MappingReader,
    #[cfg(target_os = "macos")]
    frame_memory: std::fs::File,
}

impl std::fmt::Debug for Connection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DecoderConnection").finish_non_exhaustive()
    }
}

impl WorkerProcess {
    #[cfg(target_os = "linux")]
    fn start(exe: &Path) -> Result<Self> {
        struct Launch {
            exe: std::path::PathBuf,
            reply: Sender<Result<WorkerProcess>>,
        }

        static LAUNCHER: OnceLock<io::Result<Sender<Launch>>> = OnceLock::new();
        let launcher = LAUNCHER.get_or_init(|| {
            let (requests, launches) = crossbeam_channel::unbounded::<Launch>();
            // Linux delivers the worker's parent-death signal when its spawning thread
            // exits. A decoder prepared on a temporary thread must survive handover.
            thread::Builder::new()
                .name("kinora-decoder-launch".into())
                .spawn(move || {
                    for launch in launches {
                        let _ = launch.reply.send(Self::spawn(&launch.exe));
                    }
                })?;
            Ok(requests)
        });
        let launcher = launcher
            .as_ref()
            .map_err(|error| io::Error::new(error.kind(), error.to_string()))?;
        let (reply, result) = crossbeam_channel::bounded(1);
        launcher
            .send(Launch {
                exe: exe.to_owned(),
                reply,
            })
            .map_err(|_| MediaError::DecoderStopped)?;
        result.recv().map_err(|_| MediaError::DecoderStopped)?
    }

    #[cfg(not(target_os = "linux"))]
    fn start(exe: &Path) -> Result<Self> {
        Self::spawn(exe)
    }

    fn spawn(exe: &Path) -> Result<Self> {
        let (child, reader, writer, warning) = process::Decoder::start(exe, FLAG)?;
        log_warning(warning.as_deref());
        #[cfg(windows)]
        let (mapping, section) = child.mapping_reader()?;
        #[cfg(windows)]
        {
            let mut writer = &writer;
            wire::write(&mut writer, &Command::Mapping(section))?;
        }
        #[cfg(target_os = "macos")]
        let frame_memory = {
            let memory = shared::macos::create()?;
            shared::macos::send(&writer, &memory)?;
            memory
        };
        Ok(Self {
            child,
            reader,
            writer,
            #[cfg(windows)]
            mapping,
            #[cfg(target_os = "macos")]
            frame_memory,
        })
    }
}

impl Connection {
    fn start(exe: &Path, interrupt: InterruptHandle, network: bool) -> Result<Self> {
        if interrupt.is_interrupted() {
            return Err(MediaError::DecoderStopped);
        }
        Self::attach(WorkerProcess::start(exe)?, interrupt, network, None)
    }

    fn attach(
        process: WorkerProcess,
        interrupt: InterruptHandle,
        network: bool,
        source: Option<reader::Source>,
    ) -> Result<Self> {
        let WorkerProcess {
            child,
            reader,
            writer,
            #[cfg(windows)]
            mapping,
            #[cfg(target_os = "macos")]
            frame_memory,
        } = process;
        let pid = child.id();
        let state = Arc::new(Mutex::new(Progress::default()));
        let writer = Arc::new(Mutex::new(writer));
        let serve = source
            .map(|reader| {
                reader::ReaderServer::start(reader, Arc::clone(&writer), interrupt.clone())
            })
            .transpose()?;
        let shared = Arc::clone(&state);
        let commands = Arc::clone(&writer);
        let stop = interrupt.clone();
        #[cfg(target_os = "linux")]
        let (idle_watch, notify_monitor) = process::idle_watch::IdleWatch::new(&reader)?;
        let monitor = thread::Builder::new()
            .name("kinora-decoder-monitor".into())
            .spawn(move || {
                monitor(
                    child,
                    &stop,
                    &shared,
                    &commands,
                    network,
                    #[cfg(target_os = "linux")]
                    idle_watch,
                )
            })?;
        Ok(Self {
            reader,
            writer,
            state,
            interrupt,
            monitor: Some(monitor),
            serve,
            #[cfg(target_os = "linux")]
            notify_monitor,
            pid,
            ring: shared::Ring::default(),
            #[cfg(windows)]
            mapping,
            #[cfg(target_os = "macos")]
            frame_memory,
        })
    }

    fn request(&mut self, command: Command) -> Result<Reply> {
        if self.interrupt.is_interrupted() {
            return Err(MediaError::DecoderStopped);
        }
        let is_open = matches!(&command, Command::Open(..));
        let result = {
            self.state.lock().unwrap_or_else(|e| e.into_inner()).active = Some(Operation {
                started: Instant::now(),
                cancel_epoch: self.interrupt.cancel_epoch(),
                read: matches!(&command, Command::Read),
            });
            #[cfg(target_os = "linux")]
            process::idle_watch::wake(&self.notify_monitor);
            let write = wire::write(
                &mut *self.writer.lock().unwrap_or_else(|e| e.into_inner()),
                &command,
            );
            write.and_then(|()| self.reply())
        };
        // Keep the watchdog armed until the bulk data has been received and checked.
        if !matches!(
            &result,
            Ok(Reply::Video(_)
                | Reply::Image { .. }
                | Reply::Subtitle(wire::Subtitle {
                    payload: SubtitleData::Bitmap { blob: Some(_), .. },
                    ..
                }))
        ) {
            self.finish();
        }
        match self.check(result)? {
            Reply::Error(message) if wire::text(&message, 4096) => {
                if is_open {
                    Err(MediaError::Open(message))
                } else {
                    Err(MediaError::Decode(message))
                }
            }
            Reply::Error(_) => Err(self.fail()),
            response => Ok(response),
        }
    }

    /// Next reply, answering the child's byte requests on the way. Those are served from the
    /// reader thread, so this never blocks on the reader itself.
    fn reply(&mut self) -> io::Result<Reply> {
        loop {
            match wire::read::<Reply>(&mut self.reader)? {
                Reply::ReadAt(request) => self
                    .serve
                    .as_mut()
                    .ok_or_else(wire::invalid)?
                    .submit(request)?,
                reply => return Ok(reply),
            }
        }
    }

    fn finish(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.active = None;
        state.set_buffering(false);
    }

    fn ready(&mut self, command: Command) -> Result<()> {
        if matches!(self.request(command)?, Reply::Ready) {
            Ok(())
        } else {
            Err(self.fail())
        }
    }

    fn blob(&mut self, blob: Blob) -> io::Result<bytes::Bytes> {
        self.ring.accept(blob)?;
        #[cfg(target_os = "linux")]
        let data = shared::linux::read(&self.reader, blob)?;
        #[cfg(target_os = "macos")]
        let data = shared::macos::read(&self.frame_memory, blob)?;
        #[cfg(windows)]
        let data = self.mapping.read(blob)?;
        #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
        let data: bytes::Bytes = {
            // The isolated decoder worker does not exist on this platform (`enabled()` is false).
            let unsupported: io::Result<bytes::Bytes> =
                Err(io::Error::from(io::ErrorKind::Unsupported));
            unsupported?
        };
        self.finish();
        Ok(data)
    }

    fn check<T>(&self, result: io::Result<T>) -> Result<T> {
        result.map_err(|error| {
            tracing::debug!(target: "kinora::decoderd", %error, "decoder IPC failed");
            self.fail()
        })
    }

    fn fail(&self) -> MediaError {
        self.interrupt.interrupt();
        MediaError::DecoderStopped
    }
}

fn monitor(
    mut child: process::Decoder,
    interrupt: &InterruptHandle,
    state: &Mutex<Progress>,
    writer: &Mutex<process::Output>,
    network: bool,
    #[cfg(target_os = "linux")] mut idle_watch: process::idle_watch::IdleWatch,
) {
    let mut cancelled = None;
    loop {
        if interrupt.is_interrupted() {
            break;
        }
        if !child.running().unwrap_or(false) {
            state.lock().unwrap_or_else(|e| e.into_inner()).stop();
            break;
        }
        let active = {
            let mut state = state.lock().unwrap_or_else(|e| e.into_inner());
            let active = state.active;
            if let Some(op) = active {
                if op.started.elapsed() > DEADLINE {
                    state.stop();
                    break;
                }
                if op.read && network && op.started.elapsed() >= STALL {
                    state.set_buffering(true);
                }
            }
            active
        };
        if let Some(op) = active
            && interrupt.cancel_epoch() != op.cancel_epoch
            && cancelled != Some(op.started)
            && let Ok(mut writer) = writer.try_lock()
        {
            if wire::write(&mut *writer, &Command::Cancel).is_err() {
                break;
            }
            cancelled = Some(op.started);
        }
        #[cfg(target_os = "linux")]
        if active.is_none() {
            if !idle_watch.wait() {
                state.lock().unwrap_or_else(|e| e.into_inner()).stop();
                break;
            }
            continue;
        }
        thread::park_timeout(Duration::from_millis(10));
    }
    child.terminate();
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.interrupt.interrupt();
        if let Some(monitor) = self.monitor.take() {
            #[cfg(target_os = "linux")]
            process::idle_watch::wake(&self.notify_monitor);
            monitor.thread().unpark();
            let _ = monitor.join();
        }
    }
}
