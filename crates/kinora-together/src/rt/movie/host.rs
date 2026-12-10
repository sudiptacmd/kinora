use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

use bytes::Bytes;
use iroh::endpoint::{Connection, RecvStream, SendStream};
use kinora_core::rt::consts::MAX_CONCURRENT_TRANSCODE_TIERS;
use kinora_core::rt::movie::{
    MAX_MOVIE_CHUNK, MOVIE_GOP_US, MovieChunk, MovieEncode, MovieEncoder, MovieTracks,
};
use kinora_core::rt::{ParticipantId, Tier};
use kinora_core::{Micros, PlaybackState, SubtitleEvent, SubtitlePayload};
use tokio::sync::{Mutex as AsyncMutex, Notify, RwLock, Semaphore, broadcast, watch};
use tokio::time::{Instant, sleep_until};

use super::{
    MAX_MOVIE_INIT, MAX_REQUEST_LEAD_US, MAX_TIME, MOVIE_CHUNK_TAG, MovieCatalog, MovieEnd,
    MovieRequest, MovieStart, MovieSubtitle, abr,
};
use crate::path::path_kind;
use crate::protocol::{Dialect, Message, ProtocolError, Sync};
use crate::rt::{Room, qos};
use crate::session::{IO_TIMEOUT, RANGE_TIMEOUT, within, write_control};
use crate::tuning::NetTuning;
use crate::{Error, Result, local_time_us};

/// Retain the playhead's fragment, four behind it and one being encoded ahead of the
/// prefetch window. A faster peer can fill the window while a slower peer still needs earlier data.
const KEEP_AROUND_PREFETCH: usize = 6;
const MAX_STREAMS: usize = 2;

type Viewers = HashMap<ParticipantId, Tier>;
/// A shared encode session, or one private to a viewer that asked for far-ahead data: the shared
/// ring would otherwise roll past slower viewers of the same tier.
type SessionKey = (Tier, Option<ParticipantId>);

/// Host's movie ladder. Install a probed backend once for a shared file.
#[derive(Clone)]
pub struct HostMovie(Arc<Inner>);

impl std::fmt::Debug for HostMovie {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostMovie")
            .field("catalog", &*self.0.catalog.borrow())
            .finish_non_exhaustive()
    }
}

struct Inner {
    path: PathBuf,
    state: Mutex<State>,
    catalog: watch::Sender<Option<MovieCatalog>>,
    subtitles: broadcast::Sender<MovieSubtitle>,
    playback_changed: watch::Sender<()>,
    viewers: watch::Sender<Viewers>,
    /// How far ahead each viewer that sent a `PrefetchLead` wants data (seconds; `None` = to the
    /// end of the movie).
    leads: Mutex<HashMap<ParticipantId, Option<u32>>>,
    /// Viewers that announced prefetch support and have not sent their lead yet.
    awaiting_lead: Mutex<std::collections::HashSet<ParticipantId>>,
    /// Prefetch depth and the send cap; the cap and opening burst can change while hosting.
    tuning: Mutex<NetTuning>,
    #[cfg(test)]
    test_rate: std::sync::atomic::AtomicU64,
}

#[derive(Default)]
struct State {
    backend: Option<Arc<dyn MovieEncoder>>,
    catalog: Option<MovieCatalog>,
    sync: Option<Sync>,
    last_seek: Micros,
    tracks: MovieTracks,
    tiers: HashMap<SessionKey, (Arc<Session>, usize)>,
    users: HashMap<ParticipantId, Vec<Tier>>,
    stopped: bool,
    limit: usize,
    slots: Option<Arc<Semaphore>>,
}

impl HostMovie {
    pub(crate) fn new(path: PathBuf, tuning: NetTuning) -> Self {
        Self(Arc::new(Inner {
            path,
            state: Mutex::default(),
            catalog: watch::channel(None).0,
            subtitles: broadcast::channel(64).0,
            playback_changed: watch::channel(()).0,
            viewers: watch::channel(HashMap::new()).0,
            leads: Mutex::default(),
            awaiting_lead: Mutex::default(),
            tuning: Mutex::new(tuning),
            #[cfg(test)]
            test_rate: std::sync::atomic::AtomicU64::new(0),
        }))
    }

    /// Pace this room's movie bytes (ranges and tiers) like a link of `bps` bits per second.
    #[cfg(all(test, feature = "ffmpeg-tests"))]
    pub(crate) fn set_test_rate(&self, bps: u64) {
        self.0.test_rate.store(bps, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub(crate) fn paced_rate(&self, default: u64) -> u64 {
        match self.0.test_rate.load(Ordering::Relaxed) {
            0 => default,
            throttled => throttled,
        }
    }

    fn tuning(&self) -> NetTuning {
        *self
            .0
            .tuning
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    /// Change the send cap and opening burst of a running host. Streams already open pick the
    /// new values with their next fragment. Prefetch depth stays as it was when the session
    /// started: the encoder keeps that many fragments per tier.
    pub fn set_send_cap(&self, tuning: NetTuning) {
        let tuning = tuning.clamped();
        let mut current = self
            .0
            .tuning
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        current.send_cap = tuning.send_cap;
        current.opening_burst_mbps = tuning.opening_burst_mbps;
    }

    /// Wire need of the lowest tier on offer: a send cap never starves below it.
    fn floor_bps(&self) -> u64 {
        self.state()
            .catalog
            .as_ref()
            .and_then(|catalog| {
                catalog
                    .tiers
                    .iter()
                    .filter_map(|tier| tier.bitrate_bps.as_ref().ok().copied())
                    .min()
            })
            .map_or(0, qos::movie_wire_bps)
    }

    /// The local path selected by the host. Pass it to the media backend's probe.
    pub fn source(&self) -> &std::path::Path {
        &self.0.path
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    /// Enable quality switching after a blocking probe on the host. Call this once per room.
    pub fn install(&self, backend: Arc<dyn MovieEncoder>) -> Result<()> {
        self.install_with_limit(backend, MAX_CONCURRENT_TRANSCODE_TIERS)
    }

    /// Install a backend with a lower limit on concurrent encoding sessions.
    pub fn install_with_limit(&self, backend: Arc<dyn MovieEncoder>, limit: usize) -> Result<()> {
        if !(1..=MAX_CONCURRENT_TRANSCODE_TIERS).contains(&limit) {
            return Err(Error::Configuration("invalid concurrent movie tier limit"));
        }
        let mut state = self.state();
        if state.stopped {
            return Err(Error::Closed);
        }
        if state.backend.is_some() {
            return Err(Error::Configuration("movie encoder already configured"));
        }
        let cap = backend.capabilities();
        let catalog = MovieCatalog {
            epoch: 1,
            origin_us: state
                .sync
                .map_or(state.last_seek, |sync| position(Some(sync)))
                .clamp(0, MAX_TIME),
            source_height: cap.source_height,
            tiers: cap.tiers.clone(),
            failed: false,
        };
        catalog.validate()?;
        state.backend = Some(backend);
        state.limit = limit;
        state.slots = Some(Arc::new(Semaphore::new(limit)));
        state.catalog = Some(catalog.clone());
        self.0.catalog.send_replace(Some(catalog));
        Ok(())
    }

    /// Call on host seeks and selected track changes. All tier readers see the new epoch.
    /// Pass the same position to the ordinary playback sync broadcast.
    pub fn restart(&self, position_us: Micros, tracks: MovieTracks) -> Result<()> {
        if !(0..=MAX_TIME).contains(&position_us) {
            return Err(Error::Configuration("movie seek timestamp out of bounds"));
        }
        let mut state = self.state();
        if state.stopped {
            return Err(Error::Closed);
        }
        state.tracks = tracks;
        state.last_seek = position_us;
        if let Some(sync) = &mut state.sync {
            sync.pos_us = position_us;
            sync.host_time_us = local_time_us();
        }
        if let Some(mut catalog) = state.catalog.clone() {
            catalog.epoch = catalog
                .epoch
                .checked_add(1)
                .ok_or(Error::Configuration("movie epoch exhausted"))?;
            catalog.origin_us = position_us;
            self.replace_epoch(&mut state, catalog);
        }
        self.0.playback_changed.send_replace(());
        Ok(())
    }

    /// Forward an embedded or external text subtitle on the shared timeline.
    pub fn subtitle(&self, cue: &SubtitleEvent) -> Result<()> {
        let SubtitlePayload::Text(text, is_ass) = &cue.payload else {
            return Ok(());
        };
        let epoch = self.state().catalog.as_ref().map(|catalog| catalog.epoch);
        if let Some(epoch) = epoch {
            let message = MovieSubtitle {
                epoch,
                start_us: cue.start,
                end_us: cue.end,
                text: text.clone(),
                is_ass: *is_ass,
            };
            message.validate()?;
            let _ = self.0.subtitles.send(message);
        }
        Ok(())
    }

    /// Observe quality badges for viewers that have reported a completed switch.
    pub fn subscribe_viewer_tiers(&self) -> watch::Receiver<HashMap<ParticipantId, Tier>> {
        self.0.viewers.subscribe()
    }

    pub(crate) fn subscribe(&self) -> watch::Receiver<Option<MovieCatalog>> {
        self.0.catalog.subscribe()
    }

    pub(crate) fn subtitles(&self) -> broadcast::Receiver<MovieSubtitle> {
        self.0.subtitles.subscribe()
    }

    pub(crate) fn sync(&self, message: Sync) {
        let mut state = self.state();
        if state.sync.is_none_or(|prior| message.seq > prior.seq) {
            state.sync = Some(message);
            self.0.playback_changed.send_replace(());
        }
    }

    async fn wait_for_lead(&self, start_us: Micros, origin_us: Micros, prefetch_us: Micros) {
        let mut playback = self.0.playback_changed.subscribe();
        loop {
            let sync = self.state().sync;
            let ahead = start_us - position(sync).max(origin_us) - prefetch_us;
            if ahead <= 0 {
                return;
            }
            if let Some(sync) = sync.filter(|sync| sync.state == PlaybackState::Playing) {
                let delay = Duration::from_secs_f64(ahead as f64 / (1_000_000.0 * sync.rate));
                tokio::select! {
                    _ = playback.changed() => {}
                    _ = tokio::time::sleep(delay) => {}
                }
            } else if playback.changed().await.is_err() {
                return;
            }
        }
    }

    fn replace_epoch(&self, state: &mut State, catalog: MovieCatalog) {
        for (session, _) in state.tiers.drain().map(|(_, value)| value) {
            session.stop();
        }
        state.catalog = Some(catalog.clone());
        self.0.catalog.send_replace(Some(catalog));
    }

    pub(crate) fn stop(&self) {
        let mut state = self.state();
        state.stopped = true;
        for (session, _) in state.tiers.drain().map(|(_, value)| value) {
            session.stop();
        }
        if let Some(slots) = &state.slots {
            slots.close();
        }
    }

    fn failed(&self, epoch: u64, tier: Tier, failed_session: &Arc<Session>) {
        let mut state = self.state();
        if !state
            .tiers
            .iter()
            .any(|(key, (session, _))| key.0 == tier && Arc::ptr_eq(session, failed_session))
        {
            return;
        }
        let Some(mut catalog) = state
            .catalog
            .clone()
            .filter(|c| c.epoch == epoch && !c.failed)
        else {
            return;
        };
        catalog.failed = true;
        self.replace_epoch(&mut state, catalog);
    }

    /// Record how far ahead a viewer wants data. Takes effect for the viewer's private encode
    /// session (opened after this) and for every fragment it asks for next.
    pub(crate) fn expect_lead(&self, id: ParticipantId) {
        self.0
            .awaiting_lead
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(id);
    }

    /// The viewer's lead message travels on the control stream, the movie stream opens on
    /// another: give the lead a moment to arrive so the right kind of session is chosen.
    async fn lead_ready(&self, id: ParticipantId) {
        let mut changes = self.0.playback_changed.subscribe();
        let waiting = || {
            self.0
                .awaiting_lead
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .contains(&id)
        };
        let _ = tokio::time::timeout(Duration::from_secs(2), async {
            while waiting() {
                if changes.changed().await.is_err() {
                    break;
                }
            }
        })
        .await;
    }

    pub(crate) fn set_lead(&self, id: ParticipantId, lead_secs: Option<u32>) {
        self.0
            .awaiting_lead
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&id);
        self.0
            .leads
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(id, lead_secs);
        self.0.playback_changed.send_replace(());
    }

    fn lead_of(&self, id: ParticipantId) -> Option<Option<u32>> {
        self.0
            .leads
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&id)
            .copied()
    }

    pub(crate) fn remove_viewer(&self, id: ParticipantId) {
        self.0
            .awaiting_lead
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&id);
        self.0
            .leads
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&id);
        self.0
            .viewers
            .send_if_modified(|viewers| viewers.remove(&id).is_some());
    }

    pub(crate) fn playing(&self, id: ParticipantId, tier: Tier, cap: Tier) -> bool {
        let state = self.state();
        if (tier == Tier::Original && original_allowed(&state, cap))
            || (tier <= cap
                && state
                    .users
                    .get(&id)
                    .is_some_and(|tiers| tiers.contains(&tier)))
        {
            self.0
                .viewers
                .send_if_modified(|viewers| viewers.insert(id, tier) != Some(tier));
            return true;
        }
        false
    }

    /// Bitrate of a tier in the catalog; None for the original (the room knows its own).
    pub(crate) fn bitrate_of(&self, tier: Tier) -> Option<u64> {
        self.state().catalog.as_ref().and_then(|c| c.bitrate(tier))
    }

    pub(crate) fn original_allowed(&self, cap: Tier) -> bool {
        original_allowed(&self.state(), cap)
    }

    fn acquire(
        &self,
        id: ParticipantId,
        request: MovieRequest,
        cap: Tier,
    ) -> std::result::Result<Lease, MovieEnd> {
        let mut state = self.state();
        let catalog = state.catalog.as_ref().ok_or(MovieEnd::Unavailable)?;
        if catalog.failed {
            return Err(MovieEnd::EncoderFailed);
        }
        if catalog.epoch != request.epoch || state.stopped {
            return Err(MovieEnd::Restarted);
        }
        if state
            .users
            .get(&id)
            .is_some_and(|users| users.len() >= MAX_STREAMS)
        {
            return Err(MovieEnd::Unavailable);
        }
        let supported = abr::available(catalog, cap);
        let requested = supported
            .iter()
            .copied()
            .find(|&tier| tier <= request.tier)
            .filter(|tier| tier.is_transcoded())
            .or_else(|| {
                supported
                    .iter()
                    .copied()
                    .rev()
                    .find(|tier| tier.is_transcoded())
            })
            .ok_or(MovieEnd::Unavailable)?;
        let tier_open = |state: &State, tier: Tier| state.tiers.keys().any(|key| key.0 == tier);
        let tier = if state.tiers.len() < state.limit || tier_open(&state, requested) {
            requested
        } else {
            let mut existing: Vec<Tier> = state
                .tiers
                .keys()
                .map(|key| key.0)
                .filter(|tier| supported.contains(tier))
                .collect();
            existing.sort();
            existing.dedup();
            requested.nearest(&existing).ok_or(MovieEnd::Unavailable)?
        };
        let origin = catalog.origin_us;
        let at = state
            .sync
            .map_or(origin, |sync| position(Some(sync)))
            .clamp(origin, MAX_TIME);
        let earliest = at.saturating_sub(MOVIE_GOP_US).max(origin);
        let latest = at.saturating_add(MAX_REQUEST_LEAD_US).min(MAX_TIME);
        let requested_start = request.start_us.clamp(earliest, latest);
        let index = (requested_start - origin) / MOVIE_GOP_US;
        let bps = catalog.bitrate(tier).unwrap_or(1_000_000);
        let tracks = state.tracks;
        let backend = state.backend.clone().ok_or(MovieEnd::Unavailable)?;
        let slots = state.slots.clone().ok_or(MovieEnd::Unavailable)?;
        let default_us = qos::prefetch_us(&self.tuning(), bps);
        let deep = self
            .lead_of(id)
            .is_some_and(|lead| lead.is_none_or(|secs| i64::from(secs) * 1_000_000 > default_us));
        let key = if deep
            && (state.tiers.len() < state.limit || state.tiers.contains_key(&(tier, Some(id))))
        {
            (tier, Some(id))
        } else {
            (tier, None)
        };
        let (session, count) = state.tiers.entry(key).or_insert_with(|| {
            let start_us = origin + index * MOVIE_GOP_US;
            let session = Session::new(
                index,
                qos::prefetch_fragments(&self.tuning(), bps) + KEEP_AROUND_PREFETCH,
            );
            session.start(
                self.clone(),
                request.epoch,
                backend,
                slots,
                MovieEncode {
                    tier,
                    start_us,
                    tracks,
                },
            );
            (session, 0)
        });
        let index = index.max(session.first_available());
        *count += 1;
        let session = Arc::clone(session);
        state.users.entry(id).or_default().push(tier);
        Ok(Lease {
            host: self.clone(),
            id,
            private: key.1.is_some(),
            session,
            index,
            bps,
            start: MovieStart {
                epoch: request.epoch,
                tier,
                start_us: origin + index * MOVIE_GOP_US,
            },
        })
    }
}

fn original_allowed(state: &State, cap: Tier) -> bool {
    state
        .catalog
        .as_ref()
        .is_none_or(|catalog| abr::available(catalog, cap).contains(&Tier::Original))
}

fn position(sync: Option<Sync>) -> Micros {
    sync.map_or(0, |sync| {
        if sync.state == PlaybackState::Playing {
            sync.pos_us.saturating_add(
                (local_time_us().saturating_sub(sync.host_time_us).max(0) as f64 * sync.rate)
                    as Micros,
            )
        } else {
            sync.pos_us
        }
    })
}

struct Lease {
    host: HostMovie,
    id: ParticipantId,
    /// Whether this viewer has its own encode session and may be sent far ahead of the playhead.
    private: bool,
    start: MovieStart,
    session: Arc<Session>,
    index: i64,
    bps: u64,
}

impl Drop for Lease {
    fn drop(&mut self) {
        let mut state = self.host.state();
        let tier = self.start.tier;
        if let Some(users) = state.users.get_mut(&self.id) {
            if let Some(index) = users.iter().position(|&t| t == tier) {
                users.swap_remove(index);
            }
            if users.is_empty() {
                state.users.remove(&self.id);
            }
        }
        let key = (tier, self.private.then_some(self.id));
        if let Some((session, count)) = state.tiers.get_mut(&key)
            && Arc::ptr_eq(session, &self.session)
        {
            *count -= 1;
            if *count == 0 {
                session.stop();
                state.tiers.remove(&key);
            }
        }
    }
}

struct Encoded {
    init: Bytes,
    fragments: VecDeque<Bytes>,
    first: i64,
    wanted: i64,
    end: Option<MovieEnd>,
}

struct Session {
    encoded: Mutex<Encoded>,
    keep_fragments: usize,
    demand: Condvar,
    update: watch::Sender<()>,
    stop: AtomicBool,
}

impl Session {
    fn new(first: i64, keep_fragments: usize) -> Arc<Self> {
        Arc::new(Self {
            encoded: Mutex::new(Encoded {
                init: Bytes::new(),
                fragments: VecDeque::new(),
                first,
                wanted: first,
                end: None,
            }),
            keep_fragments,
            demand: Condvar::new(),
            update: watch::channel(()).0,
            stop: AtomicBool::new(false),
        })
    }

    fn encoded(&self) -> MutexGuard<'_, Encoded> {
        self.encoded
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    fn first_available(&self) -> i64 {
        self.encoded().first
    }

    fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        self.encoded().end.get_or_insert(MovieEnd::Restarted);
        self.demand.notify_all();
        self.update.send_replace(());
    }

    fn start(
        self: &Arc<Self>,
        host: HostMovie,
        epoch: u64,
        backend: Arc<dyn MovieEncoder>,
        slots: Arc<Semaphore>,
        request: MovieEncode,
    ) {
        let session = Arc::clone(self);
        tokio::spawn(async move {
            let mut changes = session.update.subscribe();
            let permit = tokio::select! {
                biased;
                _ = changes.wait_for(|_| session.stop.load(Ordering::Relaxed)) => return,
                permit = slots.acquire_owned() => match permit {
                    Ok(permit) => permit,
                    Err(_) => return,
                },
            };
            if session.stop.load(Ordering::Relaxed) {
                return;
            }
            let worker = Arc::clone(&session);
            let path = host.0.path.clone();
            let result = tokio::task::spawn_blocking(move || {
                let _permit = permit;
                let mut malformed = false;
                let mut initialized = false;
                let result = backend.encode(&path, request, &worker.stop, &mut |chunk| {
                    malformed = match &chunk {
                        MovieChunk::Init(bytes) => {
                            initialized || !(1..=MAX_MOVIE_INIT).contains(&bytes.len())
                        }
                        MovieChunk::Fragment(bytes) => {
                            !initialized || !(1..=MAX_MOVIE_CHUNK).contains(&bytes.len())
                        }
                    };
                    if malformed {
                        return false;
                    }
                    initialized = true;
                    worker.publish(chunk)
                });
                if malformed {
                    Err("Movie encoder produced an invalid fragment".into())
                } else {
                    result
                }
            })
            .await;
            if !session.stop.load(Ordering::Relaxed) {
                let end = match result {
                    Ok(Ok(())) => MovieEnd::Eof,
                    error => {
                        tracing::warn!(?error, ?request.tier, "Together movie encoder failed");
                        host.failed(epoch, request.tier, &session);
                        MovieEnd::EncoderFailed
                    }
                };
                session.encoded().end = Some(end);
                session.update.send_replace(());
            }
        });
    }

    fn publish(&self, chunk: MovieChunk) -> bool {
        let mut state = self.encoded();
        match chunk {
            MovieChunk::Init(init) => state.init = init,
            MovieChunk::Fragment(fragment) => {
                let index = state.first + state.fragments.len() as i64;
                if state.fragments.len() == self.keep_fragments {
                    state.fragments.pop_front();
                    state.first += 1;
                }
                state.fragments.push_back(fragment);
                self.update.send_replace(());
                // Pause the encoder once it has filled the requested lookahead.
                while state.wanted <= index && !self.stop.load(Ordering::Relaxed) {
                    state = self
                        .demand
                        .wait(state)
                        .unwrap_or_else(|error| error.into_inner());
                }
            }
        }
        !self.stop.load(Ordering::Relaxed)
    }

    async fn fragment(
        &self,
        index: i64,
        first: bool,
    ) -> std::result::Result<(Bytes, Bytes), MovieEnd> {
        let mut changed = self.update.subscribe();
        loop {
            {
                let mut state = self.encoded();
                let offset =
                    usize::try_from(index - state.first).map_err(|_| MovieEnd::Restarted)?;
                if state.end.is_none() && state.wanted <= index {
                    // Encode the following fragment while this one crosses the network.
                    state.wanted = index + 1;
                    self.demand.notify_all();
                }
                if let Some(data) = state.fragments.get(offset) {
                    let init = if first {
                        state.init.clone()
                    } else {
                        Bytes::new()
                    };
                    return Ok((init, data.clone()));
                }
                if let Some(end) = state.end {
                    return Err(end);
                }
            }
            changed.changed().await.map_err(|_| MovieEnd::Restarted)?;
        }
    }
}

pub(crate) struct MoviePeer {
    pub host: HostMovie,
    pub room: Room,
    pub id: ParticipantId,
    pub connection: Connection,
    pub pacer: Arc<MoviePacer>,
}

/// Per-viewer pacing shared by range and tier streams. An urgent opening fragment
/// takes precedence over prefetch, which can resume after the switch is ready.
pub(crate) struct MoviePacer {
    bytes: AsyncMutex<qos::Pacer>,
    switch: RwLock<()>,
    /// Fragments that playback is waiting on and that are being written right now. Far-ahead
    /// prefetch holds still until they are out, so it never slows the playhead's own data.
    urgent: AtomicUsize,
    urgent_done: Notify,
    #[cfg(test)]
    test_link: Arc<qos::TestLink>,
}

impl MoviePacer {
    pub(crate) fn new(now: Instant, #[cfg(test)] test_link: Arc<qos::TestLink>) -> Self {
        Self {
            bytes: AsyncMutex::new(qos::Pacer(now)),
            switch: RwLock::new(()),
            urgent: AtomicUsize::new(0),
            urgent_done: Notify::new(),
            #[cfg(test)]
            test_link,
        }
    }

    async fn pace(&self, len: usize, rate: u64) {
        #[cfg(test)]
        if self.test_link.pace(len).await {
            return;
        }
        let ready = self.bytes.lock().await.reserve(Instant::now(), len, rate);
        sleep_until(ready).await;
    }

    /// Like `pace_background`, for fragments that nothing is waiting on: they yield to urgent ones.
    async fn pace_prefetch(&self, len: usize, rate: u64) {
        loop {
            let idle = self.urgent_done.notified();
            tokio::pin!(idle);
            idle.as_mut().enable();
            if self.urgent.load(Ordering::Acquire) == 0 {
                break;
            }
            idle.await;
        }
        self.pace_background(len, rate).await;
    }

    fn urgent_writer(&self) -> UrgentWriter<'_> {
        self.urgent.fetch_add(1, Ordering::AcqRel);
        UrgentWriter(self)
    }

    pub(crate) async fn pace_background(&self, len: usize, rate: u64) {
        let _turn = self.switch.read().await;
        self.pace(len, rate).await;
    }
}

struct UrgentWriter<'a>(&'a MoviePacer);

impl Drop for UrgentWriter<'_> {
    fn drop(&mut self) {
        if self.0.urgent.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.0.urgent_done.notify_waiters();
        }
    }
}

impl MoviePeer {
    /// How this viewer is reached right now and what it reports it can take.
    pub(crate) fn route(&self) -> qos::ViewerRoute {
        qos::ViewerRoute {
            path: path_kind(&self.connection),
            goodput_bps: self.room.viewer_goodput(self.id),
            voice_streams: self.room.viewer_voice_streams(self.id),
        }
    }

    /// `rate` limited by this viewer's send cap (for ranges of the original file).
    pub(crate) fn capped(&self, rate: u64, tier_bps: u64) -> u64 {
        let ceiling = qos::send_ceiling(
            self.host.tuning().send_cap,
            &self.route(),
            tier_bps,
            self.host.floor_bps(),
        );
        qos::fragment_rate(rate, None, ceiling)
    }

    fn cap(&self) -> Tier {
        self.room.movie_cap(self.id)
    }

    fn invalid(&self, start: MovieStart) -> Option<MovieEnd> {
        let catalog = self.host.0.catalog.borrow();
        if catalog.as_ref().is_some_and(|catalog| catalog.failed) {
            Some(MovieEnd::EncoderFailed)
        } else if !self.room.is_active(self.id)
            || start.tier > self.cap()
            || catalog
                .as_ref()
                .is_none_or(|catalog| catalog.epoch != start.epoch)
        {
            Some(MovieEnd::Restarted)
        } else {
            None
        }
    }
}

pub(crate) async fn serve_movie(
    peer: MoviePeer,
    mut send: SendStream,
    mut receive: RecvStream,
    mut request: MovieRequest,
) -> Result<()> {
    let _ = send.set_priority(kinora_core::rt::PriorityClass::Control.value());
    peer.host.lead_ready(peer.id).await;
    let lease = match peer.host.acquire(peer.id, request, peer.cap()) {
        Ok(lease) => lease,
        Err(end) => return end_movie(&mut send, end).await,
    };
    let mut catalog = peer.host.subscribe();
    let mut roster = peer.room.subscribe();
    let invalid = async {
        loop {
            if let Some(end) = peer.invalid(lease.start) {
                return end;
            }
            tokio::select! {
                _ = catalog.changed() => {}
                _ = roster.changed() => {}
            }
        }
    };
    tokio::pin!(invalid);
    let bps = lease.bps;
    let _budget = peer.room.reserve_movie(peer.id, Some(bps));
    write_control(Dialect::V2, &mut send, &Message::MovieStart(lease.start)).await?;
    let mut index = lease.index;
    // Low tiers are for slow links, where a burst at the usual 8 Mbit/s fills the bottleneck
    // queue and holds voice behind the movie: send them just above their own bitrate.
    let rate = if bps <= qos::SLOW_LINK_TIER_BPS {
        bps.saturating_mul(11) / 5
    } else {
        qos::range_bps(bps)
    };
    // Low tiers get a deeper buffer: keep more of them buffered, it costs little.
    let default_prefetch_us = qos::prefetch_us(&peer.host.tuning(), bps);
    let tier_rate = rate;
    // The previous fragment may still be on its way when the next is written: the guest asks one
    // ahead, so on a slow link the pipe stays full across the round trip.
    let mut unacked: Option<ChunkSend> = None;
    loop {
        let transfer = async {
            let starts_at = lease.start.start_us + (index - lease.index) * MOVIE_GOP_US;
            // The initial fragment was already constrained by the open request window.
            if index != lease.index {
                // A viewer with its own session is sent as far ahead as it asked, up to the end
                // of the movie; the lead is re-read per fragment so a setting change applies.
                let prefetch_us = match peer.host.lead_of(peer.id) {
                    Some(lead) if lease.private => lead.map_or(MAX_TIME, |secs| {
                        (i64::from(secs) * 1_000_000).max(default_prefetch_us)
                    }),
                    _ => default_prefetch_us,
                };
                let origin = lease.start.start_us - lease.index * MOVIE_GOP_US;
                peer.host
                    .wait_for_lead(starts_at, origin, prefetch_us)
                    .await;
            }
            within(RANGE_TIMEOUT, "range response", async {
                let (init, data) = match lease.session.fragment(index, index == lease.index).await {
                    Ok(fragment) => fragment,
                    Err(end) => return Ok(Err(end)),
                };
                // The opening fragment is small and the guest is waiting on it (a joining guest
                // is also timing it to learn the link): send it at full speed.
                #[cfg(test)]
                let test_rate = peer.host.0.test_rate.load(Ordering::Relaxed);
                #[cfg(not(test))]
                let test_rate = 0;
                let rate = if test_rate != 0 {
                    test_rate
                } else {
                    // Read per fragment: the path can change from relayed to direct mid-session
                    // and the viewer's goodput report keeps coming.
                    let tuning = peer.host.tuning();
                    let ceiling = qos::send_ceiling(
                        tuning.send_cap,
                        &peer.route(),
                        bps,
                        peer.host.floor_bps(),
                    );
                    let opening =
                        (index == lease.index).then(|| qos::opening_fragment_bps(&tuning));
                    qos::fragment_rate(tier_rate, opening, ceiling)
                };
                let seq = (index - lease.index) as u64;
                let sent = write_chunk(
                    &peer.connection,
                    request,
                    &init,
                    &data,
                    &peer.pacer,
                    rate,
                    seq,
                )
                .await?;
                Ok(Ok(sent))
            })
            .await
        };
        let result = tokio::select! {
            biased;
            end = &mut invalid => Err(end),
            _ = send.stopped() => return Ok(()),
            result = transfer => result?,
        };
        let sent = match result {
            Ok(sent) => sent,
            Err(end) => {
                // Everything sent so far must arrive before the status that ends the stream.
                if let Some(previous) = unacked.take() {
                    previous.acked().await?;
                }
                return end_movie(&mut send, end).await;
            }
        };
        if let Some(previous) = unacked.replace(sent) {
            tokio::select! {
                biased;
                end = &mut invalid => return end_movie(&mut send, end).await,
                _ = send.stopped() => return Ok(()),
                acked = previous.acked() => acked?,
            }
        }
        index += 1;
        tokio::select! {
            biased;
            end = &mut invalid => return end_movie(&mut send, end).await,
            _ = send.stopped() => return Ok(()),
            next = Dialect::V2.read(&mut receive) => match next {
                Ok(Message::MovieNext(urgent)) => request.urgent = urgent,
                Ok(_) => return Err(ProtocolError::Unexpected("movie stream message").into()),
                Err(ProtocolError::Io(_)) => return Ok(()),
                Err(error) => return Err(error.into()),
            }
        }
    }
}

async fn end_movie(send: &mut SendStream, end: MovieEnd) -> Result<()> {
    write_control(Dialect::V2, send, &Message::MovieEnd(end)).await?;
    send.finish().map_err(Error::transport)
}

// noq's default drop sends FIN. An interrupted fragment must instead discard
// its queued bytes immediately, including when a seek invalidates the epoch.
struct ChunkSend(Option<SendStream>);

impl Drop for ChunkSend {
    fn drop(&mut self) {
        if let Some(stream) = &mut self.0 {
            let _ = stream.reset(1u8.into());
        }
    }
}

async fn write_chunk(
    connection: &Connection,
    request: MovieRequest,
    init: &Bytes,
    data: &Bytes,
    pacer: &MoviePacer,
    rate: u64,
    seq: u64,
) -> Result<ChunkSend> {
    if init.len() > MAX_MOVIE_INIT || data.is_empty() || data.len() > MAX_MOVIE_CHUNK {
        return Err(Error::Configuration("invalid encoder fragment length"));
    }
    let mut wire = [0; 17];
    wire[0] = MOVIE_CHUNK_TAG;
    // The fragment's place in the stream rides in the top bits of the stream token: pipelined
    // fragments travel on separate streams and may finish out of order.
    wire[1..9].copy_from_slice(&(request.stream | (seq << super::SEQ_SHIFT)).to_be_bytes());
    wire[9..13].copy_from_slice(&(init.len() as u32).to_be_bytes());
    wire[13..17].copy_from_slice(&(data.len() as u32).to_be_bytes());
    let mut guard = ChunkSend(Some(connection.open_uni().await.map_err(Error::transport)?));
    let send = guard.0.as_mut().expect("movie data stream");
    let switch = request.urgent && !init.is_empty();
    let turn = if switch {
        Some(pacer.switch.write().await)
    } else {
        None
    };
    let _urgent = request.urgent.then(|| pacer.urgent_writer());
    let _ = send.set_priority(qos::range_priority(request.urgent).value() + i32::from(switch));
    send.write_all(&wire).await.map_err(Error::transport)?;
    for payload in [init, data] {
        for bytes in payload.chunks(qos::RANGE_CHUNK_BYTES) {
            if switch {
                pacer.pace(bytes.len(), rate).await;
            } else if request.urgent {
                pacer.pace_background(bytes.len(), rate).await;
            } else {
                pacer.pace_prefetch(bytes.len(), rate).await;
            }
            send.write_all(bytes).await.map_err(Error::transport)?;
        }
    }
    send.finish().map_err(Error::transport)?;
    drop(turn);
    Ok(guard)
}

impl ChunkSend {
    /// Wait for the receiver to have all of the fragment. Dropping the guard before this discards
    /// whatever is still queued.
    async fn acked(mut self) -> Result<()> {
        if let Some(send) = &mut self.0 {
            within(IO_TIMEOUT, "range response", async {
                send.stopped().await.map_err(Error::transport)?;
                Ok(())
            })
            .await?;
        }
        drop(self.0.take());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    use kinora_core::rt::movie::{MovieAudio, MovieCapabilities, MovieTier};

    use super::*;
    use crate::{GuestOptions, GuestSession, HostSession, NetworkMode};

    struct Fixture(PathBuf);

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    struct FakeEncoder {
        capabilities: MovieCapabilities,
        started: Mutex<Vec<MovieEncode>>,
        fail: AtomicBool,
    }

    impl FakeEncoder {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                capabilities: MovieCapabilities {
                    source_height: 1080,
                    tiers: [
                        (Tier::P360, 578_000),
                        (Tier::P480, 928_000),
                        (Tier::P720, 1_928_000),
                    ]
                    .into_iter()
                    .map(|(tier, bps)| MovieTier {
                        tier,
                        bitrate_bps: Ok(bps),
                    })
                    .collect(),
                },
                started: Mutex::default(),
                fail: AtomicBool::new(false),
            })
        }

        fn bytes(&self, tier: Tier) -> usize {
            (self
                .capabilities
                .tiers
                .iter()
                .find(|item| item.tier == tier)
                .unwrap()
                .bitrate_bps
                .as_ref()
                .unwrap()
                / 4) as usize
        }
    }

    impl MovieEncoder for FakeEncoder {
        fn capabilities(&self) -> &MovieCapabilities {
            &self.capabilities
        }

        fn encode(
            &self,
            _: &std::path::Path,
            request: MovieEncode,
            stop: &AtomicBool,
            output: &mut dyn FnMut(MovieChunk) -> bool,
        ) -> std::result::Result<(), String> {
            self.started.lock().unwrap().push(request);
            if self.fail.load(Ordering::Relaxed) {
                return Err("synthetic encoder error".into());
            }
            if !output(MovieChunk::Init(Bytes::from_static(b"init"))) {
                return Ok(());
            }
            let frame = Bytes::from(vec![request.tier as u8; self.bytes(request.tier)]);
            for _ in 0..40 {
                if stop.load(Ordering::Relaxed) || !output(MovieChunk::Fragment(frame.clone())) {
                    break;
                }
            }
            Ok(())
        }
    }

    fn request(epoch: u64, tier: Tier, start_us: Micros) -> MovieRequest {
        MovieRequest {
            epoch,
            tier,
            start_us,
            urgent: true,
            stream: 1,
        }
    }

    #[tokio::test]
    async fn urgent_switch_paces_before_background_reads() {
        let pacer = MoviePacer::new(Instant::now(), Arc::default());
        let first_fragment = pacer.switch.write().await;
        let mut background = std::pin::pin!(pacer.pace_background(0, 1_000_000));
        tokio::select! {
            biased;
            () = &mut background => panic!("background traffic overtook the switch"),
            () = pacer.pace(0, 1_000_000) => {}
        }
        drop(first_fragment);
        background.await;
    }

    #[tokio::test]
    async fn tiers_share_encoders_and_restart_on_seek_and_track_change() {
        let host = HostMovie::new(PathBuf::from("unused"), NetTuning::default());
        let backend = FakeEncoder::new();
        host.install(backend.clone()).unwrap();
        let acquire = |id, tier| {
            host.acquire(ParticipantId(id), request(1, tier, 0), Tier::Original)
                .unwrap()
        };
        let low = acquire(1, Tier::P360);
        let same_tier = acquire(2, Tier::P360);
        let high = acquire(3, Tier::P720);
        let snapped = acquire(4, Tier::P480);
        assert!(Arc::ptr_eq(&low.session, &same_tier.session));
        assert!(Arc::ptr_eq(&high.session, &snapped.session));
        for lease in [&low, &high] {
            lease.session.fragment(lease.index, true).await.unwrap();
        }
        assert_eq!(backend.started.lock().unwrap().len(), 2);
        assert!(!host.original_allowed(Tier::P480));
        assert!(host.original_allowed(Tier::Original));

        host.restart(
            11_250_000,
            MovieTracks {
                video: Some(0),
                audio: MovieAudio::Track(2),
            },
        )
        .unwrap();
        assert_eq!(
            *host
                .subscribe()
                .borrow()
                .as_ref()
                .map(|c| &c.epoch)
                .unwrap(),
            2
        );
        assert!(low.session.stop.load(Ordering::Relaxed));
        assert!(high.session.stop.load(Ordering::Relaxed));
        let next = host
            .acquire(
                ParticipantId(1),
                request(2, Tier::P360, 11_250_000),
                Tier::Original,
            )
            .unwrap();
        assert_eq!(next.start.start_us, 11_250_000);
        next.session.fragment(next.index, true).await.unwrap();
        let last = *backend.started.lock().unwrap().last().unwrap();
        assert_eq!(last.start_us, 11_250_000);
        assert_eq!(last.tracks.audio, MovieAudio::Track(2));

        let retired = Arc::clone(&next.session);
        drop(next);
        let _next = host
            .acquire(
                ParticipantId(1),
                request(2, Tier::P360, 11_250_000),
                Tier::Original,
            )
            .unwrap();
        host.failed(2, Tier::P360, &retired);
        assert!(!host.original_allowed(Tier::P360));
    }

    #[tokio::test]
    async fn encoder_failure_restores_original_even_under_cap() {
        let host = HostMovie::new(PathBuf::from("unused"), NetTuning::default());
        let backend = FakeEncoder::new();
        backend.fail.store(true, Ordering::Relaxed);
        host.install(backend).unwrap();
        let mut catalog = host.subscribe();
        let _lease = host
            .acquire(ParticipantId(1), request(1, Tier::P360, 0), Tier::P360)
            .unwrap();
        catalog
            .wait_for(|catalog| catalog.as_ref().is_some_and(|catalog| catalog.failed))
            .await
            .unwrap();
        assert!(host.original_allowed(Tier::P360));
    }

    #[tokio::test]
    async fn tier_prefetch_fills_while_decoder_is_idle_and_keeps_the_playhead_cached() {
        let path =
            std::env::temp_dir().join(format!("kinora-movie-prefetch-{}", std::process::id()));
        let _fixture = Fixture(path.clone());
        let file = std::fs::File::create(&path).unwrap();
        file.set_len(80_000_000).unwrap();
        let host = HostSession::bind(&path, 40_000_000, NetworkMode::Loopback, |_| async { true })
            .await
            .unwrap();
        let host_movie = host.movie();
        let encoder = FakeEncoder::new();
        host_movie.install(encoder.clone()).unwrap();
        host_movie.0.test_rate.store(40_000_000, Ordering::Relaxed);
        let ticket = host.ticket().unwrap();
        let connect = || async {
            GuestSession::connect(
                &ticket,
                GuestOptions {
                    network: NetworkMode::Loopback,
                    ..GuestOptions::default()
                },
            )
            .await
            .unwrap()
        };
        let start = |guest: GuestSession| async move {
            let movie = guest.movie().unwrap();
            movie.subscribe().wait_for(Option::is_some).await.unwrap();
            let request = movie.update_with_goodput(0, None, 2_000_000).unwrap();
            assert_eq!(request.tier, Tier::P480);
            let pending = movie.prepare(request, true).await.unwrap();
            assert!(movie.commit(&pending).unwrap());
            (guest, pending)
        };
        let (guest, mut pending) = start(connect().await).await;
        let progress = pending.reader.as_ref().unwrap().progress();
        // No decoder reads and the playhead stays at zero. Fetch the opening GOP and the
        // full low-tier window so a temporary loss of the link leaves upcoming scenes ready.
        let buffered = 20_000_000;
        // Windows can round each paced 4 KiB write up to a scheduler tick.
        tokio::time::timeout(Duration::from_secs(20), async {
            while progress.received_until_us() < buffered {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("prefetched fragments without waiting for decoder reads");
        assert_eq!(progress.received_until_us(), buffered);

        // A fast viewer filling its cache must not cause a new viewer in the same tier to
        // start on a later scene when both belong at the paused host's playhead.
        let (_later_guest, later) = start(connect().await).await;
        assert_eq!(later.start.start_us, 0);
        // Both guests asked for the whole movie, so each has its own encode session and the
        // fast one cannot roll the other's ring forward.
        assert_eq!(encoder.started.lock().unwrap().len(), 2);

        guest.connection().close(0u8.into(), b"test network drop");
        guest.disconnected().await;
        let mut reader = pending.reader.take().unwrap();
        let canceller = reader.canceller();
        let bytes = encoder.bytes(Tier::P480);
        let read = tokio::time::timeout(
            Duration::from_secs(5),
            tokio::task::spawn_blocking(move || {
                let mut init = [0; 4];
                reader.read_exact(&mut init).unwrap();
                assert_eq!(&init, b"init");
                let mut fragment = vec![0; bytes];
                for _ in 0..(buffered / MOVIE_GOP_US) {
                    reader.read_exact(&mut fragment).unwrap();
                    assert!(fragment.iter().all(|&byte| byte == Tier::P480 as u8));
                }
            }),
        )
        .await;
        canceller.cancel();
        read.expect("the buffered fragments remain readable after transport loss")
            .unwrap();
    }

    #[tokio::test]
    async fn unlimited_guest_gets_the_whole_tier_through_a_spool_while_a_v06_style_guest_stays_bounded()
     {
        let dir = std::env::temp_dir().join(format!("kinora-tier-cache-{}", std::process::id()));
        crate::prefetch::set_cache_dir(dir.clone());
        let path = std::env::temp_dir().join(format!("kinora-movie-deep-{}", std::process::id()));
        let _fixture = Fixture(path.clone());
        let file = std::fs::File::create(&path).unwrap();
        file.set_len(80_000_000).unwrap();
        let host = HostSession::bind(&path, 40_000_000, NetworkMode::Loopback, |_| async { true })
            .await
            .unwrap();
        let host_movie = host.movie();
        let encoder = FakeEncoder::new();
        host_movie.install(encoder.clone()).unwrap();
        host_movie.0.test_rate.store(80_000_000, Ordering::Relaxed);
        let guest = GuestSession::connect(
            &host.ticket().unwrap(),
            GuestOptions {
                network: NetworkMode::Loopback,
                ..GuestOptions::default()
            },
        )
        .await
        .unwrap();
        let movie = guest.movie().unwrap();
        movie.subscribe().wait_for(Option::is_some).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while !guest.prefetch_status().unwrap().host_supported {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let request = movie.update_with_goodput(0, None, 2_000_000).unwrap();
        let pending = movie.prepare(request, true).await.unwrap();
        assert!(movie.commit(&pending).unwrap());
        let mut reader = pending.reader.unwrap();
        let progress = reader.progress();
        // The fake encoder makes 40 fragments. The host stays paused at zero, yet the guest
        // that asked for everything receives all of them, with only a few held in memory.
        let all = 40 * MOVIE_GOP_US;
        tokio::time::timeout(Duration::from_secs(30), async {
            while progress.received_until_us() < all {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|_| {
            panic!(
                "the whole tier was prefetched, got {} of {all}",
                progress.received_until_us()
            )
        });
        assert_eq!(guest.buffered_ranges(), vec![(0, all)]);
        assert!(
            guest.prefetch_status().unwrap().cached_bytes > 0,
            "fragments wait on disk"
        );
        let bytes = encoder.bytes(Tier::P480);
        let canceller = reader.canceller();
        let read = tokio::time::timeout(
            Duration::from_secs(10),
            tokio::task::spawn_blocking(move || {
                let mut init = [0; 4];
                reader.read_exact(&mut init).unwrap();
                let mut fragment = vec![0; bytes];
                for _ in 0..40 {
                    reader.read_exact(&mut fragment).unwrap();
                    assert!(fragment.iter().all(|&byte| byte == Tier::P480 as u8));
                }
                let mut eof = [0; 1];
                assert_eq!(reader.read(&mut eof).unwrap(), 0);
            }),
        )
        .await;
        canceller.cancel();
        read.expect("spooled fragments are delivered in order")
            .unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Production QUIC, switching and paced fragment delivery, with deterministic fragment
    /// sizes and a wall-clock playout model. The media crate tests real fMP4 decode separately.
    #[tokio::test]
    async fn movie_loopback_switches_on_one_megabit_link() {
        let path =
            std::env::temp_dir().join(format!("kinora-movie-loopback-{}", std::process::id()));
        let _fixture = Fixture(path.clone());
        let file = std::fs::File::create(&path).unwrap();
        file.set_len(80_000_000).unwrap();
        let host = HostSession::bind(&path, 40_000_000, NetworkMode::Loopback, |_| async { true })
            .await
            .unwrap();
        let backend = FakeEncoder::new();
        host.movie().install(backend.clone()).unwrap();
        host.movie().0.test_rate.store(1_000_000, Ordering::Relaxed);
        let guest = GuestSession::connect(
            &host.ticket().unwrap(),
            GuestOptions {
                network: NetworkMode::Loopback,
                ..GuestOptions::default()
            },
        )
        .await
        .unwrap();
        let movie = guest.movie().unwrap();
        movie.subscribe().wait_for(Option::is_some).await.unwrap();

        let sample = |elapsed, buffer| {
            Some((
                Duration::from_millis(elapsed),
                Duration::from_millis(buffer),
            ))
        };
        let initial = movie.update_with_goodput(0, None, 2_000_000).unwrap();
        assert_eq!(initial.tier, Tier::P480);
        let old = movie.prepare(initial, true).await.unwrap();
        assert!(movie.commit(&old).unwrap());
        // The old decoder already holds two seconds. Provision the replacement without
        // dropping that reader, and only commit at its first keyframe.
        host.broadcast_sync(PlaybackState::Playing, 0, 1.0, local_time_us())
            .unwrap();
        let switch = movie
            .update_with_goodput(0, sample(1_000, 2_000), 1_000_000)
            .unwrap();
        assert_eq!(switch.tier, Tier::P360);
        let clock = Instant::now();
        let mut ready = movie.prepare(switch, true).await.unwrap();
        assert_eq!(movie.state().unwrap().current, Tier::P480);
        // Going down with almost nothing buffered: the boundary leaves time for the replacement
        // to arrive, a whole number of GOPs ahead.
        assert!(ready.start.start_us >= 4_000_000);
        assert_eq!(ready.start.start_us % MOVIE_GOP_US, 0);
        let boundary = clock + Duration::from_micros(ready.start.start_us as u64);
        assert!(Instant::now() <= boundary + Duration::from_millis(500));
        sleep_until(boundary).await;
        assert!(movie.commit(&ready).unwrap());
        drop(old);
        let mut reader = ready.reader.take().unwrap();
        let progress = reader.progress();
        assert!(progress.received_until_us() >= ready.start.start_us + MOVIE_GOP_US);
        let bytes = backend.bytes(Tier::P360);

        tokio::task::spawn_blocking(move || {
            let mut init = [0; 4];
            reader.read_exact(&mut init).unwrap();
            assert_eq!(&init, b"init");
            let mut fragment = vec![0; bytes];
            for slot in 0..4 {
                reader.read_exact(&mut fragment).unwrap();
                assert_eq!(fragment[0], Tier::P360 as u8);
                let due = boundary + Duration::from_secs(slot * 2);
                assert!(
                    Instant::now() <= due + Duration::from_millis(500),
                    "playback stalled at fragment {slot}"
                );
                std::thread::sleep(due.saturating_duration_since(Instant::now()));
            }
            reader
        })
        .await
        .unwrap();
        // The reader requests several fragments ahead, so progress runs past what was read.
        assert!(progress.received_until_us() >= ready.start.start_us + 4 * MOVIE_GOP_US);
    }
}
