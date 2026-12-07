//! Watch Together side panel and the reactions that float over the video.

use iced::widget::{
    button, column, container, mouse_area, row, scrollable, slider, text_input, toggler, tooltip,
};
use iced::{Alignment, Length, Padding};
use kinora_core::rt::{CamState, CamTier, MicState, Tier};

use super::{El, PANEL_W, action_filled, icon_button, space, txt};
use crate::app::{
    App, Message, Participant, PolicyEdit, RtMsg, TogetherMsg, cam_tier_label,
    projected_upload_kbps, tier_label,
};
use crate::icons::Icon;
use crate::room::{self, Phase, Quality, Role};
use crate::style::{self, Tokens};

fn msg(m: TogetherMsg) -> Message {
    Message::Together(m)
}

fn avatar<'a>(t: Tokens, name: &str) -> El<'a> {
    container(txt(room::initials(name), t.xs, t.text).font(style::bold()))
        .center(30)
        .style(style::fill(t.surface_alt, 15.0))
        .into()
}

fn person_row<'a>(t: Tokens, name: &str, role: &'a str) -> El<'a> {
    row![
        avatar(t, name),
        txt(name.to_owned(), t.sm, t.text).font(style::bold()),
        space().width(Length::Fill),
        txt(role, t.xs, t.muted),
    ]
    .align_y(Alignment::Center)
    .spacing(8)
    .into()
}

fn route_text(quality: Option<Quality>) -> String {
    let Some(q) = quality else {
        return "Connecting".into();
    };
    let route = match q.direct {
        Some(true) => "Direct connection",
        Some(false) => "Relayed connection",
        None => "Connecting",
    };
    match q.rtt_ms {
        Some(ms) => format!("{route} · {ms} ms"),
        None => route.into(),
    }
}

/// Friendly name of an iroh relay region; unknown names are shown as they are.
fn region_name(code: &str) -> &str {
    match code {
        "use1" => "US East",
        "usw1" => "US West",
        "euc1" => "Europe",
        "aps1" => "Asia-Pacific",
        other => other,
    }
}

/// "Direct" or "Relayed via <region>"; nothing until the route is known.
fn path_text(path: kinora_core::rt::LinkPath) -> Option<String> {
    use kinora_core::rt::LinkPath;
    match path {
        LinkPath::Unknown => None,
        LinkPath::Direct => Some("Direct".into()),
        LinkPath::Relay(region) => Some(match region_name(region.as_str()) {
            "" => "Relayed".into(),
            name => format!("Relayed via {name}"),
        }),
    }
}

/// Throughput as Mbit/s, or kbit/s below one megabit.
fn speed_text(bps: u64) -> String {
    if bps >= 1_000_000 {
        format!("{:.1} Mbit/s", bps as f64 / 1_000_000.0)
    } else {
        format!("{} kbit/s", bps / 1000)
    }
}

fn loss_text(loss: f32) -> String {
    format!("{:.0}%", (loss * 100.0).clamp(0.0, 100.0))
}

fn megabytes(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / 1_048_576.0)
}

impl App {
    pub(super) fn together_panel(&self, t: Tokens) -> El<'_> {
        if self.rt.settings_open && self.rt.you_host() && self.rt_live() {
            return self.room_settings(t);
        }
        let room = &self.tg.room;
        let (status, dot) = match room.phase {
            Phase::Idle => ("No active room".to_owned(), t.muted),
            Phase::Starting => ("Starting the room...".to_owned(), t.muted),
            Phase::Joining => ("Waiting for the host to let you in...".to_owned(), t.muted),
            Phase::Hosting => match room.people.len() {
                0 => ("Waiting for guests".to_owned(), t.success),
                1 => ("Hosting · 1 watching".to_owned(), t.success),
                n => (format!("Hosting · {n} watching"), t.success),
            },
            Phase::Guest => {
                let sync = if room.in_sync { "In sync" } else { "Syncing" };
                let color = if room.in_sync { t.success } else { t.muted };
                (format!("{sync} · {}", route_text(room.quality)), color)
            }
        };
        let mut top = column![
            row![
                txt("Watch Together", t.xl, t.text)
                    .font(style::bold())
                    .width(Length::Fill),
                icon_button(
                    t,
                    Icon::Close,
                    "Close room panel",
                    Some(Message::ToggleTogether),
                    false,
                    tooltip::Position::Bottom
                )
            ]
            .align_y(Alignment::Center),
            row![
                container(space().width(6).height(6)).style(style::fill(dot, 3.0)),
                txt(status, t.sm, t.muted)
            ]
            .align_y(Alignment::Center)
            .spacing(7),
            space().height(16),
        ];
        top = match room.phase {
            Phase::Idle => top.push(self.idle_actions(t)),
            Phase::Starting | Phase::Joining => top,
            Phase::Hosting => top.push(self.host_actions(t)),
            Phase::Guest => top.push(self.guest_notes(t)),
        };
        if let Some(warning) = &room.warning {
            top = top
                .push(space().height(12))
                .push(txt(warning.as_str(), t.sm, t.danger));
        }

        let mut body = column![top].width(Length::Fill).height(Length::Fill);
        if matches!(room.phase, Phase::Hosting | Phase::Guest) {
            body = body
                .push(self.connection_block(t))
                .push(space().height(24))
                .push(if self.rt.fake || self.rt.live.is_some() {
                    self.rt_roster(t)
                } else {
                    self.people_list(t)
                })
                .push(space().height(24))
                .push(self.chat(t));
        } else {
            body = body.push(space().height(Length::Fill));
        }
        if room.hosting() {
            body = body.push(action_filled(
                t,
                Icon::Settings,
                "Room settings",
                Message::Rt(RtMsg::Settings(true)),
                t.surface_alt,
            ));
            body = body.push(space().height(8));
        }
        body = match room.phase {
            Phase::Hosting => body.push(self.bottom_button(t, "End session")),
            Phase::Guest => body.push(self.bottom_button(t, "Leave room")),
            Phase::Starting | Phase::Joining => body.push(self.bottom_button(t, "Cancel")),
            Phase::Idle => body,
        };
        container(body)
            .width(PANEL_W)
            .height(Length::Fill)
            .padding([20, 24])
            .style(style::fill(t.surface, 0.0))
            .into()
    }

    fn bottom_button(&self, t: Tokens, label: &'static str) -> El<'_> {
        button(container(txt(label, t.sm, t.danger).font(style::bold())).center_y(Length::Fill))
            .padding([0, 4])
            .height(t.ctl_h)
            .on_press(msg(TogetherMsg::End))
            .style(style::ghost(t))
            .into()
    }

    fn idle_actions(&self, t: Tokens) -> El<'_> {
        let has_file = self.view == crate::app::View::Player
            && self.info.is_some()
            && !self.together_is_remote();
        let start: El<'_> = if has_file {
            action_filled(
                t,
                Icon::Together,
                "Start a room",
                msg(TogetherMsg::Start),
                t.surface_alt,
            )
        } else {
            txt("Open a video to host a room.", t.sm, t.muted).into()
        };
        let input = text_input("Room code or ticket", &self.tg.ticket_input)
            .font(style::font())
            .on_input(|s| msg(TogetherMsg::TicketInput(s)))
            .on_submit(msg(TogetherMsg::Join))
            .size(t.sm)
            .padding(8)
            .style(style::composer(t));
        let mut join = column![
            txt("Join a room", t.md, t.text).font(style::bold()),
            space().height(8),
            row![
                input,
                icon_button(
                    t,
                    Icon::Copy,
                    "Paste from clipboard",
                    Some(msg(TogetherMsg::Paste)),
                    false,
                    tooltip::Position::Top
                )
            ]
            .align_y(Alignment::Center)
            .spacing(4),
        ];
        if let Some(error) = self.tg.error {
            join = join
                .push(space().height(6))
                .push(txt(error, t.sm, t.danger));
        }
        join = join.push(space().height(10)).push(
            button(
                container(txt("Join", t.md, t.accent_text).font(style::bold()))
                    .center_y(Length::Fill),
            )
            .padding([0, 16])
            .height(t.ctl_h)
            .style(style::primary(t))
            .on_press(msg(TogetherMsg::Join)),
        );
        column![start, space().height(24), join].into()
    }

    fn host_actions(&self, t: Tokens) -> El<'_> {
        let ticket_button = |label: &'static str| {
            action_filled(
                t,
                Icon::Copy,
                label,
                msg(TogetherMsg::CopyInvite),
                t.surface_alt,
            )
        };
        let mut col = match &self.tg.room.code {
            room::CodeView::Ready(code) => column![
                txt("Room code", t.sm, t.muted),
                space().height(4),
                txt(code.clone(), t.xl, t.text).font(style::bold()),
                space().height(8),
                action_filled(
                    t,
                    Icon::Copy,
                    "Copy code",
                    msg(TogetherMsg::CopyCode),
                    t.surface_alt,
                ),
                space().height(4),
                button(txt("Copy full ticket", t.sm, t.muted))
                    .padding([0, 4])
                    .height(t.ctl_h)
                    .style(style::ghost(t))
                    .on_press(msg(TogetherMsg::CopyInvite)),
            ],
            room::CodeView::Pending => column![
                txt("Getting a room code...", t.sm, t.muted),
                space().height(8),
                ticket_button("Copy full ticket"),
            ],
            room::CodeView::Failed => column![
                txt(
                    "Room code unavailable. Share the full ticket instead.",
                    t.sm,
                    t.muted
                ),
                space().height(8),
                ticket_button("Copy full ticket"),
            ],
            room::CodeView::Off => column![ticket_button("Copy invite")],
        };
        for prompt in &self.tg.room.prompts {
            let note = if prompt.sync_only {
                "Already has the file"
            } else {
                "Will stream your video"
            };
            col = col.push(space().height(12)).push(
                container(column![
                    txt(format!("{} wants to join", prompt.label), t.md, t.text)
                        .font(style::bold()),
                    txt(note, t.xs, t.muted),
                    space().height(10),
                    row![
                        button(
                            container(txt("Allow", t.sm, t.accent_text).font(style::bold()))
                                .center_y(Length::Fill)
                        )
                        .padding([0, 14])
                        .height(t.ctl_h)
                        .style(style::primary(t))
                        .on_press(msg(TogetherMsg::Allow(prompt.id.clone()))),
                        button(
                            container(txt("Deny", t.sm, t.text).font(style::bold()))
                                .center_y(Length::Fill)
                        )
                        .padding([0, 14])
                        .height(t.ctl_h)
                        .style(style::ghost(t))
                        .on_press(msg(TogetherMsg::Deny(prompt.id.clone()))),
                    ]
                    .spacing(8),
                ])
                .padding(12)
                .width(Length::Fill)
                .style(style::fill(t.surface_alt, t.r_lg)),
            );
        }
        col.into()
    }

    /// Live speed, ping and loss. A guest sees their own link; the host sees the total over all
    /// guests and one line per guest, to tell whose connection is struggling.
    fn connection_block(&self, t: Tokens) -> El<'_> {
        let room = &self.tg.room;
        let mut col = column![].spacing(4);
        if room.hosting() {
            let guests: Vec<_> = self.rt.parts.iter().filter(|p| !p.you && !p.host).collect();
            if guests.is_empty() {
                return col.into();
            }
            let up: u64 = guests.iter().map(|p| p.link.up_bps).sum();
            let down: u64 = guests.iter().map(|p| p.link.down_bps).sum();
            col = col
                .push(txt("Connection", t.md, t.text).font(style::bold()))
                .push(txt(
                    format!(
                        "Upload {}  ·  Download {}",
                        speed_text(up),
                        speed_text(down)
                    ),
                    t.sm,
                    t.text,
                ));
            for p in guests {
                let path = path_text(p.path).map_or(String::new(), |t| format!(" · {t}"));
                col = col.push(txt(
                    format!(
                        "{}: {} ms · {} loss{path} · ↑ {} ↓ {}",
                        p.name,
                        p.rtt_ms,
                        loss_text(p.link.loss),
                        speed_text(p.link.up_bps),
                        speed_text(p.link.down_bps),
                    ),
                    t.xs,
                    if p.link.loss > 0.05 || p.rtt_ms > 250 {
                        t.danger
                    } else {
                        t.muted
                    },
                ));
            }
        } else if let Some(q) = room.quality {
            let ping = q.rtt_ms.map_or("–".to_owned(), |ms| format!("{ms} ms"));
            col = col
                .push(txt("Connection", t.md, t.text).font(style::bold()))
                .push(txt(
                    format!(
                        "Upload {}  ·  Download {}",
                        speed_text(q.link.up_bps),
                        speed_text(q.link.down_bps)
                    ),
                    t.sm,
                    t.text,
                ))
                .push(txt(
                    format!(
                        "Ping {ping}  ·  Loss {}{}",
                        loss_text(q.link.loss),
                        path_text(q.path).map_or(String::new(), |t| format!("  ·  {t}")),
                    ),
                    t.sm,
                    if q.link.loss > 0.05 {
                        t.danger
                    } else {
                        t.muted
                    },
                ))
                .push(txt(
                    "Current traffic, not your line's top speed.",
                    t.xs,
                    t.muted,
                ));
        }
        container(col)
            .padding(Padding {
                top: 16.0,
                ..Padding::ZERO
            })
            .into()
    }

    fn guest_notes(&self, t: Tokens) -> El<'_> {
        let room = &self.tg.room;
        let mut col = column![txt("The host controls playback.", t.sm, t.muted)].spacing(4);
        if room.sync_only {
            col = col.push(txt("Playing your copy of the file.", t.sm, t.muted));
        } else if let Some(q) = room.quality {
            col = col.push(txt(
                format!("{} buffered", megabytes(q.buffered_bytes)),
                t.sm,
                t.muted,
            ));
        }
        col.into()
    }

    fn people_list(&self, t: Tokens) -> El<'_> {
        let room = &self.tg.room;
        let you = if room.hosting() { "Host" } else { "Guest" };
        let mut people = column![
            txt("In this room", t.md, t.text).font(style::bold()),
            person_row(t, "You", you)
        ]
        .spacing(12);
        for person in &room.people {
            let role = match (person.role, person.sync_only) {
                (Role::Host, _) => "Host",
                (Role::Guest, true) => "Guest · has file",
                (Role::Guest, false) => "Guest",
            };
            people = people.push(person_row(t, &person.label, role));
        }
        people.into()
    }

    fn chat(&self, t: Tokens) -> El<'_> {
        let room = &self.tg.room;
        let mut messages = column![].spacing(18).width(Length::Fill);
        for line in &room.chat {
            messages = messages.push(
                column![
                    row![
                        avatar(t, &line.who),
                        txt(line.who.as_str(), t.sm, t.text).font(style::bold()),
                        space().width(Length::Fill),
                        txt(room::ago(line.at, self.now), t.xs, t.muted),
                    ]
                    .align_y(Alignment::Center)
                    .spacing(8),
                    container(txt(line.text.as_str(), t.md, t.text)).padding(Padding {
                        left: 38.0,
                        ..Padding::ZERO
                    }),
                ]
                .spacing(4),
            );
        }
        let mut chat = column![
            txt("Chat", t.md, t.text).font(style::bold()),
            container(scrollable(messages).anchor_bottom().width(Length::Fill))
                .height(Length::Fill)
                .padding([14, 0]),
        ]
        .height(Length::Fill);
        if self.tg.picker {
            let mut picks = row![].spacing(2);
            for (i, emoji) in room::REACTIONS.iter().enumerate() {
                picks = picks.push(
                    button(txt(*emoji, t.lg, t.text))
                        .padding([7, 10])
                        .style(style::ghost(t))
                        .on_press(msg(TogetherMsg::React(i))),
                );
            }
            chat = chat.push(container(picks).padding([0, 0]));
        }
        let used = self.chat_input.chars().count();
        chat = chat.push(
            container(
                row![
                    text_input("Write a message", &self.chat_input)
                        .font(style::font())
                        .size(t.sm)
                        .padding(8)
                        .style(style::composer(t))
                        .on_input(Message::ChatChanged)
                        .on_submit(msg(TogetherMsg::Send)),
                    icon_button(
                        t,
                        Icon::Emoji,
                        "Send a reaction",
                        Some(msg(TogetherMsg::TogglePicker)),
                        self.tg.picker,
                        tooltip::Position::Top
                    ),
                    icon_button(
                        t,
                        Icon::Send,
                        "Send message",
                        Some(msg(TogetherMsg::Send)),
                        false,
                        tooltip::Position::Top
                    ),
                ]
                .align_y(Alignment::Center),
            )
            .style(style::fill(t.surface_alt, t.r_sm)),
        );
        if used + 60 >= room::CHAT_MAX {
            chat = chat.push(txt(format!("{used} / {}", room::CHAT_MAX), t.xs, t.muted));
        }
        chat.into()
    }

    /// Reactions drifting up over the video. Positions are whole pixels: text at a fractional
    /// vertical offset is not drawn by the renderer.
    pub(super) fn together_layers(&self, video_width: f32) -> Vec<El<'_>> {
        let span = (video_width - 120.0).max(0.0);
        let height = self.win_size.height;
        self.tg
            .room
            .reactions
            .iter()
            .map(|reaction| {
                let age = self
                    .now
                    .saturating_duration_since(reaction.born)
                    .as_secs_f32()
                    / room::REACTION_LIFE.as_secs_f32();
                let p = age.clamp(0.0, 1.0);
                let color = style::alpha(self.tokens.text, 1.0 - p.powi(3));
                let left = (40.0 + reaction.lane * span).round();
                let top = (height - 150.0 - p * 240.0).max(0.0).round();
                container(txt(reaction.emoji.as_str(), 34.0, color))
                    .padding(Padding {
                        left,
                        top,
                        ..Padding::ZERO
                    })
                    .into()
            })
            .collect()
    }
}

fn small_toggle<'a>(
    t: Tokens,
    label: &'static str,
    note: &'static str,
    on: bool,
    f: impl Fn(bool) -> Message + 'a,
) -> El<'a> {
    row![
        (match label {
            "Lock room" if on => Icon::Lock,
            "Lock room" => Icon::Unlock,
            "Allow microphones" => Icon::Mic,
            _ => Icon::Cam,
        })
        .view(20.0, t.muted),
        column![
            txt(label, t.md, t.text).font(style::semibold()),
            txt(note, t.xs, t.muted)
        ]
        .width(Length::Fill)
        .spacing(2),
        toggler(on).on_toggle(f).size(20),
    ]
    .spacing(12)
    .align_y(Alignment::Center)
    .into()
}

fn mini_chip<'a>(t: Tokens, label: &'a str, selected: bool, msg: Message) -> El<'a> {
    button(
        container(txt(label, t.sm, if selected { t.accent } else { t.text }))
            .center_y(Length::Fill),
    )
    .padding([0, 10])
    .height(32)
    .style(move |th, st| {
        let mut s = style::action(t, Some(t.surface))(th, st);
        s.border = iced::Border::default()
            .rounded(t.r_sm)
            .width(if selected { 2.0 } else { 1.0 })
            .color(if selected { t.accent } else { t.edge });
        s
    })
    .on_press(msg)
    .into()
}

impl App {
    /// The roster: one row per person with mic and camera glyphs, signal, speaking dot and, on
    /// hover, volume and the per-person menu.
    fn rt_roster(&self, t: Tokens) -> El<'_> {
        let mut list = column![txt("In this room", t.md, t.text).font(style::bold())].spacing(6);
        for p in &self.rt.parts {
            list = list.push(self.roster_row(t, p));
        }
        let mut head = row![list.width(Length::Fill)];
        if self.rt.deafened {
            head = head.push(Icon::Headphones.view(18.0, t.muted));
        }
        container(
            scrollable(container(head).padding(Padding {
                right: 12.0,
                ..Padding::ZERO
            }))
            .height(Length::Shrink),
        )
        .max_height((self.win_size.height - 380.0).max(140.0))
        .into()
    }

    fn roster_row<'a>(&'a self, t: Tokens, p: &'a Participant) -> El<'a> {
        let id = p.id.0;
        let expanded = self.rt.row_hover == Some(id) && !p.you;
        let mut glyphs = row![].spacing(6).align_y(Alignment::Center);
        if self.rt.you_host() && !p.you {
            glyphs = glyphs.push(txt(tier_label(p.tier), t.xs, t.muted));
        }
        glyphs = glyphs.push(match (p.mic_allowed, p.media.mic) {
            (false, _) => Icon::Lock.view(16.0, t.muted),
            (_, MicState::Live) => Icon::Mic.view(16.0, t.text),
            _ => Icon::MicOff.view(16.0, t.muted),
        });
        glyphs = glyphs.push(match (p.cam_allowed, p.media.cam) {
            (false, _) => Icon::Lock.view(16.0, t.muted),
            (_, CamState::On) => Icon::Cam.view(16.0, t.text),
            _ => Icon::CamOff.view(16.0, t.muted),
        });
        let signal = match p.signal {
            0 | 1 => Icon::Signal1,
            2 => Icon::Signal2,
            _ => Icon::Signal3,
        };
        glyphs = glyphs.push(signal.view(16.0, if p.signal <= 1 { t.danger } else { t.muted }));
        if p.host {
            glyphs = glyphs.push(Icon::Crown.view(16.0, t.accent));
        }
        let name = if p.you {
            "You".to_owned()
        } else {
            p.name.clone()
        };
        let role = if p.host { "Host" } else { "" };
        let mut line = row![
            container(avatar(t, &p.name))
                .style(move |_| {
                    let c = style::alpha(t.accent, p.ring);
                    container::Style::default().border(
                        iced::Border::default()
                            .color(c)
                            .width(2.0 * p.ring)
                            .rounded(17.0),
                    )
                })
                .padding(2),
            column![
                txt(name, t.sm, t.text).font(style::semibold()),
                txt(role, t.xs, t.muted),
            ]
            .width(Length::Fill),
            glyphs,
        ]
        .spacing(8)
        .align_y(Alignment::Center);
        if p.media.speaking {
            line =
                line.push(container(space().width(6).height(6)).style(style::fill(t.accent, 3.0)));
        }
        let mut col = column![line].spacing(4);
        if expanded {
            col = col.push(
                row![
                    Icon::Speaker.view(16.0, t.muted),
                    slider(0.0..=2.0, p.gain, move |g| Message::Rt(RtMsg::Gain(id, g)))
                        .step(0.01_f32)
                        .width(Length::Fill)
                        .style(style::volume(t)),
                    txt(format!("{:.0}%", p.gain * 100.0), t.xs, t.muted)
                        .width(36)
                        .align_x(Alignment::End),
                    icon_button(
                        t,
                        if p.hide_cam { Icon::Eye } else { Icon::EyeOff },
                        if p.hide_cam {
                            "Show camera"
                        } else {
                            "Hide camera for me"
                        },
                        Some(Message::Rt(RtMsg::TileAct(
                            id,
                            crate::app::TileAct::HideCam
                        ))),
                        p.hide_cam,
                        tooltip::Position::Top
                    ),
                    icon_button(
                        t,
                        Icon::More,
                        "More",
                        Some(Message::Rt(RtMsg::Tile(crate::ui::tiles::TileEvent::Menu(
                            id
                        )))),
                        false,
                        tooltip::Position::Top
                    ),
                ]
                .spacing(6)
                .align_y(Alignment::Center),
            );
        }
        mouse_area(container(col).padding([2, 0]))
            .on_enter(Message::Rt(RtMsg::RowHover(Some(id))))
            .on_exit(Message::Rt(RtMsg::RowHover(None)))
            .into()
    }

    /// Host-only inline sheet replacing the panel body (no modal).
    fn room_settings(&self, t: Tokens) -> El<'_> {
        let p = self.rt.policy;
        let cams: Vec<bool> = self
            .rt
            .parts
            .iter()
            .map(|x| x.media.cam == CamState::On || x.you)
            .collect();
        let people = self.rt.parts.len();
        let kbps = projected_upload_kbps(people, &cams, p.guest_cam_cap);
        let mut cap_row = row![].spacing(6);
        for cap in [
            None,
            Some(CamTier::Low),
            Some(CamTier::Standard),
            Some(CamTier::High),
        ] {
            cap_row = cap_row.push(mini_chip(
                t,
                cam_tier_label(cap),
                p.guest_cam_cap == cap,
                Message::Rt(RtMsg::Policy(PolicyEdit::CamCap(cap))),
            ));
        }
        let mut max_row = row![].spacing(6);
        for tier in [Tier::Original, Tier::P1080, Tier::P720, Tier::P480] {
            let sel = p.max_guest_quality == tier;
            max_row = max_row.push(mini_chip(
                t,
                tier_label(tier),
                sel,
                Message::Rt(RtMsg::Policy(PolicyEdit::MaxQuality(tier))),
            ));
        }
        let mut people_col =
            column![txt("Participants", t.md, t.text).font(style::bold())].spacing(8);
        for x in self.rt.parts.iter().filter(|x| !x.you) {
            let id = x.id.0;
            people_col = people_col.push(
                row![
                    avatar(t, &x.name),
                    txt(x.name.as_str(), t.sm, t.text).width(Length::Fill),
                    icon_button(
                        t,
                        if x.mic_allowed {
                            Icon::Mic
                        } else {
                            Icon::MicOff
                        },
                        if x.mic_allowed {
                            "Disable microphone"
                        } else {
                            "Allow microphone"
                        },
                        Some(Message::Rt(RtMsg::PeerMic(id))),
                        !x.mic_allowed,
                        tooltip::Position::Top
                    ),
                    icon_button(
                        t,
                        if x.cam_allowed {
                            Icon::Cam
                        } else {
                            Icon::CamOff
                        },
                        if x.cam_allowed {
                            "Disable camera"
                        } else {
                            "Allow camera"
                        },
                        Some(Message::Rt(RtMsg::PeerCam(id))),
                        !x.cam_allowed,
                        tooltip::Position::Top
                    ),
                    icon_button(
                        t,
                        Icon::UserX,
                        "Remove from room",
                        Some(Message::Rt(RtMsg::Kick(id))),
                        false,
                        tooltip::Position::Top
                    ),
                ]
                .spacing(4)
                .align_y(Alignment::Center),
            );
        }
        let body = column![
            row![
                icon_button(
                    t,
                    Icon::ChevronRight,
                    "Back to the room",
                    Some(Message::Rt(RtMsg::Settings(false))),
                    false,
                    tooltip::Position::Bottom
                ),
                txt("Room settings", t.xl, t.text).font(style::bold()),
            ]
            .spacing(4)
            .align_y(Alignment::Center),
            space().height(8),
            small_toggle(
                t,
                "Lock room",
                "No one new can join until you unlock it.",
                p.locked,
                |v| Message::Rt(RtMsg::Policy(PolicyEdit::Lock(v)))
            ),
            small_toggle(
                t,
                "Allow microphones",
                "Guests can speak.",
                p.allow_mic,
                |v| Message::Rt(RtMsg::Policy(PolicyEdit::AllowMic(v)))
            ),
            small_toggle(
                t,
                "Allow cameras",
                "Guests can share video.",
                p.allow_cam,
                |v| Message::Rt(RtMsg::Policy(PolicyEdit::AllowCam(v)))
            ),
            small_toggle(
                t,
                "Guests can control playback",
                "Guests can play, pause and seek. You stay in charge of speed.",
                self.rt.anyone_controls,
                |v| Message::Rt(RtMsg::Policy(PolicyEdit::AnyoneControls(v)))
            ),
            column![
                txt("Guest camera quality", t.md, t.text).font(style::semibold()),
                cap_row,
                txt(
                    format!(
                        "Projected camera upload: {:.1} Mbit/s",
                        kbps as f32 / 1000.0
                    ),
                    t.xs,
                    t.muted
                ),
            ]
            .spacing(6),
            column![
                txt("Max movie quality for guests", t.md, t.text).font(style::semibold()),
                max_row,
                txt(
                    "Each guest can also pick a lower quality for themselves.",
                    t.xs,
                    t.muted
                ),
            ]
            .spacing(6),
            people_col,
        ]
        .spacing(18);
        container(
            // The bar sits in its own lane beside the content (`spacing`), so toggles at the right
            // edge are never covered by it.
            scrollable(container(body).width(Length::Fill))
                .direction(scrollable::Direction::Vertical(
                    scrollable::Scrollbar::new()
                        .width(6)
                        .scroller_width(6)
                        .spacing(10),
                ))
                .width(Length::Fill)
                .height(Length::Fill),
        )
        .width(PANEL_W)
        .height(Length::Fill)
        .padding([20, 24])
        .style(style::fill(t.surface, 0.0))
        .into()
    }
}
