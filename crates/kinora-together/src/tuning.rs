//! User-adjustable network tuning for Watch Together: relay choice, send caps and buffer sizes.
//!
//! Every field has a safe default; [`NetTuning::clamped`] keeps hand-edited values in range.
//! The app stores this in `config.toml` under `[together_net]`.

use serde::{Deserialize, Serialize};

/// Which iroh relay this endpoint uses as its home relay. A host's home relay is the one its
/// guests connect through when no direct path exists, so a far relay adds its round trip twice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RelayChoice {
    /// Measure every default relay at bind time and pin the fastest.
    #[default]
    Nearest,
    /// Leave the choice to iroh's own probing.
    Iroh,
    /// North America east (`use1`).
    UsEast,
    /// North America west (`usw1`).
    UsWest,
    /// Europe (`euc1`).
    Europe,
    /// Asia-Pacific (`aps1`).
    AsiaPacific,
}

/// How hard the host may push a movie tier on one connection.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "mode", content = "mbps")]
pub enum SendCap {
    /// Direct paths: no extra cap. Relayed paths: cap opening bursts and prefetch to the
    /// measured goodput of that viewer.
    #[default]
    Auto,
    /// Never cap beyond the normal quality ladder (v0.5 behaviour).
    Off,
    /// Cap every viewer's movie send rate to this many Mbit/s.
    Fixed(f64),
}

/// Network tuning shared by host and guest. Window sizes are in KiB.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NetTuning {
    /// Home relay selection.
    pub relay: RelayChoice,
    /// Movie send cap policy.
    pub send_cap: SendCap,
    /// Rate of the first fragment of a tier, Mbit/s (v0.5: 40).
    pub opening_burst_mbps: f64,
    /// Fragments buffered ahead on slow tiers (<= 1.2 Mbit/s) (v0.5: 9).
    pub prefetch_fragments_slow: u32,
    /// Fragments buffered ahead on other tiers (v0.5: 6).
    pub prefetch_fragments: u32,
    /// QUIC connection send window on the host, KiB (v0.5: 512).
    pub send_window_kib: u32,
    /// QUIC per-stream receive window, KiB (v0.5: 256 + 64 bytes).
    pub stream_window_kib: u32,
    /// QUIC connection receive window, KiB (0 = iroh default).
    pub receive_window_kib: u32,
    /// QUIC datagram send and receive buffers (voice, camera), KiB (v0.5: 16).
    pub datagram_buffer_kib: u32,
}

impl Default for NetTuning {
    fn default() -> Self {
        Self {
            relay: RelayChoice::default(),
            send_cap: SendCap::default(),
            opening_burst_mbps: 40.0,
            prefetch_fragments_slow: 9,
            prefetch_fragments: 6,
            send_window_kib: 4096,
            stream_window_kib: 1024,
            receive_window_kib: 0,
            datagram_buffer_kib: 16,
        }
    }
}

impl NetTuning {
    /// Values forced into working ranges (hand-edited config files can hold anything).
    #[must_use]
    pub fn clamped(self) -> Self {
        let cap = match self.send_cap {
            SendCap::Fixed(mbps) if mbps.is_finite() => SendCap::Fixed(mbps.clamp(0.3, 1000.0)),
            SendCap::Fixed(_) => SendCap::Auto,
            other => other,
        };
        let burst = if self.opening_burst_mbps.is_finite() {
            self.opening_burst_mbps.clamp(1.0, 1000.0)
        } else {
            40.0
        };
        Self {
            relay: self.relay,
            send_cap: cap,
            opening_burst_mbps: burst,
            prefetch_fragments_slow: self.prefetch_fragments_slow.clamp(1, 30),
            prefetch_fragments: self.prefetch_fragments.clamp(1, 30),
            send_window_kib: self.send_window_kib.clamp(256, 65_536),
            // A stream must fit one video payload (256 KiB) plus framing.
            stream_window_kib: self.stream_window_kib.clamp(257, 65_536),
            receive_window_kib: if self.receive_window_kib == 0 {
                0
            } else {
                self.receive_window_kib.clamp(512, 262_144)
            },
            datagram_buffer_kib: self.datagram_buffer_kib.clamp(4, 1024),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamps_out_of_range_values() {
        let t = NetTuning {
            send_cap: SendCap::Fixed(f64::NAN),
            opening_burst_mbps: 0.0,
            prefetch_fragments: 0,
            stream_window_kib: 1,
            receive_window_kib: 5,
            ..NetTuning::default()
        }
        .clamped();
        assert_eq!(t.send_cap, SendCap::Auto);
        assert_eq!(t.opening_burst_mbps, 1.0);
        assert_eq!(t.prefetch_fragments, 1);
        assert_eq!(t.stream_window_kib, 257);
        assert_eq!(t.receive_window_kib, 512);
        assert_eq!(NetTuning::default().clamped(), NetTuning::default());
    }
}
