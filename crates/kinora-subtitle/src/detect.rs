//! Format detection and the `parse_any` entry point.

use crate::error::{Error, Result};
use crate::model::{Format, Track};
use crate::text::{MAX_INPUT_BYTES, decode_text};

/// Sniff the subtitle format from content, falling back to the file extension hint
/// (e.g. `"srt"` or `".ass"`). Content wins over the extension.
pub fn detect_format(bytes: &[u8], ext_hint: Option<&str>) -> Option<Format> {
    let head = &bytes[..bytes.len().min(16 * 1024)];
    let text = decode_text(head);
    let lower = text.to_ascii_lowercase();
    let trimmed = lower.trim_start();
    let by_ext = ext_hint.and_then(Format::from_extension);
    if trimmed.starts_with("webvtt") {
        return Some(Format::WebVtt);
    }
    if lower.contains("[script info]")
        || lower.contains("[v4+ styles]")
        || lower.contains("[v4 styles]")
        || lower.contains("[events]")
    {
        let ssa = by_ext == Some(Format::Ssa)
            || (lower.contains("[v4 styles]")
                && !lower.contains("[v4+ styles]")
                && by_ext != Some(Format::Ass))
            || lower.contains("scripttype: v4.00\n")
            || lower.contains("scripttype: v4.00\r");
        return Some(if ssa { Format::Ssa } else { Format::Ass });
    }
    if let Some(p) = lower.find("-->") {
        // SRT uses a decimal comma, VTT a dot; sniff the timestamp left of the arrow.
        let before = lower[..p].trim_end();
        if before.ends_with(|c: char| c.is_ascii_digit()) {
            let frac_sep = before.rfind([',', '.']);
            return Some(match frac_sep.map(|i| before.as_bytes()[i]) {
                Some(b'.') if by_ext != Some(Format::Srt) => Format::WebVtt,
                _ => Format::Srt,
            });
        }
    }
    by_ext
}

/// Detect the format and parse. Fails with [`Error::UnknownFormat`] if nothing matches and
/// [`Error::InputTooLarge`] over [`MAX_INPUT_BYTES`].
pub fn parse_any(bytes: &[u8], ext_hint: Option<&str>) -> Result<Track> {
    if bytes.len() > MAX_INPUT_BYTES {
        return Err(Error::InputTooLarge {
            size: bytes.len(),
            max: MAX_INPUT_BYTES,
        });
    }
    match detect_format(bytes, ext_hint).ok_or(Error::UnknownFormat)? {
        Format::Srt => crate::srt::parse(bytes),
        Format::WebVtt => crate::vtt::parse(bytes),
        Format::Ass | Format::Ssa => crate::ass::parse(bytes),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_by_content() {
        assert_eq!(
            detect_format(b"\xEF\xBB\xBFWEBVTT\n\n", None),
            Some(Format::WebVtt)
        );
        assert_eq!(
            detect_format(b"[Script Info]\nScriptType: v4.00+\n", None),
            Some(Format::Ass)
        );
        assert_eq!(
            detect_format(b"[Script Info]\nScriptType: v4.00\n", None),
            Some(Format::Ssa)
        );
        assert_eq!(
            detect_format(b"1\n00:00:01,000 --> 00:00:02,000\nx", None),
            Some(Format::Srt)
        );
        assert_eq!(
            detect_format(b"00:00:01.000 --> 00:00:02.000\nx", None),
            Some(Format::WebVtt)
        );
        assert_eq!(
            detect_format(b"00:00:01.000 --> 00:00:02.000\nx", Some("srt")),
            Some(Format::Srt)
        );
    }

    #[test]
    fn falls_back_to_extension() {
        assert_eq!(
            detect_format(b"nothing here", Some(".SRT")),
            Some(Format::Srt)
        );
        assert_eq!(detect_format(b"nothing here", Some("txt")), None);
        assert_eq!(detect_format(b"", None), None);
    }

    #[test]
    fn content_beats_extension() {
        assert_eq!(
            detect_format(b"WEBVTT\n\n", Some("srt")),
            Some(Format::WebVtt)
        );
    }

    #[test]
    fn parse_any_dispatch() {
        assert_eq!(
            parse_any(b"1\n00:00:01,000 --> 00:00:02,000\nx\n", None)
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            parse_any(b"WEBVTT\n\n00:01.000 --> 00:02.000\nx\n", None)
                .unwrap()
                .len(),
            1
        );
        assert!(matches!(
            parse_any(b"garbage", None),
            Err(Error::UnknownFormat)
        ));
        assert!(parse_any(b"garbage", Some("ass")).unwrap().is_empty());
    }
}
