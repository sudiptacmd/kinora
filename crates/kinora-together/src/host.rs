//! Host an approved Watch Together session backed by a single read-only file.

use crate::tuning::{NetTuning, RelayChoice};
use std::collections::HashSet;
use std::fs::File;
use std::future::Future;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use iroh::endpoint::{Connection, RecvStream, SendStream};
use iroh::{Endpoint, EndpointId};
use kinora_core::rt::{ParticipantId, PriorityClass};
use kinora_core::{Micros, PlaybackState};
use tokio::io::AsyncWriteExt;
use tokio::runtime::Handle;
use tokio::sync::{Notify, broadcast, mpsc, oneshot, watch};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::{Instant, sleep_until, timeout};

use crate::fingerprint::fingerprint_file;
use crate::protocol::{
    AuthoredSocial, CAMERA_BUDGET_FEATURE, CameraLimits, ClosedReason, Dialect, FileMeta, JoinMode,
    JoinRejectReason, MOVED_CLOSE_CODE, Message, PLAYBACK_CONTROL_FEATURE, PREFETCH_FEATURE,
    PlaybackAction, Profile, ProtocolError, RosterDelta, SocialMessage, Sync, TICKET_FEATURE,
};
use crate::rt::movie::{HostMovie, MOVIE_FEATURE, MoviePacer, MoviePeer, serve_movie};
use crate::rt::{IoSide, PeerLink, Room, RoomSnapshot, link_stats, qos, run_media};
use crate::runtime;
use crate::session::{
    APPROVAL_TIMEOUT, CLOCK_SAMPLES, CloseConnection, IO_TIMEOUT, MAX_ACTIVE_RANGES,
    MOVIE_STREAM_SLOTS, QUEUE_CAPACITY, RANGE_TIMEOUT, bind_endpoint, close_on_error,
    encode_ticket, require_end, within, write_control,
};
use crate::{Error, NetworkMode, Result, local_time_us};

const MAX_PEERS: usize = 16;
const SOCIAL_INTERVAL: Duration = Duration::from_millis(50);
const RANGE_REQUEST_INTERVAL: Duration = Duration::from_micros(7_812);
const PING_INTERVAL: Duration = Duration::from_millis(250);
const BURST_WINDOW: Duration = Duration::from_millis(125);
type SocialBus = broadcast::Sender<(Option<EndpointId>, AuthoredSocial)>;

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
    /// A guest asked to play, pause or seek and the room allows it. The request is already
    /// validated: policy on, sender admitted, rate limited and the position clamped.
    PlaybackRequest {
        /// The author.
        peer: EndpointId,
        /// The author's room-local ID, for roster names.
        participant: ParticipantId,
        /// What to do.
        action: PlaybackAction,
    },
    /// The host's network mode or relay changed while the room ran (see
    /// [`HostSession::set_network`]), or the endpoint's addresses changed so the ticket did.
    NetworkChanged(NetworkChange),
}

/// How a runtime network change was applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeKind {
    /// The request matched what was already in force.
    Unchanged,
    /// The relay map was edited on the running endpoint: nobody was disconnected. Guests on a
    /// relayed path may need a few seconds to re-establish it through the new relay.
    Rehomed,
    /// The host's own addresses changed (for example it moved to another network); the ticket was
    /// refreshed and pushed. Nobody was disconnected.
    AddressesChanged,
    /// The endpoint was replaced by a new one with the same node id. Guests were told the new
    /// ticket and reconnect on their own (about 1 to 4 s without video).
    Rebound,
}

/// The result of [`HostSession::set_network`] and the payload of [`HostEvent::NetworkChanged`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkChange {
    /// The network mode now in force.
    pub network: NetworkMode,
    /// The relay choice now in force.
    pub relay: RelayChoice,
    /// How it was applied.
    pub kind: ChangeKind,
    /// The ticket guests need now (the same node id, so only the addresses may differ).
    pub ticket: String,
}

fn ticket_for(endpoint: &Endpoint, network: NetworkMode) -> Result<String> {
    let mut addr = endpoint.addr();
    if network == NetworkMode::Loopback {
        for socket in endpoint.bound_sockets() {
            if socket.ip().is_loopback() {
                addr = addr.with_ip_addr(socket);
            }
        }
    }
    encode_ticket(&addr)
}

/// What a host runs on right now. Replaced as a whole when the endpoint is rebound.
struct LiveEndpoint {
    endpoint: Endpoint,
    network: NetworkMode,
    tuning: NetTuning,
    /// Relays in the endpoint's map (what a runtime relay change diffs against).
    relays: Vec<iroh::RelayUrl>,
    /// Counts rebinds; a guest task of an older generation is told to move on.
    generation: u64,
    ticket: String,
}

/// Accept loops are started through this so `HostSession` need not know the approval callback type.
type SpawnAccept = Box<dyn Fn(Endpoint, u64) -> JoinHandle<()> + Send + std::marker::Sync>;

/// Shared by the session, its ticket watcher and its ticket source.
struct Live {
    cell: Mutex<LiveEndpoint>,
    chan: Arc<Channels>,
    /// Pinged whenever the ticket changes so the room code can be refreshed at once.
    ticket_changed: Arc<Notify>,
    events: broadcast::Sender<HostEvent>,
    spawn_accept: SpawnAccept,
}

/// Signals every serving task listens to.
struct Channels {
    /// Latest ticket, pushed to guests that negotiated [`TICKET_FEATURE`].
    tickets: watch::Sender<Option<String>>,
    /// Generation and ticket of the newest endpoint; tasks of older generations say goodbye.
    moved: watch::Sender<Moved>,
}

#[derive(Debug, Clone, Default)]
struct Moved {
    generation: u64,
    ticket: String,
}

impl Live {
    fn lock(&self) -> std::sync::MutexGuard<'_, LiveEndpoint> {
        self.cell.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn endpoint(&self) -> Endpoint {
        self.lock().endpoint.clone()
    }

    /// Recompute the ticket; when it changed, remember it, push it to guests and tell the room
    /// code publisher. Returns the current ticket.
    fn refresh_ticket(&self) -> Result<String> {
        let (ticket, changed) = {
            let mut live = self.lock();
            let ticket = ticket_for(&live.endpoint, live.network)?;
            let changed = ticket != live.ticket;
            if changed {
                live.ticket.clone_from(&ticket);
            }
            (ticket, changed)
        };
        if changed {
            self.chan.tickets.send_replace(Some(ticket.clone()));
            self.ticket_changed.notify_one();
        }
        Ok(ticket)
    }
}

/// Shortest gap between two ticket pushes caused by address changes alone.
const TICKET_WATCH_EVERY: Duration = Duration::from_secs(5);

/// Running host. Dropping this handle closes the session and all guest connections.
pub struct HostSession {
    live: Arc<Live>,
    listening: Mutex<JoinHandle<()>>,
    watcher: JoinHandle<()>,
    switching: tokio::sync::Mutex<()>,
    movie: HostMovie,
    runtime: Handle,
    file_meta: FileMeta,
    sync: watch::Sender<Option<Sync>>,
    social: SocialBus,
    room: Room,
    events: broadcast::Sender<HostEvent>,
}

impl std::fmt::Debug for HostSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostSession")
            .field("file", &self.file_meta.name)
            .field("network", &self.live.lock().network)
            .finish_non_exhaustive()
    }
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
        Self::bind_tuned(path, duration_us, network, NetTuning::default(), approve).await
    }

    /// [`Self::bind`] with explicit relay, send-cap and buffer tuning.
    pub async fn bind_tuned<F, Fut>(
        path: impl AsRef<Path>,
        duration_us: Micros,
        network: NetworkMode,
        tuning: NetTuning,
        approve: F,
    ) -> Result<Self>
    where
        F: Fn(JoinApproval) -> Fut + Send + std::marker::Sync + 'static,
        Fut: Future<Output = bool> + Send + 'static,
    {
        let path = path.as_ref().to_owned();
        runtime::run(Self::start(
            path,
            duration_us,
            network,
            tuning.clamped(),
            approve,
        ))
        .await
    }

    async fn start<F, Fut>(
        path: PathBuf,
        duration_us: Micros,
        network: NetworkMode,
        tuning: NetTuning,
        approve: F,
    ) -> Result<Self>
    where
        F: Fn(JoinApproval) -> Fut + Send + std::marker::Sync + 'static,
        Fut: Future<Output = bool> + Send + 'static,
    {
        if duration_us < 0 {
            return Err(Error::Configuration("media duration must be nonnegative"));
        }
        let movie_path = path.clone();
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

        let (endpoint, relays) = bind_endpoint(network, true, None, tuning).await?;
        let (sync, _) = watch::channel(None);
        let (social, _) = broadcast::channel(QUEUE_CAPACITY);
        let (events, _) = broadcast::channel(QUEUE_CAPACITY);
        let movie_bps = qos::movie_bps(file_meta.size, file_meta.duration_us);
        let room = Room::host(movie_bps);
        let movie = HostMovie::new(movie_path, tuning);
        let chan = Arc::new(Channels {
            tickets: watch::channel(None).0,
            moved: watch::channel(Moved::default()).0,
        });
        let shared = Arc::new(HostState {
            movie: movie.clone(),
            movie_bps,
            room: room.clone(),
            file: Arc::new(Mutex::new(file)),
            file_meta: file_meta.clone(),
            approve,
            sync: sync.clone(),
            social: social.clone(),
            events: events.clone(),
            chan: Arc::clone(&chan),
            asking: Mutex::new(HashSet::new()),
        });
        if network == NetworkMode::RelayAndDirect {
            // A reachable relay is useful in the initial ticket. Allow LAN hosting
            // to proceed if the relay remains unavailable.
            let _ = timeout(Duration::from_secs(3), endpoint.online()).await;
        }
        let spawn_accept: SpawnAccept = {
            let shared = Arc::clone(&shared);
            Box::new(move |endpoint, generation| {
                tokio::spawn(accept_guests(endpoint, Arc::clone(&shared), generation))
            })
        };
        let ticket = ticket_for(&endpoint, network)?;
        let listening = spawn_accept(endpoint.clone(), 0);
        let live = Arc::new(Live {
            cell: Mutex::new(LiveEndpoint {
                endpoint,
                network,
                tuning,
                relays,
                generation: 0,
                ticket,
            }),
            chan,
            ticket_changed: Arc::new(Notify::new()),
            events: events.clone(),
            spawn_accept,
        });
        let watcher = tokio::spawn(watch_ticket(Arc::clone(&live)));
        Ok(Self {
            live,
            listening: Mutex::new(listening),
            watcher,
            switching: tokio::sync::Mutex::new(()),
            movie,
            runtime: Handle::current(),
            file_meta,
            room,
            sync,
            social,
            events,
        })
    }

    /// Encode the endpoint's current addresses into a shareable ticket.
    pub fn ticket(&self) -> Result<String> {
        self.live.refresh_ticket()
    }

    /// A handle that re-reads the current ticket without borrowing the session.
    pub(crate) fn ticket_source(&self) -> impl Fn() -> Result<String> + Send + 'static + use<> {
        let live = Arc::clone(&self.live);
        move || live.refresh_ticket()
    }

    #[cfg(test)]
    pub(crate) fn test_relays(&self) -> Vec<iroh::RelayUrl> {
        self.live.lock().relays.clone()
    }

    #[cfg(test)]
    pub(crate) fn test_endpoint(&self) -> Endpoint {
        self.live.endpoint()
    }

    #[cfg(test)]
    pub(crate) fn test_push_ticket(&self, ticket: String) {
        self.live.chan.tickets.send_replace(Some(ticket));
    }

    /// Pinged (coalesced) every time the ticket changes.
    pub(crate) fn ticket_changed(&self) -> Arc<Notify> {
        Arc::clone(&self.live.ticket_changed)
    }

    /// The network mode and relay choice in force.
    pub fn network(&self) -> (NetworkMode, RelayChoice) {
        let live = self.live.lock();
        (live.network, live.tuning.relay)
    }

    /// Change how this room is reachable while it runs, without ending it.
    ///
    /// * Same mode, different relay (`RelayAndDirect`): the relay map of the running endpoint is
    ///   edited ([`ChangeKind::Rehomed`]). Nobody is disconnected.
    /// * Switching between `RelayAndDirect` and `DirectOnly`: relays, address lookup and port
    ///   mapping are builder-time settings of iroh, so a new endpoint with the same secret key
    ///   (same node id) is bound ([`ChangeKind::Rebound`]). Guests are sent the new ticket and
    ///   reconnect themselves; roster slots, chat history, playback state and the guests'
    ///   prefetch caches survive. Expect about 1 to 4 seconds without new video; the guest's own
    ///   buffer keeps playing meanwhile.
    ///
    /// Either way the current ticket is pushed to guests, [`HostEvent::NetworkChanged`] is
    /// emitted and the room code is refreshed. Loopback sessions cannot change network.
    pub async fn set_network(
        &self,
        network: NetworkMode,
        relay: RelayChoice,
    ) -> Result<NetworkChange> {
        let _one_at_a_time = self.switching.lock().await;
        let (current, mut tuning) = {
            let live = self.live.lock();
            (live.network, live.tuning)
        };
        if current == NetworkMode::Loopback || network == NetworkMode::Loopback {
            return Err(Error::Configuration(
                "a loopback session cannot change its network",
            ));
        }
        tuning.relay = relay;
        let tuning = tuning.clamped();
        let relay = tuning.relay;
        let kind = if network == current && network == NetworkMode::DirectOnly {
            // No relay is involved; just remember the choice for a later switch.
            self.live.lock().tuning = tuning;
            ChangeKind::Unchanged
        } else if network == current {
            self.rehome(tuning).await?
        } else {
            self.rebind(network, tuning).await?
        };
        let ticket = self.live.refresh_ticket()?;
        let change = NetworkChange {
            network,
            relay,
            kind,
            ticket,
        };
        if kind != ChangeKind::Unchanged {
            let _ = self.events.send(HostEvent::NetworkChanged(change.clone()));
        }
        Ok(change)
    }

    /// Replace the endpoint with a fresh one on the same node id and network mode. Guests are told
    /// the new ticket and reconnect. Use it after the host's own network changed under a running
    /// room (a laptop woke up on another network), when the old sockets may be dead. Works for
    /// loopback sessions too, which makes it the test hook for the move protocol.
    pub async fn restart_endpoint(&self) -> Result<NetworkChange> {
        let _one_at_a_time = self.switching.lock().await;
        let (network, tuning) = {
            let live = self.live.lock();
            (live.network, live.tuning)
        };
        self.rebind(network, tuning).await?;
        let ticket = self.live.refresh_ticket()?;
        let change = NetworkChange {
            network,
            relay: tuning.relay,
            kind: ChangeKind::Rebound,
            ticket,
        };
        let _ = self.events.send(HostEvent::NetworkChanged(change.clone()));
        Ok(change)
    }

    async fn rehome(&self, tuning: NetTuning) -> Result<ChangeKind> {
        let (endpoint, current) = {
            let live = self.live.lock();
            (live.endpoint.clone(), live.relays.clone())
        };
        let now = crate::relay::rehome(&endpoint, &current, tuning.relay).await;
        let changed = now != current || self.live.lock().tuning.relay != tuning.relay;
        {
            let mut live = self.live.lock();
            live.relays = now.clone();
            live.tuning = tuning;
        }
        // Give the endpoint a moment to connect to its new home relay so the ticket names it.
        let _ = timeout(Duration::from_secs(3), async {
            loop {
                let homes: Vec<_> = endpoint.addr().relay_urls().cloned().collect();
                if !homes.is_empty() && homes.iter().all(|home| now.contains(home)) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await;
        Ok(if changed {
            ChangeKind::Rehomed
        } else {
            ChangeKind::Unchanged
        })
    }

    async fn rebind(&self, network: NetworkMode, tuning: NetTuning) -> Result<ChangeKind> {
        let (old, generation) = {
            let live = self.live.lock();
            (live.endpoint.clone(), live.generation + 1)
        };
        let key = old.secret_key().clone();
        let (endpoint, relays) = bind_endpoint(network, true, Some(key), tuning).await?;
        if network == NetworkMode::RelayAndDirect {
            let _ = timeout(Duration::from_secs(3), endpoint.online()).await;
        }
        let ticket = ticket_for(&endpoint, network)?;
        // Accept on the new endpoint before anyone is told to move there.
        let accepting = (self.live.spawn_accept)(endpoint.clone(), generation);
        {
            let mut live = self.live.lock();
            live.endpoint = endpoint;
            live.network = network;
            live.tuning = tuning;
            live.relays = relays;
            live.generation = generation;
            live.ticket.clone_from(&ticket);
        }
        *self
            .listening
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = accepting;
        self.live.chan.tickets.send_replace(Some(ticket.clone()));
        self.live.ticket_changed.notify_one();
        // Tasks serving the old endpoint close their guests with the move code and the ticket.
        self.live
            .chan
            .moved
            .send_replace(Moved { generation, ticket });
        self.runtime.spawn(async move {
            // Let the close frames out, then free the old sockets. The old accept loop ends
            // when its endpoint closes.
            tokio::time::sleep(Duration::from_millis(400)).await;
            old.close().await;
        });
        Ok(ChangeKind::Rebound)
    }

    /// Live room administration, roster and A/V transport.
    pub fn room(&self) -> Room {
        self.room.clone()
    }

    /// The shared movie ladder control and viewer tier badges.
    pub fn movie(&self) -> HostMovie {
        self.movie.clone()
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
        self.movie.sync(message);
        Ok(message)
    }

    /// Send chat or a reaction to every guest.
    pub fn send_social(&self, message: SocialMessage) -> Result<()> {
        message.validate()?;
        let _ = self.social.send((
            None,
            AuthoredSocial {
                author: ParticipantId::HOST,
                message,
            },
        ));
        Ok(())
    }
}

impl Drop for HostSession {
    fn drop(&mut self) {
        self.movie.stop();
        self.room.close();
        self.watcher.abort();
        let listening = self
            .listening
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .abort_handle();
        let endpoint = self.live.endpoint();
        drop(self.runtime.spawn(async move {
            // Give established v2 clients a short chance to receive Closed.
            tokio::time::sleep(Duration::from_millis(200)).await;
            listening.abort();
            endpoint.close().await;
        }));
    }
}

/// Push ticket changes (new addresses after a network change on the host) to guests and the room
/// code, at most once per [`TICKET_WATCH_EVERY`].
async fn watch_ticket(live: Arc<Live>) {
    loop {
        tokio::time::sleep(TICKET_WATCH_EVERY).await;
        let before = live.lock().ticket.clone();
        if let Ok(now) = live.refresh_ticket()
            && now != before
        {
            let (network, tuning) = {
                let state = live.lock();
                (state.network, state.tuning)
            };
            let _ = live.events.send(HostEvent::NetworkChanged(NetworkChange {
                network,
                relay: tuning.relay,
                kind: ChangeKind::AddressesChanged,
                ticket: now,
            }));
        }
    }
}

struct HostState<F> {
    movie: HostMovie,
    movie_bps: u64,
    file: Arc<Mutex<File>>,
    file_meta: FileMeta,
    approve: F,
    sync: watch::Sender<Option<Sync>>,
    social: SocialBus,
    room: Room,
    events: broadcast::Sender<HostEvent>,
    chan: Arc<Channels>,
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

async fn accept_guests<F, Fut>(endpoint: Endpoint, shared: Arc<HostState<F>>, generation: u64)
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
                        crate::path::watch(
                            connection.clone(),
                            format!("guest {}", connection.remote_id().fmt_short()),
                        );
                        let connection = CloseConnection(connection);
                        let result = serve_guest(&connection.0, &shared, generation).await;
                        close_on_error(&connection.0, &result);
                    }
                });
            }
        }
    }
}

async fn serve_guest<F, Fut>(
    connection: &Connection,
    shared: &HostState<F>,
    generation: u64,
) -> Result<()>
where
    F: Fn(JoinApproval) -> Fut,
    Fut: Future<Output = bool>,
{
    let dialect = Dialect::from_alpn(connection.alpn());
    let (mut send, mut recv) = within(IO_TIMEOUT, "join request", async {
        connection.accept_bi().await.map_err(Error::transport)
    })
    .await?;
    let _ = send.set_priority(PriorityClass::Control.value());
    let request = within(IO_TIMEOUT, "join request", async {
        Ok(dialect.read(&mut recv).await?)
    })
    .await?;
    let (local_file, profile, features) = match (dialect, request) {
        (Dialect::Legacy, Message::JoinRequest { local_file }) => {
            (local_file, Profile::default(), 0)
        }
        (Dialect::V2, Message::JoinRequestV2(request)) => {
            (request.local_file, request.profile, request.features)
        }
        _ => return Err(ProtocolError::Unexpected("message before join").into()),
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
    // A guest that dials again while its old seat is still held lost its path (or switched
    // network) and the host has not noticed yet. It proved the same key, so retire the old
    // connection and wait for the seat to go before admitting the new one.
    if shared.room.evict_stale(approval.peer) {
        for _ in 0..150 {
            if !shared.room.is_seated(approval.peer) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
    let returning = match shared.room.check_admission(approval.peer) {
        Ok(returning) => returning,
        Err(reason) => return reject_join(dialect, &mut send, connection, reason).await,
    };
    let approval_slot = match AskGuard::acquire(&shared.asking, approval.peer) {
        Some(slot) => slot,
        None => {
            return reject_join(dialect, &mut send, connection, JoinRejectReason::Declined).await;
        }
    };
    let mut policies = shared.room.subscribe();
    let approved = returning
        || tokio::select! {
            biased;
            _ = connection.closed() => return Ok(()),
            _ = async { policies.wait_for(|s| s.state.policy.locked).await.map(|_| ()) } => {
                return reject_join(dialect, &mut send, connection, JoinRejectReason::Locked).await;
            }
            result = async { timeout(APPROVAL_TIMEOUT, (shared.approve)(approval)).await } => result.unwrap_or(false),
        };
    let (link, io) = PeerLink::new(connection.clone());
    let seat = match shared
        .room
        .admit(approval.peer, link, dialect, profile, mode, approved)
    {
        Ok(seat) => seat,
        Err(reason) => return reject_join(dialect, &mut send, connection, reason).await,
    };
    drop(approval_slot);
    let id = seat.id;
    let camera_budget = features & CAMERA_BUDGET_FEATURE != 0;
    if camera_budget {
        shared.room.enable_camera_budget(id);
    }
    if features & PLAYBACK_CONTROL_FEATURE != 0 && dialect == Dialect::V2 {
        shared.room.enable_playback_control(id);
    }
    let sync = shared.sync.subscribe();
    let social = shared.social.subscribe();
    write_control(
        dialect,
        &mut send,
        &Message::Hello {
            file_meta: shared.file_meta.clone(),
        },
    )
    .await?;
    let accepted = match dialect {
        Dialect::Legacy => Message::JoinAccept { mode },
        Dialect::V2 => Message::JoinAcceptV2(mode, seat.welcome.clone()),
    };
    write_control(dialect, &mut send, &accepted).await?;
    for _ in 0..CLOCK_SAMPLES {
        let message = within(IO_TIMEOUT, "ping", async {
            Ok(dialect.read(&mut recv).await?)
        })
        .await?;
        let host_recv_us = local_time_us();
        let Message::Ping { guest_send_us } = message else {
            return Err(ProtocolError::Unexpected("message during clock calibration").into());
        };
        write_control(
            dialect,
            &mut send,
            &Message::Pong {
                guest_send_us,
                host_recv_us,
                host_send_us: local_time_us(),
            },
        )
        .await?;
    }

    let caps = if dialect == Dialect::V2 {
        features & (PREFETCH_FEATURE | TICKET_FEATURE)
    } else {
        0
    };
    let prefetch = caps & PREFETCH_FEATURE != 0;
    if prefetch {
        shared.movie.expect_lead(id);
    }
    if caps != 0 {
        write_control(dialect, &mut send, &Message::HostCaps(caps)).await?;
    }
    if !shared.room.activate(id) {
        return Err(Error::Closed);
    }
    let _ = shared.events.send(HostEvent::Joined(approval));
    let tickets = (caps & TICKET_FEATURE != 0).then(|| shared.chan.tickets.subscribe());
    let mut moved = shared.chan.moved.subscribe();
    let (bye, guest_left) = oneshot::channel();
    let (pongs, pong_rx) = mpsc::channel(4);
    let IoSide {
        keyframes,
        closing,
        media,
    } = io;
    let mut close_timeout = closing.clone();
    let goodput = AtomicU64::new(0);
    let pass = GuestControl {
        connection,
        dialect,
        id,
        room: &shared.room,
        goodput: &goodput,
        camera_budget,
        prefetch,
        duration_us: shared.file_meta.duration_us,
        movie: (mode == JoinMode::Stream && features & MOVIE_FEATURE != 0).then_some(&shared.movie),
    };
    let control = async {
        tokio::try_join!(
            async {
                read_guest_control(recv, &pass, &shared.events, &shared.social, pongs).await?;
                let _ = bye.send(());
                Ok(())
            },
            write_guest_control(
                send,
                &pass,
                ControlFeed {
                    sync,
                    social,
                    guest_left,
                    tickets,
                    pongs: pong_rx,
                    keyframes,
                    closing,
                    previous: RoomSnapshot {
                        state: seat.welcome.room,
                        participants: seat.welcome.roster.clone()
                    },
                }
            )
        )?;
        Ok(())
    };
    let result = tokio::select! {
        result = control => result,
        result = serve_ranges(&pass, mode, &shared.file, &shared.file_meta, shared.movie_bps) => result,
        _ = run_media(connection, shared.room.clone(), Some(id), media, None), if dialect == Dialect::V2 => Ok(()),
        ticket = async {
            let moved = moved.wait_for(|m| m.generation > generation).await.map_err(|_| Error::Closed)?;
            Ok::<_, Error>(moved.ticket.clone())
        } => {
            // The host moved to a new endpoint (same node id): tell this guest where, then let
            // go. Guests that do not know the code just see a closed connection.
            connection.close(MOVED_CLOSE_CODE.into(), ticket?.as_bytes());
            Ok(())
        }
        reason = async {
            let reason = wait_for_close(&mut close_timeout).await?;
            tokio::time::sleep(Duration::from_millis(200)).await;
            Ok::<_, Error>(reason)
        } => {
            connection.close(reason?.code().into(), b"Together room closed");
            Ok(())
        }
    };
    shared.movie.remove_viewer(id);
    drop(seat);
    let _ = shared.events.send(HostEvent::Left(approval.peer));
    result
}

async fn reject_join(
    dialect: Dialect,
    send: &mut SendStream,
    connection: &Connection,
    reason: JoinRejectReason,
) -> Result<()> {
    let reject = match dialect {
        Dialect::Legacy => Message::JoinReject,
        Dialect::V2 => Message::JoinRejectV2(reason),
    };
    write_control(dialect, send, &reject).await?;
    send.finish().map_err(Error::transport)?;
    let _ = timeout(IO_TIMEOUT, connection.closed()).await;
    Ok(())
}

async fn acknowledge_bye(
    dialect: Dialect,
    send: &mut SendStream,
    connection: &Connection,
) -> Result<()> {
    write_control(dialect, send, &Message::Bye).await?;
    send.finish().map_err(Error::transport)?;
    let _ = timeout(IO_TIMEOUT, connection.closed()).await;
    Ok(())
}

struct GuestControl<'a> {
    connection: &'a Connection,
    dialect: Dialect,
    id: ParticipantId,
    room: &'a Room,
    goodput: &'a AtomicU64,
    camera_budget: bool,
    /// The guest advertised and was acknowledged for far-ahead movie data.
    prefetch: bool,
    duration_us: Micros,
    movie: Option<&'a HostMovie>,
}

async fn read_guest_control(
    mut recv: RecvStream,
    pass: &GuestControl<'_>,
    events: &broadcast::Sender<HostEvent>,
    social: &SocialBus,
    pongs: mpsc::Sender<Message>,
) -> Result<()> {
    let mut next_social = Instant::now();
    let mut next_ping = Instant::now();
    let mut next_control_update = Instant::now();
    let peer = pass.connection.remote_id();
    loop {
        let wire = pass.dialect.read(&mut recv).await?;
        if !pass.room.is_active(pass.id) {
            // The close path owns the remaining lifetime of this connection.
            return std::future::pending().await;
        }
        let message = match wire {
            Message::Bye => return within(IO_TIMEOUT, "guest bye", require_end(&mut recv)).await,
            Message::Ping { guest_send_us } => {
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
            Message::PlaybackRequest(action) => {
                // A request that loses a race with the host turning control off, or that
                // exceeds the rate limit, is dropped without ending the connection.
                if let Some(action) = pass.room.accept_playback(
                    pass.id,
                    action,
                    std::time::Instant::now(),
                    pass.duration_us,
                ) {
                    let _ = events.send(HostEvent::PlaybackRequest {
                        peer,
                        participant: pass.id,
                        action,
                    });
                }
                continue;
            }
            message => {
                // Bound roster and policy fan-out even if a peer floods reliable control updates.
                sleep_until(next_control_update).await;
                next_control_update = Instant::now() + Duration::from_millis(20);
                match message {
                    Message::MyMedia(media) => pass.room.update_guest_media(pass.id, media),
                    Message::Subscribe(items) => pass.room.guest_subscriptions(pass.id, items),
                    Message::KeyframeRequest(req) => pass.room.keyframe(pass.id, req),
                    Message::ViewerChoice(choice) => pass.room.viewer_choice(pass.id, choice),
                    Message::MoviePlaying(tier) if pass.movie.is_some() => {
                        let movie = pass.movie.expect("movie host");
                        if movie.playing(pass.id, tier, pass.room.movie_cap(pass.id)) {
                            pass.room
                                .set_peer_movie_bps(pass.id, movie.bitrate_of(tier));
                        }
                    }
                    Message::PrefetchLead(lead) if pass.prefetch => {
                        if let Some(movie) = pass.movie {
                            movie.set_lead(pass.id, lead);
                        }
                    }
                    Message::CameraProbeReport(bps) if pass.camera_budget => {
                        pass.room.downlink_probe(pass.id, bps);
                    }
                    Message::LinkReport(bps) => {
                        pass.goodput.store(bps, Ordering::Relaxed);
                        pass.room
                            .update_link(pass.id, link_stats(pass.connection, bps));
                    }
                    _ => return Err(ProtocolError::Unexpected("guest control message").into()),
                }
                continue;
            }
        };
        sleep_until(next_social).await;
        next_social = Instant::now() + SOCIAL_INTERVAL;
        let _ = social.send((
            Some(peer),
            AuthoredSocial {
                author: pass.id,
                message: message.clone(),
            },
        ));
        let _ = events.send(HostEvent::Social { peer, message });
    }
}

struct ControlFeed {
    sync: watch::Receiver<Option<Sync>>,
    /// Present for guests that negotiated [`TICKET_FEATURE`].
    tickets: Option<watch::Receiver<Option<String>>>,
    social: broadcast::Receiver<(Option<EndpointId>, AuthoredSocial)>,
    guest_left: oneshot::Receiver<()>,
    pongs: mpsc::Receiver<Message>,
    keyframes: mpsc::Receiver<kinora_core::rt::KeyframeRequest>,
    closing: watch::Receiver<Option<ClosedReason>>,
    previous: RoomSnapshot,
}

async fn wait_for_close(
    closing: &mut watch::Receiver<Option<ClosedReason>>,
) -> Result<ClosedReason> {
    closing
        .wait_for(Option::is_some)
        .await
        .map_err(|_| Error::Closed)?
        .ok_or(Error::Closed)
}

async fn write_guest_control(
    mut send: SendStream,
    pass: &GuestControl<'_>,
    mut feed: ControlFeed,
) -> Result<()> {
    let mut room_updates = pass.room.subscribe();
    let mut health = tokio::time::interval(Duration::from_secs(1));
    health.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut latest_sync = Some(*feed.sync.borrow_and_update());
    let mut catalog = pass.movie.map(HostMovie::subscribe);
    let mut subtitles = pass.movie.map(HostMovie::subtitles);
    let mut send_catalog = catalog.is_some();
    let mut last_camera_limits = Vec::new();
    loop {
        if let Some(Some(sync)) = latest_sync.take() {
            write_control(pass.dialect, &mut send, &Message::Sync(sync)).await?;
        }
        if send_catalog {
            send_catalog = false;
            let latest = catalog
                .as_mut()
                .expect("movie catalog")
                .borrow_and_update()
                .clone();
            if let Some(latest) = latest {
                write_control(pass.dialect, &mut send, &Message::MovieCatalog(latest)).await?;
            }
        }
        if pass.dialect == Dialect::V2 {
            let snapshot = room_updates.borrow_and_update().clone();
            write_room_changes(&mut send, pass.id, &feed.previous, &snapshot).await?;
            if pass.camera_budget {
                let limits: Vec<_> = snapshot
                    .participants
                    .iter()
                    .map(|p| CameraLimits {
                        id: p.id,
                        download: p.route_quality.cam_limit,
                        upload: p.route_quality.cam_send_limit,
                    })
                    .collect();
                if limits != last_camera_limits {
                    last_camera_limits.clone_from(&limits);
                    write_control(pass.dialect, &mut send, &Message::CameraLimits(limits)).await?;
                }
            }
            feed.previous = snapshot;
        }
        tokio::select! {
            reason = wait_for_close(&mut feed.closing) => {
                let reason = reason?;
                if pass.dialect == Dialect::V2 {
                    let _ = write_control(pass.dialect, &mut send, &Message::Closed(reason)).await;
                    let _ = send.finish();
                    let _ = send.stopped().await;
                }
                pass.connection.close(reason.code().into(), b"Together room closed");
                return Ok(());
            }
            left = &mut feed.guest_left => {
                left.map_err(|_| Error::Closed)?;
                return acknowledge_bye(pass.dialect, &mut send, pass.connection).await;
            }
            update = feed.sync.changed() => {
                update.map_err(|_| Error::Closed)?;
                latest_sync = Some(*feed.sync.borrow_and_update());
            }
            Some(pong) = feed.pongs.recv() => write_control(pass.dialect, &mut send, &pong).await?,
            changed = async { feed.tickets.as_mut().expect("ticket feed").changed().await }, if feed.tickets.is_some() => {
                changed.map_err(|_| Error::Closed)?;
                let latest = feed.tickets.as_mut().expect("ticket feed").borrow_and_update().clone();
                if let Some(ticket) = latest {
                    write_control(pass.dialect, &mut send, &Message::HostTicket(ticket)).await?;
                }
            }
            update = room_updates.changed(), if pass.dialect == Dialect::V2 => {
                update.map_err(|_| Error::Closed)?;
            }
            Some(req) = feed.keyframes.recv(), if pass.dialect == Dialect::V2 => {
                write_control(pass.dialect, &mut send, &Message::KeyframeRequest(req)).await?;
            }
            result = async { catalog.as_mut().expect("movie catalog").changed().await }, if catalog.is_some() => {
                result.map_err(|_| Error::Closed)?;
                send_catalog = true;
            }
            event = async { subtitles.as_mut().expect("movie subtitles").recv().await }, if subtitles.is_some() => {
                if let Ok(cue) = event {
                    write_control(pass.dialect, &mut send, &Message::MovieSubtitle(cue)).await?;
                }
            }
            _ = health.tick() => {
                pass.room.update_link(pass.id, link_stats(pass.connection, pass.goodput.load(Ordering::Relaxed)));
            }
            message = feed.social.recv() => match message {
                Ok((author, message)) if author != Some(pass.connection.remote_id()) => {
                    let wire = match pass.dialect {
                        Dialect::Legacy => message.message.into_wire(),
                        Dialect::V2 => Message::AuthoredSocial(message),
                    };
                    write_control(pass.dialect, &mut send, &wire).await?;
                }
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => return Ok(()),
            }
        }
    }
}

async fn write_room_changes(
    send: &mut SendStream,
    id: ParticipantId,
    previous: &RoomSnapshot,
    next: &RoomSnapshot,
) -> Result<()> {
    if next.state.epoch != previous.state.epoch {
        write_control(Dialect::V2, send, &Message::RoomState(next.state)).await?;
    }
    for old in &previous.participants {
        // Kick closes this guest's connection separately.
        if old.id != id && !next.participants.iter().any(|p| p.id == old.id) {
            write_control(
                Dialect::V2,
                send,
                &Message::RosterDelta(RosterDelta::Left(old.id)),
            )
            .await?;
        }
    }
    for participant in &next.participants {
        let old = previous
            .participants
            .iter()
            .find(|p| p.id == participant.id);
        let delta = match old {
            None => RosterDelta::Joined(participant.clone()),
            Some(old) if old == participant => continue,
            Some(_) => RosterDelta::Updated(participant.clone()),
        };
        if participant.id == id
            && let Some(policy) = participant.policy
            && old.and_then(|p| p.policy) != Some(policy)
        {
            write_control(Dialect::V2, send, &Message::PeerPolicy(policy)).await?;
        }
        write_control(Dialect::V2, send, &Message::RosterDelta(delta)).await?;
    }
    Ok(())
}

struct RangeLimiter {
    requests: Mutex<Instant>,
    bytes: Arc<MoviePacer>,
}

async fn serve_ranges(
    pass: &GuestControl<'_>,
    mode: JoinMode,
    file: &Arc<Mutex<File>>,
    meta: &FileMeta,
    movie_bps: u64,
) -> Result<()> {
    let now = Instant::now();
    let burst_start = now.checked_sub(BURST_WINDOW).unwrap_or(now);
    let limiter = Arc::new(RangeLimiter {
        requests: Mutex::new(burst_start),
        bytes: Arc::new(MoviePacer::new(
            now,
            #[cfg(test)]
            pass.room.test_link().clone(),
        )),
    });
    let mut tasks = JoinSet::new();
    let size = meta.size;
    loop {
        tokio::select! {
            Some(result) = tasks.join_next(), if !tasks.is_empty() => {
                match result? {
                    Err(Error::Transport(error)) => {
                        tracing::debug!(%error, "Together range stream ended");
                    }
                    Err(Error::Timeout("range response")) => {
                        tracing::debug!("Together range response timed out");
                    }
                    result => result?,
                }
            }
            streams = pass.connection.accept_bi(), if tasks.len() < usize::from(MAX_ACTIVE_RANGES + MOVIE_STREAM_SLOTS) => {
                let (send, recv) = streams.map_err(Error::transport)?;
                if !pass.room.is_active(pass.id) {
                    tasks.abort_all();
                    return std::future::pending().await;
                }
                if mode != JoinMode::Stream {
                    return Err(ProtocolError::Unexpected("range stream in sync-only mode").into());
                }
                let file = Arc::clone(file);
                let limiter = Arc::clone(&limiter);
                let rate = qos::range_bps(movie_bps);
                #[cfg(test)]
                let rate = pass.movie.map_or(rate, |host| host.paced_rate(rate));
                let movie = pass.movie.map(|host| MoviePeer {
                    host: host.clone(), room: pass.room.clone(), id: pass.id,
                    connection: pass.connection.clone(), pacer: limiter.bytes.clone(),
                });
                // Original-file ranges follow the same send cap as tier streams.
                let rate = movie.as_ref().map_or(rate, |peer| peer.capped(rate, movie_bps));
                let dialect = pass.dialect;
                tasks.spawn(async move {
                    serve_stream(dialect, send, recv, file, size, limiter, rate, movie).await
                });
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn serve_stream(
    dialect: Dialect,
    mut send: SendStream,
    mut recv: RecvStream,
    file: Arc<Mutex<File>>,
    size: u64,
    limiter: Arc<RangeLimiter>,
    rate: u64,
    movie: Option<MoviePeer>,
) -> Result<()> {
    let request = within(IO_TIMEOUT, "range request", async {
        Ok(dialect.read(&mut recv).await?)
    })
    .await?;
    let (range, urgent) = match (dialect, request) {
        (Dialect::Legacy, Message::Range(range)) => (range, false),
        (Dialect::V2, Message::RangeV2(range, urgent)) => (range, urgent),
        (Dialect::V2, Message::MovieOpen(request)) if movie.is_some() => {
            let served = serve_movie(movie.expect("movie host"), send, recv, request).await;
            if let Err(error) = &served {
                tracing::warn!(target: "kinora::tier", %error, tier = ?request.tier, start_us = request.start_us, "movie stream ended with an error");
            }
            return served;
        }
        _ => return Err(ProtocolError::Unexpected("message on range stream").into()),
    };
    if range.end()? > size {
        return Err(ProtocolError::Invalid("range outside shared file").into());
    }
    within(IO_TIMEOUT, "range request", require_end(&mut recv)).await?;
    if movie
        .as_ref()
        .is_some_and(|peer| !peer.host.original_allowed(peer.room.movie_cap(peer.id)))
    {
        let _ = send.reset(1u8.into());
        return Ok(());
    }
    // Range reads have their own movie reservation, including while a tier is still playing.
    let _budget = movie
        .as_ref()
        .map(|peer| peer.room.reserve_movie(peer.id, None));
    let _ = send.set_priority(qos::range_priority(urgent).value());
    let ready = {
        let mut requests = limiter
            .requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        let burst_start = now.checked_sub(BURST_WINDOW).unwrap_or(now);
        *requests = (*requests).max(burst_start) + RANGE_REQUEST_INTERVAL;
        *requests
    };
    let stopped = send.stopped();
    let response = within(RANGE_TIMEOUT, "range response", async {
        sleep_until(ready).await;
        let mut offset = range.offset;
        let mut remaining = range.len as usize;
        while remaining > 0 {
            if movie
                .as_ref()
                .is_some_and(|peer| !peer.host.original_allowed(peer.room.movie_cap(peer.id)))
            {
                return Err(Error::Transport("The host capped Original quality".into()));
            }
            let len = remaining.min(qos::RANGE_CHUNK_BYTES);
            let file = Arc::clone(&file);
            let chunk = tokio::task::spawn_blocking(move || -> io::Result<Vec<u8>> {
                let mut chunk = vec![0; len];
                let mut file = file.lock().unwrap_or_else(PoisonError::into_inner);
                file.seek(SeekFrom::Start(offset))?;
                file.read_exact(&mut chunk)?;
                Ok(chunk)
            })
            .await??;
            limiter.bytes.pace_background(len, rate).await;
            AsyncWriteExt::write_all(&mut send, &chunk)
                .await
                .map_err(Error::transport)?;
            offset += len as u64;
            remaining -= len;
        }
        send.finish().map_err(Error::transport)?;
        Ok(())
    });
    let result = tokio::select! {
        biased;
        _ = stopped => return Ok(()),
        result = response => result,
    };
    if result.is_err() {
        let _ = send.reset(1u8.into());
    }
    result
}
