//! Classification helpers for paths and URIs.

use std::path::{Path, PathBuf};

/// Coarse media category derived from a file extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MediaKind {
    Video,
    Audio,
    Subtitle,
    Playlist,
    Unknown,
}

const VIDEO_EXT: &[&str] = &[
    "mp4", "m4v", "mkv", "webm", "avi", "mov", "wmv", "flv", "ts", "m2ts", "mts", "mpg", "mpeg",
    "ogv", "3gp", "vob", "asf", "rm", "rmvb",
];
const AUDIO_EXT: &[&str] = &[
    "mp3", "flac", "wav", "ogg", "oga", "opus", "m4a", "aac", "wma", "aiff", "aif", "ape", "mka",
    "ac3", "dts",
];
const SUBTITLE_EXT: &[&str] = &["srt", "ass", "ssa", "vtt", "sub", "sup"];
const PLAYLIST_EXT: &[&str] = &["m3u", "m3u8", "pls", "xspf", "cue"];

/// Guess the media kind from the file extension (case-insensitive).
pub fn media_kind_from_path(path: &Path) -> MediaKind {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return MediaKind::Unknown;
    };
    let ext = ext.to_ascii_lowercase();
    let ext = ext.as_str();
    if VIDEO_EXT.contains(&ext) {
        MediaKind::Video
    } else if AUDIO_EXT.contains(&ext) {
        MediaKind::Audio
    } else if SUBTITLE_EXT.contains(&ext) {
        MediaKind::Subtitle
    } else if PLAYLIST_EXT.contains(&ext) {
        MediaKind::Playlist
    } else {
        MediaKind::Unknown
    }
}

/// What a string passed to `Command::Open` refers to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UriKind {
    /// `synthetic://...` built-in test source.
    Synthetic,
    /// Local file (plain path, Windows drive path, or `file://`).
    File(PathBuf),
    /// Network URL such as http(s), rtsp, rtmp.
    Network { scheme: String },
    /// Unrecognised scheme.
    Unknown { scheme: String },
}

const NETWORK_SCHEMES: &[&str] = &[
    "http", "https", "rtsp", "rtmp", "rtmps", "mms", "mmsh", "udp", "rtp", "srt", "ftp", "hls",
];

/// Classify an open target string.
pub fn classify_uri(uri: &str) -> UriKind {
    let Some((scheme, rest)) = uri.split_once("://") else {
        return UriKind::File(PathBuf::from(uri));
    };
    let scheme = scheme.to_ascii_lowercase();
    // A single-letter "scheme" is a Windows drive.
    if scheme.len() == 1 {
        return UriKind::File(PathBuf::from(uri));
    }
    match scheme.as_str() {
        "synthetic" => UriKind::Synthetic,
        "file" => {
            // file:///C:/x -> C:/x on Windows-looking paths, /x otherwise.
            let rest = rest
                .strip_prefix('/')
                .filter(|r| r.as_bytes().get(1) == Some(&b':'))
                .unwrap_or(rest);
            UriKind::File(PathBuf::from(rest))
        }
        s if NETWORK_SCHEMES.contains(&s) => UriKind::Network { scheme },
        _ => UriKind::Unknown { scheme },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds() {
        assert_eq!(media_kind_from_path(Path::new("a/b.MKV")), MediaKind::Video);
        assert_eq!(media_kind_from_path(Path::new("x.flac")), MediaKind::Audio);
        assert_eq!(
            media_kind_from_path(Path::new("x.srt")),
            MediaKind::Subtitle
        );
        assert_eq!(
            media_kind_from_path(Path::new("x.m3u8")),
            MediaKind::Playlist
        );
        assert_eq!(media_kind_from_path(Path::new("noext")), MediaKind::Unknown);
    }

    #[test]
    fn uris() {
        assert_eq!(classify_uri("synthetic://test"), UriKind::Synthetic);
        assert_eq!(
            classify_uri(r"C:\v\a.mp4"),
            UriKind::File(PathBuf::from(r"C:\v\a.mp4"))
        );
        assert_eq!(
            classify_uri("file:///C:/v/a.mp4"),
            UriKind::File(PathBuf::from("C:/v/a.mp4"))
        );
        assert!(matches!(
            classify_uri("https://x/y.m3u8"),
            UriKind::Network { .. }
        ));
        assert!(matches!(
            classify_uri("gopher://x"),
            UriKind::Unknown { .. }
        ));
    }
}
