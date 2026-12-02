//! Host an approved Watch Together session backed by a single read-only file.

use std::fs::File;
use std::future::Future;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use iroh::endpoint::{Connection, RecvStream, SendStream};
use iroh::{Endpoint, EndpointId};
use kinora_core::{Micros, PlaybackState};
use tokio::io::AsyncWriteExt;
use tokio::runtime::Handle;
use tokio::sync::{Mutex as AsyncMutex, broadcast, mpsc, oneshot, watch};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::{Instant, sleep_until, timeout};

use crate::fingerprint::fingerprint_file;
use crate::protocol::{
    FileMeta, JoinMode, Message, ProtocolError, SocialMessage, Sync, read_frame,
};
use crate::runtime;
use crate::session::{
    APPROVAL_TIMEOUT, CLOCK_SAMPLES, CloseConnection, IO_TIMEOUT, MAX_ACTIVE_RANGES,
    QUEUE_CAPACITY, RANGE_TIMEOUT, bind_endpoint, close_on_error, encode_ticket, require_end,
    within, write_control,
};
use crate::{Error, NetworkMode, Result, local_time_us};

const MAX_PEERS: usize = 16;
const RANGE_CHUNK_BYTES: usize = 64 * 1024;
const SOCIAL_INTERVAL: Duration = Duration::from_millis(50);
const RANGE_REQUEST_INTERVAL: Duration = Duration::from_micros(7_812);
const RANGE_BYTES_PER_SEC: u32 = 32 * 1024 * 1024;
const PING_INTERVAL: Duration = Duration::from_millis(250);
const BURST_WINDOW: Duration = Duration::from_millis(125);

/// An incoming request to join, with the identity authenticated by iroh.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JoinApproval {
    /// The guest's authenticated public key.
    pub peer: EndpointId,
    /// Whether the guest streams the file or already has an identical copy.
    pub mode: JoinMode,
}

/// Something that happened in a hosted session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostEvent {
    /// A guest was approved and finished clock calibration.
    Joined(JoinApproval),
    /// A previously joined guest disconnected.
    Left(EndpointId),
    /// A guest sent chat or a reaction.
    Social {
        /// The author.
        peer: EndpointId,
        /// The validated message.
        message: SocialMessage,
    },
}

/// Running host. Dropping this handle closes the session and all guest connections.
#[derive(Debug)]
pub struct HostSession {
    endpoint: Endpoint,
    listening: JoinHandle<()>,
    runtime: Handle,
    network: NetworkMode,
    file_meta: FileMeta,
    sync: watch::Sender<Option<Sync>>,
    social: broadcast::Sender<(Option<EndpointId>, SocialMessage)>,
    events: broadcast::Sender<HostEvent>,
}

impl HostSession {
    /// Open and fingerprint the selected file, then bind a host endpoint. The
    /// approval callback runs on Together's runtime and should return true to admit
    /// the guest. A channel and a oneshot reply can bridge approval to the UI.
    /// Keep the file contents stable for the duration of the session.
    pub async fn bind<F, Fut>(
        path: impl AsRef<Path>,
        duration_us: Micros,
        network: NetworkMode,
        approve: F,
    ) -> Result<Self>
    where
        F: Fn(JoinApproval) -> Fut + Send + std::marker::Sync + 'static,
        Fut: Future<Output = bool> + Send + 'static,
    {
        let path = path.as_ref().to_owned();
        runtime::run(Self::start(path, duration_us, network, approve)).await
    }

    async fn start<F, Fut>(
        path: PathBuf,
        duration_us: Micros,
        network: NetworkMode,
        approve: F,
    ) -> Result<Self>
    where
        F: Fn(JoinApproval) -> Fut + Send + std::marker::Sync + 'static,
        Fut: Future<Output = bool> + Send + 'static,
    {
        if duration_us < 0 {
            return Err(Error::Configuration("media duration must be nonnegative"));
        }
        let (file, file_meta) = tokio::task::spawn_blocking(move || {
            let name = path
                .file_name()
                .ok_or(Error::Configuration("shared file must have a name"))?
                .to_string_lossy()
                .into_owned();
            let mut file = File::open(path)?;
            let identity = fingerprint_file(&mut file)?;
            let file_meta = FileMeta {
                name,
                duration_us,
                size: identity.size,
                fingerprint: identity.fingerprint,
            };
            file_meta.validate()?;
            Ok::<_, Error>((file, file_meta))
        })
        .await??;

        let endpoint = bind_endpoint(network, true).await?;
        let (sync, _) = watch::channel(None);
        let (social, _) = broadcast::channel(QUEUE_CAPACITY);
        let (events, _) = broadcast::channel(QUEUE_CAPACITY);
        let shared = Arc::new(HostState {
            file: Arc::new(Mutex::new(file)),
            file_meta: file_meta.clone(),
            approve,
            sync: sync.clone(),
            social: social.clone(),
            events: events.clone(),
            asking: Mutex::new(HashSet::new()),
        });
        if network == NetworkMode::RelayAndDirect {
            // A reachable relay is useful in the initial ticket. Allow LAN hosting
            // to proceed if the relay remains unavailable.
            let _ = timeout(Duration::from_secs(3), endpoint.online()).await;
        }
        let listening = tokio::spawn(accept_guests(endpoint.clone(), shared));
        Ok(Self {
            endpoint,
            listening,
            runtime: Handle::current(),
            network,
            file_meta,
            sync,
            social,
            events,
        })
    }

    /// Encode the endpoint's current addresses into a shareable ticket.
    pub fn ticket(&self) -> Result<String> {
        let mut addr = self.endpoint.addr();
        if self.network == NetworkMode::Loopback {
            for socket in self.endpoint.bound_sockets() {
                if socket.ip().is_loopback() {
                    addr = addr.with_ip_addr(socket);
                }
            }
        }
        encode_ticket(&addr)
    }

    /// Name, size, duration and fingerprint of the shared file.
    pub fn file_meta(&self) -> &FileMeta {
        &self.file_meta
    }

    /// Subscribe to join, leave and social events that happen after this call.
    pub fn subscribe_events(&self) -> broadcast::Receiver<HostEvent> {
        self.events.subscribe()
    }

    /// Broadcast the latest playback state. The host assigns the sequence number.
    /// The position and timestamp should describe the same instant. Use local_time_us()
    /// when sampling the host player's position.
    pub fn broadcast_sync(
        &self,
        state: PlaybackState,
        pos_us: Micros,
        rate: f64,
        host_time_us: Micros,
    ) -> Result<Sync> {
        let mut message = Sync {
            state,
            pos_us,
            rate,
            host_time_us,
            seq: 0,
        };
        message.validate()?;
        let published = self.sync.send_if_modified(|latest| {
            if let Some(previous) = latest {
                let Some(seq) = previous.seq.checked_add(1) else {
                    return false;
                };
                message.seq = seq;
            }
            *latest = Some(message);
            true
        });
        if !published {
            return Err(Error::Configuration("sync sequence exhausted"));
        }
        Ok(message)
    }

    /// Send chat or a reaction to every guest.
    pub fn send_social(&self, message: SocialMessage) -> Result<()> {
        message.validate()?;
        let _ = self.social.send((None, message));
        Ok(())
    }
}

impl Drop for HostSession {
    fn drop(&mut self) {
        self.listening.abort();
        let endpoint = self.endpoint.clone();
        drop(self.runtime.spawn(async move { endpoint.close().await }));
    }
}

struct HostState<F> {
    file: Arc<Mutex<File>>,
    file_meta: FileMeta,
    approve: F,
    sync: watch::Sender<Option<Sync>>,
    social: broadcast::Sender<(Option<EndpointId>, SocialMessage)>,
    events: broadcast::Sender<HostEvent>,
    /// Peers with an approval prompt on screen; a second request is refused.
    asking: Mutex<HashSet<EndpointId>>,
}

/// Releases a peer's approval slot even if the request task is cancelled.
struct AskGuard<'a>(&'a Mutex<HashSet<EndpointId>>, EndpointId);

impl AskGuard<'_> {
    fn acquire(set: &Mutex<HashSet<EndpointId>>, peer: EndpointId) -> Option<AskGuard<'_>> {
        let fresh = set
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(peer);
        fresh.then_some(AskGuard(set, peer))
    }
}

impl Drop for AskGuard<'_> {
    fn drop(&mut self) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.1);
    }
}

async fn accept_guests<F, Fut>(endpoint: Endpoint, shared: Arc<HostState<F>>)
where
    F: Fn(JoinApproval) -> Fut + Send + std::marker::Sync + 'static,
    Fut: Future<Output = bool> + Send + 'static,
{
    let mut peers = JoinSet::new();
    loop {
        tokio::select! {
            Some(result) = peers.join_next(), if !peers.is_empty() => {
                if let Err(error) = result {
                    tracing::debug!(%error, "Together guest task ended");
                }
            }
            incoming = endpoint.accept(), if peers.len() < MAX_PEERS => {
                let Some(incoming) = incoming else { break };
                let shared = Arc::clone(&shared);
                peers.spawn(async move {
                    let connection = within(IO_TIMEOUT, "peer handshake", async {
                        incoming.await.map_err(Error::transport)
                    }).await;
                    if let Ok(connection) = connection {
                        let connection = CloseConnection(connection);
                        let result = serve_guest(&connection.0, &shared).await;
                        close_on_error(&connection.0, &result);
                    }
                });
            }
        }
    }
}

async fn serve_guest<F, Fut>(connection: &Connection, shared: &HostState<F>) -> Result<()>
where
    F: Fn(JoinApproval) -> Fut,
    Fut: Future<Output = bool>,
{
    let (mut send, mut recv) = within(IO_TIMEOUT, "join request", async {
        connection.accept_bi().await.map_err(Error::transport)
    })
    .await?;
    let request = within(IO_TIMEOUT, "join request", async {
        Ok(read_frame(&mut recv).await?)
    })
    .await?;
    let Message::JoinRequest { local_file } = request else {
        return Err(ProtocolError::Unexpected("message before join").into());
    };
    let mode = if local_file == Some(shared.file_meta.identity()) {
        JoinMode::SyncOnly
    } else {
        JoinMode::Stream
    };
    let approval = JoinApproval {
        peer: connection.remote_id(),
        mode,
    };
    let approved = match AskGuard::acquire(&shared.asking, approval.peer) {
        // The same key may have only one prompt open: never stack approval dialogs.
        None => false,
        Some(_slot) => tokio::select! {
            _ = connection.closed() => return Ok(()),
            result = timeout(APPROVAL_TIMEOUT, (shared.approve)(approval)) => result.unwrap_or(false),
        },
    };
    if !approved {
        write_control(&mut send, &Message::JoinReject).await?;
        send.finish().map_err(Error::transport)?;
        // Keep the transport open until the guest reads its rejection and closes.
        let _ = timeout(IO_TIMEOUT, connection.closed()).await;
        return Ok(());
    }

    let sync = shared.sync.subscribe();
    let social = shared.social.subscribe();
    write_control(
        &mut send,
        &Message::Hello {
            file_meta: shared.file_meta.clone(),
        },
    )
    .await?;
    write_control(&mut send, &Message::JoinAccept { mode }).await?;
    for _ in 0..CLOCK_SAMPLES {
        let message = within(IO_TIMEOUT, "ping", async {
            Ok(read_frame(&mut recv).await?)
        })
        .await?;
        let host_recv_us = local_time_us();
        let Message::Ping { guest_send_us } = message else {
            return Err(ProtocolError::Unexpected("message during clock calibration").into());
        };
        write_control(
            &mut send,
            &Message::Pong {
                guest_send_us,
                host_recv_us,
                host_send_us: local_time_us(),
            },
        )
        .await?;
    }

    let _ = shared.events.send(HostEvent::Joined(approval));
    let (bye, guest_left) = oneshot::channel();
    let (pongs, pong_rx) = mpsc::channel(4);
    let control = async {
        tokio::try_join!(
            async {
                read_guest_control(recv, approval.peer, &shared.events, &shared.social, pongs)
                    .await?;
                let _ = bye.send(());
                Ok(())
            },
            write_guest_control(send, connection, sync, social, guest_left, pong_rx)
        )?;
        Ok(())
    };
    let result = tokio::select! {
        result = control => result,
        result = serve_ranges(connection, mode, &shared.file, shared.file_meta.size) => result,
    };
    let _ = shared.events.send(HostEvent::Left(approval.peer));
    result
}

async fn acknowledge_bye(send: &mut SendStream, connection: &Connection) -> Result<()> {
    write_control(send, &Message::Bye).await?;
    send.finish().map_err(Error::transport)?;
    let _ = timeout(IO_TIMEOUT, connection.closed()).await;
    Ok(())
}

async fn read_guest_control(
    mut recv: RecvStream,
    peer: EndpointId,
    events: &broadcast::Sender<HostEvent>,
    social: &broadcast::Sender<(Option<EndpointId>, SocialMessage)>,
    pongs: mpsc::Sender<Message>,
) -> Result<()> {
    let mut next_social = Instant::now();
    let mut next_ping = Instant::now();
    loop {
        let message = match read_frame(&mut recv).await? {
            Message::Bye => return within(IO_TIMEOUT, "guest bye", require_end(&mut recv)).await,
            Message::Ping { guest_send_us } => {
                // Periodic clock refresh. Pings are rate limited per guest.
                sleep_until(next_ping).await;
                next_ping = Instant::now() + PING_INTERVAL;
                let host_recv_us = local_time_us();
                let pong = Message::Pong {
                    guest_send_us,
                    host_recv_us,
                    host_send_us: local_time_us(),
                };
                pongs.send(pong).await.map_err(|_| Error::Closed)?;
                continue;
            }
            Message::Chat(text) => SocialMessage::Chat(text),
            Message::Reaction(text) => SocialMessage::Reaction(text),
            _ => return Err(ProtocolError::Unexpected("guest control message").into()),
        };
        // Backpressure for fast senders also bounds the room's social fan-out.
        sleep_until(next_social).await;
        next_social = Instant::now() + SOCIAL_INTERVAL;
        let _ = social.send((Some(peer), message.clone()));
        let _ = events.send(HostEvent::Social { peer, message });
    }
}

async fn write_guest_control(
    mut send: SendStream,
    connection: &Connection,
    mut sync: watch::Receiver<Option<Sync>>,
    mut social: broadcast::Receiver<(Option<EndpointId>, SocialMessage)>,
    mut guest_left: oneshot::Receiver<()>,
    mut pongs: mpsc::Receiver<Message>,
) -> Result<()> {
    loop {
        let latest = *sync.borrow_and_update();
        if let Some(sync) = latest {
            write_control(&mut send, &Message::Sync(sync)).await?;
        }
        loop {
            tokio::select! {
                left = &mut guest_left => {
                    left.map_err(|_| Error::Closed)?;
                    return acknowledge_bye(&mut send, connection).await;
                }
                update = sync.changed() => {
                    update.map_err(|_| Error::Closed)?;
                    break;
                }
                Some(pong) = pongs.recv() => write_control(&mut send, &pong).await?,
                message = social.recv() => match message {
                    Ok((author, message)) if author != Some(connection.remote_id()) => {
                        write_control(&mut send, &message.into_wire()).await?;
                    }
                    Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => return Ok(()),
                }
            }
        }
    }
}

struct RangeLimiter {
    requests: Instant,
    bytes: Instant,
}

impl RangeLimiter {
    fn reserve(&mut self, len: u32) -> Instant {
        let now = Instant::now();
        let burst_start = now.checked_sub(BURST_WINDOW).unwrap_or(now);
        self.requests = self.requests.max(burst_start) + RANGE_REQUEST_INTERVAL;
        self.bytes = self.bytes.max(burst_start)
            + Duration::from_secs_f64(f64::from(len) / f64::from(RANGE_BYTES_PER_SEC));
        self.requests.max(self.bytes)
    }
}

async fn serve_ranges(
    connection: &Connection,
    mode: JoinMode,
    file: &Arc<Mutex<File>>,
    size: u64,
) -> Result<()> {
    let now = Instant::now();
    let burst_start = now.checked_sub(BURST_WINDOW).unwrap_or(now);
    let limiter = Arc::new(AsyncMutex::new(RangeLimiter {
        requests: burst_start,
        bytes: burst_start,
    }));
    let mut tasks = JoinSet::new();
    loop {
        tokio::select! {
            Some(result) = tasks.join_next(), if !tasks.is_empty() => {
                match result? {
                    Err(Error::Transport(error)) => {
                        tracing::debug!(%error, "Together range stream ended");
                    }
                    result => result?,
                }
            }
            streams = connection.accept_bi(), if tasks.len() < usize::from(MAX_ACTIVE_RANGES) => {
                let (send, recv) = streams.map_err(Error::transport)?;
                if mode != JoinMode::Stream {
                    return Err(ProtocolError::Unexpected("range stream in sync-only mode").into());
                }
                let file = Arc::clone(file);
                let limiter = Arc::clone(&limiter);
                tasks.spawn(serve_range(send, recv, file, size, limiter));
            }
        }
    }
}

async fn serve_range(
    mut send: SendStream,
    mut recv: RecvStream,
    file: Arc<Mutex<File>>,
    size: u64,
    limiter: Arc<AsyncMutex<RangeLimiter>>,
) -> Result<()> {
    let range = within(IO_TIMEOUT, "range request", async {
        let Message::Range(range) = read_frame(&mut recv).await? else {
            return Err(ProtocolError::Unexpected("message on range stream").into());
        };
        if range.end()? > size {
            return Err(ProtocolError::Invalid("range outside shared file").into());
        }
        require_end(&mut recv).await?;
        Ok(range)
    })
    .await?;

    let ready = limiter.lock().await.reserve(range.len);
    sleep_until(ready).await;

    within(RANGE_TIMEOUT, "range response", async {
        let mut offset = range.offset;
        let mut remaining = range.len as usize;
        while remaining > 0 {
            let len = remaining.min(RANGE_CHUNK_BYTES);
            let file = Arc::clone(&file);
            let chunk = tokio::task::spawn_blocking(move || -> io::Result<Vec<u8>> {
                let mut chunk = vec![0; len];
                let mut file = file.lock().unwrap_or_else(PoisonError::into_inner);
                file.seek(SeekFrom::Start(offset))?;
                file.read_exact(&mut chunk)?;
                Ok(chunk)
            })
            .await??;
            AsyncWriteExt::write_all(&mut send, &chunk)
                .await
                .map_err(Error::transport)?;
            offset += len as u64;
            remaining -= len;
        }
        send.finish().map_err(Error::transport)?;
        Ok(())
    })
    .await
}
