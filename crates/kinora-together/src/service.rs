//! Synchronous facade over Watch Together for a UI thread.
//!
//! Nothing here is `async`. Network work runs on a Tokio runtime that is created
//! the first time any Together API is used. Handles expose events through a
//! crossbeam `Receiver` (poll with `try_recv`) plus an `async_channel::Receiver<()>`
//! wake signal that the app can turn into an iced subscription instead of a timer.
//!
//! Wiring:
//! - Host: [`TogetherService::host_async`] -> poll [`Pending::try_take`] (or await
//!   [`Pending::wake`]) -> show [`HostHandle::ticket`]; on [`HostUiEvent::JoinRequest`]
//!   show an approve/deny prompt calling [`HostHandle::approve`] / [`HostHandle::deny`];
//!   call [`HostHandle::broadcast_sync`] on play/pause/seek/rate changes and about once
//!   per second while playing.
//! - Guest: [`TogetherService::join_async`] -> on success hand
//!   [`GuestHandle::take_remote_reader`] to `kinora_media::open_source_reader` on a
//!   media thread (or play the local file in sync-only mode) and call
//!   [`GuestHandle::sync_actions`] a few times per second.

use crate::tuning::{NetTuning, RelayChoice};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender};
use iroh::{EndpointId, SecretKey};
use kinora_core::{Micros, PlaybackState};
use tokio::sync::{broadcast, oneshot, watch};
use tokio::task::{AbortHandle, JoinHandle};

use crate::bandwidth::{self, BandwidthWarning};
use crate::code::{CodeClient, CodeError, RoomCode, looks_like_code};
use crate::fingerprint::fingerprint;
use crate::guest::{ConnectionQuality, GuestOptions, GuestSession, ReadCanceller, RemoteFile};
use crate::host::{HostEvent, HostSession, JoinApproval, NetworkChange};
use crate::hostcode::{CodeStatus, HostCode};
use crate::protocol::{
    AuthoredSocial, FileMeta, JoinMode, PlaybackAction, Profile, SocialMessage, Sync,
};
use crate::session::decode_ticket;
use crate::sync::{LocalPlayback, SyncAction, SyncController};
use crate::{Error, NetworkMode, Result, local_time_us, runtime};
use kinora_core::rt::ParticipantId;

/// An authenticated remote participant. Opaque, cheap to copy and hashable.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct PeerId(EndpointId);

impl PeerId {
    /// A short label suitable for display next to chat messages.
    pub fn short(&self) -> String {
        self.0.fmt_short().to_string()
    }
}

impl fmt::Debug for PeerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PeerId({})", self.short())
    }
}

impl fmt::Display for PeerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

/// Events for the host's UI.
#[derive(Debug, Clone, PartialEq)]
pub enum HostUiEvent {
    /// A guest wants to join. Answer with [`HostHandle::approve`] or [`HostHandle::deny`].
    JoinRequest {
        /// Who is asking.
        peer: PeerId,
        /// `SyncOnly` when the guest already has an identical file.
        mode: JoinMode,
    },
    /// The room code became available, unavailable or changed.
    Code(CodeStatus),
    /// The request was withdrawn (timed out or the guest disconnected).
    JoinCancelled {
        /// The guest whose prompt should be dismissed.
        peer: PeerId,
    },
    /// An approved guest finished connecting.
    Joined {
        /// The guest.
        peer: PeerId,
        /// How the guest receives the media.
        mode: JoinMode,
    },
    /// A guest left or was disconnected.
    Left {
        /// The guest.
        peer: PeerId,
    },
    /// A guest sent a chat message.
    Chat {
        /// The author.
        peer: PeerId,
        /// Message text (validated, at most 4 KiB, no control characters).
        text: String,
    },
    /// A guest sent an emoji reaction.
    Reaction {
        /// The author.
        peer: PeerId,
        /// The reaction text (validated, at most 64 bytes).
        emoji: String,
    },
    /// A guest asked to control playback while [`HostHandle::set_anyone_controls`] is on.
    /// Validated and rate limited already: apply it to the host's own player and publish the
    /// result with [`HostHandle::broadcast_sync`], which moves every guest.
    PlaybackRequest {
        /// The guest.
        peer: PeerId,
        /// The guest's room-local ID, to find its display name in the roster.
        participant: ParticipantId,
        /// What it asked for. Seeks are clamped to the movie; skips are relative to the
        /// host's position.
        action: PlaybackAction,
    },
    /// The relay or network mode changed (see [`HostHandle::set_network_async`]) or the host's
    /// own addresses changed. Show [`NetworkChange::ticket`] (and the new room code, which is
    /// refreshed on its own and announced as [`HostUiEvent::Code`]).
    NetworkChanged(NetworkChange),
}

/// Events for the guest's UI.
#[derive(Debug, Clone, PartialEq)]
pub enum GuestUiEvent {
    /// New host playback state. Feed [`GuestHandle::sync_actions`] after this.
    Sync(Sync),
    /// Chat from the host or another guest.
    Chat(String),
    /// A reaction from the host or another guest.
    Reaction(String),
    /// The connection to the host ended.
    Disconnected,
}

#[derive(Clone)]
struct Bus<E> {
    tx: Sender<E>,
    wake: async_channel::Sender<()>,
}

impl<E> Bus<E> {
    fn new() -> (Self, Receiver<E>, async_channel::Receiver<()>) {
        let (tx, rx) = crossbeam_channel::unbounded();
        let (wake, wake_rx) = async_channel::bounded(1);
        (Self { tx, wake }, rx, wake_rx)
    }

    fn send(&self, event: E) {
        let _ = self.tx.send(event);
        self.poke();
    }

    /// Wake the UI without an event (a status accessor changed).
    fn poke(&self) {
        // A full wake channel already has a pending signal; coalesce.
        let _ = self.wake.try_send(());
    }
}

struct AbortOnDrop(AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// A result being computed on the network runtime. Dropping it cancels the work.
#[derive(Debug)]
pub struct Pending<T> {
    result: Receiver<Result<T>>,
    wake: async_channel::Receiver<()>,
    task: AbortHandle,
}

impl<T> Pending<T> {
    /// The result if the work finished. Returns `Some` exactly once.
    pub fn try_take(&self) -> Option<Result<T>> {
        self.result.try_recv().ok()
    }

    /// A channel that receives `()` when the result is ready.
    pub fn wake(&self) -> async_channel::Receiver<()> {
        self.wake.clone()
    }

    /// Block the calling thread until finished. Never call this on the UI thread.
    pub fn wait(self) -> Result<T> {
        self.result.recv().unwrap_or(Err(Error::Closed))
    }

    /// Abort the work. A pending join disconnects and the result becomes an error.
    pub fn cancel(&self) {
        self.task.abort();
    }
}

impl<T> Drop for Pending<T> {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn spawn_pending<T: Send + 'static>(
    work: impl Future<Output = Result<T>> + Send + 'static,
) -> Result<Pending<T>> {
    let (tx, result) = crossbeam_channel::bounded(1);
    let (wake_tx, wake) = async_channel::bounded(1);
    let task = runtime::runtime()?.spawn(async move {
        let outcome = work.await;
        let _ = tx.send(outcome);
        let _ = wake_tx.try_send(());
    });
    Ok(Pending {
        result,
        wake,
        task: task.abort_handle(),
    })
}

/// Entry point. Cheap to create; the Tokio runtime is only built on first use.
#[derive(Debug, Clone, Default)]
pub struct TogetherService {
    network: NetworkMode,
    tuning: NetTuning,
    prefetch: crate::prefetch::PrefetchConfig,
    code_client: Option<Arc<CodeClient>>,
    auto_reconnect: bool,
}

impl TogetherService {
    /// Use direct connections with relay fallback.
    pub fn new() -> Self {
        Self::default()
    }

    /// Choose how peers connect (loopback and direct-only modes are for tests and LANs).
    pub fn with_network(network: NetworkMode) -> Self {
        Self {
            network,
            tuning: NetTuning::default(),
            prefetch: crate::prefetch::PrefetchConfig::default(),
            code_client: None,
            auto_reconnect: false,
        }
    }

    /// Let joined guests reconnect on their own when the connection drops without the host
    /// ending the room (default off, so existing apps keep treating a drop as the end).
    ///
    /// With it on, [`GuestUiEvent::Disconnected`] is only sent after reconnecting failed for about
    /// 90 seconds, after the host ended or kicked the guest, or after [`GuestHandle::leave`].
    /// Meanwhile [`GuestHandle::link_state`] reports the attempts and every successful reconnect
    /// bumps [`GuestHandle::reconnect_epoch`]; an app must then drop the old media reader and
    /// fetch a new one with [`GuestHandle::take_remote_reader`], re-read [`GuestHandle::room`],
    /// [`GuestHandle::movie`] and resubscribe to [`GuestHandle::subscribe_authored_social`].
    #[must_use]
    pub fn with_auto_reconnect(mut self, on: bool) -> Self {
        self.auto_reconnect = on;
        self
    }

    /// Use these relay, send-cap and buffer settings for sessions started from now on.
    pub fn with_tuning(mut self, tuning: NetTuning) -> Self {
        self.tuning = tuning.clamped();
        self
    }

    /// How far ahead new guest sessions fetch (default: the whole movie). A joined guest can
    /// change it live with [`GuestHandle::set_prefetch`].
    #[must_use]
    pub fn with_prefetch(mut self, prefetch: crate::prefetch::PrefetchConfig) -> Self {
        self.prefetch = prefetch.clamped();
        self
    }

    /// The tuning new sessions will use.
    pub fn tuning(&self) -> NetTuning {
        self.tuning
    }

    /// Use the rendezvous service at `url` for 8-digit room codes. An empty, non-HTTPS or
    /// placeholder URL leaves codes off: hosts show only the full ticket and guests must paste it.
    #[must_use]
    pub fn with_code_server(mut self, url: &str) -> Self {
        self.code_client = CodeClient::new(url).map(Arc::new);
        self
    }

    /// Whether room codes are configured on this service.
    pub fn codes_enabled(&self) -> bool {
        self.code_client.is_some()
    }

    /// Check a pasted ticket or room code without touching the network.
    pub fn validate_ticket(ticket: &str) -> Result<()> {
        if looks_like_code(ticket) {
            return Ok(());
        }
        decode_ticket(ticket).map(|_| ())
    }

    /// Start hosting `path` (fingerprinting and binding happen off the caller's thread).
    pub fn host_async(
        &self,
        path: impl AsRef<Path>,
        duration_us: Micros,
    ) -> Result<Pending<HostHandle>> {
        let path = path.as_ref().to_owned();
        let (network, tuning) = (self.network, self.tuning);
        let code_client = self.code_client.clone();
        spawn_pending(HostHandle::start(
            path,
            duration_us,
            network,
            tuning,
            code_client,
        ))
    }

    /// Blocking form of [`Self::host_async`]. Do not call from the UI thread.
    pub fn host(&self, path: impl AsRef<Path>, duration_us: Micros) -> Result<HostHandle> {
        self.host_async(path, duration_us)?.wait()
    }

    /// Join a session. `local_candidate` is a file the guest might already own; if it
    /// matches the host's file (size and sampled BLAKE3) the join becomes sync-only.
    /// An invalid ticket fails immediately.
    pub fn join_async(
        &self,
        ticket: &str,
        local_candidate: Option<PathBuf>,
    ) -> Result<Pending<GuestHandle>> {
        self.join_with_profile_async(ticket, local_candidate, Profile::default(), None)
    }

    /// Join with a display profile and, optionally, a saved session-only reconnect key.
    pub fn join_with_profile_async(
        &self,
        ticket: &str,
        local_candidate: Option<PathBuf>,
        profile: Profile,
        reconnect_key: Option<SecretKey>,
    ) -> Result<Pending<GuestHandle>> {
        let code = RoomCode::parse(ticket);
        if code.is_none() {
            decode_ticket(ticket)?;
        }
        let ticket = ticket.to_owned();
        let (network, tuning, prefetch) = (self.network, self.tuning, self.prefetch);
        let auto_reconnect = self.auto_reconnect;
        let code_client = self.code_client.clone();
        spawn_pending(async move {
            let ticket = match code {
                Some(code) => {
                    let client = code_client.ok_or(CodeError::Unavailable(
                        "room codes are not available, ask for the full invite".into(),
                    ))?;
                    let resolved = tokio::task::spawn_blocking(move || client.resolve(&code))
                        .await?
                        .map_err(Error::from)?;
                    // The service is untrusted: the answer must be a well-formed ticket.
                    decode_ticket(&resolved)?;
                    resolved
                }
                None => ticket,
            };
            let local_file = match local_candidate {
                Some(path) => tokio::task::spawn_blocking(move || fingerprint(path).ok()).await?,
                None => None,
            };
            let options = GuestOptions {
                network,
                tuning,
                local_file,
                prefetch,
                ..GuestOptions::default()
            };
            let session = GuestSession::connect_with_profile(
                &ticket,
                options,
                profile.clone(),
                reconnect_key,
            )
            .await?;
            let plan = auto_reconnect.then_some(ReconnectPlan {
                ticket,
                options,
                profile,
            });
            GuestHandle::start(session, plan)
        })
    }

    /// Blocking form of [`Self::join_async`]; waits for the host's approval (up to
    /// about a minute). Do not call from the UI thread.
    pub fn join(&self, ticket: &str, local_candidate: Option<PathBuf>) -> Result<GuestHandle> {
        self.join_async(ticket, local_candidate)?.wait()
    }
}

type PendingApprovals = Arc<Mutex<HashMap<PeerId, oneshot::Sender<bool>>>>;

/// Removes an unanswered prompt and tells the UI it is gone.
struct PromptGuard {
    peer: PeerId,
    pending: PendingApprovals,
    bus: Bus<HostUiEvent>,
}

impl Drop for PromptGuard {
    fn drop(&mut self) {
        let unanswered = self
            .pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.peer)
            .is_some();
        if unanswered {
            self.bus
                .send(HostUiEvent::JoinCancelled { peer: self.peer });
        }
    }
}

/// A running host session. Dropping it (or calling [`Self::stop`]) disconnects everyone.
pub struct HostHandle {
    session: Arc<HostSession>,
    ticket: String,
    events: Receiver<HostUiEvent>,
    wake: async_channel::Receiver<()>,
    pending: PendingApprovals,
    guests: Arc<Mutex<HashSet<PeerId>>>,
    code: HostCode,
    _forwarder: AbortOnDrop,
}

impl fmt::Debug for HostHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HostHandle")
            .field("ticket", &self.ticket)
            .field("file", &self.session.file_meta().name)
            .finish_non_exhaustive()
    }
}

impl HostHandle {
    /// Shared tier encoding and per-viewer movie quality control.
    pub fn movie(&self) -> crate::rt::movie::HostMovie {
        self.session.movie()
    }

    /// The live room's roster, administration, and media transport.
    pub fn room(&self) -> crate::rt::Room {
        self.session.room()
    }

    async fn start(
        path: PathBuf,
        duration_us: Micros,
        network: NetworkMode,
        tuning: NetTuning,
        code_client: Option<Arc<CodeClient>>,
    ) -> Result<Self> {
        let (bus, events, wake) = Bus::new();
        let pending: PendingApprovals = Arc::default();
        let approve = {
            let (bus, pending) = (bus.clone(), Arc::clone(&pending));
            move |request: JoinApproval| {
                let (bus, pending) = (bus.clone(), Arc::clone(&pending));
                async move {
                    let peer = PeerId(request.peer);
                    let (answer, decision) = oneshot::channel();
                    pending
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .insert(peer, answer);
                    let _guard = PromptGuard {
                        peer,
                        pending,
                        bus: bus.clone(),
                    };
                    bus.send(HostUiEvent::JoinRequest {
                        peer,
                        mode: request.mode,
                    });
                    decision.await.unwrap_or(false)
                }
            }
        };
        let session = HostSession::bind_tuned(path, duration_us, network, tuning, approve).await?;
        let ticket = session.ticket()?;
        let code = HostCode::start(
            code_client,
            ticket.clone(),
            session.ticket_source(),
            session.ticket_changed(),
            {
                let bus = bus.clone();
                move |status| bus.send(HostUiEvent::Code(status))
            },
        );
        let guests: Arc<Mutex<HashSet<PeerId>>> = Arc::default();
        let mut feed = session.subscribe_events();
        let forwarder = {
            let guests = Arc::clone(&guests);
            tokio::spawn(async move {
                loop {
                    let event = match feed.recv().await {
                        Ok(event) => event,
                        Err(broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(broadcast::error::RecvError::Closed) => break,
                    };
                    let mut roster = guests.lock().unwrap_or_else(PoisonError::into_inner);
                    let ui = match event {
                        HostEvent::Joined(JoinApproval { peer, mode }) => {
                            roster.insert(PeerId(peer));
                            HostUiEvent::Joined {
                                peer: PeerId(peer),
                                mode,
                            }
                        }
                        HostEvent::Left(peer) => {
                            roster.remove(&PeerId(peer));
                            HostUiEvent::Left { peer: PeerId(peer) }
                        }
                        HostEvent::NetworkChanged(change) => HostUiEvent::NetworkChanged(change),
                        HostEvent::PlaybackRequest {
                            peer,
                            participant,
                            action,
                        } => HostUiEvent::PlaybackRequest {
                            peer: PeerId(peer),
                            participant,
                            action,
                        },
                        HostEvent::Social { peer, message } => match message {
                            SocialMessage::Chat(text) => HostUiEvent::Chat {
                                peer: PeerId(peer),
                                text,
                            },
                            SocialMessage::Reaction(emoji) => HostUiEvent::Reaction {
                                peer: PeerId(peer),
                                emoji,
                            },
                        },
                    };
                    drop(roster);
                    bus.send(ui);
                }
            })
        };
        Ok(Self {
            session: Arc::new(session),
            ticket,
            events,
            wake,
            pending,
            guests,
            code,
            _forwarder: AbortOnDrop(forwarder.abort_handle()),
        })
    }

    /// The shareable ticket (`kinora1-...`) the room started with. After
    /// [`HostUiEvent::NetworkChanged`] it is stale: use [`Self::current_ticket`].
    pub fn ticket(&self) -> &str {
        &self.ticket
    }

    /// The ticket guests need right now (it changes when the relay, the network mode or the
    /// host's own addresses change; the node id inside never does).
    pub fn current_ticket(&self) -> Result<String> {
        self.session.ticket()
    }

    /// The network mode and relay choice in force.
    pub fn network(&self) -> (NetworkMode, RelayChoice) {
        self.session.network()
    }

    /// Re-create the endpoint (same node id and mode) and move every guest onto it; see
    /// [`HostSession::restart_endpoint`].
    pub fn restart_endpoint_async(&self) -> Result<Pending<NetworkChange>> {
        let session = Arc::clone(&self.session);
        spawn_pending(async move { session.restart_endpoint().await })
    }

    /// Switch the relay or the network mode (relay + direct, or direct only) while the room runs.
    /// Poll the result like [`TogetherService::host_async`]; on success a
    /// [`HostUiEvent::NetworkChanged`] is also queued. See [`HostSession::set_network`] for what
    /// each kind of change costs the guests: a relay-to-relay change disconnects nobody, a mode
    /// change makes guests reconnect by themselves (roughly 1 to 4 s without new video). Dropping
    /// the [`Pending`] before it finishes does not undo a change that already took effect.
    pub fn set_network_async(
        &self,
        network: NetworkMode,
        relay: RelayChoice,
    ) -> Result<Pending<NetworkChange>> {
        let session = Arc::clone(&self.session);
        spawn_pending(async move { session.set_network(network, relay).await })
    }

    /// The 8-digit room code's current state. A [`HostUiEvent::Code`] is sent on each change.
    pub fn code_status(&self) -> CodeStatus {
        self.code.status()
    }

    /// The shared file's name, size, duration and fingerprint.
    pub fn file_meta(&self) -> &FileMeta {
        self.session.file_meta()
    }

    /// Event queue. Drain it with `try_recv` when woken.
    pub fn events(&self) -> &Receiver<HostUiEvent> {
        &self.events
    }

    /// Convenience for `events().try_recv().ok()`.
    pub fn try_recv(&self) -> Option<HostUiEvent> {
        self.events.try_recv().ok()
    }

    /// A channel that receives `()` whenever new events are queued (coalesced).
    pub fn wake(&self) -> async_channel::Receiver<()> {
        self.wake.clone()
    }

    /// Guests currently connected.
    pub fn guests(&self) -> Vec<PeerId> {
        let roster = self.guests.lock().unwrap_or_else(PoisonError::into_inner);
        roster.iter().copied().collect()
    }

    /// The route to one connected guest: direct, or through which relay.
    pub fn path_kind(&self, peer: PeerId) -> crate::PathKind {
        self.session.room().path_of(peer.0)
    }

    fn answer(&self, peer: PeerId, allow: bool) -> bool {
        let answer = self
            .pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&peer);
        answer.is_some_and(|answer| answer.send(allow).is_ok())
    }

    /// Admit a guest whose request is pending. False if there was no pending request.
    pub fn approve(&self, peer: PeerId) -> bool {
        self.answer(peer, true)
    }

    /// Reject a pending request. False if there was no pending request.
    pub fn deny(&self, peer: PeerId) -> bool {
        self.answer(peer, false)
    }

    /// Publish the host player's state, stamped with the current host clock.
    /// Call on every play/pause/seek/rate change and about once per second while playing.
    pub fn broadcast_sync(&self, state: PlaybackState, pos_us: Micros, rate: f64) -> Result<Sync> {
        self.session
            .broadcast_sync(state, pos_us, rate, local_time_us())
    }

    /// Let guests play, pause and seek (off by default). Mirrored to every guest at once; turning
    /// it off also drops requests already in flight.
    pub fn set_anyone_controls(&self, allow: bool) -> Result<()> {
        self.session
            .room()
            .set_anyone_controls(allow)
            .map_err(|_| Error::Closed)
    }

    /// Whether guests may currently control playback.
    pub fn anyone_controls(&self) -> bool {
        self.session.room().anyone_controls()
    }

    /// Send a chat message to all guests.
    pub fn send_chat(&self, text: impl Into<String>) -> Result<()> {
        self.session.send_social(SocialMessage::Chat(text.into()))
    }

    /// Send an emoji reaction to all guests.
    pub fn send_reaction(&self, emoji: impl Into<String>) -> Result<()> {
        self.session
            .send_social(SocialMessage::Reaction(emoji.into()))
    }

    /// Average bitrate of the shared file in bits per second.
    pub fn media_bitrate_bps(&self) -> Option<u64> {
        let meta = self.file_meta();
        bandwidth::media_bitrate_bps(meta.size, meta.duration_us)
    }

    /// Warn when the host's upload speed (bits per second, from a speed test or the
    /// user's setting) is below the media bitrate times 1.2.
    pub fn bandwidth_warning(&self, upload_bps: u64) -> Option<BandwidthWarning> {
        let meta = self.file_meta();
        bandwidth::check(upload_bps, meta.size, meta.duration_us)
    }

    /// End the session and disconnect all guests.
    pub fn stop(self) {
        drop(self);
    }
}

/// Where a guest's connection stands (see [`TogetherService::with_auto_reconnect`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkState {
    /// Connected to the host.
    Connected,
    /// The connection dropped; this is attempt `attempt` (1-based) to rejoin. Playback keeps using
    /// what is already buffered. `since` is when the connection was lost.
    Reconnecting {
        /// How many dials have been tried so far.
        attempt: u32,
        /// When the connection was lost.
        since: Instant,
    },
    /// Gave up, was removed, or the room ended. [`GuestUiEvent::Disconnected`] was sent.
    Lost,
}

/// Everything a guest needs to dial the same room again with the same identity.
struct ReconnectPlan {
    ticket: String,
    options: GuestOptions,
    profile: Profile,
}

/// How long a guest keeps trying to get back in before it reports the room as lost.
const RECONNECT_BUDGET: Duration = Duration::from_secs(90);
/// One dial (connect plus the host's approval) may take this long.
const RECONNECT_ATTEMPT: Duration = Duration::from_secs(20);
/// A host that predates seat takeover answers a too-early redial with "declined" until it notices
/// the old connection died (about 30 s); such answers are retried for this long. After that a
/// refusal is a decision.
const REDIAL_DECLINED_GRACE: Duration = Duration::from_secs(45);

/// Wait before dial number `attempt` (0-based). A host that announced where it moved is dialled at
/// once; otherwise 0.5, 1, 2, 4, then 8 s with up to 250 ms of jitter so a room whose host just
/// recovered does not get all its guests in the same instant.
fn redial_delay(attempt: u32, announced: bool, jitter_ms: u64) -> Duration {
    if attempt == 0 && announced {
        return Duration::ZERO;
    }
    let base = 500u64 << attempt.min(4);
    Duration::from_millis(base.min(8_000) + jitter_ms % 250)
}

struct GuestShared {
    /// Always `Some` until [`GuestHandle::leave`] takes it.
    session: Mutex<Option<GuestSession>>,
    file_meta: FileMeta,
    reconnect_key: SecretKey,
    sync: Mutex<watch::Receiver<Option<Sync>>>,
    reader: Mutex<Option<RemoteFile>>,
    state: Mutex<LinkState>,
    epoch: AtomicU64,
    leaving: AtomicBool,
}

impl GuestShared {
    fn session(&self) -> std::sync::MutexGuard<'_, Option<GuestSession>> {
        self.session.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn set_state(&self, next: LinkState) {
        *self.state.lock().unwrap_or_else(PoisonError::into_inner) = next;
    }
}

/// A joined session. Dropping it (or [`Self::leave`]) disconnects and aborts reads.
pub struct GuestHandle {
    shared: Arc<GuestShared>,
    events: Receiver<GuestUiEvent>,
    wake: async_channel::Receiver<()>,
    _forwarder: AbortOnDrop,
}

impl fmt::Debug for GuestHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GuestHandle")
            .field("mode", &self.mode())
            .field("file", &self.shared.file_meta.name)
            .field("link", &self.link_state())
            .finish_non_exhaustive()
    }
}

impl GuestHandle {
    /// Run `f` on the current session. The session is replaced when a reconnect succeeds, so
    /// anything derived from it (readers, rooms, receivers) must be fetched again afterwards.
    fn with<R>(&self, f: impl FnOnce(&GuestSession) -> R) -> R {
        let guard = self.shared.session();
        f(guard.as_ref().expect("a joined guest has a session"))
    }

    /// Adaptive movie streaming controls for v2 streaming guests.
    pub fn movie(&self) -> Option<crate::rt::movie::GuestMovie> {
        self.with(GuestSession::movie)
    }

    /// Obtain a new range reader when the viewer switches back to Original.
    pub fn fresh_original(&self) -> Option<RemoteFile> {
        self.with(GuestSession::fresh_original)
    }

    /// The live room's roster, viewer controls, and media transport.
    pub fn room(&self) -> crate::rt::Room {
        self.with(GuestSession::room)
    }

    /// Explanation shown when the host only supports protocol 1.
    pub fn legacy_notice(&self) -> Option<&'static str> {
        self.with(GuestSession::legacy_notice)
    }

    /// Structured reason for a host-initiated closure, if provided.
    pub fn closed_reason(&self) -> Option<crate::protocol::ClosedReason> {
        self.with(GuestSession::closed_reason)
    }

    /// Session-only endpoint key needed to rejoin a locked room after a disconnect. Constant for
    /// the life of the handle, also across automatic reconnects.
    pub fn reconnect_key(&self) -> SecretKey {
        self.shared.reconnect_key.clone()
    }

    /// Receive v2 chat and reactions with the authenticated room-local author. After a
    /// reconnect (see [`Self::reconnect_epoch`]) subscribe again.
    pub fn subscribe_authored_social(&self) -> broadcast::Receiver<AuthoredSocial> {
        self.with(GuestSession::subscribe_authored_social)
    }

    /// Estimate the host clock for local capture timestamps.
    pub fn host_time_us(&self) -> Micros {
        self.with(GuestSession::host_time_us)
    }

    /// Change how far ahead of the playhead this guest fetches, effective immediately.
    /// `PrefetchConfig::default()` fetches the whole movie; persist the value in the app config.
    pub fn set_prefetch(&self, config: crate::prefetch::PrefetchConfig) {
        self.with(|s| s.set_prefetch(config));
    }

    /// The limit in force, whether the host serves far-ahead data and whether the disk guard
    /// has bounded fetching. `None` for guests that play their own copy.
    pub fn prefetch_status(&self) -> Option<crate::guest::PrefetchStatus> {
        self.with(GuestSession::prefetch_status)
    }

    /// Movie time already held locally as sorted, merged `(start_us, end_us)` pairs for the
    /// seek bar. Cheap enough to call every frame.
    pub fn buffered_ranges(&self) -> Vec<(Micros, Micros)> {
        self.with(GuestSession::buffered_ranges)
    }

    /// Set buffered playback time so range requests can signal low-buffer urgency.
    pub fn set_playback_buffer(&self, buffer: Option<std::time::Duration>) {
        self.with(|s| s.set_playback_buffer(buffer));
    }

    /// Whether the connection is up, being re-established, or gone.
    pub fn link_state(&self) -> LinkState {
        *self
            .shared
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Counts successful automatic reconnects (0 until the first). When it changes, everything
    /// obtained from the previous connection is dead: take the new media reader with
    /// [`Self::take_remote_reader`], and re-read [`Self::room`], [`Self::movie`] and
    /// [`Self::subscribe_authored_social`]. Data already downloaded is kept on disk and served
    /// from the new reader without being fetched again.
    pub fn reconnect_epoch(&self) -> u64 {
        self.shared.epoch.load(Ordering::Acquire)
    }

    fn start(mut session: GuestSession, plan: Option<ReconnectPlan>) -> Result<Self> {
        let (bus, events, wake) = Bus::new();
        let social = session.take_social_feed();
        let shared = Arc::new(GuestShared {
            file_meta: session.file_meta().clone(),
            reconnect_key: session.reconnect_key(),
            sync: Mutex::new(session.subscribe_sync()),
            reader: Mutex::new(session.take_remote_file()),
            session: Mutex::new(None),
            state: Mutex::new(LinkState::Connected),
            epoch: AtomicU64::new(0),
            leaving: AtomicBool::new(false),
        });
        *shared.session() = Some(session);
        let forwarder = tokio_spawn(run_guest(Arc::clone(&shared), bus, plan, social))?;
        Ok(Self {
            shared,
            events,
            wake,
            _forwarder: AbortOnDrop(forwarder.abort_handle()),
        })
    }

    /// Streaming from the host, or playing a local identical copy (sync only).
    pub fn mode(&self) -> JoinMode {
        self.with(GuestSession::mode)
    }

    /// The host's file description.
    pub fn file_meta(&self) -> &FileMeta {
        &self.shared.file_meta
    }

    /// Take the blocking remote reader (stream mode, once per connection). Pass it to
    /// `kinora_media::open_source_reader(Box::new(reader), Some(&meta.name), Some(meta.size))`.
    /// It is `Read + Seek + Send`; fetched data lives in a private on-disk cache. After a
    /// reconnect ([`Self::reconnect_epoch`]) a new reader is available here.
    pub fn take_remote_reader(&self) -> Option<RemoteFile> {
        self.shared
            .reader
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }

    /// Abort blocked reads (wire this to FFmpeg's interrupt or call it when closing).
    pub fn read_canceller(&self) -> Option<ReadCanceller> {
        self.with(GuestSession::read_canceller)
    }

    /// Event queue. Drain it with `try_recv` when woken.
    pub fn events(&self) -> &Receiver<GuestUiEvent> {
        &self.events
    }

    /// Convenience for `events().try_recv().ok()`.
    pub fn try_recv(&self) -> Option<GuestUiEvent> {
        self.events.try_recv().ok()
    }

    /// A channel that receives `()` whenever new events are queued (coalesced). Also signalled
    /// when [`Self::link_state`] changes.
    pub fn wake(&self) -> async_channel::Receiver<()> {
        self.wake.clone()
    }

    /// The most recent host state, if any has arrived.
    pub fn latest_sync(&self) -> Option<Sync> {
        *self
            .shared
            .sync
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .borrow()
    }

    /// Where the host's playhead is now (extrapolated), once a state update has arrived.
    pub fn host_position_us(&self) -> Option<Micros> {
        let host = self.latest_sync()?;
        Some(SyncController::host_position(
            host,
            local_time_us(),
            self.with(|s| s.clock_estimate().offset_us),
        ))
    }

    /// Compare the local player with the extrapolated host position and return the
    /// corrections to apply, in order (empty when in sync). Call a few times per
    /// second and after each [`GuestUiEvent::Sync`].
    pub fn sync_actions(&self, local: LocalPlayback) -> Vec<SyncAction> {
        let Some(host) = self.latest_sync() else {
            return Vec::new();
        };
        SyncController::evaluate(
            local,
            host,
            local_time_us(),
            self.with(|s| s.clock_estimate().offset_us),
        )
    }

    /// The route to the host: direct, or through which relay.
    pub fn path_kind(&self) -> crate::PathKind {
        crate::path::path_kind(&self.with(GuestSession::connection))
    }

    /// Route (direct/relay), RTT, buffered bytes and throughput.
    pub fn quality(&self) -> ConnectionQuality {
        self.with(GuestSession::quality)
    }

    /// Warn when measured download throughput is under the media bitrate times 1.2.
    /// Approximate; stays `None` until some data has been fetched.
    pub fn bandwidth_warning(&self) -> Option<BandwidthWarning> {
        let quality = self.quality();
        if self.mode() != JoinMode::Stream || quality.download_bps == 0 {
            return None;
        }
        let meta = self.file_meta();
        bandwidth::check(quality.download_bps, meta.size, meta.duration_us)
    }

    /// True while the host lets guests control playback. Always false for hosts that predate the
    /// feature, so [`Self::request_playback`] is never sent to them.
    pub fn can_control(&self) -> bool {
        self.room().anyone_controls()
    }

    /// Ask the host to play, pause or seek. The host applies it and the normal sync follows.
    /// Fails (sending nothing) unless [`Self::can_control`].
    pub fn request_playback(&self, action: PlaybackAction) -> Result<()> {
        self.room()
            .request_playback(action)
            .map_err(|error| match error {
                kinora_core::rt::RtError::Closed => Error::Closed,
                _ => Error::Configuration("the host controls playback"),
            })
    }

    /// Send a chat message.
    pub fn send_chat(&self, text: impl Into<String>) -> Result<()> {
        let text = text.into();
        self.with(|s| s.send_social(SocialMessage::Chat(text)))
    }

    /// Send an emoji reaction.
    pub fn send_reaction(&self, emoji: impl Into<String>) -> Result<()> {
        let emoji = emoji.into();
        self.with(|s| s.send_social(SocialMessage::Reaction(emoji)))
    }

    /// Say goodbye and disconnect. Blocks briefly; call from a worker thread.
    pub fn leave(self) -> Result<()> {
        self.shared.leaving.store(true, Ordering::Release);
        if let Some(canceller) = self.read_canceller() {
            canceller.cancel();
        }
        let session = self.shared.session().take();
        self.shared.set_state(LinkState::Lost);
        match session {
            Some(session) => runtime::block_on(async move { session.leave().await }),
            None => Ok(()),
        }
    }
}

/// Forward a guest's events and, when a plan exists, rejoin after a dropped connection.
async fn run_guest(
    shared: Arc<GuestShared>,
    bus: Bus<GuestUiEvent>,
    plan: Option<ReconnectPlan>,
    mut first_social: Option<broadcast::Receiver<SocialMessage>>,
) {
    let mut ticket = plan.as_ref().map(|plan| plan.ticket.clone());
    loop {
        let (mut sync_feed, mut social, connection, mut noted) = {
            let guard = shared.session();
            let Some(session) = guard.as_ref() else { break };
            (
                session.subscribe_sync(),
                first_social
                    .take()
                    .unwrap_or_else(|| session.subscribe_social()),
                session.connection(),
                session.close_noted(),
            )
        };
        loop {
            tokio::select! {
                changed = sync_feed.changed() => {
                    if changed.is_err() { break }
                    let latest = *sync_feed.borrow_and_update();
                    if let Some(latest) = latest { bus.send(GuestUiEvent::Sync(latest)) }
                }
                message = social.recv() => match message {
                    Ok(SocialMessage::Chat(text)) => bus.send(GuestUiEvent::Chat(text)),
                    Ok(SocialMessage::Reaction(text)) => bus.send(GuestUiEvent::Reaction(text)),
                    Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => break,
                },
                _ = connection.closed() => break,
            }
        }
        // The connection ended; wait for the close code (a host move carries its new ticket).
        let _ = tokio::time::timeout(Duration::from_secs(1), noted.wait_for(|done| *done)).await;
        // Rejoin only when we may: reconnecting is on, the user did not
        // leave, and the host did not end or remove us.
        let (Some(plan), false) = (&plan, shared.leaving.load(Ordering::Acquire)) else {
            break;
        };
        let announced = {
            let guard = shared.session();
            let Some(session) = guard.as_ref() else { break };
            if session.closed_reason().is_some() {
                break;
            }
            if let Some(newest) = session.host_ticket() {
                ticket = Some(newest);
            }
            ticket.as_deref().is_some_and(|t| t != plan.ticket)
        };
        let Some((next, feed)) = rejoin(
            &shared,
            &bus,
            plan,
            ticket.clone().unwrap_or_default(),
            announced,
        )
        .await
        else {
            break;
        };
        ticket = Some(next);
        first_social = feed;
    }
    shared.set_state(LinkState::Lost);
    bus.send(GuestUiEvent::Disconnected);
}

/// Dial the host again until it works, the host says no, or the budget runs out. On success the
/// new session replaces the old one and the ticket that worked is returned.
async fn rejoin(
    shared: &Arc<GuestShared>,
    bus: &Bus<GuestUiEvent>,
    plan: &ReconnectPlan,
    ticket: String,
    announced: bool,
) -> Option<(String, Option<broadcast::Receiver<SocialMessage>>)> {
    let lost_at = Instant::now();
    if let Some(session) = shared.session().as_mut() {
        session.hand_off_cache();
    }
    let mut attempt = 0u32;
    loop {
        let elapsed = lost_at.elapsed();
        if elapsed >= RECONNECT_BUDGET || shared.leaving.load(Ordering::Acquire) {
            return None;
        }
        shared.set_state(LinkState::Reconnecting {
            attempt: attempt + 1,
            since: lost_at,
        });
        bus.poke();
        let jitter_ms = (local_time_us().unsigned_abs() / 1000) % 250;
        tokio::time::sleep(redial_delay(attempt, announced, jitter_ms)).await;
        attempt += 1;
        let remaining = RECONNECT_BUDGET.saturating_sub(lost_at.elapsed());
        let dial = GuestSession::connect_with_profile(
            &ticket,
            plan.options,
            plan.profile.clone(),
            Some(shared.reconnect_key.clone()),
        );
        let outcome = tokio::time::timeout(RECONNECT_ATTEMPT.min(remaining), dial).await;
        match outcome {
            Ok(Ok(mut fresh)) => {
                if shared.leaving.load(Ordering::Acquire) {
                    return None;
                }
                let feed = fresh.take_social_feed();
                let reader = fresh.take_remote_file();
                let sync = fresh.subscribe_sync();
                let latest = *sync.borrow();
                // A pushed ticket on the new connection is the newest; remember what worked.
                *shared.reader.lock().unwrap_or_else(PoisonError::into_inner) = reader;
                *shared.sync.lock().unwrap_or_else(PoisonError::into_inner) = sync;
                *shared.session() = Some(fresh);
                shared.epoch.fetch_add(1, Ordering::AcqRel);
                shared.set_state(LinkState::Connected);
                if let Some(latest) = latest {
                    bus.send(GuestUiEvent::Sync(latest));
                } else {
                    bus.poke();
                }
                return Some((ticket, feed));
            }
            Ok(Err(error)) => {
                tracing::debug!(%error, attempt, "Together guest redial failed");
                let final_no = match &error {
                    Error::JoinRefused(_) | Error::Closed | Error::InvalidTicket => true,
                    // An old host answers "declined" while it still holds the dead seat.
                    Error::JoinRejected => lost_at.elapsed() > REDIAL_DECLINED_GRACE,
                    _ => false,
                };
                if final_no {
                    return None;
                }
            }
            Err(_) => tracing::debug!(attempt, "Together guest redial timed out"),
        }
    }
}

fn tokio_spawn<T: Send + 'static>(
    work: impl Future<Output = T> + Send + 'static,
) -> Result<JoinHandle<T>> {
    Ok(runtime::runtime()?.spawn(work))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redial_backs_off_to_a_cap_and_starts_at_once_after_an_announced_move() {
        let ms = |attempt, announced| redial_delay(attempt, announced, 0).as_millis();
        assert_eq!(ms(0, true), 0);
        assert_eq!(ms(0, false), 500);
        let steps: Vec<_> = (0..8).map(|a| ms(a, false)).collect();
        assert_eq!(steps, [500, 1000, 2000, 4000, 8000, 8000, 8000, 8000]);
        // Later attempts never wait for the announcement.
        assert_eq!(ms(1, true), 1000);
        // Jitter stays under 250 ms so retries do not synchronise.
        for jitter in [0, 100, 249, 250, 10_000] {
            let delay = redial_delay(2, false, jitter).as_millis();
            assert!((2000..2250).contains(&delay), "{delay}");
        }
        // Everything fits the host's 60 s rejoin window many times over.
        let total: u128 = (0..20).map(|a| ms(a, false)).sum();
        assert!(total > RECONNECT_BUDGET.as_millis());
    }
}
