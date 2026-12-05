//! Shared shell, Home and component styling.

mod appearance;
mod devices;
mod extra;
mod frame;
pub(crate) mod keybinds;
mod photo;
mod player;
mod settings;
mod subsearch;
mod subtitles;
pub(crate) mod tiles;
mod together;
mod tracks;

use iced::widget::{
    Space, button, column, container, mouse_area, row, scrollable, stack, text, tooltip,
};
use iced::{Alignment, Border, Color, Element, Length, Padding};

use crate::app::{App, Message, View, fmt_time};
use crate::icons::{self, Icon};
use crate::keymap::Action;
use crate::style::{self, Tokens};

type El<'a> = Element<'a, Message>;

const PANEL_W: f32 = 320.0;
const HEADER_H: f32 = 56.0;

fn txt<'a>(value: impl text::IntoFragment<'a>, size: f32, color: Color) -> iced::widget::Text<'a> {
    text(value).size(size).color(color).font(style::font())
}

fn space() -> Space {
    Space::new()
}

fn with_tip<'a>(
    t: Tokens,
    child: El<'a>,
    label: impl text::IntoFragment<'a>,
    position: tooltip::Position,
) -> El<'a> {
    tooltip(
        child,
        container(txt(label, t.sm, t.text))
            .padding([4, 8])
            .style(style::fill(t.surface, t.r_sm)),
        position,
    )
    .gap(6)
    .into()
}

fn ibtn<'a>(
    t: Tokens,
    icon: Icon,
    label: impl text::IntoFragment<'a>,
    msg: Message,
    active: bool,
) -> El<'a> {
    icon_button(t, icon, label, Some(msg), active, tooltip::Position::Top)
}

fn icon_button<'a>(
    t: Tokens,
    icon: Icon,
    label: impl text::IntoFragment<'a>,
    message: Option<Message>,
    active: bool,
    position: tooltip::Position,
) -> El<'a> {
    let color = if message.is_none() {
        style::alpha(t.muted, 0.55)
    } else if active {
        t.accent
    } else {
        t.text
    };
    let child = button(container(icon.view(20.0, color)).center(Length::Fill))
        .padding(0)
        .width(t.ctl_h)
        .height(t.ctl_h)
        .style(style::ghost(t))
        .on_press_maybe(message);
    with_tip(t, child.into(), label, position)
}

fn action<'a>(t: Tokens, icon: Icon, label: &'a str, msg: Message) -> El<'a> {
    action_on(t, icon, label, msg, None)
}

/// Like `action`, with a resting background so the button's edge lines up with the text above
/// it in a left-aligned column (panels, settings).
fn action_filled<'a>(t: Tokens, icon: Icon, label: &'a str, msg: Message, on: Color) -> El<'a> {
    action_on(t, icon, label, msg, Some(on))
}

fn action_on<'a>(
    t: Tokens,
    icon: Icon,
    label: &'a str,
    msg: Message,
    base: Option<Color>,
) -> El<'a> {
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
    .padding([0, 12])
    .height(t.ctl_h)
    .style(style::action(t, base))
    .on_press(msg)
    .into()
}

/// A pill choice (segmented-control style): a hairline border, and an accent ring when selected.
pub(super) fn chip<'a>(t: Tokens, label: &'a str, selected: bool, msg: Message) -> El<'a> {
    chip_with(
        t,
        txt(label, t.md, if selected { t.accent } else { t.text }),
        selected,
        msg,
    )
}

pub(super) fn chip_with<'a>(
    t: Tokens,
    label: iced::widget::Text<'a>,
    selected: bool,
    msg: Message,
) -> El<'a> {
    button(container(label).center_y(Length::Fill))
        .padding([0, 16])
        .height(t.ctl_h)
        .style(move |th, status| {
            let mut s = style::action(t, Some(t.surface))(th, status);
            s.border = Border::default()
                .rounded(t.r_sm)
                .width(if selected { 2.0 } else { 1.0 })
                .color(if selected {
                    t.accent
                } else {
                    style::alpha(t.text, 0.12)
                });
            s
        })
        .on_press(msg)
        .into()
}

fn pin_icon(pinned: bool) -> Icon {
    if pinned { Icon::Pinned } else { Icon::Pin }
}

impl App {
    /// `Always on top (Ctrl+T)`, with whatever key the user has bound.
    fn pin_tip(&self, pinned: bool) -> String {
        let text = if pinned {
            "Always on top: on"
        } else {
            "Always on top"
        };
        self.keymap.tip(text, Action::AlwaysOnTop)
    }
}

/// Poster frame when one is cached, otherwise the icon placeholder.
fn media_thumb(
    t: Tokens,
    poster: Option<&iced::widget::image::Handle>,
    icon: Icon,
    width: f32,
    height: f32,
) -> El<'static> {
    match poster {
        Some(handle) => iced::widget::image(handle.clone())
            .width(width)
            .height(height)
            .content_fit(iced::ContentFit::Cover)
            .border_radius(t.r_sm)
            .into(),
        None => container(icon.view(20.0, t.muted))
            .center_x(width)
            .center_y(height)
            .style(style::fill(t.surface_alt, t.r_sm))
            .into(),
    }
}

impl App {
    /// Width of the docked Watch Together panel on the window's right edge (0 when closed or floating).
    pub(super) fn panel_inset(&self) -> f32 {
        if self.view == View::Player
            && self.together_open
            && !self.settings_open
            && self.win_size.width >= 800.0
        {
            PANEL_W
        } else {
            0.0
        }
    }

    /// The panel is open but narrow windows float it over the video.
    pub(super) fn panel_floating(&self) -> bool {
        self.view == View::Player
            && self.together_open
            && !self.settings_open
            && self.win_size.width < 800.0
    }

    pub fn view(&self) -> El<'_> {
        let t = self.tokens;
        let pip = self.frameless() && !self.fullscreen && !self.maximized;
        let body = if self.settings_open {
            self.settings_view(t)
        } else {
            match self.view {
                View::Home => self.home_view(t),
                View::Player => self.player_view(t),
                View::Photo => self.photo_view(t),
            }
        };
        let radius = if pip { t.r_lg } else { 0.0 };
        let body = container(body)
            .width(Length::Fill)
            .height(Length::Fill)
            .clip(true);
        let body = if self.video_clears_window() {
            body
        } else {
            body.style(style::fill(t.bg, radius))
        };
        let mut layers = stack![body];
        if let Some(tiles) = self.tiles_layer(t) {
            layers = layers.push(tiles);
        }
        if let Some(strip) = self.mini_strip(t) {
            layers = layers.push(strip);
        }
        if self.view == View::Player && !self.settings_open {
            if let Some(menu) = self.popup_above_tiles(t) {
                layers = layers.push(menu);
            }
            if let Some(menu) = self.tile_menu_layer(t) {
                layers = layers.push(menu);
            }
            if let Some(menu) = self.rt_menu_layer(t) {
                layers = layers.push(menu);
            }
            if let Some(card) = self.headphones_prompt(t) {
                layers = layers.push(card);
            }
        }
        if self.prewarm_video && self.view != View::Player {
            // Prepare the retained shader pipeline without a frame or plane textures.
            let video =
                kinora_render::widget::VideoProgram::new(None, 0, kinora_render::Scaling::Linear);
            layers = layers.push(iced::widget::shader(video).width(1).height(1));
        }
        if self.decoder_failed() && !self.settings_open {
            let retry = button(txt("Retry", t.md, t.text))
                .padding([8, 16])
                .style(style::ghost(t))
                .on_press(Message::RetryDecoder);
            layers = layers.push(
                container(
                    container(
                        row![
                            txt(self.home_error.as_deref().unwrap_or_default(), t.md, t.text),
                            retry,
                        ]
                        .spacing(12)
                        .align_y(Alignment::Center),
                    )
                    .padding(12)
                    .style(style::fill(t.surface, t.r_sm)),
                )
                .center(Length::Fill),
            );
        } else if let Some((msg, _)) = &self.toast {
            // Toasts belong to the video area: the Watch Together panel covers the window's
            // right edge (docked, or floating over a narrow window).
            // With the panel open camera tiles sit at the video's right edge: the toast goes top left.
            let floating = self.panel_floating() || self.panel_inset() > 0.0;
            layers = layers.push(
                container(
                    container(
                        row![
                            txt(msg.as_str(), t.sm, t.text).width(Length::Fill),
                            ibtn(
                                t,
                                Icon::Close,
                                "Dismiss",
                                Message::Toast(String::new()),
                                false
                            ),
                        ]
                        .align_y(Alignment::Center)
                        .spacing(8),
                    )
                    .padding([4, 8])
                    .max_width(320)
                    .style(style::fill(t.surface, t.r_sm)),
                )
                .width(Length::Fill)
                .align_x(if floating {
                    Alignment::Start
                } else {
                    Alignment::End
                })
                .padding(Padding {
                    top: HEADER_H + 8.0,
                    right: if floating { 0.0 } else { 16.0 },
                    left: if floating { 16.0 } else { 0.0 },
                    ..Padding::ZERO
                }),
            );
        }
        if self.view == View::Player && !self.settings_open {
            for layer in self.together_layers(self.win_size.width - PANEL_W) {
                layers = layers.push(layer);
            }
        }
        layers = self.extra_layers(t, layers);
        layers = self.photo_layers(t, layers);
        if let Some(grips) = self.resize_grips() {
            layers = layers.push(grips);
        }
        layers.into()
    }

    fn title_bar<'a>(
        &'a self,
        t: Tokens,
        title: &'a str,
        extra: Option<El<'a>>,
        overlay: bool,
    ) -> El<'a> {
        let inset = if self.win_size.width < 720.0 {
            12.0
        } else {
            24.0
        };
        let mut label = row![
            icons::mark(22.0, t.accent),
            txt(title, t.md, t.text)
                .font(style::bold())
                .wrapping(text::Wrapping::None),
        ]
        .spacing(12)
        .align_y(Alignment::Center)
        .clip(true);
        if overlay
            && self.win_size.width >= 720.0
            && let Some(chapter) = self.chapter(self.position)
        {
            label = label
                .push(txt("·", t.sm, t.muted))
                .push(txt(chapter, t.sm, t.muted).wrapping(text::Wrapping::None));
        }
        let label = container(label).width(Length::Fill).clip(true);
        let down = |icon, tip: String, message, active| {
            icon_button(
                t,
                icon,
                tip,
                Some(message),
                active,
                tooltip::Position::Bottom,
            )
        };
        let pinned = self.is_pinned();
        let mut controls = row![].spacing(4).align_y(Alignment::Center);
        if let Some(extra) = extra {
            controls = controls.push(extra);
        }
        if self.settings_open {
            controls = controls.push(down(
                Icon::Close,
                "Close settings".into(),
                Message::OpenSettings(false),
                false,
            ));
        } else {
            controls = controls.push(down(
                pin_icon(pinned),
                self.pin_tip(pinned),
                Message::TogglePin,
                pinned,
            ));
            if !self.fullscreen && !self.decorated {
                controls = controls
                    .push(down(
                        Icon::Minimize,
                        "Minimize".into(),
                        Message::WinMinimize,
                        false,
                    ))
                    .push(if self.maximized {
                        down(
                            Icon::Restore,
                            "Restore window".into(),
                            Message::WinMaximize,
                            false,
                        )
                    } else {
                        down(
                            Icon::Maximize,
                            "Maximize".into(),
                            Message::WinMaximize,
                            false,
                        )
                    })
                    .push(down(
                        Icon::Close,
                        "Close window".into(),
                        Message::WinClose,
                        false,
                    ));
            }
        }
        let bar = container(row![label, controls].spacing(16).align_y(Alignment::Center))
            .width(Length::Fill)
            .height(if overlay { 64.0 } else { HEADER_H })
            .align_y(Alignment::Center)
            .padding([0.0, inset]);
        if self.decorated || self.fullscreen {
            bar.into()
        } else {
            mouse_area(bar)
                .on_press(Message::WinDrag)
                .on_double_click(Message::WinMaximize)
                .into()
        }
    }

    fn home_view(&self, t: Tokens) -> El<'_> {
        let intro = column![
            icons::mark(72.0, t.accent),
            space().height(16),
            txt("Kinora", t.xl, t.text).font(style::bold()),
            space().height(8),
            txt(
                if self.file_hover {
                    "Drop to play"
                } else {
                    "Drop a media file here"
                },
                t.md,
                t.muted
            ),
            space().height(24),
            button(
                container(
                    row![
                        Icon::FolderOpen.view(20.0, t.accent_text),
                        txt("Open file", t.md, t.accent_text).font(style::bold()),
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center)
                )
                .center_y(Length::Fill)
            )
            .padding([0, 16])
            .height(t.ctl_h)
            .style(style::primary(t))
            .on_press(Message::PickFile),
            space().height(8),
            row![
                action(
                    t,
                    Icon::Url,
                    "Open URL",
                    Message::Extra(crate::app::ExtraMsg::ShowUrl)
                ),
                action(t, Icon::Together, "Join a room", Message::ToggleTogether),
            ]
            .spacing(8),
        ]
        .align_x(Alignment::Center);
        let mut content = column![intro]
            .align_x(Alignment::Center)
            .width(Length::Fill);
        if let Some(error) = &self.home_error {
            content = content.push(container(txt(error.as_str(), t.sm, t.danger)).padding([8, 0]));
        }
        if !self.recents.is_empty() {
            let mut recent = column![
                row![
                    txt("Recent media", t.lg, t.text).font(style::bold()),
                    space().width(Length::Fill),
                    button(txt("Clear history", t.sm, t.muted))
                        .padding(4)
                        .style(style::ghost(t))
                        .on_press(Message::ClearRecent),
                ]
                .align_y(Alignment::Center),
                space().height(8),
            ]
            .width(Length::Fill)
            .spacing(4);
            for (i, entry) in self.recents.iter().take(5).enumerate() {
                let detail = if entry.pos > 0 {
                    format!("Resume at {}", fmt_time(entry.pos))
                } else if entry.duration > 0 {
                    fmt_time(entry.duration)
                } else {
                    String::new()
                };
                recent = recent.push(
                    button(
                        container(
                            row![
                                media_thumb(
                                    t,
                                    self.posters.get(&entry.path),
                                    Icon::Film,
                                    72.0,
                                    40.5
                                ),
                                with_tip(
                                    t,
                                    container(
                                        txt(entry.title.as_str(), t.md, t.text)
                                            .font(style::semibold())
                                            .wrapping(text::Wrapping::None),
                                    )
                                    .width(Length::Fill)
                                    .clip(true)
                                    .into(),
                                    entry.title.as_str(),
                                    tooltip::Position::Top,
                                ),
                                txt(detail, t.sm, t.muted),
                                Icon::ChevronRight.view(20.0, t.muted),
                            ]
                            .spacing(16)
                            .align_y(Alignment::Center),
                        )
                        .center_y(Length::Fill),
                    )
                    .padding(Padding {
                        left: 0.0,
                        right: 8.0,
                        ..Padding::ZERO
                    })
                    .width(Length::Fill)
                    .height(64)
                    .clip(true)
                    .style(style::ghost(t))
                    .on_press(Message::OpenRecent(i)),
                );
            }
            content = content.push(space().height(64)).push(recent);
        }
        let top = ((self.win_size.height - 682.0) * 0.5).max(54.0);
        let content = container(content).max_width(512).width(Length::Fill);
        let content = scrollable(container(content).center_x(Length::Fill).padding(Padding {
            top,
            bottom: 40.0,
            left: 24.0,
            right: 24.0,
        }))
        .height(Length::Fill);
        let settings = icon_button(
            t,
            Icon::Settings,
            "Settings",
            Some(Message::OpenSettings(true)),
            false,
            tooltip::Position::Bottom,
        );
        let header = if self.decorated {
            self.title_bar(t, "Kinora", Some(settings), false)
        } else {
            self.title_bar(t, self.title_text(), Some(settings), false)
        };
        let main: El<'_> = if self.together_open {
            self.with_panel(
                content.into(),
                self.together_panel(t),
                PANEL_W,
                self.win_size.width >= 800.0,
                false,
                Message::ToggleTogether,
            )
        } else {
            content.into()
        };
        let body = column![header, main];
        if self.file_hover {
            container(body)
                .style(style::outline(t.focus, 2.0, t.r_sm))
                .into()
        } else {
            body.into()
        }
    }
}
