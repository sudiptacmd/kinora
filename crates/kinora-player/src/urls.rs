//! Validation and display helpers for network URLs. URLs typed by the user or found in playlist
//! files are untrusted: only a short allow-list of streaming schemes is ever handed to FFmpeg.

use std::path::Path;

/// Longest URL accepted from the dialog or a playlist line.
pub const MAX_URL_LEN: usize = 2048;

/// Schemes the open-URL dialog and playlist files may use (HLS and DASH are plain http(s)).
const SCHEMES: &[&str] = &["http", "https", "rtsp", "rtmp", "rtmps", "srt"];

fn scheme_of(text: &str) -> Option<(String, &str)> {
    let (scheme, rest) = text.split_once("://")?;
    (!scheme.is_empty()
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')))
    .then(|| (scheme.to_ascii_lowercase(), rest))
}

/// Validates user input and returns the normalised URL.
pub fn validate(input: &str) -> Result<String, &'static str> {
    let text = input.trim();
    if text.is_empty() {
        return Err("Enter a link to open.");
    }
    if text.len() > MAX_URL_LEN {
        return Err("That link is too long.");
    }
    if text.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("Links cannot contain spaces or control characters.");
    }
    let Some((scheme, rest)) = scheme_of(text) else {
        return Err("Start the link with http://, https://, rtsp://, rtmp:// or srt://.");
    };
    if !SCHEMES.contains(&scheme.as_str()) {
        return Err("Only http, https, rtsp, rtmp and srt links are supported.");
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = authority.rsplit('@').next().unwrap_or_default();
    if host.is_empty() || host.starts_with(':') {
        return Err("The link is missing a host name.");
    }
    Ok(format!("{scheme}://{rest}"))
}

/// Whether `path` is really a supported network URL carried in a `PathBuf`.
pub fn is_url(path: &Path) -> bool {
    path.to_str().is_some_and(|s| validate(s).is_ok())
}

/// Anything of the form `scheme://...`, supported or not (local paths never look like this).
pub fn looks_like_uri(path: &Path) -> bool {
    path.to_str()
        .is_some_and(|s| scheme_of(s).is_some_and(|(scheme, _)| scheme.len() > 1))
}

/// Short human title: `host/last-segment`.
pub fn display_title(url: &str) -> String {
    let Some((_, rest)) = scheme_of(url) else {
        return url.to_owned();
    };
    let rest = rest.split(['?', '#']).next().unwrap_or_default();
    let mut parts = rest.split('/').filter(|p| !p.is_empty());
    let host = parts
        .next()
        .unwrap_or_default()
        .rsplit('@')
        .next()
        .unwrap_or_default();
    match parts.next_back() {
        Some(last) => format!("{host}/{last}"),
        None => host.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_streaming_schemes() {
        for url in [
            "http://a.b/c.m3u8",
            "HTTPS://host/x.mpd?t=1",
            "rtsp://10.0.0.1:554/live",
            "rtmp://h/app/key",
            "srt://h:9000",
        ] {
            assert!(validate(url).is_ok(), "{url}");
        }
        assert_eq!(validate("  HTTPS://Host/x  ").unwrap(), "https://Host/x");
    }

    #[test]
    fn rejects_everything_else() {
        for url in [
            "",
            "   ",
            "file:///etc/passwd",
            "ftp://h/x",
            "concat:a|b",
            "pipe:0",
            "javascript://x",
            "http://",
            "https:///x",
            "http://a b",
            "http://a/\u{7}",
            "movie.mp4",
            "udp://1.2.3.4:5",
        ] {
            assert!(validate(url).is_err(), "{url}");
        }
        assert!(validate(&format!("http://a/{}", "x".repeat(MAX_URL_LEN))).is_err());
    }

    #[test]
    fn titles_and_paths() {
        assert_eq!(
            display_title("https://user@cdn.example.com/a/b/stream.m3u8?x=1"),
            "cdn.example.com/stream.m3u8"
        );
        assert_eq!(display_title("rtsp://cam.local"), "cam.local");
        assert!(is_url(Path::new("https://a/b")));
        assert!(!is_url(Path::new("/home/a/b.mp4")));
        assert!(looks_like_uri(Path::new("ftp://x/y")));
        assert!(!looks_like_uri(Path::new("C:\\a\\b.mp4")));
        assert!(!looks_like_uri(Path::new("/tmp/a.mp4")));
    }
}
