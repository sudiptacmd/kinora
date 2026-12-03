use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fmt;
use std::io::{self, Read};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc as blocking};
use std::time::Duration;

use bytes::{Buf, Bytes};
use iroh::endpoint::{Connection, RecvStream};
use kinora_core::Micros;
use kinora_core::rt::Tier;
use kinora_core::rt::movie::{MAX_MOVIE_CHUNK, MOVIE_GOP_US};
use tokio::io::AsyncReadExt;
use tokio::sync::{broadcast, mpsc, watch};
use tokio::time::Instant;

use super::{
    AutoQuality, MAX_MOVIE_INIT, MovieCatalog, MovieEnd, MovieRequest, MovieStart, MovieSubtitle,
    QualityState,
};
use crate::guest::{ReadCanceller, RemoteStats, fetch_range, read_counted};
use crate::protocol::{Dialect, Message, ProtocolError, Range, ViewerQuality};
use crate::rt::{Room, qos};
use crate::session::{IO_TIMEOUT, RANGE_TIMEOUT, require_end, within, write_control};
use crate::{Error, Result, runtime};

const MAX_READERS: usize = 2;
/// Fragments requested ahead of the decoder. The host holds each one back until the shared
/// playhead is within its prefetch lead, so this bounds the receive buffer at about eight seconds.
const READ_AHEAD: usize = 3;
/// Fragment requests outstanding at once: the next is asked for before the last has arrived, so a
/// slow link is not left idle for a round trip between fragments.
const PIPELINE: usize = 2;
const READ_POLL: Duration = Duration::from_millis(25);
/// A joining guest on a slow link waits this long for the host's catalog (the host may still be
/// probing its encoders) before assuming there is no ladder.
const CATALOG_WAIT: Duration = Duration::from_secs(10);
/// Time allowed for the range read that measures the link before the movie opens.
const PROBE_TIMEOUT: Duration = Duration::from_millis(2_500);
/// The probe must show at least this much (and a margin over the file's bitrate) to open the
/// original file straight away.
const FAST_LINK_BPS: u64 = 6_000_000;
/// Leave time for the container seek, decoded warm-up, and several seconds of range data.
const ORIGINAL_LEAD_US: Micros = 5_000_000;

/// A request to prepare a new decoder without disturbing the currently playing source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MovieSwitch {
    /// Requested tier.
    pub tier: Tier,
    /// Host epoch at the time the switch was proposed.
    pub epoch: u64,
    /// Requested boundary in movie microseconds.
    pub start_us: Micros,
    /// A same-timeline upgrade from a live tier, which can be abandoned safely.
    pub original_upgrade: bool,
    token: u64,
}

/// How a joining guest opens the movie (`GuestMovie::plan_start`).
#[derive(Debug)]
pub enum StartPlan {
    /// Open the original file (fast link, or the host offers no ladder).
    Original,
    /// Open this tier's first fragment as a live source.
    Tier {
        /// The tier stream, its first fragment already received.
        pending: PendingMovie,
        /// Measured link rate, bits per second.
        link_bps: u64,
    },
}

/// First fragment is ready. Take the reader and pre-roll a sandboxed decoder at
/// `start_us`. Call `GuestMovie::commit` when its output replaces the current decoder.
/// If pre-roll cannot finish, call `GuestMovie::reject` with the original switch request.
#[derive(Debug)]
pub struct PendingMovie {
    /// Assigned tier and the actual boundary to use for the decoder.
    pub start: MovieStart,
    /// Live tier data. Original uses the session's seekable range reader instead.
    pub reader: Option<LiveMovieReader>,
    request: MovieSwitch,
}

impl PendingMovie {
    /// The switch this was prepared for (to `reject` it if it cannot be used).
    pub fn request(&self) -> MovieSwitch {
        self.request
    }
}

#[derive(Debug, Default)]
struct Playback {
    abr: AutoQuality,
    epoch: u64,
    request: Option<MovieSwitch>,
    choice: Option<Tier>,
}

struct GuestInner {
    connection: Connection,
    room: Room,
    outgoing: mpsc::Sender<Message>,
    catalog: watch::Sender<Option<MovieCatalog>>,
    subtitles: broadcast::Sender<MovieSubtitle>,
    stats: Arc<RemoteStats>,
    source_bps: u64,
    size: u64,
    /// How long the first fragment of a replacement took last time (seconds, smoothed).
    prepare: Mutex<f64>,
    streams: Mutex<HashMap<u64, mpsc::Sender<Chunk>>>,
    token: AtomicU64,
    playback: Mutex<Playback>,
}

/// Guest's per-viewer movie ladder. Feed it the playhead and buffered playback time.
#[derive(Clone)]
pub struct GuestMovie(Arc<GuestInner>);

impl fmt::Debug for GuestMovie {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GuestMovie")
            .field("catalog", &*self.0.catalog.borrow())
            .finish_non_exhaustive()
    }
}

impl GuestInner {
    fn prepare_secs(&self) -> f64 {
        *self.prepare.lock().expect("prepare time")
    }

    fn note_prepare(&self, took: Duration) {
        let mut seconds = self.prepare.lock().expect("prepare time");
        *seconds = *seconds * 0.5 + took.as_secs_f64().clamp(0.5, 12.0) * 0.5;
    }
}

impl GuestMovie {
    pub(crate) fn new(
        connection: Connection,
        room: Room,
        outgoing: mpsc::Sender<Message>,
        stats: Arc<RemoteStats>,
        source_bps: u64,
        size: u64,
    ) -> Self {
        Self(Arc::new(GuestInner {
            connection,
            room,
            outgoing,
            stats,
            source_bps,
            size,
            prepare: Mutex::new(3.0),
            catalog: watch::channel(None).0,
            subtitles: broadcast::channel(64).0,
            streams: Mutex::default(),
            token: AtomicU64::new(1),
            playback: Mutex::default(),
        }))
    }

    /// Observe capabilities and host epoch changes.
    pub fn subscribe(&self) -> watch::Receiver<Option<MovieCatalog>> {
        self.0.catalog.subscribe()
    }

    /// Subtitle cues already timestamped on the movie timeline.
    pub fn subscribe_subtitles(&self) -> broadcast::Receiver<MovieSubtitle> {
        self.0.subtitles.subscribe()
    }

    pub(crate) fn receive_catalog(&self, catalog: MovieCatalog) -> Result<()> {
        let mut playback = self.0.playback.lock().expect("movie playback");
        let previous = self.0.catalog.borrow().clone();
        if previous.as_ref().is_some_and(|p| catalog.epoch < p.epoch) {
            return Err(ProtocolError::Invalid("movie epoch").into());
        }
        if previous
            .as_ref()
            .is_none_or(|p| p.epoch != catalog.epoch || p.failed != catalog.failed)
        {
            self.set_request(&mut playback, None);
            playback.abr.reject();
            if !catalog.failed && playback.epoch != catalog.epoch {
                playback.abr.restart();
            }
        }
        self.0.catalog.send_replace(Some(catalog));
        Ok(())
    }

    pub(crate) fn receive_subtitle(&self, cue: MovieSubtitle) {
        if self
            .0
            .catalog
            .borrow()
            .as_ref()
            .is_some_and(|catalog| catalog.epoch == cue.epoch)
        {
            let _ = self.0.subtitles.send(cue);
        }
    }

    fn quality(&self) -> ViewerQuality {
        self.0.room.viewer_quality().unwrap_or(ViewerQuality {
            choice: Tier::Auto,
            cap: Tier::Original,
        })
    }

    /// Change the viewer's preference and advertise it to the room.
    pub fn set_choice(&self, choice: Tier) -> Result<()> {
        let mut playback = self.0.playback.lock().expect("movie playback");
        self.0
            .outgoing
            .try_send(Message::ViewerChoice(choice))
            .map_err(queue_error)?;
        if playback.choice != Some(choice) {
            self.set_request(&mut playback, None);
            playback.abr.reject();
            playback.choice = Some(choice);
        }
        Ok(())
    }

    /// The state for the viewer chip. None until a host has advertised its capabilities.
    pub fn state(&self) -> Option<QualityState> {
        let playback = self.0.playback.lock().expect("movie playback");
        let catalog = self.0.catalog.borrow();
        let quality = self.quality();
        let mut state = playback.abr.state(catalog.as_ref()?, quality.cap);
        state.choice = playback.choice.unwrap_or(quality.choice);
        Some(state)
    }

    /// Whether this request is still wanted and permitted while the replacement warms up.
    pub fn is_pending(&self, request: MovieSwitch) -> bool {
        let playback = self.0.playback.lock().expect("movie playback");
        playback.request == Some(request)
            && self.0.catalog.borrow().as_ref().is_some_and(|catalog| {
                super::abr::available(catalog, self.quality().cap).contains(&request.tier)
            })
    }

    /// Propose a switch, using the same goodput sample as the connection quality report.
    /// `sample` is the elapsed advancing-playback time and the playable buffer at the sample.
    pub fn update(
        &self,
        playhead_us: Micros,
        sample: Option<(Duration, Duration)>,
    ) -> Option<MovieSwitch> {
        self.update_with_goodput(playhead_us, sample, self.0.stats.snapshot().1)
    }

    /// Like `update`, with measured movie goodput supplied by the caller. The host budgets
    /// cameras around the playing and opening tiers. The movie sample already reflects bandwidth
    /// used by other traffic on the connection.
    pub fn update_with_goodput(
        &self,
        playhead_us: Micros,
        sample: Option<(Duration, Duration)>,
        goodput_bps: u64,
    ) -> Option<MovieSwitch> {
        let mut playback = self.0.playback.lock().expect("movie playback");
        let catalog = self.0.catalog.borrow();
        let catalog = catalog.as_ref()?;
        let ViewerQuality { choice, cap } = self.quality();
        let choice = playback.choice.unwrap_or(choice);
        let current = playback.abr.current();
        let target = playback.abr.observe_with_budget(
            catalog,
            choice,
            cap,
            goodput_bps,
            (self.0.source_bps, self.0.room.incoming_av_budget_bps()),
            sample,
        );
        if playback.abr.pending().is_none() {
            self.set_request(&mut playback, None);
        }
        let target = target?;
        let original_upgrade = target == Tier::Original
            && current.is_some_and(Tier::is_transcoded)
            && playback.epoch == catalog.epoch
            && !catalog.failed;
        // Going down because the link cannot carry the current tier: the replacement needs a few
        // fragments in hand before it takes over, and the old tier's buffer is what pays for the
        // wait. Otherwise leave just enough to transfer and pre-roll.
        let lead_us = match (sample, current) {
            _ if original_upgrade => ORIGINAL_LEAD_US,
            (Some((_, buffer)), Some(current)) if target < current => {
                // The replacement takes as long as the last ones did (the host starts its
                // encoder, a fragment crosses the link). A boundary that has passed by the time
                // it lands leaves the player behind, catching up one stutter per fragment, so
                // aim just past it. With buffer to spare, use it: the replacement then lands
                // with several fragments in hand.
                let need = (self.0.prepare_secs() * 1.1 + 0.5) * 1e6;
                // (The original's read-ahead is a few seconds at most and its estimate is
                // rough: no spare to count on.)
                let spare = if current == Tier::Original {
                    0.0
                } else {
                    buffer.as_micros() as f64 - 3_000_000.0
                };
                (if spare >= need { spare.min(8e6) } else { need }) as Micros
            }
            _ => 1_500_000,
        };
        let start_us = Self::boundary(&playback, catalog, current, playhead_us, lead_us);
        // Finish on the playing tier if there is too little movie left at the boundary.
        if self.0.source_bps > 0
            && current.is_some()
            && (target.is_transcoded() || original_upgrade)
            && start_us.saturating_add(if original_upgrade {
                super::ORIGINAL_PREROLL_BUFFER.as_micros() as Micros
            } else {
                MOVIE_GOP_US
            }) >= (self.0.size as f64 * 8.0 / self.0.source_bps as f64 * 1e6) as Micros
        {
            playback.abr.reject();
            return None;
        }
        let request = MovieSwitch {
            tier: target,
            epoch: catalog.epoch,
            start_us,
            original_upgrade,
            token: self.0.token.fetch_add(1, Ordering::Relaxed),
        };
        self.set_request(&mut playback, Some(request));
        Some(request)
    }

    fn set_request(&self, playback: &mut Playback, request: Option<MovieSwitch>) {
        let hold = playback
            .abr
            .current()
            .is_none_or(|tier| tier == Tier::Original)
            && request.is_some_and(|request| request.tier.is_transcoded());
        playback.request = request;
        self.0
            .stats
            .hold_original
            .send_if_modified(|held| std::mem::replace(held, hold) != hold);
    }

    /// The keyframe boundary for a switch proposed while the player is at `playhead_us`.
    fn boundary(
        playback: &Playback,
        catalog: &MovieCatalog,
        current: Option<Tier>,
        playhead_us: Micros,
        lead_us: Micros,
    ) -> Micros {
        if playback.epoch != catalog.epoch && current.is_some_and(Tier::is_transcoded) {
            catalog.origin_us
        } else if current.is_some() && !catalog.failed {
            // Leave time to transfer and pre-roll on a constrained link.
            let relative = playhead_us.saturating_sub(catalog.origin_us).max(0);
            let lead = relative.saturating_add(lead_us);
            catalog
                .origin_us
                .saturating_add(lead.saturating_add(MOVIE_GOP_US - 1) / MOVIE_GOP_US * MOVIE_GOP_US)
        } else {
            playhead_us.max(catalog.origin_us)
        }
        .clamp(0, super::MAX_TIME)
    }

    /// Download the first keyframe fragment on the movie QoS class. The current
    /// decoder can keep playing buffered data during this asynchronous operation.
    pub async fn prepare(&self, request: MovieSwitch, urgent: bool) -> Result<PendingMovie> {
        let mut preparation = SwitchPreparation {
            movie: self,
            request: Some(request),
        };
        let movie = self.clone();
        let started = std::time::Instant::now();
        let pending =
            runtime::run(async move { movie.prepare_inner(request, urgent).await }).await?;
        preparation.request = None;
        if request.tier.is_transcoded() {
            self.0.note_prepare(started.elapsed());
        }
        Ok(pending)
    }

    async fn prepare_inner(&self, request: MovieSwitch, urgent: bool) -> Result<PendingMovie> {
        if !self.is_pending(request) {
            return Err(Error::Movie(MovieEnd::Restarted));
        }
        if request.tier == Tier::Original {
            return Ok(PendingMovie {
                start: MovieStart {
                    epoch: request.epoch,
                    tier: request.tier,
                    start_us: request.start_us,
                },
                reader: None,
                request,
            });
        }
        // Pipelined fragments can arrive together.
        let (chunks, mut data) = mpsc::channel(PIPELINE + 2);
        {
            let mut streams = self.0.streams.lock().expect("movie streams");
            if streams.len() >= MAX_READERS || streams.contains_key(&request.token) {
                return Err(Error::Movie(MovieEnd::Unavailable));
            }
            streams.insert(request.token, chunks);
        }
        let guard = Registration(self.clone(), request.token);
        let wire = MovieRequest {
            epoch: request.epoch,
            tier: request.tier,
            start_us: request.start_us,
            stream: request.token,
            urgent: urgent || *self.0.stats.hold_original.borrow(),
        };
        let (mut send, mut recv) = within(IO_TIMEOUT, "open movie stream", async {
            self.0.connection.open_bi().await.map_err(Error::transport)
        })
        .await?;
        write_control(Dialect::V2, &mut send, &Message::MovieOpen(wire)).await?;
        let start = within(IO_TIMEOUT, "open movie tier", async {
            match Dialect::V2.read(&mut recv).await? {
                Message::MovieStart(start)
                    if start.epoch == request.epoch && start.tier <= self.quality().cap =>
                {
                    Ok(start)
                }
                Message::MovieEnd(end) => Err(Error::Movie(end)),
                _ => Err(ProtocolError::Unexpected("movie start").into()),
            }
        })
        .await?;
        // Keep the single terminal status read alive when a fragment arrives first.
        // A framed read cannot be restarted after it consumes part of its header.
        let end = Box::pin(async move {
            match Dialect::V2.read(&mut recv).await? {
                Message::MovieEnd(end) => Ok(end),
                _ => Err(ProtocolError::Unexpected("movie fragment status").into()),
            }
        });
        let mut end = end;
        let chunk = next_chunk(end.as_mut(), &mut data)
            .await?
            .ok_or(Error::Movie(MovieEnd::Eof))?;
        if chunk.init.is_empty() {
            return Err(ProtocolError::Invalid("missing movie initialization").into());
        }
        let (demand, mut read) = mpsc::channel::<blocking::SyncSender<FragmentReply>>(READ_AHEAD);
        let progress = LiveProgress(Arc::new(ProgressInner {
            start_us: start.start_us,
            received: AtomicI64::new(start.start_us.saturating_add(MOVIE_GOP_US)),
            hold: AtomicBool::new(false),
        }));
        let received = progress.clone();
        let stats = self.0.stats.clone();
        let task = tokio::spawn(async move {
            let _registration = guard;
            let mut replies: VecDeque<blocking::SyncSender<FragmentReply>> = VecDeque::new();
            let mut early: BTreeMap<u64, Chunk> = BTreeMap::new();
            let mut next_seq = 1u64;
            // How the stream ended, for every reader still waiting.
            let mut outcome: Option<Result<()>> = None;
            while outcome.is_none() {
                // Keep the pipeline full: ask for the next fragment before the last has come.
                while replies.len() < PIPELINE {
                    let reply = if replies.is_empty() {
                        read.recv().await
                    } else {
                        read.try_recv().ok()
                    };
                    let Some(reply) = reply else { break };
                    let playback = stats.playback_buffer.load(Ordering::Relaxed);
                    let urgent = *stats.hold_original.borrow()
                        || playback == 0
                        || playback - 1 < qos::URGENT_BUFFER_SECS * 1_000_000;
                    let next = Message::MovieNext(urgent);
                    let sent = tokio::select! {
                        biased;
                        status = end.as_mut() => Some(match status {
                            Ok(MovieEnd::Eof) => Ok(()),
                            Ok(end) => Err(Error::Movie(end)),
                            Err(error) => Err(error),
                        }),
                        sent = write_control(Dialect::V2, &mut send, &next) => sent.err().map(Err),
                    };
                    replies.push_back(reply);
                    if let Some(ended) = sent {
                        outcome = Some(ended);
                        break;
                    }
                }
                if outcome.is_some() || replies.is_empty() {
                    break;
                }
                let chunk = async {
                    loop {
                        if let Some(chunk) = early.remove(&next_seq) {
                            return Ok(Some(chunk));
                        }
                        match next_chunk(end.as_mut(), &mut data).await? {
                            Some(chunk) if chunk.seq == next_seq => return Ok(Some(chunk)),
                            Some(chunk) if early.len() < PIPELINE + 2 => {
                                early.insert(chunk.seq, chunk);
                            }
                            Some(_) => {
                                return Err(ProtocolError::Invalid("movie fragment order").into());
                            }
                            None => return Ok(None),
                        }
                    }
                }
                .await;
                match chunk {
                    Ok(Some(chunk)) if !chunk.init.is_empty() => {
                        outcome = Some(Err(ProtocolError::Invalid(
                            "duplicate movie initialization",
                        )
                        .into()));
                    }
                    Ok(Some(chunk)) => {
                        next_seq += 1;
                        received
                            .0
                            .received
                            .fetch_add(MOVIE_GOP_US, Ordering::Relaxed);
                        if let Some(reply) = replies.pop_front() {
                            let _ = reply.send(Ok(Some(chunk)));
                        }
                    }
                    Ok(None) => outcome = Some(Ok(())),
                    Err(error) => outcome = Some(Err(error)),
                }
            }
            // The stream is over: every reader still waiting is told how.
            let message = outcome.and_then(Result::err).map(|error| error.to_string());
            for reply in replies {
                let _ = reply.send(match &message {
                    Some(message) => Err(io::Error::other(message.clone())),
                    None => Ok(None),
                });
            }
            let _ = send.finish();
        });
        let mut reader = LiveMovieReader {
            init: chunk.init,
            fragment: chunk.fragment,
            demand,
            next: VecDeque::new(),
            progress,
            task: task.abort_handle(),
            cancelled: ReadCanceller::new(),
            eof: false,
        };
        reader.prefetch()?;
        Ok(PendingMovie {
            start,
            reader: Some(reader),
            request,
        })
    }

    /// Decide how a joining guest opens the movie, before anything is played. A short range read
    /// measures the link: a fast one opens the original file as before, a slow one starts on the
    /// transcoded tier that fits (never the original first) from the host's current position.
    /// `host_pos_us` is where the host is now. On `StartPlan::Tier` open `pending` as a live
    /// source and call `commit` once its first frame is up; the later ladder takes it from there.
    pub async fn plan_start(&self, host_pos_us: Micros) -> Result<StartPlan> {
        let movie = self.clone();
        runtime::run(async move { movie.plan_start_inner(host_pos_us).await }).await
    }

    async fn plan_start_inner(&self, host_pos_us: Micros) -> Result<StartPlan> {
        let ViewerQuality { choice, cap } = self.quality();
        let choice = self
            .0
            .playback
            .lock()
            .expect("movie playback")
            .choice
            .unwrap_or(choice);
        if choice == Tier::Original || self.0.size == 0 {
            return Ok(StartPlan::Original);
        }
        let link_bps = self.probe_link().await;
        let _ = self
            .0
            .outgoing
            .try_send(Message::LinkReport(qos::stream_wire_bytes(link_bps)));
        let fast = link_bps >= FAST_LINK_BPS
            && link_bps as f64 >= self.0.source_bps as f64 * 1.2
            && choice == Tier::Auto;
        if fast {
            return Ok(StartPlan::Original);
        }
        // The host is still probing its encoders when a guest joins right after the room
        // opened. The original cannot be played on this link, so wait for the ladder.
        let mut catalog = self.0.catalog.subscribe();
        let Ok(Ok(_)) = tokio::time::timeout(CATALOG_WAIT, catalog.wait_for(Option::is_some)).await
        else {
            return Ok(StartPlan::Original);
        };
        let request = {
            let mut playback = self.0.playback.lock().expect("movie playback");
            let catalog = self.0.catalog.borrow();
            let Some(catalog) = catalog.as_ref() else {
                return Ok(StartPlan::Original);
            };
            // A short probe overstates what a link sustains: start with margin, climb if it holds.
            let Some(target) = playback.abr.observe(
                catalog,
                choice,
                cap,
                link_bps * 3 / 4,
                self.0.source_bps,
                None,
            ) else {
                return Ok(StartPlan::Original);
            };
            if target == Tier::Original {
                playback.abr.reject();
                return Ok(StartPlan::Original);
            }
            // The first frame is up about when the first fragment has come in and been opened.
            // Start at the first keyframe at or after that moment: the player shows the picture
            // and waits for the host to arrive (it cannot rewind a live stream, and skipping
            // ahead inside a fragment would starve it).
            let fragment_bits =
                catalog.bitrate(target).unwrap_or(1_000_000) as f64 * MOVIE_GOP_US as f64 / 1e6;
            let transfer = fragment_bits / link_bps.max(50_000) as f64;
            let lead = ((transfer * 1.1 + 0.4) * 1e6).clamp(400_000.0, 4_000_000.0) as Micros;
            let wanted = host_pos_us
                .saturating_add(lead)
                .saturating_sub(catalog.origin_us)
                .max(0);
            let start_us = catalog
                .origin_us
                .saturating_add(
                    wanted.saturating_add(MOVIE_GOP_US - 1) / MOVIE_GOP_US * MOVIE_GOP_US,
                )
                .clamp(0, super::MAX_TIME);
            let request = MovieSwitch {
                tier: target,
                epoch: catalog.epoch,
                start_us,
                original_upgrade: false,
                token: self.0.token.fetch_add(1, Ordering::Relaxed),
            };
            self.set_request(&mut playback, Some(request));
            request
        };
        let pending = self.prepare_inner(request, true).await;
        match pending {
            Ok(pending) => Ok(StartPlan::Tier { pending, link_bps }),
            Err(error) => {
                self.reject(request);
                Err(error)
            }
        }
    }

    /// Time a small range read of the original file. Bits per second.
    async fn probe_link(&self) -> u64 {
        let len = super::PROBE_BYTES.min(self.0.size) as u32;
        let before = self.0.stats.received.load(Ordering::Relaxed);
        let started = Instant::now();
        let result = within(
            PROBE_TIMEOUT,
            "probe link",
            fetch_range(
                &self.0.connection,
                Range { offset: 0, len },
                true,
                Some(&self.0.stats),
            ),
        )
        .await;
        let elapsed = started.elapsed().max(Duration::from_millis(1));
        let bytes = match result {
            Ok(_) => u64::from(len),
            // A link too slow to finish still shows how much did arrive.
            Err(_) => self.0.stats.received.load(Ordering::Relaxed) - before,
        };
        if bytes > 0 {
            self.0.stats.record(bytes as usize, elapsed, 1);
        }
        let bps = (bytes as f64 * 8.0 / elapsed.as_secs_f64()) as u64;
        tracing::info!(target: "kinora::tier", link_kbps = bps / 1000, elapsed_ms = elapsed.as_millis() as u64, "link probe");
        bps.max(1)
    }

    /// Mark the replacement decoder active once its first frame can be presented.
    /// Returns false if the host or viewer requested a different source during pre-roll.
    pub fn commit(&self, pending: &PendingMovie) -> Result<bool> {
        let mut playback = self.0.playback.lock().expect("movie playback");
        let catalog = self.0.catalog.borrow();
        let valid = catalog.as_ref().is_some_and(|catalog| {
            catalog.epoch == pending.start.epoch
                && super::abr::available(catalog, self.quality().cap).contains(&pending.start.tier)
        });
        if playback.request != Some(pending.request) || !valid {
            return Ok(false);
        }
        self.0
            .outgoing
            .try_send(Message::MoviePlaying(pending.start.tier))
            .map_err(queue_error)?;
        playback.abr.commit(pending.start.tier);
        playback.epoch = pending.start.epoch;
        self.set_request(&mut playback, None);
        Ok(true)
    }

    /// Reopen the active tier if decoding or the live reader failed after a switch.
    /// The next update will propose a fresh keyframe on the same host timeline.
    pub fn recover(&self) {
        let mut playback = self.0.playback.lock().expect("movie playback");
        self.set_request(&mut playback, None);
        playback.abr.restart();
    }

    /// Cancel a failed or superseded preparation while retaining the current decoder.
    pub fn reject(&self, request: MovieSwitch) {
        let mut playback = self.0.playback.lock().expect("movie playback");
        if playback.request == Some(request) {
            self.set_request(&mut playback, None);
            playback.abr.reject();
        }
    }
}

struct SwitchPreparation<'a> {
    movie: &'a GuestMovie,
    request: Option<MovieSwitch>,
}

impl Drop for SwitchPreparation<'_> {
    fn drop(&mut self) {
        if let Some(request) = self.request {
            self.movie.reject(request);
        }
    }
}

fn queue_error<T>(error: mpsc::error::TrySendError<T>) -> Error {
    match error {
        mpsc::error::TrySendError::Full(_) => Error::QueueFull,
        mpsc::error::TrySendError::Closed(_) => Error::Closed,
    }
}

struct Registration(GuestMovie, u64);

impl Drop for Registration {
    fn drop(&mut self) {
        self.0
            .0
            .streams
            .lock()
            .expect("movie streams")
            .remove(&self.1);
    }
}

#[derive(Debug)]
struct Chunk {
    init: Bytes,
    fragment: Bytes,
    /// Place in the stream: 0 is the opening fragment.
    seq: u64,
}

type FragmentReply = io::Result<Option<Chunk>>;

/// Sequential blocking fragmented MP4 reader. Pass to
/// `kinora_media::remote::SandboxedSource::open_live_reader` on a media thread.
#[derive(Debug)]
pub struct LiveMovieReader {
    init: Bytes,
    fragment: Bytes,
    demand: mpsc::Sender<blocking::SyncSender<FragmentReply>>,
    next: VecDeque<blocking::Receiver<FragmentReply>>,
    progress: LiveProgress,
    task: tokio::task::AbortHandle,
    cancelled: ReadCanceller,
    eof: bool,
}

/// How far the live tier's data has been received, on the movie timeline. Cloneable and
/// readable from any thread while the reader itself is owned by a decoder.
#[derive(Debug, Clone)]
pub struct LiveProgress(Arc<ProgressInner>);

#[derive(Debug)]
struct ProgressInner {
    start_us: Micros,
    received: AtomicI64,
    /// A replacement is being fetched: the reader keeps only the fragments it needs.
    hold: AtomicBool,
}

impl LiveProgress {
    /// Whether the contiguous received fragments contain this point on the movie timeline.
    pub fn covers(&self, position_us: Micros) -> bool {
        self.0.start_us <= position_us && position_us < self.received_until_us()
    }

    /// End of the last fragment received from the host, in movie microseconds.
    pub fn received_until_us(&self) -> Micros {
        self.0.received.load(Ordering::Relaxed)
    }

    /// While a replacement tier is being fetched, stop asking the host for fragments beyond the
    /// next one: the link is better spent on the replacement. Release when it is over.
    pub fn set_hold(&self, hold: bool) {
        self.0.hold.store(hold, Ordering::Relaxed);
    }
}

impl LiveMovieReader {
    /// Keep `READ_AHEAD` fragment requests outstanding.
    fn prefetch(&mut self) -> io::Result<()> {
        let wanted = if self.progress.0.hold.load(Ordering::Relaxed) {
            1
        } else {
            READ_AHEAD
        };
        while self.next.len() < wanted {
            let (reply, answer) = blocking::sync_channel(1);
            if let Err(error) = self.demand.try_send(reply) {
                return if self.next.is_empty() {
                    Err(io::Error::other(error))
                } else {
                    Ok(())
                };
            }
            self.next.push_back(answer);
        }
        Ok(())
    }

    /// Receive progress for the playable-buffer estimate.
    pub fn progress(&self) -> LiveProgress {
        self.progress.clone()
    }

    /// Abort the network task and any blocking read at decoder teardown.
    pub fn canceller(&self) -> ReadCanceller {
        self.cancelled.clone()
    }
}

impl Drop for LiveMovieReader {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Read for LiveMovieReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.cancelled.is_cancelled() {
            self.task.abort();
            return Err(io::Error::other("movie read cancelled"));
        }
        if buf.is_empty() || self.eof {
            return Ok(0);
        }
        let bytes = if self.init.has_remaining() {
            &mut self.init
        } else {
            &mut self.fragment
        };
        if bytes.has_remaining() {
            let len = bytes.len().min(buf.len());
            bytes.copy_to_slice(&mut buf[..len]);
            return Ok(len);
        }
        let answer = self
            .next
            .pop_front()
            .ok_or_else(|| io::Error::other("movie stream ended"))?;
        loop {
            match answer.recv_timeout(READ_POLL) {
                Ok(Ok(Some(chunk))) => {
                    self.fragment = chunk.fragment;
                    let _ = self.prefetch();
                    let len = self.fragment.len().min(buf.len());
                    self.fragment.copy_to_slice(&mut buf[..len]);
                    return Ok(len);
                }
                Ok(Ok(None)) => {
                    self.eof = true;
                    return Ok(0);
                }
                Ok(Err(error)) => return Err(error),
                Err(blocking::RecvTimeoutError::Timeout) if !self.cancelled.is_cancelled() => {}
                Err(_) => {
                    self.task.abort();
                    return Err(io::Error::other("movie stream ended or was cancelled"));
                }
            }
        }
    }
}

async fn next_chunk(
    end: impl Future<Output = Result<MovieEnd>>,
    data: &mut mpsc::Receiver<Chunk>,
) -> Result<Option<Chunk>> {
    within(RANGE_TIMEOUT, "movie fragment", async {
        tokio::select! {
            biased;
            status = end => match status? {
                MovieEnd::Eof => Ok(None),
                end => Err(Error::Movie(end)),
            },
            chunk = data.recv() => Ok(Some(chunk.ok_or(Error::Closed)?)),
        }
    })
    .await
}

pub(crate) async fn read_movie_chunk(movie: &GuestMovie, stream: &mut RecvStream) -> Result<()> {
    within(RANGE_TIMEOUT, "movie fragment", async {
        let mut header = [0; 16];
        AsyncReadExt::read_exact(stream, &mut header).await?;
        let raw = u64::from_be_bytes(header[..8].try_into().expect("movie token"));
        let (token, seq) = (raw & ((1 << super::SEQ_SHIFT) - 1), raw >> super::SEQ_SHIFT);
        let init =
            u32::from_be_bytes(header[8..12].try_into().expect("initialization size")) as usize;
        let size = u32::from_be_bytes(header[12..].try_into().expect("movie size")) as usize;
        if init > MAX_MOVIE_INIT || !(1..=MAX_MOVIE_CHUNK).contains(&size) {
            return Err(ProtocolError::Invalid("movie chunk length").into());
        }
        let destination = movie
            .0
            .streams
            .lock()
            .expect("movie streams")
            .get(&token)
            .cloned()
            .ok_or(Error::Movie(MovieEnd::Unavailable))?;
        let start = Instant::now();
        let mut bytes = vec![0; init + size];
        read_counted(stream, &mut bytes, Some(&movie.0.stats), true).await?;
        require_end(stream).await?;
        if init + size >= 16_384 {
            movie.0.stats.record(init + size, start.elapsed(), 1);
        }
        tracing::info!(target: "kinora::tier", bytes = init + size, ms = start.elapsed().as_millis() as u64, "fragment received");
        let bytes = Bytes::from(bytes);
        let chunk = Chunk {
            init: bytes.slice(..init),
            fragment: bytes.slice(init..),
            seq,
        };
        destination.try_send(chunk).map_err(queue_error)?;
        Ok(())
    })
    .await
}
