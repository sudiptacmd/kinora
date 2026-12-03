//! Shared boundary between the movie encoder and Together's transport.

use std::path::Path;
use std::sync::atomic::AtomicBool;

use bytes::Bytes;
use serde::{Deserialize, Serialize};

use super::Tier;
use crate::Micros;

/// Maximum initialization or fragment payload, including mux overhead.
pub const MAX_MOVIE_CHUNK: usize = 4 * 1024 * 1024;
pub const MOVIE_GOP_US: Micros = super::consts::MOVIE_GOP_SECS as Micros * 1_000_000;

/// Result of probing one tier. The bitrate includes audio and is used by guest ABR.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MovieTier {
    pub tier: Tier,
    pub bitrate_bps: Result<u64, String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MovieCapabilities {
    pub source_height: u32,
    pub tiers: Vec<MovieTier>,
}

/// Track IDs match the source's `TrackInfo::id`. Default picks FFmpeg's best track.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MovieAudio {
    #[default]
    Default,
    Track(u32),
    Off,
}

/// Selected host tracks. IDs are the same values used by the player.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MovieTracks {
    pub video: Option<u32>,
    pub audio: MovieAudio,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MovieEncode {
    pub tier: Tier,
    pub start_us: Micros,
    pub tracks: MovieTracks,
}

/// A single decoder/encoder run produces one initialization followed by keyframe fragments.
#[derive(Debug)]
pub enum MovieChunk {
    Init(Bytes),
    Fragment(Bytes),
}

/// Blocking host-side encoding interface. Implementations should observe cancellation
/// during encoding. Returning false from the output callback stops the run immediately.
pub trait MovieEncoder: Send + Sync {
    fn capabilities(&self) -> &MovieCapabilities;

    fn encode(
        &self,
        source: &Path,
        request: MovieEncode,
        stop: &AtomicBool,
        output: &mut dyn FnMut(MovieChunk) -> bool,
    ) -> Result<(), String>;
}
