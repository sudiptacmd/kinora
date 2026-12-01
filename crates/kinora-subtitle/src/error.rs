//! Error type shared by parsers and online providers.

use thiserror::Error;

/// Convenient result alias.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Errors returned by this crate. Parsers only fail on size limits and unknown formats; malformed
/// *content* never errors, it simply yields fewer cues.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum Error {
    /// Input exceeds [`crate::MAX_INPUT_BYTES`].
    #[error("subtitle input too large: {size} bytes (max {max})")]
    InputTooLarge {
        /// Actual size.
        size: usize,
        /// Configured maximum.
        max: usize,
    },
    /// The subtitle format could not be determined.
    #[error("unknown subtitle format")]
    UnknownFormat,
    /// I/O failure.
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    /// The search query lacks required fields.
    #[error("invalid query: {0}")]
    InvalidQuery(&'static str),
    /// A result from a different provider was passed to `download`.
    #[error("result belongs to another provider")]
    WrongProvider,
    /// The file is too small to be hashed (OpenSubtitles needs at least 128 KiB).
    #[error("file too small to hash")]
    FileTooSmall,
    /// Transport-level HTTP failure (DNS, TLS, timeout, ...).
    #[error("http error: {0}")]
    Http(String),
    /// Server answered with an unexpected status.
    #[error("unexpected http status {status}: {message}")]
    Status {
        /// HTTP status code.
        status: u16,
        /// Server-provided message, if any.
        message: String,
    },
    /// Missing or rejected credentials / API key.
    #[error("authentication failed: {0}")]
    Auth(String),
    /// Too many requests.
    #[error("rate limited (retry after {retry_after_secs:?} s)")]
    RateLimited {
        /// Seconds to wait, when the server told us.
        retry_after_secs: Option<u64>,
    },
    /// Download quota exhausted.
    #[error("download quota exceeded: {0}")]
    QuotaExceeded(String),
    /// A response exceeded the size cap.
    #[error("response too large (max {max} bytes)")]
    ResponseTooLarge {
        /// Configured maximum.
        max: usize,
    },
    /// A response could not be understood.
    #[error("malformed response: {0}")]
    BadResponse(String),
    /// Archive could not be read.
    #[error("zip error: {0}")]
    Zip(String),
    /// Archive contains an unsafe entry (path traversal, absolute path, ...).
    #[error("unsafe archive entry: {0}")]
    UnsafeArchive(String),
    /// Archive has no subtitle file inside.
    #[error("no subtitle file in archive")]
    NoSubtitleInArchive,
}
