//! Cinema, Classic, Mini, and playback panels.

use std::time::Duration;

use iced::widget::{
    button, column, container, mouse_area, row, scrollable, shader, slider, stack, text, tooltip,
};
use iced::{Alignment, Color, Length, Padding};
use kinora_core::Micros;
use kinora_render::{
    Scaling,
    widget::{VideoPrimitive, VideoProgram},
};
use kinora_theme::{Side, TitleBar};

use super::{El, PANEL_W, ibtn, icon_button, media_thumb, pin_icon, space, txt};
use crate::app::{App, ExtraMsg, Menu, Message, fmt_time};
use crate::engine::FrameFeed;
use crate::icons::{self, Icon};
use crate::keymap::Action;
use crate::seek::Seek;
use crate::style::{self, BOLD, SEMIBOLD, Tokens};

impl App {
    fn video(&self) -> El<'_> {
        let scaling = if self.cfg.bicubic {
            Scaling::Bicubic
        } else {
            Scaling::Linear
        };
        let radius = if self.pip() && !self.fullscreen {
            self.tokens.r_lg
        } else {
            0.0
        };
        let hz = self
            .info
            .as_ref()
            .and_then(|info| info.frame_rate)
            .unwrap_or(30.0)
            * self.rate;
        let interval = (self.playing() && self.frame_size.is_some())
            .then(|| Duration::from_secs_f64(1.0 / hz.clamp(15.0, 144.0)));
        shader(VideoStream {
            frames: self.engine.frames().clone(),
            interval,
            scaling,
            radius,
        })
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
    }

    pub(super) fn player_view(&self, t: Tokens) -> El<'_> {
        if self.pip() && !self.fullscreen {
            return self.pip_view(t);
        }
        let fade = self.chrome_alpha();
        let visible = fade > 0.0;
        let controls = t.faded(fade);
        let video = mouse_area(self.video())
            .on_press(Message::TogglePause)
            .on_double_click(Message::ToggleFullscreen)
            .interaction(if visible {
                iced::mouse::Interaction::None
            } else {
                iced::mouse::Interaction::Hidden
            });
        let overlay = self.overlay_controls();
        let playlist = self.sidebar_open && !self.fullscreen && !self.together_open;
        let side_width = if self.together_open {
            PANEL_W
        } else if playlist {
            self.layout().sidebar.width as f32
        } else {
            0.0
        };
        let docked = side_width > 0.0
            && self.win_size.width - side_width >= 480.0
            && (self.together_open || self.layout().sidebar.enabled);
        let side_left = playlist && self.layout().sidebar.position == Side::Left;
        let width = self.win_size.width - if docked { side_width } else { 0.0 };
        let inset = if width < 720.0 { 12.0 } else { 24.0 };
        let mut layers = stack![video].clip(true);
        // Subtitles sit above the video, and above the scrims when controls are overlaid.
        let mut subtitles = self.subtitle_layer(fade);
        if !(overlay && visible)
            && let Some(layer) = subtitles.take()
        {
            layers = layers.push(layer);
        }

        if overlay && visible {
            let fade_top = self.win_size.height.min(168.0);
            let fade_bottom = self.win_size.height.min(224.0);
            let bottom = container(space().height(fade_bottom).width(Length::Fill)).style(
                style::gradient(controls.scrim_bottom, 82.0 / fade_bottom.max(1.0), true),
            );
            layers = layers.push(
                container(bottom)
                    .align_bottom(Length::Fill)
                    .width(Length::Fill),
            );
            if self.layout().controls.show_title
                && (self.layout().window.title_bar == TitleBar::Integrated || self.fullscreen)
            {
                layers =
                    layers.push(
                        container(space().width(Length::Fill).height(fade_top)).style(
                            style::gradient(controls.scrim_top, 60.0 / fade_top.max(1.0), false),
                        ),
                    );
                layers = layers.push(self.title_bar(controls, self.title_text(), None, true));
            }
            if let Some(layer) = subtitles.take() {
                layers = layers.push(layer);
            }
            layers = layers.push(
                container(self.transport(controls, width, inset, false))
                    .align_bottom(Length::Fill)
                    .width(Length::Fill),
            );
        }
        if overlay && visible || !overlay {
            if let Some(tip) =
                self.seek_tip(controls, width, inset, if overlay { 72.0 } else { 8.0 })
            {
                layers = layers.push(tip);
            }
            if let Some(menu) = self.popup(t, width, if overlay { 88.0 } else { 8.0 }) {
                layers = layers.push(menu);
            }
        }
        if let Some(panel) = self.subtitle_search_panel(t) {
            layers = layers.push(panel);
        }
        let player: El<'_> = if overlay {
            layers.into()
        } else {
            column![
                container(layers).width(Length::Fill).height(Length::Fill),
                self.transport(t, width, inset, true),
            ]
            .into()
        };

        let main = if side_width > 0.0 {
            let (panel, close) = if self.together_open {
                (self.together_panel(t), Message::ToggleTogether)
            } else {
                (self.playlist_panel(t), Message::ToggleSidebar)
            };
            self.with_panel(player, panel, side_width, docked, side_left, close)
        } else {
            player
        };
        if !overlay && self.layout().controls.show_title {
            column![self.title_bar(t, self.title_text(), None, false), main].into()
        } else {
            main
        }
    }

    pub(super) fn with_panel<'a>(
        &self,
        main: El<'a>,
        panel: El<'a>,
        width: f32,
        docked: bool,
        left: bool,
        close: Message,
    ) -> El<'a> {
        let panel = container(panel)
            .width(width.min(self.win_size.width))
            .height(Length::Fill);
        if docked {
            if left {
                row![panel, main].into()
            } else {
                row![main, panel].into()
            }
        } else {
            let alignment = if left {
                Alignment::Start
            } else {
                Alignment::End
            };
            let dismiss = mouse_area(space().width(Length::Fill).height(Length::Fill))
                .on_press(close)
                .interaction(iced::mouse::Interaction::Idle);
            let panel = mouse_area(panel)
                .on_press(Message::Noop)
                .interaction(iced::mouse::Interaction::Idle);
            stack![
                main,
                dismiss,
                container(panel).width(Length::Fill).align_x(alignment)
            ]
            .into()
        }
    }

    fn seek(&self, t: Tokens, mini: bool) -> El<'_> {
        if !self.seekable() {
            return space().height(16).into();
        }
        let duration = self.duration() as f64;
        let position = if self.scrubbing {
            self.hover_seek
                .unwrap_or((self.position as f64 / duration) as f32)
        } else {
            (self.position as f64 / duration) as f32
        };
        Seek {
            t,
            pos: position,
            buffered: (self.buffered as f64 / duration) as f32,
            chapters: &self.chapter_starts,
            duration: self.duration(),
            mini,
            keyboard: self.menu == Menu::None,
            markers: self.ex.ab.fractions(self.duration()),
        }
        .into()
    }

    fn seek_tip(&self, t: Tokens, width: f32, inset: f32, bottom: f32) -> Option<El<'_>> {
        if !self.seekable() || self.menu != Menu::None {
            return None;
        }
        let duration = self.duration();
        let hover = self.hover_seek.or_else(|| {
            self.seek_focus
                .then_some(self.position as f32 / duration as f32)
        })?;
        let at = (hover as f64 * duration as f64) as Micros;
        let x = inset + (width - 2.0 * inset) * hover;
        let max_width = if self.ex.thumbs.shown().is_some() && self.ex.thumbs.enabled() {
            192.0_f32
        } else {
            160.0_f32
        }
        .min(width - 16.0);
        let left = (x - max_width / 2.0).clamp(8.0, width - max_width - 8.0);
        let mut label = column![txt(fmt_time(at), t.xs, t.text).font(BOLD)]
            .spacing(2)
            .align_x(Alignment::Center);
        if let Some(chapter) = self.chapter(at) {
            label = label.push(txt(chapter, t.xs, t.muted).wrapping(text::Wrapping::None));
        }
        let mut body = column![]
            .spacing(6)
            .align_x(Alignment::Center)
            .width(Length::Fill);
        if let Some(thumb) = self.ex.thumbs.shown().filter(|_| self.ex.thumbs.enabled()) {
            body = body.push(
                iced::widget::image(thumb.clone())
                    .width(max_width - 16.0)
                    .border_radius(t.r_sm),
            );
        }
        let label = body.push(label);
        let tip = container(label)
            .width(max_width)
            .padding([6, 8])
            .clip(true)
            .style(style::fill(t.surface, t.r_sm));
        Some(
            container(tip)
                .height(Length::Fill)
                .align_y(Alignment::End)
                .padding(Padding {
                    left,
                    bottom,
                    ..Padding::ZERO
                })
                .into(),
        )
    }

    fn transport(&self, t: Tokens, width: f32, inset: f32, docked: bool) -> El<'_> {
        let wide = width >= 720.0 && !self.layout().controls.compact;
        let (play, tip) = if self.playing() {
            (Icon::Pause, self.keymap.tip("Pause", Action::PlayPause))
        } else {
            (Icon::Play, self.keymap.tip("Play", Action::PlayPause))
        };
        let volume = if self.cfg.muted {
            Icon::Mute
        } else if self.cfg.volume < 0.01 {
            Icon::VolumeNone
        } else if self.cfg.volume < 0.66 {
            Icon::VolumeLow
        } else {
            Icon::VolumeHigh
        };
        let locked = self.tg.room.view_only();
        let mut left = row![]
            .spacing(if wide { 4 } else { 0 })
            .align_y(Alignment::Center);
        if wide && self.has_nav() {
            left = left.push(icon_button(
                t,
                Icon::Prev,
                "Previous item",
                (!locked).then_some(Message::Prev),
                false,
                tooltip::Position::Top,
            ));
        }
        left = left.push(icon_button(
            t,
            play,
            tip,
            (!locked).then_some(Message::TogglePause),
            false,
            tooltip::Position::Top,
        ));
        if wide && self.has_nav() {
            left = left.push(icon_button(
                t,
                Icon::Next,
                "Next item",
                (!locked).then_some(Message::Next),
                false,
                tooltip::Position::Top,
            ));
        }
        let speaker = mouse_area(ibtn(
            t,
            volume,
            self.keymap
                .tip(if self.cfg.muted { "Unmute" } else { "Mute" }, Action::Mute),
            Message::ToggleMute,
            false,
        ))
        .on_right_press(Message::ToggleMenu(Menu::Volume));
        left = left.push(speaker);
        if self.seekable() {
            let remaining = self.show_remaining;
            let suffix = if remaining {
                self.timecode[2].as_str()
            } else {
                self.timecode[1].as_str()
            };
            left = left.push(
                button(
                    row![
                        txt(self.timecode[0].as_str(), t.sm, t.text).font(BOLD),
                        txt(if remaining { " / −" } else { " / " }, t.sm, t.muted),
                        txt(suffix, t.sm, t.muted),
                    ]
                    .align_y(Alignment::Center),
                )
                .padding([0, 8])
                .height(t.ctl_h)
                .style(style::ghost(t))
                .on_press(Message::ToggleRemaining),
            );
        } else if self.info.is_some() {
            left = left.push(container(txt("Live", t.sm, t.muted)).padding([0, 8]));
        }
        let mut right = row![]
            .spacing(if wide { 4 } else { 0 })
            .align_y(Alignment::Center);
        if wide {
            right = right.push(ibtn(
                t,
                Icon::Subtitles,
                "Subtitles",
                Message::ToggleMenu(Menu::Subtitles),
                self.menu == Menu::Subtitles,
            ));
            if self.layout().controls.show_playlist_button {
                right = right.push(ibtn(
                    t,
                    Icon::Playlist,
                    "Playlist",
                    Message::ToggleSidebar,
                    self.sidebar_open,
                ));
            }
            right = right.push(ibtn(
                t,
                Icon::Together,
                "Watch Together",
                Message::ToggleTogether,
                self.together_open,
            ));
        }
        right = right.push(ibtn(
            t,
            Icon::Settings,
            "Playback settings",
            Message::ToggleMenu(Menu::Quick),
            self.menu != Menu::None,
        ));
        if wide {
            right = right.push(ibtn(
                t,
                Icon::Pip,
                "Picture in Picture",
                Message::SetLayout("mini".into()),
                false,
            ));
        }
        right = right.push(if self.fullscreen {
            ibtn(
                t,
                Icon::ExitFullscreen,
                self.keymap.tip("Exit full screen", Action::Fullscreen),
                Message::ToggleFullscreen,
                false,
            )
        } else {
            ibtn(
                t,
                Icon::Fullscreen,
                self.keymap.tip("Full screen", Action::Fullscreen),
                Message::ToggleFullscreen,
                false,
            )
        });

        let bar = column![
            self.seek(t, false),
            row![left, space().width(Length::Fill), right].align_y(Alignment::Center),
        ]
        .spacing(4);
        mouse_area(container(bar).width(Length::Fill).padding(Padding {
            top: if docked { 8.0 } else { 12.0 },
            bottom: 16.0,
            left: inset,
            right: inset,
        }))
        .on_enter(Message::OverChrome(true))
        .on_exit(Message::OverChrome(false))
        .on_press(Message::Noop)
        .into()
    }

    fn popup(&self, t: Tokens, width: f32, bottom: f32) -> Option<El<'_>> {
        let main = |icon, label, value: String, next| {
            menu_row(
                t,
                Some(icon),
                label,
                value,
                true,
                false,
                Message::ToggleMenu(next),
            )
        };
        let mut items = column![].width(Length::Fill);
        match self.menu {
            Menu::None => return None,
            Menu::Quick => {
                let audio = self.info.as_ref().and_then(|i| {
                    i.tracks
                        .iter()
                        .find(|track| Some(track.id) == self.selected_audio)
                });
                let audio = audio.map_or("Default", |track| {
                    track
                        .title
                        .as_deref()
                        .or(track.language.as_deref())
                        .unwrap_or(track.codec.as_str())
                });
                items = items
                    .push(main(
                        Icon::Speed,
                        "Playback speed",
                        crate::speed::label(self.rate),
                        Menu::Speed,
                    ))
                    .push(main(
                        Icon::Subtitles,
                        "Subtitles",
                        self.subtitle_status(),
                        Menu::Subtitles,
                    ))
                    .push(main(
                        Icon::AudioTrack,
                        "Audio track",
                        audio.to_owned(),
                        Menu::Audio,
                    ))
                    .push(main(
                        Icon::Chapters,
                        "Chapters",
                        self.chapter(self.position).unwrap_or("").to_owned(),
                        Menu::Chapters,
                    ))
                    .push(main(
                        Icon::VolumeHigh,
                        "Volume",
                        String::new(),
                        Menu::Volume,
                    ))
                    .push(menu_row(
                        t,
                        Some(Icon::Camera),
                        self.keymap.tip("Screenshot", Action::Screenshot),
                        "",
                        false,
                        false,
                        Message::Extra(ExtraMsg::Screenshot),
                    ))
                    .push(menu_row(
                        t,
                        Some(Icon::Loop),
                        self.keymap.tip("A-B loop", Action::AbLoop),
                        ab_label(&self.ex.ab),
                        false,
                        self.ex.ab.a.is_some(),
                        Message::Extra(ExtraMsg::AbLoop),
                    ))
                    .push(menu_row(
                        t,
                        Some(Icon::Url),
                        self.keymap.tip("Open URL", Action::OpenUrl),
                        "",
                        false,
                        false,
                        Message::Extra(ExtraMsg::ShowUrl),
                    ));
                if width < 720.0 {
                    items = items
                        .push(menu_row(
                            t,
                            Some(Icon::Playlist),
                            "Playlist",
                            "",
                            false,
                            self.sidebar_open,
                            Message::ToggleSidebar,
                        ))
                        .push(menu_row(
                            t,
                            Some(Icon::Together),
                            "Watch Together",
                            "",
                            false,
                            self.together_open,
                            Message::ToggleTogether,
                        ))
                        .push(menu_row(
                            t,
                            Some(Icon::Pip),
                            "Picture in Picture",
                            "",
                            false,
                            false,
                            Message::SetLayout("mini".into()),
                        ));
                }
                items = items.push(menu_row(
                    t,
                    Some(Icon::Appearance),
                    "Settings",
                    "",
                    false,
                    false,
                    Message::OpenSettings(true),
                ));
            }
            Menu::Speed => {
                for (rate, label) in crate::speed::MENU {
                    items = items.push(menu_row(
                        t,
                        None,
                        label,
                        "",
                        false,
                        (self.rate - rate).abs() < 1e-6,
                        Message::SetRate(rate),
                    ));
                }
            }
            Menu::Volume => {
                let volume = if self.cfg.muted { 0.0 } else { self.cfg.volume };
                items = items.push(
                    row![
                        slider(0.0..=1.0, volume, Message::SetVolume)
                            .step(0.01_f32)
                            .width(Length::Fill)
                            .style(style::volume(t)),
                        txt(format!("{:.0}%", volume * 100.0), t.sm, t.muted)
                            .width(40)
                            .align_x(Alignment::End),
                    ]
                    .spacing(12)
                    .padding([6, 8])
                    .align_y(Alignment::Center),
                );
            }
            Menu::Chapters => {
                if let Some(info) = self.info.as_ref().filter(|info| !info.chapters.is_empty()) {
                    for chapter in &info.chapters {
                        items = items.push(menu_row(
                            t,
                            None,
                            chapter.title.as_str(),
                            fmt_time(chapter.start),
                            false,
                            self.chapter(self.position) == Some(chapter.title.as_str()),
                            Message::SeekChapter(chapter.start),
                        ));
                    }
                } else {
                    items = items.push(container(txt("No chapters", t.sm, t.muted)).padding(10));
                }
            }
            Menu::Audio => items = self.audio_menu(t, items),
            Menu::Subtitles => items = self.subtitle_menu(t, items),
        }
        let catcher = mouse_area(space().width(Length::Fill).height(Length::Fill))
            .on_press(Message::CloseMenus)
            .interaction(iced::mouse::Interaction::Idle);
        let right = if width < 720.0 { 12.0 } else { 88.0 };
        let max_height =
            (self.win_size.height - bottom - if self.overlay_controls() { 52.0 } else { 122.0 })
                .max(48.0);
        let menu = mouse_area(
            container(scrollable(items).height(Length::Shrink))
                .padding(8)
                .max_height(max_height)
                .width(312.0_f32.min(width - right - 8.0))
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

    fn pip_view(&self, t: Tokens) -> El<'_> {
        use iced::{mouse::Interaction as I, window::Direction as D};
        let video = mouse_area(self.video())
            .on_press(Message::WinDrag)
            .on_double_click(Message::BackToFull);
        let mut layers = stack![video].clip(true);
        if let Some(subtitles) = self.subtitle_layer(0.0) {
            layers = layers.push(subtitles);
        }
        let fade = self.chrome_alpha();
        if fade > 0.0 {
            let t = t.faded(fade);
            let pinned = self.is_pinned();
            let (play, tip) = if self.playing() {
                (Icon::Pause, self.keymap.tip("Pause", Action::PlayPause))
            } else {
                (Icon::Play, self.keymap.tip("Play", Action::PlayPause))
            };
            let top = row![
                space().width(Length::Fill),
                ibtn(
                    t,
                    Icon::ExitPip,
                    "Back to full player",
                    Message::BackToFull,
                    false
                ),
                ibtn(
                    t,
                    pin_icon(pinned),
                    self.pin_tip(pinned),
                    Message::TogglePin,
                    pinned
                ),
                ibtn(
                    t,
                    Icon::Close,
                    "Close Picture in Picture",
                    Message::WinClose,
                    false
                ),
            ]
            .spacing(4)
            .padding(8);
            let center = row![
                ibtn(
                    t,
                    Icon::Back10,
                    "Back 10 seconds",
                    Message::SeekBy(-10),
                    false
                ),
                ibtn(t, play, tip, Message::TogglePause, false),
                ibtn(
                    t,
                    Icon::Forward10,
                    "Forward 10 seconds",
                    Message::SeekBy(10),
                    false
                ),
            ]
            .spacing(12)
            .align_y(Alignment::Center);
            layers =
                layers
                    .push(
                        container(space().width(Length::Fill).height(64)).style(style::gradient(
                            t.overlay,
                            44.0 / 64.0,
                            false,
                        )),
                    )
                    .push(top)
                    .push(container(icons::pip_scrim(t.overlay)).center(Length::Fill))
                    .push(container(center).center(Length::Fill))
                    .push(
                        container(
                            container(space().width(Length::Fill).height(30))
                                .style(style::gradient(t.overlay, 18.0 / 30.0, true)),
                        )
                        .align_bottom(Length::Fill),
                    )
                    .push(
                        container(self.seek(t, true))
                            .align_bottom(Length::Fill)
                            .width(Length::Fill),
                    );
        }
        let grip = |width, height, x, y, direction, interaction| {
            container(
                mouse_area(space().width(width).height(height))
                    .on_press(Message::WinResize(direction))
                    .interaction(interaction),
            )
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(x)
            .align_y(y)
        };
        use Alignment::{Center, End, Start};
        let edge = Length::Fixed(5.0);
        let corner = Length::Fixed(14.0);
        let full = Length::Fill;
        layers = layers
            .push(grip(
                full,
                edge,
                Center,
                Start,
                D::North,
                I::ResizingVertically,
            ))
            .push(grip(
                full,
                edge,
                Center,
                End,
                D::South,
                I::ResizingVertically,
            ))
            .push(grip(
                edge,
                full,
                Start,
                Center,
                D::West,
                I::ResizingHorizontally,
            ))
            .push(grip(
                edge,
                full,
                End,
                Center,
                D::East,
                I::ResizingHorizontally,
            ))
            .push(grip(
                corner,
                corner,
                Start,
                Start,
                D::NorthWest,
                I::ResizingDiagonallyDown,
            ))
            .push(grip(
                corner,
                corner,
                End,
                Start,
                D::NorthEast,
                I::ResizingDiagonallyUp,
            ))
            .push(grip(
                corner,
                corner,
                Start,
                End,
                D::SouthWest,
                I::ResizingDiagonallyUp,
            ))
            .push(grip(
                corner,
                corner,
                End,
                End,
                D::SouthEast,
                I::ResizingDiagonallyDown,
            ));
        mouse_area(layers)
            .on_enter(Message::MiniHover(true))
            .on_exit(Message::MiniHover(false))
            .into()
    }

    fn playlist_panel(&self, t: Tokens) -> El<'_> {
        let mut list = column![].spacing(6);
        for (index, path) in self.queue.iter().enumerate() {
            let current = self.current.as_ref() == Some(path);
            let name = path
                .file_stem()
                .unwrap_or(path.as_os_str())
                .to_string_lossy();
            let duration = if current {
                self.duration()
            } else {
                self.recents
                    .iter()
                    .find(|r| r.path == *path)
                    .map_or(0, |r| r.duration)
            };
            let mut label = column![
                txt(name, t.md, if current { t.accent } else { t.text })
                    .font(SEMIBOLD)
                    .wrapping(text::Wrapping::None)
            ]
            .spacing(2)
            .width(Length::Fill);
            if current {
                label = label.push(txt("Now playing", t.xs, t.muted));
            }
            let item = button(
                row![
                    media_thumb(t, self.posters.get(path), Icon::Film, 70.0, 39.4),
                    container(label).width(Length::Fill).clip(true),
                    txt(
                        if duration > 0 {
                            fmt_time(duration)
                        } else {
                            String::new()
                        },
                        t.sm,
                        t.muted
                    ),
                ]
                .spacing(12)
                .align_y(Alignment::Center),
            )
            .padding(0)
            .height(62)
            .width(Length::Fill)
            .style(style::ghost(t))
            .on_press(Message::QueuePlay(index));
            let row_style = if current {
                style::fill(style::alpha(t.accent, 0.14), t.r_sm)
            } else {
                style::fill(Color::TRANSPARENT, t.r_sm)
            };
            list = list.push(
                container(
                    row![
                        item,
                        ibtn(
                            t,
                            Icon::Close,
                            "Remove from playlist",
                            Message::Extra(ExtraMsg::QueueRemove(index)),
                            false
                        ),
                    ]
                    .align_y(Alignment::Center),
                )
                .style(row_style),
            );
        }
        let count = self.queue.len();
        container(column![
            row![
                txt("Playlist", t.lg, t.text).font(BOLD).width(Length::Fill),
                ibtn(t, Icon::Plus, "Add files", Message::AddFiles, false),
                ibtn(
                    t,
                    Icon::Close,
                    "Close playlist",
                    Message::ToggleSidebar,
                    false
                ),
            ]
            .align_y(Alignment::Center),
            txt(
                format!("{count} {}", if count == 1 { "item" } else { "items" }),
                t.sm,
                t.muted
            ),
            space().height(20),
            scrollable(list).height(Length::Fill),
        ])
        .width(Length::Fill)
        .height(Length::Fill)
        .padding([16, 24])
        .style(style::fill(t.surface, 0.0))
        .into()
    }
}

struct VideoStream {
    frames: FrameFeed,
    interval: Option<Duration>,
    scaling: Scaling,
    radius: f32,
}

impl shader::Program<Message> for VideoStream {
    type State = ();
    type Primitive = VideoPrimitive;

    fn update(
        &self,
        _: &mut (),
        event: &iced::Event,
        _: iced::Rectangle,
        _: iced::mouse::Cursor,
    ) -> Option<shader::Action<Message>> {
        if let iced::Event::Window(iced::window::Event::RedrawRequested(now)) = event {
            self.interval
                .map(|interval| shader::Action::request_redraw_at(*now + interval))
        } else {
            None
        }
    }

    fn draw(
        &self,
        state: &(),
        cursor: iced::mouse::Cursor,
        bounds: iced::Rectangle,
    ) -> VideoPrimitive {
        let (serial, frame) = self.frames.snapshot();
        let program =
            VideoProgram::new(frame, serial, self.scaling).with_corner_radius(self.radius);
        shader::Program::<Message>::draw(&program, state, cursor, bounds)
    }
}

fn ab_label(ab: &crate::abloop::AbLoop) -> String {
    match (ab.a, ab.b) {
        (Some(a), Some(b)) => format!("{} - {}", fmt_time(a), fmt_time(b)),
        (Some(a), None) => format!("A {}", fmt_time(a)),
        _ => "Off".into(),
    }
}

fn menu_row<'a>(
    t: Tokens,
    icon: Option<Icon>,
    label: impl text::IntoFragment<'a>,
    value: impl text::IntoFragment<'a>,
    submenu: bool,
    selected: bool,
    message: Message,
) -> El<'a> {
    let mut body = row![].spacing(8).align_y(Alignment::Center);
    if let Some(icon) = icon {
        body = body.push(icon.view(20.0, t.text));
    }
    let label = txt(label, t.sm, if selected { t.accent } else { t.text })
        .width(Length::Fill)
        .wrapping(text::Wrapping::None);
    body = body
        .push(label)
        .push(txt(value, t.sm, t.muted).wrapping(text::Wrapping::None));
    if submenu {
        body = body.push(Icon::ChevronRight.view(16.0, t.muted));
    }
    button(body)
        .width(Length::Fill)
        .height(42)
        .padding([0, 10])
        .clip(true)
        .style(style::ghost(t))
        .on_press(message)
        .into()
}
