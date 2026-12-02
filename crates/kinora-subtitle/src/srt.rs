//! SubRip (`.srt`) parser.

use crate::error::{Error, Result};
use crate::model::{Cue, CueContent, DEFAULT_CUE_DURATION, Format, Micros, TextCue, Track};
use crate::text::{
    MAX_CUES, MAX_INPUT_BYTES, Markup, decode_text, normalize_newlines, parse_markup,
    parse_timestamp,
};

/// Parse SRT bytes. Only fails if the input exceeds [`MAX_INPUT_BYTES`]; malformed blocks are
/// skipped.
pub fn parse(bytes: &[u8]) -> Result<Track> {
    if bytes.len() > MAX_INPUT_BYTES {
        return Err(Error::InputTooLarge {
            size: bytes.len(),
            max: MAX_INPUT_BYTES,
        });
    }
    Ok(parse_str(&decode_text(bytes)))
}

/// Parse already-decoded SRT text.
pub fn parse_str(text: &str) -> Track {
    let norm = normalize_newlines(text);
    let lines: Vec<&str> = norm.split('\n').collect();
    let mut cues = Vec::new();
    let mut i = 0;
    while i < lines.len() && cues.len() < MAX_CUES {
        let Some((start, end)) = parse_timing(lines[i]) else {
            i += 1;
            continue;
        };
        i += 1;
        let mut body = String::new();
        while i < lines.len() {
            let l = lines[i];
            let t = l.trim();
            if t.is_empty() || parse_timing(l).is_some() {
                break;
            }
            // A bare number directly followed by a timing line is the next cue's index.
            if t.bytes().all(|b| b.is_ascii_digit())
                && lines.get(i + 1).is_some_and(|n| parse_timing(n).is_some())
            {
                break;
            }
            if !body.is_empty() {
                body.push('\n');
            }
            body.push_str(l);
            i += 1;
        }
        let (spans, alignment) = parse_markup(&body, Markup::Srt);
        if spans.is_empty() || end <= start {
            continue;
        }
        cues.push(Cue {
            start,
            end,
            content: CueContent::Text(TextCue { spans, alignment }),
        });
    }
    Track::new(Format::Srt, cues)
}

/// Parse a `start --> end [coordinates]` line. A missing end gets [`DEFAULT_CUE_DURATION`].
fn parse_timing(line: &str) -> Option<(Micros, Micros)> {
    let p = line.find("-->")?;
    let start = parse_timestamp(&line[..p])?;
    let rest = line[p + 3..].trim();
    let tok = rest.split_whitespace().next().unwrap_or("");
    let end = if tok.is_empty() {
        start.saturating_add(DEFAULT_CUE_DURATION)
    } else {
        parse_timestamp(tok)?
    };
    Some((start, end))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: &str) -> Track {
        parse_str(s)
    }

    #[test]
    fn normal() {
        let tr = t(
            "1\n00:00:01,000 --> 00:00:02,500\nHello\nworld\n\n2\n00:00:03,000 --> 00:00:04,000\n<i>Bye</i>\n",
        );
        assert_eq!(tr.len(), 2);
        assert_eq!(tr.cues()[0].start, 1_000_000);
        assert_eq!(tr.cues()[0].end, 2_500_000);
        assert_eq!(tr.cues()[0].plain_text(), "Hello\nworld");
        assert!(tr.cues()[1].spans()[0].style.italic);
    }

    #[test]
    fn crlf_bom_and_lone_cr() {
        let tr = parse(b"\xEF\xBB\xBF1\r\n00:00:01,000 --> 00:00:02,000\r\nA\r\n\r\n2\r00:00:03,000 --> 00:00:04,000\rB\r").unwrap();
        assert_eq!(tr.len(), 2);
        assert_eq!(tr.cues()[1].plain_text(), "B");
    }

    #[test]
    fn utf16_input() {
        let src = "1\n00:00:01,000 --> 00:00:02,000\nh\u{e9}llo\n";
        let mut bytes = vec![0xFF, 0xFE];
        for u in src.encode_utf16() {
            bytes.extend_from_slice(&u.to_le_bytes());
        }
        assert_eq!(parse(&bytes).unwrap().cues()[0].plain_text(), "h\u{e9}llo");
    }

    #[test]
    fn windows_1252_fallback() {
        let tr = parse(b"1\n00:00:01,000 --> 00:00:02,000\ncaf\xE9\n").unwrap();
        assert_eq!(tr.cues()[0].plain_text(), "caf\u{e9}");
    }

    #[test]
    fn overlapping_and_unsorted() {
        let tr = t(
            "1\n00:00:05,000 --> 00:00:09,000\nlate\n\n2\n00:00:01,000 --> 00:00:06,000\nearly\n",
        );
        assert_eq!(tr.cues()[0].plain_text(), "early");
        assert_eq!(tr.active_at(5_500_000).count(), 2);
    }

    #[test]
    fn missing_end_gets_default() {
        let tr = t("1\n00:00:01,000 -->\nhi\n");
        assert_eq!(tr.cues()[0].end, 1_000_000 + DEFAULT_CUE_DURATION);
    }

    #[test]
    fn negative_and_inverted_times() {
        let tr =
            t("1\n-00:00:01,000 --> 00:00:01,000\nneg\n\n2\n00:00:05,000 --> 00:00:04,000\ninv\n");
        assert_eq!(tr.len(), 1);
        assert_eq!(tr.cues()[0].start, -1_000_000);
    }

    #[test]
    fn missing_blank_lines_and_indices() {
        let tr = t(
            "1\n00:00:01,000 --> 00:00:02,000\nA\n2\n00:00:03,000 --> 00:00:04,000\nB\n00:00:05,000 --> 00:00:06,000\nC",
        );
        assert_eq!(tr.len(), 3);
        assert_eq!(tr.cues()[0].plain_text(), "A");
        assert_eq!(tr.cues()[2].plain_text(), "C");
    }

    #[test]
    fn coordinates_and_alignment() {
        let tr = t("1\n00:00:01,000 --> 00:00:02,000 X1:100 X2:200\n{\\an8}Top\n");
        assert_eq!(tr.len(), 1);
        match &tr.cues()[0].content {
            CueContent::Text(c) => assert_eq!(c.alignment, Some(8)),
            CueContent::Ass(_) => panic!(),
        }
    }

    #[test]
    fn malformed_never_panics() {
        for s in [
            "",
            "\n\n\n",
            "-->",
            "1\n-->\n",
            "00:00:01,000 --> garbage\nx",
            "99999999999:00:00,000 --> 1:00:00,000\nx",
            "1\n00:00:01,000 --> 00:00:02,000\n",
            "<<<>>>&&&",
            "\u{0}\u{0}\u{0}",
        ] {
            let _ = t(s);
        }
        assert!(t("00:00:01,000 --> 00:00:02,000\n<b></b>\n").is_empty());
    }

    #[test]
    fn size_cap() {
        let big = vec![b'a'; MAX_INPUT_BYTES + 1];
        assert!(matches!(parse(&big), Err(Error::InputTooLarge { .. })));
    }

    #[test]
    fn cue_cap() {
        let mut s = String::new();
        for _ in 0..(MAX_CUES + 10) {
            s.push_str("00:00:01,000 --> 00:00:02,000\nx\n\n");
        }
        assert_eq!(t(&s).len(), MAX_CUES);
    }
}
