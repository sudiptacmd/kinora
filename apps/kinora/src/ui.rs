//! View code: home, player (cinema/classic/mini), panels, menus, settings.

use iced::widget::{
    Space, button, canvas, column, container, mouse_area, row, scrollable, shader, slider, stack, text, tooltip,
};
use iced::{Alignment, Element, Length, Padding, mouse, window};
use kinora_core::Micros;
use kinora_render::{Scaling, widget::VideoProgram};
use kinora_theme::{Placement, TitleBar};

use crate::app::{App, Menu, Message, Tab, View, fmt_time};
use crate::icons::{self, Icon};
use crate::seek::Seek;
use crate::style::{self, Tokens, alpha};

type El<'a> = Element<'a, Message>;

const CARD_H: f32 = 100.0;
const PANEL_W: f32 = 320.0;
const RATES: [f64; 6] = [0.5, 0.75, 1.0, 1.25, 1.5, 2.0];

fn txt<'a>(s: impl text::IntoFragment<'a>, size: f32, color: iced::Color) -> iced::widget::Text<'a> {
    text(s).size(size).color(color)
}

fn semibold() -> iced::Font {
    iced::Font { weight: iced::font::Weight::Semibold, ..iced::Font::DEFAULT }
}

fn space() -> Space {
    Space::new()
}

/// Icon-only button with a hover/focus label.
fn ibtn<'a>(t: Tokens, icon: Icon, tip: &'a str, msg: Message, active: bool) -> El<'a> {
    ibtn_sized(t, icon, 40.0, 20.0, tip, msg, active)
}

fn ibtn_sized<'a>(t: Tokens, icon: Icon, bsize: f32, isize: f32, tip: &'a str, msg: Message, active: bool) -> El<'a> {
    let color = if active { t.accent } else { t.text };
    let b = button(container(icon.view(isize, color)).center(Length::Fill))
        .padding(0)
        .width(Length::Fixed(bsize))
        .height(Length::Fixed(bsize))
        .style(style::ghost(t, active, t.r_sm))
        .on_press(msg);
    with_tip(t, b.into(), tip)
}

fn with_tip<'a>(t: Tokens, content: El<'a>, tip: &'a str) -> El<'a> {
    tooltip(
        content,
        container(txt(tip, t.sm, t.text)).padding([4, 8]).style(style::surface(t, t.r_sm)),
        tooltip::Position::Top,
    )
    .gap(6)
    .into()
}

fn menu_row<'a>(
    t: Tokens,
    icon: Option<Icon>,
    label: String,
    trailing: Option<String>,
    checked: bool,
    msg: Message,
) -> El<'a> {
    let lead: El<'a> = match icon {
        Some(i) => i.view(16.0, t.text).into(),
        None => space().width(16).into(),
    };
    let mut r = row![lead, txt(label, t.md, t.text).width(Length::Fill)].spacing(12).align_y(Alignment::Center);
    if let Some(s) = trailing {
        r = r.push(txt(s, t.sm, t.muted));
    }
    if checked {
        r = r.push(Icon::Check.view(16.0, t.accent));
    }
    button(r)
        .padding([0, 12])
        .width(Length::Fill)
        .height(Length::Fixed(40.0))
        .style(style::ghost(t, false, t.r_sm))
        .on_press(msg)
        .into()
}

fn heading<'a>(t: Tokens, s: &'a str) -> El<'a> {
    container(txt(s, t.xs, t.muted)).padding(Padding { top: 8.0, left: 12.0, bottom: 4.0, right: 12.0 }).into()
}

impl App {
    pub fn view(&self) -> El<'_> {
        let t = self.tokens;
        let pip = self.pip();
        let radius = if pip && !self.fullscreen { t.r_lg } else { 0.0 };
        let body: El<'_> = if self.settings_open {
            self.settings_view(t)
        } else {
            match self.view {
                View::Home => self.home_view(t),
                View::Player => self.player_view(t),
                View::Photo => self.photo_view(t),
            }
        };
        // Integrated title bar on non-player screens (the player draws its own overlay/hover chrome).
        let needs_bar = !self.decorated && !self.fullscreen && (self.settings_open || self.view != View::Player);
        let body: El<'_> = if needs_bar {
            let bar = self.title_bar(t, true);
            column![bar, container(body).height(Length::Fill)].into()
        } else {
            body
        };
        let mut layers = stack![container(body).width(Length::Fill).height(Length::Fill).style(style::page(t, radius)).clip(true)];
        if let Some((msg, _)) = &self.toast {
            layers = layers.push(
                container(
                    container(
                        row![txt(msg.clone(), t.sm, t.text), button(Icon::Close.view(14.0, t.text)).padding(4).style(style::ghost(t, false, t.r_sm)).on_press(Message::Toast(String::new()))]
                            .spacing(8)
                            .align_y(Alignment::Center),
                    )
                    .padding(12)
                    .max_width(320)
                    .style(style::surface(t, t.r_md)),
                )
                .width(Length::Fill)
                .align_x(Alignment::Center)
                .padding(Padding { top: 52.0, ..Padding::ZERO }),
            );
        }
        layers.into()
    }

    // ---- title bar -------------------------------------------------------------------------

    /// 36 px integrated title bar. `solid`: opaque page background, otherwise translucent overlay.
    fn title_bar(&self, t: Tokens, solid: bool) -> El<'_> {
        let mut r = row![
            container(icons::mark(18.0, t.accent)).padding([0, 12]),
            txt(self.title_text(), t.sm, t.text).font(semibold()),
            space().width(Length::Fill),
        ]
        .align_y(Alignment::Center)
        .height(Length::Fixed(36.0));
        let b = 36.0;
        r = r.push(ibtn_sized(t, Icon::Pin, b, 16.0, if self.is_pinned() { "Always on top: on (Ctrl+T)" } else { "Always on top (Ctrl+T)" }, Message::TogglePin, self.is_pinned()));
        r = r.push(ibtn_sized(t, Icon::Gear, b, 16.0, "Settings", Message::OpenSettings(true), false));
        if !self.fullscreen {
            r = r.push(ibtn_sized(t, Icon::Minimize, b, 16.0, "Minimize", Message::WinMinimize, false));
            r = r.push(ibtn_sized(t, Icon::Maximize, b, 14.0, "Maximize", Message::WinMaximize, false));
            let close = button(container(Icon::Close.view(16.0, t.text)).center(Length::Fill))
                .padding(0)
                .width(Length::Fixed(b + 8.0))
                .height(Length::Fixed(b))
                .style(style::ghost_danger(t, 0.0))
                .on_press(Message::WinClose);
            r = r.push(with_tip(t, close.into(), "Close"));
        }
        let bg = if solid { t.bg } else { t.overlay };
        mouse_area(container(r).width(Length::Fill).style(style::scrim(bg)))
            .on_press(Message::WinDrag)
            .on_double_click(Message::WinMaximize)
            .into()
    }

    // ---- home --------------------------------------------------------------------------------

    fn home_view(&self, t: Tokens) -> El<'_> {
        let mut col = column![
            icons::mark(96.0, t.accent),
            txt("Kinora", t.xl, t.text).font(semibold()),
            txt(if self.file_hover { "Drop to play" } else { "Drop a media file here" }, t.md, t.muted),
            button(
                row![Icon::FolderOpen.view(20.0, t.accent_text), txt("Open file", t.md, t.accent_text).font(semibold())]
                    .spacing(8)
                    .align_y(Alignment::Center)
            )
            .padding([0, 20])
            .height(Length::Fixed(t.ctl_h + 4.0))
            .style(style::primary(t, t.r_md))
            .on_press(Message::PickFile),
        ]
        .spacing(16)
        .align_x(Alignment::Center);
        if let Some(e) = &self.home_error {
            col = col.push(
                row![Icon::Close.view(14.0, t.danger), txt(e.clone(), t.sm, t.danger)].spacing(6).align_y(Alignment::Center),
            );
        }
        let soon = |icon: Icon, label: &'static str, msg: &'static str| -> El<'_> {
            button(row![icon.view(18.0, t.muted), txt(label, t.md, t.muted)].spacing(8).align_y(Alignment::Center))
                .padding([0, 12])
                .height(Length::Fixed(t.ctl_h))
                .style(style::ghost(t, false, t.r_sm))
                .on_press(Message::Toast(msg.into()))
                .into()
        };
        col = col.push(
            row![
                soon(Icon::Link, "Open URL", "Network streams arrive in a later release."),
                soon(Icon::Users, "Join a room", "Watch Together arrives in a later release."),
            ]
            .spacing(24),
        );
        if !self.recents.is_empty() {
            let mut list = column![container(txt("Recent", t.sm, t.muted)).padding([0, 12])].spacing(2).width(Length::Fill);
            for (i, r) in self.recents.iter().take(6).enumerate() {
                let sub = if r.pos > 0 {
                    format!("{} / {}", fmt_time(r.pos), fmt_time(r.duration))
                } else if r.duration > 0 {
                    fmt_time(r.duration)
                } else {
                    String::new()
                };
                list = list.push(
                    button(
                        row![
                            Icon::FileVideo.view(18.0, t.muted),
                            txt(r.title.clone(), t.md, t.text).width(Length::Fill),
                            txt(sub, t.sm, t.muted)
                        ]
                        .spacing(12)
                        .align_y(Alignment::Center),
                    )
                    .padding([0, 12])
                    .width(Length::Fill)
                    .height(Length::Fixed(t.ctl_h))
                    .style(style::ghost(t, false, t.r_sm))
                    .on_press(Message::OpenRecent(i)),
                );
            }
            col = col.push(container(list).max_width(520).padding(Padding { top: 24.0, ..Padding::ZERO }));
        }
        let ring = if self.file_hover { t.focus } else { iced::Color::TRANSPARENT };
        let inner = container(scrollable(container(col).center_x(Length::Fill).padding(32)).width(Length::Fill).height(Length::Fill))
            .center_y(Length::Fill)
            .style(style::outline(ring, 2.0, t.r_lg));
        container(inner).padding(8).into()
    }

    // ---- player ------------------------------------------------------------------------------

    fn photo_view(&self, t: Tokens) -> El<'_> {
        let content: El<'_> = if let Some(photo) = &self.photo {
            iced::widget::image(photo.clone())
                .width(Length::Fill)
                .height(Length::Fill)
                .content_fit(iced::ContentFit::Contain)
                .into()
        } else {
            let label = self.home_error.as_deref().unwrap_or("Loading photo…");
            container(txt(label, t.md, t.text)).center(Length::Fill).into()
        };
        let controls = row![
            button("Open…").on_press(Message::PickFile),
            button("←").on_press_maybe((self.photo_index > 0).then_some(Message::Prev)),
            button("→").on_press_maybe((self.photo_index + 1 < self.photo_paths.len()).then_some(Message::Next)),
        ]
        .spacing(8)
        .padding(8);
        column![container(content).width(Length::Fill).height(Length::Fill), controls].into()
    }

    fn video(&self) -> El<'_> {
        let scaling = if self.cfg.bicubic { Scaling::Bicubic } else { Scaling::Linear };
        let r = if self.pip() && !self.fullscreen { self.tokens.r_lg } else { 0.0 };
        shader(VideoProgram::new(self.frame.clone(), self.frame_serial, scaling).with_corner_radius(r))
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }

    fn player_view(&self, t: Tokens) -> El<'_> {
        if self.pip() {
            return self.pip_view(t);
        }
        let a = self.chrome_alpha();
        let show = a > 0.01;
        let ft = t.faded(a);
        let hidden_playing = !show && self.playing();
        let video = mouse_area(self.video())
            .on_press(Message::TogglePause)
            .on_double_click(Message::ToggleFullscreen)
            .interaction(if hidden_playing { mouse::Interaction::Hidden } else { mouse::Interaction::default() });

        // Side panel (Watch Together has priority over the playlist).
        let side_w = if self.together_open || (self.sidebar_open && self.layout().sidebar.enabled && !self.fullscreen) {
            if self.together_open { PANEL_W } else { self.layout().sidebar.width as f32 }
        } else {
            0.0
        };
        let docked_side = side_w > 0.0 && self.win_size.width - side_w >= 480.0;
        let main_w = if docked_side { self.win_size.width - side_w } else { self.win_size.width };

        let overlay = self.overlay_controls();
        let inset = if self.win_size.width < 640.0 { 12.0 } else { 16.0 };
        let mut area = stack![video];
        let bottom_pad;
        if overlay {
            bottom_pad = inset + CARD_H + 8.0;
            if show {
                let l = self.layout();
                if l.controls.show_title && (l.window.title_bar == TitleBar::Integrated || self.fullscreen) {
                    area = area.push(container(self.title_bar(ft, false)).width(Length::Fill).align_y(Alignment::Start));
                }
                let card_w = (main_w - 2.0 * inset).min(1120.0);
                area = area.push(
                    container(
                        mouse_area(container(self.controls_card(ft, card_w, false)).width(Length::Fill).max_width(1120))
                            .on_enter(Message::OverChrome(true))
                            .on_exit(Message::OverChrome(false))
                            .on_press(Message::Noop),
                    )
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .align_x(Alignment::Center)
                    .align_y(Alignment::End)
                    .padding(inset),
                );
                if let Some(tipv) = self.seek_tip(ft, main_w, inset, card_w) {
                    area = area.push(tipv.1);
                }
            }
        } else {
            bottom_pad = 8.0;
        }
        if let Some(p) = self.popup(t, bottom_pad) {
            area = area.push(p);
        }
        let area: El<'_> = area.into();

        let main: El<'_> = if overlay {
            area
        } else {
            let bar = container(
                mouse_area(container(self.controls_card(t, main_w, true)).width(Length::Fill))
                    .on_enter(Message::OverChrome(true))
                    .on_exit(Message::OverChrome(false)),
            )
            .style(style::flat(t));
            let seek_tip = self.seek_tip(t, main_w, 0.0, main_w).map(|x| x.1);
            let mut top = stack![area];
            if let Some(s) = seek_tip {
                top = top.push(s);
            }
            column![
                container(top).height(Length::Fill).width(Length::Fill),
                container(space().height(1).width(Length::Fill)).style(style::scrim(t.border)),
                bar
            ]
            .into()
        };

        if side_w == 0.0 {
            return main;
        }
        let panel = self.side_panel(t);
        if docked_side {
            row![main, container(panel).width(Length::Fixed(side_w)).height(Length::Fill)].into()
        } else {
            stack![
                main,
                container(container(panel).width(Length::Fixed(side_w.min(self.win_size.width))).height(Length::Fill))
                    .width(Length::Fill)
                    .align_x(Alignment::End)
            ]
            .into()
        }
    }

    /// Hover time (and chapter) label above the seek rail. Returns `(x, element)`.
    fn seek_tip(&self, t: Tokens, main_w: f32, inset: f32, card_w: f32) -> Option<(f32, El<'_>)> {
        let hv = self.hover_seek?;
        let dur = self.duration();
        if dur <= 0 {
            return None;
        }
        let at = (hv as f64 * dur as f64) as Micros;
        let chapter = self
            .info
            .as_ref()
            .and_then(|i| i.chapters.iter().rev().find(|c| c.start <= at))
            .map(|c| c.title.clone());
        let card_left = inset + ((main_w - 2.0 * inset) - card_w).max(0.0) / 2.0;
        let rail = card_w - 32.0 - 12.0;
        let x = card_left + 16.0 + 6.0 + hv * rail;
        let mut body = column![txt(fmt_time(at), t.sm, t.text).font(semibold())].align_x(Alignment::Center);
        if let Some(c) = chapter {
            body = body.push(txt(c, t.xs, t.muted));
        }
        let left = (x - 40.0).clamp(4.0, (main_w - 84.0).max(4.0));
        let el = container(container(body).padding([4, 8]).style(style::surface(t, t.r_sm)))
            .width(Length::Fill)
            .height(Length::Fill)
            .align_y(Alignment::End)
            .padding(Padding { left, bottom: inset + CARD_H + 4.0, ..Padding::ZERO })
            .into();
        Some((x, el))
    }

    fn controls_card(&self, t: Tokens, width: f32, docked: bool) -> El<'_> {
        let dur = self.duration();
        let frac = |v: Micros| if dur > 0 { (v as f64 / dur as f64) as f32 } else { 0.0 };
        let seek = canvas(Seek {
            t,
            pos: frac(self.position),
            buffered: frac(self.buffered),
            chapters: &self.chapter_fracs,
            hover: self.hover_seek,
            enabled: dur > 0,
        })
        .width(Length::Fill)
        .height(Length::Fixed(24.0));

        let narrow = width < 640.0;
        let vol_icon = if self.cfg.muted || self.cfg.volume <= 0.0 {
            Icon::SpeakerX
        } else if self.cfg.volume < 0.34 {
            Icon::SpeakerNone
        } else if self.cfg.volume < 0.67 {
            Icon::SpeakerLow
        } else {
            Icon::SpeakerHigh
        };
        let shown_vol = if self.cfg.muted { 0.0 } else { self.cfg.volume };
        let mut left = row![ibtn(t, vol_icon, if self.cfg.muted { "Unmute (M)" } else { "Mute (M)" }, Message::ToggleMute, false)]
            .align_y(Alignment::Center)
            .spacing(4);
        if !narrow {
            left = left.push(
                slider(0.0..=1.0, shown_vol, Message::SetVolume).step(0.01_f32).width(80).style(style::volume(t)),
            );
        }
        let total = if self.show_remaining {
            format!("-{}", fmt_time(dur - self.position))
        } else {
            fmt_time(dur)
        };
        let time = button(txt(format!("{} / {}", fmt_time(self.position), total), t.sm, t.text))
            .padding([0, 8])
            .height(Length::Fixed(t.ctl_h))
            .width(Length::Fixed(if narrow { 120.0 } else { 128.0 }))
            .style(style::ghost(t, false, t.r_sm))
            .on_press(Message::ToggleRemaining);
        left = left.push(time);

        let playing = self.playing();
        let (pi, ptip) = if playing { (Icon::Pause, "Pause (Space)") } else { (Icon::Play, "Play (Space)") };
        let play: El<'_> = if docked {
            let b = button(container(pi.view(22.0, t.accent_text)).center(Length::Fill))
                .padding(0)
                .width(Length::Fixed(t.ctl_h))
                .height(Length::Fixed(t.ctl_h))
                .style(style::primary(t, t.ctl_h / 2.0))
                .on_press(Message::TogglePause);
            with_tip(t, b.into(), ptip)
        } else {
            ibtn_sized(t, pi, t.ctl_h, 24.0, ptip, Message::TogglePause, false)
        };
        let mut center = row![].spacing(8).align_y(Alignment::Center);
        if self.has_nav() {
            center = center.push(ibtn(t, Icon::SkipBack, "Previous", Message::Prev, false));
        }
        center = center.push(play);
        if self.has_nav() {
            center = center.push(ibtn(t, Icon::SkipForward, "Next", Message::Next, false));
        }

        let mut right = row![].spacing(4).align_y(Alignment::Center);
        if !narrow {
            let rate = if (self.rate - 1.0).abs() < 1e-6 { "1x".to_string() } else { format!("{}x", self.rate) };
            right = right.push(with_tip(
                t,
                button(txt(rate, t.sm, t.text))
                    .padding([0, 8])
                    .height(Length::Fixed(t.ctl_h))
                    .style(style::ghost(t, self.menu == Menu::Speed, t.r_sm))
                    .on_press(Message::ToggleMenu(Menu::Speed))
                    .into(),
                "Playback speed",
            ));
            right = right.push(ibtn(t, Icon::Users, "Watch together", Message::ToggleTogether, self.together_open));
            if self.layout().controls.show_playlist_button {
                right = right.push(ibtn(t, Icon::Queue, "Playlist", Message::ToggleSidebar, self.sidebar_open));
            }
            right = right.push(ibtn(
                t,
                Icon::Pin,
                if self.is_pinned() { "Always on top: on (Ctrl+T)" } else { "Always on top (Ctrl+T)" },
                Message::TogglePin,
                self.is_pinned(),
            ));
        }
        right = right.push(ibtn(t, Icon::More, "More", Message::ToggleMenu(Menu::Quick), self.menu == Menu::Quick));
        right = right.push(ibtn(
            t,
            if self.fullscreen { Icon::ExitFullscreen } else { Icon::Fullscreen },
            if self.fullscreen { "Exit fullscreen (F)" } else { "Fullscreen (F)" },
            Message::ToggleFullscreen,
            false,
        ));

        let actions = row![
            container(left).width(Length::FillPortion(1)).align_x(Alignment::Start),
            center,
            container(right).width(Length::FillPortion(1)).align_x(Alignment::End),
        ]
        .align_y(Alignment::Center);
        let body = column![seek, actions].spacing(2);
        if docked {
            container(body).padding([8, 16]).into()
        } else {
            container(body).padding([8, 16]).style(style::card(t)).into()
        }
    }

    fn popup(&self, t: Tokens, bottom_pad: f32) -> Option<El<'_>> {
        let menu: El<'_> = match self.menu {
            Menu::None => return None,
            Menu::Speed => {
                let mut c = column![].spacing(0).width(Length::Fixed(180.0));
                for r in RATES {
                    c = c.push(menu_row(
                        t,
                        None,
                        if (r - 1.0).abs() < 1e-6 { "Normal".into() } else { format!("{r}x") },
                        None,
                        (self.rate - r).abs() < 1e-6,
                        Message::SetRate(r),
                    ));
                }
                container(c).padding(4).style(style::surface(t, t.r_md)).into()
            }
            Menu::Quick => {
                let mut c = column![].width(Length::Fixed(260.0));
                c = c.push(heading(t, "Speed"));
                let mut chips = row![].spacing(4).padding([0, 8]);
                for r in [0.75, 1.0, 1.25, 1.5, 2.0] {
                    chips = chips.push(
                        button(txt(format!("{r}x"), t.sm, if (self.rate - r).abs() < 1e-6 { t.accent_text } else { t.text }))
                            .padding([6, 8])
                            .style(if (self.rate - r).abs() < 1e-6 {
                                Box::new(style::primary(t, t.r_sm)) as Box<dyn Fn(&iced::Theme, button::Status) -> button::Style>
                            } else {
                                Box::new(style::ghost(t, false, t.r_sm))
                            })
                            .on_press(Message::SetRate(r)),
                    );
                }
                c = c.push(chips);
                c = c.push(heading(t, "Theme"));
                for th in &self.catalog.themes {
                    c = c.push(menu_row(
                        t,
                        Some(Icon::Palette),
                        th.meta.name.clone(),
                        None,
                        th.meta.id == self.cfg.theme,
                        Message::SetTheme(th.meta.id.clone()),
                    ));
                }
                c = c.push(heading(t, "Layout"));
                for l in &self.catalog.layouts {
                    c = c.push(menu_row(
                        t,
                        Some(Icon::Layout),
                        l.meta.name.clone(),
                        None,
                        l.meta.id == self.cfg.layout,
                        Message::SetLayout(l.meta.id.clone()),
                    ));
                }
                c = c.push(space().height(4));
                c = c.push(menu_row(t, Some(Icon::Pin), "Always on top".into(), Some("Ctrl+T".into()), self.is_pinned(), Message::TogglePin));
                c = c.push(menu_row(t, Some(Icon::Users), "Watch together".into(), None, self.together_open, Message::ToggleTogether));
                c = c.push(menu_row(t, Some(Icon::Gear), "Settings".into(), None, false, Message::OpenSettings(true)));
                container(scrollable(c)).padding(4).max_height((self.win_size.height - bottom_pad - 16.0).max(160.0)).style(style::surface(t, t.r_md)).into()
            }
        };
        let catcher = mouse_area(space().width(Length::Fill).height(Length::Fill)).on_press(Message::CloseMenus);
        Some(
            stack![
                catcher,
                container(menu)
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .align_x(Alignment::End)
                    .align_y(Alignment::End)
                    .padding(Padding { right: 16.0, bottom: bottom_pad, ..Padding::ZERO })
            ]
            .into(),
        )
    }

    // ---- PiP (mini) ------------------------------------------------------------------------

    fn pip_view(&self, t: Tokens) -> El<'_> {
        let video = mouse_area(self.video()).on_press(Message::WinDrag).on_double_click(Message::BackToFull);
        let mut layers = stack![video];
        if self.mini_hover {
            let dur = self.duration();
            let frac = |v: Micros| if dur > 0 { (v as f64 / dur as f64) as f32 } else { 0.0 };
            let (pi, ptip) = if self.playing() { (Icon::Pause, "Pause") } else { (Icon::Play, "Play") };
            let rbtn = |icon: Icon, size: f32, isz: f32, tip: &'static str, msg: Message| -> El<'_> {
                with_tip(
                    t,
                    button(container(icon.view(isz, t.text)).center(Length::Fill))
                        .padding(0)
                        .width(Length::Fixed(size))
                        .height(Length::Fixed(size))
                        .style(style::round(t, size / 2.0))
                        .on_press(msg)
                        .into(),
                    tip,
                )
            };
            let compact = self.win_size.width < 320.0;
            let (big, small) = if compact { (40.0, 32.0) } else { (52.0, 40.0) };
            let center = row![
                rbtn(Icon::Back10, small, 18.0, "Back 10 s", Message::SeekBy(-10)),
                rbtn(pi, big, 24.0, ptip, Message::TogglePause),
                rbtn(Icon::Forward10, small, 18.0, "Forward 10 s", Message::SeekBy(10)),
            ]
            .spacing(12)
            .align_y(Alignment::Center);
            let top = row![
                space().width(Length::Fill),
                rbtn(Icon::Fullscreen, 28.0, 14.0, "Back to full player", Message::BackToFull),
                rbtn(Icon::Pin, 28.0, 14.0, if self.is_pinned() { "Always on top: on" } else { "Always on top" }, Message::TogglePin),
                rbtn(Icon::Close, 28.0, 14.0, "Close", Message::WinClose),
            ]
            .spacing(6)
            .padding(8);
            let seek = canvas(Seek {
                t,
                pos: frac(self.position),
                buffered: frac(self.buffered),
                chapters: &[],
                hover: None,
                enabled: dur > 0,
            })
            .width(Length::Fill)
            .height(Length::Fixed(16.0));
            layers = layers.push(
                container(column![top, container(center).center(Length::Fill), seek])
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .style(style::scrim(alpha(t.overlay, 0.45))),
            );
        }
        // Resize grips for the borderless window: edges (6 px) and corners (14 px).
        let grip = |w: Length, h: Length, ax: Alignment, ay: Alignment, d: window::Direction, i: mouse::Interaction| -> El<'_> {
            container(mouse_area(space().width(w).height(h)).on_press(Message::WinResize(d)).interaction(i))
                .width(Length::Fill)
                .height(Length::Fill)
                .align_x(ax)
                .align_y(ay)
                .into()
        };
        use Alignment::{Center, End, Start};
        use window::Direction as D;
        let (e, c) = (Length::Fixed(6.0), Length::Fixed(14.0));
        let f = Length::Fill;
        layers = layers
            .push(grip(f, e, Center, Start, D::North, mouse::Interaction::ResizingVertically))
            .push(grip(f, e, Center, End, D::South, mouse::Interaction::ResizingVertically))
            .push(grip(e, f, Start, Center, D::West, mouse::Interaction::ResizingHorizontally))
            .push(grip(e, f, End, Center, D::East, mouse::Interaction::ResizingHorizontally))
            .push(grip(c, c, Start, Start, D::NorthWest, mouse::Interaction::ResizingDiagonallyDown))
            .push(grip(c, c, End, Start, D::NorthEast, mouse::Interaction::ResizingDiagonallyUp))
            .push(grip(c, c, Start, End, D::SouthWest, mouse::Interaction::ResizingDiagonallyUp))
            .push(grip(c, c, End, End, D::SouthEast, mouse::Interaction::ResizingDiagonallyDown));
        mouse_area(layers).on_enter(Message::MiniHover(true)).on_exit(Message::MiniHover(false)).into()
    }

    // ---- side panels -----------------------------------------------------------------------

    fn side_panel(&self, t: Tokens) -> El<'_> {
        if self.together_open { self.together_panel(t) } else { self.playlist_panel(t) }
    }

    fn panel_header<'a>(&self, t: Tokens, title: &'a str, close: Message) -> El<'a> {
        row![
            txt(title, t.lg, t.text).font(semibold()).width(Length::Fill),
            ibtn_sized(t, Icon::Close, 32.0, 16.0, "Close", close, false)
        ]
        .align_y(Alignment::Center)
        .into()
    }

    fn playlist_panel(&self, t: Tokens) -> El<'_> {
        let mut list = column![].spacing(2);
        if self.queue.is_empty() {
            list = list.push(txt("Nothing queued. Add files to build a playlist.", t.sm, t.muted));
        }
        let cur = self.current.as_ref();
        for (i, p) in self.queue.iter().enumerate() {
            let is_cur = Some(p) == cur;
            let name = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            let lead: El<'_> = if is_cur { Icon::Play.view(16.0, t.accent).into() } else { Icon::FileVideo.view(16.0, t.muted).into() };
            list = list.push(
                button(row![lead, txt(name, t.md, t.text).width(Length::Fill)].spacing(12).align_y(Alignment::Center))
                    .padding([0, 12])
                    .width(Length::Fill)
                    .height(Length::Fixed(48.0))
                    .style(style::ghost(t, is_cur, t.r_sm))
                    .on_press(Message::QueuePlay(i)),
            );
        }
        let add = button(row![Icon::FolderOpen.view(18.0, t.text), txt("Add files", t.md, t.text)].spacing(8).align_y(Alignment::Center))
            .padding([0, 12])
            .width(Length::Fill)
            .height(Length::Fixed(t.ctl_h))
            .style(style::secondary(t, t.r_md))
            .on_press(Message::AddFiles);
        container(
            column![
                self.panel_header(t, "Playlist", Message::ToggleSidebar),
                scrollable(list).height(Length::Fill),
                add
            ]
            .spacing(12),
        )
        .padding(16)
        .width(Length::Fill)
        .height(Length::Fill)
        .style(style::flat(t))
        .into()
    }

    fn together_panel(&self, t: Tokens) -> El<'_> {
        let soon = |label: &'static str, primary: bool| -> El<'_> {
            let b = button(container(txt(label, t.md, if primary { t.accent_text } else { t.text })).center_x(Length::Fill))
                .padding([0, 12])
                .width(Length::Fill)
                .height(Length::Fixed(t.ctl_h));
            let b = if primary { b.style(style::primary(t, t.r_md)) } else { b.style(style::secondary(t, t.r_md)) };
            b.on_press(Message::Toast("Watch Together arrives in a later release.".into())).into()
        };
        container(
            column![
                self.panel_header(t, "Watch Together", Message::ToggleTogether),
                row![Icon::Users.view(16.0, t.muted), txt("Not in a room", t.sm, t.muted)].spacing(8).align_y(Alignment::Center),
                txt(
                    "Start a room to share the current file. Guests stream it from you over an encrypted connection and stay in sync.",
                    t.sm,
                    t.muted
                ),
                soon("Start a room", true),
                soon("Join with an invite", false),
                space().height(Length::Fill),
                txt("Rooms use an end-to-end encrypted connection. You approve every join.", t.xs, t.muted),
            ]
            .spacing(12),
        )
        .padding(16)
        .width(Length::Fill)
        .height(Length::Fill)
        .style(style::flat(t))
        .into()
    }

    // ---- settings --------------------------------------------------------------------------

    fn settings_view(&self, t: Tokens) -> El<'_> {
        let tab_btn = |tab: Tab, label: &'static str, icon: Icon| -> El<'_> {
            let on = self.tab == tab;
            button(row![icon.view(18.0, if on { t.accent } else { t.text }), txt(label, t.md, t.text)].spacing(12).align_y(Alignment::Center))
                .padding([0, 12])
                .width(Length::Fill)
                .height(Length::Fixed(t.ctl_h))
                .style(style::ghost(t, on, t.r_sm))
                .on_press(Message::SettingsTab(tab))
                .into()
        };
        let nav = column![
            tab_btn(Tab::Appearance, "Appearance", Icon::Palette),
            tab_btn(Tab::Playback, "Playback", Icon::Sliders),
            tab_btn(Tab::Shortcuts, "Shortcuts", Icon::List),
        ]
        .spacing(4)
        .width(Length::Fixed(200.0));

        let content: El<'_> = match self.tab {
            Tab::Appearance => self.appearance_tab(t),
            Tab::Playback => {
                let seg = |label: &'static str, on: bool, v: bool| -> El<'_> {
                    button(txt(label, t.md, if on { t.accent_text } else { t.text }))
                        .padding([0, 16])
                        .height(Length::Fixed(t.ctl_h))
                        .style(if on {
                            Box::new(style::primary(t, t.r_md)) as Box<dyn Fn(&iced::Theme, button::Status) -> button::Style>
                        } else {
                            Box::new(style::secondary(t, t.r_md))
                        })
                        .on_press(Message::SetBicubic(v))
                        .into()
                };
                column![
                    txt("Playback", t.lg, t.text).font(semibold()),
                    txt("Video scaling", t.md, t.text),
                    txt("Bicubic is sharper when the picture is scaled; Linear is the cheapest.", t.sm, t.muted),
                    row![seg("Bicubic", self.cfg.bicubic, true), seg("Linear", !self.cfg.bicubic, false)].spacing(8),
                ]
                .spacing(12)
                .into()
            }
            Tab::Shortcuts => {
                let rows = [
                    ("Space", "Play / pause"),
                    ("Left / Right", "Seek 5 s (Shift: 60 s)"),
                    ("Up / Down", "Volume"),
                    ("F", "Fullscreen (Esc to exit)"),
                    ("M", "Mute"),
                    (", / .", "Step one frame back / forward"),
                    ("Ctrl+T", "Always on top"),
                    ("Double-click", "Fullscreen (Mini: back to full player)"),
                ];
                let mut c = column![txt("Shortcuts", t.lg, t.text).font(semibold())].spacing(10);
                for (k, d) in rows {
                    c = c.push(row![txt(k, t.md, t.text).width(Length::Fixed(160.0)), txt(d, t.md, t.muted)]);
                }
                c.into()
            }
        };
        let header = row![
            txt("Settings", t.xl, t.text).font(semibold()).width(Length::Fill),
            button(row![Icon::Close.view(16.0, t.text), txt("Close", t.md, t.text)].spacing(8).align_y(Alignment::Center))
                .padding([0, 12])
                .height(Length::Fixed(t.ctl_h))
                .style(style::secondary(t, t.r_md))
                .on_press(Message::OpenSettings(false)),
        ]
        .align_y(Alignment::Center);
        container(
            column![
                header,
                row![nav, scrollable(container(content).max_width(720).padding([0, 16])).width(Length::Fill).height(Length::Fill)].spacing(24)
            ]
            .spacing(24),
        )
        .padding(32)
        .into()
    }

    fn appearance_tab(&self, t: Tokens) -> El<'_> {
        let mut themes = row![].spacing(12);
        for th in &self.catalog.themes {
            let k = Tokens::new(th);
            let sel = th.meta.id == self.cfg.theme;
            let preview = container(
                column![
                    container(space().width(Length::Fixed(36.0)).height(6)).style(style::swatch(k.accent, 3.0)),
                    container(space().width(Length::Fixed(60.0)).height(4)).style(style::swatch(k.muted, 2.0)),
                ]
                .spacing(6),
            )
            .padding(10)
            .width(Length::Fixed(112.0))
            .height(Length::Fixed(56.0))
            .style(style::swatch(k.bg, t.r_sm));
            let mut label = row![txt(th.meta.name.clone(), t.sm, t.text)].spacing(6).align_y(Alignment::Center);
            if sel {
                label = label.push(Icon::Check.view(14.0, t.accent));
            }
            themes = themes.push(
                button(column![preview, label].spacing(8).align_x(Alignment::Center))
                    .padding(8)
                    .style(style::selectable(t, sel, t.r_md))
                    .on_press(Message::SetTheme(th.meta.id.clone())),
            );
        }
        let mut layouts = row![].spacing(12);
        for l in &self.catalog.layouts {
            let sel = l.meta.id == self.cfg.layout;
            let screen = |inner: El<'static>| -> El<'static> {
                container(inner)
                    .width(Length::Fixed(112.0))
                    .height(Length::Fixed(56.0))
                    .style(style::swatch(t.bg, t.r_sm))
                    .into()
            };
            let bar = |w: f32| -> El<'static> {
                container(space().width(Length::Fixed(w)).height(6)).style(style::swatch(t.accent, 3.0)).into()
            };
            let diagram: El<'static> = if l.window.borderless {
                screen(container(bar(24.0)).center(Length::Fill).into())
            } else if l.controls.placement == Placement::Docked {
                screen(
                    row![
                        column![space().height(Length::Fill), container(bar(40.0)).padding(4)].width(Length::Fill),
                        container(space().width(Length::Fixed(26.0)).height(Length::Fill)).style(style::swatch(t.surface, 0.0)),
                    ]
                    .into(),
                )
            } else {
                screen(container(container(bar(60.0)).padding(4).style(style::swatch(t.overlay, 4.0))).align_y(Alignment::End).center_x(Length::Fill).height(Length::Fill).padding(4).into())
            };
            let mut label = row![txt(l.meta.name.clone(), t.sm, t.text)].spacing(6).align_y(Alignment::Center);
            if sel {
                label = label.push(Icon::Check.view(14.0, t.accent));
            }
            layouts = layouts.push(
                button(column![diagram, label].spacing(8).align_x(Alignment::Center))
                    .padding(8)
                    .style(style::selectable(t, sel, t.r_md))
                    .on_press(Message::SetLayout(l.meta.id.clone())),
            );
        }
        let motion = button(
            row![
                txt("Reduce motion", t.md, t.text).width(Length::Fill),
                txt(if self.cfg.reduced_motion { "On" } else { "Off" }, t.md, if self.cfg.reduced_motion { t.accent } else { t.muted }),
                if self.cfg.reduced_motion { Icon::Check.view(16.0, t.accent) } else { Icon::Check.view(16.0, iced::Color::TRANSPARENT) },
            ]
            .spacing(12)
            .align_y(Alignment::Center),
        )
        .padding([0, 12])
        .width(Length::Fill)
        .height(Length::Fixed(t.ctl_h))
        .style(style::secondary(t, t.r_md))
        .on_press(Message::ToggleReducedMotion);
        column![
            txt("Appearance", t.lg, t.text).font(semibold()),
            txt("Theme", t.md, t.text),
            scrollable(themes).direction(scrollable::Direction::Horizontal(scrollable::Scrollbar::new())),
            txt("Layout", t.md, t.text),
            scrollable(layouts).direction(scrollable::Direction::Horizontal(scrollable::Scrollbar::new())),
            txt("Hides chrome and swaps panels instantly instead of fading.", t.sm, t.muted),
            motion,
        ]
        .spacing(12)
        .into()
    }
}
