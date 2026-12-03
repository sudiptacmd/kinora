//! Photo viewer: header actions, image area, filmstrip, EXIF panel and the slideshow / trash overlays.

use iced::widget::{
    Stack, button, column, container, image, mouse_area, row, scrollable, stack, tooltip,
};
use iced::{Alignment, Color, Length, Padding};

use super::{El, ibtn, icon_button, media_thumb, space, txt, with_tip};
use crate::app::{App, Message};
use crate::icons::Icon;
use crate::keymap::Action;
use crate::photo::{Msg, Photo, STRIDE};
use crate::style::{self, Tokens};

const INFO_W: f32 = 280.0;
const FILMSTRIP_H: f32 = 134.0;
const THUMB_W: f32 = 112.0;
const THUMB_GAP: f32 = STRIDE - THUMB_W;
const PHOTO_PAD: f32 = 48.0;

fn pm(msg: Msg) -> Message {
    Message::Photo(msg)
}

impl App {
    pub(super) fn photo_view(&self, t: Tokens) -> El<'_> {
        let ph = &self.ph;
        let docked = ph.info_open && self.win_size.width - INFO_W >= 480.0;

        let tool = |icon, tip, msg, active| {
            icon_button(t, icon, tip, Some(msg), active, tooltip::Position::Bottom)
        };
        let label = if ph.handle.is_none() {
            "Fit".to_owned()
        } else {
            ph.view.label()
        };
        let mut actions = row![
            tool(
                Icon::ZoomOut,
                self.keymap.tip("Zoom out", Action::PhotoZoomOut),
                pm(Msg::ZoomStep(0.8)),
                false
            ),
            with_tip(
                t,
                button(container(txt(label, t.sm, t.text)).center(Length::Fill))
                    .width(96)
                    .height(t.ctl_h)
                    .padding(0)
                    .style(style::ghost(t))
                    .on_press(pm(Msg::Cycle))
                    .into(),
                self.keymap.tip("Fit / fill / 100%", Action::PhotoCycleZoom),
                tooltip::Position::Bottom,
            ),
            tool(
                Icon::ZoomIn,
                self.keymap.tip("Zoom in", Action::PhotoZoomIn),
                pm(Msg::ZoomStep(1.25)),
                false
            ),
        ]
        .align_y(Alignment::Center);
        if self.win_size.width >= 930.0 {
            let running = ph.slideshow.is_some();
            actions = actions
                .push(tool(
                    Icon::RotateLeft,
                    self.keymap.tip("Rotate left", Action::PhotoRotateCcw),
                    pm(Msg::Rotate(false)),
                    false,
                ))
                .push(tool(
                    Icon::Rotate,
                    self.keymap.tip("Rotate right", Action::PhotoRotateCw),
                    pm(Msg::Rotate(true)),
                    false,
                ))
                .push(tool(
                    if running {
                        Icon::Pause
                    } else {
                        Icon::Slideshow
                    },
                    if running {
                        self.keymap.tip("Stop slideshow", Action::PhotoSlideshow)
                    } else {
                        self.keymap.tip("Slideshow", Action::PhotoSlideshow)
                    },
                    pm(Msg::SlideshowToggle),
                    running,
                ))
                .push(tool(
                    Icon::Copy,
                    self.keymap.tip("Copy image", Action::PhotoCopy),
                    pm(Msg::CopyImage),
                    false,
                ))
                .push(tool(
                    Icon::Trash,
                    self.keymap.tip("Move to Trash", Action::PhotoTrash),
                    pm(Msg::AskTrash),
                    false,
                ));
        }
        let exif_active = ph.info_open;
        actions = actions.push(with_tip(
            t,
            button(
                container(
                    row![
                        Icon::Info.view(20.0, if exif_active { t.accent } else { t.text }),
                        txt("EXIF", t.sm, t.text).font(style::bold()),
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center),
                )
                .center_y(Length::Fill),
            )
            .padding([0, 12])
            .height(t.ctl_h)
            .style(move |th, st| {
                if exif_active {
                    style::action(t, Some(t.surface))(th, st)
                } else {
                    style::ghost(t)(th, st)
                }
            })
            .on_press(pm(Msg::InfoToggle))
            .into(),
            self.keymap.tip("Photo info", Action::PhotoInfo),
            tooltip::Position::Bottom,
        ));
        let header = self.title_bar(t, self.title_text(), Some(actions.into()), false);

        let image: El<'_> = match (&ph.handle, &ph.error) {
            (Some(handle), _) => Photo {
                handle,
                pixels: ph.orig(),
                view: ph.view,
            }
            .into(),
            (None, Some(error)) => {
                container(txt(error.as_str(), t.md, t.muted).align_x(Alignment::Center))
                    .center(Length::Fill)
                    .padding(48)
                    .into()
            }
            (None, None) => container(txt(
                self.home_error.as_deref().unwrap_or("Loading photo…"),
                t.md,
                t.muted,
            ))
            .center(Length::Fill)
            .into(),
        };
        let mut area = stack![
            container(image)
                .width(Length::Fill)
                .height(Length::Fill)
                .padding([8.0, PHOTO_PAD])
        ];
        for (active, icon, label, message, alignment) in [
            (
                ph.index > 0,
                Icon::PrevPhoto,
                self.keymap.tip("Previous", Action::PhotoPrev),
                Message::Prev,
                Alignment::Start,
            ),
            (
                ph.index + 1 < ph.paths.len(),
                Icon::NextPhoto,
                self.keymap.tip("Next", Action::PhotoNext),
                Message::Next,
                Alignment::End,
            ),
        ] {
            if active {
                let arrow = button(container(icon.view(20.0, t.text)).center(Length::Fill))
                    .width(t.ctl_h)
                    .height(t.ctl_h)
                    .padding(0)
                    .style(style::action(t, Some(t.surface)))
                    .on_press(message);
                area = area.push(
                    container(with_tip(t, arrow.into(), label, tooltip::Position::Top))
                        .width(Length::Fill)
                        .height(Length::Fill)
                        .align_x(alignment)
                        .align_y(Alignment::Center)
                        .padding(8),
                );
            }
        }
        let body = if ph.info_open {
            self.with_panel(
                area.into(),
                self.exif_panel(t),
                INFO_W,
                docked,
                false,
                pm(Msg::InfoToggle),
            )
        } else {
            area.into()
        };
        column![
            header,
            container(body).width(Length::Fill).height(Length::Fill),
            self.filmstrip(t)
        ]
        .into()
    }

    /// Virtualized: only the items near the scroll window exist as widgets; spacers keep the
    /// scroll extent of the whole folder, so a 50 000-photo folder costs the same as ten.
    fn filmstrip(&self, t: Tokens) -> El<'_> {
        let ph = &self.ph;
        let n = ph.paths.len();
        let fits = n as f32 * STRIDE + 48.0 <= self.win_size.width;
        let (first, count) = if fits { (0, n) } else { ph.strip };
        let lo = first.saturating_sub(4).min(n);
        let hi = (first + count + 4).min(n);

        let mut strip = row![].align_y(Alignment::Center);
        if lo > 0 {
            strip = strip.push(space().width(lo as f32 * STRIDE).height(1));
        }
        for index in lo..hi {
            let path = &ph.paths[index];
            let selected = index == ph.index;
            let preview: El<'_> = if let Some(handle) = ph.thumbs.get(&index) {
                image(handle.clone())
                    .width(THUMB_W)
                    .height(75)
                    .content_fit(iced::ContentFit::Cover)
                    .border_radius(t.r_sm)
                    .into()
            } else {
                media_thumb(
                    t,
                    self.posters.get(path),
                    if ph.is_video(index) {
                        Icon::Film
                    } else {
                        Icon::Camera
                    },
                    THUMB_W,
                    75.0,
                )
            };
            let item = button(
                column![
                    preview,
                    container(space().width(THUMB_W).height(2)).style(style::fill(
                        if selected {
                            t.accent
                        } else {
                            Color::TRANSPARENT
                        },
                        0.0,
                    )),
                ]
                .spacing(7),
            )
            .width(THUMB_W)
            .padding(0)
            .style(style::ghost(t))
            .on_press(pm(Msg::Select(index)));
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("Photo");
            strip = strip.push(
                container(with_tip(t, item.into(), name, tooltip::Position::Top)).padding(
                    Padding {
                        right: THUMB_GAP,
                        ..Padding::ZERO
                    },
                ),
            );
        }
        if hi < n {
            strip = strip.push(space().width((n - hi) as f32 * STRIDE).height(1));
        }
        let pane: El<'_> = if fits {
            strip.into()
        } else {
            scrollable(container(strip).padding([0, 24]))
                .horizontal()
                .id(iced::widget::Id::new("photo-filmstrip"))
                .width(Length::Fill)
                .on_scroll(|viewport| {
                    let x = (viewport.absolute_offset().x - 24.0).max(0.0);
                    pm(Msg::Scroll {
                        first: (x / STRIDE).floor() as usize,
                        count: (viewport.bounds().width / STRIDE).ceil().max(1.0) as usize,
                    })
                })
                .into()
        };
        container(pane)
            .center_x(Length::Fill)
            .center_y(FILMSTRIP_H)
            .into()
    }

    fn exif_panel(&self, t: Tokens) -> El<'_> {
        let ph = &self.ph;
        let mut details = column![].spacing(16).width(Length::Fill);
        let row = |name, value: String| {
            row![
                txt(name, t.sm, t.muted).width(Length::Fill),
                txt(value, t.sm, t.text).align_x(Alignment::End),
            ]
            .spacing(8)
        };
        if let Some(info) = &ph.info {
            let (w, h) = info.display_size();
            details = details.push(row("Dimensions", format!("{w} × {h}")));
            details = details.push(row("File size", fmt_bytes(info.file_size)));
            details = details.push(row(
                "Format",
                format!(
                    "{:?}{}",
                    info.format,
                    if info.animated { " (animated)" } else { "" }
                ),
            ));
            if let Some(exif) = &info.exif {
                if let Some(camera) = &exif.camera {
                    details = details.push(row("Camera", camera.clone()));
                }
                if let Some(lens) = &exif.lens {
                    details = details.push(row("Lens", lens.clone()));
                }
                if let Some(focal) = exif.focal_length_mm {
                    details = details.push(row("Focal length", format!("{focal} mm")));
                }
                if let Some(aperture) = exif.f_number {
                    details = details.push(row("Aperture", format!("f/{aperture}")));
                }
                if let Some(exposure) = &exif.exposure {
                    details = details.push(row("Shutter", exposure.clone()));
                }
                if let Some(iso) = exif.iso {
                    details = details.push(row("ISO", iso.to_string()));
                }
                if let Some(date) = &exif.date {
                    details = details.push(row("Date", date.clone()));
                }
                if exif.has_gps {
                    details = details.push(match (ph.gps_shown, exif.gps) {
                        (true, Some((lat, lon))) => row("Location", format!("{lat:.5}, {lon:.5}")),
                        _ => row![
                            txt("Location", t.sm, t.muted).width(Length::Fill),
                            txt("Location present", t.sm, t.text),
                            button(txt("Reveal", t.sm, t.accent).font(style::bold()))
                                .padding([2, 6])
                                .style(style::ghost(t))
                                .on_press(pm(Msg::RevealGps)),
                        ]
                        .spacing(8)
                        .align_y(Alignment::Center),
                    });
                }
            }
        }
        container(column![
            row![
                txt("EXIF", t.lg, t.text)
                    .font(style::bold())
                    .width(Length::Fill),
                ibtn(t, Icon::Close, "Collapse EXIF", pm(Msg::InfoToggle), false),
            ]
            .align_y(Alignment::Center),
            txt(self.title_text(), t.sm, t.muted),
            space().height(24),
            scrollable(details).height(Length::Fill),
        ])
        .padding([16, 24])
        .width(Length::Fill)
        .height(Length::Fill)
        .style(style::fill(t.surface, 0.0))
        .into()
    }

    /// Slideshow pill and the delete confirmation, drawn over everything.
    pub(super) fn photo_layers<'a>(
        &'a self,
        t: Tokens,
        mut layers: Stack<'a, Message>,
    ) -> Stack<'a, Message> {
        let ph = &self.ph;
        if self.view != crate::app::View::Photo {
            return layers;
        }
        if ph.slideshow.is_some() {
            let secs = self.cfg.photo_slideshow_secs;
            let pill = container(
                row![
                    txt("Slideshow", t.sm, t.muted),
                    ibtn(
                        t,
                        Icon::Minus,
                        "Shorter interval",
                        pm(Msg::SlideshowInterval(-1)),
                        false
                    ),
                    txt(format!("{secs} s"), t.sm, t.text).font(style::bold()),
                    ibtn(
                        t,
                        Icon::Plus,
                        "Longer interval",
                        pm(Msg::SlideshowInterval(1)),
                        false
                    ),
                    ibtn(
                        t,
                        Icon::Pause,
                        "Stop slideshow",
                        pm(Msg::SlideshowToggle),
                        true
                    ),
                ]
                .spacing(4)
                .align_y(Alignment::Center),
            )
            .padding([0, 8])
            .style(style::fill(style::alpha(t.bg, 0.78), t.r_lg));
            layers = layers.push(
                container(pill)
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .align_x(Alignment::Center)
                    .align_y(Alignment::End)
                    .padding(Padding {
                        bottom: FILMSTRIP_H + 8.0,
                        ..Padding::ZERO
                    }),
            );
        }
        if let Some(i) = ph.trash_confirm {
            let name = ph
                .paths
                .get(i)
                .and_then(|p| p.file_name())
                .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
            let body = column![
                txt("Move to Trash?", t.lg, t.text).font(style::bold()),
                txt(name, t.sm, t.muted),
                txt("You can restore it from the Trash.", t.sm, t.muted),
                row![
                    space().width(Length::Fill),
                    button(container(txt("Cancel", t.md, t.text)).center_y(Length::Fill))
                        .padding([0, 12])
                        .height(t.ctl_h)
                        .style(style::ghost(t))
                        .on_press(pm(Msg::TrashCancel)),
                    button(
                        container(txt("Move to Trash", t.md, t.accent_text).font(style::bold()))
                            .center_y(Length::Fill)
                    )
                    .padding([0, 16])
                    .height(t.ctl_h)
                    .style(style::primary(t))
                    .on_press(pm(Msg::TrashConfirm)),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            ]
            .spacing(8);
            let card = mouse_area(
                container(body)
                    .padding(20)
                    .max_width(420)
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
            .on_press(pm(Msg::TrashCancel));
            layers = layers
                .push(dim)
                .push(container(card).center(Length::Fill).padding(24));
        }
        layers
    }
}

fn fmt_bytes(n: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut v = n as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{n} B")
    } else {
        format!("{v:.1} {}", UNITS[u])
    }
}

#[cfg(test)]
mod tests {
    use super::fmt_bytes;

    #[test]
    fn sizes() {
        assert_eq!(fmt_bytes(512), "512 B");
        assert_eq!(fmt_bytes(2048), "2.0 KB");
        assert_eq!(fmt_bytes(5 * 1024 * 1024 + 512 * 1024), "5.5 MB");
    }
}
