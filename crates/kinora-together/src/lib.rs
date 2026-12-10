//! Peer-to-peer Watch Together sessions and a seekable remote media source.
#![forbid(unsafe_code)]
#![deny(missing_docs)]

pub mod bandwidth;
mod cache;
pub mod code;
pub mod fingerprint;
pub mod guest;
pub mod host;
mod hostcode;
pub mod path;
pub mod prefetch;
pub mod protocol;
mod relay;
pub mod rt;
mod runtime;
pub mod service;
mod session;
pub mod sync;
pub mod tuning;

pub use code::{CodeClient, CodeError, DEFAULT_CODE_SERVER, RoomCode};
pub use guest::{
    ConnectionQuality, GuestOptions, GuestSession, PrefetchStatus, ReadCanceller, RemoteFile,
};
pub use host::{ChangeKind, HostEvent, HostSession, JoinApproval, NetworkChange};
pub use hostcode::CodeStatus;
pub use path::PathKind;
pub use prefetch::{PrefetchConfig, merge_ranges};
pub use protocol::{FileIdentity, FileMeta, JoinMode, PlaybackAction, SocialMessage, Sync};
pub use service::{
    GuestHandle, GuestUiEvent, HostHandle, HostUiEvent, LinkState, PeerId, Pending, TogetherService,
};
pub use session::{ClockEstimate, NetworkMode, Route, local_time_us};
pub use sync::{LocalPlayback, SyncAction, SyncController};
pub use tuning::{CustomRelay, NetTuning, RelayChoice, RelayUrlError, SendCap};

/// An error from a Watch Together session.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A peer sent a malformed, oversized or unexpected message.
    #[error(transparent)]
    Protocol(#[from] protocol::ProtocolError),
    /// A local I/O failure.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// The iroh transport failed.
    #[error("iroh transport failed: {0}")]
    Transport(String),
    /// The ticket could not be parsed.
    #[error("invalid Watch Together ticket")]
    InvalidTicket,
    /// A room code could not be turned into a ticket.
    #[error(transparent)]
    Code(#[from] code::CodeError),
    /// The host denied or did not answer the join request.
    #[error("the host declined the join request")]
    JoinRejected,
    /// A protocol 2 join was refused with a specific reason.
    #[error(transparent)]
    JoinRefused(#[from] protocol::JoinRejectReason),
    /// The live tier ended, restarted or could not be started.
    #[error("movie stream ended: {0:?}")]
    Movie(rt::movie::MovieEnd),
    /// The named step took too long.
    #[error("{0} timed out")]
    Timeout(&'static str),
    /// The session ended.
    #[error("session closed")]
    Closed,
    /// Too many messages are waiting to be sent.
    #[error("outgoing message queue is full")]
    QueueFull,
    /// The caller supplied unusable settings.
    #[error("invalid session configuration: {0}")]
    Configuration(&'static str),
    /// A background task panicked or was cancelled.
    #[error(transparent)]
    Task(#[from] tokio::task::JoinError),
}

impl Error {
    fn transport(error: impl std::fmt::Display) -> Self {
        Self::Transport(error.to_string())
    }
}

type Result<T> = std::result::Result<T, Error>;
