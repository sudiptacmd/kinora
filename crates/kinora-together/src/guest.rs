//! Join an approved session and stream the shared file on demand.

use std::collections::{HashMap, hash_map::Entry};
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc as blocking;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use bytes::Bytes;
use iroh::endpoint::{ConnectOptions, Connection, ConnectionError, RecvStream, SendStream};
use iroh::{Endpoint, SecretKey, TransportAddr};
use kinora_core::Micros;
use kinora_core::rt::PriorityClass;
use tokio::io::AsyncReadExt;
use tokio::runtime::Handle;
use tokio::sync::{broadcast, mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time::MissedTickBehavior;

use crate::cache::{BLOCK_SIZE, BlockCache, DEFAULT_CACHE_CAP};
use crate::prefetch::{self, BlockStore, Prefetch, PrefetchConfig};
use crate::protocol::{
    self, AuthoredSocial, CAMERA_BUDGET_FEATURE, ClosedReason, Dialect, FileIdentity, FileMeta,
    JoinMode, JoinRequestV2, MOVED_CLOSE_CODE, Message, PLAYBACK_CONTROL_FEATURE, PREFETCH_FEATURE,
    Profile, ProtocolError, Range, SocialMessage, Sync, TICKET_FEATURE, Welcome,
};
use crate::rt::movie::{GuestMovie, MOVIE_FEATURE};
use crate::rt::{GuestRoom, PeerLink, Room, qos, run_media};
use crate::runtime;
use crate::session::{
    APPROVAL_TIMEOUT, CLOCK_SAMPLES, ClockEstimate, ClockFilter, CloseConnection, IO_TIMEOUT,
    QUEUE_CAPACITY, RANGE_TIMEOUT, Route, bind_endpoint, close_on_error, decode_ticket,
    require_end, sample_route, within, write_control,
};
use crate::{Error, NetworkMode, Result, local_time_us};

const DEFAULT_READAHEAD_BLOCKS: usize = 256;
const MIN_READAHEAD_BLOCKS: usize = 8;
const READAHEAD_SECS: u64 = 12;
const MAX_RANGE_DOWNLOADS: usize = crate::session::MAX_ACTIVE_RANGES as usize;
/// Network slots background prefetch may use, leaving the rest for the playhead.
const BACKGROUND_SLOTS: usize = MAX_RANGE_DOWNLOADS - 2;
const DEFAULT_READ_TIMEOUT: Duration = Duration::from_secs(30);
const CANCEL_POLL: Duration = Duration::from_millis(25);
const DEFAULT_CLOCK_REFRESH: Duration = Duration::from_secs(5);

/// Configure network access, a possible local copy, and the memory budget.
#[derive(Debug, Clone, Copy)]
pub struct GuestOptions {
    /// How to reach the host.
    pub network: NetworkMode,
    /// Relay, send-cap and buffer tuning.
    pub tuning: crate::tuning::NetTuning,
    /// Use fingerprint::fingerprint to identify a candidate local file.
    pub local_file: Option<FileIdentity>,
    /// Cache budget in bytes. The minimum is one 256 KiB block.
    pub cache_capacity: usize,
    /// Maximum blocks (256 KiB each) fetched ahead of sequential reads. Zero disables prefetch.
    pub readahead_blocks: usize,
    /// How long one blocking read may wait for the network before failing with
    /// `TimedOut`.
    pub read_timeout: Duration,
    /// How often the clock offset is re-measured with a Ping.
    pub clock_refresh: Duration,
    /// How far ahead of the playhead to keep fetching in the background. Can also be changed
    /// while playing with [`GuestSession::set_prefetch`].
    pub prefetch: PrefetchConfig,
}

impl Default for GuestOptions {
    fn default() -> Self {
        Self {
            network: NetworkMode::default(),
            tuning: crate::tuning::NetTuning::default(),
            local_file: None,
            cache_capacity: DEFAULT_CACHE_CAP,
            readahead_blocks: DEFAULT_READAHEAD_BLOCKS,
            read_timeout: DEFAULT_READ_TIMEOUT,
            clock_refresh: DEFAULT_CLOCK_REFRESH,
            prefetch: PrefetchConfig::default(),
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
    dialect: Dialect,
    room: Room,
    closed_reason: watch::Receiver<Option<ClosedReason>>,
    authored_social: broadcast::Receiver<AuthoredSocial>,
    clock: watch::Receiver<ClockEstimate>,
    outgoing: mpsc::Sender<Message>,
    sync: watch::Receiver<Option<Sync>>,
    social: broadcast::Receiver<SocialMessage>,
    /// Sees every social message since the join (unlike `subscribe_social`).
    social_feed: Option<broadcast::Receiver<SocialMessage>>,
    remote: Option<RemoteFile>,
    options: GuestOptions,
    movie: Option<GuestMovie>,
    remote_stats: Option<Arc<RemoteStats>>,
    canceller: Option<ReadCanceller>,
    prefetch: Option<Arc<Prefetch>>,
    host_ticket: watch::Receiver<Option<String>>,
    close_noted: watch::Receiver<bool>,
    left: bool,
    /// The data cache was passed to a successor session; dropping must not retain it again.
    handed_off: bool,
}

/// What background prefetch is doing, for a settings page or the seek bar tooltip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PrefetchStatus {
    /// The limit in force.
    pub config: PrefetchConfig,
    /// Whether the host agreed to serve far-ahead data (older hosts keep the small window).
    pub host_supported: bool,
    /// Fetching fell back to a bounded window because the disk is nearly full or the cache hit
    /// its cap.
    pub disk_limited: bool,
    /// Bytes of movie data held in the on-disk cache.
    pub cached_bytes: u64,
}

/// Live health of a guest's connection to the host.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ConnectionQuality {
    /// Direct IP path or relayed.
    pub route: Route,
    /// Direct or relayed, and through which relay (see [`crate::PathKind`]).
    pub path: kinora_core::rt::LinkPath,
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
    /// Total movie bytes received so far (range blocks and tier fragments): differences give
    /// the real arrival rate, which unlike `download_bps` also reflects a stalled link.
    pub received_bytes: u64,
    /// Rate of the movie fragment being received right now (bits per second), or 0. Unlike
    /// `download_bps` it reacts within a second to a link that has just collapsed.
    pub active_bps: u64,
    /// Range reads of the original file outstanding right now. Most of the read-ahead window
    /// outstanding means the link is not keeping up with the player.
    pub reads_in_flight: usize,
    /// Cumulative UDP bytes sent and received and QUIC packets sent and lost on the connection:
    /// differences give the live upload, download and loss (see `kinora_core::rt::LinkMeter`).
    pub tx_bytes: u64,
    /// See `tx_bytes`: UDP bytes received.
    pub rx_bytes: u64,
    /// See `tx_bytes`: QUIC packets sent.
    pub sent_packets: u64,
    /// See `tx_bytes`: QUIC packets declared lost.
    pub lost_packets: u64,
}

impl GuestSession {
    /// Connect from the host's ticket, request approval, and calibrate the clock.
    /// This future can run on any executor. Network tasks run on Together's runtime.
    pub async fn connect(ticket: &str, options: GuestOptions) -> Result<Self> {
        Self::connect_with_profile(ticket, options, Profile::default(), None).await
    }

    /// Join with a display profile and an optional session-only reconnect key.
    pub async fn connect_with_profile(
        ticket: &str,
        options: GuestOptions,
        mut profile: Profile,
        reconnect_key: Option<SecretKey>,
    ) -> Result<Self> {
        profile.sanitize("");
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
            let (endpoint, _) = bind_endpoint(
                options.network,
                false,
                reconnect_key,
                options.tuning.clamped(),
            )
            .await?;
            let connection = within(IO_TIMEOUT, "connect", async {
                endpoint
                    .connect_with_opts(
                        addr,
                        protocol::ALPN,
                        ConnectOptions::new()
                            .with_additional_alpns(vec![protocol::LEGACY_ALPN.to_vec()]),
                    )
                    .await
                    .map_err(Error::transport)?
                    .await
                    .map_err(Error::transport)
            })
            .await?;
            crate::path::watch(connection.clone(), "host".to_owned());
            Self::join(endpoint, CloseConnection(connection), options, profile).await
        })
        .await
    }

    async fn join(
        endpoint: Endpoint,
        connection: CloseConnection,
        options: GuestOptions,
        profile: Profile,
    ) -> Result<Self> {
        let dialect = Dialect::from_alpn(connection.0.alpn());
        let handshake = join_host(&connection.0, dialect, options.local_file, profile).await;
        close_on_error(&connection.0, &handshake);
        let Joined {
            send,
            recv,
            file_meta,
            mode,
            clock,
            welcome,
        } = handshake?;

        let runtime = Handle::current();
        let (outgoing, messages) = mpsc::channel(QUEUE_CAPACITY);
        let prefetch = (mode == JoinMode::Stream).then(|| {
            let store = prefetch::reclaim(file_meta.fingerprint, file_meta.size)
                .or_else(|| match BlockStore::create(file_meta.size) {
                    Ok(store) => Some(Arc::new(store)),
                    Err(error) => {
                        tracing::warn!(target: "kinora::prefetch", %error, "no disk cache; prefetch stays in memory");
                        None
                    }
                });
            Prefetch::new(
                options.prefetch.clamped(),
                outgoing.clone(),
                store,
                file_meta.size,
                qos::movie_bps(file_meta.size, file_meta.duration_us),
            )
        });
        let remote = prefetch.as_ref().map(|prefetch| {
            RemoteFile::new(
                connection.0.clone(),
                runtime.clone(),
                &file_meta,
                options,
                Arc::new(RemoteStats::default()),
                Arc::clone(prefetch),
            )
        });
        let remote_stats = remote
            .as_ref()
            .map(|remote| Arc::clone(&remote.ranges.stats));
        let canceller = remote.as_ref().map(RemoteFile::canceller);
        let (clock_tx, clock_rx) = watch::channel(clock);
        let (sync_tx, sync) = watch::channel(None);
        let (social_tx, social) = broadcast::channel(QUEUE_CAPACITY);
        let social_feed = Some(social_tx.subscribe());
        let (authored_tx, authored_social) = broadcast::channel(QUEUE_CAPACITY);
        let (closed_tx, closed_reason) = watch::channel(None);
        let (ticket_tx, host_ticket) = watch::channel(None);
        let (closed_tx, ticket_tx) = (Arc::new(closed_tx), Arc::new(ticket_tx));
        let (noted_tx, close_noted) = watch::channel(false);
        let task_host = connection.0.remote_id();
        // Record why the connection ended the moment it does: once the guest tears its side down
        // the transport overwrites the peer's close code with "locally closed".
        tokio::spawn(note_close(
            connection.0.weak_handle().closed(),
            task_host,
            Arc::clone(&closed_tx),
            Arc::clone(&ticket_tx),
            noted_tx,
        ));
        let transport = connection.0.clone();
        let (link, io) = PeerLink::new(transport.clone());
        let room = Room::guest(
            GuestRoom {
                id: welcome.as_ref().map(|w| w.participant_id),
                link,
                control: outgoing.clone(),
            },
            welcome,
        );
        let movie = remote_stats
            .as_ref()
            .zip(prefetch.as_ref())
            .filter(|_| dialect == Dialect::V2)
            .map(|(stats, prefetch)| {
                GuestMovie::new(
                    transport.clone(),
                    room.clone(),
                    outgoing.clone(),
                    Arc::clone(stats),
                    qos::movie_bps(file_meta.size, file_meta.duration_us),
                    file_meta.size,
                    options.tuning.clamped(),
                    Arc::clone(prefetch),
                )
            });
        let task_movie = movie.clone();
        let task_room = room.clone();
        let stats = remote_stats.clone();
        let task_prefetch = prefetch.clone();
        let control = tokio::spawn(async move {
            let incoming = HostFeed {
                prefetch: task_prefetch,
                sync: sync_tx,
                social: social_tx,
                authored: authored_tx,
                clock: clock_tx,
                closed: closed_tx,
                movie: task_movie.clone(),
                ticket: ticket_tx,
                host: task_host,
            };
            let result = tokio::select! {
                result = read_host_control(recv, dialect, &task_room, incoming) => result,
                result = write_host_control(send, messages, &connection.0, options.clock_refresh, stats.as_deref(), &task_room) => result,
                _ = run_media(&connection.0, task_room.clone(), None, io.media, task_movie.as_ref()), if dialect == Dialect::V2 => Ok(()),
            };
            task_room.close();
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
            dialect,
            room,
            closed_reason,
            authored_social,
            clock: clock_rx,
            outgoing,
            sync,
            social,
            social_feed,
            remote,
            options,
            movie,
            remote_stats,
            canceller,
            prefetch,
            host_ticket,
            close_noted,
            left: false,
            handed_off: false,
        })
    }

    /// Live room state, viewer controls and A/V transport.
    pub fn room(&self) -> Room {
        self.room.clone()
    }

    /// Negotiated protocol. Legacy sessions support movie, sync and chat.
    pub fn dialect(&self) -> Dialect {
        self.dialect
    }

    /// A legacy-mode explanation for the user's disabled A/V controls.
    pub fn legacy_notice(&self) -> Option<&'static str> {
        (self.dialect == Dialect::Legacy)
            .then_some("Host runs an older Kinora; voice and video are unavailable")
    }

    /// Session-only endpoint key. Retain in memory and pass to a reconnect.
    pub fn reconnect_key(&self) -> SecretKey {
        self.endpoint.secret_key().clone()
    }

    /// The host's newest ticket as pushed to this guest (after it switched relay or network), or,
    /// once the connection closed with the host's move code, the ticket carried by that close.
    /// `None` if the host never announced a change: reconnect with the ticket you joined with.
    pub fn host_ticket(&self) -> Option<String> {
        self.host_ticket.borrow().clone()
    }

    /// Resolves once the reason for a closed connection has been read (immediately if it never
    /// closes cleanly, which cannot happen: the task ends with the connection).
    pub(crate) fn close_noted(&self) -> watch::Receiver<bool> {
        self.close_noted.clone()
    }

    /// Structured reason if the host explicitly closed or kicked this guest.
    pub fn closed_reason(&self) -> Option<ClosedReason> {
        (*self.closed_reason.borrow()).or_else(|| {
            let Some(ConnectionError::ApplicationClosed(close)) = self.connection.close_reason()
            else {
                return None;
            };
            [ClosedReason::Kicked, ClosedReason::Ended]
                .into_iter()
                .find(|reason| close.error_code == reason.code().into())
        })
    }

    /// Subscribe to v2 social messages with their authenticated room-local author.
    pub fn subscribe_authored_social(&self) -> broadcast::Receiver<AuthoredSocial> {
        self.authored_social.resubscribe()
    }

    /// Estimate the host clock for local capture timestamps.
    pub fn host_time_us(&self) -> Micros {
        local_time_us().saturating_add(self.clock_estimate().offset_us)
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
        let totals = self.connection.stats();
        ConnectionQuality {
            tx_bytes: totals.udp_tx.bytes,
            rx_bytes: totals.udp_rx.bytes,
            sent_packets: totals.sent_packets,
            lost_packets: totals.lost_packets,
            route,
            path: crate::path::path_kind(&self.connection).link_path(),
            path_rtt,
            clock: self.clock_estimate(),
            buffered_ahead_bytes,
            download_bps,
            read_errors,
            received_bytes: self
                .remote_stats
                .as_ref()
                .map_or(0, |stats| stats.received.load(Ordering::Relaxed)),
            active_bps: self
                .remote_stats
                .as_ref()
                .map_or(0, |stats| stats.active_bps.load(Ordering::Relaxed)),
            reads_in_flight: self
                .remote_stats
                .as_ref()
                .map_or(0, |stats| stats.in_flight.load(Ordering::Relaxed)),
        }
    }

    /// Set the player's buffered playback time for range priorities.
    /// With no playback sample, priorities use the contiguous byte cache estimate.
    pub fn set_playback_buffer(&self, buffer: Option<Duration>) {
        if let Some(stats) = &self.remote_stats {
            // Zero is the unknown value. An empty buffer is a known, urgent sample.
            let sample = buffer.map_or(0, |time| {
                (time.as_micros().min(u128::from(u64::MAX - 1)) as u64) + 1
            });
            stats.playback_buffer.store(sample, Ordering::Relaxed);
        }
    }

    /// Change how far ahead of the playhead this guest fetches, effective immediately. The host
    /// is told when it supports far-ahead data.
    pub fn set_prefetch(&self, config: PrefetchConfig) {
        if let Some(prefetch) = &self.prefetch {
            prefetch.set_config(config.clamped());
        }
    }

    /// The limit in force and whether the host and the disk allow far-ahead fetching.
    pub fn prefetch_status(&self) -> Option<PrefetchStatus> {
        let prefetch = self.prefetch.as_ref()?;
        Some(PrefetchStatus {
            config: prefetch.config(),
            host_supported: prefetch.host_supported(),
            disk_limited: prefetch.disk_limited(),
            cached_bytes: prefetch.store().map_or(0, |store| store.bytes()),
        })
    }

    /// Movie time already held locally as sorted, merged `(start_us, end_us)` pairs, for the
    /// seek bar. Cheap enough to call every frame: it reads an in-memory index. The original
    /// file's ranges map bytes to time by the file's average bitrate; a live tier reports the
    /// exact span of fragments received.
    pub fn buffered_ranges(&self) -> Vec<(Micros, Micros)> {
        self.prefetch
            .as_ref()
            .map_or_else(Vec::new, |prefetch| prefetch.buffered_ranges())
    }

    /// A handle that aborts blocking reads of the remote file from any thread.
    pub fn read_canceller(&self) -> Option<ReadCanceller> {
        self.canceller.clone()
    }

    /// Subscribe to the latest host state. Updates may be coalesced.
    pub fn subscribe_sync(&self) -> watch::Receiver<Option<Sync>> {
        self.sync.clone()
    }

    /// The receiver created at join time: it holds everything received since, so a forwarder
    /// started late loses nothing. Once.
    pub(crate) fn take_social_feed(&mut self) -> Option<broadcast::Receiver<SocialMessage>> {
        self.social_feed.take()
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

    /// The adaptive movie stream for a v2 streaming guest.
    pub fn movie(&self) -> Option<GuestMovie> {
        self.movie.clone()
    }

    /// Open a fresh seekable reader when switching back to Original.
    pub fn fresh_original(&self) -> Option<RemoteFile> {
        let stats = self.remote_stats.clone()?;
        Some(RemoteFile::new(
            self.connection.clone(),
            self.runtime.clone(),
            &self.file_meta,
            self.options,
            stats,
            Arc::clone(self.prefetch.as_ref()?),
        ))
    }

    /// The underlying QUIC connection, for diagnostics and protocol tests.
    pub fn connection(&self) -> Connection {
        self.connection.clone()
    }

    fn retain_cache(&self) {
        if let Some(store) = self.prefetch.as_ref().and_then(|prefetch| prefetch.store()) {
            prefetch::retain(self.file_meta.fingerprint, Arc::clone(store));
        }
    }

    /// Put this session's fetched data where the next session for the same movie finds it, and
    /// make dropping this session leave that data alone. Call right before reconnecting.
    pub(crate) fn hand_off_cache(&mut self) {
        if !self.left && !self.handed_off && self.closed_reason().is_none() {
            self.retain_cache();
        }
        self.handed_off = true;
    }

    /// Wait for transport closure on any executor.
    pub async fn disconnected(&self) {
        self.connection.closed().await;
    }

    /// Send Bye and wait for the peer to close. Dropping the handle closes immediately.
    pub async fn leave(mut self) -> Result<()> {
        self.left = true;
        self.outgoing
            .send(Message::Bye)
            .await
            .map_err(|_| Error::Closed)?;
        (&mut self.control).await?
    }
}

impl Drop for GuestSession {
    fn drop(&mut self) {
        self.room.close();
        if let Some(canceller) = &self.canceller {
            canceller.cancel();
        }
        self.connection.close(0u8.into(), b"guest left");
        self.control.abort();
        // A guest that is cut off keeps its fetched data for a few minutes: rejoining the same
        // movie (over any path) resumes from it. Leaving or being removed deletes it.
        if !self.left && !self.handed_off && self.closed_reason().is_none() {
            self.retain_cache();
        }
        let endpoint = self.endpoint.clone();
        drop(self.runtime.spawn(async move { endpoint.close().await }));
    }
}

struct Joined {
    send: SendStream,
    recv: RecvStream,
    file_meta: FileMeta,
    mode: JoinMode,
    clock: ClockEstimate,
    welcome: Option<Welcome>,
}

async fn join_host(
    connection: &Connection,
    dialect: Dialect,
    local_file: Option<FileIdentity>,
    profile: Profile,
) -> Result<Joined> {
    let (mut send, mut recv) = within(IO_TIMEOUT, "open control stream", async {
        connection.open_bi().await.map_err(Error::transport)
    })
    .await?;
    let _ = send.set_priority(PriorityClass::Control.value());
    let request = match dialect {
        Dialect::Legacy => Message::JoinRequest { local_file },
        Dialect::V2 => Message::JoinRequestV2(JoinRequestV2 {
            local_file,
            profile,
            client_version: env!("CARGO_PKG_VERSION").into(),
            features: MOVIE_FEATURE
                | CAMERA_BUDGET_FEATURE
                | PLAYBACK_CONTROL_FEATURE
                | PREFETCH_FEATURE
                | TICKET_FEATURE,
        }),
    };
    write_control(dialect, &mut send, &request).await?;
    let message = within(APPROVAL_TIMEOUT + IO_TIMEOUT, "host approval", async {
        Ok(dialect.read(&mut recv).await?)
    })
    .await?;
    let file_meta = match message {
        Message::Hello { file_meta } => file_meta,
        Message::JoinReject if dialect == Dialect::Legacy => return Err(Error::JoinRejected),
        Message::JoinRejectV2(protocol::JoinRejectReason::Declined) => {
            return Err(Error::JoinRejected);
        }
        Message::JoinRejectV2(reason) => return Err(reason.into()),
        _ => return Err(ProtocolError::Unexpected("host response to join").into()),
    };
    let message = within(IO_TIMEOUT, "join accept", async {
        Ok(dialect.read(&mut recv).await?)
    })
    .await?;
    let (mode, welcome) = match (dialect, message) {
        (Dialect::Legacy, Message::JoinAccept { mode }) => (mode, None),
        (Dialect::V2, Message::JoinAcceptV2(mode, welcome)) => (mode, Some(welcome)),
        _ => return Err(ProtocolError::Unexpected("message before join accept").into()),
    };
    if (mode == JoinMode::SyncOnly) != (local_file == Some(file_meta.identity())) {
        return Err(ProtocolError::Invalid("join mode").into());
    }
    let mut best: Option<ClockEstimate> = None;
    for _ in 0..CLOCK_SAMPLES {
        let guest_send_us = local_time_us();
        write_control(dialect, &mut send, &Message::Ping { guest_send_us }).await?;
        let message = within(IO_TIMEOUT, "pong", async {
            Ok(dialect.read(&mut recv).await?)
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
    Ok(Joined {
        send,
        recv,
        file_meta,
        mode,
        clock,
        welcome,
    })
}

/// Turn the peer's CONNECTION_CLOSE into state: a removal or room end, or "the host moved" with
/// the new ticket in the reason bytes. `closed` must have been created while the connection was
/// still open (it then delivers the first close reason; `Connection::closed` reports whatever is
/// current when polled, and by then our own teardown has replaced the peer's code).
async fn note_close(
    closed_at: impl Future<Output = Option<iroh::endpoint::Closed>>,
    host: iroh::EndpointId,
    closed: Arc<watch::Sender<Option<ClosedReason>>>,
    ticket: Arc<watch::Sender<Option<String>>>,
    noted: watch::Sender<bool>,
) {
    if let Some(ConnectionError::ApplicationClosed(close)) = closed_at.await.map(|c| c.reason) {
        if let Some(reason) = [ClosedReason::Kicked, ClosedReason::Ended]
            .into_iter()
            .find(|reason| close.error_code == reason.code().into())
        {
            closed.send_replace(Some(reason));
        } else if close.error_code == MOVED_CLOSE_CODE.into()
            && let Ok(text) = String::from_utf8(close.reason.to_vec())
            && decode_ticket(&text).is_ok_and(|addr| addr.id == host)
        {
            ticket.send_replace(Some(text));
        }
    }
    noted.send_replace(true);
}

struct HostFeed {
    sync: watch::Sender<Option<Sync>>,
    social: broadcast::Sender<SocialMessage>,
    authored: broadcast::Sender<AuthoredSocial>,
    clock: watch::Sender<ClockEstimate>,
    closed: Arc<watch::Sender<Option<ClosedReason>>>,
    movie: Option<GuestMovie>,
    prefetch: Option<Arc<Prefetch>>,
    /// Where the ticket pushed by the host goes, and the only node id it may name.
    ticket: Arc<watch::Sender<Option<String>>>,
    host: iroh::EndpointId,
}

async fn read_host_control(
    mut recv: RecvStream,
    dialect: Dialect,
    room: &Room,
    feed: HostFeed,
) -> Result<()> {
    let mut last_seq = None;
    let mut filter = ClockFilter::new(*feed.clock.borrow());
    loop {
        match dialect.read(&mut recv).await? {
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
                    feed.clock.send_replace(filter.update(sample));
                }
            }
            Message::Sync(update) => {
                if last_seq.is_some_and(|seq| seq >= update.seq) {
                    return Err(ProtocolError::Invalid("sync sequence").into());
                }
                last_seq = Some(update.seq);
                feed.sync.send_replace(Some(update));
            }
            Message::Chat(text) => {
                let _ = feed.social.send(SocialMessage::Chat(text));
            }
            Message::Reaction(text) => {
                let _ = feed.social.send(SocialMessage::Reaction(text));
            }
            Message::AuthoredSocial(message) => {
                let _ = feed.social.send(message.message.clone());
                let _ = feed.authored.send(message);
            }
            Message::MovieCatalog(catalog) if feed.movie.is_some() => {
                feed.movie
                    .as_ref()
                    .expect("movie guest")
                    .receive_catalog(catalog)?;
            }
            Message::MovieSubtitle(cue) if feed.movie.is_some() => {
                feed.movie
                    .as_ref()
                    .expect("movie guest")
                    .receive_subtitle(cue);
            }
            Message::HostCaps(caps) => {
                if let Some(prefetch) = &feed.prefetch {
                    prefetch.receive_host_caps(caps);
                }
            }
            Message::HostTicket(ticket) => {
                // Only a ticket for this very host is useful; anything else is ignored rather
                // than followed, so a host cannot point a guest's reconnect at another node.
                match decode_ticket(&ticket) {
                    Ok(addr) if addr.id == feed.host => {
                        feed.ticket.send_replace(Some(ticket));
                    }
                    _ => tracing::debug!("ignored a pushed ticket for another node"),
                }
            }
            Message::RoomState(state) => room.receive_room(state),
            Message::CameraLimits(limits) => room.receive_camera_limits(limits),
            Message::RosterDelta(delta) => {
                if !room.receive_roster(delta) {
                    return Err(ProtocolError::Invalid("roster delta").into());
                }
            }
            Message::PeerPolicy(policy) if room.receive_policy(policy) => {}
            Message::KeyframeRequest(req) if room.receive_keyframe(req) => {}
            Message::Closed(reason) => {
                feed.closed.send_replace(Some(reason));
                return Ok(());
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
    stats: Option<&RemoteStats>,
    room: &Room,
) -> Result<()> {
    let dialect = Dialect::from_alpn(connection.alpn());
    let clock_refresh = clock_refresh.max(Duration::from_millis(50));
    let mut refresh =
        tokio::time::interval_at(tokio::time::Instant::now() + clock_refresh, clock_refresh);
    refresh.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut health = tokio::time::interval(Duration::from_secs(1));
    health.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut av_sample = (Instant::now(), room.received_av_wire_bytes());
    loop {
        let message = tokio::select! {
            message = outgoing.recv() => match message {
                Some(message) => message,
                None => return Ok(()),
            },
            _ = refresh.tick() => Message::Ping { guest_send_us: local_time_us() },
            _ = health.tick(), if dialect == Dialect::V2 && stats.is_some() => {
                let movie_bps = stats.map_or(0, |stats| {
                    let bps = stats.snapshot().1;
                    let active = stats.active_bps.load(Ordering::Relaxed);
                    // A fragment in flight can reveal a collapse before the smoothed rate moves.
                    if bps > 0 && active > 0 { bps.min(active) } else { bps.max(active) }
                });
                let now = (Instant::now(), room.received_av_wire_bytes());
                let (at, bytes) = std::mem::replace(&mut av_sample, now);
                let av_bps = (now.1.saturating_sub(bytes) as f64 * 8.0
                    / now.0.duration_since(at).as_secs_f64().max(0.001)) as u64;
                // The camera budget starts with total goodput. The ABR still sees the
                // movie-only measurement, which already reflects competition on the link.
                let link_bps = if movie_bps == 0 { 0 }
                    else { qos::stream_wire_bytes(movie_bps).saturating_add(av_bps) };
                Message::LinkReport(link_bps)
            }
        };
        write_control(dialect, &mut send, &message).await?;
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
    pub(crate) fn new() -> Self {
        Self(Arc::new(AtomicBool::new(false)))
    }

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
pub(crate) struct RemoteStats {
    buffered_ahead: AtomicU64,
    pub(crate) playback_buffer: AtomicU64,
    errors: AtomicU64,
    pub(crate) received: AtomicU64,
    /// Rate of the movie fragment being received right now, bits per second (0 between
    /// fragments or while it is too early to tell).
    pub(crate) active_bps: AtomicU64,
    /// Pause Original transfers while a replacement tier takes over.
    pub(crate) hold_original: watch::Sender<bool>,
    in_flight: AtomicUsize,
    rate: Mutex<f64>,
}

impl RemoteStats {
    pub(crate) fn snapshot(&self) -> (u64, u64, u64) {
        let rate = *self.rate.lock().unwrap_or_else(PoisonError::into_inner);
        (
            self.buffered_ahead.load(Ordering::Relaxed),
            (rate * 8.0) as u64,
            self.errors.load(Ordering::Relaxed),
        )
    }

    /// Record a finished block fetch. Fetches overlap, so scale the per-fetch
    /// rate by the number in flight to approximate link throughput.
    pub(crate) fn record(&self, bytes: usize, elapsed: Duration, concurrent: usize) {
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
/// sequential readahead concurrently. Recently used blocks sit in a bounded in-memory LRU
/// (default 256 MiB); every fetched block is also appended to a disk cache that is never
/// evicted, which is what lets a guest fetch the whole movie ahead of the playhead without
/// growing in RAM. Reads can be aborted with a [`ReadCanceller`] and fail with `TimedOut`
/// after the configured timeout.
#[derive(Debug)]
pub struct RemoteFile {
    ranges: Arc<RangeDownloads>,
    pos: u64,
    readahead: u64,
    sequential: bool,
    read_timeout: Duration,
}

#[derive(Debug)]
struct RangeDownloads {
    connection: Connection,
    runtime: Handle,
    size: u64,
    movie_bps: u64,
    cancelled: Arc<AtomicBool>,
    stats: Arc<RemoteStats>,
    prefetch: Arc<Prefetch>,
    /// Blocks past the playhead that may stay in RAM; later ones are read back from disk.
    hot_blocks: u64,
    state: Mutex<RangeState>,
}

#[derive(Debug)]
struct RangeState {
    cache: BlockCache,
    // Dropping the reader closes these channels and stops its range tasks.
    pending: HashMap<u64, watch::Sender<bool>>,
    demand: Option<RangeDemand>,
    window: Option<PrefetchWindow>,
    position: u64,
    /// Whether the decoder has read this file. An Original reader that was only opened (the
    /// viewer is on a tier) must not fetch in the background and take the tier's bandwidth.
    active: bool,
}

#[derive(Debug)]
struct RangeDemand {
    index: u64,
    urgent: bool,
    reply: blocking::SyncSender<io::Result<Bytes>>,
}

#[derive(Debug, Clone, Copy)]
struct PrefetchWindow {
    first: u64,
    last: u64,
    prioritize_front: bool,
}

impl RangeState {
    fn cancel_outside(&mut self, first: u64, last: u64) {
        for (&index, cancel) in &self.pending {
            if index < first || index > last {
                cancel.send_replace(true);
            }
        }
    }
}

/// Counts a block download as in flight until it ends, however it ends (finished or aborted).
struct InFlight(Arc<RemoteStats>);

impl Drop for InFlight {
    fn drop(&mut self) {
        self.0.in_flight.fetch_sub(1, Ordering::Relaxed);
    }
}

impl Drop for RemoteFile {
    /// A file that is no longer read (the viewer switched to a lower quality, or the player moved
    /// on) must stop downloading. The fetch tasks hold their own handle on the shared state, so
    /// without this they would finish the whole read-ahead window next to the new stream, which
    /// on a slow link is bandwidth the new stream needs.
    fn drop(&mut self) {
        self.ranges.cancelled.store(true, Ordering::Release);
        let state = self
            .ranges
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for cancel in state.pending.values() {
            cancel.send_replace(true);
        }
    }
}

impl RemoteFile {
    fn new(
        connection: Connection,
        runtime: Handle,
        meta: &FileMeta,
        options: GuestOptions,
        stats: Arc<RemoteStats>,
        prefetch: Arc<Prefetch>,
    ) -> Self {
        // Original has variable-sized scenes. Its mean bitrate provides a byte budget for
        // several seconds of playback, with a small fallback when duration is unavailable.
        let movie_bps = qos::movie_bps(meta.size, meta.duration_us);
        let timed_blocks = movie_bps
            .saturating_mul(READAHEAD_SECS)
            .div_ceil(BLOCK_SIZE as u64 * 8);
        let readahead = timed_blocks
            .max(MIN_READAHEAD_BLOCKS as u64)
            .min(options.readahead_blocks as u64)
            .min((options.cache_capacity / BLOCK_SIZE - 1) as u64);
        let ranges = Arc::new(RangeDownloads {
            connection,
            runtime,
            size: meta.size,
            movie_bps,
            cancelled: Arc::new(AtomicBool::new(false)),
            stats,
            prefetch,
            hot_blocks: readahead,
            state: Mutex::new(RangeState {
                cache: BlockCache::new(options.cache_capacity),
                pending: HashMap::new(),
                demand: None,
                window: None,
                position: 0,
                active: false,
            }),
        });
        // A changed limit, or the host announcing its support, must restart an idle filler.
        let owner = Arc::downgrade(&ranges);
        let mut changes = ranges.prefetch.subscribe();
        ranges.runtime.spawn(async move {
            loop {
                // Also retry now and then: a gated or failed fetch leaves nothing to wake it.
                tokio::select! {
                    changed = changes.changed() => {
                        if changed.is_err() {
                            break;
                        }
                    }
                    _ = tokio::time::sleep(Duration::from_secs(2)) => {}
                }
                let Some(ranges) = owner.upgrade() else { break };
                if ranges.cancelled.load(Ordering::Acquire) {
                    break;
                }
                let mut state = ranges.lock();
                ranges.refill(&mut state);
            }
        });
        Self {
            ranges,
            pos: 0,
            readahead,
            sequential: true,
            read_timeout: options.read_timeout,
        }
    }

    /// Size of the remote file in bytes.
    pub fn len(&self) -> u64 {
        self.ranges.size
    }

    /// Whether the remote file is empty.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// A handle to abort this file's blocking reads from another thread.
    pub fn canceller(&self) -> ReadCanceller {
        ReadCanceller(Arc::clone(&self.ranges.cancelled))
    }

    /// Warm the cache at the decoder's current byte position without advancing it. The file's
    /// average bitrate converts the requested playback time to a contiguous byte count.
    /// Call this on a blocking thread after seeking and decoding the landing frame.
    pub fn buffer_ahead(&mut self, time: Duration, deadline: Instant) -> io::Result<()> {
        if self.ranges.movie_bps == 0 {
            return Err(io::Error::other("Original bitrate is unknown"));
        }
        let bytes = u128::from(self.ranges.movie_bps).saturating_mul(time.as_micros()) / 8_000_000;
        let end = self.pos + bytes.min(u128::from(self.len().saturating_sub(self.pos))) as u64;
        if end <= self.pos {
            return Ok(());
        }
        let block = BLOCK_SIZE as u64;
        let first = self.pos / block;
        let last = (end - 1) / block;
        let cache_bytes = (last + 1).saturating_mul(block).min(self.len()) - first * block;
        {
            let mut state = self.ranges.lock();
            if cache_bytes > state.cache.capacity() as u64 {
                return Err(io::Error::other("Original warm-up exceeds the range cache"));
            }
            state.window = None;
            state.cancel_outside(first, last);
        }
        for index in first..=last {
            let window = self.window(index, last, false);
            self.fetch_block(index, window, false, deadline)?;
        }
        let state = self.ranges.lock();
        if (first..=last).any(|index| !self.ranges.have(&state, index)) {
            return Err(io::Error::other(
                "Original warm-up was evicted from the range cache",
            ));
        }
        Ok(())
    }

    fn window(&self, index: u64, last: u64, prioritize_front: bool) -> Option<PrefetchWindow> {
        let last = last.min(index.saturating_add(self.readahead));
        (index < last).then_some(PrefetchWindow {
            first: index + 1,
            last,
            prioritize_front,
        })
    }

    fn fetch_block(
        &self,
        index: u64,
        window: Option<PrefetchWindow>,
        urgent: bool,
        deadline: Instant,
    ) -> io::Result<Bytes> {
        if self.ranges.cancelled.load(Ordering::Acquire) {
            return Err(Self::aborted());
        }
        let stored = {
            let mut state = self.ranges.lock();
            state.window = window;
            state.active = true;
            if let Some(block) = state.cache.get(index) {
                self.ranges.refill(&mut state);
                return Ok(block);
            }
            self.ranges
                .prefetch
                .store()
                .filter(|store| store.contains(index))
                .cloned()
        };
        if let Some(store) = stored
            && let Ok(block) = store.read(index)
        {
            let mut state = self.ranges.lock();
            state.cache.insert(index, block.clone());
            self.ranges.update_health(&state);
            self.ranges.refill(&mut state);
            return Ok(block);
        }
        let rx = {
            let mut state = self.ranges.lock();
            let (reply, rx) = blocking::sync_channel(1);
            state.demand = Some(RangeDemand {
                index,
                urgent,
                reply,
            });
            self.ranges.refill(&mut state);
            rx
        };
        let result = self.wait_until(&rx, deadline);
        if result.is_err() {
            self.ranges.lock().demand.take();
        }
        result
    }

    fn aborted() -> io::Error {
        io::Error::new(io::ErrorKind::ConnectionAborted, "remote read cancelled")
    }

    /// Wait for a block, polling so cancellation takes effect promptly.
    fn wait_until(&self, rx: &Fetch, deadline: Instant) -> io::Result<Bytes> {
        loop {
            if self.ranges.cancelled.load(Ordering::Acquire) {
                return Err(Self::aborted());
            }
            let poll = CANCEL_POLL.min(deadline.saturating_duration_since(Instant::now()));
            match rx.recv_timeout(poll) {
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
}

impl RangeDownloads {
    fn lock(&self) -> std::sync::MutexGuard<'_, RangeState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn update_position(&self, position: u64, seek_readahead: Option<u64>) {
        let mut state = self.lock();
        state.position = position;
        if let Some(readahead) = seek_readahead {
            state.window = None;
            let first = position / BLOCK_SIZE as u64;
            state.cancel_outside(first, first.saturating_add(readahead));
        }
        self.update_health(&state);
    }

    fn movie_urgent(&self) -> bool {
        let sample = self.stats.playback_buffer.load(Ordering::Relaxed);
        if sample > 0 {
            return sample - 1 < qos::URGENT_BUFFER_SECS * 1_000_000;
        }
        self.stats
            .buffered_ahead
            .load(Ordering::Relaxed)
            .saturating_mul(8)
            <= self.movie_bps.saturating_mul(qos::URGENT_BUFFER_SECS)
    }

    fn start_demand(self: &Arc<Self>, state: &mut RangeState) {
        if let Some(demand) = &state.demand
            && state.pending.len() < MAX_RANGE_DOWNLOADS
        {
            self.start_fetch(state, demand.index, demand.urgent);
        }
    }

    fn refill(self: &Arc<Self>, state: &mut RangeState) {
        self.start_demand(state);
        if self.cancelled.load(Ordering::Acquire)
            || self.connection.close_reason().is_some()
            || *self.stats.hold_original.borrow()
        {
            return;
        }
        if let Some(window) = state.window {
            for next in window.first..=window.last {
                // Keep one network slot available for an urgent seek or decoder read.
                if state.pending.len() >= MAX_RANGE_DOWNLOADS - 1 {
                    break;
                }
                if !self.have(state, next) {
                    let urgent =
                        window.prioritize_front && next == window.first && self.movie_urgent();
                    self.start_fetch(state, next, urgent);
                }
            }
        }
        self.fill_background(state);
    }

    /// Whether a block is in the hot cache or the disk store.
    fn have(&self, state: &RangeState, index: u64) -> bool {
        state.cache.contains(index) || self.prefetch.store().is_some_and(|s| s.contains(index))
    }

    /// Fetch what is still missing between the playhead and the lead limit, a few blocks at a
    /// time, on the prefetch class. Everything lands on disk, so a seek loses nothing: the
    /// next call simply starts from the new playhead.
    fn fill_background(self: &Arc<Self>, state: &mut RangeState) {
        // Not on a link that barely carries the movie: background blocks would compete with
        // the ones the decoder is waiting for. An unmeasured link counts as fine.
        let goodput = self.stats.snapshot().1;
        if !state.active
            || !self.prefetch.deep_ranges()
            || (goodput > 0 && goodput < self.movie_bps.saturating_mul(5) / 2)
        {
            return;
        }
        let Some(store) = self.prefetch.store() else {
            return;
        };
        let first = state.position / BLOCK_SIZE as u64;
        let last = self.prefetch.last_block(first);
        let mut from = first;
        while state.pending.len() < BACKGROUND_SLOTS {
            let Some(next) = store.next_missing(from, last) else {
                break;
            };
            from = next + 1;
            if state.pending.contains_key(&next) {
                continue;
            }
            let allowed = store.guard().allows(BLOCK_SIZE as u64);
            self.prefetch.note_disk(allowed);
            if !allowed {
                return;
            }
            self.start_fetch(state, next, false);
        }
    }

    fn start_fetch(self: &Arc<Self>, state: &mut RangeState, index: u64, urgent: bool) {
        let Entry::Vacant(entry) = state.pending.entry(index) else {
            return;
        };
        let (cancel_tx, cancel_rx) = watch::channel(false);
        entry.insert(cancel_tx);
        let offset = index * BLOCK_SIZE as u64;
        let len = (self.size - offset).min(BLOCK_SIZE as u64) as u32;
        let owner = Arc::downgrade(self);
        let connection = self.connection.clone();
        let stats = Arc::clone(&self.stats);
        self.runtime.spawn(async move {
            let range = Range { offset, len };
            let result = download_block(&connection, range, urgent, &stats, cancel_rx).await;
            let on_disk = match (&result, owner.upgrade()) {
                (Some(Ok(block)), Some(owner)) => owner.store_block(index, block),
                _ => false,
            };
            if let Some(owner) = owner.upgrade() {
                owner.finish_fetch(index, result, on_disk);
            }
        });
    }

    /// Keep a fetched block on disk, unless the disk guard says the cache must stop growing
    /// (the block then lives only in the bounded hot cache, as before the disk cache existed).
    /// Returns whether the block is now on disk.
    fn store_block(&self, index: u64, block: &Bytes) -> bool {
        let Some(store) = self.prefetch.store() else {
            return false;
        };
        if store.contains(index) {
            return true;
        }
        if !store.is_writable() {
            return false;
        }
        let allowed = store.guard().allows(block.len() as u64);
        self.prefetch.note_disk(allowed);
        if !allowed {
            return false;
        }
        match store.write(index, block) {
            Ok(_) => true,
            Err(error) => {
                tracing::warn!(target: "kinora::prefetch", %error, "disk cache write failed; continuing in memory");
                false
            }
        }
    }

    fn finish_fetch(
        self: &Arc<Self>,
        index: u64,
        result: Option<io::Result<Bytes>>,
        on_disk: bool,
    ) {
        let mut state = self.lock();
        state.pending.remove(&index);
        let Some(result) = result else {
            self.refill(&mut state);
            return;
        };
        let downloaded = result.is_ok();
        if let Ok(block) = &result {
            // Background blocks far past the playhead live only on disk, so RAM stays at the
            // read-ahead window however much of the movie has been fetched.
            let playhead = state.position / BLOCK_SIZE as u64;
            let near = index <= playhead.saturating_add(self.hot_blocks);
            let demanded = state
                .demand
                .as_ref()
                .is_some_and(|demand| demand.index == index);
            if !on_disk || near || demanded {
                state.cache.insert(index, block.clone());
            }
            self.update_health(&state);
        }
        if let Some(demand) = state.demand.take_if(|demand| demand.index == index) {
            let _ = demand.reply.send(result);
        }
        if downloaded {
            self.refill(&mut state);
        } else {
            // A failed speculative read can be tried again on the next decoder read.
            // Avoid an eager retry loop while the movie is paused or disconnected.
            self.start_demand(&mut state);
        }
    }

    /// Publish how many bytes are cached contiguously after the current read position.
    fn update_health(&self, state: &RangeState) {
        let mut index = state.position / BLOCK_SIZE as u64;
        while self.have(state, index) {
            index += 1;
        }
        let end = index.saturating_mul(BLOCK_SIZE as u64).min(self.size);
        self.stats
            .buffered_ahead
            .store(end.saturating_sub(state.position), Ordering::Relaxed);
    }
}

async fn download_block(
    connection: &Connection,
    range: Range,
    urgent: bool,
    stats: &Arc<RemoteStats>,
    mut cancel: watch::Receiver<bool>,
) -> Option<io::Result<Bytes>> {
    let mut hold = stats.hold_original.subscribe();
    let (result, elapsed, concurrent) = loop {
        tokio::select! {
            biased;
            _ = cancel.wait_for(|cancelled| *cancelled) => return None,
            _ = hold.wait_for(|held| !held) => {},
        }
        let started = Instant::now();
        let concurrent = stats.in_flight.fetch_add(1, Ordering::Relaxed) + 1;
        let in_flight = InFlight(Arc::clone(stats));
        let result = within(RANGE_TIMEOUT, "fetch range", async {
            // Finish writing the request before cancellation. Dropping its response stream
            // then tells the host to stop serving this range without a partial request.
            let recv = request_range(connection, range, urgent).await?;
            tokio::select! {
                biased;
                _ = cancel.wait_for(|cancelled| *cancelled) => Ok(None),
                _ = hold.wait_for(|held| *held) => Ok(None),
                result = receive_range(recv, range.len, Some(stats)) => result.map(Some),
            }
        })
        .await;
        drop(in_flight);
        if cancel.has_changed().is_err() || *cancel.borrow() {
            return None;
        }
        if let Some(result) = result.transpose() {
            break (result, started.elapsed(), concurrent);
        }
    };
    match &result {
        Ok(block) => stats.record(block.len(), elapsed, concurrent),
        Err(_) => {
            stats.errors.fetch_add(1, Ordering::Relaxed);
        }
    }
    close_on_error(connection, &result);
    Some(result.map_err(|error| {
        let kind = match error {
            Error::Protocol(_) => io::ErrorKind::InvalidData,
            Error::Timeout(_) => io::ErrorKind::TimedOut,
            Error::Transport(_) | Error::Closed => io::ErrorKind::ConnectionAborted,
            Error::Io(error) => return error,
            _ => io::ErrorKind::Other,
        };
        io::Error::new(kind, error)
    }))
}

/// Read exactly `data.len()` bytes, counting them in `stats` as they arrive. A transfer that
/// has stalled on a collapsed link therefore still shows its (tiny) arrival rate.
pub(crate) async fn read_counted(
    recv: &mut RecvStream,
    data: &mut [u8],
    stats: Option<&RemoteStats>,
    track_rate: bool,
) -> io::Result<()> {
    const SLICE: usize = 8 * 1024;
    let started = Instant::now();
    let mut filled = 0;
    while filled < data.len() {
        let end = (filled + SLICE).min(data.len());
        let n = AsyncReadExt::read(recv, &mut data[filled..end]).await?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        filled += n;
        if let Some(stats) = stats {
            stats.received.fetch_add(n as u64, Ordering::Relaxed);
            let elapsed = started.elapsed();
            if track_rate
                && filled < data.len()
                && filled >= 32 * 1024
                && elapsed >= Duration::from_millis(300)
            {
                // Overlapping range reads share the link: scale one block's rate by their number.
                let sharing = stats.in_flight.load(Ordering::Relaxed).max(1) as f64;
                let rate = filled as f64 * 8.0 / elapsed.as_secs_f64() * sharing;
                stats.active_bps.store(rate as u64, Ordering::Relaxed);
            }
        }
    }
    if track_rate && let Some(stats) = stats {
        stats.active_bps.store(0, Ordering::Relaxed);
    }
    Ok(())
}

pub(crate) async fn fetch_range(
    connection: &Connection,
    range: Range,
    urgent: bool,
    stats: Option<&RemoteStats>,
) -> Result<Bytes> {
    let recv = request_range(connection, range, urgent).await?;
    receive_range(recv, range.len, stats).await
}

async fn request_range(connection: &Connection, range: Range, urgent: bool) -> Result<RecvStream> {
    let (mut send, recv) = connection.open_bi().await.map_err(Error::transport)?;
    let dialect = Dialect::from_alpn(connection.alpn());
    let _ = send.set_priority(qos::range_priority(urgent && dialect == Dialect::V2).value());
    let message = match dialect {
        Dialect::Legacy => Message::Range(range),
        Dialect::V2 => Message::RangeV2(range, urgent),
    };
    dialect.write(&mut send, &message).await?;
    send.finish().map_err(Error::transport)?;
    Ok(recv)
}

async fn receive_range(
    mut recv: RecvStream,
    len: u32,
    stats: Option<&RemoteStats>,
) -> Result<Bytes> {
    let mut data = vec![0; len as usize];
    if let Err(error) = read_counted(&mut recv, &mut data, stats, true).await {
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
        if self.ranges.cancelled.load(Ordering::Acquire) {
            return Err(Self::aborted());
        }
        if output.is_empty() || self.pos >= self.len() {
            return Ok(0);
        }
        let index = self.pos / BLOCK_SIZE as u64;
        let last = (self.len() - 1) / BLOCK_SIZE as u64;
        let window = if self.sequential {
            self.window(index, last, true)
        } else {
            None
        };
        let block = self.fetch_block(
            index,
            window,
            !self.sequential || self.ranges.movie_urgent(),
            Instant::now() + self.read_timeout,
        )?;
        let start = (self.pos % BLOCK_SIZE as u64) as usize;
        let count = output.len().min(block.len() - start);
        output[..count].copy_from_slice(&block[start..start + count]);
        self.pos += count as u64;
        self.sequential = true;
        self.ranges.update_position(self.pos, None);
        Ok(count)
    }
}

impl Seek for RemoteFile {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let pos = match from {
            SeekFrom::Start(pos) => Some(pos),
            SeekFrom::Current(delta) => self.pos.checked_add_signed(delta),
            SeekFrom::End(delta) => self.len().checked_add_signed(delta),
        }
        .ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "seek position out of bounds")
        })?;
        if pos != self.pos {
            self.sequential = false;
            self.pos = pos;
            self.ranges.update_position(self.pos, Some(self.readahead));
        }
        Ok(pos)
    }
}
