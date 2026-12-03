//! Opening inputs: network options, protocol restrictions and interruptible I/O.
//!
//! Every input (file, network, custom reader) is opened with an `AVIOInterruptCB` backed by
//! [`IoState`]. FFmpeg polls it from inside every blocking read/connect, which gives us
//!
//! * `Pipeline::stop` / `Drop` that never hang on a stalled network read (permanent interrupt),
//! * seeks that abort the read in flight (cancel epoch),
//! * an upper bound for opening + probing (`OpenOptions::open_timeout`),
//! * `Buffering(0)` / `Buffering(100)` events when a read stalls for longer than
//!   `OpenOptions::stall_threshold` and when it resumes.
//!
//! Remote inputs are additionally confined with `protocol_whitelist` so that a hostile
//! playlist/manifest can never make FFmpeg read local files (`file`, `subfile`, `concat`, `pipe`
//! are not whitelisted for network input).

use std::ffi::{CString, c_char, c_int};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crossbeam_channel::Sender;
use ffmpeg_next::{self as ffmpeg, Dictionary, ffi, format};

use crate::error::{MediaError, Result};
use crate::kind::UriKind;
use crate::pipeline::PipelineEvent;
use crate::source::InterruptHandle;

/// Protocols reachable from a network URL. No `file`, `subfile`, `concat`, `pipe`, `fd`.
pub const NETWORK_WHITELIST: &str =
    "http,https,tls,tcp,udp,rtp,rtsp,rtmp,rtmps,hls,dash,crypto,data,srt";
/// Protocols reachable from a local file (e.g. a `.m3u8` next to its segments).
pub const LOCAL_WHITELIST: &str = "file,crypto,data,http,https,tls,tcp,hls,dash";
/// Protocols reachable from data supplied through a custom reader (nothing local or remote).
pub const READER_WHITELIST: &str = "crypto,data";

/// Tunables for opening and reading inputs.
#[derive(Debug, Clone)]
pub struct OpenOptions {
    /// Upper bound for connecting, opening and probing a stream.
    pub open_timeout: Duration,
    /// Per read/write network timeout (FFmpeg `rw_timeout`).
    pub rw_timeout: Duration,
    /// HTTP `User-Agent`.
    pub user_agent: String,
    /// A read that blocks this long raises `PipelineEvent::Buffering(0)`.
    pub stall_threshold: Duration,
}

impl Default for OpenOptions {
    fn default() -> Self {
        Self {
            open_timeout: Duration::from_secs(15),
            rw_timeout: Duration::from_secs(10),
            user_agent: "Kinora".into(),
            stall_threshold: Duration::from_millis(400),
        }
    }
}

/// Shared between the FFmpeg interrupt callback (running on the demux thread, inside FFmpeg)
/// and the owners that want to interrupt it.
pub(crate) struct IoState {
    handle: InterruptHandle,
    base: Instant,
    /// Cancel epoch observed when the current operation began.
    epoch: AtomicU64,
    /// `0` = no operation in flight, otherwise start time in ms since `base` (+1).
    op_start_ms: AtomicU64,
    /// `0` = no deadline.
    deadline_ms: AtomicU64,
    stall_ms: u64,
    buffering: AtomicBool,
    sink: Mutex<Option<Sender<PipelineEvent>>>,
}

impl std::fmt::Debug for IoState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IoState").finish_non_exhaustive()
    }
}

impl IoState {
    pub fn new(stall: Duration) -> Arc<Self> {
        Self::with_handle(stall, InterruptHandle::new())
    }

    pub fn with_handle(stall: Duration, handle: InterruptHandle) -> Arc<Self> {
        Arc::new(Self {
            handle,
            base: Instant::now(),
            epoch: AtomicU64::new(0),
            op_start_ms: AtomicU64::new(0),
            deadline_ms: AtomicU64::new(0),
            stall_ms: stall.as_millis() as u64,
            buffering: AtomicBool::new(false),
            sink: Mutex::new(None),
        })
    }

    pub fn handle(&self) -> InterruptHandle {
        self.handle.clone()
    }

    pub fn set_sink(&self, sink: Sender<PipelineEvent>) {
        if let Ok(mut s) = self.sink.lock() {
            *s = Some(sink);
        }
    }

    fn now_ms(&self) -> u64 {
        self.base.elapsed().as_millis() as u64 + 1
    }

    fn emit(&self, e: PipelineEvent) {
        if let Ok(s) = self.sink.lock()
            && let Some(tx) = s.as_ref()
        {
            let _ = tx.send(e);
        }
    }

    /// Mark the start of a potentially blocking operation.
    pub fn begin_op(&self, deadline: Option<Duration>) {
        self.epoch
            .store(self.handle.cancel_epoch(), Ordering::Release);
        let now = self.now_ms();
        self.deadline_ms.store(
            deadline.map_or(0, |d| now + d.as_millis() as u64),
            Ordering::Release,
        );
        self.op_start_ms.store(now, Ordering::Release);
    }

    pub fn end_op(&self) {
        self.op_start_ms.store(0, Ordering::Release);
        self.deadline_ms.store(0, Ordering::Release);
        if self.buffering.swap(false, Ordering::AcqRel) {
            self.emit(PipelineEvent::Buffering(100));
        }
    }

    /// The `AVIOInterruptCB` body: `true` aborts the blocking call.
    pub fn should_abort(&self) -> bool {
        if self.handle.is_interrupted()
            || self.handle.cancel_epoch() != self.epoch.load(Ordering::Acquire)
        {
            return true;
        }
        let start = self.op_start_ms.load(Ordering::Acquire);
        if start == 0 {
            return false;
        }
        let now = self.now_ms();
        let deadline = self.deadline_ms.load(Ordering::Acquire);
        if deadline != 0 && now > deadline {
            return true;
        }
        if now.saturating_sub(start) > self.stall_ms && !self.buffering.swap(true, Ordering::AcqRel)
        {
            self.emit(PipelineEvent::Buffering(0));
        }
        false
    }

    /// Closure to hand to ffmpeg-next's `*_with_interrupt` constructors.
    pub fn callback(self: &Arc<Self>) -> impl FnMut() -> bool + Send + 'static {
        let st = Arc::clone(self);
        move || st.should_abort()
    }
}

fn dict(pairs: &[(&str, String)]) -> Dictionary<'static> {
    let mut d = Dictionary::new();
    for (k, v) in pairs {
        d.set(k, v);
    }
    d
}

fn micros(d: Duration) -> String {
    d.as_micros().to_string()
}

/// Demuxer/protocol options for `kind`.
fn input_options(
    uri: &str,
    kind: &UriKind,
    opts: &OpenOptions,
    force_tcp: bool,
    ca_file: Option<&str>,
) -> Dictionary<'static> {
    let mut pairs: Vec<(&str, String)> = Vec::new();
    match kind {
        UriKind::File(_) => pairs.push(("protocol_whitelist", LOCAL_WHITELIST.into())),
        _ => {
            pairs.push(("protocol_whitelist", NETWORK_WHITELIST.into()));
            if let Some(ca_file) = ca_file {
                pairs.push(("ca_file", ca_file.into()));
            }
            pairs.push(("user_agent", opts.user_agent.clone()));
            pairs.push(("rw_timeout", micros(opts.rw_timeout)));
            pairs.push(("timeout", micros(opts.rw_timeout)));
            let scheme = uri
                .split_once("://")
                .map_or("", |(s, _)| s)
                .to_ascii_lowercase();
            if scheme.starts_with("http") {
                pairs.push(("reconnect", "1".into()));
                pairs.push(("reconnect_streamed", "1".into()));
                pairs.push(("reconnect_on_network_error", "1".into()));
                pairs.push(("reconnect_delay_max", "5".into()));
                pairs.push(("multiple_requests", "1".into()));
            }
            if scheme.starts_with("rtsp") && force_tcp {
                pairs.push(("rtsp_transport", "tcp".into()));
            }
        }
    }
    dict(&pairs)
}

/// Open a file path or network URL with interrupt support.
pub(crate) fn open_url(
    uri: &str,
    kind: &UriKind,
    opts: &OpenOptions,
    io: &Arc<IoState>,
) -> Result<format::context::Input> {
    open_url_with_ca(uri, kind, opts, io, None)
}

pub(crate) fn open_url_with_ca(
    uri: &str,
    kind: &UriKind,
    opts: &OpenOptions,
    io: &Arc<IoState>,
    ca_file: Option<&str>,
) -> Result<format::context::Input> {
    let is_rtsp = matches!(kind, UriKind::Network { scheme } if scheme.starts_with("rtsp"));
    let mut force_tcp = false;
    loop {
        io.begin_op(Some(opts.open_timeout));
        let dict = input_options(uri, kind, opts, force_tcp, ca_file);
        let result = match kind {
            // The explicit `file:` prefix stops FFmpeg from interpreting a path such as
            // `concat:a|b` or `subfile,,start,0,:x` as a protocol chain.
            UriKind::File(p) => format::input_with_interrupt_and_dictionary(
                &format!("file:{}", p.display()),
                io.callback(),
                dict,
            ),
            _ => match ca_file {
                Some(ca_file) => open_tls_input(uri, dict, io, ca_file),
                None => format::input_with_interrupt_and_dictionary(uri, io.callback(), dict),
            },
        };
        io.end_op();
        match result {
            Ok(i) => return Ok(i),
            // UDP transport often fails behind NAT/firewalls: retry once over TCP.
            Err(_) if is_rtsp && !force_tcp && !io.handle.is_interrupted() => force_tcp = true,
            Err(e) => return Err(MediaError::Open(format!("{uri}: {e}"))),
        }
    }
}

type IoOpen = unsafe extern "C" fn(
    *mut ffi::AVFormatContext,
    *mut *mut ffi::AVIOContext,
    *const c_char,
    c_int,
    *mut *mut ffi::AVDictionary,
) -> c_int;

// A decoder worker serves one input. Keep the CA path and default opener available
// to all nested AVIO requests made by its demuxer, including HLS and DASH.
static TLS_IO: OnceLock<(CString, IoOpen)> = OnceLock::new();

fn open_tls_input(
    uri: &str,
    dict: Dictionary<'_>,
    io: &Arc<IoState>,
    ca_file: &str,
) -> std::result::Result<format::context::Input, ffmpeg::Error> {
    let uri = CString::new(uri).map_err(|_| ffmpeg::Error::InvalidData)?;
    let ca_file = CString::new(ca_file).map_err(|_| ffmpeg::Error::InvalidData)?;
    let interrupt = ffmpeg::util::interrupt::new(Box::new(io.callback()));

    // SAFETY: FFmpeg owns the context allocation. The URI and options remain valid during
    // open, and the interrupt guard lives until either failure cleanup or the input's drop.
    unsafe {
        let mut context = ffi::avformat_alloc_context();
        if context.is_null() {
            return Err(ffmpeg::Error::Other {
                errno: ffmpeg::error::ENOMEM,
            });
        }
        let Some(default_open) = (*context).io_open else {
            ffi::avformat_free_context(context);
            return Err(ffmpeg::Error::InvalidData);
        };
        let (actual_ca, _) = TLS_IO.get_or_init(|| (ca_file.clone(), default_open));
        if *actual_ca != ca_file {
            ffi::avformat_free_context(context);
            return Err(ffmpeg::Error::InvalidData);
        }
        (*context).io_open = Some(open_nested_tls);
        (*context).interrupt_callback = interrupt.interrupt;
        let mut options = dict.disown();
        let status =
            ffi::avformat_open_input(&mut context, uri.as_ptr(), ptr::null_mut(), &mut options);
        drop(Dictionary::own(options));
        if status < 0 {
            return Err(ffmpeg::Error::from(status)); // FFmpeg frees the context on open failure.
        }
        let status = ffi::avformat_find_stream_info(context, ptr::null_mut());
        if status < 0 {
            ffi::avformat_close_input(&mut context);
            return Err(ffmpeg::Error::from(status));
        }
        Ok(format::context::Input::wrap_with_interrupt(
            context,
            interrupt.guard,
        ))
    }
}

unsafe extern "C" fn open_nested_tls(
    context: *mut ffi::AVFormatContext,
    avio: *mut *mut ffi::AVIOContext,
    url: *const c_char,
    flags: c_int,
    options: *mut *mut ffi::AVDictionary,
) -> c_int {
    let Some((ca_file, open)) = TLS_IO.get() else {
        return ffi::AVERROR(ffmpeg::error::EINVAL);
    };
    let mut allocated = ptr::null_mut();
    let dict = if options.is_null() {
        &mut allocated
    } else {
        options
    };
    // SAFETY: FFmpeg supplied live callback arguments. The CA path is NUL-terminated and
    // av_dict_set copies it. Delegate to FFmpeg's original opener to preserve its protocol
    // whitelist and interrupt behavior. Free only the dictionary allocated by this callback.
    unsafe {
        let set = ffi::av_dict_set(
            dict,
            c"ca_file".as_ptr(),
            ca_file.as_ptr(),
            ffi::AV_DICT_DONT_OVERWRITE,
        );
        let result = if set < 0 {
            set
        } else {
            open(context, avio, url, flags, dict)
        };
        ffi::av_dict_free(&mut allocated);
        result
    }
}

/// Open a custom `Read + Seek` reader with interrupt support.
pub(crate) fn open_reader<R: std::io::Read + std::io::Seek + Send + 'static>(
    reader: R,
    name_hint: Option<&str>,
    opts: &OpenOptions,
    io: &Arc<IoState>,
) -> Result<format::context::Input> {
    let sio = format::context::StreamIo::from_read_seek(reader)
        .map_err(|e| MediaError::Open(e.to_string()))?;
    let dict = dict(&[("protocol_whitelist", READER_WHITELIST.to_string())]);
    io.begin_op(Some(opts.open_timeout));
    let r = format::input_from_stream_with_interrupt(sio, name_hint, Some(dict), io.callback());
    io.end_op();
    r.map_err(|e| MediaError::Open(e.to_string()))
}

/// Open sequential fMP4 with AVIO seeking disabled and a short stream-info probe.
pub(crate) fn open_live_reader<R: std::io::Read + Send + 'static>(
    reader: R,
    opts: &OpenOptions,
    io: &Arc<IoState>,
) -> Result<format::context::Input> {
    let sio = format::context::StreamIo::from_read(reader)
        .map_err(|e| MediaError::Open(e.to_string()))?;
    let dict = dict(&[
        ("protocol_whitelist", READER_WHITELIST.to_string()),
        ("probesize", "32768".into()),
        ("analyzeduration", "100000".into()),
        ("fpsprobesize", "0".into()),
    ]);
    io.begin_op(Some(opts.open_timeout));
    let result =
        format::input_from_stream_with_interrupt(sio, Some("movie.mp4"), Some(dict), io.callback());
    io.end_op();
    result.map_err(|e| MediaError::Open(e.to_string()))
}
