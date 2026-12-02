//! Photo viewer and filmstrip.

use iced::widget::{button, column, container, image, row, scrollable, stack, tooltip};
use iced::{Alignment, Color, Length};
use kinora_image::ImageInfo;

use super::{El, HEADER_H, ibtn, icon_button, media_thumb, space, txt, with_tip};
use crate::app::{App, Message};
use crate::icons::Icon;
use crate::photo::Photo;
use crate::style::{self, BOLD, Tokens};

const INFO_W: f32 = 280.0;
const FILMSTRIP_H: f32 = 134.0;
const THUMB_W: f32 = 112.0;
const THUMB_GAP: f32 = 12.0;
const PHOTO_PAD: f32 = 48.0;

impl App {
    pub(super) fn photo_view(&self, t: Tokens) -> El<'_> {
        let docked = self.photo_info_open && self.win_size.width - INFO_W >= 480.0;
        let (w, h) = self.photo_info.as_ref().map_or(self.photo_pixels, ImageInfo::display_size);
        let viewport = iced::Size::new(
            (self.win_size.width - 2.0 * PHOTO_PAD - if docked { INFO_W } else { 0.0 }).max(1.0),
            (self.win_size.height - HEADER_H - FILMSTRIP_H - 16.0).max(1.0),
        );
        let zoom = self.photo_transform.fit_scale((w, h), viewport) * self.photo_transform.zoom * 100.0;
        let zoom = if w == 0 { "Fit".to_owned() } else if self.photo_transform.zoom == 1.0 {
            format!("Fit · {zoom:.0}%")
        } else {
            format!("{zoom:.0}%")
        };

        let tool = |icon, tip, msg, active| icon_button(t, icon, tip, Some(msg), active, tooltip::Position::Bottom);
        let mut actions = row![
            tool(Icon::ZoomOut, "Zoom out", Message::PhotoZoom(0.8), false),
            with_tip(
                t,
                button(container(txt(zoom, t.sm, t.text)).center_x(Length::Fill)).width(76).height(t.ctl_h)
                    .padding(0).style(style::ghost(t)).on_press(Message::PhotoFit).into(),
                "Fit photo",
                tooltip::Position::Bottom,
            ),
            tool(Icon::ZoomIn, "Zoom in", Message::PhotoZoom(1.25), false),
            tool(Icon::Info, "EXIF", Message::PhotoInfoToggle, self.photo_info_open),
        ].align_y(Alignment::Center);
        if self.win_size.width >= 930.0 {
            actions = actions
                .push(tool(Icon::Rotate, "Rotate clockwise", Message::PhotoRotate, false))
                .push(tool(Icon::Slideshow, "Toggle slideshow", Message::PhotoSlideshow, self.slideshow_running()));
        }
        let header = self.title_bar(t, self.title_text(), Some(actions.into()), false);
        let image: El<'_> = if let Some(handle) = &self.photo {
            Photo { handle, pixels: self.photo_pixels, transform: self.photo_transform }.into()
        } else {
            container(txt(self.home_error.as_deref().unwrap_or("Loading photo…"), t.md, t.muted))
                .center(Length::Fill).into()
        };
        let mut area = stack![
            container(image).width(Length::Fill).height(Length::Fill).padding([8.0, PHOTO_PAD]),
        ];
        for (active, icon, label, message, alignment) in [
            (self.photo_index > 0, Icon::PrevPhoto, "Previous photo", Message::Prev, Alignment::Start),
            (self.photo_index + 1 < self.photo_paths.len(), Icon::NextPhoto, "Next photo", Message::Next, Alignment::End),
        ] {
            if active {
                let arrow = button(container(icon.view(20.0, t.text)).center(Length::Fill))
                    .width(t.ctl_h).height(t.ctl_h).padding(0).style(style::action(t, Some(t.surface))).on_press(message);
                area = area.push(container(with_tip(t, arrow.into(), label, tooltip::Position::Top))
                    .width(Length::Fill).height(Length::Fill).align_x(alignment).align_y(Alignment::Center).padding(8));
            }
        }
        let body = if self.photo_info_open {
            self.with_panel(area.into(), self.exif_panel(t), INFO_W, docked, false, Message::PhotoInfoToggle)
        } else {
            area.into()
        };
        column![header, container(body).width(Length::Fill).height(Length::Fill), self.filmstrip(t)].into()
    }

    fn filmstrip(&self, t: Tokens) -> El<'_> {
        let mut strip = row![].spacing(THUMB_GAP).align_y(Alignment::Center);
        for (index, (path, thumb)) in self.photo_paths.iter().zip(&self.photo_thumbs).enumerate() {
            let selected = index == self.photo_index;
            let preview = if let Some(handle) = thumb {
                image(handle.clone()).width(THUMB_W).height(75).content_fit(iced::ContentFit::Cover)
                    .border_radius(t.r_sm).into()
            } else {
                media_thumb(t, None, Icon::Film, THUMB_W, 75.0)
            };
            let button = button(column![
                preview,
                container(space().width(THUMB_W).height(2)).style(style::fill(
                    if selected { t.accent } else { Color::TRANSPARENT }, 0.0,
                )),
            ].spacing(7)).width(THUMB_W).padding(0).style(style::ghost(t)).on_press(Message::PhotoSelect(index));
            let name = path.file_name().and_then(|name| name.to_str()).unwrap_or("Photo");
            strip = strip.push(with_tip(t, button.into(), name, tooltip::Position::Top));
        }
        let strip_width = self.photo_paths.len() as f32 * (THUMB_W + THUMB_GAP) + 48.0 - THUMB_GAP;
        let pane: El<'_> = if strip_width > self.win_size.width {
            scrollable(container(strip).padding([0, 24]))
                .horizontal().id(iced::widget::Id::new("photo-filmstrip")).width(Length::Fill)
                .on_scroll(|viewport| Message::PhotoScroll {
                    first: (viewport.absolute_offset().x / (THUMB_W + THUMB_GAP)).floor().max(0.0) as usize,
                    count: (viewport.bounds().width / (THUMB_W + THUMB_GAP)).ceil().max(1.0) as usize,
                })
                .into()
        } else { strip.into() };
        container(pane).center_x(Length::Fill).center_y(FILMSTRIP_H).into()
    }

    fn exif_panel(&self, t: Tokens) -> El<'_> {
        let mut details = column![].spacing(16).width(Length::Fill);
        if let Some(info) = &self.photo_info {
            let (w, h) = info.display_size();
            let exif = info.exif.as_ref();
            let row = |name, value: String| row![
                txt(name, t.sm, t.muted).width(Length::Fill),
                txt(value, t.sm, t.text).align_x(Alignment::End),
            ].spacing(8);
            details = details.push(row("Dimensions", format!("{w} × {h}")));
            if let Some(exif) = exif {
                if let Some(camera) = &exif.camera {
                    details = details.push(row("Camera", camera.clone()));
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
            }
        }
        container(column![
            row![
                txt("EXIF", t.lg, t.text).font(BOLD).width(Length::Fill),
                ibtn(t, Icon::Close, "Collapse EXIF", Message::PhotoInfoToggle, false),
            ].align_y(Alignment::Center),
            txt(self.title_text(), t.sm, t.muted),
            space().height(24),
            scrollable(details).height(Length::Fill),
        ]).padding([16, 24]).width(Length::Fill).height(Length::Fill).style(style::fill(t.surface, 0.0)).into()
    }
}
