//! Safe subtitle extraction from provider zip archives.

use super::release::parse_release_name;
use crate::error::{Error, Result};
use std::io::{Cursor, Read};

/// Max entries inspected in one archive.
const MAX_ENTRIES: usize = 2000;
/// Max size of the extracted subtitle (also enforced while reading, not just from the header).
const MAX_EXTRACTED: u64 = 8 * 1024 * 1024;
const EXTS: &[&str] = &["srt", "ass", "ssa", "vtt"];

fn is_safe_name(name: &str) -> bool {
    if name.is_empty() || name.contains('\0') || name.starts_with(['/', '\\']) {
        return false;
    }
    let b = name.as_bytes();
    if b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic() {
        return false;
    }
    !name.split(['/', '\\']).any(|c| c == "..")
}

fn ext_priority(name: &str) -> Option<usize> {
    let ext = name.rsplit_once('.')?.1.to_ascii_lowercase();
    EXTS.iter().position(|e| *e == ext)
}

/// Extract the best subtitle file from a zip archive and return `(entry file name, bytes)`.
///
/// * Every entry name is validated; archives containing path-traversal (`..`), absolute or
///   drive-letter paths are rejected with [`Error::UnsafeArchive`] (nothing is written to disk
///   regardless).
/// * Entry count and extracted size are capped; sizes are enforced while reading, so a lying
///   header cannot cause unbounded allocation.
/// * With `season`/`episode` hints (season packs), entries whose name matches are preferred.
///   Otherwise `.srt` is preferred over `.ass`, `.ssa`, `.vtt`.
pub fn extract_subtitle_from_zip(
    data: &[u8],
    season: Option<u32>,
    episode: Option<u32>,
) -> Result<(String, Vec<u8>)> {
    let mut zip = zip::ZipArchive::new(Cursor::new(data)).map_err(|e| Error::Zip(e.to_string()))?;
    if zip.len() > MAX_ENTRIES {
        return Err(Error::Zip(format!("too many entries ({})", zip.len())));
    }
    // (index, full name, priority)
    let mut candidates: Vec<(usize, String, usize)> = Vec::new();
    for i in 0..zip.len() {
        let name = match zip.by_index_raw(i) {
            Ok(f) => f
                .name()
                .map(std::borrow::Cow::into_owned)
                .map_err(|_| Error::UnsafeArchive("undecodable entry name".into()))?,
            Err(e) => return Err(Error::Zip(e.to_string())),
        };
        if !is_safe_name(&name) {
            return Err(Error::UnsafeArchive(name.chars().take(80).collect()));
        }
        if name.ends_with(['/', '\\']) {
            continue;
        }
        if let Some(p) = ext_priority(&name) {
            candidates.push((i, name, p));
        }
    }
    if candidates.is_empty() {
        return Err(Error::NoSubtitleInArchive);
    }
    if let Some(ep) = episode {
        let matching: Vec<_> = candidates
            .iter()
            .filter(|(_, n, _)| {
                let r = parse_release_name(n);
                r.episode == Some(ep)
                    && (season.is_none() || r.season.is_none() || r.season == season)
            })
            .cloned()
            .collect();
        if !matching.is_empty() {
            candidates = matching;
        }
    }
    candidates.sort_by(|a, b| a.2.cmp(&b.2).then_with(|| a.1.cmp(&b.1)));
    for (idx, name, _) in candidates {
        let Ok(file) = zip.by_index(idx) else {
            continue;
        }; // encrypted / unsupported: try next
        let mut buf = Vec::new();
        file.take(MAX_EXTRACTED + 1)
            .read_to_end(&mut buf)
            .map_err(|e| Error::Zip(e.to_string()))?;
        if buf.len() as u64 > MAX_EXTRACTED {
            return Err(Error::ResponseTooLarge {
                max: MAX_EXTRACTED as usize,
            });
        }
        let base = name.rsplit(['/', '\\']).next().unwrap_or(&name).to_owned();
        return Ok((base, buf));
    }
    Err(Error::NoSubtitleInArchive)
}

#[cfg(test)]
pub(crate) mod test_zip {
    //! Tiny stored-zip writer for tests (no compression, no extra dependencies).

    fn crc32(data: &[u8]) -> u32 {
        let mut crc = !0u32;
        for &b in data {
            crc ^= u32::from(b);
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }

    pub(crate) fn build(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut central = Vec::new();
        for (name, data) in entries {
            let off = out.len() as u32;
            let crc = crc32(data);
            let mut local = vec![0x50, 0x4b, 3, 4, 10, 0, 0, 0, 0, 0, 0, 0, 0, 0];
            local.extend(crc.to_le_bytes());
            local.extend((data.len() as u32).to_le_bytes());
            local.extend((data.len() as u32).to_le_bytes());
            local.extend((name.len() as u16).to_le_bytes());
            local.extend([0, 0]);
            out.extend(local);
            out.extend(name.as_bytes());
            out.extend(*data);
            let mut c = vec![0x50, 0x4b, 1, 2, 20, 0, 10, 0, 0, 0, 0, 0, 0, 0, 0, 0];
            c.extend(crc.to_le_bytes());
            c.extend((data.len() as u32).to_le_bytes());
            c.extend((data.len() as u32).to_le_bytes());
            c.extend((name.len() as u16).to_le_bytes());
            c.extend([0u8; 12]);
            c.extend(off.to_le_bytes());
            c.extend(name.as_bytes());
            central.extend(c);
        }
        let cd_off = out.len() as u32;
        let cd_len = central.len() as u32;
        out.extend(central);
        out.extend([0x50, 0x4b, 5, 6, 0, 0, 0, 0]);
        out.extend((entries.len() as u16).to_le_bytes());
        out.extend((entries.len() as u16).to_le_bytes());
        out.extend(cd_len.to_le_bytes());
        out.extend(cd_off.to_le_bytes());
        out.extend([0, 0]);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::test_zip::build;
    use super::*;

    #[test]
    fn picks_srt_over_others_and_strips_dirs() {
        let z = build(&[
            ("readme.txt", b"x"),
            ("sub/Movie.ass", b"a"),
            ("sub/Movie.srt", b"srt body"),
        ]);
        let (name, data) = extract_subtitle_from_zip(&z, None, None).unwrap();
        assert_eq!(name, "Movie.srt");
        assert_eq!(data, b"srt body");
    }

    #[test]
    fn season_pack_episode_selection() {
        let z = build(&[
            ("Show.S01E01.srt", b"one"),
            ("Show.S01E02.srt", b"two"),
            ("Show.S02E02.srt", b"other season"),
        ]);
        assert_eq!(
            extract_subtitle_from_zip(&z, Some(1), Some(2)).unwrap().1,
            b"two"
        );
        assert_eq!(
            extract_subtitle_from_zip(&z, Some(2), Some(2)).unwrap().1,
            b"other season"
        );
        // No match -> falls back to alphabetical first.
        assert_eq!(
            extract_subtitle_from_zip(&z, Some(1), Some(9)).unwrap().1,
            b"one"
        );
    }

    #[test]
    fn rejects_path_traversal() {
        for bad in [
            "../evil.srt",
            "a/../../evil.srt",
            "/etc/passwd.srt",
            "C:\\x.srt",
            "a\\..\\b.srt",
        ] {
            let z = build(&[("ok.srt", b"x"), (bad, b"y")]);
            assert!(
                matches!(
                    extract_subtitle_from_zip(&z, None, None),
                    Err(Error::UnsafeArchive(_))
                ),
                "{bad}"
            );
        }
    }

    #[test]
    fn no_subtitle_and_garbage() {
        let z = build(&[("a.txt", b"x"), ("dir/", b"")]);
        assert!(matches!(
            extract_subtitle_from_zip(&z, None, None),
            Err(Error::NoSubtitleInArchive)
        ));
        assert!(matches!(
            extract_subtitle_from_zip(b"not a zip", None, None),
            Err(Error::Zip(_))
        ));
        assert!(matches!(
            extract_subtitle_from_zip(b"", None, None),
            Err(Error::Zip(_))
        ));
    }

    #[test]
    fn size_cap_enforced() {
        let big = vec![b'a'; MAX_EXTRACTED as usize + 1];
        let z = build(&[("big.srt", &big)]);
        assert!(matches!(
            extract_subtitle_from_zip(&z, None, None),
            Err(Error::ResponseTooLarge { .. })
        ));
    }
}
