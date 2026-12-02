//! Folder listing for the viewer: photos and videos mixed, naturally sorted.

use std::cmp::Ordering;
use std::path::{Path, PathBuf};

use crate::format::{MediaKind, media_kind};

/// One supported media file in a folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaEntry {
    /// Full path.
    pub path: PathBuf,
    /// Photo or video (by extension).
    pub kind: MediaKind,
}

/// List supported photo and video files in `dir` (non-recursive, no hidden files), sorted naturally.
pub fn list_media(dir: impl AsRef<Path>) -> std::io::Result<Vec<MediaEntry>> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let Ok(entry) = entry else { continue };
        let path = entry.path();
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        if !entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
            continue;
        }
        if let Some(kind) = media_kind(&path) {
            out.push(MediaEntry { path, kind });
        }
    }
    out.sort_by(|a, b| natural_cmp_path(&a.path, &b.path));
    Ok(out)
}

/// Photo-only convenience over [`list_media`].
pub fn list_photos(dir: impl AsRef<Path>) -> std::io::Result<Vec<PathBuf>> {
    Ok(list_media(dir)?
        .into_iter()
        .filter(|e| e.kind == MediaKind::Photo)
        .map(|e| e.path)
        .collect())
}

/// Natural ordering of file names (`file2 < file10`, case-insensitive, leading zeros tolerated).
pub fn natural_cmp_path(a: &Path, b: &Path) -> Ordering {
    let an = a
        .file_name()
        .map(|s| s.to_string_lossy())
        .unwrap_or_default();
    let bn = b
        .file_name()
        .map(|s| s.to_string_lossy())
        .unwrap_or_default();
    natural_cmp(&an, &bn)
}

/// Natural string comparison: digit runs compare by numeric value, everything else
/// case-insensitively; ties fall back to a plain comparison so the order is total.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (mut ai, mut bi) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (ai.peek().copied(), bi.peek().copied()) {
            (None, None) => return a.cmp(b),
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let na = take_digits(&mut ai);
                let nb = take_digits(&mut bi);
                let (ta, tb) = (na.trim_start_matches('0'), nb.trim_start_matches('0'));
                let ord = ta.len().cmp(&tb.len()).then_with(|| ta.cmp(tb));
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            (Some(x), Some(y)) => {
                let ord = x.to_lowercase().cmp(y.to_lowercase());
                if ord != Ordering::Equal {
                    return ord;
                }
                ai.next();
                bi.next();
            }
        }
    }
}

fn take_digits(it: &mut std::iter::Peekable<std::str::Chars<'_>>) -> String {
    let mut s = String::new();
    while let Some(&c) = it.peek() {
        if !c.is_ascii_digit() {
            break;
        }
        s.push(c);
        it.next();
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn natural_order() {
        let mut v = vec![
            "file10.jpg",
            "file2.jpg",
            "File1.jpg",
            "file02.jpg",
            "a.jpg",
            "file1b.jpg",
            "file1.jpg",
        ];
        v.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(
            v,
            [
                "a.jpg",
                "File1.jpg",
                "file1.jpg",
                "file1b.jpg",
                "file02.jpg",
                "file2.jpg",
                "file10.jpg"
            ]
        );
        assert_eq!(natural_cmp("img9", "img10"), Ordering::Less);
        assert_eq!(natural_cmp("img10", "img9"), Ordering::Greater);
        assert_eq!(natural_cmp("x", "x"), Ordering::Equal);
        assert_eq!(
            natural_cmp("a99999999999999999999999", "a100000000000000000000000"),
            Ordering::Less
        );
    }

    #[test]
    fn lists_mixed_media_sorted() {
        let dir = std::env::temp_dir().join(format!("kinora-image-folder-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for n in [
            "b10.jpg",
            "b2.PNG",
            "clip1.mp4",
            "notes.txt",
            ".hidden.jpg",
            "a.webp",
        ] {
            std::fs::write(dir.join(n), b"x").unwrap();
        }
        std::fs::create_dir_all(dir.join("sub.jpg")).unwrap(); // directories are skipped
        let names: Vec<_> = list_media(&dir)
            .unwrap()
            .iter()
            .map(|e| {
                (
                    e.path.file_name().unwrap().to_string_lossy().into_owned(),
                    e.kind,
                )
            })
            .collect();
        assert_eq!(
            names,
            [
                ("a.webp".into(), MediaKind::Photo),
                ("b2.PNG".into(), MediaKind::Photo),
                ("b10.jpg".into(), MediaKind::Photo),
                ("clip1.mp4".into(), MediaKind::Video),
            ]
        );
        assert_eq!(list_photos(&dir).unwrap().len(), 3);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
