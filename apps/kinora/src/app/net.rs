//! Watch Together network tuning in Settings: relay, send cap and buffer sizes.
//!
//! Numeric fields keep what the user typed (`Draft`), so a half-typed value is not rewritten
//! under the cursor; every value that parses is clamped by `NetTuning::clamped` and saved.
//! New rooms use the saved tuning. A room being hosted also takes the send cap and opening burst
//! at once; windows, relay and prefetch depth are fixed when a room starts.

use iced::Task;
use kinora_together::{NetTuning, RelayChoice, SendCap};

use super::{App, Message};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapMode {
    Auto,
    Off,
    Fixed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    FixedMbps,
    OpeningBurst,
    PrefetchSlow,
    Prefetch,
    SendWindow,
    StreamWindow,
    ReceiveWindow,
    Datagram,
}

#[derive(Debug, Clone)]
pub enum Msg {
    Relay(RelayChoice),
    Cap(CapMode),
    Text(Field, String),
    Reset,
}

/// The text boxes' contents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Draft {
    pub fixed_mbps: String,
    pub opening_burst: String,
    pub prefetch_slow: String,
    pub prefetch: String,
    pub send_window: String,
    pub stream_window: String,
    pub receive_window: String,
    pub datagram: String,
}

/// Rate suggested when the user picks "Fixed" without a number yet.
const DEFAULT_FIXED_MBPS: f64 = 4.0;

fn number(value: f64) -> String {
    format!("{value}")
}

impl Draft {
    pub fn new(tuning: &NetTuning) -> Self {
        Self {
            fixed_mbps: match tuning.send_cap {
                SendCap::Fixed(mbps) => number(mbps),
                _ => number(DEFAULT_FIXED_MBPS),
            },
            opening_burst: number(tuning.opening_burst_mbps),
            prefetch_slow: tuning.prefetch_fragments_slow.to_string(),
            prefetch: tuning.prefetch_fragments.to_string(),
            send_window: tuning.send_window_kib.to_string(),
            stream_window: tuning.stream_window_kib.to_string(),
            receive_window: tuning.receive_window_kib.to_string(),
            datagram: tuning.datagram_buffer_kib.to_string(),
        }
    }

    pub fn text(&self, field: Field) -> &str {
        match field {
            Field::FixedMbps => &self.fixed_mbps,
            Field::OpeningBurst => &self.opening_burst,
            Field::PrefetchSlow => &self.prefetch_slow,
            Field::Prefetch => &self.prefetch,
            Field::SendWindow => &self.send_window,
            Field::StreamWindow => &self.stream_window,
            Field::ReceiveWindow => &self.receive_window,
            Field::Datagram => &self.datagram,
        }
    }

    fn slot(&mut self, field: Field) -> &mut String {
        match field {
            Field::FixedMbps => &mut self.fixed_mbps,
            Field::OpeningBurst => &mut self.opening_burst,
            Field::PrefetchSlow => &mut self.prefetch_slow,
            Field::Prefetch => &mut self.prefetch,
            Field::SendWindow => &mut self.send_window,
            Field::StreamWindow => &mut self.stream_window,
            Field::ReceiveWindow => &mut self.receive_window,
            Field::Datagram => &mut self.datagram,
        }
    }
}

/// `tuning` with one field changed to `text`, or `None` when the text is not a number (yet).
pub fn with_field(tuning: NetTuning, field: Field, text: &str) -> Option<NetTuning> {
    let text = text.trim();
    let whole = || text.parse::<u32>().ok();
    let rate = || text.parse::<f64>().ok().filter(|v| v.is_finite());
    let mut next = tuning;
    match field {
        Field::FixedMbps => {
            // Editing the rate matters only while "Fixed" is selected.
            if matches!(tuning.send_cap, SendCap::Fixed(_)) {
                next.send_cap = SendCap::Fixed(rate()?);
            } else {
                rate()?;
            }
        }
        Field::OpeningBurst => next.opening_burst_mbps = rate()?,
        Field::PrefetchSlow => next.prefetch_fragments_slow = whole()?,
        Field::Prefetch => next.prefetch_fragments = whole()?,
        Field::SendWindow => next.send_window_kib = whole()?,
        Field::StreamWindow => next.stream_window_kib = whole()?,
        Field::ReceiveWindow => next.receive_window_kib = whole()?,
        Field::Datagram => next.datagram_buffer_kib = whole()?,
    }
    Some(next.clamped())
}

impl App {
    pub(super) fn net_update(&mut self, msg: Msg) -> Task<Message> {
        let mut tuning = self.cfg.together_net;
        let reset = matches!(msg, Msg::Reset);
        let picked_fixed = matches!(msg, Msg::Cap(CapMode::Fixed));
        match msg {
            Msg::Relay(relay) => tuning.relay = relay,
            Msg::Cap(mode) => {
                tuning.send_cap = match mode {
                    CapMode::Auto => SendCap::Auto,
                    CapMode::Off => SendCap::Off,
                    CapMode::Fixed => SendCap::Fixed(
                        self.net_draft
                            .fixed_mbps
                            .trim()
                            .parse()
                            .unwrap_or(DEFAULT_FIXED_MBPS),
                    ),
                }
            }
            Msg::Text(field, text) => {
                *self.net_draft.slot(field) = text.clone();
                match with_field(tuning, field, &text) {
                    Some(next) => tuning = next,
                    // Not a number yet: keep what is typed, change nothing.
                    None => return Task::none(),
                }
            }
            Msg::Reset => tuning = NetTuning::default(),
        }
        let tuning = tuning.clamped();
        if reset {
            self.net_draft = Draft::new(&tuning);
        } else if picked_fixed && let SendCap::Fixed(mbps) = tuning.send_cap {
            self.net_draft.fixed_mbps = number(mbps);
        }
        self.cfg.together_net = tuning;
        self.tg.apply_tuning(tuning);
        let cfg = self.cfg.clone();
        Task::perform(async move { cfg.save() }, |()| Message::Noop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_values_are_clamped_and_unfinished_text_changes_nothing() {
        let base = NetTuning::default();
        let next = with_field(base, Field::StreamWindow, "1").unwrap();
        assert_eq!(next.stream_window_kib, 257);
        let next = with_field(base, Field::SendWindow, " 2048 ").unwrap();
        assert_eq!(next.send_window_kib, 2048);
        assert!(with_field(base, Field::SendWindow, "").is_none());
        assert!(with_field(base, Field::OpeningBurst, "4.").is_some());
        assert!(with_field(base, Field::OpeningBurst, "abc").is_none());
        assert!(with_field(base, Field::Prefetch, "-1").is_none());
        assert_eq!(
            with_field(base, Field::ReceiveWindow, "0")
                .unwrap()
                .receive_window_kib,
            0
        );
    }

    #[test]
    fn the_fixed_rate_box_only_changes_a_fixed_cap() {
        let auto = NetTuning::default();
        assert_eq!(
            with_field(auto, Field::FixedMbps, "3").unwrap().send_cap,
            SendCap::Auto
        );
        let fixed = NetTuning {
            send_cap: SendCap::Fixed(4.0),
            ..auto
        };
        assert_eq!(
            with_field(fixed, Field::FixedMbps, "0.01")
                .unwrap()
                .send_cap,
            SendCap::Fixed(0.3)
        );
    }

    #[test]
    fn drafts_start_from_the_saved_tuning() {
        let draft = Draft::new(&NetTuning::default());
        assert_eq!(draft.text(Field::SendWindow), "4096");
        assert_eq!(draft.text(Field::OpeningBurst), "40");
        assert_eq!(draft.text(Field::FixedMbps), "4");
    }
}
