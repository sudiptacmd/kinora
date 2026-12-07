//! Settings: Watch Together network tuning (relay, send cap, buffer sizes).

use iced::widget::{column, row, text_input};
use iced::{Alignment, Length};
use kinora_together::{RelayChoice, SendCap};

use super::{El, chip, space, txt};
use crate::app::net::{CapMode, Field, Msg};
use crate::app::{App, Message};
use crate::style::{self, Tokens};

const RELAYS: [(RelayChoice, &str); 6] = [
    (RelayChoice::Nearest, "Nearest"),
    (RelayChoice::Iroh, "iroh default"),
    (RelayChoice::UsEast, "US East"),
    (RelayChoice::UsWest, "US West"),
    (RelayChoice::Europe, "Europe"),
    (RelayChoice::AsiaPacific, "Asia-Pacific"),
];

impl App {
    pub(super) fn together_tab(&self, t: Tokens) -> El<'_> {
        let tuning = self.cfg.together_net;
        let number = |label: &'static str, hint: &'static str, field: Field| -> El<'_> {
            column![
                txt(label, t.md, t.text).font(style::bold()),
                text_input("", self.net_draft.text(field))
                    .font(style::font())
                    .on_input(move |v| Message::Net(Msg::Text(field, v)))
                    .size(t.md)
                    .padding(10)
                    .width(140)
                    .style(style::composer(t)),
                txt(hint, t.sm, t.muted),
            ]
            .spacing(6)
            .width(Length::Fill)
            .into()
        };
        let mut relay = row![].spacing(8);
        for (choice, label) in RELAYS {
            relay = relay.push(chip(
                t,
                label,
                tuning.relay == choice,
                Message::Net(Msg::Relay(choice)),
            ));
        }
        let cap = |label: &'static str, selected: bool, mode| {
            chip(t, label, selected, Message::Net(Msg::Cap(mode)))
        };
        let mut cap_row = row![
            cap("Auto", tuning.send_cap == SendCap::Auto, CapMode::Auto),
            cap("Off", tuning.send_cap == SendCap::Off, CapMode::Off),
            cap(
                "Fixed",
                matches!(tuning.send_cap, SendCap::Fixed(_)),
                CapMode::Fixed
            ),
        ]
        .spacing(8)
        .align_y(Alignment::Center);
        if matches!(tuning.send_cap, SendCap::Fixed(_)) {
            cap_row = cap_row.push(
                text_input("Mbit/s", self.net_draft.text(Field::FixedMbps))
                    .font(style::font())
                    .on_input(|v| Message::Net(Msg::Text(Field::FixedMbps, v)))
                    .size(t.md)
                    .padding(10)
                    .width(100)
                    .style(style::composer(t)),
            );
            cap_row = cap_row.push(txt("Mbit/s", t.md, t.muted));
        }
        column![
            txt("Watch Together", t.xl, t.text).font(style::bold()),
            txt(
                "Start or join a room from the Watch Together button. Video streams directly between devices, and nothing is uploaded to a server.",
                t.md,
                t.muted
            ),
            space().height(8),
            txt("Network", t.lg, t.text).font(style::bold()),
            txt(
                "Only change these if movies stutter or voice lags. Changes apply to the next room you start or join; the send cap also applies to a room you are hosting.",
                t.sm,
                t.muted
            ),
            column![
                txt("Relay", t.md, t.text).font(style::bold()),
                relay.wrap(),
                txt(
                    "Used when two devices cannot connect directly. Nearest tests the relays when a room starts and picks the fastest.",
                    t.sm,
                    t.muted
                ),
            ]
            .spacing(6),
            column![
                txt("Send cap", t.md, t.text).font(style::bold()),
                cap_row,
                txt(
                    "Limits how fast the movie is sent to each viewer. Auto limits it only for viewers reached through a relay, to what their link carries. Fixed limits every viewer.",
                    t.sm,
                    t.muted
                ),
            ]
            .spacing(6),
            row![
                number(
                    "Opening burst (Mbit/s)",
                    "Speed of the first piece after a quality change.",
                    Field::OpeningBurst
                ),
                number(
                    "Prefetch, slow tiers",
                    "Pieces sent ahead for 360p and 480p.",
                    Field::PrefetchSlow
                ),
                number(
                    "Prefetch, other tiers",
                    "Pieces sent ahead for higher quality.",
                    Field::Prefetch
                ),
            ]
            .spacing(16),
            row![
                number(
                    "Send window (KiB)",
                    "Data in flight to a viewer. Hosts only.",
                    Field::SendWindow
                ),
                number(
                    "Stream window (KiB)",
                    "Data in flight per video or movie stream.",
                    Field::StreamWindow
                ),
                number(
                    "Receive window (KiB)",
                    "Total data in flight to you. 0 is the default.",
                    Field::ReceiveWindow
                ),
                number(
                    "Datagram buffer (KiB)",
                    "Queue for voice and camera packets.",
                    Field::Datagram
                ),
            ]
            .spacing(16),
            row![chip(
                t,
                "Reset to defaults",
                false,
                Message::Net(Msg::Reset)
            )],
        ]
        .spacing(20)
        .max_width(760)
        .into()
    }
}
