use std::fmt::Write;
use std::future::Future;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use iroh::endpoint::{
    Connection, PortmapperConfig, QuicTransportConfig, RecvStream, SendStream, presets,
};
use iroh::{Endpoint, EndpointAddr, RelayMode};
use kinora_core::Micros;
use tokio::time::timeout;

use crate::protocol::{self, Message, ProtocolError};
use crate::{Error, Result};

const TICKET_PREFIX: &str = "kinora1-";
const TICKET_BYTES: usize = 4096;
pub(crate) const CLOCK_SAMPLES: usize = 5;
pub(crate) const IO_TIMEOUT: Duration = Duration::from_secs(10);
pub(crate) const APPROVAL_TIMEOUT: Duration = Duration::from_secs(60);
pub(crate) const RANGE_TIMEOUT: Duration = Duration::from_secs(30);
pub(crate) const MAX_ACTIVE_RANGES: u8 = 8;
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

pub(crate) async fn bind_endpoint(network: NetworkMode, host: bool) -> Result<Endpoint> {
    let mut builder = Endpoint::builder(presets::N0);
    if network != NetworkMode::RelayAndDirect {
        builder = builder
            .relay_mode(RelayMode::Disabled)
            .clear_address_lookup()
            .portmapper_config(PortmapperConfig::Disabled);
    }
    if network == NetworkMode::Loopback {
        builder = builder
            .clear_ip_transports()
            .bind_addr(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .map_err(Error::transport)?;
    }

    let mut transport = QuicTransportConfig::builder()
        .max_concurrent_uni_streams(0u8.into())
        .max_concurrent_bidi_streams(if host { MAX_ACTIVE_RANGES + 1 } else { 0 }.into());
    if host {
        builder = builder.alpns(vec![protocol::ALPN.to_vec()]);
        transport = transport
            .stream_receive_window((protocol::MAX_FRAME_SIZE as u32 + 4).into())
            .send_window(u64::from(protocol::MAX_RANGE_LEN));
    }
    builder
        .transport_config(transport.build())
        .bind()
        .await
        .map_err(Error::transport)
}

pub(crate) fn encode_ticket(addr: &EndpointAddr) -> Result<String> {
    let bytes = postcard::to_stdvec(addr).map_err(|_| Error::InvalidTicket)?;
    if bytes.len() > TICKET_BYTES {
        return Err(Error::InvalidTicket);
    }
    let mut ticket = String::with_capacity(TICKET_PREFIX.len() + bytes.len() * 2);
    ticket.push_str(TICKET_PREFIX);
    for byte in bytes {
        write!(ticket, "{byte:02x}").map_err(|_| Error::InvalidTicket)?;
    }
    Ok(ticket)
}

pub(crate) fn decode_ticket(ticket: &str) -> Result<EndpointAddr> {
    let hex = ticket
        .trim()
        .strip_prefix(TICKET_PREFIX)
        .ok_or(Error::InvalidTicket)?;
    if hex.is_empty() || hex.len() > 2 * TICKET_BYTES {
        return Err(Error::InvalidTicket);
    }
    let (pairs, remainder) = hex.as_bytes().as_chunks::<2>();
    if !remainder.is_empty() {
        return Err(Error::InvalidTicket);
    }
    let digit = |byte: u8| match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        b'A'..=b'F' => Ok(byte - b'A' + 10),
        _ => Err(Error::InvalidTicket),
    };
    let bytes = pairs
        .iter()
        .map(|pair| Ok((digit(pair[0])? << 4) | digit(pair[1])?))
        .collect::<Result<Vec<_>>>()?;
    let (addr, rest) =
        postcard::take_from_bytes::<EndpointAddr>(&bytes).map_err(|_| Error::InvalidTicket)?;
    if !rest.is_empty() {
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

pub(crate) async fn write_control(send: &mut SendStream, message: &Message) -> Result<()> {
    within(IO_TIMEOUT, "control write", async {
        protocol::write_frame(send, message).await?;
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
    pub offset_us: Micros,
    pub rtt_us: Micros,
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
}
