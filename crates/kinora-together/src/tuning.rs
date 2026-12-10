//! User-adjustable network tuning for Watch Together: relay choice, send caps and buffer sizes.
//!
//! Every field has a safe default; [`NetTuning::clamped`] keeps hand-edited values in range.
//! The app stores this in `config.toml` under `[together_net]`.

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Longest custom relay URL kept (bytes). Generous for a host name plus a short path.
const CUSTOM_RELAY_MAX: usize = 160;

/// Why a custom relay URL was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RelayUrlError {
    /// Empty or too long.
    #[error("the relay address must be 1 to {CUSTOM_RELAY_MAX} characters")]
    Length,
    /// Not a URL.
    #[error("the relay address is not a valid URL")]
    Invalid,
    /// Relays must be reached over HTTPS (plain HTTP is accepted for localhost only).
    #[error("the relay address must start with https://")]
    Scheme,
    /// No host name, or credentials / fragments embedded in the URL.
    #[error("the relay address needs a host name and no user name, password or fragment")]
    Host,
}

/// A validated custom relay URL stored inline so [`RelayChoice`] and [`NetTuning`] stay `Copy`.
/// Build it with [`CustomRelay::parse`]; it serialises as a plain string.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct CustomRelay {
    len: u8,
    bytes: [u8; CUSTOM_RELAY_MAX],
}

impl CustomRelay {
    /// Validate `text`: an `https://` URL with a host name and no credentials or fragment.
    /// Plain `http://` is accepted only for `localhost`, `127.0.0.1` and `[::1]` (a relay run
    /// on the same machine for testing).
    pub fn parse(text: &str) -> Result<Self, RelayUrlError> {
        let text = text.trim();
        if text.is_empty() || text.len() > CUSTOM_RELAY_MAX {
            return Err(RelayUrlError::Length);
        }
        let url: iroh::RelayUrl = text.parse().map_err(|_| RelayUrlError::Invalid)?;
        let host = url.host_str().unwrap_or("");
        let local = matches!(host, "localhost" | "127.0.0.1" | "[::1]");
        match url.scheme() {
            "https" => {}
            "http" if local => {}
            _ => return Err(RelayUrlError::Scheme),
        }
        if host.is_empty()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
        {
            return Err(RelayUrlError::Host);
        }
        // Store the canonical spelling so equal URLs compare equal.
        let canonical = url.to_string();
        if canonical.len() > CUSTOM_RELAY_MAX {
            return Err(RelayUrlError::Length);
        }
        let mut bytes = [0; CUSTOM_RELAY_MAX];
        bytes[..canonical.len()].copy_from_slice(canonical.as_bytes());
        Ok(Self {
            len: canonical.len() as u8,
            bytes,
        })
    }

    /// The URL as text.
    pub fn as_str(&self) -> &str {
        // Only `parse` builds a value, from the bytes of a `String`, so this never falls back.
        std::str::from_utf8(&self.bytes[..usize::from(self.len)]).unwrap_or("")
    }

    pub(crate) fn url(&self) -> Option<iroh::RelayUrl> {
        self.as_str().parse().ok()
    }
}

impl fmt::Debug for CustomRelay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "CustomRelay({})", self.as_str())
    }
}

impl fmt::Display for CustomRelay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Serialize for CustomRelay {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for CustomRelay {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Self::parse(&text).map_err(serde::de::Error::custom)
    }
}

/// Which iroh relay this endpoint uses as its home relay. A host's home relay is the one its
/// guests connect through when no direct path exists, so a far relay adds its round trip twice.
///
/// Relayed traffic flows host -> the guest's home relay -> guest and guest -> the host's home
/// relay -> host (iroh sends to the relay the *receiver* is homed on), so a self-hosted relay only
/// keeps traffic in-country when every participant uses it. A guest therefore also needs the
/// relay choice in its own settings.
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
    /// A self-hosted `iroh-relay` (for example one inside a national exchange such as BDIX).
    /// Stored as `relay = { custom = "https://relay.example.net" }` under `[together_net]`.
    Custom(CustomRelay),
}

impl RelayChoice {
    /// A custom relay from a URL, validated (see [`CustomRelay::parse`]).
    pub fn custom(url: &str) -> Result<Self, RelayUrlError> {
        CustomRelay::parse(url).map(Self::Custom)
    }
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
    /// Home relay selection. An unreadable value (a custom URL that no longer validates, a
    /// choice from a newer release) falls back to the default instead of failing the whole config.
    #[serde(deserialize_with = "lenient_relay")]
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

fn lenient_relay<'de, D: Deserializer<'de>>(deserializer: D) -> Result<RelayChoice, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Either {
        Good(RelayChoice),
        Bad(serde::de::IgnoredAny),
    }
    Ok(match Either::deserialize(deserializer)? {
        Either::Good(choice) => choice,
        Either::Bad(_) => RelayChoice::default(),
    })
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
            // A hand-edited custom URL that no longer parses falls back to the default.
            relay: match self.relay {
                RelayChoice::Custom(url) if CustomRelay::parse(url.as_str()).is_err() => {
                    RelayChoice::default()
                }
                other => other,
            },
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

    #[test]
    fn custom_relay_accepts_https_and_loopback_http_only() {
        for good in [
            "https://relay.example.net",
            "https://relay.example.net:7443/",
            "  https://bdix-relay.example.bd/relay  ",
            "http://localhost:3340",
            "http://127.0.0.1:3340",
        ] {
            let relay = CustomRelay::parse(good).unwrap_or_else(|e| panic!("{good}: {e}"));
            assert!(relay.url().is_some(), "{good}");
        }
        for (bad, why) in [
            ("", RelayUrlError::Length),
            (&"a".repeat(300), RelayUrlError::Length),
            ("not a url", RelayUrlError::Invalid),
            ("http://relay.example.net", RelayUrlError::Scheme),
            ("ftp://relay.example.net", RelayUrlError::Scheme),
            ("https://user:pw@relay.example.net", RelayUrlError::Host),
            ("https://relay.example.net/#frag", RelayUrlError::Host),
        ] {
            assert_eq!(CustomRelay::parse(bad), Err(why), "{bad:.40}");
        }
        // Equal URLs compare equal whatever the spelling.
        assert_eq!(
            CustomRelay::parse("https://Relay.Example.net").unwrap(),
            CustomRelay::parse("https://relay.example.net/").unwrap()
        );
    }

    #[test]
    fn custom_relay_round_trips_through_toml_like_json_and_clamps() {
        let choice = RelayChoice::custom("https://relay.example.net").unwrap();
        let json = serde_json::to_string(&choice).unwrap();
        assert_eq!(json, r#"{"custom":"https://relay.example.net/"}"#);
        assert_eq!(serde_json::from_str::<RelayChoice>(&json).unwrap(), choice);
        assert_eq!(
            serde_json::from_str::<RelayChoice>("\"nearest\"").unwrap(),
            RelayChoice::Nearest
        );
        assert!(
            serde_json::from_str::<RelayChoice>(r#"{"custom":"http://evil.example"}"#).is_err()
        );
        let tuning = NetTuning {
            relay: choice,
            ..NetTuning::default()
        };
        assert_eq!(tuning.clamped(), tuning);
        // A bad relay in a config file must not cost the user the rest of the settings.
        for bad in [
            r#"{"relay":{"custom":"http://evil.example"},"prefetch_fragments":3}"#,
            r#"{"relay":{"somewhere-new":1},"prefetch_fragments":3}"#,
            r#"{"relay":"not-a-choice","prefetch_fragments":3}"#,
        ] {
            let parsed: NetTuning = serde_json::from_str(bad).unwrap();
            assert_eq!(parsed.relay, RelayChoice::default(), "{bad}");
            assert_eq!(parsed.prefetch_fragments, 3);
        }
    }
}
