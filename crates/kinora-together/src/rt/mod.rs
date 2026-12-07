//! Room administration and real-time media over Watch Together connections.

mod media;
pub mod movie;
pub(crate) mod qos;
mod room;
pub(crate) use media::{IoSide, PeerLink, run_media};
pub use media::{VoiceArrivals, voice_arrivals, voice_arrivals_by_direction};
pub(crate) use room::GuestRoom;
pub use room::{Room, RoomSnapshot};

use iroh::endpoint::Connection;
use kinora_core::rt::LinkStats;

use crate::session::{Route, sample_route};

pub(crate) fn link_stats(connection: &Connection, goodput_bps: u64) -> LinkStats {
    let (route, rtt) = sample_route(connection);
    let paths = connection.paths();
    let loss = (&paths)
        .into_iter()
        .find(|p| p.is_selected())
        .map_or(0.0, |p| {
            let stats = p.stats();
            stats.lost_packets as f32 / stats.sent_packets.max(1) as f32
        });
    let totals = connection.stats();
    LinkStats {
        tx_bytes: totals.udp_tx.bytes,
        rx_bytes: totals.udp_rx.bytes,
        sent_packets: totals.sent_packets,
        lost_packets: totals.lost_packets,
        goodput_bps,
        rtt_ms: rtt.map_or(0, |d| d.as_millis().min(u128::from(u32::MAX)) as u32),
        loss: loss.clamp(0.0, 1.0),
        relayed: route == Route::Relay,
        path: crate::path::path_kind(connection).link_path(),
        ..LinkStats::default()
    }
}

#[cfg(test)]
mod tests;
