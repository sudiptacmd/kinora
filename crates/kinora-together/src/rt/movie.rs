//! Per-viewer quality selection and the Watch Together movie transport.

mod abr;
mod guest;
mod host;

pub use abr::{AutoQuality, QualityState, QualityTier};
pub use guest::{GuestMovie, LiveMovieReader, MovieSwitch, PendingMovie};
pub use host::HostMovie;

pub(crate) use guest::read_movie_chunk;
pub(crate) use host::{MoviePeer, serve_movie};

use kinora_core::Micros;
use kinora_core::rt::Tier;
use kinora_core::rt::movie::MovieTier;
use serde::{Deserialize, Serialize};

use crate::protocol::ProtocolError;

pub(crate) const MOVIE_FEATURE: u64 = 1;
pub(crate) const MOVIE_CHUNK_TAG: u8 = 3;
const PREFETCH_US: Micros = 8_000_000;
const MAX_MOVIE_INIT: usize = 128 * 1024;
const MAX_TIME: Micros = 366 * 24 * 60 * 60 * 1_000_000;

/// Host-probed movie options and the position at which the current epoch began.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MovieCatalog {
    pub epoch: u64,
    pub origin_us: Micros,
    pub source_height: u32,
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
            .clone()
            .ok()
    }
}

/// Text subtitle on the host movie timeline. Guests discard cues from previous epochs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MovieSubtitle {
    pub epoch: u64,
    pub start_us: Micros,
    pub end_us: Micros,
    pub text: String,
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
    pub epoch: u64,
    pub tier: Tier,
    pub start_us: Micros,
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
    pub epoch: u64,
    pub tier: Tier,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MovieEnd {
    Eof,
    Restarted,
    Unavailable,
    EncoderFailed,
}
