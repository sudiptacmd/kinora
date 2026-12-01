//! Join an approved session and stream the shared file on demand.

use std::collections::HashMap;
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::mpsc as blocking;

use bytes::Bytes;
use iroh::endpoint::{Connection, RecvStream, SendStream};
use iroh::{Endpoint, TransportAddr};
use tokio::io::AsyncReadExt;
use tokio::runtime::Handle;
use tokio::sync::{broadcast, mpsc, watch};
use tokio::task::JoinHandle;

use crate::cache::{BLOCK_SIZE, BlockCache, DEFAULT_CACHE_CAP};
use crate::protocol::{
    self, FileIdentity, FileMeta, JoinMode, Message, ProtocolError, Range, SocialMessage, Sync,
};
use crate::runtime;
use crate::session::{
    APPROVAL_TIMEOUT, CLOCK_SAMPLES, ClockEstimate, CloseConnection, IO_TIMEOUT, QUEUE_CAPACITY,
    RANGE_TIMEOUT, bind_endpoint, close_on_error, decode_ticket, require_end, within,
    write_control,
};
use crate::{Error, NetworkMode, Result, local_time_us};

const READAHEAD_BLOCKS: usize = 4;

/// Configure network access, a possible local copy, and the memory budget.
#[derive(Debug, Clone, Copy)]
pub struct GuestOptions {
    pub network: NetworkMode,
    /// Use fingerprint::fingerprint to identify a candidate local file.
    pub local_file: Option<FileIdentity>,
    /// Cache budget in bytes. The minimum is one 256 KiB block.
    pub cache_capacity: usize,
}

impl Default for GuestOptions {
    fn default() -> Self {
        Self {
            network: NetworkMode::default(),
            local_file: None,
            cache_capacity: DEFAULT_CACHE_CAP,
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
    clock: ClockEstimate,
    outgoing: mpsc::Sender<Message>,
    sync: watch::Receiver<Option<Sync>>,
    social: broadcast::Receiver<SocialMessage>,
    remote: Option<RemoteFile>,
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
                options.cache_capacity,
            )
        });
        let (sync_tx, sync) = watch::channel(None);
        let (social_tx, social) = broadcast::channel(QUEUE_CAPACITY);
        let (outgoing, messages) = mpsc::channel(QUEUE_CAPACITY);
        let transport = connection.0.clone();
        let control = tokio::spawn(async move {
            let result = tokio::select! {
                result = read_host_control(recv, sync_tx, social_tx) => result,
                result = write_host_control(send, messages, &connection.0) => result,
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
            clock,
            outgoing,
            sync,
            social,
            remote,
        })
    }

    pub fn file_meta(&self) -> &FileMeta {
        &self.file_meta
    }

    pub fn mode(&self) -> JoinMode {
        self.mode
    }

    pub fn clock_estimate(&self) -> ClockEstimate {
        self.clock
    }

    /// Subscribe to the latest host state. Updates may be coalesced.
    pub fn subscribe_sync(&self) -> watch::Receiver<Option<Sync>> {
        self.sync.clone()
    }

    /// Subscribe to social messages sent after this call.
    pub fn subscribe_social(&self) -> broadcast::Receiver<SocialMessage> {
        self.social.resubscribe()
    }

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
) -> Result<()> {
    let mut last_seq = None;
    loop {
        match protocol::read_frame(&mut recv).await? {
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
) -> Result<()> {
    while let Some(message) = outgoing.recv().await {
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
    Ok(())
}

type Fetch = blocking::Receiver<io::Result<Bytes>>;

/// A blocking, seekable AVIO source. Read on a media or blocking thread. The
/// networking runtime performs demand reads and up to four speculative reads
/// concurrently. The cache and prefetch buffers exist only in memory.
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
}

impl RemoteFile {
    fn new(connection: Connection, runtime: Handle, size: u64, capacity: usize) -> Self {
        Self {
            connection,
            runtime,
            size,
            pos: 0,
            cache: BlockCache::new(capacity),
            pending: HashMap::new(),
            readahead: READAHEAD_BLOCKS.min(capacity / BLOCK_SIZE - 1),
            sequential: true,
        }
    }

    pub fn len(&self) -> u64 {
        self.size
    }

    pub fn is_empty(&self) -> bool {
        self.size == 0
    }

    fn fetch(&self, index: u64) -> Fetch {
        let offset = index * BLOCK_SIZE as u64;
        let len = (self.size - offset).min(BLOCK_SIZE as u64) as u32;
        let (tx, rx) = blocking::sync_channel(1);
        let connection = self.connection.clone();
        drop(self.runtime.spawn(async move {
            let result = within(
                RANGE_TIMEOUT,
                "fetch range",
                fetch_range(&connection, Range { offset, len }),
            )
            .await;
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
                let block = rx.recv().map_err(|_| {
                    io::Error::new(io::ErrorKind::ConnectionAborted, "range task ended")
                })??;
                self.cache.insert(index, block.clone());
                block
            }
        };
        let start = (self.pos % BLOCK_SIZE as u64) as usize;
        let count = output.len().min(block.len() - start);
        output[..count].copy_from_slice(&block[start..start + count]);
        self.pos += count as u64;
        self.sequential = true;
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
        }
        Ok(pos)
    }
}
