//! Shared low-level helpers: encoding detection, timestamps, newline normalisation and the
//! HTML-ish markup used by SRT and WebVTT.

use crate::model::{Micros, Rgba, Span, TextStyle};
use encoding_rs::{Encoding, UTF_16BE, UTF_16LE, WINDOWS_1252};
use std::borrow::Cow;

/// Maximum accepted input size (32 MiB).
pub const MAX_INPUT_BYTES: usize = 32 * 1024 * 1024;
/// Maximum number of cues kept from one file; further cues are dropped.
pub const MAX_CUES: usize = 1_000_000;

/// Decode subtitle bytes to text. Handles UTF-8 (with/without BOM), UTF-16 LE/BE (BOM, or
/// detected from NUL-byte patterns) and falls back to Windows-1252. Never fails.
pub fn decode_text(bytes: &[u8]) -> Cow<'_, str> {
    if let Some((enc, len)) = Encoding::for_bom(bytes) {
        return enc.decode_without_bom_handling(&bytes[len..]).0;
    }
    if let Some(enc) = sniff_utf16(bytes) {
        return enc.decode_without_bom_handling(bytes).0;
    }
    if let Ok(s) = std::str::from_utf8(bytes) {
        return Cow::Borrowed(s);
    }
    WINDOWS_1252.decode_without_bom_handling(bytes).0
}

fn sniff_utf16(bytes: &[u8]) -> Option<&'static Encoding> {
    let sample = &bytes[..bytes.len().min(512)];
    if sample.len() < 4 {
        return None;
    }
    let pairs = sample.len() / 2;
    let even_zero = sample.iter().step_by(2).filter(|&&b| b == 0).count();
    let odd_zero = sample
        .iter()
        .skip(1)
        .step_by(2)
        .filter(|&&b| b == 0)
        .count();
    if odd_zero * 3 > pairs && even_zero == 0 {
        Some(UTF_16LE)
    } else if even_zero * 3 > pairs && odd_zero == 0 {
        Some(UTF_16BE)
    } else {
        None
    }
}

/// Normalise CRLF / lone CR to LF and strip a leading BOM char.
pub(crate) fn normalize_newlines(text: &str) -> String {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    if !text.contains('\r') {
        return text.to_owned();
    }
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// Parse `[-][H:]MM:SS[.,fff]` (also ASS `H:MM:SS.cc`) to microseconds. Rejects absurd values
/// (> 10 000 h) and non-numeric input.
pub(crate) fn parse_timestamp(s: &str) -> Option<Micros> {
    let s = s.trim();
    let (neg, s) = match s.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, s),
    };
    let mut parts = s.split(':');
    let a = parts.next()?;
    let b = parts.next()?;
    let c = parts.next();
    if parts.next().is_some() {
        return None;
    }
    let (h, m, sec) = match c {
        Some(c) => (a, b, c),
        None => ("0", a, b),
    };
    let (sec_i, frac) = match sec.find([',', '.']) {
        Some(p) => (&sec[..p], &sec[p + 1..]),
        None => (sec, ""),
    };
    let digits = |x: &str| !x.is_empty() && x.len() <= 12 && x.bytes().all(|b| b.is_ascii_digit());
    if !digits(h) || !digits(m) || !digits(sec_i) {
        return None;
    }
    if !frac.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let mut micros: u64 = 0;
    for (i, b) in frac.bytes().take(6).enumerate() {
        micros += u64::from(b - b'0') * 10u64.pow(5 - i as u32);
    }
    let total_s = h
        .parse::<u64>()
        .ok()?
        .checked_mul(3600)?
        .checked_add(m.parse::<u64>().ok()?.checked_mul(60)?)?
        .checked_add(sec_i.parse::<u64>().ok()?)?;
    if total_s > 10_000 * 3600 {
        return None;
    }
    let v = i64::try_from(total_s * 1_000_000 + micros).ok()?;
    Some(if neg { -v } else { v })
}

/// Parse `#rgb`, `#rrggbb`, `#rrggbbaa` or a basic CSS colour name.
pub(crate) fn parse_html_color(s: &str) -> Option<Rgba> {
    let s = s.trim().trim_matches(['"', '\'']);
    if let Some(hex) = s.strip_prefix('#') {
        if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let h = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok();
        return match hex.len() {
            3 => {
                let d = |i: usize| u8::from_str_radix(&hex[i..=i], 16).ok().map(|v| v * 17);
                Some(Rgba::rgb(d(0)?, d(1)?, d(2)?))
            }
            6 => Some(Rgba::rgb(h(0)?, h(2)?, h(4)?)),
            8 => Some(Rgba {
                r: h(0)?,
                g: h(2)?,
                b: h(4)?,
                a: h(6)?,
            }),
            _ => None,
        };
    }
    named_color(&s.to_ascii_lowercase())
}

fn named_color(name: &str) -> Option<Rgba> {
    let (r, g, b) = match name {
        "white" => (255, 255, 255),
        "black" => (0, 0, 0),
        "red" => (255, 0, 0),
        "lime" | "green" => (0, 255, 0),
        "blue" => (0, 0, 255),
        "yellow" => (255, 255, 0),
        "cyan" | "aqua" => (0, 255, 255),
        "magenta" | "fuchsia" => (255, 0, 255),
        "gray" | "grey" => (128, 128, 128),
        "orange" => (255, 165, 0),
        _ => return None,
    };
    Some(Rgba::rgb(r, g, b))
}

/// Accumulates spans, merging neighbours with equal style.
#[derive(Debug, Default)]
pub(crate) struct SpanBuilder {
    spans: Vec<Span>,
}

impl SpanBuilder {
    pub(crate) fn push(&mut self, text: &str, style: TextStyle) {
        if text.is_empty() {
            return;
        }
        if let Some(last) = self.spans.last_mut()
            && last.style == style
        {
            last.text.push_str(text);
            return;
        }
        self.spans.push(Span {
            text: text.to_owned(),
            style,
        });
    }

    /// Finish: trim surrounding whitespace/newlines of the whole text, drop empty spans.
    pub(crate) fn finish(mut self) -> Vec<Span> {
        while let Some(first) = self.spans.first_mut() {
            let t = first.text.trim_start();
            if t.is_empty() {
                self.spans.remove(0);
            } else {
                first.text = t.to_owned();
                break;
            }
        }
        while let Some(last) = self.spans.last_mut() {
            let t = last.text.trim_end();
            if t.is_empty() {
                self.spans.pop();
            } else {
                last.text.truncate(t.len());
                break;
            }
        }
        self.spans
    }
}

/// Which dialect of markup to interpret.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Markup {
    /// SubRip: `<b> <i> <u> <s> <font color>` plus stripped `{\an8}` blocks.
    Srt,
    /// WebVTT: `<b> <i> <u> <c.class> <v Name> <lang>` plus timestamp tags.
    Vtt,
}

fn decode_entity(name: &str) -> Option<Cow<'static, str>> {
    Some(match name {
        "amp" => "&".into(),
        "lt" => "<".into(),
        "gt" => ">".into(),
        "quot" => "\"".into(),
        "apos" => "'".into(),
        "nbsp" => "\u{a0}".into(),
        "lrm" => "\u{200e}".into(),
        "rlm" => "\u{200f}".into(),
        _ => {
            let n = name.strip_prefix('#')?;
            let code = match n.strip_prefix(['x', 'X']) {
                Some(h) => u32::from_str_radix(h, 16).ok()?,
                None => n.parse::<u32>().ok()?,
            };
            char::from_u32(code)?.to_string().into()
        }
    })
}

/// Extract `\anN` from an SRT `{...}` override block body.
fn srt_alignment(body: &str) -> Option<u8> {
    let i = body.find("\\an")?;
    let d = body.as_bytes().get(i + 3)?;
    matches!(d, b'1'..=b'9').then(|| d - b'0')
}

fn attr_value<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let lower = tag.to_ascii_lowercase();
    let mut from = 0;
    while let Some(p) = lower[from..].find(name) {
        let at = from + p;
        let rest = tag[at + name.len()..].trim_start();
        if let Some(v) = rest.strip_prefix('=') {
            let v = v.trim_start();
            let end = match v.chars().next() {
                Some(q @ ('"' | '\'')) => v[1..].find(q).map(|e| (1, e + 1)),
                _ => Some((0, v.find(char::is_whitespace).unwrap_or(v.len()))),
            }?;
            return Some(&v[end.0..end.1]);
        }
        from = at + name.len();
    }
    None
}

/// Parse SRT/WebVTT cue text into styled spans. Returns spans and an optional `{\an}` alignment.
pub(crate) fn parse_markup(input: &str, mode: Markup) -> (Vec<Span>, Option<u8>) {
    let mut out = SpanBuilder::default();
    let mut alignment = None;
    // (tag name, style in effect inside the tag)
    let mut stack: Vec<(String, TextStyle)> = Vec::new();
    let mut cur = TextStyle::default();
    let mut buf = String::new();
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < input.len() {
        let rest = &input[i..];
        let c = rest.chars().next().unwrap_or('\0');
        match c {
            '<' => {
                let close = rest.bytes().take(512).position(|b| b == b'>');
                let mut handled = None;
                if let Some(end) = close {
                    let body = &rest[1..end];
                    let is_tag = body.starts_with('/')
                        || body.starts_with(|ch: char| ch.is_ascii_alphabetic())
                        || (mode == Markup::Vtt && parse_timestamp(body).is_some());
                    if is_tag {
                        out.push(&buf, cur);
                        buf.clear();
                        apply_tag(body, mode, &mut stack, &mut cur);
                        handled = Some(end);
                    }
                }
                if let Some(end) = handled {
                    i += end + 1;
                } else {
                    buf.push('<');
                    i += 1;
                }
            }
            '{' if mode == Markup::Srt => {
                if let Some(end) = rest.find('}').filter(|&e| rest[1..e].starts_with('\\')) {
                    alignment = alignment.or(srt_alignment(&rest[1..end]));
                    i += end + 1;
                } else {
                    buf.push('{');
                    i += 1;
                }
            }
            '&' => {
                let decoded = rest
                    .bytes()
                    .take(12)
                    .position(|b| b == b';')
                    .and_then(|e| decode_entity(&rest[1..e]).map(|d| (d, e + 1)));
                if let Some((d, n)) = decoded {
                    buf.push_str(&d);
                    i += n;
                } else {
                    buf.push('&');
                    i += 1;
                }
            }
            _ => {
                buf.push(c);
                i += c.len_utf8();
            }
        }
        debug_assert!(i <= bytes.len());
    }
    out.push(&buf, cur);
    (out.finish(), alignment)
}

fn apply_tag(body: &str, mode: Markup, stack: &mut Vec<(String, TextStyle)>, cur: &mut TextStyle) {
    if let Some(close) = body.strip_prefix('/') {
        let name = tag_name(close);
        if let Some(pos) = stack.iter().rposition(|(n, _)| *n == name) {
            stack.truncate(pos);
            *cur = stack.last().map_or_else(TextStyle::default, |(_, s)| *s);
        }
        return;
    }
    if body.as_bytes().first().is_some_and(u8::is_ascii_digit) {
        return; // VTT timestamp tag
    }
    let name = tag_name(body);
    let mut style = *cur;
    match name.as_str() {
        "b" => style.bold = true,
        "i" => style.italic = true,
        "u" => style.underline = true,
        "s" | "strike" => style.strike = true,
        "font" if mode == Markup::Srt => {
            if let Some(c) = attr_value(body, "color").and_then(parse_html_color) {
                style.color = Some(c);
            }
        }
        "c" if mode == Markup::Vtt => {
            let classes = body[1..].split_whitespace().next().unwrap_or("");
            for class in classes.split('.').skip(1) {
                if let Some(c) = named_color(class) {
                    style.color = Some(c);
                }
            }
        }
        _ => {}
    }
    if !body.ends_with('/') {
        stack.push((name, style));
        *cur = style;
    }
}

fn tag_name(body: &str) -> String {
    body.chars()
        .take_while(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps() {
        assert_eq!(parse_timestamp("00:00:01,500"), Some(1_500_000));
        assert_eq!(parse_timestamp("01:02:03.004"), Some(3_723_004_000));
        assert_eq!(parse_timestamp("02:03.5"), Some(123_500_000));
        assert_eq!(parse_timestamp("0:00:01.50"), Some(1_500_000));
        assert_eq!(parse_timestamp("-00:00:01,000"), Some(-1_000_000));
        assert_eq!(parse_timestamp("00:00:01.1234567"), Some(1_123_456));
        assert_eq!(parse_timestamp("00:00:01"), Some(1_000_000));
        assert_eq!(parse_timestamp("00:00:75,000"), Some(75_000_000));
    }

    #[test]
    fn timestamps_reject_garbage() {
        for bad in [
            "",
            "abc",
            "1",
            "1:2:3:4",
            "00:00:xx",
            "99999999999999999999:00:00",
            "99999:00:00,000",
            "00:00:01,x",
            "--1:00",
            "+1:00",
            ":",
            "::",
            "1::2",
        ] {
            assert_eq!(parse_timestamp(bad), None, "{bad}");
        }
    }

    #[test]
    fn decode_variants() {
        assert_eq!(decode_text(b"\xEF\xBB\xBFhi"), "hi");
        assert_eq!(decode_text(b"\xFF\xFEh\x00i\x00"), "hi");
        assert_eq!(decode_text(b"\xFE\xFF\x00h\x00i"), "hi");
        assert_eq!(decode_text(b"caf\xE9"), "caf\u{e9}");
        assert_eq!(decode_text("h\u{e9}".as_bytes()), "h\u{e9}");
        assert_eq!(decode_text(b"h\x00e\x00l\x00l\x00o\x00"), "hello");
        assert_eq!(decode_text(b"\x00h\x00e\x00l\x00l\x00o"), "hello");
        assert_eq!(decode_text(b""), "");
    }

    #[test]
    fn markup_basic() {
        let (s, a) = parse_markup("<b>bold</b> <i>it<u>al</u></i> &amp; x", Markup::Srt);
        assert_eq!(a, None);
        let text: String = s.iter().map(|x| x.text.as_str()).collect();
        assert_eq!(text, "bold ital & x");
        assert!(s[0].style.bold);
        assert!(
            s.iter()
                .any(|x| x.style.italic && x.style.underline && x.text == "al")
        );
    }

    #[test]
    fn markup_font_color_and_an() {
        let (s, a) = parse_markup("{\\an8}<font color=\"#ff0000\">red</font>x", Markup::Srt);
        assert_eq!(a, Some(8));
        assert_eq!(s[0].style.color, Some(Rgba::rgb(255, 0, 0)));
        assert_eq!(s[1].style.color, None);
    }

    #[test]
    fn markup_vtt() {
        let (s, _) = parse_markup(
            "<v Bob><c.yellow>hey</c> <00:00:01.000>you</v>",
            Markup::Vtt,
        );
        assert_eq!(s[0].style.color, Some(Rgba::rgb(255, 255, 0)));
        let text: String = s.iter().map(|x| x.text.as_str()).collect();
        assert_eq!(text, "hey you");
    }

    #[test]
    fn markup_literal_angle_and_unclosed() {
        let (s, _) = parse_markup("1 < 2 and <3 <b>unclosed", Markup::Srt);
        assert_eq!(
            s.iter().map(|x| x.text.as_str()).collect::<String>(),
            "1 < 2 and <3 unclosed"
        );
        let (s, _) = parse_markup("a & b &bogus; &#65;&#x42;", Markup::Srt);
        assert_eq!(s[0].text, "a & b &bogus; AB");
        assert!(parse_markup("   \n ", Markup::Srt).0.is_empty());
    }
}
