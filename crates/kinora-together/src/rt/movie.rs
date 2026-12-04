//! Per-viewer quality selection and the Watch Together movie transport.

mod abr;
mod guest;
mod host;
mod ladder;
mod link;
#[cfg(all(test, feature = "ffmpeg-tests"))]
mod smooth;

pub use abr::{AutoQuality, QualityState, QualityTier};
pub use guest::{GuestMovie, LiveMovieReader, LiveProgress, MovieSwitch, PendingMovie, StartPlan};
pub use host::HostMovie;
pub use ladder::{Ladder, Reading, Sighting};
pub use link::{HOST_PACED_BUFFER, LinkEstimator, ORIGINAL_PACED_BUFFER};

pub(crate) use guest::read_movie_chunk;
pub(crate) use host::{MoviePacer, MoviePeer, serve_movie};

use kinora_core::Micros;
use kinora_core::rt::Tier;
use kinora_core::rt::movie::MovieTier;
use serde::{Deserialize, Serialize};
use std::time::Duration;

use crate::protocol::ProtocolError;

pub(crate) const MOVIE_FEATURE: u64 = 1;
/// Size of the range read that measures the link before the movie opens.
pub(crate) const PROBE_BYTES: u64 = 64 * 1024;
pub(crate) const MOVIE_CHUNK_TAG: u8 = 3;
/// A fragment's sequence number rides in the stream token above this bit.
pub(crate) const SEQ_SHIFT: u32 = 48;
const MAX_REQUEST_LEAD_US: Micros = 8_000_000;
const MAX_MOVIE_INIT: usize = 128 * 1024;
const MAX_TIME: Micros = 366 * 24 * 60 * 60 * 1_000_000;

/// Range data to have in hand at an Original handover, in addition to decoded output.
pub const ORIGINAL_PREROLL_BUFFER: Duration = Duration::from_secs(3);
/// Maximum time an Original upgrade can spend opening and warming up.
pub const ORIGINAL_PREROLL_TIMEOUT: Duration = Duration::from_secs(8);
/// Keep enough lead for the audio already queued in the playback device.
pub const ORIGINAL_CUT_MARGIN_US: Micros = 400_000;

/// Host-probed movie options and the position at which the current epoch began.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MovieCatalog {
    /// Identifies an uninterrupted run of the host's current track selection.
    pub epoch: u64,
    /// First GOP boundary for this epoch, in movie microseconds.
    pub origin_us: Micros,
    /// Source video height, used to hide tiers that would upscale it.
    pub source_height: u32,
    /// Probed tiers in ascending quality order, including unavailability reasons.
    pub tiers: Vec<MovieTier>,
    /// Original becomes available to everyone when the host encoder fails.
    pub failed: bool,
}

impl MovieCatalog {
    pub(crate) fn validate(&self) -> Result<(), ProtocolError> {
        if self.epoch == 0
            || !(0..=MAX_TIME).contains(&self.origin_us)
            || self.tiers.len() > 4
            || self.tiers.windows(2).any(|w| w[0].tier >= w[1].tier)
            || self.tiers.iter().any(|tier| {
                tier.tier
                    .height()
                    .is_none_or(|height| height > self.source_height)
                    || match &tier.bitrate_bps {
                        Ok(bps) => !(1..=10_000_000).contains(bps),
                        Err(reason) => reason.is_empty() || reason.len() > 256,
                    }
            })
        {
            return Err(ProtocolError::Invalid("movie catalog"));
        }
        Ok(())
    }

    fn bitrate(&self, tier: Tier) -> Option<u64> {
        self.tiers
            .iter()
            .find(|item| item.tier == tier)?
            .bitrate_bps
            .as_ref()
            .ok()
            .copied()
    }
}

/// Text subtitle on the host movie timeline. Guests discard cues from previous epochs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MovieSubtitle {
    /// Epoch that produced this cue.
    pub epoch: u64,
    /// Cue start on the shared timeline in microseconds.
    pub start_us: Micros,
    /// Cue end on the shared timeline in microseconds.
    pub end_us: Micros,
    /// Subtitle contents.
    pub text: String,
    /// Whether the text uses ASS syntax.
    pub is_ass: bool,
}

impl MovieSubtitle {
    pub(crate) fn validate(&self) -> Result<(), ProtocolError> {
        if self.epoch == 0
            || !(0..=MAX_TIME).contains(&self.start_us)
            || !(self.start_us..=MAX_TIME).contains(&self.end_us)
            || self.text.len() > 16 * 1024
            || self.text.contains('\0')
        {
            return Err(ProtocolError::Invalid("movie subtitle"));
        }
        Ok(())
    }
}

/// Requested starting point for an independent tier reader.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MovieRequest {
    /// Catalog epoch the guest is requesting.
    pub epoch: u64,
    /// Preferred transcoded tier.
    pub tier: Tier,
    /// Requested keyframe boundary in movie microseconds.
    pub start_us: Micros,
    /// Whether playback needs the fragment ahead of background prefetch.
    pub urgent: bool,
    pub(crate) stream: u64,
}

impl MovieRequest {
    pub(crate) fn validate(&self) -> Result<(), ProtocolError> {
        if self.epoch == 0 || !self.tier.is_transcoded() || !(0..=MAX_TIME).contains(&self.start_us)
        {
            return Err(ProtocolError::Invalid("movie request"));
        }
        Ok(())
    }
}

/// Accepted tier and initial keyframe timestamp on the unchanged host movie timeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MovieStart {
    /// Epoch of the chosen reader.
    pub epoch: u64,
    /// Concrete tier assigned by the host.
    pub tier: Tier,
    /// First keyframe on the shared timeline in microseconds.
    pub start_us: Micros,
}

impl MovieStart {
    pub(crate) fn validate(&self) -> Result<(), ProtocolError> {
        MovieRequest {
            epoch: self.epoch,
            tier: self.tier,
            start_us: self.start_us,
            urgent: false,
            stream: 0,
        }
        .validate()
    }
}

/// Terminal status for a live tier reader.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MovieEnd {
    /// The movie ended.
    Eof,
    /// A new epoch or policy change invalidated this reader.
    Restarted,
    /// The request could not be assigned to an eligible session.
    Unavailable,
    /// Encoding failed and the host restored access to Original.
    EncoderFailed,
}
