//! Renderer-independent subtitle cues: ASS event parsing, style resolution and placement maths.

use iced::widget::image::Handle;
use kinora_core::{Micros, SubtitleEvent, SubtitlePayload};
use kinora_subtitle::{
    AssEvent, AssStyle, Cue, CueContent, DEFAULT_CUE_DURATION, Span, TextStyle, Track, ass,
};

/// Script resolution libass assumes when a script declares none.
pub const DEFAULT_PLAY_RES: (f32, f32) = (384.0, 288.0);

/// A text cue with everything the view needs to draw it.
#[derive(Debug, Clone, PartialEq)]
pub struct StyledText {
    pub spans: Vec<Span>,
    /// ASS style for fully styled tracks; `None` draws with the app's own subtitle look.
    pub style: Option<AssStyle>,
    /// Numpad alignment 1-9.
    pub align: u8,
    /// `\pos` in script coordinates.
    pub pos: Option<(f32, f32)>,
    pub play_res: (f32, f32),
    /// Per-event margin overrides (script pixels); `None` uses the style or the default.
    pub margin_l: Option<f32>,
    pub margin_r: Option<f32>,
    pub margin_v: Option<f32>,
}

#[derive(Debug, Clone)]
pub struct BitmapRect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
    pub handle: Handle,
}

#[derive(Debug, Clone)]
pub struct BitmapCue {
    pub canvas: (u32, u32),
    pub rects: Vec<BitmapRect>,
}

#[derive(Debug, Clone)]
pub enum RenderCue {
    Text(StyledText),
    Bitmap(BitmapCue),
}

fn plain_text(text: &str, style: TextStyle) -> StyledText {
    StyledText {
        spans: vec![Span {
            text: text.to_owned(),
            style,
        }],
        style: None,
        align: 2,
        pos: None,
        play_res: DEFAULT_PLAY_RES,
        margin_l: None,
        margin_r: None,
        margin_v: None,
    }
}

fn from_ass_event(
    event: &AssEvent,
    styles: &[AssStyle],
    play_res: Option<(u32, u32)>,
    styled: bool,
) -> StyledText {
    let style = styled.then(|| {
        styles
            .iter()
            .find(|s| s.name.eq_ignore_ascii_case(&event.style))
            .or_else(|| {
                styles
                    .iter()
                    .find(|s| s.name.eq_ignore_ascii_case("Default"))
            })
            .cloned()
            .unwrap_or_default()
    });
    let over = |value: i32| (value > 0).then_some(value as f32);
    StyledText {
        spans: event.spans.clone(),
        align: event
            .alignment
            .or(style.as_ref().map(|s| s.alignment))
            .unwrap_or(2)
            .clamp(1, 9),
        style,
        pos: event.pos,
        play_res: play_res.map_or(DEFAULT_PLAY_RES, |(w, h)| {
            (w.max(1) as f32, h.max(1) as f32)
        }),
        margin_l: over(event.margin_l),
        margin_r: over(event.margin_r),
        margin_v: over(event.margin_v),
    }
}

/// Convert a cue of an external subtitle file.
pub fn cue_to_render(cue: &Cue, track: &Track) -> RenderCue {
    RenderCue::Text(match &cue.content {
        CueContent::Text(text) => StyledText {
            spans: text.spans.clone(),
            align: text.alignment.unwrap_or(2).clamp(1, 9),
            ..plain_text("", TextStyle::default())
        },
        CueContent::Ass(event) => from_ass_event(event, track.styles(), track.play_res(), true),
    })
}

const EVENT_HEAD: &str =
    "[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n";

/// Styles of an embedded track's codec header, used to interpret its event lines.
#[derive(Debug, Clone, Default)]
pub struct AssContext {
    prefix: String,
    styles: Vec<AssStyle>,
    play_res: Option<(u32, u32)>,
    /// Full ASS/SSA track (own styles) rather than SRT/WebVTT/mov_text converted by FFmpeg.
    styled: bool,
}

impl AssContext {
    pub fn new(header: &str, styled: bool) -> Self {
        let cut = header
            .to_ascii_lowercase()
            .find("[events]")
            .unwrap_or(header.len());
        let mut prefix = header[..cut].to_owned();
        if !prefix.is_empty() && !prefix.ends_with('\n') {
            prefix.push('\n');
        }
        let probe = ass::parse_str(&format!("{prefix}{EVENT_HEAD}"));
        Self {
            styles: probe.styles().to_vec(),
            play_res: probe.play_res(),
            prefix,
            styled,
        }
    }

    /// Parse the `ReadOrder,Layer,Style,Name,MarginL,MarginR,MarginV,Effect,Text` payload FFmpeg
    /// produces for text subtitles. Returns `None` for empty or malformed lines.
    pub fn parse_line(&self, line: &str) -> Option<StyledText> {
        let fields: Vec<&str> = line.splitn(9, ',').collect();
        if fields.len() < 9 {
            return self.parse_plain(line);
        }
        let [_, layer, style, name, ml, mr, mv, effect, text] = fields[..] else {
            return self.parse_plain(line);
        };
        let dialogue = format!(
            "Dialogue: {layer},0:00:00.00,9:59:59.99,{style},{name},{ml},{mr},{mv},{effect},{text}\n"
        );
        let doc = format!("{}{EVENT_HEAD}{dialogue}", self.prefix);
        let track = ass::parse_str(&doc);
        match &track.cues().first()?.content {
            CueContent::Ass(event) => Some(from_ass_event(
                event,
                &self.styles,
                self.play_res,
                self.styled,
            )),
            CueContent::Text(_) => None,
        }
    }

    fn parse_plain(&self, text: &str) -> Option<StyledText> {
        let text = text.trim();
        (!text.is_empty()).then(|| plain_text(text, TextStyle::default()))
    }
}

/// A decoded embedded event, ready to be shown between `start` and `end`.
#[derive(Debug, Clone)]
pub struct Decoded {
    pub start: Micros,
    pub end: Micros,
    pub cue: Option<RenderCue>,
    pub bitmap: bool,
}

/// Interpret one pipeline event. `None` for unusable text events.
pub fn decode_event(event: SubtitleEvent, ctx: &AssContext) -> Option<Decoded> {
    match event.payload {
        SubtitlePayload::Text(text, is_ass) => {
            let styled = if is_ass {
                ctx.parse_line(&text)?
            } else {
                ctx.parse_plain(&text)?
            };
            let end = if event.end <= event.start || event.end == Micros::MAX {
                event.start.saturating_add(DEFAULT_CUE_DURATION * 2)
            } else {
                event.end
            };
            Some(Decoded {
                start: event.start,
                end,
                cue: Some(RenderCue::Text(styled)),
                bitmap: false,
            })
        }
        SubtitlePayload::Bitmap {
            rects,
            canvas_w,
            canvas_h,
        } => {
            let cue = (!rects.is_empty() && canvas_w > 0 && canvas_h > 0).then(|| {
                RenderCue::Bitmap(BitmapCue {
                    canvas: (canvas_w, canvas_h),
                    rects: rects
                        .into_iter()
                        .filter(|r| {
                            r.w > 0 && r.h > 0 && r.rgba.len() == r.w as usize * r.h as usize * 4
                        })
                        .map(|r| BitmapRect {
                            x: r.x,
                            y: r.y,
                            w: r.w,
                            h: r.h,
                            handle: Handle::from_rgba(r.w, r.h, r.rgba),
                        })
                        .collect(),
                })
            });
            Some(Decoded {
                start: event.start,
                end: event.end,
                cue,
                bitmap: true,
            })
        }
    }
}

// ---- placement ------------------------------------------------------------------------------

/// A rectangle in overlay coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn right(&self) -> f32 {
        self.x + self.w
    }
    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Start,
    Center,
    End,
}

/// Box a cue's text is laid out in; the text is aligned inside by `h`/`v`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Placement {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub h_side: Side,
    pub v_side: Side,
}

pub fn sides(align: u8) -> (Side, Side) {
    let h = match (align.clamp(1, 9) - 1) % 3 {
        0 => Side::Start,
        1 => Side::Center,
        _ => Side::End,
    };
    let v = match (align.clamp(1, 9) - 1) / 3 {
        0 => Side::End,
        1 => Side::Center,
        _ => Side::Start,
    };
    (h, v)
}

/// Where to put a cue on the video `rect`.
///
/// `margins` are `(left, right, vertical)` in overlay pixels, `pos` is the already scaled
/// `\pos` anchor, and `bottom_limit` is a y coordinate bottom-aligned cues must stay above
/// (the transport controls while they are visible).
pub fn placement(
    align: u8,
    pos: Option<(f32, f32)>,
    margins: (f32, f32, f32),
    rect: Rect,
    bottom_limit: Option<f32>,
) -> Placement {
    let (h_side, v_side) = sides(align);
    let (ml, mr, mv) = margins;
    let (ax, ay) = match pos {
        Some((x, y)) => (rect.x + x, rect.y + y),
        None => (
            match h_side {
                Side::Start => rect.x + ml,
                Side::Center => rect.x + (ml + rect.w - mr) / 2.0,
                Side::End => rect.right() - mr,
            },
            match v_side {
                Side::Start => rect.y + mv,
                Side::Center => rect.y + rect.h / 2.0,
                Side::End => rect.bottom() - mv,
            },
        ),
    };
    let ay = match (v_side, bottom_limit) {
        (Side::End, Some(limit)) if pos.is_none() => ay.min(limit),
        _ => ay,
    };
    let (x, w) = match h_side {
        Side::Start => (ax, rect.right() - ax),
        Side::End => (rect.x, ax - rect.x),
        Side::Center => {
            let half = if pos.is_some() {
                (ax - rect.x).min(rect.right() - ax)
            } else {
                (rect.w - ml - mr) / 2.0
            };
            (ax - half, half * 2.0)
        }
    };
    let (y, h) = match v_side {
        Side::Start => (ay, rect.bottom() - ay),
        Side::End => (rect.y, ay - rect.y),
        Side::Center => {
            let half = (ay - rect.y).min(rect.bottom() - ay);
            (ay - half, half * 2.0)
        }
    };
    Placement {
        x,
        y,
        w: w.max(1.0),
        h: h.max(1.0),
        h_side,
        v_side,
    }
}

/// The picture area (letterboxed) inside an `area` that is filled by a video of `aspect`.
pub fn video_rect(area: (f32, f32), aspect: f32) -> Rect {
    let (aw, ah) = area;
    if !(aspect.is_finite() && aspect > 0.0) || aw <= 0.0 || ah <= 0.0 {
        return Rect {
            x: 0.0,
            y: 0.0,
            w: aw.max(0.0),
            h: ah.max(0.0),
        };
    }
    let (w, h) = if aw / ah > aspect {
        (ah * aspect, ah)
    } else {
        (aw, aw / aspect)
    };
    Rect {
        x: (aw - w) / 2.0,
        y: (ah - h) / 2.0,
        w,
        h,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEADER: &str = "[Script Info]\nScriptType: v4.00+\nPlayResX: 640\nPlayResY: 360\n\n[V4+ Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\nStyle: Default,Arial,24,&H00FFFFFF,&H000000FF,&H00000000,&H80000000,0,0,0,0,100,100,0,0,1,2,1,2,10,10,12,1\nStyle: Sign,Arial,30,&H0000FFFF,&H000000FF,&H00000000,&H80000000,-1,0,0,0,100,100,0,0,1,2,0,8,10,10,20,1\n\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n";

    #[test]
    fn parses_ffmpeg_event_lines_with_styles() {
        let ctx = AssContext::new(HEADER, true);
        let cue = ctx
            .parse_line("3,0,Sign,,0,0,0,,{\\i1}Top, sign{\\c&H0000FF&} red")
            .expect("cue");
        assert_eq!(cue.align, 8);
        assert_eq!(cue.play_res, (640.0, 360.0));
        let style = cue.style.as_ref().expect("styled");
        assert_eq!(style.name, "Sign");
        assert!(style.bold);
        assert_eq!(cue.spans[0].text, "Top, sign");
        assert!(cue.spans[0].style.italic);
        assert_eq!(
            cue.spans[1].style.color.map(|c| (c.r, c.g, c.b)),
            Some((255, 0, 0))
        );
        assert_eq!(cue.margin_v, None);
    }

    #[test]
    fn line_overrides_alignment_position_and_margin() {
        let ctx = AssContext::new(HEADER, true);
        let cue = ctx
            .parse_line("0,0,Default,,5,6,40,,{\\an9\\pos(100,50)}Hi")
            .expect("cue");
        assert_eq!(cue.align, 9);
        assert_eq!(cue.pos, Some((100.0, 50.0)));
        assert_eq!(
            (cue.margin_l, cue.margin_r, cue.margin_v),
            (Some(5.0), Some(6.0), Some(40.0))
        );
    }

    #[test]
    fn converted_text_tracks_ignore_the_header_style() {
        let ctx = AssContext::new(HEADER, false);
        let cue = ctx
            .parse_line("0,0,Default,,0,0,0,,Line one\\NLine two")
            .expect("cue");
        assert!(cue.style.is_none());
        assert_eq!(cue.align, 2);
        assert_eq!(
            cue.spans
                .iter()
                .map(|s| s.text.as_str())
                .collect::<String>(),
            "Line one\nLine two"
        );
    }

    #[test]
    fn plain_and_malformed_lines() {
        let ctx = AssContext::new("", false);
        assert!(ctx.parse_line("   ").is_none());
        let cue = ctx.parse_line("just text").expect("plain");
        assert_eq!(cue.spans[0].text, "just text");
        assert!(ctx.parse_line("0,0,Default,,0,0,0,,").is_none());
    }

    #[test]
    fn decodes_events_and_bitmap_clears() {
        let ctx = AssContext::new(HEADER, true);
        let text = SubtitleEvent {
            start: 1,
            end: Micros::MAX,
            payload: SubtitlePayload::Text("0,0,Default,,0,0,0,,x".into(), true),
        };
        let decoded = decode_event(text, &ctx).expect("text");
        assert!(decoded.end > decoded.start && decoded.end < Micros::MAX);
        let clear = SubtitleEvent {
            start: 5,
            end: Micros::MAX,
            payload: SubtitlePayload::Bitmap {
                rects: vec![],
                canvas_w: 1920,
                canvas_h: 1080,
            },
        };
        let decoded = decode_event(clear, &ctx).expect("bitmap");
        assert!(decoded.bitmap && decoded.cue.is_none());
        let shown = SubtitleEvent {
            start: 6,
            end: Micros::MAX,
            payload: SubtitlePayload::Bitmap {
                rects: vec![kinora_core::SubtitleRect {
                    x: 1,
                    y: 2,
                    w: 2,
                    h: 1,
                    rgba: vec![0; 8],
                }],
                canvas_w: 1920,
                canvas_h: 1080,
            },
        };
        assert!(matches!(
            decode_event(shown, &ctx).and_then(|d| d.cue),
            Some(RenderCue::Bitmap(_))
        ));
    }

    #[test]
    fn video_rect_letterboxes() {
        let wide = video_rect((1000.0, 1000.0), 2.0);
        assert_eq!((wide.w, wide.h, wide.y), (1000.0, 500.0, 250.0));
        let tall = video_rect((1000.0, 500.0), 1.0);
        assert_eq!((tall.w, tall.h, tall.x), (500.0, 500.0, 250.0));
    }

    #[test]
    fn bottom_centre_placement_respects_the_controls() {
        let rect = Rect {
            x: 0.0,
            y: 0.0,
            w: 1000.0,
            h: 600.0,
        };
        let p = placement(2, None, (20.0, 20.0, 30.0), rect, None);
        assert_eq!((p.h_side, p.v_side), (Side::Center, Side::End));
        assert_eq!((p.x, p.w, p.y, p.h), (20.0, 960.0, 0.0, 570.0));
        let raised = placement(2, None, (20.0, 20.0, 30.0), rect, Some(480.0));
        assert_eq!(raised.h, 480.0);
        let top = placement(8, None, (20.0, 20.0, 30.0), rect, Some(480.0));
        assert_eq!((top.y, top.v_side), (30.0, Side::Start));
    }

    #[test]
    fn positioned_cues_anchor_on_the_point() {
        let rect = Rect {
            x: 100.0,
            y: 50.0,
            w: 800.0,
            h: 400.0,
        };
        let p = placement(5, Some((200.0, 100.0)), (0.0, 0.0, 0.0), rect, None);
        assert_eq!((p.h_side, p.v_side), (Side::Center, Side::Center));
        assert_eq!((p.x, p.w), (100.0 + 200.0 - 200.0, 400.0));
        assert_eq!((p.y, p.h), (50.0, 200.0));
        let right = placement(3, Some((700.0, 300.0)), (0.0, 0.0, 0.0), rect, None);
        assert_eq!((right.h_side, right.v_side), (Side::End, Side::End));
        assert_eq!(right.x + right.w, 800.0);
    }
}
