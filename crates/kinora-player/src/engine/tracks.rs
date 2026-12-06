//! Track switching, subtitle hand-off and sync diagnostics for the player worker.

use std::cell::Cell;
use std::time::{Duration, Instant};

use kinora_core::{Event, PlaybackState, TrackKind};

use super::Worker;

thread_local! {
    static LAST_SYNC_LOG: Cell<Option<Instant>> = const { Cell::new(None) };
}

impl Worker {
    /// Move decoded embedded subtitle events to the UI-facing buffer.
    pub(super) fn pump_subtitles(&mut self) {
        let Some(s) = self.session.as_ref() else {
            return;
        };
        let mut events = Vec::new();
        while let Some(event) = s.pipeline.try_recv_subtitle() {
            events.push(event);
            if events.len() >= 256 {
                break;
            }
        }
        if events.is_empty() {
            return;
        }
        let header = s.pipeline.subtitle_header();
        self.subs.publish(self.session_id, events, header);
        let _ = self.wake.try_send(());
    }

    /// Switch the audio, video or subtitle track without interrupting playback.
    pub(super) fn select_track(&mut self, kind: TrackKind, id: Option<u32>) {
        let position = self.clock.now();
        let Some(s) = self.session.as_mut() else {
            return;
        };
        if s.pipeline.selected_track(kind.clone()) == id {
            return;
        }
        if kind == TrackKind::Subtitle {
            if let Err(error) = s.pipeline.select_track(kind, id) {
                tracing::warn!(%error, "subtitle track switch failed");
            }
            self.subs.reset(self.session_id);
            if id.is_some() && self.state != PlaybackState::Playing {
                // Paused: re-read from the current position so the cue on screen shows up.
                self.seek(position, true);
            }
            return;
        }
        match s.pipeline.select_track_at(kind.clone(), id, position) {
            Ok(_) => {
                // The pipeline flushed its queues and restarts at `position`, like after a seek.
                self.subs.reset(self.session_id);
                if let Some(audio) = &mut s.audio {
                    audio.output.flush();
                    audio.reset();
                }
                s.early_frame = None;
                s.preview = s.pipeline.has_video();
                s.last_video_end = position;
                s.last_video_pts = None;
                s.silent_audio_end = position;
                s.video_eof = !s.pipeline.has_video();
                s.audio_eof = !s.pipeline.has_audio();
                s.audio_deadline = None;
                tracing::info!(?kind, ?id, position_us = position, "track switched");
            }
            Err(error) => {
                tracing::warn!(%error, "track switch failed");
                self.emit(Event::Error("That track could not be selected.".into()));
            }
        }
    }

    /// Every two seconds of playback: log how far the clock and the shown picture are apart.
    pub(super) fn log_sync(&self, now: kinora_core::Micros, playing: bool) {
        if !playing || !tracing::enabled!(tracing::Level::DEBUG) {
            return;
        }
        let due = LAST_SYNC_LOG.with(|last| {
            let due = last
                .get()
                .is_none_or(|at| at.elapsed() >= Duration::from_secs(2));
            if due {
                last.set(Some(Instant::now()));
            }
            due
        });
        let Some(s) = self.session.as_ref().filter(|_| due) else {
            return;
        };
        let video = s.last_video_pts;
        tracing::debug!(
            clock_ms = now / 1000,
            video_pts_ms = video.map(|v| v / 1000),
            video_minus_clock_ms = video.map(|v| (v - now) / 1000),
            rate = self.params.rate(),
            audio_queued_ms = s
                .audio
                .as_ref()
                .map(|a| a.feeder.queued_duration().as_millis() as u64),
            underruns = s.audio.as_ref().map(|a| a.output.underruns()),
            "av sync"
        );
    }
}
