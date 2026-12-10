use std::future::Future;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use iroh::endpoint::{
    Connection, PortmapperConfig, QuicTransportConfig, RecvStream, SendStream, presets,
};
use iroh::{Endpoint, EndpointAddr, RelayMode, SecretKey};
use kinora_core::Micros;
use tokio::time::timeout;

use crate::protocol::{self, Dialect, Message, ProtocolError};
use crate::{Error, Result};

const TICKET_PREFIX: &str = "kinora1-";
const TICKET_BYTES: usize = 4096;
pub(crate) const CLOCK_SAMPLES: usize = 5;
pub(crate) const IO_TIMEOUT: Duration = Duration::from_secs(10);
pub(crate) const APPROVAL_TIMEOUT: Duration = Duration::from_secs(60);
pub(crate) const RANGE_TIMEOUT: Duration = Duration::from_secs(30);
pub(crate) const MAX_ACTIVE_RANGES: u8 = 8;
/// Extra stream slots so a quality switch can open its tier stream while a full set of range
/// reads of the original is still draining on a slow link.
pub(crate) const MOVIE_STREAM_SLOTS: u8 = 2;
pub(crate) const QUEUE_CAPACITY: usize = 64;

/// Select how peers establish a connection.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum NetworkMode {
    /// Use direct routes with iroh relays available as a fallback.
    #[default]
    RelayAndDirect,
    /// Use direct IP addresses. Relays, address lookup, and port mapping are disabled.
    DirectOnly,
    /// Use an IPv4 loopback socket for same-machine sessions.
    Loopback,
}

/// Bind an endpoint. Also returns the relays it holds in its map (empty without relays), which a
/// later runtime relay change diffs against.
pub(crate) async fn bind_endpoint(
    network: NetworkMode,
    host: bool,
    identity: Option<SecretKey>,
    tuning: crate::tuning::NetTuning,
) -> Result<(Endpoint, Vec<iroh::RelayUrl>)> {
    let mut builder = Endpoint::builder(presets::N0);
    if let Some(identity) = identity {
        builder = builder.secret_key(identity);
    }
    let mut relays = Vec::new();
    if network != NetworkMode::RelayAndDirect {
        builder = builder
            .relay_mode(RelayMode::Disabled)
            .clear_address_lookup()
            .portmapper_config(PortmapperConfig::Disabled);
    } else {
        let selected = crate::relay::select(tuning.relay).await;
        relays = selected.urls;
        if let Some(mode) = selected.mode {
            builder = builder.relay_mode(mode);
        }
    }
    if network == NetworkMode::Loopback {
        builder = builder
            .clear_ip_transports()
            .bind_addr(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .map_err(Error::transport)?;
    }

    // Window sizes come from the tuning (clamped to at least one video payload per stream).
    let tuning = tuning.clamped();
    let datagram_buffer = tuning.datagram_buffer_kib as usize * 1024;
    let stream_window = tuning.stream_window_kib * 1024;
    let mut transport = QuicTransportConfig::builder()
        .max_concurrent_uni_streams(8u8.into())
        .datagram_send_buffer_size(datagram_buffer)
        .datagram_receive_buffer_size(Some(datagram_buffer))
        .stream_receive_window(stream_window.into())
        .max_concurrent_bidi_streams(
            if host {
                MAX_ACTIVE_RANGES + MOVIE_STREAM_SLOTS + 1
            } else {
                0
            }
            .into(),
        );
    if host {
        builder = builder.alpns(vec![
            protocol::ALPN.to_vec(),
            protocol::LEGACY_ALPN.to_vec(),
        ]);
        transport = transport.send_window(u64::from(tuning.send_window_kib) * 1024);
    }
    if tuning.receive_window_kib != 0 {
        transport = transport.receive_window((tuning.receive_window_kib * 1024).into());
    }
    let endpoint = builder
        .transport_config(transport.build())
        .bind()
        .await
        .map_err(Error::transport)?;
    if network == NetworkMode::RelayAndDirect {
        crate::relay::log_when_online(endpoint.clone());
    }
    Ok((endpoint, relays))
}

const B32: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";
const MAX_TICKET_ADDRS: usize = 32;

fn base32_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(5) * 8);
    let (mut acc, mut bits) = (0u32, 0u32);
    for &byte in bytes {
        acc = (acc << 8) | u32::from(byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(char::from(B32[((acc >> bits) & 31) as usize]));
        }
        acc &= (1 << bits) - 1;
    }
    if bits > 0 {
        out.push(char::from(B32[((acc << (5 - bits)) & 31) as usize]));
    }
    out
}

fn base32_decode(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() * 5 / 8);
    let (mut acc, mut bits) = (0u32, 0u32);
    for ch in text.bytes() {
        let value = match ch.to_ascii_lowercase() {
            c @ b'a'..=b'z' => c - b'a',
            c @ b'2'..=b'7' => c - b'2' + 26,
            _ => return None,
        };
        acc = (acc << 5) | u32::from(value);
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    // Reject non-canonical trailing bits so each ticket has one spelling.
    (acc == 0 && bits < 5).then_some(out)
}

pub(crate) fn encode_ticket(addr: &EndpointAddr) -> Result<String> {
    let bytes = postcard::to_stdvec(addr).map_err(|_| Error::InvalidTicket)?;
    if bytes.len() > TICKET_BYTES || addr.addrs.len() > MAX_TICKET_ADDRS {
        return Err(Error::InvalidTicket);
    }
    Ok(format!("{TICKET_PREFIX}{}", base32_encode(&bytes)))
}

/// Parse an untrusted ticket. Whitespace and hyphens (added by chat apps or
/// grouping) are ignored; everything else must be canonical.
pub(crate) fn decode_ticket(ticket: &str) -> Result<EndpointAddr> {
    if ticket.len() > 4 * TICKET_BYTES {
        return Err(Error::InvalidTicket);
    }
    let compact: String = ticket
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .collect();
    let body = compact
        .strip_prefix("kinora1")
        .ok_or(Error::InvalidTicket)?;
    if body.is_empty() || body.len() > 2 * TICKET_BYTES {
        return Err(Error::InvalidTicket);
    }
    let bytes = base32_decode(body).ok_or(Error::InvalidTicket)?;
    let (addr, rest) =
        postcard::take_from_bytes::<EndpointAddr>(&bytes).map_err(|_| Error::InvalidTicket)?;
    if !rest.is_empty() || addr.addrs.len() > MAX_TICKET_ADDRS {
        return Err(Error::InvalidTicket);
    }
    Ok(addr)
}

pub(crate) async fn within<T>(
    duration: Duration,
    what: &'static str,
    work: impl Future<Output = Result<T>>,
) -> Result<T> {
    timeout(duration, work)
        .await
        .map_err(|_| Error::Timeout(what))?
}

pub(crate) async fn write_control(
    dialect: Dialect,
    send: &mut SendStream,
    message: &Message,
) -> Result<()> {
    within(IO_TIMEOUT, "control write", async {
        dialect.write(send, message).await?;
        Ok(())
    })
    .await
}

/// Incoming Range requests must contain precisely one frame followed by FIN.
pub(crate) async fn require_end(recv: &mut RecvStream) -> Result<()> {
    use tokio::io::AsyncReadExt;
    if AsyncReadExt::read(recv, &mut [0]).await? != 0 {
        return Err(ProtocolError::Invalid("trailing stream bytes").into());
    }
    Ok(())
}

/// Carries connection ownership across handshake, control and range tasks.
pub(crate) struct CloseConnection(pub Connection);

impl Drop for CloseConnection {
    fn drop(&mut self) {
        self.0.close(0u8.into(), b"Together session ended");
    }
}

pub(crate) fn close_on_error<T>(connection: &Connection, result: &Result<T>) {
    if let Err(error) = result {
        tracing::debug!(peer = %connection.remote_id(), %error, "Together connection ended");
        if matches!(error, Error::Protocol(_)) {
            connection.close(1u8.into(), b"invalid Together message");
        }
    }
}

/// Monotonic microseconds on this process's Watch Together clock.
pub fn local_time_us() -> Micros {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    EPOCH
        .get_or_init(Instant::now)
        .elapsed()
        .as_micros()
        .min(Micros::MAX as u128) as Micros
}

/// Offset is the value to add to the guest clock to estimate host time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClockEstimate {
    /// Microseconds to add to this process's [`local_time_us`] to get host time.
    pub offset_us: Micros,
    /// Round-trip time of the sample, excluding host processing time.
    pub rtt_us: Micros,
}

/// Smooths periodic NTP-style samples. Samples whose round trip is much slower
/// than the best seen are queued behind other traffic and carry biased offsets.
#[derive(Debug)]
pub(crate) struct ClockFilter {
    estimate: ClockEstimate,
    min_rtt: Micros,
}

impl ClockFilter {
    pub(crate) fn new(initial: ClockEstimate) -> Self {
        Self {
            estimate: initial,
            min_rtt: initial.rtt_us,
        }
    }

    pub(crate) fn update(&mut self, sample: ClockEstimate) -> ClockEstimate {
        self.min_rtt = self.min_rtt.min(sample.rtt_us);
        self.estimate.rtt_us = sample.rtt_us;
        if sample.rtt_us <= self.min_rtt.saturating_mul(2).saturating_add(10_000) {
            self.estimate.offset_us = self.estimate.offset_us.midpoint(sample.offset_us);
        }
        self.estimate
    }
}

/// How packets currently reach the peer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    /// A direct IP path (LAN or hole-punched).
    Direct,
    /// Traffic is relayed through an iroh relay server.
    Relay,
    /// No path has been selected yet.
    Unknown,
}

/// Snapshot of the selected network path of a connection.
pub(crate) fn sample_route(connection: &Connection) -> (Route, Option<Duration>) {
    let paths = connection.paths();
    for path in &paths {
        if path.is_selected() {
            let route = if path.is_ip() {
                Route::Direct
            } else if path.is_relay() {
                Route::Relay
            } else {
                Route::Unknown
            };
            return (route, Some(path.rtt()));
        }
    }
    (Route::Unknown, None)
}

impl ClockEstimate {
    pub(crate) fn sample(
        guest_send: Micros,
        host_recv: Micros,
        host_send: Micros,
        guest_recv: Micros,
    ) -> Self {
        let t1 = i128::from(guest_send);
        let t2 = i128::from(host_recv);
        let t3 = i128::from(host_send);
        let t4 = i128::from(guest_recv);
        Self {
            offset_us: (((t2 - t1) + (t3 - t4)) / 2) as Micros,
            rtt_us: ((t4 - t1) - (t3 - t2)).max(0) as Micros,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ntp_sample_excludes_host_processing_time() {
        let sample = ClockEstimate::sample(1_000, 1_540, 1_600, 1_140);
        assert_eq!(
            sample,
            ClockEstimate {
                offset_us: 500,
                rtt_us: 80
            }
        );
        let sample = ClockEstimate::sample(1_000, 540, 600, 1_140);
        assert_eq!(
            sample,
            ClockEstimate {
                offset_us: -500,
                rtt_us: 80
            }
        );
    }

    #[test]
    fn clock_filter_ignores_queued_samples() {
        let mut filter = ClockFilter::new(ClockEstimate {
            offset_us: 1_000,
            rtt_us: 2_000,
        });
        let est = filter.update(ClockEstimate {
            offset_us: 1_200,
            rtt_us: 2_100,
        });
        assert_eq!(est.offset_us, 1_100);
        let est = filter.update(ClockEstimate {
            offset_us: 90_000,
            rtt_us: 400_000,
        });
        assert_eq!(est.offset_us, 1_100);
        assert_eq!(est.rtt_us, 400_000);
    }

    #[test]
    fn tickets_round_trip_and_reject_garbage() {
        let id = iroh::SecretKey::from_bytes(&[7; 32]).public();
        let addr = EndpointAddr::new(id).with_ip_addr("192.168.1.9:4000".parse().unwrap());
        let ticket = encode_ticket(&addr).unwrap();
        assert!(ticket.starts_with("kinora1-"));
        assert!(ticket.len() < 160, "{}", ticket.len());
        assert_eq!(decode_ticket(&ticket).unwrap(), addr);
        // Chat apps may wrap, pad or upper-case a pasted ticket.
        let mangled = format!(
            "  {}\n",
            ticket.to_uppercase().replace("KINORA1", "kinora1")
        );
        assert_eq!(decode_ticket(&mangled).unwrap(), addr);
        let (head, tail) = ticket.split_at(20);
        assert_eq!(decode_ticket(&format!("{head}-{tail}")).unwrap(), addr);

        for bad in [
            "",
            "kinora1-",
            "kinora1-!!!",
            "kinora2-abcd",
            &ticket[..ticket.len() - 3],
            &format!("{ticket}aa"),
            &"a".repeat(100_000),
            &format!("kinora1-{}", "a".repeat(20_000)),
        ] {
            assert!(decode_ticket(bad).is_err(), "{bad:.40}");
        }
        let mut state = 99_u32;
        for len in 1..400 {
            let junk: String = (0..len)
                .map(|_| {
                    state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    char::from(B32[(state >> 27) as usize])
                })
                .collect();
            let _ = decode_ticket(&format!("kinora1-{junk}"));
        }
    }
}
