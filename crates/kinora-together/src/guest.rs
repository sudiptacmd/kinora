//! Join an approved session and stream the shared file on demand.

use std::collections::HashMap;
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc as blocking;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use bytes::Bytes;
use iroh::endpoint::{Connection, RecvStream, SendStream};
use iroh::{Endpoint, TransportAddr};
use tokio::io::AsyncReadExt;
use tokio::runtime::Handle;
use tokio::sync::{broadcast, mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time::MissedTickBehavior;

use crate::cache::{BLOCK_SIZE, BlockCache, DEFAULT_CACHE_CAP};
use crate::protocol::{
    self, FileIdentity, FileMeta, JoinMode, Message, ProtocolError, Range, SocialMessage, Sync,
};
use crate::runtime;
use crate::session::{
    APPROVAL_TIMEOUT, CLOCK_SAMPLES, ClockEstimate, ClockFilter, CloseConnection, IO_TIMEOUT,
    QUEUE_CAPACITY, RANGE_TIMEOUT, Route, bind_endpoint, close_on_error, decode_ticket,
    require_end, sample_route, within, write_control,
};
use crate::{Error, NetworkMode, Result, local_time_us};

const DEFAULT_READAHEAD_BLOCKS: usize = 8;
const DEFAULT_READ_TIMEOUT: Duration = Duration::from_secs(30);
const CANCEL_POLL: Duration = Duration::from_millis(25);
const DEFAULT_CLOCK_REFRESH: Duration = Duration::from_secs(5);
const HEALTH_SCAN_BLOCKS: u64 = 64;

/// Configure network access, a possible local copy, and the memory budget.
#[derive(Debug, Clone, Copy)]
pub struct GuestOptions {
    /// How to reach the host.
    pub network: NetworkMode,
    /// Use fingerprint::fingerprint to identify a candidate local file.
    pub local_file: Option<FileIdentity>,
    /// Cache budget in bytes. The minimum is one 256 KiB block.
    pub cache_capacity: usize,
    /// Blocks (256 KiB each) fetched ahead of sequential reads.
    pub readahead_blocks: usize,
    /// How long one blocking read may wait for the network before failing with
    /// `TimedOut`.
    pub read_timeout: Duration,
    /// How often the clock offset is re-measured with a Ping.
    pub clock_refresh: Duration,
}

impl Default for GuestOptions {
    fn default() -> Self {
        Self {
            network: NetworkMode::default(),
            local_file: None,
            cache_capacity: DEFAULT_CACHE_CAP,
            readahead_blocks: DEFAULT_READAHEAD_BLOCKS,
            read_timeout: DEFAULT_READ_TIMEOUT,
            clock_refresh: DEFAULT_CLOCK_REFRESH,
        }
    }
}

/// An approved guest connection. Keep this handle alive while reading RemoteFile.
#[derive(Debug)]
pub struct GuestSession {
    endpoint: Endpoint,
    connection: Connection,
    runtime: Handle,
    control: JoinHandle<Result<()>>,
    file_meta: FileMeta,
    mode: JoinMode,
    clock: watch::Receiver<ClockEstimate>,
    outgoing: mpsc::Sender<Message>,
    sync: watch::Receiver<Option<Sync>>,
    social: broadcast::Receiver<SocialMessage>,
    remote: Option<RemoteFile>,
    remote_stats: Option<Arc<RemoteStats>>,
    canceller: Option<ReadCanceller>,
}

/// Live health of a guest's connection to the host.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ConnectionQuality {
    /// Direct IP path or relayed.
    pub route: Route,
    /// Transport round-trip time of the selected path, when known.
    pub path_rtt: Option<Duration>,
    /// Latest application-level clock estimate (offset and RTT).
    pub clock: ClockEstimate,
    /// Contiguous bytes cached ahead of the playback position (stream mode).
    pub buffered_ahead_bytes: u64,
    /// Recent download throughput in bits per second, or 0 if nothing was fetched yet.
    pub download_bps: u64,
    /// Number of failed network reads so far.
    pub read_errors: u64,
}

impl GuestSession {
    /// Connect from the host's ticket, request approval, and calibrate the clock.
    /// This future can run on any executor. Network tasks run on Together's runtime.
    pub async fn connect(ticket: &str, options: GuestOptions) -> Result<Self> {
        if options.cache_capacity < BLOCK_SIZE {
            return Err(Error::Configuration(
                "the cache must hold at least one 256 KiB block",
            ));
        }
        let mut addr = decode_ticket(ticket)?;
        if options.network != NetworkMode::RelayAndDirect {
            addr.addrs.retain(|addr| {
                matches!(addr, TransportAddr::Ip(socket)
                    if options.network != NetworkMode::Loopback || socket.ip().is_loopback())
            });
            if addr.is_empty() {
                return Err(Error::InvalidTicket);
            }
        }
        runtime::run(async move {
            let endpoint = bind_endpoint(options.network, false).await?;
            let connection = within(IO_TIMEOUT, "connect", async {
                endpoint
                    .connect(addr, protocol::ALPN)
                    .await
                    .map_err(Error::transport)
            })
            .await?;
            Self::join(endpoint, CloseConnection(connection), options).await
        })
        .await
    }

    async fn join(
        endpoint: Endpoint,
        connection: CloseConnection,
        options: GuestOptions,
    ) -> Result<Self> {
        let handshake = join_host(&connection.0, options.local_file).await;
        close_on_error(&connection.0, &handshake);
        let (send, recv, file_meta, mode, clock) = handshake?;

        let runtime = Handle::current();
        let remote = (mode == JoinMode::Stream).then(|| {
            RemoteFile::new(
                connection.0.clone(),
                runtime.clone(),
                file_meta.size,
                options,
            )
        });
        let remote_stats = remote.as_ref().map(|remote| Arc::clone(&remote.stats));
        let canceller = remote.as_ref().map(RemoteFile::canceller);
        let (clock_tx, clock_rx) = watch::channel(clock);
        let (sync_tx, sync) = watch::channel(None);
        let (social_tx, social) = broadcast::channel(QUEUE_CAPACITY);
        let (outgoing, messages) = mpsc::channel(QUEUE_CAPACITY);
        let transport = connection.0.clone();
        let control = tokio::spawn(async move {
            let result = tokio::select! {
                result = read_host_control(recv, sync_tx, social_tx, clock_tx) => result,
                result = write_host_control(send, messages, &connection.0, options.clock_refresh) => result,
            };
            close_on_error(&connection.0, &result);
            result
        });

        Ok(Self {
            endpoint,
            connection: transport,
            runtime,
            control,
            file_meta,
            mode,
            clock: clock_rx,
            outgoing,
            sync,
            social,
            remote,
            remote_stats,
            canceller,
        })
    }

    /// Name, size, duration and fingerprint of the host's file.
    pub fn file_meta(&self) -> &FileMeta {
        &self.file_meta
    }

    /// Whether this guest streams the file or plays its own identical copy.
    pub fn mode(&self) -> JoinMode {
        self.mode
    }

    /// Latest host-clock estimate. It is refreshed every few seconds.
    pub fn clock_estimate(&self) -> ClockEstimate {
        *self.clock.borrow()
    }

    /// Subscribe to clock estimate refreshes (one per answered Ping).
    pub fn subscribe_clock(&self) -> watch::Receiver<ClockEstimate> {
        self.clock.clone()
    }

    /// Snapshot connection health: route, RTT, buffer and throughput.
    pub fn quality(&self) -> ConnectionQuality {
        let (route, path_rtt) = sample_route(&self.connection);
        let (buffered_ahead_bytes, download_bps, read_errors) = self
            .remote_stats
            .as_ref()
            .map_or((0, 0, 0), |stats| stats.snapshot());
        ConnectionQuality {
            route,
            path_rtt,
            clock: self.clock_estimate(),
            buffered_ahead_bytes,
            download_bps,
            read_errors,
        }
    }

    /// A handle that aborts blocking reads of the remote file from any thread.
    pub fn read_canceller(&self) -> Option<ReadCanceller> {
        self.canceller.clone()
    }

    /// Subscribe to the latest host state. Updates may be coalesced.
    pub fn subscribe_sync(&self) -> watch::Receiver<Option<Sync>> {
        self.sync.clone()
    }

    /// Subscribe to social messages sent after this call.
    pub fn subscribe_social(&self) -> broadcast::Receiver<SocialMessage> {
        self.social.resubscribe()
    }

    /// Send chat or a reaction to the host and the other guests.
    pub fn send_social(&self, message: SocialMessage) -> Result<()> {
        message.validate()?;
        self.outgoing
            .try_send(message.into_wire())
            .map_err(|error| match error {
                mpsc::error::TrySendError::Full(_) => Error::QueueFull,
                mpsc::error::TrySendError::Closed(_) => Error::Closed,
            })
    }

    /// Take the session's reader once. Sync-only sessions use the local file instead.
    pub fn take_remote_file(&mut self) -> Option<RemoteFile> {
        self.remote.take()
    }

    /// The underlying QUIC connection, for diagnostics and protocol tests.
    pub fn connection(&self) -> Connection {
        self.connection.clone()
    }

    /// Wait for transport closure on any executor.
    pub async fn disconnected(&self) {
        self.connection.closed().await;
    }

    /// Send Bye and wait for the peer to close. Dropping the handle closes immediately.
    pub async fn leave(mut self) -> Result<()> {
        self.outgoing
            .send(Message::Bye)
            .await
            .map_err(|_| Error::Closed)?;
        (&mut self.control).await?
    }
}

impl Drop for GuestSession {
    fn drop(&mut self) {
        if let Some(canceller) = &self.canceller {
            canceller.cancel();
        }
        self.connection.close(0u8.into(), b"guest left");
        self.control.abort();
        let endpoint = self.endpoint.clone();
        drop(self.runtime.spawn(async move { endpoint.close().await }));
    }
}

async fn join_host(
    connection: &Connection,
    local_file: Option<FileIdentity>,
) -> Result<(SendStream, RecvStream, FileMeta, JoinMode, ClockEstimate)> {
    let (mut send, mut recv) = within(IO_TIMEOUT, "open control stream", async {
        connection.open_bi().await.map_err(Error::transport)
    })
    .await?;
    write_control(&mut send, &Message::JoinRequest { local_file }).await?;
    let message = within(APPROVAL_TIMEOUT + IO_TIMEOUT, "host approval", async {
        Ok(protocol::read_frame(&mut recv).await?)
    })
    .await?;
    let file_meta = match message {
        Message::Hello { file_meta } => file_meta,
        Message::JoinReject => return Err(Error::JoinRejected),
        _ => return Err(ProtocolError::Unexpected("host response to join").into()),
    };
    let message = within(IO_TIMEOUT, "join accept", async {
        Ok(protocol::read_frame(&mut recv).await?)
    })
    .await?;
    let Message::JoinAccept { mode } = message else {
        return Err(ProtocolError::Unexpected("message before join accept").into());
    };
    if (mode == JoinMode::SyncOnly) != (local_file == Some(file_meta.identity())) {
        return Err(ProtocolError::Invalid("join mode").into());
    }
    let mut best: Option<ClockEstimate> = None;
    for _ in 0..CLOCK_SAMPLES {
        let guest_send_us = local_time_us();
        write_control(&mut send, &Message::Ping { guest_send_us }).await?;
        let message = within(IO_TIMEOUT, "pong", async {
            Ok(protocol::read_frame(&mut recv).await?)
        })
        .await?;
        let guest_recv_us = local_time_us();
        let Message::Pong {
            guest_send_us: echoed,
            host_recv_us,
            host_send_us,
        } = message
        else {
            return Err(ProtocolError::Unexpected("message during clock calibration").into());
        };
        if echoed != guest_send_us {
            return Err(ProtocolError::Invalid("pong echo").into());
        }
        let sample =
            ClockEstimate::sample(guest_send_us, host_recv_us, host_send_us, guest_recv_us);
        if best.is_none_or(|previous| sample.rtt_us < previous.rtt_us) {
            best = Some(sample);
        }
    }
    let clock = best.ok_or(ProtocolError::Invalid("no clock samples"))?;
    Ok((send, recv, file_meta, mode, clock))
}

async fn read_host_control(
    mut recv: RecvStream,
    sync: watch::Sender<Option<Sync>>,
    social: broadcast::Sender<SocialMessage>,
    clock: watch::Sender<ClockEstimate>,
) -> Result<()> {
    let mut last_seq = None;
    let mut filter = ClockFilter::new(*clock.borrow());
    loop {
        match protocol::read_frame(&mut recv).await? {
            Message::Pong {
                guest_send_us,
                host_recv_us,
                host_send_us,
            } => {
                let guest_recv_us = local_time_us();
                // Ignore replies to pings we never sent (or absurdly old ones).
                if guest_send_us <= guest_recv_us && guest_recv_us - guest_send_us < 60_000_000 {
                    let sample = ClockEstimate::sample(
                        guest_send_us,
                        host_recv_us,
                        host_send_us,
                        guest_recv_us,
                    );
                    clock.send_replace(filter.update(sample));
                }
            }
            Message::Sync(update) => {
                if last_seq.is_some_and(|seq| seq >= update.seq) {
                    return Err(ProtocolError::Invalid("sync sequence").into());
                }
                last_seq = Some(update.seq);
                sync.send_replace(Some(update));
            }
            Message::Chat(text) => {
                let _ = social.send(SocialMessage::Chat(text));
            }
            Message::Reaction(text) => {
                let _ = social.send(SocialMessage::Reaction(text));
            }
            Message::Bye => return within(IO_TIMEOUT, "host bye", require_end(&mut recv)).await,
            _ => return Err(ProtocolError::Unexpected("host control message").into()),
        }
    }
}

async fn write_host_control(
    mut send: SendStream,
    mut outgoing: mpsc::Receiver<Message>,
    connection: &Connection,
    clock_refresh: Duration,
) -> Result<()> {
    let clock_refresh = clock_refresh.max(Duration::from_millis(50));
    let mut refresh =
        tokio::time::interval_at(tokio::time::Instant::now() + clock_refresh, clock_refresh);
    refresh.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        let message = tokio::select! {
            message = outgoing.recv() => match message {
                Some(message) => message,
                None => return Ok(()),
            },
            _ = refresh.tick() => Message::Ping { guest_send_us: local_time_us() },
        };
        write_control(&mut send, &message).await?;
        if message == Message::Bye {
            send.finish().map_err(Error::transport)?;
            return within(IO_TIMEOUT, "leave session", async {
                connection.closed().await;
                Ok(())
            })
            .await;
        }
    }
}

type Fetch = blocking::Receiver<io::Result<Bytes>>;

/// Aborts blocking reads. Cloneable and usable from any thread, for example from
/// FFmpeg's interrupt callback or when the user closes the player. Once
/// cancelled, every read on the file fails with `ConnectionAborted`.
#[derive(Debug, Clone)]
pub struct ReadCanceller(Arc<AtomicBool>);

impl ReadCanceller {
    /// Make current and future reads fail promptly (within about 25 ms).
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }

    /// Whether `cancel` has been called.
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

/// Counters shared between a RemoteFile and the session that reports on it.
#[derive(Debug, Default)]
struct RemoteStats {
    buffered_ahead: AtomicU64,
    errors: AtomicU64,
    in_flight: AtomicUsize,
    rate: Mutex<f64>,
}

impl RemoteStats {
    fn snapshot(&self) -> (u64, u64, u64) {
        let rate = *self.rate.lock().unwrap_or_else(PoisonError::into_inner);
        (
            self.buffered_ahead.load(Ordering::Relaxed),
            (rate * 8.0) as u64,
            self.errors.load(Ordering::Relaxed),
        )
    }

    /// Record a finished block fetch. Fetches overlap, so scale the per-fetch
    /// rate by the number in flight to approximate link throughput.
    fn record(&self, bytes: usize, elapsed: Duration, concurrent: usize) {
        let secs = elapsed.as_secs_f64().max(1e-4);
        let sample = bytes as f64 / secs * concurrent.max(1) as f64;
        let mut rate = self.rate.lock().unwrap_or_else(PoisonError::into_inner);
        *rate = if *rate == 0.0 {
            sample
        } else {
            *rate * 0.7 + sample * 0.3
        };
    }
}

/// A blocking, seekable AVIO source implementing std `Read + Seek`. Read it on a
/// media or blocking thread. The networking runtime performs demand reads and
/// sequential readahead concurrently. The block cache is a sparse in-memory LRU
/// (default 256 MiB); nothing is ever written to disk. Reads can be aborted with
/// a [`ReadCanceller`] and fail with `TimedOut` after the configured timeout.
#[derive(Debug)]
pub struct RemoteFile {
    connection: Connection,
    runtime: Handle,
    size: u64,
    pos: u64,
    cache: BlockCache,
    pending: HashMap<u64, Fetch>,
    readahead: usize,
    sequential: bool,
    read_timeout: Duration,
    cancelled: Arc<AtomicBool>,
    stats: Arc<RemoteStats>,
}

impl RemoteFile {
    fn new(connection: Connection, runtime: Handle, size: u64, options: GuestOptions) -> Self {
        Self {
            connection,
            runtime,
            size,
            pos: 0,
            cache: BlockCache::new(options.cache_capacity),
            pending: HashMap::new(),
            readahead: options
                .readahead_blocks
                .min(options.cache_capacity / BLOCK_SIZE - 1),
            sequential: true,
            read_timeout: options.read_timeout,
            cancelled: Arc::new(AtomicBool::new(false)),
            stats: Arc::new(RemoteStats::default()),
        }
    }

    /// Size of the remote file in bytes.
    pub fn len(&self) -> u64 {
        self.size
    }

    /// Whether the remote file is empty.
    pub fn is_empty(&self) -> bool {
        self.size == 0
    }

    /// A handle to abort this file's blocking reads from another thread.
    pub fn canceller(&self) -> ReadCanceller {
        ReadCanceller(Arc::clone(&self.cancelled))
    }

    fn fetch(&self, index: u64) -> Fetch {
        let offset = index * BLOCK_SIZE as u64;
        let len = (self.size - offset).min(BLOCK_SIZE as u64) as u32;
        let (tx, rx) = blocking::sync_channel(1);
        let connection = self.connection.clone();
        let stats = Arc::clone(&self.stats);
        let concurrent = stats.in_flight.fetch_add(1, Ordering::Relaxed) + 1;
        drop(self.runtime.spawn(async move {
            let started = Instant::now();
            let result = within(
                RANGE_TIMEOUT,
                "fetch range",
                fetch_range(&connection, Range { offset, len }),
            )
            .await;
            stats.in_flight.fetch_sub(1, Ordering::Relaxed);
            match &result {
                Ok(block) => stats.record(block.len(), started.elapsed(), concurrent),
                Err(_) => {
                    stats.errors.fetch_add(1, Ordering::Relaxed);
                }
            }
            close_on_error(&connection, &result);
            let result = result.map_err(|error| {
                let kind = match error {
                    Error::Protocol(_) => io::ErrorKind::InvalidData,
                    Error::Timeout(_) => io::ErrorKind::TimedOut,
                    Error::Transport(_) | Error::Closed => io::ErrorKind::ConnectionAborted,
                    Error::Io(error) => return error,
                    _ => io::ErrorKind::Other,
                };
                io::Error::new(kind, error)
            });
            let _ = tx.send(result);
        }));
        rx
    }

    fn collect_prefetch(&mut self) {
        self.pending.retain(|&index, rx| match rx.try_recv() {
            Ok(Ok(block)) => {
                self.cache.insert(index, block);
                false
            }
            Ok(Err(_)) | Err(blocking::TryRecvError::Disconnected) => false,
            Err(blocking::TryRecvError::Empty) => true,
        });
    }

    fn prefetch(&mut self, index: u64) {
        let last = (self.size - 1) / BLOCK_SIZE as u64;
        for next in index + 1..=(index + self.readahead as u64).min(last) {
            if self.pending.len() >= self.readahead {
                break;
            }
            if !self.pending.contains_key(&next) && !self.cache.contains(next) {
                self.pending.insert(next, self.fetch(next));
            }
        }
    }

    fn aborted() -> io::Error {
        io::Error::new(io::ErrorKind::ConnectionAborted, "remote read cancelled")
    }

    /// Wait for a block, polling so cancellation takes effect promptly.
    fn wait(&self, rx: &Fetch) -> io::Result<Bytes> {
        let deadline = Instant::now() + self.read_timeout;
        loop {
            if self.cancelled.load(Ordering::Acquire) {
                return Err(Self::aborted());
            }
            match rx.recv_timeout(CANCEL_POLL) {
                Ok(result) => return result,
                Err(blocking::RecvTimeoutError::Timeout) if Instant::now() < deadline => {}
                Err(blocking::RecvTimeoutError::Timeout) => {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "timed out waiting for the host",
                    ));
                }
                Err(blocking::RecvTimeoutError::Disconnected) => {
                    return Err(io::Error::new(
                        io::ErrorKind::ConnectionAborted,
                        "range task ended",
                    ));
                }
            }
        }
    }

    /// Publish how many bytes are cached contiguously after the read position.
    fn update_health(&self) {
        let first = self.pos / BLOCK_SIZE as u64;
        let mut index = first;
        while index < first + HEALTH_SCAN_BLOCKS && self.cache.contains(index) {
            index += 1;
        }
        let end = (index * BLOCK_SIZE as u64).min(self.size);
        self.stats
            .buffered_ahead
            .store(end.saturating_sub(self.pos), Ordering::Relaxed);
    }
}

async fn fetch_range(connection: &Connection, range: Range) -> Result<Bytes> {
    let (mut send, mut recv) = connection.open_bi().await.map_err(Error::transport)?;
    protocol::write_frame(&mut send, &Message::Range(range)).await?;
    send.finish().map_err(Error::transport)?;
    let mut data = vec![0; range.len as usize];
    if let Err(error) = AsyncReadExt::read_exact(&mut recv, &mut data).await {
        if error.kind() == io::ErrorKind::UnexpectedEof {
            return Err(ProtocolError::Invalid("truncated range response").into());
        }
        return Err(error.into());
    }
    require_end(&mut recv).await?;
    Ok(Bytes::from(data))
}

impl Read for RemoteFile {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if self.cancelled.load(Ordering::Acquire) {
            return Err(Self::aborted());
        }
        if output.is_empty() || self.pos >= self.size {
            return Ok(0);
        }
        self.collect_prefetch();
        let index = self.pos / BLOCK_SIZE as u64;
        let cached = self.cache.get(index);
        if self.sequential {
            self.prefetch(index);
        }
        let block = match cached {
            Some(block) => block,
            None => {
                let rx = self
                    .pending
                    .remove(&index)
                    .unwrap_or_else(|| self.fetch(index));
                let block = self.wait(&rx)?;
                self.cache.insert(index, block.clone());
                block
            }
        };
        let start = (self.pos % BLOCK_SIZE as u64) as usize;
        let count = output.len().min(block.len() - start);
        output[..count].copy_from_slice(&block[start..start + count]);
        self.pos += count as u64;
        self.sequential = true;
        self.update_health();
        Ok(count)
    }
}

impl Seek for RemoteFile {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let pos = match from {
            SeekFrom::Start(pos) => Some(pos),
            SeekFrom::Current(delta) => self.pos.checked_add_signed(delta),
            SeekFrom::End(delta) => self.size.checked_add_signed(delta),
        }
        .ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "seek position out of bounds")
        })?;
        if pos != self.pos {
            self.sequential = false;
            self.pos = pos;
            self.update_health();
        }
        Ok(pos)
    }
}
