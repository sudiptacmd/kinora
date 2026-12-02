//! Subtitle overlay drawn over the video and the Subtitles settings tab.

use std::sync::Arc;

use iced::widget::{
    button, column, container, image, responsive, rich_text, row, span, stack, text_input,
};
use iced::{Alignment, Color, Element, Length, Padding, Size};
use kinora_subtitle::Rgba;

use super::{El, space, txt};
use crate::app::{App, Message};
use crate::style::{self, BOLD, FONT, Tokens};
use crate::subs::SubMsg;
use crate::subs::TextField;
use crate::subs::render::{
    BitmapCue, Placement, Rect, RenderCue, Side, StyledText, placement, video_rect,
};

/// Height of the transport controls that subtitles stay above while they are visible.
const CONTROLS_HEIGHT: f32 = 100.0;
/// Subtitle em size as a share of the video height for tracks without their own style.
const BASE_SIZE: f32 = 0.046;
/// libass font sizes describe the line box, which is a bit taller than the em.
const ASS_EM: f32 = 0.86;

fn color(c: Rgba) -> Color {
    Color::from_rgba8(c.r, c.g, c.b, f32::from(c.a) / 255.0)
}

/// How one text cue looks, in overlay pixels.
#[derive(Debug, Clone, PartialEq)]
pub struct Look {
    pub size: f32,
    pub fill: Color,
    pub outline: Color,
    pub outline_width: f32,
    pub shadow: Color,
    pub shadow_depth: f32,
    /// Opaque box behind the text (ASS border style 3).
    pub boxed: Option<Color>,
    pub margins: (f32, f32, f32),
    pub bold: bool,
    pub italic: bool,
}

pub fn look(cue: &StyledText, rect: Rect, user_scale: f32) -> Look {
    let sx = rect.w / cue.play_res.0.max(1.0);
    let sy = rect.h / cue.play_res.1.max(1.0);
    match &cue.style {
        Some(st) => Look {
            size: (st.size * ASS_EM * sy * user_scale).max(6.0),
            fill: color(st.primary),
            outline: color(st.outline_color),
            outline_width: (st.outline * sy * user_scale).clamp(0.0, 8.0),
            shadow: color(st.back),
            shadow_depth: (st.shadow * sy * user_scale).clamp(0.0, 8.0),
            boxed: (st.border_style == 3).then(|| color(st.outline_color)),
            margins: (
                cue.margin_l.unwrap_or(st.margin_l as f32) * sx,
                cue.margin_r.unwrap_or(st.margin_r as f32) * sx,
                cue.margin_v.unwrap_or(st.margin_v as f32) * sy,
            ),
            bold: st.bold,
            italic: st.italic,
        },
        None => {
            let size = (rect.h * BASE_SIZE * user_scale).max(10.0);
            Look {
                size,
                fill: Color::WHITE,
                outline: Color::from_rgba(0.0, 0.0, 0.0, 0.95),
                outline_width: (size * 0.065).clamp(1.0, 3.5),
                shadow: Color::from_rgba(0.0, 0.0, 0.0, 0.55),
                shadow_depth: (size * 0.05).max(1.0),
                boxed: None,
                margins: (rect.w * 0.05, rect.w * 0.05, rect.h * 0.045),
                bold: false,
                italic: false,
            }
        }
    }
}

/// Offsets of the outline copies: a ring of eight at `radius`.
pub fn outline_offsets(radius: f32) -> Vec<(f32, f32)> {
    if radius < 0.5 {
        return Vec::new();
    }
    let d = radius * std::f32::consts::FRAC_1_SQRT_2;
    vec![
        (radius, 0.0),
        (-radius, 0.0),
        (0.0, radius),
        (0.0, -radius),
        (d, d),
        (d, -d),
        (-d, d),
        (-d, -d),
    ]
}

fn font(bold: bool, italic: bool) -> iced::Font {
    iced::Font {
        style: if italic {
            iced::font::Style::Italic
        } else {
            iced::font::Style::Normal
        },
        ..if bold { BOLD } else { FONT }
    }
}

fn side(side: Side) -> Alignment {
    match side {
        Side::Start => Alignment::Start,
        Side::Center => Alignment::Center,
        Side::End => Alignment::End,
    }
}

/// One copy of the text, shifted by `(dx, dy)` and tinted with `tint` (or its own colours).
fn text_copy<'a>(
    cues: &[&StyledText],
    look: &Look,
    place: &Placement,
    dx: f32,
    dy: f32,
    tint: Option<Color>,
) -> El<'a> {
    let mut spans = Vec::new();
    for (i, cue) in cues.iter().enumerate() {
        if i > 0 {
            spans.push(span("\n").size(look.size).font(font(false, false)));
        }
        for part in &cue.spans {
            let own = part.style.color.map_or(look.fill, color);
            let mut s = span(part.text.clone())
                .size(look.size)
                .font(font(
                    part.style.bold || look.bold,
                    part.style.italic || look.italic,
                ))
                .color(tint.map_or(own, |t| Color {
                    a: t.a * own.a,
                    ..t
                }))
                .underline(part.style.underline)
                .strikethrough(part.style.strike);
            if let (Some(bg), None) = (look.boxed, tint) {
                s = s.background(bg).padding(Padding::from([1.0, 6.0]));
            }
            spans.push(s);
        }
    }
    let m = look.outline_width.max(look.shadow_depth).ceil() + 1.0;
    let pad = Padding {
        top: m + dy,
        bottom: m - dy,
        left: m + dx,
        right: m - dx,
    };
    let pad = Padding {
        top: pad.top.max(0.0),
        bottom: pad.bottom.max(0.0),
        left: pad.left.max(0.0),
        right: pad.right.max(0.0),
    };
    let text = rich_text::<(), Message, _, _>(spans)
        .width(Length::Fill)
        .align_x(side(place.h_side));
    container(text)
        .width(Length::Fill)
        .height(Length::Fill)
        .align_y(side(place.v_side))
        .padding(pad)
        .into()
}

fn text_group<'a>(
    cues: &[&StyledText],
    rect: Rect,
    user_scale: f32,
    bottom_limit: Option<f32>,
) -> El<'a> {
    let first = cues[0];
    let look = look(first, rect, user_scale);
    let pos = first.pos.map(|(x, y)| {
        (
            x * rect.w / first.play_res.0.max(1.0),
            y * rect.h / first.play_res.1.max(1.0),
        )
    });
    let place = placement(first.align, pos, look.margins, rect, bottom_limit);
    let mut layers: Vec<El<'a>> = Vec::new();
    if look.boxed.is_none() {
        if look.shadow_depth > 0.0 && look.shadow.a > 0.0 {
            let d = look.shadow_depth;
            layers.push(text_copy(cues, &look, &place, d, d, Some(look.shadow)));
        }
        for (dx, dy) in outline_offsets(look.outline_width) {
            layers.push(text_copy(cues, &look, &place, dx, dy, Some(look.outline)));
        }
    }
    layers.push(text_copy(cues, &look, &place, 0.0, 0.0, None));
    let inner = container(stack(layers)).width(place.w).height(place.h);
    container(inner)
        .width(Length::Fill)
        .height(Length::Fill)
        .padding(Padding {
            left: place.x.max(0.0),
            top: place.y.max(0.0),
            ..Padding::ZERO
        })
        .into()
}

fn bitmap_layer<'a>(cue: &BitmapCue, rect: Rect) -> El<'a> {
    let scale = rect.w / cue.canvas.0 as f32;
    let layers: Vec<El<'a>> = cue
        .rects
        .iter()
        .map(|r| {
            let pic = image(r.handle.clone())
                .width(r.w as f32 * scale)
                .height(r.h as f32 * scale)
                .filter_method(image::FilterMethod::Linear);
            container(pic)
                .width(Length::Fill)
                .height(Length::Fill)
                .padding(Padding {
                    left: rect.x + r.x as f32 * scale,
                    top: rect.y + r.y as f32 * scale,
                    ..Padding::ZERO
                })
                .into()
        })
        .collect();
    stack(layers).into()
}

/// Everything visible at one moment, laid out on a `size` canvas that holds the video.
pub fn cue_layers<'a>(
    cues: &[Arc<RenderCue>],
    size: Size,
    aspect: f32,
    user_scale: f32,
    controls: f32,
) -> El<'a> {
    let rect = video_rect((size.width, size.height), aspect);
    let bottom_limit = (controls > 0.0).then_some(size.height - CONTROLS_HEIGHT * controls - 6.0);
    let mut layers: Vec<El<'a>> = Vec::new();
    // Plain cues sharing an alignment stack in one block instead of overprinting each other.
    let mut plain: Vec<(u8, Vec<&StyledText>)> = Vec::new();
    for cue in cues {
        match &**cue {
            RenderCue::Text(text) if text.style.is_none() && text.pos.is_none() => {
                match plain.iter_mut().find(|(align, _)| *align == text.align) {
                    Some((_, group)) => group.push(text),
                    None => plain.push((text.align, vec![text])),
                }
            }
            RenderCue::Text(text) => {
                layers.push(text_group(&[text], rect, user_scale, bottom_limit))
            }
            RenderCue::Bitmap(bitmap) => layers.push(bitmap_layer(bitmap, rect)),
        }
    }
    for (_, group) in plain {
        layers.push(text_group(&group, rect, user_scale, bottom_limit));
    }
    stack(layers)
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
}

impl App {
    /// Subtitle layer for the player, or `None` when no cue is on screen (then no widget exists
    /// and nothing is laid out or drawn).
    pub(super) fn subtitle_layer(&self, controls_fade: f32) -> Option<El<'_>> {
        if self.subs.visible.is_empty() {
            return None;
        }
        let cues = self.subs.visible.clone();
        let aspect = self.aspect();
        let scale = self.cfg.subtitle_size.clamp(0.5, 3.0);
        let controls = if self.overlay_controls() {
            controls_fade
        } else {
            0.0
        };
        let layer: Element<'_, Message> =
            responsive(move |size| cue_layers(&cues, size, aspect, scale, controls)).into();
        Some(layer)
    }

    pub(super) fn subtitles_tab(&self, t: Tokens) -> El<'_> {
        let size_button = |label: &'static str, value: f32| {
            let selected = (self.cfg.subtitle_size - value).abs() < 0.01;
            button(
                container(txt(label, t.md, if selected { t.accent } else { t.text }))
                    .center_y(Length::Fill),
            )
            .padding([0, 12])
            .height(t.ctl_h)
            .style(style::ghost(t))
            .on_press(Message::Sub(SubMsg::SetSize(value)))
        };
        let field = |label: &'static str,
                     hint: &'static str,
                     value: &str,
                     field: TextField,
                     secure: bool|
         -> El<'_> {
            column![
                txt(label, t.md, t.text).font(style::bold()),
                text_input("", value)
                    .font(style::font())
                    .on_input(move |v| Message::Sub(SubMsg::SetText(field, v)))
                    .secure(secure)
                    .size(t.md)
                    .padding(10)
                    .style(style::composer(t)),
                txt(hint, t.sm, t.muted),
            ]
            .spacing(6)
            .into()
        };
        column![
            txt("Subtitles", t.xl, t.text).font(style::bold()),
            field(
                "Preferred subtitle languages",
                "Comma separated, best first (en, es). Empty uses your system language, then English.",
                &self.cfg.subtitle_languages, TextField::SubtitleLanguages, false,
            ),
            field(
                "Preferred audio languages",
                "Comma separated. Empty keeps the track the file marks as default.",
                &self.cfg.audio_languages, TextField::AudioLanguages, false,
            ),
            column![
                txt("Size", t.md, t.text).font(style::bold()),
                row![
                    size_button("Small", 0.8), size_button("Medium", 1.0), size_button("Large", 1.3), size_button("Huge", 1.7),
                ].spacing(8),
            ].spacing(6),
            space().height(8),
            txt("Online subtitle search", t.lg, t.text).font(style::bold()),
            txt(
                "Nothing is sent until you press Search in the subtitle panel. A search sends the video's file hash and the title parsed from its file name to OpenSubtitles and SubDL, never the file path. Keys are stored as plain text in your Kinora config folder.",
                t.sm, t.muted,
            ),
            field(
                "OpenSubtitles API key",
                "Get a free key at opensubtitles.com/consumers (create an API consumer).",
                &self.cfg.opensubtitles_key.0, TextField::OpenSubtitlesKey, true,
            ),
            field(
                "SubDL API key",
                "Get a key at subdl.com/panel/api.",
                &self.cfg.subdl_key.0, TextField::SubdlKey, true,
            ),
        ].spacing(20).max_width(640).into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::subs::render::DEFAULT_PLAY_RES;
    use kinora_subtitle::AssStyle;

    fn plain() -> StyledText {
        StyledText {
            spans: vec![],
            style: None,
            align: 2,
            pos: None,
            play_res: DEFAULT_PLAY_RES,
            margin_l: None,
            margin_r: None,
            margin_v: None,
        }
    }

    const RECT: Rect = Rect {
        x: 0.0,
        y: 0.0,
        w: 1920.0,
        h: 1080.0,
    };

    #[test]
    fn plain_subtitles_scale_with_video_height_and_setting() {
        let normal = look(&plain(), RECT, 1.0);
        assert!((normal.size - 1080.0 * BASE_SIZE).abs() < 0.01);
        let big = look(&plain(), RECT, 1.5);
        assert!((big.size / normal.size - 1.5).abs() < 0.01);
        let small_video = look(
            &plain(),
            Rect {
                w: 640.0,
                h: 360.0,
                ..RECT
            },
            1.0,
        );
        assert!(small_video.size < normal.size);
        assert!(normal.outline_width >= 1.0 && normal.boxed.is_none());
    }

    #[test]
    fn ass_styles_scale_from_script_to_video_resolution() {
        let cue = StyledText {
            style: Some(AssStyle {
                size: 36.0,
                outline: 3.0,
                shadow: 2.0,
                margin_v: 18,
                ..AssStyle::default()
            }),
            play_res: (640.0, 360.0),
            ..plain()
        };
        let l = look(&cue, RECT, 1.0);
        assert!((l.size - 36.0 * ASS_EM * 3.0).abs() < 0.01);
        assert!((l.outline_width - 8.0).abs() < 0.01, "clamped to 8 px");
        assert!((l.margins.2 - 54.0).abs() < 0.01);
        let overridden = StyledText {
            margin_v: Some(40.0),
            ..cue
        };
        assert!((look(&overridden, RECT, 1.0).margins.2 - 120.0).abs() < 0.01);
    }

    #[test]
    fn box_style_uses_the_outline_colour() {
        let cue = StyledText {
            style: Some(AssStyle {
                border_style: 3,
                ..AssStyle::default()
            }),
            ..plain()
        };
        assert!(look(&cue, RECT, 1.0).boxed.is_some());
    }

    #[test]
    fn outline_ring() {
        assert!(outline_offsets(0.2).is_empty());
        let ring = outline_offsets(2.0);
        assert_eq!(ring.len(), 8);
        assert!(
            ring.iter()
                .all(|(x, y)| ((x * x + y * y).sqrt() - 2.0).abs() < 1e-4)
        );
    }
}
