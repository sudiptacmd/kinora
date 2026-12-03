//! Watch Together v2 controls: mic / camera / push-to-talk buttons, the device popover, the
//! viewer quality chip and menu, the first-run headphones card and Settings -> Audio.

use iced::widget::{Column, button, column, container, mouse_area, row, scrollable, stack};
use iced::{Alignment, Length, Padding};
use kinora_core::rt::{CamState, DeviceInfo, DeviceKind, MicMode, MicState, Tier};

use super::tiles::menu_item;
use super::tracks::{heading, row_item};
use super::{El, PANEL_W, action_filled, chip, space, txt, with_tip};
use crate::app::{App, Menu, Message, RtMsg, mode_label, tier_label};
use crate::icons::Icon;
use crate::keymap::Action;
use crate::style::{self, Tokens};
use iced::widget::tooltip;

fn rt(m: RtMsg) -> Message {
    Message::Rt(m)
}

impl App {
    /// Docked side panel width (0 when the panel floats or is closed).
    fn rt_docked_side(&self) -> f32 {
        if self.together_open && self.win_size.width - PANEL_W >= 480.0 {
            PANEL_W
        } else {
            0.0
        }
    }

    /// Mic, push-to-talk and camera buttons plus the quality chip for the transport's right group.
    pub(super) fn rt_controls(&self, t: Tokens, wide: bool) -> Vec<El<'_>> {
        let mut out: Vec<El<'_>> = Vec::new();
        if !self.rt_live() {
            return out;
        }
        let mic = self.rt.mic();
        let (icon, tip, color) = match mic {
            MicState::Live => (Icon::Mic, "Mute microphone", t.accent),
            MicState::Muted => (Icon::MicOff, "Unmute microphone", t.text),
            MicState::Off => (Icon::MicOff, "Turn on microphone", t.muted),
        };
        let tip = self.keymap.tip(tip, Action::TogetherMic);
        out.push(self.state_button(t, icon, tip, rt(RtMsg::Mic), color, mic == MicState::Live));
        if self.rt.mic_mode == MicMode::PushToTalk {
            let hint = self.rt.ptt_hint_until.is_some_and(|u| u > self.now);
            let held = self.rt.ptt_held;
            let ptt = mouse_area(self.state_button(
                t,
                Icon::Ptt,
                self.keymap.tip("Hold to talk", Action::TogetherPushToTalk),
                Message::Noop,
                if held { t.accent } else { t.text },
                held,
            ))
            .on_press(rt(RtMsg::PttDown))
            .on_release(rt(RtMsg::PttUp));
            out.push(ptt.into());
            if hint && wide {
                out.push(txt("Hold T to talk", t.xs, t.muted).into());
            }
        }
        if wide {
            out.push(self.caret(t));
        }
        let cam = self.rt.cam();
        let (icon, tip, color) = match cam {
            CamState::On => (Icon::Cam, "Turn off camera", t.accent),
            CamState::Off => (Icon::CamOff, "Turn on camera", t.text),
        };
        let tip = self.keymap.tip(tip, Action::TogetherCam);
        out.push(self.state_button(t, icon, tip, rt(RtMsg::Cam), color, cam == CamState::On));
        if wide {
            out.push(self.caret(t));
        }
        if !self.rt.you_host() {
            out.push(self.quality_chip(t));
        }
        out
    }

    fn caret(&self, t: Tokens) -> El<'_> {
        let on = self.menu == Menu::Devices;
        let child = button(
            container(Icon::ChevronDown.view(14.0, if on { t.accent } else { t.muted }))
                .center(Length::Fill),
        )
        .padding(0)
        .width(20)
        .height(t.ctl_h)
        .style(style::ghost(t))
        .on_press(rt(RtMsg::Devices));
        with_tip(
            t,
            child.into(),
            "Devices and options",
            tooltip::Position::Top,
        )
    }

    /// An icon button with an accent dot when its function is live.
    fn state_button<'a>(
        &self,
        t: Tokens,
        icon: Icon,
        tip: String,
        message: Message,
        color: iced::Color,
        live: bool,
    ) -> El<'a> {
        let glyph = container(icon.view(20.0, color)).center(Length::Fill);
        let body: El<'a> = if live {
            stack![
                glyph,
                container(container(space().width(6).height(6)).style(style::fill(t.accent, 3.0)))
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .align_x(Alignment::End)
                    .align_y(Alignment::Start)
                    .padding([7, 6]),
            ]
            .into()
        } else {
            glyph.into()
        };
        let child = button(body)
            .padding(0)
            .width(t.ctl_h)
            .height(t.ctl_h)
            .style(style::ghost(t))
            .on_press(message);
        with_tip(t, child.into(), tip, tooltip::Position::Top)
    }

    pub(super) fn quality_chip(&self, t: Tokens) -> El<'_> {
        let open = self.menu == Menu::Quality;
        let color = if open { t.accent } else { t.text };
        let child = button(
            container(
                row![
                    Icon::Quality.view(18.0, color),
                    txt(self.rt.quality_label(), t.sm, color).font(style::semibold()),
                ]
                .spacing(6)
                .align_y(Alignment::Center),
            )
            .center_y(Length::Fill),
        )
        .padding([0, 8])
        .height(t.ctl_h)
        .style(style::ghost(t))
        .on_press(rt(RtMsg::QualityMenu));
        with_tip(t, child.into(), "Movie quality", tooltip::Position::Top)
    }

    fn device_section<'a>(
        &'a self,
        t: Tokens,
        title: &'static str,
        kind: DeviceKind,
        list: &'a [DeviceInfo],
        mut items: Column<'a, Message>,
    ) -> Column<'a, Message> {
        items = items.push(heading(t, title));
        let chosen = self.rt.selected(kind);
        items = items.push(row_item(
            t,
            None,
            "System default".into(),
            String::new(),
            chosen.is_none(),
            rt(RtMsg::Pick(kind, None)),
        ));
        for d in list {
            items = items.push(row_item(
                t,
                None,
                d.name.clone(),
                if d.is_default {
                    "Default".into()
                } else {
                    String::new()
                },
                chosen == Some(d.id.as_str()),
                rt(RtMsg::Pick(kind, Some(d.id.clone()))),
            ));
        }
        items
    }

    fn level_meter(&self, t: Tokens) -> El<'_> {
        let level = self.rt.level.clamp(0.0, 1.0);
        let fill = (level * 100.0) as u16;
        container(row![
            container(space().height(6))
                .width(Length::FillPortion(fill.max(1)))
                .style(style::fill(t.accent, 3.0)),
            space().width(Length::FillPortion((100 - fill).max(1))),
        ])
        .width(Length::Fill)
        .style(style::fill(t.track, 3.0))
        .into()
    }

    /// The device popover (mic, speakers, camera, mode) or the quality menu, above the tiles.
    pub(super) fn rt_menu_layer(&self, t: Tokens) -> Option<El<'_>> {
        let mut items = column![].width(Length::Fill);
        match self.menu {
            Menu::Devices if self.rt_live() => {
                let d = &self.rt.devices;
                items = self.device_section(t, "Microphone", DeviceKind::Input, &d.input, items);
                items = items.push(container(self.level_meter(t)).padding([4, 10]));
                items = items.push(heading(t, "Mic mode"));
                for mode in [
                    MicMode::VoiceActivation,
                    MicMode::OpenMic,
                    MicMode::PushToTalk,
                ] {
                    let value = if mode == MicMode::PushToTalk {
                        self.keymap
                            .bindings(Action::TogetherPushToTalk)
                            .first()
                            .map(|c| c.display())
                            .unwrap_or_default()
                    } else {
                        String::new()
                    };
                    items = items.push(row_item(
                        t,
                        None,
                        mode_label(mode).into(),
                        value,
                        self.rt.mic_mode == mode,
                        rt(RtMsg::Mode(mode)),
                    ));
                }
                items = self.device_section(t, "Speakers", DeviceKind::Output, &d.output, items);
                items = items.push(menu_item(
                    t,
                    Some(Icon::Headphones),
                    "Mute everyone for me",
                    self.rt.deafened,
                    false,
                    rt(RtMsg::Deafen),
                ));
                items = self.device_section(t, "Camera", DeviceKind::Camera, &d.camera, items);
                items = items.push(menu_item(
                    t,
                    Some(Icon::Flip),
                    "Mirror my view",
                    self.rt.mirror,
                    false,
                    rt(RtMsg::Mirror(!self.rt.mirror)),
                ));
            }
            Menu::Quality if self.rt_live() => {
                let h = self.frame_size.map_or(1080, |(_, h)| h);
                for tier in self.rt.quality_choices(h) {
                    let label = if tier == Tier::Auto {
                        self.rt.quality_label_auto()
                    } else {
                        tier_label(tier).to_owned()
                    };
                    let reason = self
                        .rt
                        .quality_options
                        .iter()
                        .find(|(o, _)| *o == tier)
                        .and_then(|(_, r)| r.clone());
                    if let Some(reason) = reason {
                        // Greyed: shown with why it cannot be picked.
                        items = items.push(
                            container(txt(format!("{label}  ·  {reason}"), t.sm, t.muted))
                                .padding([8, 10]),
                        );
                        continue;
                    }
                    items = items.push(row_item(
                        t,
                        None,
                        label,
                        String::new(),
                        self.rt.quality == tier,
                        rt(RtMsg::SetQuality(tier)),
                    ));
                }
                if self.rt.policy.max_guest_quality < Tier::Original {
                    items = items.push(
                        container(txt(
                            format!(
                                "The host limits quality to {}.",
                                tier_label(self.rt.policy.max_guest_quality)
                            ),
                            t.xs,
                            t.muted,
                        ))
                        .padding([8, 10]),
                    );
                }
            }
            _ => return None,
        }
        let width = self.win_size.width - self.rt_docked_side();
        let bottom = if self.overlay_controls() { 88.0 } else { 104.0 };
        let right = self.rt_docked_side() + if width < 720.0 { 12.0 } else { 88.0 };
        let max_height = (self.win_size.height - bottom - 56.0).max(96.0);
        let catcher = mouse_area(space().width(Length::Fill).height(Length::Fill))
            .on_press(Message::CloseMenus)
            .interaction(iced::mouse::Interaction::Idle);
        let menu = mouse_area(
            container(scrollable(items).height(Length::Shrink))
                .padding(8)
                .max_height(max_height)
                .width(312.0_f32.min(width - 24.0))
                .style(style::popover(t)),
        )
        .on_press(Message::Noop)
        .interaction(iced::mouse::Interaction::Idle);
        Some(
            stack![
                catcher,
                container(menu)
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .align_x(Alignment::End)
                    .align_y(Alignment::End)
                    .padding(Padding {
                        right,
                        bottom,
                        ..Padding::ZERO
                    }),
            ]
            .into(),
        )
    }

    /// First-run card: headphones or speakers (echo cancellation stays on either way).
    pub(super) fn headphones_prompt(&self, t: Tokens) -> Option<El<'_>> {
        if !self.rt.prompt {
            return None;
        }
        let choice = |icon: Icon, label: &'static str, answer: bool| -> El<'_> {
            button(
                container(
                    row![
                        icon.view(20.0, t.text),
                        txt(label, t.md, t.text).font(style::bold())
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center),
                )
                .center_y(Length::Fill),
            )
            .padding([0, 16])
            .height(t.ctl_h)
            .style(style::action(t, Some(t.surface_alt)))
            .on_press(rt(RtMsg::Headphones(Some(answer))))
            .into()
        };
        let card = container(
            column![
                txt("How are you listening?", t.lg, t.text).font(style::bold()),
                txt(
                    "With speakers, Kinora removes the movie and voices from your microphone so others do not hear an echo. Headphones need no processing.",
                    t.sm,
                    t.muted
                ),
                space().height(4),
                row![
                    choice(Icon::Headphones, "Headphones", true),
                    choice(Icon::Speaker, "Speakers", false),
                ]
                .spacing(8),
                button(container(txt("Ask me later", t.sm, t.muted)).center_y(Length::Fill))
                    .padding([0, 4])
                    .height(32)
                    .style(style::ghost(t))
                    .on_press(rt(RtMsg::Headphones(None))),
            ]
            .spacing(10),
        )
        .padding(20)
        .max_width(380)
        .style(style::popover(t));
        Some(
            container(card)
                .width(Length::Fill)
                .height(Length::Fill)
                .center(Length::Fill)
                .into(),
        )
    }

    /// Settings -> Audio: output device, microphone with level meter and "Test mic".
    pub(super) fn audio_tab(&self, t: Tokens) -> El<'_> {
        let d = &self.rt.devices;
        let mut col = column![
            txt("Audio", t.xl, t.text).font(style::bold()),
            txt(
                "Applies everywhere, in a room or not. Nothing is captured from the microphone until you start a test or turn it on in a room.",
                t.md,
                t.muted
            ),
        ]
        .spacing(16);
        let chips = |kind: DeviceKind, list: &'_ [DeviceInfo]| -> El<'_> {
            let chosen = self.rt.selected(kind);
            let mut r = row![chip(
                t,
                "System default",
                chosen.is_none(),
                rt(RtMsg::Pick(kind, None))
            )]
            .spacing(8);
            for dev in list {
                r = r.push(chip_owned(
                    t,
                    dev.name.clone(),
                    chosen == Some(dev.id.as_str()),
                    rt(RtMsg::Pick(kind, Some(dev.id.clone()))),
                ));
            }
            r.wrap().vertical_spacing(8).into()
        };
        col = col
            .push(txt("Output device", t.lg, t.text).font(style::bold()))
            .push(chips(DeviceKind::Output, &d.output))
            .push(txt("Microphone", t.lg, t.text).font(style::bold()))
            .push(chips(DeviceKind::Input, &d.input));
        let testing = self.rt.test_mic.is_some();
        col = col.push(
            row![
                action_filled(
                    t,
                    Icon::Mic,
                    if testing { "Stop test" } else { "Test mic" },
                    rt(RtMsg::TestMic),
                    t.surface
                ),
                container(self.level_meter(t)).width(220).center_y(36),
            ]
            .spacing(16)
            .align_y(Alignment::Center),
        );
        col = col.push(txt(
            if testing {
                "Listening for 5 seconds. Speak and watch the meter."
            } else {
                "Test mic listens for 5 seconds so you can check the level."
            },
            t.sm,
            t.muted,
        ));
        if let Some(h) = self.rt.headphones {
            col = col.push(txt(
                if h {
                    "Listening with headphones."
                } else {
                    "Listening with speakers: echo cancellation is on."
                },
                t.sm,
                t.muted,
            ));
        }
        col.into()
    }
}

fn chip_owned<'a>(t: Tokens, label: String, selected: bool, msg: Message) -> El<'a> {
    super::chip_with(
        t,
        txt(label, t.md, if selected { t.accent } else { t.text }),
        selected,
        msg,
    )
}
