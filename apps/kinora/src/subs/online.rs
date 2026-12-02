//! Online subtitle search and download on background threads (OpenSubtitles and SubDL).
//!
//! Nothing here runs until the user presses Search or picks a result. API keys come from the
//! config, are never logged and are scrubbed from every error text.

use std::path::{Path, PathBuf};

use kinora_subtitle::Error;
use kinora_subtitle::online::{
    OpenSubtitles, Query, Quota, RankPrefs, SubDl, SubtitleProvider, SubtitleResult, moviehash,
    parse_release_name, rank,
};

#[derive(Debug, Clone, Default)]
pub struct Keys {
    pub opensubtitles: String,
    pub subdl: String,
}

impl Keys {
    fn all(&self) -> [&str; 2] {
        [&self.opensubtitles, &self.subdl]
    }
}

#[derive(Debug, Clone)]
pub struct SearchParams {
    /// Local video file (hashed for exact matches); `None` for network media.
    pub video: Option<PathBuf>,
    pub query: String,
    pub language: String,
    pub preferred: Vec<String>,
    pub keys: Keys,
}

#[derive(Debug, Clone, Default)]
pub struct SearchOutcome {
    pub results: Vec<SubtitleResult>,
    /// One short user-facing line per provider that failed.
    pub errors: Vec<String>,
    pub quota: Vec<(String, Quota)>,
}

#[derive(Debug, Clone)]
pub struct Downloaded {
    pub path: PathBuf,
    pub language: String,
    pub quota: Option<(String, Quota)>,
    /// True when the file could not be saved next to the video.
    pub in_cache: bool,
}

pub fn provider_title(name: &str) -> &str {
    match name {
        "opensubtitles" => "OpenSubtitles",
        "subdl" => "SubDL",
        other => other,
    }
}

/// Remove API keys from text that may be shown or logged.
pub fn redact(text: &str, keys: &Keys) -> String {
    keys.all()
        .iter()
        .filter(|k| k.len() >= 4)
        .fold(text.to_owned(), |text, key| text.replace(key, "***"))
}

pub fn friendly_error(provider: &str, error: &Error, keys: &Keys) -> String {
    let name = provider_title(provider);
    let text = match error {
        Error::Auth(_) => format!("{name} rejected the API key. Check it in Settings, Subtitles."),
        Error::RateLimited {
            retry_after_secs: Some(s),
        } => format!("{name} is rate limiting requests. Try again in {s} s."),
        Error::RateLimited { .. } => {
            format!("{name} is rate limiting requests. Try again shortly.")
        }
        Error::QuotaExceeded(_) => format!("{name} download quota reached. It resets daily."),
        Error::Http(message) => format!("Could not reach {name}. {message}"),
        Error::InvalidQuery(why) => format!("{name}: {why}."),
        other => format!("{name}: {other}"),
    };
    redact(&text, keys)
}

fn providers(keys: &Keys) -> Vec<Box<dyn SubtitleProvider>> {
    let mut list: Vec<Box<dyn SubtitleProvider>> = Vec::new();
    if !keys.opensubtitles.trim().is_empty() {
        list.push(Box::new(OpenSubtitles::new(keys.opensubtitles.trim())));
    }
    if !keys.subdl.trim().is_empty() {
        list.push(Box::new(SubDl::new(keys.subdl.trim())));
    }
    list
}

/// Blocking: hash the file, query every configured provider, rank. Run on a worker thread.
pub fn run_search(params: &SearchParams) -> SearchOutcome {
    let mut outcome = SearchOutcome::default();
    let file_name = params
        .video
        .as_ref()
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let release = parse_release_name(&file_name);
    let hash = params.video.as_deref().and_then(|p| moviehash(p).ok());
    let text = params.query.trim();
    let query = Query {
        moviehash: hash,
        query: (!text.is_empty()).then(|| text.to_owned()),
        year: release.year,
        season: release.season,
        episode: release.episode,
        languages: vec![params.language.clone()],
    };
    let providers = providers(&params.keys);
    if providers.is_empty() {
        outcome
            .errors
            .push("Add an OpenSubtitles or SubDL API key in Settings, Subtitles.".into());
        return outcome;
    }
    for provider in &providers {
        match provider.search(&query) {
            Ok(mut found) => outcome.results.append(&mut found),
            Err(error) => {
                let line = friendly_error(provider.name(), &error, &params.keys);
                tracing::warn!(provider = provider.name(), "subtitle search failed: {line}");
                outcome.errors.push(line);
            }
        }
        if let Some(quota) = provider.quota() {
            outcome.quota.push((provider.name().to_owned(), quota));
        }
    }
    let mut languages = vec![params.language.clone()];
    languages.extend(
        params
            .preferred
            .iter()
            .filter(|l| **l != params.language)
            .cloned(),
    );
    outcome.results = rank(
        std::mem::take(&mut outcome.results),
        &RankPrefs {
            languages,
            release_name: (!file_name.is_empty()).then_some(file_name),
        },
    );
    outcome
}

/// Blocking: download one result and store it. Run on a worker thread.
pub fn run_download(
    result: &SubtitleResult,
    video: Option<&Path>,
    keys: &Keys,
) -> Result<Downloaded, String> {
    let providers = providers(keys);
    let provider = providers
        .iter()
        .find(|p| p.name() == result.provider)
        .ok_or_else(|| format!("No API key for {}.", provider_title(&result.provider)))?;
    let bytes = provider.download(result).map_err(|error| {
        let line = friendly_error(provider.name(), &error, keys);
        tracing::warn!(
            provider = provider.name(),
            "subtitle download failed: {line}"
        );
        line
    })?;
    let language = if result.language.is_empty() {
        "und".to_owned()
    } else {
        result.language.to_ascii_lowercase()
    };
    let ext = Path::new(&result.file_name)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .filter(|e| matches!(e.as_str(), "srt" | "ass" | "ssa" | "vtt"))
        .unwrap_or_else(|| "srt".into());
    let (path, in_cache) = save_subtitle(video, &language, &ext, &bytes)
        .map_err(|e| format!("Could not save the subtitle. {e}"))?;
    Ok(Downloaded {
        path,
        language,
        quota: provider.quota().map(|q| (provider.name().to_owned(), q)),
        in_cache,
    })
}

/// Per-user cache folder for downloaded subtitles of media that is not a writable local file.
pub fn cache_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    let base = std::env::var_os("LOCALAPPDATA").map(|p| PathBuf::from(p).join("Kinora"));
    #[cfg(target_os = "macos")]
    let base = std::env::var_os("HOME").map(|p| PathBuf::from(p).join("Library/Caches/Kinora"));
    #[cfg(not(any(windows, target_os = "macos")))]
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
        .map(|p| p.join("kinora"));
    base.map(|p| p.join("subtitles"))
}

/// `<dir>/<stem>.<lang>.<ext>`, with `.2`, `.3`... inserted before the extension if taken.
pub fn unique_name(dir: &Path, stem: &str, language: &str, ext: &str) -> PathBuf {
    let first = dir.join(format!("{stem}.{language}.{ext}"));
    if !first.exists() {
        return first;
    }
    (2..1000)
        .map(|n| dir.join(format!("{stem}.{language}.{n}.{ext}")))
        .find(|p| !p.exists())
        .unwrap_or(first)
}

fn save_subtitle(
    video: Option<&Path>,
    language: &str,
    ext: &str,
    bytes: &[u8],
) -> std::io::Result<(PathBuf, bool)> {
    let stem = video.and_then(|p| p.file_stem()).map_or_else(
        || "subtitle".to_owned(),
        |s| s.to_string_lossy().into_owned(),
    );
    if let Some(dir) = video
        .and_then(Path::parent)
        .filter(|d| !d.as_os_str().is_empty())
    {
        let target = unique_name(dir, &stem, language, ext);
        if std::fs::write(&target, bytes).is_ok() {
            return Ok((target, false));
        }
    }
    let dir = cache_dir().ok_or_else(|| std::io::Error::other("no cache folder"))?;
    std::fs::create_dir_all(&dir)?;
    let target = unique_name(&dir, &stem, language, ext);
    std::fs::write(&target, bytes)?;
    Ok((target, true))
}

pub fn quota_line(provider: &str, quota: &Quota) -> Option<String> {
    let remaining = quota.remaining?;
    let name = provider_title(provider);
    Some(match quota.limit {
        Some(limit) => format!("{name}: {remaining} of {limit} left"),
        None => format!("{name}: {remaining} left"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys() -> Keys {
        Keys {
            opensubtitles: "abcd1234".into(),
            subdl: "secret-key-xyz".into(),
        }
    }

    #[test]
    fn keys_never_reach_error_text() {
        let error = Error::Http("GET https://api.subdl.com/x?api_key=secret-key-xyz failed".into());
        let line = friendly_error("subdl", &error, &keys());
        assert!(!line.contains("secret-key-xyz"));
        assert!(line.contains("***"));
        assert!(redact("token abcd1234", &keys()).contains("***"));
        // Short or empty keys must not blank out unrelated text.
        assert_eq!(redact("hello", &Keys::default()), "hello");
    }

    #[test]
    fn auth_and_quota_errors_are_readable() {
        assert!(
            friendly_error("opensubtitles", &Error::Auth("x".into()), &keys()).contains("API key")
        );
        assert!(
            friendly_error(
                "opensubtitles",
                &Error::RateLimited {
                    retry_after_secs: Some(9)
                },
                &keys()
            )
            .contains("9 s")
        );
        assert!(
            friendly_error("subdl", &Error::QuotaExceeded("x".into()), &keys()).contains("quota")
        );
    }

    #[test]
    fn search_without_keys_reports_instead_of_calling_out() {
        let outcome = run_search(&SearchParams {
            video: None,
            query: "x".into(),
            language: "en".into(),
            preferred: vec![],
            keys: Keys::default(),
        });
        assert!(outcome.results.is_empty());
        assert_eq!(outcome.errors.len(), 1);
    }

    #[test]
    fn saves_next_to_the_video_without_overwriting() {
        let dir = std::env::temp_dir().join(format!("kinora-subsave-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let video = dir.join("Movie.2020.mkv");
        let (first, cached) = save_subtitle(Some(&video), "en", "srt", b"1").unwrap();
        assert_eq!(first, dir.join("Movie.2020.en.srt"));
        assert!(!cached);
        let (second, _) = save_subtitle(Some(&video), "en", "srt", b"2").unwrap();
        assert_eq!(second, dir.join("Movie.2020.en.2.srt"));
        assert_eq!(std::fs::read(&first).unwrap(), b"1");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn quota_text() {
        let q = Quota {
            remaining: Some(17),
            limit: Some(20),
            reset_secs: None,
        };
        assert_eq!(
            quota_line("opensubtitles", &q).as_deref(),
            Some("OpenSubtitles: 17 of 20 left")
        );
        assert_eq!(quota_line("subdl", &Quota::default()), None);
    }
}
