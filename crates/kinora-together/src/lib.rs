//! Peer-to-peer Watch Together sessions and a seekable remote media source.
#![forbid(unsafe_code)]

mod cache;
pub mod fingerprint;
pub mod guest;
pub mod host;
pub mod protocol;
mod runtime;
mod session;
pub mod sync;

pub use guest::{GuestOptions, GuestSession, RemoteFile};
pub use host::{HostEvent, HostSession, JoinApproval};
pub use protocol::{FileIdentity, FileMeta, JoinMode, SocialMessage, Sync};
pub use session::{ClockEstimate, NetworkMode, local_time_us};
pub use sync::{LocalPlayback, SyncAction, SyncController};

/// An error from a Watch Together session.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Protocol(#[from] protocol::ProtocolError),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("iroh transport failed: {0}")]
    Transport(String),
    #[error("invalid Watch Together ticket")]
    InvalidTicket,
    #[error("the host declined the join request")]
    JoinRejected,
    #[error("{0} timed out")]
    Timeout(&'static str),
    #[error("session closed")]
    Closed,
    #[error("outgoing message queue is full")]
    QueueFull,
    #[error("invalid session configuration: {0}")]
    Configuration(&'static str),
    #[error(transparent)]
    Task(#[from] tokio::task::JoinError),
}

impl Error {
    fn transport(error: impl std::fmt::Display) -> Self {
        Self::Transport(error.to_string())
    }
}

type Result<T> = std::result::Result<T, Error>;
