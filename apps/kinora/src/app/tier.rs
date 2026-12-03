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
use kinora_together::rt::movie::{GuestMovie, LiveProgress, MovieSwitch, PendingMovie};

use super::together::Msg;
use super::{App, Message};
use crate::engine::{SwitchEvent, SwitchSource, SwitchSpec};

/// A prepared switch travelling through a (clonable) UI message.
pub type Slot = Arc<Mutex<Option<Result<PendingMovie, String>>>>;

/// Below this much buffered playback a switch asks the host for its fragment ahead of prefetch.
const URGENT_BUFFER: Duration = Duration::from_secs(6);
/// How long to wait before asking again after a switch failed.
const RETRY_AFTER: Duration = Duration::from_secs(4);
/// A switch that has not taken over after this long is abandoned.
const GIVE_UP: Duration = Duration::from_secs(8);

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
    /// Last receive progress of the live tier, for the delivery rate.
    last_progress: Option<(Instant, i64)>,
    /// Media seconds received per second of wall time, smoothed.
    delivery: f64,
    last_bytes: Option<(Instant, u64)>,
    arrival_bps: u64,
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
        let Some((buffer, goodput, received)) = self.tier_buffer(playhead) else {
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
        let elapsed = self
            .tg
            .tier
            .sampled
            .replace(now)
            .map_or(Duration::ZERO, |last| now.saturating_duration_since(last));
        let tier = &self.tg.tier;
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
        let goodput = self.tier_goodput(&movie, state.current, buffer, goodput, received, now);
        let Some(switch) = movie.update_with_goodput(playhead, sample, goodput) else {
            return Task::none();
        };
        self.tg.tier.inflight = true;
        self.tg.tier.request = Some(switch);
        self.tg.tier.since = Some(now);
        let urgent = buffer.is_none_or(|buffer| buffer < URGENT_BUFFER);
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
    fn tier_buffer(&self, playhead: i64) -> Option<(Option<Duration>, u64, u64)> {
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
        Some((buffer, quality.download_bps, quality.received_bytes))
    }

    /// The measured goodput only changes when a block completes, so on a link that just
    /// collapsed it stays high for a while. While the buffer is low, how fast the live tier is
    /// really arriving (media seconds per second times its bitrate) is the better number.
    fn tier_goodput(
        &mut self,
        movie: &GuestMovie,
        current: Tier,
        buffer: Option<Duration>,
        measured: u64,
        received: u64,
        now: Instant,
    ) -> u64 {
        // Real arrival rate over the last few seconds, whatever is being fetched.
        let arrival = match self.tg.tier.last_bytes {
            Some((at, bytes)) if now.duration_since(at) >= Duration::from_secs(3) => {
                self.tg.tier.last_bytes = Some((now, received));
                let rate = received.saturating_sub(bytes) as f64 * 8.0
                    / now.duration_since(at).as_secs_f64();
                self.tg.tier.arrival_bps = rate as u64;
                Some(self.tg.tier.arrival_bps)
            }
            Some(_) => Some(self.tg.tier.arrival_bps).filter(|r| *r > 0),
            None => {
                self.tg.tier.last_bytes = Some((now, received));
                None
            }
        };
        // Only a player that is actually waiting for data is limited by the link.
        let measured = match (arrival, buffer) {
            (Some(rate), Some(buffer)) if buffer < Duration::from_secs(2) && rate > 0 => {
                measured.min(rate)
            }
            _ => measured,
        };
        let Some(progress) = self
            .tg
            .tier
            .live
            .as_ref()
            .map(LiveProgress::received_until_us)
        else {
            self.tg.tier.last_progress = None;
            return measured;
        };
        let last = self.tg.tier.last_progress.replace((now, progress));
        if let Some((at, before)) = last {
            let wall = now.duration_since(at).as_secs_f64();
            if wall > 0.0 {
                let ratio = (progress - before) as f64 / 1e6 / wall;
                self.tg.tier.delivery = self.tg.tier.delivery * 0.6 + ratio * 0.4;
            }
        }
        let bitrate = movie
            .subscribe()
            .borrow()
            .as_ref()
            .and_then(|catalog| catalog.tiers.iter().find(|t| t.tier == current))
            .and_then(|t| t.bitrate_bps.as_ref().ok().copied());
        match (bitrate, buffer) {
            (Some(bps), Some(buffer))
                if buffer < Duration::from_secs(4) && self.tg.tier.delivery < 0.95 =>
            {
                measured.min((bps as f64 * self.tg.tier.delivery) as u64)
            }
            _ => measured,
        }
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
