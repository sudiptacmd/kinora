//! Overlays for Wave 2B: open-URL dialog, "Resumed at" toast and the buffering badge.

use iced::widget::{Stack, button, column, container, mouse_area, row, text_input};
use iced::{Alignment, Length, Padding};

use super::{ibtn, space, txt};
use crate::app::{App, ExtraMsg, Message, View, fmt_time};
use crate::icons::Icon;
use crate::style::{self, Tokens};

impl App {
    pub(super) fn extra_layers<'a>(
        &'a self,
        t: Tokens,
        mut layers: Stack<'a, Message>,
    ) -> Stack<'a, Message> {
        if self.view == View::Player && self.ex.buffering {
            // Bottom centre of the video area, above the transport: camera tiles live at the
            // edges and top, the panel on the right.
            layers = layers.push(
                container(
                    container(txt("Buffering...", t.sm, t.text).font(style::bold()))
                        .padding([6, 12])
                        .style(style::fill(t.surface, t.r_lg)),
                )
                .width(Length::Fill)
                .height(Length::Fill)
                .align_x(Alignment::Center)
                .align_y(Alignment::End)
                .padding(Padding {
                    bottom: 120.0,
                    right: self.panel_inset(),
                    ..Padding::ZERO
                }),
            );
        }
        if let Some((pos, _)) = self.ex.resume_toast
            && self.view == View::Player
        {
            let card = container(
                row![
                    txt(format!("Resumed at {}", fmt_time(pos)), t.sm, t.text),
                    txt("·", t.sm, t.muted),
                    button(txt("Start over", t.sm, t.accent).font(style::bold()))
                        .padding([2, 4])
                        .style(style::ghost(t))
                        .on_press(Message::Extra(ExtraMsg::ResumeStartOver)),
                    ibtn(
                        t,
                        Icon::Close,
                        "Dismiss",
                        Message::Extra(ExtraMsg::ResumeDismiss),
                        false
                    ),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            )
            .padding([2, 8])
            .style(style::fill(t.surface, t.r_sm));
            layers = layers.push(
                container(card)
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .align_x(Alignment::Start)
                    .align_y(Alignment::End)
                    .padding(Padding {
                        left: 24.0,
                        bottom: 112.0,
                        ..Padding::ZERO
                    }),
            );
        }
        if let Some(dialog) = &self.ex.url_dialog {
            let mut body = column![
                txt("Open URL", t.lg, t.text).font(style::bold()),
                txt("http, https (HLS, DASH), rtsp, rtmp or srt", t.sm, t.muted),
                text_input("https://example.com/stream.m3u8", &dialog.input)
                    .font(style::font())
                    .id(crate::app::URL_INPUT_ID)
                    .on_input(|s| Message::Extra(ExtraMsg::UrlInput(s)))
                    .on_submit(Message::Extra(ExtraMsg::UrlSubmit))
                    .size(t.md)
                    .padding(10)
                    .style(style::composer(t)),
            ]
            .spacing(8);
            if let Some(error) = dialog.error {
                body = body.push(txt(error, t.sm, t.danger));
            }
            body = body.push(
                row![
                    space().width(Length::Fill),
                    button(container(txt("Cancel", t.md, t.text)).center_y(Length::Fill))
                        .padding([0, 12])
                        .height(t.ctl_h)
                        .style(style::ghost(t))
                        .on_press(Message::Extra(ExtraMsg::UrlCancel)),
                    button(
                        container(txt("Open", t.md, t.accent_text).font(style::bold()))
                            .center_y(Length::Fill)
                    )
                    .padding([0, 16])
                    .height(t.ctl_h)
                    .style(style::primary(t))
                    .on_press(Message::Extra(ExtraMsg::UrlSubmit)),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            );
            let card = mouse_area(
                container(body)
                    .padding(20)
                    .max_width(480)
                    .width(Length::Fill)
                    .style(style::popover(t)),
            )
            .on_press(Message::Noop);
            let dim = mouse_area(
                container(space())
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .style(style::fill(style::alpha(t.bg, 0.6), 0.0)),
            )
            .on_press(Message::Extra(ExtraMsg::UrlCancel));
            layers = layers
                .push(dim)
                .push(container(card).center(Length::Fill).padding(24));
        }

        layers
    }
}
