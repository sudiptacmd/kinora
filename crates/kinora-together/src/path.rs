//! Which route a peer connection is using right now: direct UDP or an iroh relay.

/// The route a connection currently sends on.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum PathKind {
    /// Not known yet (handshake still running, or no path selected).
    #[default]
    Unknown,
    /// A direct UDP path (LAN or hole-punched).
    Direct,
    /// Through an iroh relay. `region` is the relay's short name, e.g. `aps1`, `use1`.
    Relayed {
        /// Short relay name taken from the relay host name (`aps1-1.relay...` -> `aps1`).
        region: String,
    },
}

impl PathKind {
    /// True when traffic goes through a relay (one TCP stream: no drop-on-congestion).
    pub fn is_relayed(&self) -> bool {
        matches!(self, Self::Relayed { .. })
    }
}

/// The route `conn` is using now. Cheap; call it as often as needed.
pub(crate) fn path_kind(conn: &iroh::endpoint::Connection) -> PathKind {
    // TODO(agent A): inspect `conn.paths()` and return Direct / Relayed { region }.
    let _ = conn;
    PathKind::Unknown
}
