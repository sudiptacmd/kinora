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

impl PathKind {
    /// The copyable form carried in link statistics.
    pub fn link_path(&self) -> kinora_core::rt::LinkPath {
        use kinora_core::rt::{LinkPath, RelayRegion};
        match self {
            Self::Unknown => LinkPath::Unknown,
            Self::Direct => LinkPath::Direct,
            Self::Relayed { region } => LinkPath::Relay(RelayRegion::new(region)),
        }
    }
}

/// Short relay name from a relay host name: `aps1-1.relay.n0.iroh.link.` -> `aps1`.
pub(crate) fn region_of_host(host: &str) -> String {
    let first = host.trim_end_matches('.').split('.').next().unwrap_or("");
    match first.rsplit_once('-') {
        Some((name, n))
            if !name.is_empty() && !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) =>
        {
            name.to_owned()
        }
        _ => first.to_owned(),
    }
}

fn kind_of(addr: &iroh::TransportAddr) -> PathKind {
    match addr {
        iroh::TransportAddr::Relay(url) => PathKind::Relayed {
            region: region_of_host(url.host_str().unwrap_or("")),
        },
        iroh::TransportAddr::Ip(_) => PathKind::Direct,
        _ => PathKind::Unknown,
    }
}

/// The route `conn` is using now (its selected path). Cheap; call it as often as needed.
pub(crate) fn path_kind(conn: &iroh::endpoint::Connection) -> PathKind {
    let paths = conn.paths();
    for path in &paths {
        if path.is_selected() {
            return kind_of(path.remote_addr());
        }
    }
    PathKind::Unknown
}

/// Log every change of `conn`'s route until it closes. Spawns on the current runtime.
pub(crate) fn watch(conn: iroh::endpoint::Connection, who: String) {
    tokio::spawn(async move {
        let mut last = PathKind::Unknown;
        loop {
            let now = path_kind(&conn);
            if now != last {
                tracing::info!(peer = %who, from = ?last, to = ?now, "connection path changed");
                last = now;
            }
            tokio::select! {
                _ = conn.closed() => break,
                _ = tokio::time::sleep(std::time::Duration::from_millis(500)) => {}
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn region_is_first_label_without_instance_suffix() {
        assert_eq!(region_of_host("aps1-1.relay.n0.iroh.link."), "aps1");
        assert_eq!(region_of_host("use1-1.relay.n0.iroh.link"), "use1");
        assert_eq!(region_of_host("euc1-12.relay.example.com"), "euc1");
        assert_eq!(region_of_host("relay.example.com"), "relay");
        assert_eq!(region_of_host("my-relay.example.com"), "my-relay");
        assert_eq!(region_of_host("localhost"), "localhost");
        assert_eq!(region_of_host(""), "");
    }

    #[test]
    fn link_path_carries_the_region() {
        use kinora_core::rt::LinkPath;
        let kind = PathKind::Relayed {
            region: "aps1".into(),
        };
        match kind.link_path() {
            LinkPath::Relay(r) => assert_eq!(r.as_str(), "aps1"),
            other => panic!("{other:?}"),
        }
        assert_eq!(PathKind::Direct.link_path(), LinkPath::Direct);
    }
}
