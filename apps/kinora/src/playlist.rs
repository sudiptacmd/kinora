//! Queue building for folder playback and `.m3u` / `.m3u8` playlist files.
//!
//! Everything here is pure or blocking-IO helpers meant to run off the UI thread. Playlist files are
//! untrusted: they are size-capped, only `http(s)/rtsp/rtmp/srt` URLs and plain media paths survive,
//! and unknown lines are ignored.

use std::path::{Path, PathBuf};

use kinora_image::natural_cmp_path;
use kinora_media::{MediaKind, media_kind_from_path};

use crate::urls;

/// Hard cap on queue length (folders and playlist files).
pub const MAX_ITEMS: usize = 5_000;
/// Largest playlist file that will be read.
pub const MAX_M3U_BYTES: u64 = 1 << 20;

/// Whether the file extension is something the player can queue (video or audio).
pub fn is_queueable(path: &Path) -> bool {
    matches!(
        media_kind_from_path(path),
        MediaKind::Video | MediaKind::Audio
    )
}

/// `.m3u` / `.m3u8` (the only playlist formats supported).
pub fn is_m3u(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("m3u") || e.eq_ignore_ascii_case("m3u8"))
}

/// Pure queue builder: keeps queueable, non-hidden entries, sorts naturally, caps the length and
/// guarantees `current` is present.
pub fn build_queue(entries: impl IntoIterator<Item = PathBuf>, current: &Path) -> Vec<PathBuf> {
    let mut list: Vec<PathBuf> = entries
        .into_iter()
        .filter(|p| {
            is_queueable(p)
                && !p
                    .file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with('.'))
        })
        .collect();
    if !list.iter().any(|p| p == current) {
        list.push(current.to_owned());
    }
    list.sort_by(|a, b| natural_cmp_path(a, b));
    list.dedup();
    if list.len() > MAX_ITEMS {
        // Keep a window around the current item rather than dropping it.
        let at = list.iter().position(|p| p == current).unwrap_or(0);
        let start = at.saturating_sub(MAX_ITEMS / 2).min(list.len() - MAX_ITEMS);
        list = list.split_off(start);
        list.truncate(MAX_ITEMS);
    }
    list
}

/// Lists the folder of `current` (blocking IO).
pub fn folder_queue(current: &Path) -> Vec<PathBuf> {
    let dir = current
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let entries = std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(Result::ok)
                .filter(|e| e.file_type().is_ok_and(|t| t.is_file() || t.is_symlink()))
                .map(|e| e.path())
                .filter(|p| is_queueable(p))
                .take(MAX_ITEMS * 4)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    build_queue(entries, current)
}

/// Parsed playlist file.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct M3u {
    pub items: Vec<PathBuf>,
    /// The file is an HLS manifest (media playlist or master), to be played as a stream, not queued.
    pub hls: bool,
}

/// Parses `.m3u` text. `base` is the playlist's directory, used to resolve relative paths.
pub fn parse_m3u(text: &str, base: &Path) -> M3u {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut out = M3u::default();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(tag) = line.strip_prefix('#') {
            if tag.starts_with("EXT-X-") {
                out.hls = true;
            }
            continue;
        }
        if out.items.len() >= MAX_ITEMS {
            break;
        }
        if let Some(item) = resolve_entry(line, base) {
            out.items.push(item);
        }
    }
    if out.hls {
        out.items.clear();
    }
    out
}

fn resolve_entry(line: &str, base: &Path) -> Option<PathBuf> {
    if line.len() > urls::MAX_URL_LEN || line.chars().any(|c| c.is_control() || c == '|') {
        return None;
    }
    if line.contains("://") {
        // Only supported network schemes; `file://` is read as a local path.
        if let Ok(url) = urls::validate(line) {
            return Some(PathBuf::from(url));
        }
        let rest = line
            .get(..7)
            .filter(|p| p.eq_ignore_ascii_case("file://"))
            .map(|_| &line[7..])?;
        return resolve_entry(rest, base);
    }
    // UNC paths would reach out to arbitrary network hosts.
    if line.starts_with("\\\\") || line.starts_with("//") {
        return None;
    }
    let path = PathBuf::from(line.replace('\\', if cfg!(windows) { "\\" } else { "/" }));
    let full = if path.is_absolute() {
        path
    } else {
        base.join(path)
    };
    is_queueable(&full).then_some(full)
}

/// Reads and parses a playlist file (blocking IO, size-capped).
pub fn load_m3u(path: &Path) -> Result<M3u, String> {
    use std::io::Read;
    let file = std::fs::File::open(path).map_err(|e| format!("Can't open the playlist: {e}"))?;
    let mut bytes = Vec::new();
    file.take(MAX_M3U_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("Can't read the playlist: {e}"))?;
    if bytes.len() as u64 > MAX_M3U_BYTES {
        return Err("That playlist file is too large.".into());
    }
    let text = String::from_utf8_lossy(&bytes);
    let base = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    Ok(parse_m3u(&text, base))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(list: &[PathBuf]) -> Vec<String> {
        list.iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn builds_sorted_media_only_queue() {
        let dir = Path::new("/v");
        let entries = [
            "ep10.mkv",
            "ep2.mkv",
            "ep1.MKV",
            "notes.txt",
            "cover.jpg",
            ".hidden.mp4",
            "song.flac",
            "sub.srt",
        ]
        .map(|n| dir.join(n));
        let queue = build_queue(entries, &dir.join("ep2.mkv"));
        assert_eq!(
            names(&queue),
            ["ep1.MKV", "ep2.mkv", "ep10.mkv", "song.flac"]
        );
    }

    #[test]
    fn current_is_always_included() {
        let dir = Path::new("/v");
        let queue = build_queue([dir.join("b.mp4")], &dir.join("a.mp4"));
        assert_eq!(names(&queue), ["a.mp4", "b.mp4"]);
    }

    #[test]
    fn cap_keeps_current() {
        let dir = Path::new("/v");
        let entries: Vec<PathBuf> = (0..MAX_ITEMS + 50)
            .map(|i| dir.join(format!("f{i:05}.mp4")))
            .collect();
        let current = dir.join(format!("f{:05}.mp4", MAX_ITEMS + 40));
        let queue = build_queue(entries, &current);
        assert_eq!(queue.len(), MAX_ITEMS);
        assert!(queue.contains(&current));
    }

    #[test]
    fn m3u_resolves_relative_and_ignores_junk() {
        let text = "\u{feff}#EXTM3U\n#EXTINF:10,Title\nclip1.mp4\n\nsub/clip2.mkv\n/abs/clip3.webm\nnotes.txt\n#EXTVLCOPT:x\n\
            http://host/stream.m3u8\nconcat:a.mp4|b.mp4\npipe:0\nftp://h/x.mp4\n\\\\server\\share\\x.mp4\n//server/x.mp4\nfile:///tmp/f.mp4\nbad\u{7}.mp4\n";
        let parsed = parse_m3u(text, Path::new("/lists"));
        assert!(!parsed.hls);
        assert_eq!(
            parsed.items,
            [
                "/lists/clip1.mp4",
                "/lists/sub/clip2.mkv",
                "/abs/clip3.webm",
                "http://host/stream.m3u8",
                "/tmp/f.mp4",
            ]
            .map(PathBuf::from)
        );
    }

    #[test]
    fn hls_manifest_is_detected_not_queued() {
        let text = "#EXTM3U\n#EXT-X-TARGETDURATION:6\n#EXTINF:6,\nseg0.ts\n";
        let parsed = parse_m3u(text, Path::new("/x"));
        assert!(parsed.hls);
        assert!(parsed.items.is_empty());
    }

    #[test]
    fn m3u_item_cap() {
        let text = "a.mp4\n".repeat(MAX_ITEMS + 10);
        assert_eq!(parse_m3u(&text, Path::new("/x")).items.len(), MAX_ITEMS);
    }

    #[test]
    fn load_rejects_huge_files() {
        let dir = std::env::temp_dir().join(format!("kinora-m3u-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let big = dir.join("big.m3u");
        std::fs::write(&big, vec![b'#'; (MAX_M3U_BYTES + 5) as usize]).unwrap();
        assert!(load_m3u(&big).is_err());
        let ok = dir.join("ok.m3u");
        std::fs::write(&ok, "one.mp4\n").unwrap();
        assert_eq!(load_m3u(&ok).unwrap().items, [dir.join("one.mp4")]);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
