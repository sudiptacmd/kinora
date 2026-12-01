//! Subtitle support for Kinora: parsers (SRT, WebVTT, ASS/SSA), a time-indexed [`Track`],
//! sidecar-file discovery and (feature `online`, default) online subtitle search.
//!
//! All parsers accept untrusted input: they never panic, cap input at [`MAX_INPUT_BYTES`] and
//! cues at [`MAX_CUES`], and auto-detect text encoding (see [`decode_text`]).
//!
//! ```
//! let track = kinora_subtitle::parse_any(b"1\n00:00:01,000 --> 00:00:02,000\nHi\n", Some("srt")).unwrap();
//! assert_eq!(track.active_at(1_500_000).count(), 1);
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod ass;
mod detect;
mod error;
mod model;
#[cfg(feature = "online")]
pub mod online;
mod sidecar;
pub mod srt;
mod text;
pub mod vtt;

pub use detect::{detect_format, parse_any};
pub use error::{Error, Result};
pub use model::{
    AssEvent, AssStyle, Cue, CueContent, DEFAULT_CUE_DURATION, Format, Micros, Rgba, Span,
    TextCue, TextStyle, Track,
};
pub use sidecar::{find_sidecar_subtitles, normalize_language};
pub use text::{MAX_CUES, MAX_INPUT_BYTES, decode_text};
