//! Seamless source switching for Watch Together quality tiers.
//!
//! A guest starts on the host's original file (seekable range streaming). When the quality ladder
//! picks another tier the app hands the engine the new byte source and the movie time at which it
//! starts. The worker opens it in a second sandboxed decoder in the background. For an upgrade to
//! Original, it also warms the range cache at the decoder's seek position. The old decoder keeps
//! playing up to the boundary, then the new one continues with the clock untouched.
//! A switch caused by a host seek or track change (`jump`) moves the clock instead.

#[cfg(feature = "ffmpeg")]
use std::io::{self, Read, Seek, SeekFrom};
#[cfg(feature = "ffmpeg")]
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use kinora_core::{Event, Micros, PlaybackState};
use kinora_media::{AudioTarget, InterruptHandle, Pipeline, PipelineConfig};
#[cfg(feature = "ffmpeg")]
use kinora_together::rt::movie::ORIGINAL_PREROLL_BUFFER;
use kinora_together::rt::movie::{
    LiveMovieReader, LiveProgress, ORIGINAL_CUT_MARGIN_US, ORIGINAL_PREROLL_TIMEOUT,
};
use kinora_together::{ReadCanceller, RemoteFile};

use super::{AudioFeed, Worker};

/// How long the worker waits for the new decoder's first frame.
const PREROLL: Duration = Duration::from_secs(20);
/// Audio already queued in the device when a late switch is taken: new audio resumes after it.
const AUDIO_AHEAD: Micros = 400_000;

/// Where the replacement stream's bytes come from.
pub enum SwitchSource {
    /// A transcoded tier: sequential fragmented MP4 starting at the switch boundary.
    Live(Box<LiveMovieReader>),
    /// The original file again: a fresh seekable reader, positioned by the engine.
    Original {
        file: Box<RemoteFile>,
        name: String,
        /// An optional upgrade from a tier that can keep playing if warm-up fails.
        upgrade: bool,
    },
}

impl std::fmt::Debug for SwitchSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Live(_) => "SwitchSource::Live",
            Self::Original { .. } => "SwitchSource::Original",
        })
    }
}

/// A request to replace the playing source without interrupting playback.
pub struct SwitchSpec {
    pub id: u64,
    pub source: SwitchSource,
    /// Movie time at which the new source's first frame is due.
    pub start_us: Micros,
    /// The new source is a different timeline position (host seek): move the clock to it.
    pub jump: bool,
    /// Aborts blocked reads of the new source; runs when it is closed or replaced.
    pub cancel: Option<Box<dyn Fn() + Send>>,
}

impl std::fmt::Debug for SwitchSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SwitchSpec")
            .field("id", &self.id)
            .field("start_us", &self.start_us)
            .field("jump", &self.jump)
            .finish_non_exhaustive()
    }
}

/// Progress of a requested switch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SwitchEvent {
    /// The new source is playing.
    Committed(u64),
    /// The new source could not be prepared or was invalidated. The old one still plays.
    Failed(u64, String),
    /// A live tier stream failed while playing; the app should ask for a fresh one.
    LiveFailed(String),
}

pub(super) struct Prepared {
    pub id: u64,
    pub result: Result<Pipeline, String>,
}

pub(super) struct PendingSwitch {
    pub id: u64,
    pub start_us: Micros,
    pub jump: bool,
    live: Option<LiveProgress>,
    upgrade: Option<OriginalUpgrade>,
    pub interrupt: InterruptHandle,
    pub ready: Option<Pipeline>,
    /// Movie time after which old audio is dropped and new audio plays (set once ready).
    pub cut: Option<Micros>,
}

struct OriginalUpgrade {
    deadline: Instant,
    cancel: ReadCanceller,
}

/// Gives the pre-roll thread access to the same cache and byte cursor as the sandbox reader.
#[cfg(feature = "ffmpeg")]
struct OriginalReader(Arc<Mutex<Box<RemoteFile>>>);

#[cfg(feature = "ffmpeg")]
impl Read for OriginalReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .read(buf)
    }
}

#[cfg(feature = "ffmpeg")]
impl Seek for OriginalReader {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .seek(from)
    }
}

/// Open and pre-roll the replacement decoder (runs on its own thread).
#[cfg(feature = "ffmpeg")]
pub(super) fn prepare(
    source: SwitchSource,
    start_us: Micros,
    target: AudioTarget,
    interrupt: InterruptHandle,
    upgrade_deadline: Option<Instant>,
) -> Result<Pipeline, String> {
    use kinora_media::remote::SandboxedSource;
    let mut warm = None;
    let seek = matches!(source, SwitchSource::Original { .. });
    let source = match source {
        SwitchSource::Live(reader) => {
            SandboxedSource::open_live_reader(reader, start_us, interrupt.clone())
        }
        SwitchSource::Original {
            file,
            name,
            upgrade,
        } => {
            let size = file.len();
            let reader: Box<dyn kinora_media::ReadSeek + Send> = if upgrade {
                let file = Arc::new(Mutex::new(file));
                warm = Some(Arc::clone(&file));
                Box::new(OriginalReader(file))
            } else {
                file
            };
            SandboxedSource::open_reader(reader, Some(&name), Some(size), interrupt.clone())
        }
    };
    let source = source.map_err(|error| error.to_string())?;
    // A fragment holds a GOP of video and then its audio (or the reverse), so the demuxer
    // needs room for both before either consumer can drain: the default queues, not the tiny
    // ones used for interleaved local files.
    let queues = PipelineConfig {
        video_frames: 4,
        // Two seconds of one stream and then of the other, at up to 60 fps and 100 audio packets.
        video_packets: 256,
        audio_packets: 512,
        ..PipelineConfig::default()
    };
    let pipeline =
        Pipeline::start_with(Box::new(source), target, queues).map_err(|e| e.to_string())?;
    if seek {
        pipeline.seek(start_us, true);
    }
    let video = pipeline.has_video();
    let deadline = upgrade_deadline.unwrap_or_else(|| Instant::now() + PREROLL);
    loop {
        if interrupt.is_interrupted() {
            return Err("Switch cancelled".into());
        }
        if Instant::now() >= deadline {
            return Err("The new stream did not start in time.".into());
        }
        let ready = if let Some(file) = &warm {
            // The seek flushed the queues. An item sent concurrently with the flush can
            // carry the old serial, so require at least two items on each selected track.
            let video_ready = !video || pipeline.video_rx().len() >= 2;
            let audio_ready = !pipeline.has_audio() || pipeline.audio_rx().len() >= 2;
            if video_ready
                && audio_ready
                && let Ok(mut file) = file.try_lock()
            {
                file.buffer_ahead(ORIGINAL_PREROLL_BUFFER, deadline)
                    .map_err(|error| error.to_string())?;
                check_preroll(&pipeline)?;
                true
            } else {
                false
            }
        } else if video {
            !pipeline.video_rx().is_empty()
        } else {
            !pipeline.audio_rx().is_empty()
        };
        if ready {
            return Ok(pipeline);
        }
        check_preroll(&pipeline)?;
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[cfg(feature = "ffmpeg")]
fn check_preroll(pipeline: &Pipeline) -> Result<(), String> {
    for event in pipeline.events().try_iter() {
        if let kinora_media::PipelineEvent::Error(error) = event {
            return Err(error);
        }
    }
    Ok(())
}

#[cfg(not(feature = "ffmpeg"))]
pub(super) fn prepare(
    _source: SwitchSource,
    _start_us: Micros,
    _target: AudioTarget,
    _interrupt: InterruptHandle,
    _upgrade_deadline: Option<Instant>,
) -> Result<Pipeline, String> {
    Err("Quality switching needs the FFmpeg decoder.".into())
}

impl Worker {
    /// Start preparing a replacement source for the session that is open now.
    pub(super) fn begin_switch(&mut self, session: u64, spec: SwitchSpec) {
        self.drop_switch(Some("A newer quality switch replaced this one."));
        let SwitchSpec {
            id,
            source,
            start_us,
            jump,
            cancel: _,
        } = spec;
        let Some(s) = self.session.as_ref().filter(|_| session == self.session_id) else {
            self.emit_switch(SwitchEvent::Failed(id, "Playback changed.".into()));
            return;
        };
        let target = s
            .audio
            .as_ref()
            .map_or_else(AudioTarget::default, |audio| AudioTarget {
                sample_rate: audio.output.sample_rate(),
                channels: audio.output.channels(),
            });
        let live = match &source {
            SwitchSource::Live(reader) => Some(reader.progress()),
            SwitchSource::Original { .. } => None,
        };
        let upgrade = match &source {
            SwitchSource::Original {
                file,
                upgrade: true,
                ..
            } => Some(OriginalUpgrade {
                deadline: Instant::now() + ORIGINAL_PREROLL_TIMEOUT,
                cancel: file.canceller(),
            }),
            _ => None,
        };
        let upgrade_deadline = upgrade.as_ref().map(|upgrade| upgrade.deadline);
        let interrupt = InterruptHandle::new();
        let (results, wake) = (self.prep_tx.clone(), self.wake.clone());
        let thread_interrupt = interrupt.clone();
        let spawned = std::thread::Builder::new()
            .name("kinora-switch".into())
            .spawn(move || {
                let result = prepare(source, start_us, target, thread_interrupt, upgrade_deadline);
                let _ = results.send(Prepared { id, result });
                let _ = wake.try_send(());
            });
        if let Err(error) = spawned {
            self.emit_switch(SwitchEvent::Failed(id, error.to_string()));
            return;
        }
        self.switch = Some(PendingSwitch {
            id,
            start_us,
            jump,
            live,
            upgrade,
            interrupt,
            ready: None,
            cut: None,
        });
    }

    pub(super) fn prepared(&mut self, prepared: Prepared) {
        let Some(sw) = self.switch.as_mut().filter(|sw| sw.id == prepared.id) else {
            return;
        };
        match prepared.result {
            Ok(pipeline) => {
                sw.ready = Some(pipeline);
                self.drive_switch();
            }
            Err(error) => {
                tracing::warn!(%error, "quality switch could not be prepared");
                self.drop_switch(Some(&error));
            }
        }
    }

    /// Drop the pending switch. `failure` reports it to the app.
    pub(super) fn drop_switch(&mut self, failure: Option<&str>) {
        if let Some(sw) = self.switch.take() {
            if let Some(upgrade) = sw.upgrade {
                upgrade.cancel.cancel();
            }
            sw.interrupt.interrupt();
            if let Some(audio) = self.session.as_mut().and_then(|s| s.audio.as_mut()) {
                audio.cancel_handover();
            }
            if let Some(message) = failure {
                self.emit_switch(SwitchEvent::Failed(sw.id, message.to_owned()));
            }
        }
    }

    pub(super) fn emit_switch(&self, event: SwitchEvent) {
        let _ = self.switch_events.send(event);
        let _ = self.wake.try_send(());
    }

    /// Take the replacement over when its boundary is reached.
    pub(super) fn drive_switch(&mut self) {
        let Some(sw) = self.switch.as_mut() else {
            return;
        };
        let now = self.clock.now();
        if sw.cut.is_none()
            && let Some(upgrade) = &sw.upgrade
            && (Instant::now() >= upgrade.deadline
                || now.saturating_add(ORIGINAL_CUT_MARGIN_US) >= sw.start_us)
        {
            self.drop_switch(Some("Original quality was not ready for the handover."));
            return;
        }
        if sw.ready.is_none() {
            return;
        }
        let Some(s) = self.session.as_mut() else {
            return;
        };
        let cut = *sw.cut.get_or_insert(if sw.jump || sw.upgrade.is_some() {
            sw.start_us
        } else {
            // A late switch skips the content the clock has already passed.
            sw.start_us.max(now.saturating_add(AUDIO_AHEAD))
        });
        let from_original = sw.live.as_ref().filter(|_| !s.live);
        // A dry Original may run out before the keyframe, or the decoder may be ready
        // after the clock has passed the first fragment. Cover the actual cut in both cases.
        if !sw.jump && from_original.is_some_and(|live| !live.covers(now.max(cut))) {
            return;
        }
        if !sw.jump
            && let Some(audio) = &mut s.audio
        {
            audio.begin_handover(cut);
        }
        let due = sw.jump
            || now.saturating_add(s.frame_period) >= cut
            // The old decoder has nothing more to show: do not wait for a clock that is not coming.
            || (sw.upgrade.is_none()
                && from_original.is_none()
                && s.video_eof
                && s.early_frame.is_none()
                && s.pipeline.video_rx().is_empty());
        if due {
            self.handover();
        }
    }

    fn handover(&mut self) {
        let Some(mut sw) = self.switch.take() else {
            return;
        };
        let (Some(new), Some(s)) = (sw.ready.take(), self.session.as_mut()) else {
            return;
        };
        let start = sw.start_us;
        if sw.jump {
            if let Some(audio) = &mut s.audio {
                audio.output.flush();
                audio.reset();
            }
            self.clock.set(start);
            s.last_video_end = start;
            s.last_video_pts = None;
            s.silent_audio_end = start;
            s.preview = self.state != PlaybackState::Playing && new.has_video();
        } else if let Some(audio) = &mut s.audio {
            audio.end_handover();
        }
        s.frame_period = new
            .info()
            .frame_rate
            .filter(|fps| *fps > 0.0)
            .map_or(s.frame_period, |fps| {
                ((1_000_000.0 / fps).round() as Micros).max(1)
            });
        s.video_eof = !new.has_video();
        s.audio_eof = !new.has_audio();
        s.early_frame = None;
        s.audio_deadline = None;
        s.stepped = false;
        s.snap_clock = false;
        s.live = sw.live.is_some();
        // The old decoder (and its sandbox) is torn down here.
        s.pipeline = new;
        tracing::info!(
            start_us = start,
            jump = sw.jump,
            live = s.live,
            "quality switch took over"
        );
        self.emit(Event::Position(self.clock.now().max(0)));
        self.emit_switch(SwitchEvent::Committed(sw.id));
    }
}

impl AudioFeed {
    /// Old audio stops at `cut`; the next `feed` continues from the replacement decoder.
    pub(super) fn begin_handover(&mut self, cut: Micros) {
        if self.cut.is_none() {
            self.cut = Some(cut);
            self.after_cut = false;
            self.swapped = false;
        }
    }

    /// The replacement is the pipeline now; its audio is trimmed to the cut until aligned.
    pub(super) fn end_handover(&mut self) {
        if self.cut.is_some() {
            self.swapped = true;
            self.after_cut = true;
        }
    }

    pub(super) fn cancel_handover(&mut self) {
        self.cut = None;
        self.after_cut = false;
        self.swapped = false;
    }
}
