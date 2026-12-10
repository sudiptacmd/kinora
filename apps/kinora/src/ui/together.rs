//! Watch Together side panel and the reactions that float over the video.
//!
//! Layout, top to bottom: title and room actions, status, then (in a room) the share card or the
//! connection summary, people, chat and the way out. Spacing follows one scale (4, 8, 12, 16, 24)
//! and type sizes come from the theme tokens; the only filled boxes are the room code card, a
//! join request and the composer.

use iced::widget::{
    button, column, container, mouse_area, row, scrollable, slider, text, text_input, toggler,
    tooltip,
};
use iced::{Alignment, Length, Padding};
use kinora_core::rt::{CamState, CamTier, MicState, Tier};
use kinora_together::{NetworkMode, RelayChoice};

use super::{El, PANEL_W, icon_button, space, txt, with_tip};
use crate::app::{
    App, Message, NetEdit, Participant, PolicyEdit, RtMsg, TogetherMsg, cam_tier_label,
    projected_upload_kbps, tier_label,
};
use crate::icons::Icon;
use crate::room::{self, Phase, Quality, Role};
use crate::style::{self, Tokens};

/// The spacing scale.
const S1: f32 = 4.0;
const S2: f32 = 8.0;
const S3: f32 = 12.0;
const S4: f32 = 16.0;
const S5: f32 = 24.0;
/// Panel side padding: content is `PANEL_W - 2 * SIDE` wide.
const SIDE: f32 = 20.0;
/// Height of the compact buttons inside the panel.
const BTN_H: f32 = 36.0;

fn msg(m: TogetherMsg) -> Message {
    Message::Together(m)
}

fn avatar<'a>(t: Tokens, name: &str, size: f32) -> El<'a> {
    avatar_on(t, name, size, t.surface_alt)
}

fn avatar_on<'a>(t: Tokens, name: &str, size: f32, bg: iced::Color) -> El<'a> {
    container(txt(room::initials(name), t.xs, t.text).font(style::bold()))
        .center(size)
        .style(style::fill(bg, size / 2.0))
        .into()
}

/// A section title with an optional note on the right.
fn section_head<'a>(t: Tokens, title: &'a str, aside: Option<String>) -> El<'a> {
    let mut line = row![txt(title, t.sm, t.text).font(style::bold())].align_y(Alignment::Center);
    if let Some(aside) = aside {
        line = line
            .push(space().width(Length::Fill))
            .push(txt(aside, t.xs, t.muted));
    }
    line.into()
}

/// A full-width button; `primary` is the one main action of a view.
fn wide_button<'a>(
    t: Tokens,
    icon: Option<Icon>,
    label: &'a str,
    primary: bool,
    message: Message,
) -> El<'a> {
    let ink = if primary { t.accent_text } else { t.text };
    let mut content = row![].spacing(S2).align_y(Alignment::Center);
    if let Some(icon) = icon {
        content = content.push(icon.view(18.0, ink));
    }
    content = content.push(txt(label, t.sm, ink).font(style::bold()));
    let b = button(container(content).center(Length::Fill))
        .width(Length::Fill)
        .height(BTN_H)
        .padding([0.0, S3])
        .on_press(message);
    if primary {
        b.style(style::primary(t)).into()
    } else {
        b.style(style::action(t, Some(t.surface_alt))).into()
    }
}

/// A text input without its own box, to sit inside the composer.
fn bare_input(t: Tokens) -> impl Fn(&iced::Theme, text_input::Status) -> text_input::Style {
    move |_, _| text_input::Style {
        background: iced::Color::TRANSPARENT.into(),
        border: iced::Border::default(),
        icon: t.text,
        placeholder: t.muted,
        value: t.text,
        selection: style::alpha(t.focus, 0.4),
    }
}

fn route_name(q: Quality) -> String {
    match q.path {
        kinora_core::rt::LinkPath::Unknown => match q.direct {
            Some(true) => "Direct".into(),
            Some(false) => "Relayed".into(),
            None => "Connecting".into(),
        },
        path => path_text(path).unwrap_or_default(),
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

/// The short form for a roster line.
fn path_short(path: kinora_core::rt::LinkPath) -> Option<String> {
    use kinora_core::rt::LinkPath;
    match path {
        LinkPath::Unknown => None,
        LinkPath::Direct => Some("Direct".into()),
        LinkPath::Relay(region) => Some(match region_name(region.as_str()) {
            "" => "Relay".into(),
            name => format!("Relay, {name}"),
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

fn leave_label(phase: Phase) -> Option<&'static str> {
    match phase {
        Phase::Hosting => Some("End session"),
        Phase::Guest => Some("Leave room"),
        Phase::Starting | Phase::Joining => Some("Cancel"),
        Phase::Idle => None,
    }
}

fn relay_label(relay: &RelayChoice) -> &'static str {
    match relay {
        RelayChoice::Nearest => "Nearest",
        RelayChoice::Iroh => "iroh default",
        RelayChoice::UsEast => "US East",
        RelayChoice::UsWest => "US West",
        RelayChoice::Europe => "Europe",
        RelayChoice::AsiaPacific => "Asia-Pacific",
        RelayChoice::Custom(_) => "Custom",
    }
}

impl App {
    pub(super) fn together_panel(&self, t: Tokens) -> El<'_> {
        if self.rt.settings_open && self.rt.you_host() && self.rt_live() {
            return self.room_settings(t);
        }
        let room = &self.tg.room;
        let live = matches!(room.phase, Phase::Hosting | Phase::Guest);
        let mut col = column![self.panel_header(t)].width(Length::Fill);
        if let Some(status) = self.status_line(t) {
            col = col.push(space().height(S1)).push(status);
        }
        if let Some(warning) = &room.warning {
            col = col
                .push(space().height(S2))
                .push(txt(warning.as_str(), t.sm, t.danger));
        }
        col = col.push(space().height(S4));
        match room.phase {
            Phase::Idle => {
                col = col
                    .push(self.idle_actions(t))
                    .push(space().height(Length::Fill));
            }
            Phase::Starting | Phase::Joining => {
                col = col.push(space().height(Length::Fill));
            }
            Phase::Hosting | Phase::Guest => {
                let mut top = column![].spacing(S5);
                if room.hosting() {
                    top = top.push(self.share_card(t));
                    for prompt in &room.prompts {
                        top = top.push(self.join_prompt(t, prompt));
                    }
                } else {
                    top = top.push(self.guest_connection(t));
                }
                top = top.push(if self.rt.fake || self.rt.live.is_some() {
                    self.rt_roster(t)
                } else {
                    self.people_list(t)
                });
                let compact = self.win_size.height < 640.0;
                if compact {
                    // A short window: everything scrolls together, chat keeps a fixed height.
                    let mut all =
                        column![top, space().height(S5), self.chat(t, Length::Fixed(240.0))];
                    if let Some(label) = leave_label(room.phase) {
                        all = all
                            .push(space().height(S2))
                            .push(self.leave_button(t, label));
                    }
                    col = col.push(
                        scrollable(all)
                            .direction(thin_bar())
                            .width(Length::Fill)
                            .height(Length::Fill),
                    );
                    return container(col)
                        .width(PANEL_W)
                        .height(Length::Fill)
                        .padding([SIDE, SIDE])
                        .style(style::fill(t.surface, 0.0))
                        .into();
                }
                // The top part scrolls when the window is short, so chat always keeps room.
                let limit = (self.win_size.height * 0.5).max(220.0);
                col = col
                    .push(
                        container(scrollable(top).direction(thin_bar()).height(Length::Shrink))
                            .max_height(limit),
                    )
                    .push(space().height(S5))
                    .push(self.chat(t, Length::Fill));
            }
        }
        if let Some(label) = leave_label(room.phase) {
            col = col
                .push(space().height(if live { S2 } else { S4 }))
                .push(self.leave_button(t, label));
        }
        container(col)
            .width(PANEL_W)
            .height(Length::Fill)
            .padding([SIDE, SIDE])
            .style(style::fill(t.surface, 0.0))
            .into()
    }

    fn panel_header(&self, t: Tokens) -> El<'_> {
        let mut head = row![
            txt("Watch Together", t.lg, t.text)
                .font(style::bold())
                .width(Length::Fill)
        ]
        .align_y(Alignment::Center);
        if self.tg.room.hosting() {
            head = head.push(icon_button(
                t,
                Icon::Settings,
                "Room settings",
                Some(Message::Rt(RtMsg::Settings(true))),
                false,
                tooltip::Position::Bottom,
            ));
        }
        head.push(icon_button(
            t,
            Icon::Close,
            "Close room panel",
            Some(Message::ToggleTogether),
            false,
            tooltip::Position::Bottom,
        ))
        .into()
    }

    fn status_line(&self, t: Tokens) -> Option<El<'_>> {
        let room = &self.tg.room;
        let (text, dot) = match room.phase {
            Phase::Idle => return None,
            Phase::Starting => ("Starting the room...".to_owned(), t.muted),
            Phase::Joining => ("Waiting for the host to let you in...".to_owned(), t.muted),
            Phase::Hosting => match room.people.len().max(self.rt.parts.len().saturating_sub(1)) {
                0 => ("Waiting for guests".to_owned(), t.success),
                1 => ("Hosting, 1 watching".to_owned(), t.success),
                n => (format!("Hosting, {n} watching"), t.success),
            },
            Phase::Guest if room.reconnecting => {
                ("Reconnecting to the host...".to_owned(), t.accent)
            }
            Phase::Guest if room.in_sync => ("In sync".to_owned(), t.success),
            Phase::Guest => ("Syncing".to_owned(), t.muted),
        };
        let mut line = row![
            container(space().width(6).height(6)).style(style::fill(dot, 3.0)),
            txt(text, t.sm, t.muted)
        ]
        .align_y(Alignment::Center)
        .spacing(S2);
        if room.guest() && !room.reconnecting {
            let note = if self.guest_may_control() {
                "You can play, pause and seek."
            } else {
                "The host controls playback."
            };
            return Some(column![line, txt(note, t.xs, t.muted)].spacing(S1).into());
        }
        line = line.spacing(S2);
        Some(line.into())
    }

    fn leave_button(&self, t: Tokens, label: &'static str) -> El<'_> {
        button(txt(label, t.sm, t.danger).font(style::bold()))
            .padding([S2, S2])
            .on_press(msg(TogetherMsg::End))
            .style(style::ghost(t))
            .into()
    }

    fn idle_actions(&self, t: Tokens) -> El<'_> {
        let has_file = self.view == crate::app::View::Player
            && self.info.is_some()
            && !self.together_is_remote();
        let start: El<'_> = if has_file {
            column![
                wide_button(
                    t,
                    Some(Icon::Together),
                    "Start a room",
                    true,
                    msg(TogetherMsg::Start)
                ),
                txt(
                    "Friends join with a room code. The video streams straight from this computer.",
                    t.xs,
                    t.muted
                ),
            ]
            .spacing(S2)
            .into()
        } else {
            txt("Open a video to host a room.", t.sm, t.muted).into()
        };
        let input = text_input("Room code or invite", &self.tg.ticket_input)
            .font(style::font())
            .on_input(|s| msg(TogetherMsg::TicketInput(s)))
            .on_submit(msg(TogetherMsg::Join))
            .size(t.sm)
            .padding(S2 + 2.0)
            .style(style::composer(t));
        let mut join = column![
            section_head(t, "Join a room", None),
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
            .spacing(S1),
        ]
        .spacing(S2);
        if let Some(error) = self.tg.error {
            join = join.push(txt(error, t.xs, t.danger));
        }
        join = join.push(wide_button(
            t,
            None,
            "Join",
            !has_file,
            msg(TogetherMsg::Join),
        ));
        column![start, space().height(S5), join].into()
    }

    /// The room code with the ways to share it.
    fn share_card(&self, t: Tokens) -> El<'_> {
        let body: El<'_> = match &self.tg.room.code {
            room::CodeView::Ready(code) => column![
                txt("ROOM CODE", t.xs, t.muted).font(style::bold()),
                txt(code.clone(), t.xl, t.text).font(style::bold()),
                space().height(S1),
                row![
                    button(
                        container(
                            row![
                                Icon::Copy.view(18.0, t.accent_text),
                                txt("Copy code", t.sm, t.accent_text).font(style::bold())
                            ]
                            .spacing(S2)
                            .align_y(Alignment::Center)
                        )
                        .center(Length::Fill)
                    )
                    .width(Length::Fill)
                    .height(BTN_H)
                    .style(style::primary(t))
                    .on_press(msg(TogetherMsg::CopyCode)),
                    button(
                        container(txt("Copy invite", t.sm, t.text).font(style::bold()))
                            .center(Length::Fill)
                    )
                    .width(Length::Fill)
                    .height(BTN_H)
                    .style(style::action(t, Some(t.surface)))
                    .on_press(msg(TogetherMsg::CopyInvite)),
                ]
                .spacing(S2),
            ]
            .spacing(S1)
            .into(),
            room::CodeView::Pending => column![
                txt("ROOM CODE", t.xs, t.muted).font(style::bold()),
                txt("Getting a room code...", t.sm, t.muted),
                space().height(S1),
                wide_button(
                    t,
                    Some(Icon::Copy),
                    "Copy invite",
                    true,
                    msg(TogetherMsg::CopyInvite)
                ),
            ]
            .spacing(S1)
            .into(),
            room::CodeView::Failed => column![
                txt("INVITE", t.xs, t.muted).font(style::bold()),
                txt(
                    "No room code right now. Share the full invite instead.",
                    t.sm,
                    t.muted
                ),
                space().height(S1),
                wide_button(
                    t,
                    Some(Icon::Copy),
                    "Copy invite",
                    true,
                    msg(TogetherMsg::CopyInvite)
                ),
            ]
            .spacing(S1)
            .into(),
            room::CodeView::Off => column![
                txt("INVITE", t.xs, t.muted).font(style::bold()),
                txt("Send this to your friends so they can join.", t.sm, t.muted),
                space().height(S1),
                wide_button(
                    t,
                    Some(Icon::Copy),
                    "Copy invite",
                    true,
                    msg(TogetherMsg::CopyInvite)
                ),
            ]
            .spacing(S1)
            .into(),
        };
        container(body)
            .padding(S4)
            .width(Length::Fill)
            .style(style::fill(t.surface_alt, t.r_lg))
            .into()
    }

    /// A guest waiting at the door.
    fn join_prompt<'a>(&'a self, t: Tokens, prompt: &'a room::JoinPrompt) -> El<'a> {
        let note = if prompt.sync_only {
            "Already has the file"
        } else {
            "Will stream your video"
        };
        container(
            column![
                row![
                    avatar_on(t, &prompt.label, 32.0, t.surface),
                    column![
                        txt(format!("{} wants to join", prompt.label), t.sm, t.text)
                            .font(style::bold()),
                        txt(note, t.xs, t.muted),
                    ]
                    .spacing(2)
                    .width(Length::Fill),
                ]
                .spacing(S3)
                .align_y(Alignment::Center),
                row![
                    button(
                        container(txt("Deny", t.sm, t.text).font(style::bold()))
                            .center(Length::Fill)
                    )
                    .width(Length::Fill)
                    .height(BTN_H)
                    .style(style::action(t, Some(t.surface)))
                    .on_press(msg(TogetherMsg::Deny(prompt.id.clone()))),
                    button(
                        container(txt("Allow", t.sm, t.accent_text).font(style::bold()))
                            .center(Length::Fill)
                    )
                    .width(Length::Fill)
                    .height(BTN_H)
                    .style(style::primary(t))
                    .on_press(msg(TogetherMsg::Allow(prompt.id.clone()))),
                ]
                .spacing(S2),
            ]
            .spacing(S3),
        )
        .padding(S3)
        .width(Length::Fill)
        .style(style::fill(t.surface_alt, t.r_lg))
        .into()
    }

    /// Guest: how the link to the host is doing and how much of the movie is already here.
    fn guest_connection(&self, t: Tokens) -> El<'_> {
        let room = &self.tg.room;
        let mut col = column![section_head(t, "Connection", None)].spacing(S1);
        if let Some(q) = room.quality {
            let ping = q.rtt_ms.map_or(String::new(), |ms| format!(" · {ms} ms"));
            let bad = q.link.loss > 0.05;
            col = col
                .push(space().height(S1))
                .push(txt(format!("{}{ping}", route_name(q)), t.md, t.text))
                .push(txt(
                    format!(
                        "↓ {}   ↑ {}   {} loss",
                        speed_text(q.link.down_bps),
                        speed_text(q.link.up_bps),
                        loss_text(q.link.loss)
                    ),
                    t.xs,
                    if bad { t.danger } else { t.muted },
                ));
        } else {
            col = col.push(txt("Connecting...", t.sm, t.muted));
        }
        if room.sync_only {
            col = col.push(txt("Playing your copy of the file.", t.xs, t.muted));
        } else if let Some(q) = room.quality {
            let ahead = match self.cfg.together_prefetch.minutes_ahead {
                None => "the whole movie".to_owned(),
                Some(m) => format!("up to {m} min"),
            };
            col = col
                .push(txt(
                    format!("{} buffered", megabytes(q.buffered_bytes)),
                    t.xs,
                    t.muted,
                ))
                .push(txt(format!("Fetching {ahead} ahead"), t.xs, t.muted));
            if room.disk_limited {
                col = col.push(txt(
                    "Disk is nearly full, so only a short stretch is fetched ahead.",
                    t.xs,
                    t.danger,
                ));
            }
        }
        col.into()
    }

    fn people_list(&self, t: Tokens) -> El<'_> {
        let room = &self.tg.room;
        let you = if room.hosting() { "Host" } else { "" };
        let mut people = column![
            section_head(t, "People", Some(format!("{}", room.people.len() + 1))),
            space().height(S1),
            self.person_line(t, "You", you),
        ]
        .spacing(S3);
        for person in &room.people {
            let role = match (person.role, person.sync_only) {
                (Role::Host, _) => "Host",
                (Role::Guest, true) => "Has the file",
                (Role::Guest, false) => "",
            };
            people = people.push(self.person_line(t, &person.label, role));
        }
        people.into()
    }

    fn person_line<'a>(&self, t: Tokens, name: &str, note: &'a str) -> El<'a> {
        let mut who = column![txt(name.to_owned(), t.sm, t.text).font(style::semibold())];
        if !note.is_empty() {
            who = who.push(txt(note, t.xs, t.muted));
        }
        row![avatar(t, name, 32.0), who]
            .spacing(S3)
            .align_y(Alignment::Center)
            .into()
    }

    fn chat(&self, t: Tokens, height: Length) -> El<'_> {
        let room = &self.tg.room;
        let list: El<'_> = if room.chat.is_empty() {
            container(
                column![
                    Icon::Chat.view(24.0, t.muted),
                    txt("No messages yet", t.sm, t.text).font(style::semibold()),
                    txt("Say hello to the room.", t.xs, t.muted),
                ]
                .spacing(S1)
                .align_x(Alignment::Center),
            )
            .center(Length::Fill)
            .into()
        } else {
            let mut messages = column![].spacing(S3).width(Length::Fill);
            for line in &room.chat {
                messages = messages.push(
                    column![
                        row![
                            txt(
                                line.who.as_str(),
                                t.sm,
                                if line.you { t.accent } else { t.text }
                            )
                            .font(style::bold()),
                            space().width(Length::Fill),
                            txt(room::ago(line.at, self.now), t.xs, t.muted),
                        ]
                        .align_y(Alignment::Center),
                        txt(line.text.as_str(), t.sm, t.text),
                    ]
                    .spacing(2),
                );
            }
            scrollable(container(messages).padding(Padding {
                right: S2,
                ..Padding::ZERO
            }))
            .direction(thin_bar())
            .anchor_bottom()
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
        };
        let mut chat = column![
            section_head(t, "Chat", None),
            container(list).height(Length::Fill).padding([S3, 0.0]),
        ]
        .height(height);
        if self.tg.picker {
            let mut picks = row![].spacing(S1);
            for (i, emoji) in room::REACTIONS.iter().enumerate() {
                picks = picks.push(
                    button(txt(*emoji, t.lg, t.text))
                        .padding([S2 - 1.0, S3 - 2.0])
                        .style(style::ghost(t))
                        .on_press(msg(TogetherMsg::React(i))),
                );
            }
            chat = chat.push(container(picks).padding(Padding {
                bottom: S2,
                ..Padding::ZERO
            }));
        }
        let used = self.chat_input.chars().count();
        let can_send = !self.chat_input.trim().is_empty();
        chat = chat.push(
            container(
                row![
                    text_input("Write a message", &self.chat_input)
                        .font(style::font())
                        .size(t.sm)
                        .padding([S2 + 2.0, S3])
                        .style(bare_input(t))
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
                        can_send,
                        tooltip::Position::Top
                    ),
                ]
                .align_y(Alignment::Center),
            )
            .style(style::fill(t.surface_alt, t.r_lg)),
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

/// A slim scrollbar that overlays the right edge (content keeps its own right padding).
fn thin_bar() -> scrollable::Direction {
    scrollable::Direction::Vertical(scrollable::Scrollbar::new().width(4).scroller_width(4))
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
            "Guests can control playback" => Icon::Play,
            _ => Icon::Cam,
        })
        .view(20.0, t.muted),
        column![
            txt(label, t.sm, t.text).font(style::semibold()),
            txt(note, t.xs, t.muted)
        ]
        .width(Length::Fill)
        .spacing(2),
        toggler(on).on_toggle(f).size(20),
    ]
    .spacing(S3)
    .align_y(Alignment::Center)
    .into()
}

/// A small choice pill. `None` as the message shows it dimmed and inert.
fn mini_chip<'a>(t: Tokens, label: &'a str, selected: bool, msg: Option<Message>) -> El<'a> {
    let ink = if msg.is_none() {
        style::alpha(t.muted, 0.7)
    } else if selected {
        t.accent
    } else {
        t.text
    };
    button(
        container(
            text(label)
                .size(t.xs + 1.0)
                .color(ink)
                .font(style::semibold()),
        )
        .center_y(Length::Fill),
    )
    .padding([0.0, S3])
    .height(30)
    .style(move |th, st| {
        let mut s = style::action(t, Some(t.surface_alt))(th, st);
        s.border = iced::Border::default()
            .rounded(t.r_sm)
            .width(if selected { 2.0 } else { 0.0 })
            .color(t.accent);
        s
    })
    .on_press_maybe(msg)
    .into()
}

/// A title for a block of settings.
fn group_title<'a>(t: Tokens, label: &'a str) -> El<'a> {
    txt(label, t.xs, t.muted).font(style::bold()).into()
}

impl App {
    /// The roster: one row per person with mic and camera glyphs, signal, speaking dot and, on
    /// hover, volume and the per-person menu.
    fn rt_roster(&self, t: Tokens) -> El<'_> {
        let hosting = self.rt.you_host();
        let aside = hosting
            .then(|| {
                let guests = self.rt.parts.iter().filter(|p| !p.you && !p.host);
                let (up, down) =
                    guests.fold((0, 0), |(u, d), p| (u + p.link.up_bps, d + p.link.down_bps));
                (up + down > 0).then(|| format!("↑ {}  ↓ {}", speed_text(up), speed_text(down)))
            })
            .flatten();
        let mut list = column![section_head(t, "People", aside), space().height(S1),].spacing(S1);
        for p in &self.rt.parts {
            list = list.push(self.roster_row(t, p));
        }
        let mut head = row![list.width(Length::Fill)].spacing(S2);
        if self.rt.deafened {
            head = head.push(Icon::Headphones.view(18.0, t.muted));
        }
        head.into()
    }

    /// The second line of a roster row: what the host sees of a guest's link, or the role.
    fn roster_note(&self, p: &Participant) -> (String, bool) {
        if self.rt.you_host() && !p.you && !p.host {
            let mut parts = Vec::new();
            if p.tier != Tier::Auto {
                parts.push(tier_label(p.tier).to_owned());
            }
            if p.rtt_ms > 0 {
                parts.push(format!("{} ms", p.rtt_ms));
            }
            if let Some(path) = path_short(p.path) {
                parts.push(path);
            }
            if p.link.loss >= 0.01 {
                parts.push(format!("{} loss", loss_text(p.link.loss)));
            }
            let bad = p.link.loss > 0.05 || p.rtt_ms > 250;
            return (parts.join(" · "), bad);
        }
        let note = if p.host { "Host" } else { "" };
        (note.to_owned(), false)
    }

    fn roster_row<'a>(&'a self, t: Tokens, p: &'a Participant) -> El<'a> {
        let id = p.id.0;
        let expanded = self.rt.row_hover == Some(id) && !p.you;
        let mut glyphs = row![].spacing(S2 - 1.0).align_y(Alignment::Center);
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
        let name = if p.you {
            "You".to_owned()
        } else {
            p.name.clone()
        };
        let (note, bad) = self.roster_note(p);
        let mut who = row![txt(name, t.sm, t.text).font(style::semibold())]
            .spacing(S1 + 2.0)
            .align_y(Alignment::Center);
        if p.host {
            who = who.push(Icon::Crown.view(14.0, t.accent));
        }
        if p.media.speaking {
            who = who.push(container(space().width(6).height(6)).style(style::fill(t.accent, 3.0)));
        }
        let mut names = column![who].spacing(2).width(Length::Fill);
        if !note.is_empty() {
            names = names.push(
                container(
                    txt(note, t.xs, if bad { t.danger } else { t.muted })
                        .wrapping(text::Wrapping::None),
                )
                .clip(true)
                .width(Length::Fill),
            );
        }
        let line = row![
            container(avatar(t, &p.name, 32.0))
                .style(move |_| {
                    let c = style::alpha(t.accent, p.ring);
                    container::Style::default().border(
                        iced::Border::default()
                            .color(c)
                            .width(2.0 * p.ring)
                            .rounded(19.0),
                    )
                })
                .padding(2),
            names,
            glyphs,
        ]
        .spacing(S2)
        .align_y(Alignment::Center);
        let mut col = column![line].spacing(S1);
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
                .spacing(S2 - 2.0)
                .align_y(Alignment::Center),
            );
        }
        mouse_area(container(col).padding([2, 0]))
            .on_enter(Message::Rt(RtMsg::RowHover(Some(id))))
            .on_exit(Message::Rt(RtMsg::RowHover(None)))
            .into()
    }

    /// The host's network controls: relay and connection mode, applied while the room runs.
    fn network_section(&self, t: Tokens) -> Option<El<'_>> {
        let room = &self.tg.room;
        let (mode, relay) = room.net?;
        let busy = room.net_busy;
        let pick = |edit: NetEdit| (!busy).then(|| Message::Together(TogetherMsg::Net(edit)));
        let mut modes = row![].spacing(S2);
        for (m, label) in [
            (NetworkMode::RelayAndDirect, "Relay + direct"),
            (NetworkMode::DirectOnly, "Direct only"),
        ] {
            modes = modes.push(mini_chip(t, label, mode == m, pick(NetEdit::Mode(m))));
        }
        let mut relays = row![].spacing(S2);
        for choice in [
            RelayChoice::Nearest,
            RelayChoice::Iroh,
            RelayChoice::UsEast,
            RelayChoice::UsWest,
            RelayChoice::Europe,
            RelayChoice::AsiaPacific,
        ] {
            relays = relays.push(mini_chip(
                t,
                relay_label(&choice),
                relay == choice,
                pick(NetEdit::Relay(choice)),
            ));
        }
        // The address itself is typed once, in Settings; the room reuses it.
        let custom = match (relay, self.cfg.together_net.relay) {
            (RelayChoice::Custom(url), _) | (_, RelayChoice::Custom(url)) => Some(url),
            _ => None,
        };
        if let Some(url) = custom {
            relays = relays.push(mini_chip(
                t,
                "Custom",
                matches!(relay, RelayChoice::Custom(_)),
                pick(NetEdit::Relay(RelayChoice::Custom(url))),
            ));
        }
        let state = if busy {
            "Switching..."
        } else if mode == NetworkMode::DirectOnly {
            "Guests connect straight to you, without a relay."
        } else {
            "Guests connect directly, or through the relay when they cannot."
        };
        Some(
            column![
                group_title(t, "NETWORK"),
                column![
                    txt("Connection", t.sm, t.text).font(style::semibold()),
                    modes.wrap(),
                    txt(state, t.xs, t.muted),
                ]
                .spacing(S2),
                column![
                    txt("Relay", t.sm, t.text).font(style::semibold()),
                    relays.wrap().vertical_spacing(S2),
                    txt(
                        if custom.is_some() {
                            "Switching relay keeps guests connected. Changing the connection mode makes them reconnect for a few seconds."
                        } else {
                            "Switching relay keeps guests connected. To use your own relay, add its address in Settings, Watch Together."
                        },
                        t.xs,
                        t.muted
                    ),
                ]
                .spacing(S2),
            ]
            .spacing(S3)
            .into(),
        )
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
        let policy = |e: PolicyEdit| Some(Message::Rt(RtMsg::Policy(e)));
        let mut cap_row = row![].spacing(S2);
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
                policy(PolicyEdit::CamCap(cap)),
            ));
        }
        let mut max_row = row![].spacing(S2);
        for tier in [Tier::Original, Tier::P1080, Tier::P720, Tier::P480] {
            max_row = max_row.push(mini_chip(
                t,
                tier_label(tier),
                p.max_guest_quality == tier,
                policy(PolicyEdit::MaxQuality(tier)),
            ));
        }
        let mut people_col = column![group_title(t, "GUESTS")].spacing(S3);
        let guests: Vec<_> = self.rt.parts.iter().filter(|x| !x.you).collect();
        if guests.is_empty() {
            people_col = people_col.push(txt("No one has joined yet.", t.sm, t.muted));
        }
        for x in guests {
            let id = x.id.0;
            people_col = people_col.push(
                row![
                    avatar(t, &x.name, 28.0),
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
                .spacing(S1)
                .align_y(Alignment::Center),
            );
        }
        let back = with_tip(
            t,
            button(
                container(
                    Icon::ChevronRight
                        .view(20.0, t.text)
                        .rotation(iced::Radians(std::f32::consts::PI)),
                )
                .center(Length::Fill),
            )
            .padding(0)
            .width(t.ctl_h)
            .height(t.ctl_h)
            .style(style::ghost(t))
            .on_press(Message::Rt(RtMsg::Settings(false)))
            .into(),
            "Back to the room",
            tooltip::Position::Bottom,
        );
        let mut body = column![
            column![
                group_title(t, "ACCESS"),
                small_toggle(
                    t,
                    "Lock room",
                    "No one new can join until you unlock it.",
                    p.locked,
                    |v| Message::Rt(RtMsg::Policy(PolicyEdit::Lock(v)))
                ),
            ]
            .spacing(S3),
            column![
                group_title(t, "GUESTS CAN"),
                small_toggle(
                    t,
                    "Allow microphones",
                    "Speak in the room.",
                    p.allow_mic,
                    |v| { Message::Rt(RtMsg::Policy(PolicyEdit::AllowMic(v))) }
                ),
                small_toggle(t, "Allow cameras", "Share video.", p.allow_cam, |v| {
                    Message::Rt(RtMsg::Policy(PolicyEdit::AllowCam(v)))
                }),
                small_toggle(
                    t,
                    "Guests can control playback",
                    "Play, pause and seek. You stay in charge of speed.",
                    self.rt.anyone_controls,
                    |v| Message::Rt(RtMsg::Policy(PolicyEdit::AnyoneControls(v)))
                ),
            ]
            .spacing(S3),
            column![
                group_title(t, "QUALITY"),
                column![
                    txt("Guest camera", t.sm, t.text).font(style::semibold()),
                    cap_row.wrap().vertical_spacing(S2),
                    txt(
                        format!(
                            "Projected camera upload: {:.1} Mbit/s",
                            kbps as f32 / 1000.0
                        ),
                        t.xs,
                        t.muted
                    ),
                ]
                .spacing(S2),
                column![
                    txt("Movie, at most", t.sm, t.text).font(style::semibold()),
                    max_row.wrap().vertical_spacing(S2),
                    txt(
                        "Each guest can also pick a lower quality for themselves.",
                        t.xs,
                        t.muted
                    ),
                ]
                .spacing(S2),
            ]
            .spacing(S3),
        ]
        .spacing(S5);
        if let Some(net) = self.network_section(t) {
            body = body.push(net);
        }
        body = body.push(people_col);
        container(column![
            row![back, txt("Room settings", t.lg, t.text).font(style::bold()),]
                .spacing(S1)
                .align_y(Alignment::Center),
            space().height(S3),
            scrollable(container(body).padding(Padding {
                right: S3,
                ..Padding::ZERO
            }))
            .direction(thin_bar())
            .width(Length::Fill)
            .height(Length::Fill),
        ])
        .width(PANEL_W)
        .height(Length::Fill)
        .padding([SIDE, SIDE])
        .style(style::fill(t.surface, 0.0))
        .into()
    }
}
