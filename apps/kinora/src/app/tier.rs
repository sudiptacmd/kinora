//! Guest quality switching: the app side of the per-viewer ladder (W5).
//!
//! `GuestMovie` decides (Auto from goodput and buffer, or the viewer's choice, within the host's
//! cap) and fetches the first fragment of the chosen tier. This module hands the new byte source
//! to the engine, which pre-rolls a second sandboxed decoder and takes over at the keyframe
//! boundary while the old one keeps playing. Original is just another source: a fresh seekable
//! range reader.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use iced::Task;
use kinora_core::rt::Tier;
use kinora_together::GuestHandle;
use kinora_together::rt::movie::{
    GuestMovie, HOST_PACED_BUFFER, LinkEstimator, LiveProgress, MovieSwitch, ORIGINAL_PACED_BUFFER,
    PendingMovie, StartPlan,
};

use super::together::Msg;
use super::{App, Message};
use crate::engine::{LiveOpen, SwitchEvent, SwitchSource, SwitchSpec};

/// A prepared switch travelling through a (clonable) UI message.
pub type Slot = Arc<Mutex<Option<Result<PendingMovie, String>>>>;
/// How to open the movie after joining, likewise.
pub type PlanSlot = Arc<Mutex<Option<Result<StartPlan, String>>>>;

/// Below this much buffered playback a switch asks the host for its fragment ahead of prefetch.
const URGENT_BUFFER: Duration = Duration::from_secs(6);
/// How long to wait before asking again after a switch failed.
const RETRY_AFTER: Duration = Duration::from_secs(4);
/// A switch that has not taken over after this long is abandoned.
const GIVE_UP: Duration = Duration::from_secs(15);

#[derive(Default)]
pub struct TierState {
    next_id: u64,
    inflight: bool,
    staged: Option<Staged>,
    /// Receive progress of the tier stream that is playing, if any.
    live: Option<LiveProgress>,
    /// Host epoch of the tier stream that is playing.
    epoch: Option<u64>,
    /// The ladder has decided at least once (Original counts).
    started: bool,
    sampled: Option<Instant>,
    retry_at: Option<Instant>,
    /// When the switch in flight began (to give up on one a congested link cannot finish).
    since: Option<Instant>,
    /// The switch being prepared, so a result that arrives after giving up is ignored.
    request: Option<MovieSwitch>,
    /// Arrival rate of the movie bytes, so a collapsed link shows within a second or two.
    link: LinkEstimator,
    /// The tier the room was joined on, until the player confirms it opened.
    opening: Option<Opening>,
    /// When the join finished (to report how long the movie took to start).
    pub(super) join_started: Option<Instant>,
    /// Playhead at the last tick, to notice a jump (sync seek, host seek).
    last_playhead: Option<(Instant, i64)>,
    /// After a jump the caches are empty and the link idle: no decisions until it settles.
    quiet_until: Option<Instant>,
    /// A live tier opened ahead of the host: hold the first frame until the host reaches it.
    pub(super) hold_until: Option<i64>,
}

/// A tier opened as the first source, waiting for the player to take it up.
struct Opening {
    pending: PendingMovie,
    live: LiveProgress,
}

struct Staged {
    id: u64,
    request: MovieSwitch,
    pending: PendingMovie,
    live: Option<LiveProgress>,
}

impl TierState {
    /// The original file is playing (no transcoded tier, none being taken over).
    pub fn is_original(&self) -> bool {
        self.live.is_none() && self.staged.is_none()
    }
}

impl App {
    /// Drop everything about the previous stream (room left or a new one opened).
    pub(super) fn tier_reset(&mut self) {
        self.tg.tier = TierState::default();
    }

    /// A guest that streams the movie: measure the link and pick how to open it before anything
    /// is played. None when there is no ladder to choose from (the original opens at once).
    pub(super) fn tier_plan_start(&mut self) -> Option<Task<Message>> {
        if !kinora_media::remote::enabled() {
            return None;
        }
        let movie = self.guest_movie()?;
        let host_pos = self.tg.guest.as_ref()?.host_position_us().unwrap_or(0);
        let generation = self.tg.generation;
        Some(Task::perform(
            async move {
                let plan = movie
                    .plan_start(host_pos)
                    .await
                    .map_err(|error| error.to_string());
                Arc::new(Mutex::new(Some(plan)))
            },
            move |slot| Message::Together(Msg::StartPlanned(generation, slot)),
        ))
    }

    /// The link has been measured: open the movie on the tier that fits, or the original.
    pub(super) fn tier_start_planned(&mut self, generation: u64, slot: PlanSlot) -> Task<Message> {
        let plan = slot
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
            .unwrap_or_else(|| Err("cancelled".into()));
        if generation != self.tg.generation || self.tg.remote.is_none() {
            // Left the room while measuring.
            return Task::none();
        }
        let name = self
            .tg
            .guest
            .as_ref()
            .map(|guest| guest.file_meta().name.clone())
            .unwrap_or_default();
        match plan {
            Ok(StartPlan::Tier {
                mut pending,
                link_bps,
            }) => {
                if let (Some(reader), Some(guest), Some(remote)) = (
                    pending.reader.take(),
                    self.tg.guest.as_ref(),
                    self.tg.remote.as_mut(),
                ) {
                    tracing::info!(
                        target: "kinora::tier",
                        tier = ?pending.start.tier,
                        link_kbps = link_bps / 1000,
                        start_us = pending.start.start_us,
                        elapsed_ms = self.tg.tier.join_started.map(|t| t.elapsed().as_millis() as u64),
                        "joining on a quality tier"
                    );
                    let live = reader.progress();
                    remote.canceller = Some(reader.canceller());
                    remote.live = Some(LiveOpen {
                        start_us: pending.start.start_us,
                        duration_us: guest.file_meta().duration_us,
                        reader: Box::new(reader),
                    });
                    self.tg.tier.hold_until = Some(pending.start.start_us);
                    self.tg.tier.opening = Some(Opening { pending, live });
                }
            }
            Ok(StartPlan::Original) => {}
            Err(error) => {
                tracing::warn!(%error, "could not start on a quality tier; opening the original")
            }
        }
        self.open_joined_stream(&name)
    }

    /// True while a freshly joined guest waits for the host to reach its first frame.
    pub(super) fn tier_holding(&mut self) -> bool {
        let Some(hold) = self.tg.tier.hold_until else {
            return false;
        };
        let reached = self
            .tg
            .guest
            .as_ref()
            .and_then(|guest| guest.host_position_us())
            .is_none_or(|host| host.saturating_add(60_000) >= hold);
        if reached {
            self.tg.tier.hold_until = None;
        }
        !reached
    }

    /// The player opened the source the join chose: tell the ladder which tier is playing.
    pub(super) fn tier_on_opened(&mut self) {
        let Some(opening) = self.tg.tier.opening.take() else {
            return;
        };
        let Some(movie) = self.guest_movie() else {
            return;
        };
        let epoch = opening.pending.start.epoch;
        self.tg.tier.started = true;
        self.tg.tier.epoch = Some(epoch);
        self.tg.tier.live = Some(opening.live);
        match movie.commit(&opening.pending) {
            Ok(true) => tracing::info!(
                target: "kinora::tier",
                tier = ?opening.pending.start.tier,
                elapsed_ms = self.tg.tier.join_started.map(|t| t.elapsed().as_millis() as u64),
                "started on a quality tier"
            ),
            _ => movie.recover(),
        }
    }

    /// The player could not open the tier chosen at join: fall back to the original.
    pub(super) fn tier_open_failed(&mut self) -> bool {
        let Some(opening) = self.tg.tier.opening.take() else {
            return false;
        };
        if let Some(movie) = self.guest_movie() {
            movie.reject(opening.pending.request());
        }
        self.tg.fallback_original = true;
        true
    }

    /// Run on every guest tick: finish switches, feed the ladder, start the next switch.
    pub(super) fn tier_tick(&mut self) -> Task<Message> {
        let Some(movie) = self.guest_movie() else {
            return Task::none();
        };
        let now = Instant::now();
        let mut events = Vec::new();
        self.engine.poll_switch(&mut events);
        for event in events {
            self.tier_event(&movie, event, now);
        }
        let Some(state) = movie.state() else {
            return Task::none();
        };
        if self
            .tg
            .tier
            .since
            .is_some_and(|t| now.duration_since(t) > GIVE_UP)
        {
            // A congested link cannot finish this switch: forget it so the ladder can pick again.
            tracing::warn!("quality switch timed out");
            if let Some(request) = self.tg.tier.request.take() {
                movie.reject(request);
            }
            if self.tg.tier.staged.take().is_some() {
                self.engine.cancel_switch();
            }
            self.tg.tier.inflight = false;
            self.tg.tier.since = None;
        }
        if self.tg.tier.staged.is_some() && state.pending.is_none() {
            // The viewer's choice, the host's cap or the host's position changed underneath it.
            self.engine.cancel_switch();
            self.tg.tier.staged = None;
            self.tg.tier.since = None;
        }
        let playhead = self.engine.position();
        if self.tg.tier.last_playhead.is_none() && !self.tg.tier.started {
            // Just opened: the first blocks are still arriving and the host's position not applied.
            self.tg.tier.quiet_until = Some(now + Duration::from_secs(5));
        }
        if let Some((at, before)) = self.tg.tier.last_playhead.replace((now, playhead)) {
            let expected = now.duration_since(at).as_micros() as i64;
            if (playhead - before - expected).abs() > 1_500_000 {
                self.tg.tier.link.reset();
                self.tg.tier.quiet_until = Some(now + Duration::from_secs(4));
            }
        }
        let Some((buffer, goodput, received, active)) = self.tier_buffer(playhead) else {
            return Task::none();
        };
        if let Some(guest) = &self.tg.guest {
            guest.set_playback_buffer(buffer);
        }
        if self.tg.ticks.is_multiple_of(5) {
            tracing::info!(
                target: "kinora::tier",
                tier = ?state.current,
                pending = ?state.pending,
                choice = ?state.choice,
                buffer_s = buffer.map(|b| b.as_secs_f32()),
                goodput_kbps = goodput / 1000,
                position_s = playhead as f64 / 1e6,
                "quality"
            );
        }
        self.tg.tier.link.observe(now, received, active);
        let elapsed = self
            .tg
            .tier
            .sampled
            .replace(now)
            .map_or(Duration::ZERO, |last| now.saturating_duration_since(last));
        let tier = &self.tg.tier;
        if tier.quiet_until.is_some_and(|until| now < until) {
            return Task::none();
        }
        let switching = tier.inflight || tier.staged.is_some();
        if let Some(live) = &tier.live {
            live.set_hold(switching);
        }
        movie.hold_original(switching && tier.live.is_none());
        if tier.inflight
            || tier.staged.is_some()
            || tier.retry_at.is_some_and(|at| now < at)
            || (goodput == 0 && !tier.started)
        {
            return Task::none();
        }
        // Stalls count as low-buffer time too: a starved player must be able to step down.
        let sample = self
            .playing()
            .then_some(buffer.map(|buffer| (elapsed.min(Duration::from_secs(2)), buffer)))
            .flatten();
        let paced_above = if state.current == Tier::Original {
            ORIGINAL_PACED_BUFFER
        } else {
            HOST_PACED_BUFFER
        };
        let slow_arrival = match (state.current, self.tg.guest.as_ref()) {
            (Tier::Original, Some(guest)) => {
                let meta = guest.file_meta();
                if meta.duration_us > 0 {
                    (meta.size as f64 * 8.0 / (meta.duration_us as f64 / 1e6) * 0.45) as u64
                } else {
                    0
                }
            }
            _ => 0,
        };
        let goodput = self
            .tg
            .tier
            .link
            .goodput(now, goodput, buffer, paced_above, slow_arrival);
        let Some(switch) = movie.update_with_goodput(playhead, sample, goodput) else {
            return Task::none();
        };
        self.tg.tier.inflight = true;
        self.tg.tier.request = Some(switch);
        self.tg.tier.since = Some(now);
        // Going down is urgent whatever is buffered: the link is what is failing, and the host
        // must put the replacement ahead of the tier that is about to be dropped.
        let urgent =
            buffer.is_none_or(|buffer| buffer < URGENT_BUFFER) || switch.tier < state.current;
        Task::perform(
            async move {
                let result = movie
                    .prepare(switch, urgent)
                    .await
                    .map_err(|error| error.to_string());
                Arc::new(Mutex::new(Some(result)))
            },
            move |slot| Message::Together(Msg::TierReady(switch, slot)),
        )
    }

    /// Playable time buffered ahead of the playhead and the measured goodput (bits per second).
    fn tier_buffer(&self, playhead: i64) -> Option<(Option<Duration>, u64, u64, u64)> {
        let guest = self.tg.guest.as_ref()?;
        let quality = guest.quality();
        let buffer = match &self.tg.tier.live {
            Some(progress) => Some(Duration::from_micros(
                (progress.received_until_us() - playhead).max(0) as u64,
            )),
            None => {
                let meta = guest.file_meta();
                (meta.duration_us > 0 && meta.size > 0)
                    .then(|| meta.size as f64 * 8.0 / (meta.duration_us as f64 / 1e6))
                    // The range reader keeps only a short read-ahead, so its buffer says little
                    // while the link is much faster than the movie.
                    .filter(|bps| quality.download_bps as f64 <= bps * 3.0)
                    .map(|bps| {
                        Duration::from_secs_f64(quality.buffered_ahead_bytes as f64 * 8.0 / bps)
                    })
            }
        };
        Some((
            buffer,
            quality.download_bps,
            quality.received_bytes,
            quality.active_bps,
        ))
    }

    fn tier_event(&mut self, movie: &GuestMovie, event: SwitchEvent, now: Instant) {
        match event {
            SwitchEvent::Committed(id) => {
                self.tg.tier.since = None;
                let Some(staged) = self.tg.tier.staged.take().filter(|s| s.id == id) else {
                    return;
                };
                match movie.commit(&staged.pending) {
                    Ok(true) => {
                        self.tg.tier.started = true;
                        self.tg.tier.epoch =
                            staged.live.is_some().then_some(staged.pending.start.epoch);
                        self.tg.tier.live = staged.live;
                        tracing::info!(tier = ?staged.pending.start.tier, start_us = staged.pending.start.start_us, "quality switched");
                    }
                    _ => {
                        // The player moved to a source the ladder no longer wants.
                        self.tg.tier.live = staged.live;
                        movie.recover();
                    }
                }
            }
            SwitchEvent::Failed(id, error) => {
                tracing::warn!(%error, "quality switch failed");
                self.tg.tier.since = None;
                if let Some(staged) = self.tg.tier.staged.take().filter(|s| s.id == id) {
                    movie.reject(staged.request);
                }
                self.tg.tier.retry_at = Some(now + RETRY_AFTER);
            }
            SwitchEvent::LiveFailed(error) => {
                tracing::warn!(%error, "live quality tier failed; reopening");
                movie.recover();
                self.tg.tier.live = None;
                self.tg.tier.retry_at = Some(now + Duration::from_secs(1));
            }
        }
    }

    /// The first fragment of the requested tier arrived (or the request failed).
    pub(super) fn tier_ready(&mut self, request: MovieSwitch, slot: Slot) {
        let Some(movie) = self.guest_movie() else {
            return;
        };
        if self.tg.tier.request != Some(request) {
            // Gave up on this one while it was in flight.
            movie.reject(request);
            return;
        }
        self.tg.tier.inflight = false;
        self.tg.tier.request = None;
        tracing::info!(target: "kinora::tier", tier = ?request.tier, waited_ms = self.tg.tier.since.map(|t| t.elapsed().as_millis() as u64), "first fragment ready");
        let result = slot
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
            .unwrap_or_else(|| Err("cancelled".into()));
        let mut pending = match result {
            Ok(pending) => pending,
            Err(error) => {
                tracing::warn!(%error, tier = ?request.tier, "quality switch not prepared");
                movie.reject(request);
                self.tg.tier.since = None;
                self.tg.tier.retry_at = Some(Instant::now() + RETRY_AFTER);
                return;
            }
        };
        let tier = pending.start.tier;
        if tier == Tier::Original && self.tg.tier.live.is_none() {
            // Already playing the original: only tell the host.
            self.tg.tier.since = None;
            if movie.commit(&pending).unwrap_or(false) {
                self.tg.tier.started = true;
                self.tg.tier.epoch = None;
            }
            return;
        }
        let Some(guest) = &self.tg.guest else {
            movie.reject(request);
            return;
        };
        let (source, live, cancel) = match pending.reader.take() {
            Some(reader) => {
                let cancel = reader.canceller();
                let progress = reader.progress();
                (SwitchSource::Live(Box::new(reader)), Some(progress), cancel)
            }
            None => {
                let Some(file) = original_reader(guest) else {
                    movie.reject(request);
                    return;
                };
                let cancel = file.canceller();
                let meta = guest.file_meta();
                (
                    SwitchSource::Reader {
                        size: file.len(),
                        name: Some(meta.name.clone()),
                        reader: Box::new(file),
                    },
                    None,
                    cancel,
                )
            }
        };
        let jump = self
            .tg
            .tier
            .epoch
            .is_some_and(|epoch| epoch != pending.start.epoch);
        self.tg.tier.next_id += 1;
        let id = self.tg.tier.next_id;
        self.engine.switch_source(SwitchSpec {
            id,
            source,
            start_us: pending.start.start_us,
            jump,
            cancel: Some(Box::new(move || cancel.cancel())),
        });
        self.tg.tier.staged = Some(Staged {
            id,
            request,
            pending,
            live,
        });
    }
}

fn original_reader(guest: &GuestHandle) -> Option<kinora_together::RemoteFile> {
    guest.fresh_original()
}
