//! ASS / SSA parser: `[Script Info]`, `[V4+ Styles]` / `[V4 Styles]`, `[Events]`.
//!
//! Supported override tags: `\pos \move(start point) \an \a \b \i \u \s \c \1c \r \N \n \h \p`.
//! Everything else (`\fad`, `\t`, `\clip`, `\blur`, ...) is stripped without affecting the text.

use crate::error::{Error, Result};
use crate::model::{
    AssEvent, AssStyle, Cue, CueContent, DEFAULT_CUE_DURATION, Format, Rgba, TextStyle, Track,
};
use crate::text::{
    MAX_CUES, MAX_INPUT_BYTES, SpanBuilder, decode_text, normalize_newlines, parse_timestamp,
};

/// Parse ASS/SSA bytes. Only fails on oversized input.
pub fn parse(bytes: &[u8]) -> Result<Track> {
    if bytes.len() > MAX_INPUT_BYTES {
        return Err(Error::InputTooLarge {
            size: bytes.len(),
            max: MAX_INPUT_BYTES,
        });
    }
    Ok(parse_str(&decode_text(bytes)))
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum Section {
    None,
    Info,
    Styles,
    Events,
    Other,
}

const DEFAULT_STYLE_FORMAT: &str = "Name,Fontname,Fontsize,PrimaryColour,SecondaryColour,OutlineColour,BackColour,Bold,Italic,Underline,StrikeOut,ScaleX,ScaleY,Spacing,Angle,BorderStyle,Outline,Shadow,Alignment,MarginL,MarginR,MarginV,Encoding";
const DEFAULT_EVENT_FORMAT: &str = "Layer,Start,End,Style,Name,MarginL,MarginR,MarginV,Effect,Text";

fn split_format(s: &str) -> Vec<String> {
    s.split(',')
        .map(|f| f.trim().to_ascii_lowercase())
        .collect()
}

/// Parse already-decoded ASS/SSA text.
pub fn parse_str(text: &str) -> Track {
    let norm = normalize_newlines(text);
    let mut section = Section::None;
    let (mut res_x, mut res_y) = (None, None);
    let mut ssa = false;
    let mut style_fmt = split_format(DEFAULT_STYLE_FORMAT);
    let mut event_fmt = split_format(DEFAULT_EVENT_FORMAT);
    let mut styles: Vec<AssStyle> = Vec::new();
    let mut dialogues: Vec<&str> = Vec::new();

    for raw in norm.split('\n') {
        let line = raw.trim();
        if line.is_empty() || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            let name = line[1..line.len() - 1].trim().to_ascii_lowercase();
            section = match name.as_str() {
                "script info" => Section::Info,
                "v4+ styles" | "v4 styles+" => Section::Styles,
                "v4 styles" => {
                    ssa = true;
                    Section::Styles
                }
                "events" => Section::Events,
                _ => Section::Other,
            };
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim().to_ascii_lowercase();
        let value = value.trim_start();
        match section {
            Section::Info => match key.as_str() {
                "playresx" => res_x = value.trim().parse::<f64>().ok().map(|v| v as u32),
                "playresy" => res_y = value.trim().parse::<f64>().ok().map(|v| v as u32),
                "scripttype" => ssa |= value.trim().eq_ignore_ascii_case("v4.00"),
                _ => {}
            },
            Section::Styles => match key.as_str() {
                "format" => style_fmt = split_format(value),
                "style" if styles.len() < 10_000 => {
                    styles.push(parse_style(value, &style_fmt, ssa));
                }
                _ => {}
            },
            Section::Events => match key.as_str() {
                "format" => event_fmt = split_format(value),
                "dialogue" if dialogues.len() < MAX_CUES => dialogues.push(value),
                _ => {}
            },
            Section::None | Section::Other => {}
        }
    }

    let col = |name: &str| event_fmt.iter().position(|f| f == name);
    let (c_layer, c_start, c_end, c_style, c_name) = (
        col("layer").or(col("marked")),
        col("start"),
        col("end"),
        col("style"),
        col("name"),
    );
    let (c_ml, c_mr, c_mv, c_eff, c_text) = (
        col("marginl"),
        col("marginr"),
        col("marginv"),
        col("effect"),
        col("text"),
    );
    let (Some(c_start), Some(c_text)) = (c_start, c_text) else {
        return Track::new(if ssa { Format::Ssa } else { Format::Ass }, Vec::new())
            .with_ass_info(styles, res_x.zip(res_y));
    };
    // The Text column swallows any further commas, so split into exactly `len` fields.
    let nfields = c_text.max(event_fmt.len().saturating_sub(1)) + 1;

    let mut cues = Vec::with_capacity(dialogues.len());
    for d in dialogues {
        let f: Vec<&str> = d.splitn(nfields, ',').collect();
        let get = |c: Option<usize>| c.and_then(|i| f.get(i)).map_or("", |s| s.trim());
        let Some(text) = f.get(c_text) else { continue };
        let Some(start) = parse_timestamp(f.get(c_start).copied().unwrap_or("")) else {
            continue;
        };
        let end = parse_timestamp(get(c_end)).unwrap_or(start.saturating_add(DEFAULT_CUE_DURATION));
        if end <= start {
            continue;
        }
        let style_name = get(c_style).trim_start_matches('*');
        let style_name = if style_name.is_empty() {
            "Default"
        } else {
            style_name
        };
        let base = styles
            .iter()
            .find(|s| s.name.eq_ignore_ascii_case(style_name))
            .or_else(|| {
                styles
                    .iter()
                    .find(|s| s.name.eq_ignore_ascii_case("Default"))
            })
            .cloned()
            .unwrap_or_default();
        let parsed = parse_ass_text(text, &base, &styles);
        if parsed.spans.is_empty() {
            continue;
        }
        let int = |c: Option<usize>| get(c).parse::<i32>().unwrap_or(0);
        cues.push(Cue {
            start,
            end,
            content: CueContent::Ass(AssEvent {
                layer: int(c_layer),
                style: style_name.to_owned(),
                name: get(c_name).to_owned(),
                margin_l: int(c_ml),
                margin_r: int(c_mr),
                margin_v: int(c_mv),
                effect: get(c_eff).to_owned(),
                spans: parsed.spans,
                alignment: parsed.alignment,
                pos: parsed.pos,
            }),
        });
    }
    Track::new(if ssa { Format::Ssa } else { Format::Ass }, cues)
        .with_ass_info(styles, res_x.zip(res_y))
}

/// Convert an SSA (v4) alignment value to numpad alignment.
fn ssa_alignment(a: i32) -> Option<u8> {
    match a {
        1..=3 => Some(a as u8),
        5..=7 => Some((a + 2) as u8),
        9..=11 => Some((a - 5) as u8),
        _ => None,
    }
}

/// Parse `&HAABBGGRR`, `&HBBGGRR&` or a decimal colour value.
pub(crate) fn parse_ass_color(s: &str) -> Option<Rgba> {
    let s = s.trim();
    let v: u32 = if let Some(h) = s.strip_prefix("&H").or_else(|| s.strip_prefix("&h")) {
        let h = h.trim_end_matches('&');
        if h.is_empty() || h.len() > 8 {
            return None;
        }
        u32::from_str_radix(h, 16).ok()?
    } else if let Some(h) = s.strip_prefix('$') {
        u32::from_str_radix(h, 16).ok()?
    } else {
        let n: i64 = s.parse().ok()?;
        n as u32
    };
    Some(Rgba {
        r: v as u8,
        g: (v >> 8) as u8,
        b: (v >> 16) as u8,
        a: 255 - (v >> 24) as u8,
    })
}

fn parse_style(value: &str, fmt: &[String], ssa: bool) -> AssStyle {
    let fields: Vec<&str> = value.splitn(fmt.len().max(1), ',').collect();
    let mut st = AssStyle::default();
    for (name, raw) in fmt.iter().zip(fields) {
        let v = raw.trim();
        let num = || v.parse::<f32>().ok();
        let flag = || v.parse::<i32>().map(|n| n != 0).ok();
        match name.as_str() {
            "name" => st.name = v.trim_start_matches('*').to_owned(),
            "fontname" => st.font = v.to_owned(),
            "fontsize" => st.size = num().unwrap_or(st.size),
            "primarycolour" => st.primary = parse_ass_color(v).unwrap_or(st.primary),
            "secondarycolour" => st.secondary = parse_ass_color(v).unwrap_or(st.secondary),
            "outlinecolour" | "tertiarycolour" => {
                st.outline_color = parse_ass_color(v).unwrap_or(st.outline_color);
            }
            "backcolour" => st.back = parse_ass_color(v).unwrap_or(st.back),
            "bold" => st.bold = flag().unwrap_or(false),
            "italic" => st.italic = flag().unwrap_or(false),
            "underline" => st.underline = flag().unwrap_or(false),
            "strikeout" => st.strike = flag().unwrap_or(false),
            "scalex" => st.scale_x = num().unwrap_or(100.0),
            "scaley" => st.scale_y = num().unwrap_or(100.0),
            "spacing" => st.spacing = num().unwrap_or(0.0),
            "angle" => st.angle = num().unwrap_or(0.0),
            "borderstyle" => st.border_style = v.parse().unwrap_or(1),
            "outline" => st.outline = num().unwrap_or(st.outline),
            "shadow" => st.shadow = num().unwrap_or(st.shadow),
            "alignment" => {
                if let Ok(a) = v.parse::<i32>() {
                    let n = if ssa {
                        ssa_alignment(a)
                    } else {
                        u8::try_from(a).ok()
                    };
                    if let Some(n) = n.filter(|n| (1..=9).contains(n)) {
                        st.alignment = n;
                    }
                }
            }
            "marginl" => st.margin_l = v.parse().unwrap_or(st.margin_l),
            "marginr" => st.margin_r = v.parse().unwrap_or(st.margin_r),
            "marginv" => st.margin_v = v.parse().unwrap_or(st.margin_v),
            _ => {}
        }
    }
    if st.name.is_empty() {
        st.name = "Default".into();
    }
    st
}

struct ParsedText {
    spans: Vec<crate::model::Span>,
    alignment: Option<u8>,
    pos: Option<(f32, f32)>,
}

fn base_text_style(s: &AssStyle) -> TextStyle {
    TextStyle {
        bold: s.bold,
        italic: s.italic,
        underline: s.underline,
        strike: s.strike,
        color: None,
    }
}

/// Split an override block body into tags at top-level backslashes (parentheses are respected so
/// `\t(\fs20)` stays one tag).
fn split_tags(block: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut start = None;
    for (i, c) in block.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth = (depth - 1).max(0),
            '\\' if depth == 0 => {
                if let Some(s) = start {
                    out.push(&block[s..i]);
                }
                start = Some(i + 1);
            }
            _ => {}
        }
    }
    if let Some(s) = start {
        out.push(&block[s..]);
    }
    out
}

fn tag_args(tag: &str) -> Option<Vec<f32>> {
    let open = tag.find('(')?;
    let inner = tag[open + 1..].trim_end().trim_end_matches(')');
    Some(
        inner
            .split(',')
            .filter_map(|a| a.trim().parse::<f32>().ok())
            .collect(),
    )
}

fn parse_ass_text(text: &str, base: &AssStyle, styles: &[AssStyle]) -> ParsedText {
    let mut out = SpanBuilder::default();
    let mut cur = base_text_style(base);
    let mut alignment = None;
    let mut pos = None;
    let mut drawing = false;
    let mut buf = String::new();
    let mut i = 0;
    while i < text.len() {
        let rest = &text[i..];
        if rest.starts_with('{')
            && let Some(end) = rest.find('}')
        {
            if !drawing {
                out.push(&buf, cur);
            }
            buf.clear();
            for tag in split_tags(&rest[1..end]) {
                apply_override(
                    tag,
                    base,
                    styles,
                    &mut cur,
                    &mut alignment,
                    &mut pos,
                    &mut drawing,
                );
            }
            i += end + 1;
            continue;
        }
        if rest.starts_with('\\') {
            let next = rest.as_bytes().get(1).copied();
            let rep = match next {
                Some(b'N' | b'n') => Some("\n"),
                Some(b'h') => Some("\u{a0}"),
                _ => None,
            };
            if let Some(r) = rep {
                if !drawing {
                    buf.push_str(r);
                }
                i += 2;
                continue;
            }
        }
        let c = rest.chars().next().unwrap_or('\0');
        if !drawing {
            buf.push(c);
        }
        i += c.len_utf8();
    }
    if !drawing {
        out.push(&buf, cur);
    }
    ParsedText {
        spans: out.finish(),
        alignment,
        pos,
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_override(
    tag: &str,
    base: &AssStyle,
    styles: &[AssStyle],
    cur: &mut TextStyle,
    alignment: &mut Option<u8>,
    pos: &mut Option<(f32, f32)>,
    drawing: &mut bool,
) {
    let tag = tag.trim();
    let digits = |s: &str| {
        (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
            .then(|| s.parse::<i64>().ok())
            .flatten()
    };
    if let Some(rest) = tag.strip_prefix("pos") {
        if pos.is_none()
            && rest.starts_with('(')
            && let Some(&[x, y, ..]) = tag_args(tag).as_deref()
        {
            *pos = Some((x, y));
        }
    } else if let Some(rest) = tag.strip_prefix("move") {
        if pos.is_none()
            && rest.starts_with('(')
            && let Some(&[x, y, ..]) = tag_args(tag).as_deref()
        {
            *pos = Some((x, y));
        }
    } else if let Some(rest) = tag.strip_prefix("an") {
        if let Some(n) = digits(rest)
            .and_then(|n| u8::try_from(n).ok())
            .filter(|n| (1..=9).contains(n))
        {
            alignment.get_or_insert(n);
        }
    } else if let Some(rest) = tag.strip_prefix('a').filter(|r| digits(r).is_some()) {
        if let Some(n) = digits(rest)
            .and_then(|n| i32::try_from(n).ok())
            .and_then(ssa_alignment)
        {
            alignment.get_or_insert(n);
        }
    } else if let Some(rest) = tag
        .strip_prefix('b')
        .filter(|r| r.is_empty() || digits(r).is_some())
    {
        cur.bold = digits(rest).map_or(base.bold, |n| n > 0);
    } else if let Some(rest) = tag
        .strip_prefix('i')
        .filter(|r| r.is_empty() || digits(r).is_some())
    {
        cur.italic = digits(rest).map_or(base.italic, |n| n > 0);
    } else if let Some(rest) = tag
        .strip_prefix('u')
        .filter(|r| r.is_empty() || digits(r).is_some())
    {
        cur.underline = digits(rest).map_or(base.underline, |n| n > 0);
    } else if let Some(rest) = tag
        .strip_prefix('s')
        .filter(|r| r.is_empty() || digits(r).is_some())
    {
        cur.strike = digits(rest).map_or(base.strike, |n| n > 0);
    } else if let Some(rest) = tag.strip_prefix("1c").or_else(|| tag.strip_prefix('c')) {
        if rest.is_empty() {
            cur.color = None;
        } else if rest.starts_with(['&', 'H', 'h'])
            && let Some(c) =
                parse_ass_color(&rest.replacen(['H', 'h'], "&H", 1).replace("&&H", "&H"))
        {
            cur.color = Some(c);
        }
    } else if let Some(rest) = tag.strip_prefix('r') {
        let style = if rest.is_empty() {
            base
        } else {
            styles
                .iter()
                .find(|s| s.name.eq_ignore_ascii_case(rest.trim()))
                .unwrap_or(base)
        };
        *cur = base_text_style(style);
    } else if let Some(rest) = tag.strip_prefix('p').filter(|r| digits(r).is_some()) {
        *drawing = digits(rest).is_some_and(|n| n > 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "\u{feff}[Script Info]\r\n; comment\r\nScriptType: v4.00+\r\nPlayResX: 1280\r\nPlayResY: 720\r\n\r\n[V4+ Styles]\r\nFormat: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\r\nStyle: Default,Arial,48,&H00FFFFFF,&H000000FF,&H00000000,&H80000000,-1,0,0,0,100,100,0,0,1,2,1,2,10,10,25,1\r\nStyle: Sign,Impact,30,&H0000FFFF,&H000000FF,&H00FF0000,&H00000000,0,-1,0,0,100,100,0,0,3,0,0,8,5,5,5,1\r\n\r\n[Events]\r\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\r\nDialogue: 0,0:00:01.00,0:00:03.50,Default,Bob,0,0,0,,Hello, {\\i1}world{\\i0}!\\Nline two\r\nDialogue: 1,0:00:02.00,0:00:04.00,Sign,,0,0,0,,{\\an7\\pos(100,200)\\fad(100,100)\\c&H0000FF&}Sign{\\r} text\r\nComment: 0,0:00:00.00,0:00:01.00,Default,,0,0,0,,ignored\r\n";

    #[test]
    fn full_file() {
        let tr = parse(SAMPLE.as_bytes()).unwrap();
        assert_eq!(tr.format(), Format::Ass);
        assert_eq!(tr.play_res(), Some((1280, 720)));
        assert_eq!(tr.styles().len(), 2);
        let d = tr.style("default").unwrap();
        assert_eq!(d.font, "Arial");
        assert_eq!(d.size, 48.0);
        assert!(d.bold);
        assert_eq!(d.margin_v, 25);
        assert_eq!(d.alignment, 2);
        let s = tr.style("Sign").unwrap();
        assert_eq!(s.primary, Rgba::rgb(255, 255, 0));
        assert_eq!(s.outline_color, Rgba::rgb(0, 0, 255));
        assert_eq!(s.border_style, 3);
        assert_eq!(s.alignment, 8);
        assert!(s.italic);

        assert_eq!(tr.len(), 2);
        let c0 = &tr.cues()[0];
        assert_eq!((c0.start, c0.end), (1_000_000, 3_500_000));
        assert_eq!(c0.plain_text(), "Hello, world!\nline two");
        assert!(
            c0.spans()
                .iter()
                .any(|s| s.style.italic && s.text == "world")
        );
        let CueContent::Ass(e0) = &c0.content else {
            panic!()
        };
        assert_eq!(e0.name, "Bob");
        assert!(c0.spans()[0].style.bold, "inherits bold from style");

        let CueContent::Ass(e1) = &tr.cues()[1].content else {
            panic!()
        };
        assert_eq!(e1.alignment, Some(7));
        assert_eq!(e1.pos, Some((100.0, 200.0)));
        assert_eq!(e1.layer, 1);
        assert_eq!(tr.cues()[1].plain_text(), "Sign text");
        assert_eq!(
            tr.cues()[1].spans()[0].style.color,
            Some(Rgba::rgb(255, 0, 0))
        );
        assert_eq!(tr.cues()[1].spans()[1].style.color, None);
    }

    #[test]
    fn ssa_v4_and_reordered_format() {
        let src = "[Script Info]\nScriptType: v4.00\n[V4 Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, TertiaryColour, BackColour, Bold, Italic, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, AlphaLevel, Encoding\nStyle: Default,Tahoma,24,16777215,255,0,0,0,0,1,2,2,6,10,10,10,0,0\n[Events]\nFormat: Marked, Text, Start, End, Style\nDialogue: Marked=0,Hi, there,0:00:01.00,0:00:02.00,Default\n";
        // Text is not last here -> text field is "Hi" and later fields shift; ensure no panic and sane output.
        let tr = parse_str(src);
        assert_eq!(tr.format(), Format::Ssa);
        assert_eq!(tr.style("Default").unwrap().alignment, 8);
        assert_eq!(
            tr.style("Default").unwrap().primary,
            Rgba::rgb(255, 255, 255)
        );
        let _ = tr.len();

        let src2 = "[Events]\nFormat: Start, End, Style, Text\nDialogue: 0:00:01.00,0:00:02.00,Default,a,b,c\n";
        let tr = parse_str(src2);
        assert_eq!(tr.cues()[0].plain_text(), "a,b,c");
    }

    #[test]
    fn override_tags_and_stripping() {
        let src = "[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\nDialogue: 0,0:00:01.00,0:00:02.00,X,,0,0,0,,{\\b1\\t(0,500,\\fs60\\i1)\\blur2}A{\\b0}B{\\p1}m 0 0 l 10 10{\\p0}C\\hD{\\unknown}{not closed\n";
        let tr = parse_str(src);
        assert_eq!(tr.cues()[0].plain_text(), "ABC\u{a0}D{not closed");
        assert!(tr.cues()[0].spans()[0].style.bold);
        assert!(!tr.cues()[0].spans()[0].style.italic);
        assert!(!tr.cues()[0].spans()[1].style.bold);
    }

    #[test]
    fn legacy_a_tag_and_move() {
        let src = "[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\nDialogue: 0,0:00:01.00,0:00:02.00,X,,0,0,0,,{\\a6\\move(1,2,3,4)}x\n";
        let tr = parse_str(src);
        let CueContent::Ass(e) = &tr.cues()[0].content else {
            panic!()
        };
        assert_eq!(e.alignment, Some(8));
        assert_eq!(e.pos, Some((1.0, 2.0)));
    }

    #[test]
    fn colors() {
        assert_eq!(
            parse_ass_color("&H00FF8000"),
            Some(Rgba {
                r: 0,
                g: 0x80,
                b: 0xFF,
                a: 255
            })
        );
        assert_eq!(parse_ass_color("&H80000000").unwrap().a, 127);
        assert_eq!(parse_ass_color("&HFF&"), Some(Rgba::rgb(255, 0, 0)));
        assert_eq!(parse_ass_color("16711680"), Some(Rgba::rgb(0, 0, 255)));
        assert_eq!(
            parse_ass_color("-1"),
            Some(Rgba {
                r: 255,
                g: 255,
                b: 255,
                a: 0
            })
        );
        assert_eq!(parse_ass_color("&H"), None);
        assert_eq!(parse_ass_color("&HZZ"), None);
        assert_eq!(parse_ass_color("&H123456789"), None);
    }

    #[test]
    fn missing_end_negative_and_overlap() {
        let src = "[Events]\nFormat: Start, End, Text\nDialogue: 0:00:01.00,,no end\nDialogue: -0:00:01.00,0:00:02.00,neg\nDialogue: 0:00:05.00,0:00:04.00,inverted\nDialogue: 0:00:01.50,0:00:02.50,overlap\n";
        let tr = parse_str(src);
        assert_eq!(tr.len(), 3);
        assert_eq!(tr.active_at(1_700_000).count(), 3);
    }

    #[test]
    fn malformed_never_panics() {
        for s in [
            "",
            "[Events]",
            "[Events]\nDialogue:",
            "[Events]\nFormat:\nDialogue: x",
            "[Script Info]\nPlayResX: abc\nPlayResY: -5",
            "[V4+ Styles]\nStyle: ,,,,,,",
            "[V4+ Styles]\nFormat:\nStyle:",
            "[Events]\nFormat: Start,End,Text\nDialogue: 99999999999999999999:00:00.00,1,x",
            "[Events]\nFormat: Text\nDialogue: x",
            "{{{{\\\\\\",
            "[Events]\nFormat: Start,End,Text\nDialogue: 0:00:01.00,0:00:02.00,{\\pos(}x{\\t(\\}",
            "[V4+ Styles]\nFormat: Name,Alignment\nStyle: a,99999999999",
        ] {
            let _ = parse_str(s);
        }
    }

    #[test]
    fn size_cap() {
        assert!(parse(&vec![b'a'; MAX_INPUT_BYTES + 1]).is_err());
    }

    #[test]
    fn utf16_ass() {
        let mut bytes = vec![0xFF, 0xFE];
        for u in SAMPLE.trim_start_matches('\u{feff}').encode_utf16() {
            bytes.extend_from_slice(&u.to_le_bytes());
        }
        assert_eq!(parse(&bytes).unwrap().len(), 2);
    }
}
