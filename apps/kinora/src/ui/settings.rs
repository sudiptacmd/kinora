//! Flat Appearance controls, playback preferences and settings navigation.

use iced::widget::{button, column, container, row, scrollable, stack};
use iced::{Alignment, Color, Length, Padding};
use kinora_theme::Placement;

use super::{El, action, space, txt};
use crate::app::{App, Message, Tab};
use crate::icons::{self, Icon};
use crate::style::{self, Tokens};

impl App {
    pub(super) fn settings_view(&self, t: Tokens) -> El<'_> {
        let tabs = [
            (Tab::Appearance, "Appearance", Icon::Appearance),
            (Tab::Playback, "Playback", Icon::Play),
            (Tab::Subtitles, "Subtitles", Icon::Subtitles),
            (Tab::Together, "Watch Together", Icon::Together),
            (Tab::Privacy, "Privacy", Icon::Privacy),
        ];
        let compact = self.win_size.width < 760.0;
        let tab_button = |(tab, label, icon): (Tab, &'static str, Icon)| {
            let selected = self.tab == tab || (tab == Tab::Playback && self.tab == Tab::Shortcuts);
            let color = if selected { t.accent } else { t.text };
            button(
                row![
                    icon.view(20.0, color),
                    txt(label, t.md, color).font(if selected {
                        style::bold()
                    } else {
                        style::font()
                    }),
                ]
                .spacing(12)
                .align_y(Alignment::Center),
            )
            .padding([0, 8])
            .height(40)
            .style(style::ghost(t))
            .on_press(Message::SettingsTab(tab))
        };
        let content = match self.tab {
            Tab::Appearance => self.appearance_tab(t),
            Tab::Playback => self.playback_tab(t),
            Tab::Shortcuts => self.shortcuts_tab(t),
            Tab::Subtitles => self.subtitles_tab(t),
            Tab::Together => settings_section(
                t,
                "Watch Together",
                "Room and invite settings will be available with Watch Together.",
            ),
            Tab::Privacy => settings_section(
                t,
                "Privacy",
                "Playback history is stored on this device. Use Clear history to remove saved entries.",
            ),
        };
        let body: El<'_> = if compact {
            let mut first = row![].spacing(4);
            let mut second = row![].spacing(4);
            for (i, tab) in tabs.into_iter().enumerate() {
                if i < 3 {
                    first = first.push(tab_button(tab));
                } else {
                    second = second.push(tab_button(tab));
                }
            }
            column![first, second, space().height(24), content]
                .spacing(4)
                .into()
        } else {
            let mut nav = column![].width(232).spacing(8);
            for tab in tabs {
                nav = nav.push(tab_button(tab).width(Length::Fill));
            }
            row![nav, container(content).width(Length::Fill).max_width(960)]
                .spacing(32)
                .into()
        };
        let padding = if compact {
            Padding::from(24)
        } else {
            Padding {
                top: 56.0,
                bottom: 48.0,
                left: 40.0,
                right: 40.0,
            }
        };
        column![
            self.title_bar(t, "Settings", None, false),
            scrollable(container(body).width(Length::Fill).padding(padding)).height(Length::Fill),
        ]
        .into()
    }

    fn appearance_tab(&self, t: Tokens) -> El<'_> {
        let width = if self.win_size.width < 760.0 {
            self.win_size.width - 48.0
        } else {
            self.win_size.width - 344.0
        };
        let theme_columns = if width < 530.0 { 2 } else { 4 };
        let mut themes = column![].spacing(16);
        for chunk in self.catalog.themes.chunks(theme_columns) {
            let mut choices = row![].spacing(16).width(Length::Fill);
            for theme in chunk {
                let tokens = crate::appearance::tokens(theme, &self.cfg);
                let selected = theme.meta.id == self.cfg.theme;
                let swatch = container(row![
                    color_block(tokens.bg, 67),
                    color_block(tokens.surface_alt, 21),
                    color_block(tokens.accent, 12),
                ])
                .width(Length::Fill)
                .height(80)
                .style(style::outline(tokens.border, 1.0, 0.0));
                choices = choices.push(choice(
                    t,
                    swatch.into(),
                    theme.meta.name.as_str(),
                    selected,
                    Message::SetTheme(theme.meta.id.clone()),
                ));
            }
            for _ in chunk.len()..theme_columns {
                choices = choices.push(space().width(Length::FillPortion(1)));
            }
            themes = themes.push(choices);
        }
        let mut layouts = column![].spacing(16);
        for chunk in self.catalog.layouts.chunks(3) {
            let mut choices = row![].spacing(16).width(Length::Fill);
            for layout in chunk {
                let selected = layout.meta.id == self.cfg.layout;
                let preview = diagram(
                    t,
                    layout.window.borderless,
                    layout.controls.placement == Placement::Docked,
                );
                choices = choices.push(choice(
                    t,
                    preview,
                    layout.meta.name.as_str(),
                    selected,
                    Message::SetLayout(layout.meta.id.clone()),
                ));
            }
            for _ in chunk.len()..3 {
                choices = choices.push(space().width(Length::FillPortion(1)));
            }
            layouts = layouts.push(choices);
        }
        let motion = button(
            row![
                txt(self.motion_label(), t.md, t.text).font(style::bold()),
                Icon::ChevronDown.view(20.0, t.text),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        )
        .padding([0, 12])
        .height(t.ctl_h)
        .style(style::action(t, Some(t.surface)))
        .on_press(Message::ToggleReducedMotion);
        column![
            txt("Appearance", t.xl, t.text).font(style::bold()),
            space().height(32),
            txt("Theme", t.lg, t.text).font(style::bold()),
            space().height(16),
            themes,
            space().height(32),
            txt("Layout", t.lg, t.text).font(style::bold()),
            space().height(16),
            layouts,
            space().height(32),
            self.appearance_controls(t),
            space().height(40),
            row![
                txt("Reduced motion", t.md, t.text).width(Length::Fill),
                motion
            ]
            .align_y(Alignment::Center)
            .spacing(16),
        ]
        .width(Length::Fill)
        .into()
    }

    fn playback_tab(&self, t: Tokens) -> El<'_> {
        let quality = |label, selected, bicubic| {
            button(
                container(txt(label, t.md, if selected { t.accent } else { t.text }))
                    .center_y(Length::Fill),
            )
            .padding([0, 12])
            .height(t.ctl_h)
            .style(style::ghost(t))
            .on_press(Message::SetBicubic(bicubic))
        };
        column![
            txt("Playback", t.xl, t.text).font(style::bold()),
            txt("Video scaling", t.lg, t.text).font(style::bold()),
            txt(
                "Bicubic sharpens scaled video. Linear uses less GPU time.",
                t.sm,
                t.muted
            ),
            row![
                quality("Bicubic", self.cfg.bicubic, true),
                quality("Linear", !self.cfg.bicubic, false)
            ]
            .spacing(8),
            action(
                t,
                Icon::ChevronRight,
                "Keyboard shortcuts",
                Message::SettingsTab(Tab::Shortcuts)
            ),
        ]
        .spacing(16)
        .into()
    }

    fn shortcuts_tab(&self, t: Tokens) -> El<'_> {
        let mut keys =
            column![txt("Keyboard shortcuts", t.xl, t.text).font(style::bold())].spacing(12);
        for (key, description) in [
            ("Space", "Play or pause"),
            ("Left / Right", "Seek 5 seconds, or 60 with Shift"),
            ("Up / Down", "Volume"),
            ("F", "Full screen"),
            ("Esc", "Close the open panel or exit full screen"),
            ("M", "Mute"),
            (", / .", "Step one frame back or forward"),
            ("[ / ]", "Slower or faster by 0.1x"),
            ("\\", "Reset speed to 1x"),
            ("- / =", "Audio delay -50 or +50 ms"),
            ("Z / X", "Subtitle delay -100 or +100 ms"),
            ("V", "Cycle subtitle tracks"),
            ("B", "Cycle audio tracks"),
            (
                "N / P, PgDn / PgUp",
                "Next or previous item in the playlist",
            ),
            (
                "Ctrl+Left / Right, Shift+PgUp / PgDn",
                "Previous or next chapter",
            ),
            ("L", "Set loop start, then loop end, then clear"),
            ("S", "Save a screenshot to Pictures/Kinora"),
            (
                if cfg!(target_os = "macos") {
                    "Cmd+U"
                } else {
                    "Ctrl+U"
                },
                "Open a network URL",
            ),
            (
                if cfg!(target_os = "macos") {
                    "Cmd+T"
                } else {
                    "Ctrl+T"
                },
                "Always on top",
            ),
            (
                if cfg!(target_os = "macos") {
                    "Cmd+L"
                } else {
                    "Ctrl+L"
                },
                "Switch layout (Cinema, Classic, Mini). Works everywhere",
            ),
            ("Double-click", "Full screen"),
        ] {
            keys = keys.push(
                row![
                    txt(key, t.md, t.text).width(Length::Fixed(260.0)),
                    txt(description, t.md, t.muted)
                ]
                .spacing(12),
            );
        }
        keys.into()
    }
}

fn settings_section<'a>(t: Tokens, heading: &'a str, description: &'a str) -> El<'a> {
    column![
        txt(heading, t.xl, t.text).font(style::bold()),
        txt(description, t.md, t.muted)
    ]
    .spacing(24)
    .into()
}

fn color_block(color: Color, portion: u16) -> El<'static> {
    container(space().height(Length::Fill))
        .width(Length::FillPortion(portion))
        .height(Length::Fill)
        .style(style::fill(color, 0.0))
        .into()
}

fn choice<'a>(
    t: Tokens,
    preview: El<'a>,
    name: &'a str,
    selected: bool,
    message: Message,
) -> El<'a> {
    let mut name =
        row![txt(name, t.md, if selected { t.accent } else { t.text }).font(style::bold())]
            .align_y(Alignment::Center)
            .spacing(4);
    if selected {
        name = name.push(txt("· Selected", t.xs, t.muted).font(style::semibold()));
    }
    button(column![preview, name].spacing(8))
        .width(Length::FillPortion(1))
        .padding(0)
        .clip(true)
        .style(style::ghost(t))
        .on_press(message)
        .into()
}

fn diagram(t: Tokens, mini: bool, classic: bool) -> El<'static> {
    let render = || {
        container(icons::layout_preview())
            .width(Length::Fill)
            .height(Length::Fill)
            .clip(true)
    };
    let rail = || {
        row![color_block(t.fill, 33), color_block(t.track, 67)]
            .height(2)
            .width(Length::Fill)
    };
    let content: El<'static> = if mini {
        // Frameless: the preview fills the window, with rounded corners and no title bar.
        container(
            container(render())
                .width(Length::Fill)
                .height(Length::Fill)
                .style(style::fill(t.bg, t.r_lg))
                .clip(true),
        )
        .width(Length::Fill)
        .height(Length::Fill)
        .padding(6)
        .into()
    } else if classic {
        row![
            column![render(), container(rail()).padding(8)].width(Length::Fill),
            container(
                column![
                    container(space().width(25).height(2)).style(style::fill(t.buffer, 0.0)),
                    container(space().width(25).height(2)).style(style::fill(t.track, 0.0)),
                    container(space().width(25).height(2)).style(style::fill(t.track, 0.0)),
                ]
                .spacing(7)
            )
            .width(43)
            .height(Length::Fill)
            .padding([12, 8])
            .style(style::fill(t.surface_alt, 0.0)),
        ]
        .into()
    } else {
        stack![
            render(),
            container(rail()).align_bottom(Length::Fill).padding(8),
        ]
        .into()
    };
    container(
        container(content)
            .width(160)
            .height(84)
            .style(style::fill(t.bg, 0.0))
            .clip(true),
    )
    .height(116)
    .width(Length::Fill)
    .center_x(Length::Fill)
    .align_y(Alignment::Center)
    .style(style::fill(t.surface, 0.0))
    .into()
}
