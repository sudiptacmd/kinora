//! Settings -> Appearance: accent colour and UI font controls.

use iced::widget::{button, column, container, row, text_input};
use iced::{Alignment, Border, Color, Length};

use super::{El, space, txt};
use crate::app::{App, AppearanceMsg as Msg, Message};
use crate::appearance::{self, FontChoice, PRESETS};
use crate::style::{self, Tokens};

const SWATCH: f32 = 32.0;

fn color(c: kinora_theme::Rgba) -> Color {
    let [r, g, b, a] = c.to_f32();
    Color { r, g, b, a }
}

/// A round colour button; `selected` draws a ring in the text colour.
fn swatch<'a>(t: Tokens, fill: Color, selected: bool, msg: Message) -> El<'a> {
    button(space())
        .width(SWATCH)
        .height(SWATCH)
        .padding(0)
        .style(move |_, status| {
            let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
            button::Style {
                background: Some(fill.into()),
                border: Border::default()
                    .rounded(SWATCH / 2.0)
                    .width(if selected || hovered { 3.0 } else { 1.0 })
                    .color(if selected {
                        t.text
                    } else if hovered {
                        t.muted
                    } else {
                        t.border
                    }),
                ..button::Style::default()
            }
        })
        .on_press(msg)
        .into()
}

impl App {
    pub(super) fn appearance_controls(&self, t: Tokens) -> El<'_> {
        let theme = self.catalog.theme(&self.cfg.theme);
        let current = appearance::accent_of(&self.cfg);
        let fitted = |c| match theme {
            Some(theme) => appearance::fit_accent(c, theme),
            None => c,
        };

        // Accent: theme default, presets, then a custom hex.
        let default_accent = theme.map_or(t.accent, |th| color(th.color.accent));
        let mut presets = row![
            swatch(
                t,
                default_accent,
                current.is_none(),
                Message::Appearance(Msg::Accent(None))
            ),
            txt("Theme default", t.sm, t.muted),
            space().width(12),
        ]
        .spacing(8)
        .align_y(Alignment::Center);
        for (_, hex) in PRESETS {
            let Some(c) = appearance::parse_hex(hex) else {
                continue;
            };
            presets = presets.push(swatch(
                t,
                color(fitted(c)),
                current == Some(c),
                Message::Appearance(Msg::Accent(Some(hex.to_owned()))),
            ));
        }
        let typed = self.ap.hex.trim();
        let invalid = !typed.is_empty() && appearance::parse_hex(typed).is_none();
        let preview = match appearance::parse_hex(typed).or(current) {
            Some(c) => color(fitted(c)),
            None => t.surface_alt,
        };
        let hex = text_input("#RRGGBB", &self.ap.hex)
            .font(style::font())
            .size(t.md)
            .padding([8, 12])
            .width(140)
            .style(style::composer(t))
            .on_input(|v| Message::Appearance(Msg::Hex(v)));
        let mut custom = row![
            txt("Custom", t.md, t.text).width(Length::Fixed(64.0)),
            container(space())
                .width(SWATCH)
                .height(SWATCH)
                .style(
                    move |_| container::Style::default().background(preview).border(
                        Border::default()
                            .rounded(SWATCH / 2.0)
                            .width(1.0)
                            .color(t.border)
                    )
                ),
            hex,
        ]
        .spacing(12)
        .align_y(Alignment::Center);
        if invalid {
            custom = custom.push(txt("Use a hex colour like #22C55E", t.sm, t.danger));
        }

        // Font: each option is drawn in its own face.
        let current_font = appearance::font_choice();
        let mut fonts = row![].spacing(12);
        for choice in FontChoice::ALL {
            let selected = choice == current_font;
            let face = choice.font(iced::font::Weight::Bold);
            fonts = fonts.push(
                button(
                    txt(
                        choice.label(),
                        t.md,
                        if selected { t.accent } else { t.text },
                    )
                    .font(face),
                )
                .padding([0, 16])
                .height(t.ctl_h)
                .style(move |th, status| {
                    let mut s = style::action(t, Some(t.surface))(th, status);
                    s.border = Border::default()
                        .rounded(t.r_sm)
                        .width(if selected { 2.0 } else { 1.0 })
                        .color(if selected { t.accent } else { t.border });
                    s
                })
                .on_press(Message::Appearance(Msg::Font(choice))),
            );
        }

        column![
            txt("Accent colour", t.lg, t.text).font(style::bold()),
            space().height(16),
            presets.wrap(),
            space().height(12),
            custom,
            space().height(32),
            txt("Font", t.lg, t.text).font(style::bold()),
            space().height(16),
            fonts.wrap(),
        ]
        .width(Length::Fill)
        .into()
    }
}
