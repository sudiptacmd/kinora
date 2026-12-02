//! Online subtitle search (feature `online`).
//!
//! Nothing here talks to the network until a provider's `search`/`download` is called. API keys
//! are supplied by the caller. HTTP goes through the [`HttpTransport`] trait so providers can be
//! tested with recorded fixtures; the default transport is a blocking `ureq` client using rustls
//! with a 10 s timeout and 5 MiB response cap.

mod archive;
mod hash;
mod http;
mod opensubtitles;
mod rank;
mod release;
mod subdl;
#[cfg(test)]
pub(crate) mod testutil;

pub use archive::extract_subtitle_from_zip;
pub use hash::{moviehash, moviehash_from_reader};
pub use http::{
    HttpRequest, HttpResponse, HttpTransport, MAX_RESPONSE_BYTES, Method, REQUEST_TIMEOUT,
    UreqTransport,
};
pub use opensubtitles::OpenSubtitles;
pub use rank::{RankPrefs, rank, release_similarity};
pub use release::{ReleaseInfo, parse_release_name};
pub use subdl::SubDl;

use crate::error::{Error, Result};

/// User-Agent sent to all providers.
pub const USER_AGENT: &str = "Kinora v0.1";

/// A subtitle search request.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Query {
    /// OpenSubtitles hash of the video (see [`moviehash`]); exact-match search.
    pub moviehash: Option<String>,
    /// Free-text title (parsed from the file name, never a raw path).
    pub query: Option<String>,
    /// Release year.
    pub year: Option<u32>,
    /// Season number (TV).
    pub season: Option<u32>,
    /// Episode number (TV).
    pub episode: Option<u32>,
    /// Wanted languages, ISO 639-1 codes (`"en"`, `"pt"`), in preference order.
    pub languages: Vec<String>,
}

impl Query {
    /// Build a query from a video file name using [`parse_release_name`].
    pub fn from_file_name(
        file_name: &str,
        moviehash: Option<String>,
        languages: Vec<String>,
    ) -> Self {
        let r = parse_release_name(file_name);
        Self {
            moviehash,
            query: (!r.title.is_empty()).then_some(r.title),
            year: r.year,
            season: r.season,
            episode: r.episode,
            languages,
        }
    }
}

/// One candidate subtitle returned by a provider.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SubtitleResult {
    /// Provider name (`"opensubtitles"`, `"subdl"`).
    pub provider: String,
    /// Provider-specific identifier passed back to `download` (file id or archive path).
    pub id: String,
    /// Suggested file name.
    pub file_name: String,
    /// Release name this subtitle was made for.
    pub release: String,
    /// Language, lower-case ISO 639-1 where the provider supplies it.
    pub language: String,
    /// True when the provider matched this file by video hash.
    pub hash_match: bool,
    /// Community rating (0-10), if known.
    pub rating: Option<f32>,
    /// Download count, if known.
    pub downloads: u64,
    /// Hearing-impaired (SDH) subtitle.
    pub hearing_impaired: bool,
    /// Season this subtitle targets.
    pub season: Option<u32>,
    /// Episode this subtitle targets.
    pub episode: Option<u32>,
}

/// Remaining API quota as reported by the provider.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Quota {
    /// Requests/downloads left in the current window.
    pub remaining: Option<u32>,
    /// Size of the window's allowance.
    pub limit: Option<u32>,
    /// Seconds until the allowance resets.
    pub reset_secs: Option<u64>,
}

/// A source of subtitles.
pub trait SubtitleProvider: Send + Sync {
    /// Stable provider name, matching [`SubtitleResult::provider`].
    fn name(&self) -> &'static str;
    /// Search for subtitles.
    fn search(&self, q: &Query) -> Result<Vec<SubtitleResult>>;
    /// Download the subtitle file bytes (already extracted from any archive).
    fn download(&self, r: &SubtitleResult) -> Result<Vec<u8>>;
    /// Last known quota, from rate-limit headers / API responses.
    fn quota(&self) -> Option<Quota>;
}

/// Percent-encode for a URL query component.
pub(crate) fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Join `key=value` pairs (values percent-encoded) into a query string.
pub(crate) fn query_string(params: &[(&str, String)]) -> String {
    params
        .iter()
        .map(|(k, v)| format!("{k}={}", url_encode(v)))
        .collect::<Vec<_>>()
        .join("&")
}

fn leading_int(s: &str) -> Option<u64> {
    let digits: String = s.trim().chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

/// Extract a [`Quota`] from rate-limit headers (`X-RateLimit-Remaining`, `RateLimit-Limit`,
/// `X-RateLimit-Reset`, `Retry-After`, ...). `None` if no relevant header is present.
pub(crate) fn quota_from_headers(resp: &HttpResponse) -> Option<Quota> {
    let get = |names: &[&str]| {
        names
            .iter()
            .find_map(|n| resp.header(n))
            .and_then(leading_int)
    };
    let q = Quota {
        remaining: get(&["x-ratelimit-remaining", "ratelimit-remaining"])
            .map(|v| u32::try_from(v).unwrap_or(u32::MAX)),
        limit: get(&["x-ratelimit-limit", "ratelimit-limit"])
            .map(|v| u32::try_from(v).unwrap_or(u32::MAX)),
        reset_secs: get(&["x-ratelimit-reset", "ratelimit-reset", "retry-after"]),
    };
    (q != Quota::default()).then_some(q)
}

/// Convert a non-2xx response to the matching [`Error`].
pub(crate) fn check_status(resp: &HttpResponse) -> Result<()> {
    if (200..300).contains(&resp.status) {
        return Ok(());
    }
    let message = serde_json::from_slice::<serde_json::Value>(&resp.body)
        .ok()
        .and_then(|v| {
            ["message", "error"]
                .iter()
                .find_map(|k| v.get(k).and_then(|m| m.as_str()).map(str::to_owned))
        })
        .unwrap_or_else(|| {
            String::from_utf8_lossy(&resp.body[..resp.body.len().min(200)]).into_owned()
        });
    Err(match resp.status {
        401 | 403 => Error::Auth(message),
        406 => Error::QuotaExceeded(message),
        429 => Error::RateLimited {
            retry_after_secs: quota_from_headers(resp).and_then(|q| q.reset_secs),
        },
        status => Error::Status { status, message },
    })
}

pub(crate) fn json_u32(v: &serde_json::Value, key: &str) -> Option<u32> {
    let x = v.get(key)?;
    x.as_u64()
        .or_else(|| x.as_str().and_then(|s| s.trim().parse().ok()))
        .and_then(|n| u32::try_from(n).ok())
}

pub(crate) fn json_str<'a>(v: &'a serde_json::Value, key: &str) -> &'a str {
    v.get(key).and_then(serde_json::Value::as_str).unwrap_or("")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resp(status: u16, headers: &[(&str, &str)], body: &str) -> HttpResponse {
        HttpResponse {
            status,
            headers: headers
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
            body: body.as_bytes().to_vec(),
        }
    }

    #[test]
    fn encoding() {
        assert_eq!(url_encode("a b&c=d/é"), "a%20b%26c%3Dd%2F%C3%A9");
        assert_eq!(
            query_string(&[("q", "x y".into()), ("n", "1".into())]),
            "q=x%20y&n=1"
        );
    }

    #[test]
    fn quota_headers() {
        let r = resp(
            200,
            &[
                ("X-RateLimit-Remaining", "17"),
                ("ratelimit-limit", "100, 100;w=60"),
                ("Retry-After", "30"),
            ],
            "",
        );
        assert_eq!(
            quota_from_headers(&r),
            Some(Quota {
                remaining: Some(17),
                limit: Some(100),
                reset_secs: Some(30)
            })
        );
        assert_eq!(quota_from_headers(&resp(200, &[("x", "y")], "")), None);
    }

    #[test]
    fn status_mapping() {
        assert!(check_status(&resp(200, &[], "")).is_ok());
        assert!(
            matches!(check_status(&resp(401, &[], r#"{"message":"bad key"}"#)), Err(Error::Auth(m)) if m == "bad key")
        );
        assert!(matches!(
            check_status(&resp(406, &[], "{}")),
            Err(Error::QuotaExceeded(_))
        ));
        assert!(matches!(
            check_status(&resp(429, &[("retry-after", "7")], "")),
            Err(Error::RateLimited {
                retry_after_secs: Some(7)
            })
        ));
        assert!(matches!(
            check_status(&resp(500, &[], "boom")),
            Err(Error::Status { status: 500, .. })
        ));
    }

    #[test]
    fn query_from_file_name() {
        let q = Query::from_file_name(
            "The.Show.S02E05.1080p.WEB.x264-GRP.mkv",
            Some("abc".into()),
            vec!["en".into()],
        );
        assert_eq!(q.query.as_deref(), Some("The Show"));
        assert_eq!((q.season, q.episode), (Some(2), Some(5)));
    }
}
