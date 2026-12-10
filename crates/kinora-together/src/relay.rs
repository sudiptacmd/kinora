//! Home relay selection for [`NetworkMode::RelayAndDirect`](crate::NetworkMode).
//!
//! A host's home relay is where guests meet it when no direct path forms, so a far relay adds
//! its round trip twice. iroh picks the home relay from its own probes, which can land on a
//! relay on another continent. This module measures the default n0 relays itself and pins the
//! home relay to the nearest one (or to the region the user chose).
//!
//! # Why a single-relay map is safe (iroh 1.5.0 source)
//!
//! The pinned relay is applied as `RelayMode::Custom` holding only that relay. That does not stop
//! this endpoint from reaching a peer whose home relay is a different one:
//! - `iroh-1.5.0/src/socket/transports/relay/actor.rs` `start_active_relay` (~line 1389) opens a
//!   connection to whatever [`RelayUrl`](iroh::RelayUrl) the remote advertises; the endpoint's
//!   relay map is consulted only for an optional auth token (`.get(&url).and_then(..)`, which
//!   is simply `None` for an unknown relay).
//! - `iroh-1.5.0/src/socket.rs` uses the relay map only to decide whether net_report runs
//!   (`is_empty`, ~lines 795 and 1773) and for runtime `insert`/`remove`; dialing never checks
//!   membership.
//! - net_report (`net_report.rs` `add_report_history_and_set_preferred_relay`) picks the home
//!   relay from the relays it probed, which are exactly the map's entries. A map with one entry
//!   therefore forces that entry as home relay, which a full map cannot do (there is no API to
//!   pin the preferred relay while keeping the others in the map).
//!
//! - `iroh-1.5.0/src/endpoint.rs` `Builder::relay_mode` (~line 566) replaces the relay transport
//!   that `presets::N0` installed (it overwrites the existing `TransportConfig::Relay`), and
//!   `socket.rs` (~line 904) rejects more than one relay transport, so the custom map is the only
//!   one in effect.
//!
//! So a guest whose map holds only `aps1` still connects through the host's `use1` URL in the
//! ticket, and the reverse. The cost of the single-entry map is that this endpoint has no
//! fallback home relay if the pinned one goes down; the endpoint is short lived (one session)
//! and a failed pick falls back to iroh's own choice (`Nearest`, `Iroh`) before bind.

use std::time::{Duration, Instant};

use iroh::{Endpoint, RelayConfig, RelayMap, RelayMode, RelayUrl, Watcher};
use tokio::net::{TcpStream, lookup_host};
use tokio::time::timeout;

use crate::tuning::RelayChoice;

/// One probe may take this long (DNS plus TCP connect).
const PROBE_TIMEOUT: Duration = Duration::from_millis(1500);
/// All probes together never delay the bind by more than this.
const TOTAL_TIMEOUT: Duration = Duration::from_millis(2000);
/// Set to skip network probing (tests, offline CI): iroh then chooses its own relay.
const SKIP_ENV: &str = "KINORA_NO_RELAY_PROBE";

/// The default n0 production relays.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Region {
    UsEast,
    UsWest,
    Europe,
    AsiaPacific,
}

impl Region {
    pub(crate) const ALL: [Region; 4] = [
        Region::UsEast,
        Region::UsWest,
        Region::Europe,
        Region::AsiaPacific,
    ];

    fn host(self) -> &'static str {
        use iroh::defaults::prod::{
            AP_RELAY_HOSTNAME, EU_RELAY_HOSTNAME, NA_EAST_RELAY_HOSTNAME, NA_WEST_RELAY_HOSTNAME,
        };
        let host = match self {
            Region::UsEast => NA_EAST_RELAY_HOSTNAME,
            Region::UsWest => NA_WEST_RELAY_HOSTNAME,
            Region::Europe => EU_RELAY_HOSTNAME,
            Region::AsiaPacific => AP_RELAY_HOSTNAME,
        };
        host.trim_end_matches('.')
    }

    fn short(self) -> &'static str {
        match self {
            Region::UsEast => "use1",
            Region::UsWest => "usw1",
            Region::Europe => "euc1",
            Region::AsiaPacific => "aps1",
        }
    }

    fn map(self) -> RelayMap {
        use iroh::defaults::prod::{
            default_ap_relay, default_eu_relay, default_na_east_relay, default_na_west_relay,
        };
        RelayMap::from_iter([match self {
            Region::UsEast => default_na_east_relay(),
            Region::UsWest => default_na_west_relay(),
            Region::Europe => default_eu_relay(),
            Region::AsiaPacific => default_ap_relay(),
        }])
    }
}

/// Region a fixed choice names; `None` for `Nearest` and `Iroh`.
fn fixed_region(choice: RelayChoice) -> Option<Region> {
    match choice {
        RelayChoice::UsEast => Some(Region::UsEast),
        RelayChoice::UsWest => Some(Region::UsWest),
        RelayChoice::Europe => Some(Region::Europe),
        RelayChoice::AsiaPacific => Some(Region::AsiaPacific),
        RelayChoice::Nearest | RelayChoice::Iroh | RelayChoice::Custom(_) => None,
    }
}

/// The relay with the shortest successful probe; ties go to the earlier entry.
fn fastest(probes: &[(Region, Option<Duration>)]) -> Option<Region> {
    probes
        .iter()
        .filter_map(|(region, rtt)| rtt.map(|rtt| (*region, rtt)))
        .min_by_key(|(_, rtt)| *rtt)
        .map(|(region, _)| region)
}

/// Which relay to pin for `choice` given probe results; `None` leaves the choice to iroh.
fn pick(choice: RelayChoice, probes: &[(Region, Option<Duration>)]) -> Option<Region> {
    match choice {
        RelayChoice::Iroh | RelayChoice::Custom(_) => None,
        RelayChoice::Nearest => fastest(probes),
        fixed => fixed_region(fixed),
    }
}

/// TCP connect time to one relay's HTTPS port, resolution excluded. `None` when unreachable.
async fn probe_one(region: Region) -> Option<Duration> {
    timeout(PROBE_TIMEOUT, async {
        // IPv4 first: on networks with broken IPv6 (common behind CGNAT) an IPv6 connect would
        // hang until the timeout and the probe would wrongly report the relay unreachable.
        let addrs: Vec<_> = lookup_host((region.host(), 443)).await.ok()?.collect();
        let addr = addrs
            .iter()
            .find(|a| a.is_ipv4())
            .or_else(|| addrs.first())
            .copied()?;
        let started = Instant::now();
        let stream = TcpStream::connect(addr).await.ok()?;
        let elapsed = started.elapsed();
        drop(stream);
        Some(elapsed)
    })
    .await
    .ok()
    .flatten()
}

/// Probe every default relay at once. Relays that miss the deadline report `None`.
async fn probe_all() -> Vec<(Region, Option<Duration>)> {
    let probes = async {
        let (a, b, c, d) = tokio::join!(
            probe_one(Region::ALL[0]),
            probe_one(Region::ALL[1]),
            probe_one(Region::ALL[2]),
            probe_one(Region::ALL[3]),
        );
        vec![
            (Region::ALL[0], a),
            (Region::ALL[1], b),
            (Region::ALL[2], c),
            (Region::ALL[3], d),
        ]
    };
    timeout(TOTAL_TIMEOUT, probes)
        .await
        .unwrap_or_else(|_| Region::ALL.iter().map(|r| (*r, None)).collect())
}

/// The relay setup chosen for an endpoint.
pub(crate) struct Selected {
    /// What to pass to the endpoint builder, or `None` to keep the preset's default.
    pub(crate) mode: Option<RelayMode>,
    /// Every relay the endpoint holds in its map once bound with `mode`.
    pub(crate) urls: Vec<RelayUrl>,
}

fn urls_of(map: &RelayMap) -> Vec<RelayUrl> {
    map.urls::<Vec<_>>()
}

/// The relay mode to bind with (or `None` to keep iroh's default, which does its own probing)
/// and the relays that map will hold.
pub(crate) async fn select(choice: RelayChoice) -> Selected {
    let default = || iroh::endpoint::default_relay_mode().relay_map();
    if let RelayChoice::Custom(custom) = choice {
        if let Some(url) = custom.url() {
            tracing::info!(relay = %url, "pinning custom home relay");
            let map = RelayMap::from_iter([url]);
            return Selected {
                urls: urls_of(&map),
                mode: Some(RelayMode::Custom(map)),
            };
        }
        tracing::warn!("custom relay URL is unusable, using iroh's default relays");
        return Selected {
            mode: None,
            urls: urls_of(&default()),
        };
    }
    if choice == RelayChoice::Iroh || iroh::endpoint::force_staging_infra() {
        return Selected {
            mode: None,
            urls: urls_of(&default()),
        };
    }
    let probes = if choice == RelayChoice::Nearest {
        if std::env::var_os(SKIP_ENV).is_some() {
            Vec::new()
        } else {
            probe_all().await
        }
    } else {
        Vec::new()
    };
    let picked = pick(choice, &probes);
    let summary: Vec<String> = probes
        .iter()
        .map(|(region, rtt)| match rtt {
            Some(rtt) => format!("{} {} ms", region.short(), rtt.as_millis()),
            None => format!("{} unreachable", region.short()),
        })
        .collect();
    match picked {
        Some(region) => {
            tracing::info!(?choice, home = region.short(), probes = ?summary, "pinning home relay");
            let map = region.map();
            Selected {
                urls: urls_of(&map),
                mode: Some(RelayMode::Custom(map)),
            }
        }
        None => {
            tracing::info!(?choice, probes = ?summary, "no relay pinned, iroh chooses");
            Selected {
                mode: None,
                urls: urls_of(&default()),
            }
        }
    }
}

/// What a runtime relay change must do to the endpoint's relay map.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct MapDiff {
    pub(crate) insert: Vec<RelayUrl>,
    pub(crate) remove: Vec<RelayUrl>,
}

/// Which relays to add and drop to go from `current` to `wanted`. Relays in both stay untouched,
/// so a connection to a kept relay is never reset.
pub(crate) fn diff(current: &[RelayUrl], wanted: &[RelayUrl]) -> MapDiff {
    MapDiff {
        insert: wanted
            .iter()
            .filter(|url| !current.contains(url))
            .cloned()
            .collect(),
        remove: current
            .iter()
            .filter(|url| !wanted.contains(url))
            .cloned()
            .collect(),
    }
}

/// Re-home a running endpoint on the relay `choice` names, without rebinding: new relays are
/// inserted first (so there is always a relay to be homed on), then the old ones removed; iroh
/// re-runs its network report and picks the new home relay. Returns the relays now in the map.
///
/// Peers on a direct path are not affected. A peer reaching this endpoint through the *old* home
/// relay keeps that path only as long as iroh keeps its relay connection open, so such peers must
/// learn the new ticket (see the host's ticket push and the guest's auto-reconnect).
pub(crate) async fn rehome(
    endpoint: &Endpoint,
    current: &[RelayUrl],
    choice: RelayChoice,
) -> Vec<RelayUrl> {
    let wanted = select(choice).await.urls;
    let change = diff(current, &wanted);
    let mut now: Vec<RelayUrl> = current.to_vec();
    for url in change.insert {
        let config = std::sync::Arc::new(RelayConfig::from(url.clone()));
        endpoint.insert_relay(url.clone(), config).await;
        now.push(url);
    }
    for url in change.remove {
        endpoint.remove_relay(&url).await;
        now.retain(|kept| *kept != url);
    }
    now
}

/// Once `endpoint` is online, log its home relay and the relay latencies iroh measured.
pub(crate) fn log_when_online(endpoint: Endpoint) {
    tokio::spawn(async move {
        if timeout(Duration::from_secs(20), endpoint.online())
            .await
            .is_err()
        {
            tracing::warn!("endpoint did not reach a relay within 20 s");
            return;
        }
        let home: Vec<String> = endpoint
            .addr()
            .relay_urls()
            .map(ToString::to_string)
            .collect();
        let latencies: Vec<String> = endpoint
            .net_report()
            .get()
            .map(|report| {
                report
                    .relay_latency
                    .iter()
                    .map(|(probe, url, rtt)| format!("{url} {probe:?} {} ms", rtt.as_millis()))
                    .collect()
            })
            .unwrap_or_default();
        tracing::info!(?home, ?latencies, "endpoint online");
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Option<Duration> {
        Some(Duration::from_millis(n))
    }

    #[test]
    fn fastest_ignores_failures_and_breaks_ties_by_order() {
        let probes = [
            (Region::UsEast, ms(280)),
            (Region::UsWest, None),
            (Region::Europe, ms(150)),
            (Region::AsiaPacific, ms(65)),
        ];
        assert_eq!(fastest(&probes), Some(Region::AsiaPacific));
        let tie = [(Region::UsEast, ms(10)), (Region::Europe, ms(10))];
        assert_eq!(fastest(&tie), Some(Region::UsEast));
    }

    #[test]
    fn nearest_falls_back_to_iroh_when_every_probe_fails() {
        let dead: Vec<_> = Region::ALL.iter().map(|r| (*r, None)).collect();
        assert_eq!(pick(RelayChoice::Nearest, &dead), None);
        assert_eq!(pick(RelayChoice::Nearest, &[]), None);
    }

    #[test]
    fn explicit_choices_ignore_probes() {
        let probes = [(Region::UsEast, ms(1))];
        assert_eq!(pick(RelayChoice::Iroh, &probes), None);
        assert_eq!(
            pick(RelayChoice::AsiaPacific, &probes),
            Some(Region::AsiaPacific)
        );
        assert_eq!(pick(RelayChoice::UsWest, &[]), Some(Region::UsWest));
        assert_eq!(pick(RelayChoice::Europe, &[]), Some(Region::Europe));
        assert_eq!(pick(RelayChoice::UsEast, &[]), Some(Region::UsEast));
    }

    fn url(text: &str) -> RelayUrl {
        text.parse().unwrap()
    }

    #[test]
    fn diff_keeps_shared_relays_and_inserts_before_removing() {
        let a = url("https://a.example/");
        let b = url("https://b.example/");
        let c = url("https://c.example/");
        let change = diff(&[a.clone(), b.clone()], &[b.clone(), c.clone()]);
        assert_eq!(change.insert, vec![c]);
        assert_eq!(change.remove, vec![a]);
        assert_eq!(
            diff(std::slice::from_ref(&b), std::slice::from_ref(&b)),
            MapDiff::default()
        );
    }

    #[tokio::test]
    async fn custom_choice_pins_exactly_that_relay() {
        let choice = RelayChoice::custom("http://127.0.0.1:3340").unwrap();
        let selected = select(choice).await;
        assert_eq!(selected.urls, vec![url("http://127.0.0.1:3340/")]);
        assert!(matches!(selected.mode, Some(RelayMode::Custom(_))));
    }

    #[test]
    fn region_names_match_relay_hosts() {
        for region in Region::ALL {
            assert_eq!(crate::path::region_of_host(region.host()), region.short());
            assert_eq!(region.map().len(), 1);
        }
    }
}
