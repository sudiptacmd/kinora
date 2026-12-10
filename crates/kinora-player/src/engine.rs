//! UI-facing player handle and the worker that owns decoding and audio output.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use kinora_audio::{
    AudioOutput, AudioProducer, PushOutcome, Resampler, StretchFeeder, remap_channels,
};
use kinora_core::{
    AudioChunk, Command, Event, MasterClock, MediaInfo, Micros, PlaybackState, SharedAudioParams,
    TrackKind, VideoFrame,
};
use kinora_media::{AudioTarget, InterruptHandle, Pipeline, PipelineEvent, open_source};

use crate::subs_feed::{SubBatch, SubFeed};

/// A gap this long between presented frames while playing is logged as a stall.
const STALL_LOG: Duration = Duration::from_millis(500);
/// Retry promptly while waiting for the decoder or refilling a nearly empty audio ring.
const PLAYBACK_RETRY: Duration = Duration::from_millis(4);
/// Keep checking device state and feeding audio during gaps between video frames.
const PLAYBACK_MAX_WAIT: Duration = Duration::from_millis(20);

mod switch;
mod tracks;

use switch::{PendingSwitch, Prepared};
pub use switch::{SwitchEvent, SwitchSource, SwitchSpec};

/// A transcoded tier opened as the very first source (a guest joining on a slow link): a
/// sequential fragmented MP4 stream that starts at `start_us` on the movie timeline.
pub struct LiveOpen {
    pub reader: Box<dyn std::io::Read + Send>,
    pub start_us: Micros,
    /// Length of the whole movie; the stream itself does not know it.
    pub duration_us: Micros,
}

impl std::fmt::Debug for LiveOpen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveOpen")
            .field("start_us", &self.start_us)
            .field("duration_us", &self.duration_us)
            .finish_non_exhaustive()
    }
}

pub trait Engine: std::fmt::Debug {
    fn open(&mut self, path: &Path);
    /// Open a media source that is read through `reader` (Watch Together stream mode). `path` is
    /// only a display name. `cancel` aborts blocked reads and runs when the media is closed or replaced.
    fn open_reader(
        &mut self,
        _path: &Path,
        _reader: ReaderSource,
        _cancel: Option<Box<dyn Fn() + Send>>,
    ) {
    }
    /// Open a live transcoded tier as the first source (see [`LiveOpen`]). `cancel` aborts blocked
    /// reads and runs when the media is closed or replaced.
    fn open_live(&mut self, _path: &Path, _live: LiveOpen, _cancel: Option<Box<dyn Fn() + Send>>) {}
    fn close(&mut self);
    /// Replace the playing source without interrupting playback (Watch Together quality tiers).
    fn switch_source(&mut self, _spec: SwitchSpec) {}
    /// Open the audio output again on the device chosen in `voicehub` (Watch Together output
    /// picker) so the change is heard now, not at the next file.
    fn reopen_audio(&mut self) {}
    /// Abandon a switch that was requested but has not taken over yet.
    fn cancel_switch(&mut self) {}
    /// Progress of requested switches since the last call.
    fn poll_switch(&mut self, _out: &mut Vec<SwitchEvent>) {}
    fn command(&mut self, cmd: Command);
    fn position(&self) -> Micros;
    /// End of the buffered range, if known.
    fn buffered(&self) -> Option<Micros> {
        None
    }
    fn frames(&self) -> &FrameFeed;
    /// A network read has stalled (rebuffering).
    fn buffering(&self) -> bool {
        false
    }
    fn poll_events(&mut self, out: &mut Vec<Event>);
    /// Audio delay in microseconds (positive: audio is heard later).
    fn set_audio_delay(&mut self, _us: Micros) {}
    /// New embedded subtitle events since the last call.
    fn poll_subtitles(&mut self) -> Option<SubBatch> {
        None
    }
}

#[derive(Debug, Clone)]
pub struct Wake(pub async_channel::Receiver<()>);

impl std::hash::Hash for Wake {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        // The application has one wake channel for its entire lifetime.
        state.write_u8(0);
    }
}

/// A seekable byte source and its size, used instead of a file path.
pub type ReaderSource = (Box<dyn kinora_media::ReadSeek + Send>, Option<u64>);

enum Request {
    Open {
        session: u64,
        revision: u64,
        path: PathBuf,
        interrupt: InterruptHandle,
        reader: Option<ReaderSource>,
        live: Option<LiveOpen>,
    },
    Close,
    Switch {
        session: u64,
        spec: SwitchSpec,
    },
    CancelSwitch,
    ReopenAudio,
    Control {
        revision: u64,
        command: Command,
    },
}

#[derive(Debug, Default)]
struct FrameSlot {
    session: u64,
    revision: u64,
    serial: u64,
    frame: Option<Arc<VideoFrame>>,
    visible: bool,
    position_updates: bool,
}

/// Latest video frame, shared with the retained shader widget. Drawing does not send an app
/// message or rebuild the UI. A seek rejects stale arrivals while keeping the last picture.
#[derive(Debug, Clone)]
pub struct FrameFeed {
    slot: Arc<Mutex<FrameSlot>>,
    redraw: async_channel::Sender<()>,
}

impl FrameFeed {
    pub fn set_ui_activity(&self, visible: bool, position_updates: bool) {
        let mut slot = self.slot.lock().unwrap_or_else(|error| error.into_inner());
        slot.visible = visible;
        slot.position_updates = position_updates;
    }

    fn wants_position_updates(&self) -> bool {
        let slot = self.slot.lock().unwrap_or_else(|error| error.into_inner());
        slot.position_updates
    }

    fn select(&self, session: u64, revision: u64) {
        let mut slot = self.slot.lock().unwrap_or_else(|error| error.into_inner());
        if slot.session != session {
            slot.frame = None;
        }
        slot.session = session;
        slot.revision = revision;
    }

    fn publish(&self, session: u64, revision: u64, frame: VideoFrame) -> bool {
        let mut slot = self.slot.lock().unwrap_or_else(|error| error.into_inner());
        if slot.session != session || slot.revision != revision {
            return false;
        }
        let first = slot.frame.is_none();
        slot.serial += 1;
        let previous = slot.frame.replace(Arc::new(frame));
        let visible = slot.visible;
        drop(slot);
        if visible {
            let _ = self.redraw.try_send(());
        }
        drop(previous);
        first
    }

    pub fn snapshot(&self) -> (u64, Option<Arc<VideoFrame>>) {
        let slot = self.slot.lock().unwrap_or_else(|error| error.into_inner());
        (slot.serial, slot.frame.clone())
    }
}

#[derive(Debug)]
pub struct RealEngine {
    clock: Arc<MasterClock>,
    params: Arc<SharedAudioParams>,
    wake: async_channel::Sender<()>,
    requests: Option<crossbeam_channel::Sender<Request>>,
    events: Receiver<(u64, Event)>,
    event_tx: Sender<(u64, Event)>,
    frame: FrameFeed,
    subs: SubFeed,
    buffering: Arc<AtomicBool>,
    session: u64,
    revision: u64,
    local_events: Vec<Event>,
    open_interrupt: InterruptHandle,
    reader_cancel: Option<CancelHook>,
    switch_events: Receiver<SwitchEvent>,
    switch_event_tx: Sender<SwitchEvent>,
    /// Cancels the reader of a requested switch: kept until it takes over or fails.
    switch_cancel: Option<(u64, CancelHook)>,
}

struct CancelHook(Box<dyn Fn() + Send>);

impl std::fmt::Debug for CancelHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CancelHook")
    }
}

impl RealEngine {
    pub fn new(wake: async_channel::Sender<()>, redraw: async_channel::Sender<()>) -> Self {
        let (event_tx, events) = mpsc::channel();
        let (switch_event_tx, switch_events) = mpsc::channel();
        Self {
            clock: Arc::new(MasterClock::new()),
            params: SharedAudioParams::new(),
            wake,
            requests: None,
            events,
            event_tx,
            frame: FrameFeed {
                slot: Arc::default(),
                redraw,
            },
            subs: SubFeed::default(),
            buffering: Arc::new(AtomicBool::new(false)),
            session: 0,
            revision: 0,
            local_events: Vec::new(),
            open_interrupt: InterruptHandle::new(),
            reader_cancel: None,
            switch_events,
            switch_event_tx,
            switch_cancel: None,
        }
    }

    fn drop_switch_cancel(&mut self) {
        if let Some((_, CancelHook(cancel))) = self.switch_cancel.take() {
            cancel();
        }
    }

    fn cancel_reader(&mut self) {
        if let Some(CancelHook(cancel)) = self.reader_cancel.take() {
            cancel();
        }
    }

    fn send(&mut self, request: Request) {
        if self.requests.is_none() {
            let (tx, rx) = crossbeam_channel::unbounded();
            let (prep_tx, prep_rx) = crossbeam_channel::unbounded();
            let (voice_wake_tx, voice_wake_rx) = crossbeam_channel::bounded(1);
            let worker = Worker {
                prep_tx,
                prep_rx,
                voice_wake_tx,
                voice_wake_rx,
                switch: None,
                last_publish: None,
                last_lag_log: None,
                switch_events: self.switch_event_tx.clone(),
                clock: Arc::clone(&self.clock),
                params: Arc::clone(&self.params),
                wake: self.wake.clone(),
                events: self.event_tx.clone(),
                frame: self.frame.clone(),
                subs: self.subs.clone(),
                buffering: Arc::clone(&self.buffering),
                session_id: 0,
                revision: 0,
                session: None,
                state: PlaybackState::Idle,
                suspend_audio_at: None,
                last_position_event: Instant::now(),
            };
            match std::thread::Builder::new()
                .name("kinora-player".into())
                .spawn(move || worker.run(rx))
            {
                Ok(_) => self.requests = Some(tx),
                Err(err) => {
                    self.local_events
                        .push(Event::StateChanged(PlaybackState::Error));
                    self.local_events.push(Event::Error(err.to_string()));
                    return;
                }
            }
        }
        if self
            .requests
            .as_ref()
            .is_some_and(|tx| tx.send(request).is_err())
        {
            self.requests = None;
            self.local_events
                .push(Event::StateChanged(PlaybackState::Error));
            self.local_events
                .push(Event::Error("Playback worker stopped unexpectedly.".into()));
        }
    }
}

impl RealEngine {
    fn open_with(
        &mut self,
        path: &Path,
        reader: Option<ReaderSource>,
        live: Option<LiveOpen>,
        cancel: Option<Box<dyn Fn() + Send>>,
    ) {
        self.cancel_reader();
        self.drop_switch_cancel();
        self.reader_cancel = cancel.map(CancelHook);
        self.open_interrupt.interrupt();
        self.open_interrupt = InterruptHandle::new();
        self.session += 1;
        self.revision += 1;
        self.frame.select(self.session, self.revision);
        self.subs.select(self.session);
        self.send(Request::Open {
            session: self.session,
            revision: self.revision,
            path: path.to_owned(),
            interrupt: self.open_interrupt.clone(),
            reader,
            live,
        });
    }
}

impl Engine for RealEngine {
    fn open(&mut self, path: &Path) {
        self.open_with(path, None, None, None);
    }

    fn open_live(&mut self, path: &Path, live: LiveOpen, cancel: Option<Box<dyn Fn() + Send>>) {
        self.open_with(path, None, Some(live), cancel);
    }

    fn open_reader(
        &mut self,
        path: &Path,
        reader: ReaderSource,
        cancel: Option<Box<dyn Fn() + Send>>,
    ) {
        self.open_with(path, Some(reader), None, cancel);
    }

    fn switch_source(&mut self, mut spec: SwitchSpec) {
        self.drop_switch_cancel();
        if let Some(cancel) = spec.cancel.take() {
            self.switch_cancel = Some((spec.id, CancelHook(cancel)));
        }
        let session = self.session;
        self.send(Request::Switch { session, spec });
    }

    fn reopen_audio(&mut self) {
        if self.requests.is_some() {
            self.send(Request::ReopenAudio);
        }
    }

    fn cancel_switch(&mut self) {
        self.drop_switch_cancel();
        if self.requests.is_some() {
            self.send(Request::CancelSwitch);
        }
    }

    fn poll_switch(&mut self, out: &mut Vec<SwitchEvent>) {
        for event in self.switch_events.try_iter().collect::<Vec<_>>() {
            match &event {
                SwitchEvent::Committed(id) => {
                    if let Some((staged, hook)) = self.switch_cancel.take()
                        && staged == *id
                    {
                        // The old source is gone: abort whatever it still has in flight.
                        self.cancel_reader();
                        self.reader_cancel = Some(hook);
                    }
                }
                SwitchEvent::Failed(id, _) => {
                    if self
                        .switch_cancel
                        .as_ref()
                        .is_some_and(|(staged, _)| staged == id)
                    {
                        self.drop_switch_cancel();
                    }
                }
                SwitchEvent::LiveFailed(_) => {}
            }
            out.push(event);
        }
    }

    fn close(&mut self) {
        self.open_interrupt.interrupt();
        self.cancel_reader();
        self.drop_switch_cancel();
        self.session += 1;
        self.revision += 1;
        self.frame.select(self.session, self.revision);
        self.subs.select(self.session);
        if self.requests.is_some() {
            self.send(Request::Close);
        }
    }

    fn command(&mut self, cmd: Command) {
        match cmd {
            Command::Open(path) => self.open(Path::new(&path)),
            Command::SetVolume(volume) => self.params.set_volume(volume),
            Command::SetMuted(muted) => self.params.set_muted(muted),
            Command::SetRate(rate) if self.requests.is_none() => {
                if rate.is_finite() {
                    self.params.set_rate(rate);
                }
            }
            command if self.requests.is_some() => {
                if matches!(
                    command,
                    Command::Stop
                        | Command::Seek { .. }
                        | Command::SeekRelative(_)
                        | Command::FrameStep { .. }
                ) {
                    self.revision += 1;
                    self.frame.select(self.session, self.revision);
                }
                self.send(Request::Control {
                    revision: self.revision,
                    command,
                });
            }
            _ => {}
        }
    }

    fn position(&self) -> Micros {
        self.clock.now().max(0)
    }

    fn frames(&self) -> &FrameFeed {
        &self.frame
    }

    fn set_audio_delay(&mut self, us: Micros) {
        self.params.set_audio_delay_us(us);
    }

    fn poll_subtitles(&mut self) -> Option<SubBatch> {
        self.subs.take()
    }

    fn buffering(&self) -> bool {
        self.buffering.load(Ordering::Relaxed)
    }

    fn poll_events(&mut self, out: &mut Vec<Event>) {
        out.append(&mut self.local_events);
        out.extend(
            self.events
                .try_iter()
                .filter_map(|(session, event)| (session == self.session).then_some(event)),
        );
    }
}

struct Worker {
    prep_tx: crossbeam_channel::Sender<Prepared>,
    prep_rx: crossbeam_channel::Receiver<Prepared>,
    /// Voice attached to this worker's output (see `voicehub`): restart a suspended stream.
    voice_wake_tx: crossbeam_channel::Sender<()>,
    voice_wake_rx: crossbeam_channel::Receiver<()>,
    switch: Option<PendingSwitch>,
    switch_events: Sender<SwitchEvent>,
    /// When the last frame was published while playing (to log stalls).
    last_publish: Option<Instant>,
    last_lag_log: Option<Instant>,
    clock: Arc<MasterClock>,
    params: Arc<SharedAudioParams>,
    wake: async_channel::Sender<()>,
    events: Sender<(u64, Event)>,
    frame: FrameFeed,
    subs: SubFeed,
    buffering: Arc<AtomicBool>,
    session_id: u64,
    revision: u64,
    session: Option<Session>,
    state: PlaybackState,
    suspend_audio_at: Option<Instant>,
    last_position_event: Instant,
}

impl Worker {
    fn playback_wait(&self) -> Duration {
        let Some(session) = &self.session else {
            return PLAYBACK_RETRY;
        };
        if self.state != PlaybackState::Playing
            || self.switch.is_some()
            || self.buffering.load(Ordering::Relaxed)
        {
            return PLAYBACK_RETRY;
        }
        let audio_wait = match &session.audio {
            Some(audio) => audio
                .feeder
                .queued_duration()
                .saturating_sub(PLAYBACK_MAX_WAIT)
                .clamp(PLAYBACK_RETRY, PLAYBACK_MAX_WAIT),
            None if session.pipeline.has_audio() => PLAYBACK_RETRY,
            None => PLAYBACK_MAX_WAIT,
        };
        let video_wait = match &session.early_frame {
            Some(frame) => {
                let until = frame.pts.saturating_sub(self.clock.now()).max(0);
                Duration::from_micros((until as f64 / self.params.rate()) as u64)
            }
            None if !session.video_eof => PLAYBACK_RETRY,
            None => PLAYBACK_MAX_WAIT,
        };
        audio_wait.min(video_wait)
    }

    fn run(mut self, requests: crossbeam_channel::Receiver<Request>) {
        let no_events = crossbeam_channel::never();
        let no_deadline = crossbeam_channel::never();
        let prepared = self.prep_rx.clone();
        let voice_wake = self.voice_wake_rx.clone();
        loop {
            while let Ok(done) = prepared.try_recv() {
                self.prepared(done);
            }
            if voice_wake.try_recv().is_ok() {
                self.voice_attached();
            }
            if self.suspend_audio_at.is_some_and(|at| Instant::now() >= at) {
                self.suspend_audio_at = None;
                if let Some(audio) = self.session.as_ref().and_then(|s| s.audio.as_ref()) {
                    audio.output.suspend_if_silent();
                }
            }
            let poll = self.state == PlaybackState::Playing
                || self.session.as_ref().is_some_and(|session| session.preview);
            let request = if poll {
                match requests.recv_timeout(self.playback_wait()) {
                    Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                        self.update();
                        continue;
                    }
                    result => result.ok(),
                }
            } else {
                let events = self
                    .session
                    .as_ref()
                    .map_or(&no_events, |s| s.pipeline.events());
                let suspend = self.suspend_audio_at.map(crossbeam_channel::at);
                let suspend = suspend.as_ref().unwrap_or(&no_deadline);
                crossbeam_channel::select_biased! {
                    recv(requests) -> request => request.ok(),
                    recv(prepared) -> done => {
                        if let Ok(done) = done {
                            self.prepared(done);
                        }
                        continue;
                    },
                    recv(suspend) -> _ => continue,
                    recv(voice_wake) -> _ => {
                        self.voice_attached();
                        continue;
                    },
                    recv(events) -> event => {
                        if let (Ok(event), Some(session)) = (event, &mut self.session) {
                            match session.pipeline_event(event) {
                                Err(error) => self.fail(error),
                                Ok(Some(buffering)) => self.set_buffering(buffering),
                                Ok(None) => {}
                            }
                        }
                        continue;
                    }
                }
            };
            match request {
                Some(Request::Open {
                    session,
                    revision,
                    path,
                    interrupt,
                    reader,
                    live,
                }) => self.open(session, revision, &path, interrupt, reader, live),
                Some(Request::Close) => self.reset(),
                Some(Request::Switch { session, spec }) => self.begin_switch(session, spec),
                Some(Request::CancelSwitch) => self.drop_switch(None),
                Some(Request::ReopenAudio) => self.reopen_audio(),
                Some(Request::Control { revision, command }) => self.control(revision, command),
                None => break,
            }
        }
    }

    /// Voice picked up this output: it must keep playing while the movie is paused.
    fn voice_attached(&mut self) {
        if let Some(audio) = self.session.as_ref().and_then(|s| s.audio.as_ref()) {
            audio.output.ensure_running();
        }
    }

    fn emit(&self, event: Event) {
        let _ = self.events.send((self.session_id, event));
        let _ = self.wake.try_send(());
    }

    fn set_state(&mut self, state: PlaybackState) {
        if self.state != state {
            self.state = state;
            self.emit(Event::StateChanged(state));
        }
    }

    fn set_buffering(&self, buffering: bool) {
        if self.buffering.swap(buffering, Ordering::Relaxed) != buffering {
            let _ = self.wake.try_send(());
        }
    }

    fn reset(&mut self) {
        self.set_buffering(false);
        if let Some(sw) = self.switch.take() {
            sw.interrupt.interrupt();
        }
        self.session = None;
        self.suspend_audio_at = None;
        self.clock.pause();
        self.clock.set(0);
        self.state = PlaybackState::Idle;
    }

    fn open(
        &mut self,
        id: u64,
        revision: u64,
        path: &Path,
        interrupt: InterruptHandle,
        reader: Option<ReaderSource>,
        live: Option<LiveOpen>,
    ) {
        self.reset();
        self.session_id = id;
        self.revision = revision;
        self.set_state(PlaybackState::Loading);
        self.clock.set_rate(self.params.rate());
        let live_start = live.as_ref().map(|live| live.start_us);
        match Session::open(
            path,
            reader,
            live,
            &self.params,
            &self.clock,
            interrupt,
            &self.voice_wake_tx,
        ) {
            Ok((session, info, warning)) => {
                tracing::info!(path = %path.display(), live_start_us = live_start, "media opened");
                self.session = Some(session);
                if let Some(start) = live_start {
                    // The stream begins at the movie time the host is playing, not at zero.
                    self.clock.set(start);
                    self.emit(Event::Position(start));
                }
                self.emit(Event::Opened(info));
                self.set_state(PlaybackState::Paused);
                if let Some(warning) = warning {
                    self.emit(Event::Error(warning));
                }
            }
            Err(error) => self.fail(error),
        }
    }

    /// Move playback to the output device currently chosen (or the system default if it is gone).
    /// Audio buffered for the old device is lost, so a seekable source re-seeks to the playhead
    /// to line sound up again.
    fn reopen_audio(&mut self) {
        let Some(s) = self.session.as_mut() else {
            return;
        };
        if !s.pipeline.has_audio() {
            return;
        }
        match open_output(Arc::clone(&self.params), Arc::clone(&self.clock)) {
            Ok((output, producer)) => {
                crate::voicehub::publish(&output, self.voice_wake_tx.clone());
                if self.state == PlaybackState::Playing {
                    output.resume();
                }
                s.audio = Some(AudioFeed::new(output, producer, Arc::clone(&self.params)));
                tracing::info!("audio output reopened");
                if s.pipeline.info().seekable {
                    let now = self.clock.now();
                    self.seek(now, true);
                }
            }
            Err(error) => {
                s.audio = None;
                self.emit(Event::Error(format!(
                    "Could not switch the audio device. {error}"
                )));
            }
        }
    }

    fn fail(&mut self, error: String) {
        tracing::error!(%error, "playback failed");
        self.session = None;
        self.suspend_audio_at = None;
        self.set_buffering(false);
        self.clock.pause();
        self.set_state(PlaybackState::Error);
        self.emit(Event::Error(error));
    }

    fn pause(&mut self) {
        if let Some(audio) = self.session.as_ref().and_then(|s| s.audio.as_ref()) {
            audio.output.pause();
            if self.state == PlaybackState::Playing {
                // Let the callback finish the fade and the device drain its audible samples.
                let wait = audio.output.latency() + Duration::from_millis(100);
                self.suspend_audio_at = Some(Instant::now() + wait);
            }
        }
        self.clock.pause();
        self.set_state(PlaybackState::Paused);
    }

    fn play(&mut self) {
        if self.state == PlaybackState::Ended {
            if !self
                .session
                .as_ref()
                .is_some_and(|s| s.pipeline.info().seekable)
            {
                return;
            }
            self.seek(0, true);
        }
        if self.session.as_ref().is_some_and(|s| s.stepped) {
            // Frame stepping discarded audio; re-seek so sound and picture line up again.
            self.seek(self.clock.now(), true);
        }
        let Some(s) = self.session.as_mut() else {
            return;
        };
        self.suspend_audio_at = None;
        if let Some(audio) = &s.audio {
            audio.output.resume();
        }
        self.clock.start();
        self.set_state(PlaybackState::Playing);
    }

    /// A live tier cannot rewind, but it can skip ahead: move the clock forward and let the
    /// frames and audio the clock has passed fall away as they arrive. This is how a guest that
    /// started late catches up with the host.
    fn live_skip(&mut self, to: Micros) {
        let Some(s) = self.session.as_mut() else {
            return;
        };
        if to <= self.clock.now() {
            return;
        }
        if let Some(audio) = &mut s.audio {
            audio.output.flush();
            audio.reset();
            audio.cut = Some(to);
            audio.after_cut = true;
            audio.swapped = true;
        }
        s.silent_audio_end = s.silent_audio_end.max(to);
        self.clock.set(to);
        self.emit(Event::Position(to));
    }

    fn seek(&mut self, to: Micros, exact: bool) {
        if self
            .session
            .as_ref()
            .is_some_and(|s| s.live && !s.pipeline.info().seekable)
        {
            self.live_skip(to);
            return;
        }
        let Some(s) = self.session.as_mut().filter(|s| s.pipeline.info().seekable) else {
            return;
        };
        let to = to.clamp(0, s.pipeline.info().duration.unwrap_or(Micros::MAX).max(0));
        s.pipeline.seek(to, exact);
        self.last_publish = None;
        if self.switch.is_some() {
            // The boundary was chosen for the old position.
            self.drop_switch(Some("Playback position changed."));
        }
        let Some(s) = self.session.as_mut() else {
            return;
        };
        self.subs.reset(self.session_id);
        if let Some(audio) = &mut s.audio {
            audio.output.flush();
            audio.reset();
        }
        self.clock.set(to);
        s.preview = s.pipeline.has_video();
        s.early_frame = None;
        s.last_video_end = to;
        s.last_video_pts = None;
        s.silent_audio_end = to;
        s.video_eof = !s.pipeline.has_video();
        s.audio_eof = !s.pipeline.has_audio();
        s.audio_deadline = None;
        s.stepped = false;
        self.emit(Event::Position(to));
        if self.state == PlaybackState::Ended {
            self.set_state(PlaybackState::Paused);
        }
    }

    fn control(&mut self, revision: u64, command: Command) {
        self.revision = revision;
        if let Command::SetRate(rate) = command {
            if rate.is_finite() && self.params.rate() != rate.clamp(0.25, 4.0) {
                // The stretch feeder follows the shared rate live, so no flush or seek is needed.
                self.params.set_rate(rate);
                self.clock.set_rate(self.params.rate());
            }
            return;
        }
        if let Command::FrameStep { forward } = command {
            self.frame_step(forward);
            return;
        }
        let Some(s) = self.session.as_ref() else {
            return;
        };
        match command {
            Command::Play => self.play(),
            Command::Pause => self.pause(),
            Command::TogglePause if self.state == PlaybackState::Playing => self.pause(),
            Command::TogglePause => self.play(),
            Command::Stop => {
                let seekable = s.pipeline.info().seekable;
                self.pause();
                if seekable {
                    self.seek(0, true);
                } else {
                    self.reset();
                    self.emit(Event::StateChanged(PlaybackState::Idle));
                    self.emit(Event::Position(0));
                }
            }
            Command::SelectTrack { kind, id } => self.select_track(kind, id),
            Command::Seek { to, exact } => self.seek(to, exact),
            Command::SeekRelative(delta) => self.seek(self.clock.now().saturating_add(delta), true),
            _ => {}
        }
    }

    /// Pauses and moves exactly one frame: forward takes the next decoded frame, backward asks the
    /// pipeline for the frame before the current one (keyframe seek, decode forward, hold).
    fn frame_step(&mut self, forward: bool) {
        if !self
            .session
            .as_ref()
            .is_some_and(|s| s.pipeline.has_video())
        {
            return;
        }
        self.pause();
        let clock_now = self.clock.now();
        let Some(s) = self.session.as_mut() else {
            return;
        };
        if forward {
            match s.step_forward() {
                Ok(Some(frame)) => {
                    self.clock.set(frame.pts);
                    self.emit(Event::Position(frame.pts));
                    self.frame.publish(self.session_id, self.revision, frame);
                    let _ = self.wake.try_send(());
                }
                Ok(None) => {}
                Err(error) => self.fail(error),
            }
        } else {
            let current = s.last_video_pts.unwrap_or(clock_now);
            if current <= 0 {
                return;
            }
            let target = (current - s.frame_period).max(0);
            s.pipeline.step_back_from(current);
            if let Some(audio) = &mut s.audio {
                audio.output.flush();
                audio.reset();
            }
            s.preview = true;
            s.early_frame = None;
            s.last_video_end = target;
            s.last_video_pts = None;
            s.silent_audio_end = target;
            s.video_eof = false;
            s.audio_eof = !s.pipeline.has_audio();
            s.audio_deadline = None;
            s.snap_clock = true;
            s.stepped = true;
            self.clock.set(target);
            self.emit(Event::Position(target));
        }
    }

    fn update(&mut self) {
        self.pump_subtitles();
        let playing = self.state == PlaybackState::Playing;
        if self.session.as_ref().is_some_and(|s| {
            s.pipeline.has_audio() && s.audio.as_ref().is_some_and(|a| a.output.is_failed())
        }) {
            // The device was unplugged: move to the system default instead of going silent.
            crate::voicehub::set_desired_device(None);
            self.reopen_audio();
            if self.session.as_ref().is_some_and(|s| s.audio.is_some()) {
                self.emit(Event::Error(
                    "The audio device was disconnected. Playing on the system default.".into(),
                ));
            }
        }
        self.drive_switch();
        let now = self.clock.now();
        self.log_sync(now, playing);
        let next = self
            .switch
            .as_ref()
            .and_then(|sw| sw.ready.as_ref())
            .map(|ready| ready as &Pipeline);
        let Some(s) = self.session.as_mut() else {
            return;
        };
        let update = s.update(now, playing, next);
        if let Some(error) = s.live_failure.take() {
            self.emit_switch(SwitchEvent::LiveFailed(error));
        }
        let SessionUpdate {
            frame,
            ended,
            warning,
            buffering,
            snap,
        } = match update {
            Ok(update) => update,
            Err(error) => {
                self.fail(error);
                return;
            }
        };
        if let Some(buffering) = buffering {
            self.set_buffering(buffering);
        }
        if let Some(frame) = frame {
            if !playing && (frame.pts > now || snap) {
                // Exact seek can land between video timestamps. Anchor the paused preview
                // to the first frame the decoder can deliver at or after the requested time.
                self.clock.set(frame.pts);
                self.emit(Event::Position(frame.pts));
            }
            if playing
                && self
                    .last_lag_log
                    .is_none_or(|t| t.elapsed() > Duration::from_secs(1))
            {
                self.last_lag_log = Some(Instant::now());
                tracing::info!(target: "kinora::lag", lag_ms = (now - frame.pts) / 1000, pts_us = frame.pts, w = frame.width, "frame");
            }
            if playing {
                if let Some(last) = self.last_publish
                    && last.elapsed() > STALL_LOG
                {
                    tracing::warn!(
                        gap_ms = last.elapsed().as_millis() as u64,
                        pts_us = frame.pts,
                        "video stall"
                    );
                }
                self.last_publish = Some(Instant::now());
            }
            let first = self.frame.publish(self.session_id, self.revision, frame);
            if first || !playing {
                let _ = self.wake.try_send(());
            }
        }
        if !playing {
            self.last_publish = None;
        }
        if let Some(warning) = warning {
            self.emit(Event::Error(warning));
        }
        if ended {
            self.pause();
            self.emit(Event::Position(self.clock.now().max(0)));
            self.set_state(PlaybackState::Ended);
            self.emit(Event::EndOfStream);
        } else if playing && self.last_position_event.elapsed() >= Duration::from_millis(100) {
            self.last_position_event = Instant::now();
            if self.frame.wants_position_updates() {
                self.emit(Event::Position(now.max(0)));
            }
        }
    }
}

/// Open the player's output on the device the user chose (Watch Together output picker), falling
/// back to the system default when that device is gone.
fn open_output(
    params: Arc<SharedAudioParams>,
    clock: Arc<MasterClock>,
) -> kinora_audio::Result<(AudioOutput, AudioProducer)> {
    if let Some(device) = crate::voicehub::desired_device() {
        let options = kinora_audio::OutputOptions {
            device: Some(device),
            ..Default::default()
        };
        match AudioOutput::open_paused_with(Arc::clone(&params), Arc::clone(&clock), options) {
            Ok(opened) => return Ok(opened),
            Err(error) => {
                tracing::warn!(%error, "chosen output device unavailable, using the default");
                crate::voicehub::set_desired_device(None);
            }
        }
    }
    AudioOutput::open_paused(params, clock)
}

struct Session {
    pipeline: Pipeline,
    audio: Option<AudioFeed>,
    early_frame: Option<VideoFrame>,
    preview: bool,
    video_eof: bool,
    audio_eof: bool,
    audio_deadline: Option<Instant>,
    last_video_end: Micros,
    last_video_pts: Option<Micros>,
    silent_audio_end: Micros,
    frame_period: Micros,
    /// After a frame step back: anchor the clock to the next frame shown.
    snap_clock: bool,
    /// Frame stepping dropped audio; resync with a seek before playing on.
    stepped: bool,
    /// The source is a live transcoded tier: a decode failure is recoverable by the app.
    live: bool,
    live_failure: Option<String>,
}

struct SessionUpdate {
    frame: Option<VideoFrame>,
    ended: bool,
    warning: Option<String>,
    /// `Some(true)` when a network read stalled, `Some(false)` when data flows again.
    buffering: Option<bool>,
    snap: bool,
}

impl Session {
    fn open(
        path: &Path,
        reader: Option<ReaderSource>,
        live: Option<LiveOpen>,
        params: &Arc<SharedAudioParams>,
        clock: &Arc<MasterClock>,
        interrupt: InterruptHandle,
        voice_wake: &crossbeam_channel::Sender<()>,
    ) -> Result<(Self, MediaInfo, Option<String>), String> {
        if interrupt.is_interrupted() {
            return Err("Media open cancelled".into());
        }
        #[cfg(feature = "ffmpeg")]
        let uri = path.to_string_lossy();
        #[cfg(not(feature = "ffmpeg"))]
        let uri = {
            let uri = path.to_string_lossy();
            if uri.starts_with("synthetic://") {
                uri
            } else {
                "synthetic://test".into()
            }
        };
        let mut target = AudioTarget::default();
        #[cfg(feature = "ffmpeg")]
        let kind = kinora_media::classify_uri(&uri);
        #[cfg(feature = "ffmpeg")]
        let isolated = reader.is_some()
            || live.is_some()
            || match kind {
                kinora_media::UriKind::File(_) => kinora_media::remote::local_enabled(),
                kinora_media::UriKind::Network { .. } => kinora_media::remote::enabled(),
                _ => false,
            };
        #[cfg(not(feature = "ffmpeg"))]
        let isolated = false;
        let live_meta = live.as_ref().map(|live| (live.start_us, live.duration_us));
        let probe = || {
            #[cfg(feature = "ffmpeg")]
            {
                use kinora_media::{UriKind, ffmpeg::FfmpegSource, remote::SandboxedSource};

                if let Some(live) = live {
                    return SandboxedSource::open_live_reader(
                        live.reader,
                        live.start_us,
                        interrupt,
                    )
                    .map(|source| Box::new(source) as Box<dyn kinora_media::MediaSource>);
                }
                if let Some((reader, size)) = reader {
                    let name = path.file_name().map(|name| name.to_string_lossy());
                    // Android has no worker processes: decode the stream in-process.
                    #[cfg(target_os = "android")]
                    {
                        let _ = interrupt;
                        return kinora_media::open_source_reader(reader, name.as_deref(), size);
                    }
                    #[cfg(not(target_os = "android"))]
                    return SandboxedSource::open_reader(reader, name.as_deref(), size, interrupt)
                        .map(|source| Box::new(source) as Box<dyn kinora_media::MediaSource>);
                }
                match kind {
                    UriKind::File(file) => {
                        let file = if uri.contains("://") { &file } else { path };
                        return if isolated {
                            SandboxedSource::open_file(file, interrupt).map(|source| {
                                Box::new(source) as Box<dyn kinora_media::MediaSource>
                            })
                        } else {
                            let source = FfmpegSource::open_file(file, interrupt)?;
                            #[cfg(target_os = "linux")]
                            let source = {
                                let mut source = source;
                                source.set_dmabuf_output(kinora_render::prefer_dmabuf_playback());
                                source
                            };
                            Ok(Box::new(source))
                        };
                    }
                    UriKind::Network { .. } => {
                        return if isolated {
                            SandboxedSource::open(&uri, interrupt).map(|source| {
                                Box::new(source) as Box<dyn kinora_media::MediaSource>
                            })
                        } else {
                            FfmpegSource::open_interruptible(&uri, interrupt).map(|source| {
                                Box::new(source) as Box<dyn kinora_media::MediaSource>
                            })
                        };
                    }
                    _ => {}
                }
            }
            #[cfg(not(feature = "ffmpeg"))]
            if let Some((reader, size)) = reader {
                return kinora_media::open_source_reader(reader, None, size);
            }
            open_source(&uri, target)
        };
        let open_audio = || open_output(Arc::clone(params), Arc::clone(clock));
        let audio_open = if isolated && !crate::urls::is_url(path) {
            // Probe on this long-lived player thread while opening the device. If the
            // file has no audio or fails to open, the background result drops on its own.
            let params = Arc::clone(params);
            let clock = Arc::clone(clock);
            std::thread::Builder::new()
                .name("kinora-audio-open".into())
                .spawn(move || open_output(params, clock))
                .ok()
        } else {
            None
        };
        let source = probe().map_err(|err| err.to_string())?;
        let mut warning = None;
        let audio = if source
            .info()
            .tracks
            .iter()
            .any(|track| track.kind == TrackKind::Audio)
        {
            match audio_open
                .and_then(|audio| audio.join().ok())
                .unwrap_or_else(open_audio)
            {
                Ok((output, producer)) => {
                    crate::voicehub::publish(&output, voice_wake.clone());
                    target = AudioTarget {
                        sample_rate: output.sample_rate(),
                        channels: output.channels(),
                    };
                    Some(AudioFeed::new(output, producer, Arc::clone(params)))
                }
                Err(err) => {
                    warning = Some(format!("Audio output is unavailable. {err}"));
                    None
                }
            }
        } else {
            None
        };
        let mut queues = kinora_media::PipelineConfig::default();
        if live_meta.is_some() {
            // A fragment holds a GOP of video and then its audio: room for both (see `switch`).
            queues.video_frames = 4;
            queues.video_packets = 256;
            queues.audio_packets = 512;
        } else {
            let info = source.info();
            queues.video_frames = if info.width >= 3840 || info.height >= 2160 {
                2
            } else {
                3
            };
            if isolated {
                // These packet slots already contain full decoded frames.
                queues.video_packets = 1;
                queues.audio_packets = 4;
            }
        }
        let pipeline =
            Pipeline::start_with(source, target, queues).map_err(|err| err.to_string())?;
        if !pipeline.has_video() && !pipeline.has_audio() {
            return Err("This file contains no playable audio or video.".into());
        }
        if !pipeline.has_video()
            && let Some(error) = warning
        {
            return Err(error);
        }
        let video = pipeline.has_video();
        let audio_eof = !pipeline.has_audio();
        let mut info = pipeline.info().clone();
        if let Some((_, duration)) = live_meta {
            info.duration = Some(duration);
        }
        if info.title.as_ref().is_none_or(String::is_empty) {
            info.title = path
                .file_stem()
                .map(|name| name.to_string_lossy().into_owned());
        }
        let frame_period = info
            .frame_rate
            .filter(|fps| *fps > 0.0)
            .map_or(33_333, |fps| (1_000_000.0 / fps).round() as Micros)
            .max(1);
        Ok((
            Self {
                pipeline,
                audio,
                early_frame: None,
                preview: video,
                video_eof: !video,
                audio_eof,
                audio_deadline: None,
                last_video_end: live_meta.map_or(0, |(start, _)| start),
                last_video_pts: None,
                silent_audio_end: live_meta.map_or(0, |(start, _)| start),
                frame_period,
                snap_clock: false,
                stepped: false,
                live: live_meta.is_some(),
                live_failure: None,
            },
            info,
            warning,
        ))
    }

    fn poll_pipeline_events(&mut self) -> Result<Option<bool>, String> {
        let mut buffering = None;
        while let Ok(event) = self.pipeline.events().try_recv() {
            buffering = self.pipeline_event(event)?.or(buffering);
        }
        Ok(buffering)
    }

    fn pipeline_event(&mut self, event: PipelineEvent) -> Result<Option<bool>, String> {
        match event {
            PipelineEvent::Error(error) if self.live => {
                // The tier stream broke (host restart, encoder failure, link loss). Keep the
                // window up; the app opens a new stream, or Original, in its place.
                tracing::warn!(%error, "live movie tier failed");
                self.live_failure.get_or_insert(error);
            }
            PipelineEvent::Error(error) => return Err(error),
            PipelineEvent::Buffering(percent) => return Ok(Some(percent < 100)),
            // A broken live stream is not the end of the movie.
            PipelineEvent::VideoEnded { .. } | PipelineEvent::AudioEnded { .. }
                if self.live_failure.is_some() => {}
            PipelineEvent::VideoEnded { serial } if serial == self.pipeline.serial() => {
                self.video_eof = true
            }
            PipelineEvent::AudioEnded { serial } if serial == self.pipeline.serial() => {
                self.audio_eof = true
            }
            _ => {}
        }
        Ok(None)
    }

    fn update(
        &mut self,
        now: Micros,
        playing: bool,
        next: Option<&Pipeline>,
    ) -> Result<SessionUpdate, String> {
        let buffering = self.poll_pipeline_events()?;
        let warning = if self
            .audio
            .as_ref()
            .is_some_and(|audio| audio.output.is_failed())
        {
            if !self.pipeline.has_video() {
                return Err("The audio device disconnected.".into());
            }
            self.audio = None;
            Some("The audio device disconnected. Playback will continue in silence.".into())
        } else {
            None
        };
        if playing {
            if let Some(audio) = &mut self.audio {
                audio.feed(&self.pipeline, self.audio_eof, next)?;
            } else {
                // Consume queued audio to keep the demuxer moving when playing silently.
                for _ in 0..32 {
                    let Some(chunk) = self.pipeline.recv_audio_timeout(Duration::ZERO) else {
                        break;
                    };
                    let frames = chunk.samples.len() / usize::from(chunk.channels);
                    let duration =
                        (frames as u64 * 1_000_000 / u64::from(chunk.sample_rate)) as Micros;
                    self.silent_audio_end = self
                        .silent_audio_end
                        .max(chunk.pts.saturating_add(duration));
                }
            }
        }
        let mut due = None;
        while let Some(frame) = self
            .early_frame
            .take()
            .or_else(|| self.pipeline.recv_video_timeout(Duration::ZERO))
        {
            if self.last_video_pts.is_some_and(|last| frame.pts < last) {
                continue;
            }
            // A paused exact seek previews the first frame at or after the requested position.
            if frame.pts > now && (playing || !self.preview) {
                self.early_frame = Some(frame);
                break;
            }
            self.last_video_end = frame.pts.saturating_add(self.frame_period);
            self.last_video_pts = Some(frame.pts);
            due = Some(frame);
            if !playing {
                break;
            }
        }
        if due.is_some() || self.video_eof {
            self.preview = false;
        }
        let audio_empty = self.audio_eof
            && self.pipeline.audio_rx().is_empty()
            && self.audio.as_ref().is_none_or(AudioFeed::is_empty);
        if playing && audio_empty {
            self.audio_deadline.get_or_insert_with(|| {
                Instant::now()
                    + self
                        .audio
                        .as_ref()
                        .map_or(Duration::ZERO, |audio| audio.output.latency())
            });
        } else {
            self.audio_deadline = None;
        }
        let ended = playing
            && self.video_eof
            && self.early_frame.is_none()
            && self.pipeline.video_rx().is_empty()
            && now >= self.last_video_end.max(self.silent_audio_end)
            && self
                .audio_deadline
                .is_some_and(|deadline| Instant::now() >= deadline);
        let snap = due.is_some() && std::mem::take(&mut self.snap_clock);
        Ok(SessionUpdate {
            frame: due,
            ended,
            warning,
            buffering,
            snap,
        })
    }

    /// The next frame after the one on screen, waiting up to 2 s. Audio is drained meanwhile so a
    /// full audio queue cannot starve the demuxer while paused.
    fn step_forward(&mut self) -> Result<Option<VideoFrame>, String> {
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut next = self.early_frame.take();
        while next.is_none() && !self.video_eof && Instant::now() < deadline {
            while self.pipeline.recv_audio_timeout(Duration::ZERO).is_some() {}
            let serial = self.pipeline.serial();
            for event in self.pipeline.events().try_iter() {
                match event {
                    PipelineEvent::Error(error) => return Err(error),
                    PipelineEvent::VideoEnded { serial: s } if s == serial => self.video_eof = true,
                    PipelineEvent::AudioEnded { serial: s } if s == serial => self.audio_eof = true,
                    _ => {}
                }
            }
            next = self
                .pipeline
                .recv_video_timeout(Duration::from_millis(20))
                .filter(|frame| self.last_video_pts.is_none_or(|last| frame.pts > last));
        }
        if let Some(frame) = &next {
            self.last_video_end = frame.pts.saturating_add(self.frame_period);
            self.last_video_pts = Some(frame.pts);
            self.preview = false;
            self.stepped = true;
        }
        Ok(next)
    }
}

struct AudioFeed {
    output: AudioOutput,
    feeder: StretchFeeder,
    /// Device-format chunks (media speed) waiting for room in the feeder.
    pending: VecDeque<AudioChunk>,
    resampler: Option<Resampler>,
    next_pts: Option<Micros>,
    /// End of stream reached and the stretcher tail flushed.
    finished: bool,
    /// Source switch: audio from the old decoder stops at this movie time and the replacement's
    /// takes over from it.
    cut: Option<Micros>,
    /// Old audio reached the cut; take audio from the replacement.
    after_cut: bool,
    /// The replacement is the player's pipeline now; trim its audio at the cut.
    swapped: bool,
}

impl AudioFeed {
    fn new(output: AudioOutput, producer: AudioProducer, params: Arc<SharedAudioParams>) -> Self {
        Self {
            output,
            feeder: StretchFeeder::new(producer, params),
            pending: VecDeque::new(),
            resampler: None,
            next_pts: None,
            finished: false,
            cut: None,
            after_cut: false,
            swapped: false,
        }
    }

    fn reset(&mut self) {
        self.feeder.flush();
        self.pending.clear();
        self.resampler = None;
        self.next_pts = None;
        self.finished = false;
        self.cancel_handover();
    }

    fn is_empty(&self) -> bool {
        self.finished
            && self.pending.is_empty()
            && self.resampler.is_none()
            && self.feeder.is_idle()
    }

    fn feed(
        &mut self,
        pipeline: &Pipeline,
        eof: bool,
        next: Option<&Pipeline>,
    ) -> Result<(), String> {
        let replacing = self.cut.is_some() && self.after_cut && !self.swapped;
        if replacing {
            // The old decoder must keep draining or it stops demuxing before the boundary.
            while pipeline.recv_audio_timeout(Duration::ZERO).is_some() {}
        }
        let source = match next {
            Some(next) if replacing => next,
            _ => pipeline,
        };
        let eof = eof && !replacing;
        loop {
            if let Some(chunk) = self.pending.pop_front() {
                match self.feeder.push(chunk).map_err(|err| err.to_string())? {
                    PushOutcome::Pushed => continue,
                    PushOutcome::WouldBlock(chunk) => {
                        self.pending.push_front(chunk);
                        return Ok(());
                    }
                }
            }
            let Some(mut chunk) = source.recv_audio_timeout(Duration::ZERO) else {
                if eof && self.cut.is_some() && !self.after_cut && !self.swapped {
                    // The old audio ended before the boundary.
                    self.after_cut = true;
                    return Ok(());
                }
                if eof && !self.finished {
                    if self.resampler.is_some() {
                        self.finish_resampler()?;
                        continue;
                    }
                    self.feeder.finish().map_err(|err| err.to_string())?;
                    self.finished = true;
                }
                // Move stretched output into the ring as the device frees space.
                self.feeder.pump().map_err(|err| err.to_string())?;
                return Ok(());
            };
            if let Some(cut) = self.cut {
                let frames = chunk.samples.len() / usize::from(chunk.channels.max(1));
                let duration =
                    (frames as u64 * 1_000_000 / u64::from(chunk.sample_rate.max(1))) as Micros;
                let end = chunk.pts.saturating_add(duration);
                let channels = usize::from(chunk.channels.max(1));
                let frames_at = |time: Micros| {
                    ((time - chunk.pts).max(0) as u64 * u64::from(chunk.sample_rate) / 1_000_000)
                        as usize
                };
                if !self.after_cut && !self.swapped {
                    if chunk.pts >= cut {
                        self.after_cut = true;
                        continue;
                    }
                    if end > cut {
                        chunk.samples.truncate(frames_at(cut) * channels);
                        self.after_cut = true;
                    }
                } else if end <= cut {
                    continue;
                } else {
                    if chunk.pts < cut {
                        let skip = frames_at(cut).min(frames);
                        chunk.samples.drain(..skip * channels);
                        chunk.pts = cut;
                    }
                    if self.swapped {
                        self.cut = None;
                        self.after_cut = false;
                        self.swapped = false;
                    }
                }
            }
            self.convert(chunk)?;
        }
    }

    /// Bring a decoded chunk to the device format at media speed; time stretching happens in the
    /// feeder, so the resampling ratio never depends on the playback rate.
    fn convert(&mut self, chunk: AudioChunk) -> Result<(), String> {
        let channels = self.feeder.channels();
        let device_rate = self.feeder.sample_rate();
        if self
            .resampler
            .as_ref()
            .is_some_and(|resampler| resampler.in_rate() != chunk.sample_rate)
        {
            self.finish_resampler()?;
        }
        let samples = if chunk.channels == channels {
            chunk.samples
        } else {
            let mut remapped = Vec::new();
            remap_channels(&chunk.samples, chunk.channels, channels, &mut remapped);
            remapped
        };
        if chunk.sample_rate == device_rate {
            self.queue(chunk.pts, samples);
        } else {
            if self.resampler.is_none() {
                let resampler = Resampler::new(chunk.sample_rate, device_rate, channels)
                    .map_err(|err| err.to_string())?;
                self.resampler = Some(resampler);
                self.next_pts = Some(chunk.pts);
            }
            if let Some(resampler) = &mut self.resampler {
                let mut converted = Vec::new();
                resampler
                    .process(&samples, &mut converted)
                    .map_err(|err| err.to_string())?;
                self.queue(self.next_pts.unwrap_or(chunk.pts), converted);
            }
        }
        Ok(())
    }

    fn finish_resampler(&mut self) -> Result<(), String> {
        if let Some(mut resampler) = self.resampler.take() {
            let mut converted = Vec::new();
            resampler
                .finish(&mut converted)
                .map_err(|err| err.to_string())?;
            self.queue(self.next_pts.unwrap_or(0), converted);
            self.next_pts = None;
        }
        Ok(())
    }

    fn queue(&mut self, pts: Micros, samples: Vec<f32>) {
        let channels = self.feeder.channels();
        let sample_rate = self.feeder.sample_rate();
        let frames = samples.len() / usize::from(channels.max(1));
        let duration = (frames as f64 * 1_000_000.0 / f64::from(sample_rate)).round() as Micros;
        self.next_pts = Some(pts.saturating_add(duration));
        if !samples.is_empty() {
            self.pending.push_back(AudioChunk {
                pts,
                sample_rate,
                channels,
                samples,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait_for<T>(mut poll: impl FnMut() -> Option<T>) -> T {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(value) = poll() {
                return value;
            }
            assert!(Instant::now() < deadline, "playback update timed out");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn wait_for_event(engine: &mut RealEngine, expected: impl Fn(&Event) -> bool) {
        let mut events = Vec::new();
        wait_for(|| {
            engine.poll_events(&mut events);
            let found = events.iter().any(&expected);
            events.clear();
            found.then_some(())
        });
    }

    #[test]
    fn redraw_requests_follow_new_frames_and_coalesce() {
        let (redraw, requests) = async_channel::bounded(1);
        let feed = FrameFeed {
            slot: Arc::default(),
            redraw,
        };
        let frame = |pts| VideoFrame {
            pts,
            width: 1,
            height: 1,
            format: kinora_core::PixelFormat::Rgba8,
            color_space: Default::default(),
            color_range: Default::default(),
            planes: Vec::new(),
            #[cfg(target_os = "linux")]
            dmabuf: None,
        };

        feed.select(1, 2);
        feed.publish(1, 2, frame(0));
        assert!(requests.is_empty());

        feed.set_ui_activity(true, false);
        feed.publish(1, 1, frame(10));
        assert!(requests.is_empty());

        feed.publish(1, 2, frame(20));
        feed.publish(1, 2, frame(150));
        assert_eq!(requests.try_recv(), Ok(()));
        assert!(requests.is_empty());
        assert_eq!(feed.snapshot().1.unwrap().pts, 150);

        feed.publish(1, 2, frame(185));
        assert_eq!(requests.try_recv(), Ok(()));
    }

    #[test]
    fn synthetic_transport_seeks_stops_and_reaches_end() {
        let (wake, _rx) = async_channel::bounded(1);
        let mut engine = RealEngine::new(wake, async_channel::bounded(1).0);
        engine.command(Command::SetMuted(true));
        engine.open(Path::new("synthetic://test?duration=2"));
        wait_for_event(&mut engine, |event| matches!(event, Event::Opened(_)));

        let target = 1_015_000;
        engine.command(Command::Seek {
            to: target,
            exact: true,
        });
        let frame = wait_for(|| {
            engine
                .frames()
                .snapshot()
                .1
                .filter(|frame| frame.pts >= target)
        });
        assert!((target..target + 34_000).contains(&frame.pts));
        assert_eq!(engine.position(), frame.pts);

        engine.command(Command::Play);
        wait_for_event(&mut engine, |event| {
            *event == Event::StateChanged(PlaybackState::Playing)
        });
        engine.command(Command::Pause);
        wait_for_event(&mut engine, |event| {
            *event == Event::StateChanged(PlaybackState::Paused)
        });
        engine.command(Command::SetRate(2.0));
        engine.command(Command::Stop);
        wait_for_event(&mut engine, |event| *event == Event::Position(0));
        assert_eq!(engine.position(), 0);
        engine.command(Command::Play);
        wait_for_event(&mut engine, |event| *event == Event::EndOfStream);
    }
}
