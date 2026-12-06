//! Hand-off of decoded embedded subtitle events from the player worker thread to the UI.
//!
//! The worker drains the pipeline's subtitle queue and publishes into a small bounded buffer; the
//! UI takes everything that is new whenever it syncs with the engine. Seeks and track switches
//! bump a generation so the UI drops cues that belong to the old position or track.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use kinora_core::SubtitleEvent;

/// Most events kept between two UI syncs; the oldest are dropped first.
const MAX_BUFFERED: usize = 1024;

#[derive(Debug, Default)]
struct Buf {
    session: u64,
    generation: u64,
    gen_dirty: bool,
    header: Option<String>,
    header_dirty: bool,
    events: VecDeque<SubtitleEvent>,
}

/// New data for the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubBatch {
    pub generation: u64,
    /// Codec header of the active track, present only when it changed.
    pub header: Option<String>,
    pub events: Vec<SubtitleEvent>,
}

#[derive(Debug, Default, Clone)]
pub struct SubFeed(Arc<Mutex<Buf>>);

impl SubFeed {
    fn lock(&self) -> std::sync::MutexGuard<'_, Buf> {
        self.0.lock().unwrap_or_else(|error| error.into_inner())
    }

    /// Start a new playback session: everything published before is discarded.
    pub fn select(&self, session: u64) {
        let mut buf = self.lock();
        buf.session = session;
        buf.generation += 1;
        buf.gen_dirty = true;
        buf.events.clear();
        buf.header = None;
        buf.header_dirty = false;
    }

    /// Seek or track switch: drop buffered events and tell the UI to drop its copies.
    pub fn reset(&self, session: u64) {
        let mut buf = self.lock();
        if buf.session != session {
            return;
        }
        buf.generation += 1;
        buf.gen_dirty = true;
        buf.events.clear();
    }

    pub fn publish(&self, session: u64, events: Vec<SubtitleEvent>, header: Option<String>) {
        let mut buf = self.lock();
        if buf.session != session {
            return;
        }
        if header != buf.header {
            buf.header = header;
            buf.header_dirty = true;
        }
        for event in events {
            if buf.events.len() >= MAX_BUFFERED {
                buf.events.pop_front();
            }
            buf.events.push_back(event);
        }
    }

    /// Everything new since the previous call, or `None` when nothing changed.
    pub fn take(&self) -> Option<SubBatch> {
        let mut buf = self.lock();
        if buf.events.is_empty() && !buf.header_dirty && !buf.gen_dirty {
            return None;
        }
        buf.gen_dirty = false;
        let header = if buf.header_dirty {
            buf.header_dirty = false;
            buf.header.clone().or_else(|| Some(String::new()))
        } else {
            None
        };
        Some(SubBatch {
            generation: buf.generation,
            header,
            events: buf.events.drain(..).collect(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kinora_core::SubtitlePayload;

    fn event(start: i64) -> SubtitleEvent {
        SubtitleEvent {
            start,
            end: start + 1,
            payload: SubtitlePayload::Text("x".into(), false),
        }
    }

    #[test]
    fn take_is_none_until_something_is_published() {
        let feed = SubFeed::default();
        feed.select(1);
        assert!(feed.take().is_some()); // the new session's generation
        assert!(feed.take().is_none());
        feed.publish(1, vec![event(1)], Some("h".into()));
        let batch = feed.take().expect("batch");
        assert_eq!(batch.events.len(), 1);
        assert_eq!(batch.header.as_deref(), Some("h"));
        assert!(feed.take().is_none());
    }

    #[test]
    fn stale_sessions_are_ignored_and_reset_bumps_generation() {
        let feed = SubFeed::default();
        feed.select(2);
        let first = feed.take().expect("select").generation;
        feed.publish(1, vec![event(1)], None);
        assert!(feed.take().is_none());
        feed.publish(2, vec![event(1)], None);
        feed.reset(2);
        let batch = feed.take().expect("reset");
        assert!(batch.generation > first);
        assert!(batch.events.is_empty());
    }

    #[test]
    fn buffer_is_bounded() {
        let feed = SubFeed::default();
        feed.select(1);
        feed.publish(1, (0..MAX_BUFFERED as i64 + 10).map(event).collect(), None);
        let batch = feed.take().expect("batch");
        assert_eq!(batch.events.len(), MAX_BUFFERED);
        assert_eq!(batch.events[0].start, 10);
    }
}
