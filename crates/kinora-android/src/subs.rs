//! Subtitle cues for the Kotlin side: embedded events from the engine and external subtitle files, as small
//! JSON documents the UI draws itself (text, italic/bold).

use kinora_core::{SubtitleEvent, SubtitlePayload};
use serde_json::{Value, json};

/// Flag bits of a text span.
const ITALIC: u8 = 1;
const BOLD: u8 = 2;

/// One styled run of a cue line.
fn span(text: &str, flags: u8) -> Value {
    json!([text, flags])
}

/// Turn the text field of an ASS event (with `{\i1}` style overrides and `\N` breaks) into styled spans.
fn ass_spans(text: &str) -> Vec<Value> {
    let mut spans = Vec::new();
    let mut current = String::new();
    let mut flags = 0u8;
    let mut rest = text;
    let flush = |current: &mut String, flags: u8, spans: &mut Vec<Value>| {
        if !current.is_empty() {
            spans.push(span(current, flags));
            current.clear();
        }
    };
    while !rest.is_empty() {
        if let Some(body) = rest.strip_prefix('{')
            && let Some(end) = body.find('}')
        {
            let overrides = &body[..end];
            let mut next = flags;
            for tag in overrides.split('\\').skip(1) {
                match tag.trim() {
                    "i1" => next |= ITALIC,
                    "i0" => next &= !ITALIC,
                    "b1" => next |= BOLD,
                    "b0" => next &= !BOLD,
                    _ => {}
                }
            }
            if next != flags {
                flush(&mut current, flags, &mut spans);
                flags = next;
            }
            rest = &body[end + 1..];
        } else if let Some(after) = rest
            .strip_prefix("\\N")
            .or_else(|| rest.strip_prefix("\\n"))
        {
            current.push('\n');
            rest = after;
        } else if let Some(after) = rest.strip_prefix("\\h") {
            current.push(' ');
            rest = after;
        } else {
            let mut chars = rest.chars();
            if let Some(c) = chars.next() {
                current.push(c);
            }
            rest = chars.as_str();
        }
    }
    flush(&mut current, flags, &mut spans);
    spans
}

/// Spans of one embedded event; `None` for bitmap cues (not drawn on Android yet) and empty text.
fn event_spans(event: &SubtitleEvent) -> Option<Vec<Value>> {
    let SubtitlePayload::Text(text, is_ass) = &event.payload else {
        return None;
    };
    let spans = if *is_ass {
        // `ReadOrder,Layer,Style,Name,MarginL,MarginR,MarginV,Effect,Text`
        let body = text.splitn(9, ',').nth(8)?;
        ass_spans(body)
    } else {
        vec![span(text.trim_end(), 0)]
    };
    (!spans.is_empty()).then_some(spans)
}

/// JSON for a batch of embedded events: `{"gen": n, "cues": [{"s": µs, "e": µs, "spans": [[text, flags]]}]}`.
pub fn batch_json(generation: u64, events: &[SubtitleEvent]) -> String {
    let cues: Vec<_> = events
        .iter()
        .filter_map(|event| {
            let spans = event_spans(event)?;
            // `Micros::MAX` means "until the next cue"; the UI treats a huge end the same way.
            Some(json!({"s": event.start, "e": event.end.min(i64::MAX / 2), "spans": spans}))
        })
        .collect();
    json!({"gen": generation, "cues": cues}).to_string()
}

/// Parse an external subtitle file (SRT, WebVTT, ASS/SSA) into the same cue JSON.
pub fn file_json(bytes: &[u8], ext_hint: Option<&str>) -> Option<String> {
    let track = kinora_subtitle::parse_any(bytes, ext_hint).ok()?;
    let cues: Vec<_> = track
        .cues()
        .iter()
        .map(|cue| {
            let spans: Vec<_> = cue
                .spans()
                .iter()
                .map(|s| {
                    span(
                        &s.text,
                        (u8::from(s.style.italic) * ITALIC) | (u8::from(s.style.bold) * BOLD),
                    )
                })
                .collect();
            json!({"s": cue.start, "e": cue.end, "spans": spans})
        })
        .collect();
    Some(json!({"gen": 0, "cues": cues}).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ass_overrides_become_spans() {
        let spans = ass_spans("Hello {\\i1}there{\\i0}\\Nfriend");
        let flat: Vec<(String, u64)> = spans
            .iter()
            .map(|s| (s[0].as_str().unwrap().to_owned(), s[1].as_u64().unwrap()))
            .collect();
        assert_eq!(
            flat,
            vec![
                ("Hello ".into(), 0),
                ("there".into(), 1),
                ("\nfriend".into(), 0)
            ]
        );
    }
}
