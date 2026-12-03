//! Watch Together side panel and the reactions that float over the video.

use iced::widget::{button, column, container, row, scrollable, text_input, tooltip};
use iced::{Alignment, Length, Padding};

use super::{El, PANEL_W, action_filled, icon_button, space, txt};
use crate::app::{App, Message, TogetherMsg};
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

fn megabytes(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / 1_048_576.0)
}

impl App {
    pub(super) fn together_panel(&self, t: Tokens) -> El<'_> {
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
                .push(space().height(24))
                .push(self.people_list(t))
                .push(space().height(24))
                .push(self.chat(t));
        } else {
            body = body.push(space().height(Length::Fill));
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
        let input = text_input("Paste an invite code", &self.tg.ticket_input)
            .font(style::font())
            .on_input(|s| msg(TogetherMsg::TicketInput(s)))
            .on_submit(msg(TogetherMsg::Join))
            .size(t.sm)
            .padding(8)
            .style(style::composer(t));
        let mut join = column![
            txt("Join with an invite", t.md, t.text).font(style::bold()),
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
        let mut col = column![action_filled(
            t,
            Icon::Copy,
            "Copy invite",
            msg(TogetherMsg::CopyInvite),
            t.surface_alt,
        )];
        for prompt in &self.tg.room.prompts {
            let note = if prompt.sync_only {
                "Already has the file"
            } else {
                "Will stream your video"
            };
            col = col.push(space().height(12)).push(
                container(column![
                    txt(
                        format!("{} wants to join", room::guest_label(&prompt.short)),
                        t.md,
                        t.text
                    )
                    .font(style::bold()),
                    txt(format!("ID {} · {note}", prompt.short), t.xs, t.muted),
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
                        .padding([4, 8])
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
