//! WebVTT (`.vtt`) parser. Cue settings (`line:`, `position:`, ...), `NOTE`, `STYLE` and `REGION`
//! blocks are ignored; inline tags (`<b> <i> <u> <c.color> <v>`) are mapped to [`crate::TextStyle`].

use crate::error::{Error, Result};
use crate::model::{Cue, CueContent, Format, TextCue, Track};
use crate::text::{
    MAX_CUES, MAX_INPUT_BYTES, Markup, decode_text, normalize_newlines, parse_markup,
    parse_timestamp,
};

/// Parse WebVTT bytes. Only fails on oversized input.
pub fn parse(bytes: &[u8]) -> Result<Track> {
    if bytes.len() > MAX_INPUT_BYTES {
        return Err(Error::InputTooLarge {
            size: bytes.len(),
            max: MAX_INPUT_BYTES,
        });
    }
    Ok(parse_str(&decode_text(bytes)))
}

/// Parse already-decoded WebVTT text. A missing `WEBVTT` header is tolerated.
pub fn parse_str(text: &str) -> Track {
    let norm = normalize_newlines(text);
    let mut lines = norm.split('\n').peekable();
    if lines
        .peek()
        .is_some_and(|l| l.trim_start().starts_with("WEBVTT"))
    {
        // Skip the header block up to the first blank line.
        for l in lines.by_ref() {
            if l.trim().is_empty() {
                break;
            }
        }
    }
    let mut cues = Vec::new();
    let mut block: Vec<&str> = Vec::new();
    let flush = |block: &mut Vec<&str>, cues: &mut Vec<Cue>| {
        if let Some(c) = parse_block(block) {
            cues.push(c);
        }
        block.clear();
    };
    for l in lines {
        if l.trim().is_empty() {
            flush(&mut block, &mut cues);
            if cues.len() >= MAX_CUES {
                break;
            }
        } else {
            block.push(l);
        }
    }
    if cues.len() < MAX_CUES {
        flush(&mut block, &mut cues);
    }
    Track::new(Format::WebVtt, cues)
}

fn parse_block(block: &[&str]) -> Option<Cue> {
    let first = block.first()?;
    let head = first.split([' ', '\t']).next().unwrap_or("");
    if matches!(head, "NOTE" | "STYLE" | "REGION") {
        return None;
    }
    let ti = block.iter().take(2).position(|l| l.contains("-->"))?;
    let line = block[ti];
    let p = line.find("-->")?;
    let start = parse_timestamp(&line[..p])?;
    let end_tok = line[p + 3..].split_whitespace().next()?;
    let end = parse_timestamp(end_tok)?;
    if end <= start {
        return None;
    }
    let body = block[ti + 1..].join("\n");
    let (spans, alignment) = parse_markup(&body, Markup::Vtt);
    if spans.is_empty() {
        return None;
    }
    Some(Cue {
        start,
        end,
        content: CueContent::Text(TextCue { spans, alignment }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normal_with_settings_ids_notes() {
        let src = "\u{feff}WEBVTT - title\nKind: captions\n\nNOTE a comment\nmore\n\nSTYLE\n::cue { color: red }\n\nintro\n00:01.000 --> 00:02.500 line:0 position:10% align:start\nHello <b>there</b>\n\n01:00:00.000 --> 01:00:01.000\n<c.yellow>Yo</c>\nsecond line\n";
        let tr = parse_str(src);
        assert_eq!(tr.len(), 2);
        assert_eq!(tr.cues()[0].start, 1_000_000);
        assert_eq!(tr.cues()[0].end, 2_500_000);
        assert_eq!(tr.cues()[0].plain_text(), "Hello there");
        assert_eq!(tr.cues()[1].start, 3_600_000_000);
        assert_eq!(tr.cues()[1].plain_text(), "Yo\nsecond line");
        assert!(tr.cues()[1].spans()[0].style.color.is_some());
    }

    #[test]
    fn crlf_and_bytes_bom() {
        let tr =
            parse(b"\xEF\xBB\xBFWEBVTT\r\n\r\n00:00:01.000 --> 00:00:02.000\r\nA\r\n\r\n").unwrap();
        assert_eq!(tr.len(), 1);
    }

    #[test]
    fn no_header_and_overlap_and_negative() {
        let tr =
            parse_str("00:00:01.000 --> 00:00:05.000\nA\n\n-00:00:01.000 --> 00:00:03.000\nB\n");
        assert_eq!(tr.len(), 2);
        assert_eq!(tr.active_at(2_000_000).count(), 2);
        assert_eq!(tr.cues()[0].start, -1_000_000);
    }

    #[test]
    fn malformed_never_panics() {
        for s in [
            "",
            "WEBVTT",
            "WEBVTT\n\n-->",
            "WEBVTT\n\n00:00:01.000 -->\nx",
            "00:00:02.000 --> 00:00:01.000\nx",
            "WEBVTT\n\n99999999999999999999:00:00.000 --> 1:00:00.000\nx",
            "NOTE",
            "<<<",
            "\0\0\0",
        ] {
            let _ = parse_str(s);
        }
        assert!(parse_str("WEBVTT\n\n00:00:01.000 --> 00:00:02.000 line:0\n").is_empty());
    }

    #[test]
    fn size_cap() {
        assert!(parse(&vec![0u8; MAX_INPUT_BYTES + 1]).is_err());
    }

    #[test]
    fn utf16() {
        let src = "WEBVTT\n\n00:00:01.000 --> 00:00:02.000\n\u{4f60}\u{597d}\n";
        let mut bytes = vec![0xFE, 0xFF];
        for u in src.encode_utf16() {
            bytes.extend_from_slice(&u.to_be_bytes());
        }
        assert_eq!(
            parse(&bytes).unwrap().cues()[0].plain_text(),
            "\u{4f60}\u{597d}"
        );
    }
}
