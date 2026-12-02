//! Discovery of external subtitle files next to a video.

use std::path::{Path, PathBuf};

const SUB_EXTS: &[&str] = &["srt", "ass", "ssa", "vtt"];
const SUB_DIRS: &[&str] = &["subs", "subtitles", "subtitle", "sub"];
const MARKERS: &[&str] = &[
    "forced", "sdh", "cc", "hi", "default", "full", "signs", "songs",
];

/// (ISO 639-1, ISO 639-2/B, ISO 639-2/T, English name)
const LANGS: &[(&str, &str, &str, &str)] = &[
    ("en", "eng", "eng", "english"),
    ("es", "spa", "spa", "spanish"),
    ("fr", "fre", "fra", "french"),
    ("de", "ger", "deu", "german"),
    ("it", "ita", "ita", "italian"),
    ("pt", "por", "por", "portuguese"),
    ("ru", "rus", "rus", "russian"),
    ("ja", "jpn", "jpn", "japanese"),
    ("ko", "kor", "kor", "korean"),
    ("zh", "chi", "zho", "chinese"),
    ("ar", "ara", "ara", "arabic"),
    ("hi", "hin", "hin", "hindi"),
    ("bn", "ben", "ben", "bengali"),
    ("tr", "tur", "tur", "turkish"),
    ("nl", "dut", "nld", "dutch"),
    ("pl", "pol", "pol", "polish"),
    ("sv", "swe", "swe", "swedish"),
    ("no", "nor", "nor", "norwegian"),
    ("da", "dan", "dan", "danish"),
    ("fi", "fin", "fin", "finnish"),
    ("el", "gre", "ell", "greek"),
    ("he", "heb", "heb", "hebrew"),
    ("cs", "cze", "ces", "czech"),
    ("hu", "hun", "hun", "hungarian"),
    ("ro", "rum", "ron", "romanian"),
    ("uk", "ukr", "ukr", "ukrainian"),
    ("id", "ind", "ind", "indonesian"),
    ("vi", "vie", "vie", "vietnamese"),
    ("th", "tha", "tha", "thai"),
    ("fa", "per", "fas", "persian"),
    ("bg", "bul", "bul", "bulgarian"),
    ("hr", "hrv", "hrv", "croatian"),
    ("sr", "srp", "srp", "serbian"),
    ("sk", "slo", "slk", "slovak"),
    ("sl", "slv", "slv", "slovenian"),
    ("ms", "may", "msa", "malay"),
    ("ta", "tam", "tam", "tamil"),
    ("ur", "urd", "urd", "urdu"),
];

/// Normalise a language token (`en`, `eng`, `English`, `pt-BR`, `pt_br`) to a lower-case ISO
/// 639-1 code when known. Region suffixes are dropped. Returns `None` for unknown tokens.
pub fn normalize_language(token: &str) -> Option<&'static str> {
    let t = token.trim().to_ascii_lowercase();
    let base = t.split(['-', '_']).next().unwrap_or("");
    LANGS
        .iter()
        .find(|(a, b, c, n)| base == *a || base == *b || base == *c || base == *n)
        .map(|l| l.0)
}

/// Extract a language from the `.`/`_`/`-` separated tokens of a subtitle file name stem.
fn language_of(stem: &str) -> Option<&'static str> {
    stem.rsplit(['.', '_', ' ', '-'])
        .filter(|t| !t.is_empty() && !MARKERS.contains(&t.to_ascii_lowercase().as_str()))
        .find_map(normalize_language)
}

fn is_sub(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| SUB_EXTS.contains(&e.to_ascii_lowercase().as_str()))
}

fn files_in(dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut v: Vec<PathBuf> = rd
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file() || t.is_symlink()))
        .map(|e| e.path())
        .filter(|p| is_sub(p) && p.is_file())
        .collect();
    v.sort();
    v
}

fn dirs_in(dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut v: Vec<PathBuf> = rd
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    v.sort();
    v
}

/// Does `file_stem` (name without the subtitle extension) belong to video `stem`?
/// True for `movie`, `movie.en`, `movie.eng.forced` (case-insensitive).
fn matches_stem(file_stem: &str, stem: &str) -> bool {
    let (f, s) = (file_stem.to_lowercase(), stem.to_lowercase());
    f == s
        || f.strip_prefix(&s)
            .is_some_and(|r| r.starts_with(['.', '_', '-', ' ']))
}

/// Find subtitle files for `video_path`: `movie.srt`, `movie.en.srt`, `movie.eng.forced.ass` in
/// the same directory, and in `Subs/`, `Subtitles/` (also `Subs/<movie>/`). When a `Subs`
/// folder holds no file matching the video name, all its subtitle files are offered (release
/// groups often name them `2_English.srt`). Returns `(path, language)` with the language as an
/// ISO 639-1 code when recognised. Order: same folder first, then sub-folders, each sorted by name.
pub fn find_sidecar_subtitles(video_path: &Path) -> Vec<(PathBuf, Option<String>)> {
    let (Some(dir), Some(stem)) = (
        video_path.parent(),
        video_path.file_stem().and_then(|s| s.to_str()),
    ) else {
        return Vec::new();
    };
    let dir = if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    };
    let mut out: Vec<PathBuf> = Vec::new();
    let stem_of = |p: &Path| {
        p.file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_owned()
    };

    out.extend(
        files_in(dir)
            .into_iter()
            .filter(|p| matches_stem(&stem_of(p), stem)),
    );

    for sub in dirs_in(dir) {
        let name = sub
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if !SUB_DIRS.contains(&name.as_str()) {
            continue;
        }
        let mut candidates = files_in(&sub);
        for nested in dirs_in(&sub) {
            let n = nested.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if n.eq_ignore_ascii_case(stem) {
                candidates.extend(files_in(&nested));
            }
        }
        let matching: Vec<PathBuf> = candidates
            .iter()
            .filter(|p| matches_stem(&stem_of(p), stem))
            .cloned()
            .collect();
        if matching.is_empty() {
            out.extend(candidates);
        } else {
            out.extend(matching);
        }
    }
    out.dedup();
    out.into_iter()
        .map(|p| {
            let s = stem_of(&p);
            // Strip the video stem so a movie called "Spanish Princess" is not tagged "es".
            let rest = if matches_stem(&s, stem) {
                s[stem.len().min(s.len())..].to_owned()
            } else {
                s
            };
            let lang = language_of(&rest).map(str::to_owned);
            (p, lang)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn tmpdir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("kinora-sub-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn language_normalisation() {
        assert_eq!(normalize_language("eng"), Some("en"));
        assert_eq!(normalize_language("EN"), Some("en"));
        assert_eq!(normalize_language("pt-BR"), Some("pt"));
        assert_eq!(normalize_language("French"), Some("fr"));
        assert_eq!(normalize_language("fre"), Some("fr"));
        assert_eq!(normalize_language("fra"), Some("fr"));
        assert_eq!(normalize_language("xx"), None);
        assert_eq!(normalize_language(""), None);
        assert_eq!(language_of(".eng.forced"), Some("en"));
        assert_eq!(language_of("2_English"), Some("en"));
        assert_eq!(language_of(""), None);
    }

    #[test]
    fn finds_sidecars_and_subs_folder() {
        let d = tmpdir("find");
        for f in [
            "movie.mkv",
            "movie.srt",
            "movie.en.srt",
            "movie.eng.forced.ass",
            "Movie.PT-BR.vtt",
            "movie2.srt",
            "other.srt",
            "movie.txt",
        ] {
            fs::write(d.join(f), b"x").unwrap();
        }
        fs::create_dir_all(d.join("Subs")).unwrap();
        fs::write(d.join("Subs/2_English.srt"), b"x").unwrap();
        fs::write(d.join("Subs/3_French.srt"), b"x").unwrap();
        let found = find_sidecar_subtitles(&d.join("movie.mkv"));
        let names: Vec<(String, Option<String>)> = found
            .iter()
            .map(|(p, l)| {
                (
                    p.file_name().unwrap().to_string_lossy().into_owned(),
                    l.clone(),
                )
            })
            .collect();
        let has = |n: &str, l: Option<&str>| names.contains(&(n.to_owned(), l.map(str::to_owned)));
        assert!(has("movie.srt", None));
        assert!(has("movie.en.srt", Some("en")));
        assert!(has("movie.eng.forced.ass", Some("en")));
        assert!(has("Movie.PT-BR.vtt", Some("pt")));
        assert!(has("2_English.srt", Some("en")));
        assert!(has("3_French.srt", Some("fr")));
        assert!(
            !names
                .iter()
                .any(|(n, _)| n == "movie2.srt" || n == "other.srt" || n == "movie.txt")
        );
        assert_eq!(names.len(), 6);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn nested_subs_dir_and_matching_preferred() {
        let d = tmpdir("nested");
        fs::create_dir_all(d.join("Subs/movie")).unwrap();
        fs::write(d.join("Subs/movie/en.srt"), b"x").unwrap();
        fs::write(d.join("Subs/movie.de.srt"), b"x").unwrap();
        fs::write(d.join("Subs/unrelated.srt"), b"x").unwrap();
        let found = find_sidecar_subtitles(&d.join("movie.mp4"));
        // `Subs/movie/en.srt` does not match the stem prefix, but `movie.de.srt` does, so only
        // matching files are returned.
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].1.as_deref(), Some("de"));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn missing_dir_and_odd_paths() {
        assert!(find_sidecar_subtitles(Path::new("/nonexistent/dir/movie.mkv")).is_empty());
        assert!(find_sidecar_subtitles(Path::new("")).is_empty());
        assert!(find_sidecar_subtitles(Path::new("/")).is_empty());
    }

    #[test]
    fn stem_with_language_like_name_is_not_tagged() {
        let d = tmpdir("stem");
        fs::write(d.join("Spanish Princess.srt"), b"x").unwrap();
        let found = find_sidecar_subtitles(&d.join("Spanish Princess.mkv"));
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].1, None);
        let _ = fs::remove_dir_all(&d);
    }
}
