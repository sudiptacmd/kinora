//! SubDL API (`api.subdl.com/api/v1/subtitles`). Subtitles are served as zip archives.

use super::{
    HttpRequest, HttpTransport, Method, Query, Quota, SubtitleProvider, SubtitleResult, USER_AGENT,
    UreqTransport, check_status, extract_subtitle_from_zip, json_str, json_u32, query_string,
    quota_from_headers,
};
use crate::error::{Error, Result};
use serde_json::Value;
use std::sync::{Arc, Mutex};

const DEFAULT_API: &str = "https://api.subdl.com/api/v1/subtitles";
const DEFAULT_DL: &str = "https://dl.subdl.com";

/// SubDL provider (API-key based).
#[derive(Debug)]
pub struct SubDl {
    transport: Arc<dyn HttpTransport>,
    api_key: String,
    api_url: String,
    dl_base: String,
    quota: Mutex<Option<Quota>>,
}

impl SubDl {
    /// Create a provider with the default HTTPS transport.
    pub fn new(api_key: impl Into<String>) -> Self {
        Self::with_transport(api_key, Arc::new(UreqTransport::new()))
    }

    /// Create a provider with a custom transport (tests, proxies).
    pub fn with_transport(api_key: impl Into<String>, transport: Arc<dyn HttpTransport>) -> Self {
        Self {
            transport,
            api_key: api_key.into(),
            api_url: DEFAULT_API.to_owned(),
            dl_base: DEFAULT_DL.to_owned(),
            quota: Mutex::new(None),
        }
    }

    /// Override the search endpoint and download host (no trailing slash).
    #[must_use]
    pub fn with_urls(mut self, api_url: impl Into<String>, dl_base: impl Into<String>) -> Self {
        self.api_url = api_url.into();
        self.dl_base = dl_base.into();
        self
    }

    /// Remove the API key from text that may be shown to users or logged (it travels in the URL).
    fn redact(&self, e: Error) -> Error {
        match e {
            Error::Http(m) if !self.api_key.is_empty() => {
                Error::Http(m.replace(&self.api_key, "***"))
            }
            other => other,
        }
    }

    fn record_quota(&self, resp: &super::HttpResponse) {
        if let Some(q) = quota_from_headers(resp) {
            *self.quota.lock().unwrap_or_else(|e| e.into_inner()) = Some(q);
        }
    }
}

impl SubtitleProvider for SubDl {
    fn name(&self) -> &'static str {
        "subdl"
    }

    fn search(&self, q: &Query) -> Result<Vec<SubtitleResult>> {
        let title = q
            .query
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or(Error::InvalidQuery(
                "SubDL needs a title query (it has no hash search)",
            ))?;
        let mut params: Vec<(&str, String)> = vec![
            ("api_key", self.api_key.clone()),
            ("film_name", title.to_owned()),
            (
                "type",
                if q.season.is_some() || q.episode.is_some() {
                    "tv"
                } else {
                    "movie"
                }
                .to_owned(),
            ),
        ];
        if let Some(s) = q.season {
            params.push(("season_number", s.to_string()));
        }
        if let Some(e) = q.episode {
            params.push(("episode_number", e.to_string()));
        }
        if let Some(y) = q.year {
            params.push(("year", y.to_string()));
        }
        if !q.languages.is_empty() {
            let langs: Vec<String> = q.languages.iter().map(|l| l.to_ascii_uppercase()).collect();
            params.push(("languages", langs.join(",")));
        }
        params.push(("subs_per_page", "30".into()));
        params.push(("releases", "1".into()));
        let resp = self
            .transport
            .execute(&HttpRequest {
                method: Method::Get,
                url: format!("{}?{}", self.api_url, query_string(&params)),
                headers: vec![
                    ("User-Agent".into(), USER_AGENT.into()),
                    ("Accept".into(), "application/json".into()),
                ],
                body: None,
            })
            .map_err(|e| self.redact(e))?;
        self.record_quota(&resp);
        check_status(&resp)?;
        parse_search(&resp.body)
    }

    fn download(&self, r: &SubtitleResult) -> Result<Vec<u8>> {
        if r.provider != "subdl" {
            return Err(Error::WrongProvider);
        }
        // Only ever fetch archive paths under the download host; never follow arbitrary URLs.
        let ok_path = r.id.starts_with("/subtitle/")
            && r.id.ends_with(".zip")
            && !r.id.contains("..")
            && r.id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.'));
        if !ok_path {
            return Err(Error::InvalidQuery("unexpected SubDL download path"));
        }
        let resp = self.transport.execute(&HttpRequest {
            method: Method::Get,
            url: format!("{}{}", self.dl_base, r.id),
            headers: vec![("User-Agent".into(), USER_AGENT.into())],
            body: None,
        })?;
        self.record_quota(&resp);
        check_status(&resp)?;
        let (_name, bytes) = extract_subtitle_from_zip(&resp.body, r.season, r.episode)?;
        Ok(bytes)
    }

    fn quota(&self) -> Option<Quota> {
        *self.quota.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn parse_search(body: &[u8]) -> Result<Vec<SubtitleResult>> {
    let v: Value = serde_json::from_slice(body).map_err(|e| Error::BadResponse(e.to_string()))?;
    if v.get("status").and_then(Value::as_bool) == Some(false) {
        let msg = json_str(&v, "error");
        // "can't find any subtitles" style answers are an empty result, not a failure.
        if msg.to_ascii_lowercase().contains("find")
            || msg.to_ascii_lowercase().contains("no subtitles")
        {
            return Ok(Vec::new());
        }
        return Err(Error::Auth(msg.to_owned()));
    }
    let subs = v
        .get("subtitles")
        .and_then(Value::as_array)
        .ok_or_else(|| Error::BadResponse("missing `subtitles`".into()))?;
    let mut out = Vec::new();
    for s in subs {
        let url = json_str(s, "url");
        if url.is_empty() {
            continue;
        }
        let release = match json_str(s, "release_name") {
            "" => json_str(s, "name"),
            r => r,
        };
        let lang = match json_str(s, "language") {
            "" => json_str(s, "lang"),
            l => l,
        };
        out.push(SubtitleResult {
            provider: "subdl".into(),
            id: url.to_owned(),
            file_name: json_str(s, "name").to_owned(),
            release: release.to_owned(),
            language: lang.to_ascii_lowercase(),
            hash_match: false,
            rating: None,
            downloads: 0,
            hearing_impaired: s.get("hi").and_then(Value::as_bool).unwrap_or(false),
            season: json_u32(s, "season").filter(|&n| n > 0),
            episode: json_u32(s, "episode").filter(|&n| n > 0),
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::super::archive::test_zip;
    use super::super::testutil::MockTransport;
    use super::*;

    const SEARCH: &str = include_str!("../../tests/fixtures/subdl_search.json");

    #[test]
    fn search_builds_request_and_parses_fixture() {
        let mock = MockTransport::new(vec![MockTransport::json(
            200,
            &[("X-RateLimit-Remaining", "250")],
            SEARCH,
        )]);
        let p = SubDl::with_transport("SECRETKEY", mock.clone());
        let q = Query {
            query: Some("The Show".into()),
            season: Some(1),
            episode: Some(2),
            languages: vec!["en".into(), "pt".into()],
            ..Default::default()
        };
        let res = p.search(&q).unwrap();
        let url = &mock.requests()[0].url;
        assert!(url.starts_with(
            "https://api.subdl.com/api/v1/subtitles?api_key=SECRETKEY&film_name=The%20Show&type=tv"
        ));
        assert!(url.contains("season_number=1&episode_number=2"));
        assert!(url.contains("languages=EN%2CPT"));
        assert_eq!(res.len(), 2, "entry without url skipped");
        assert_eq!(res[0].provider, "subdl");
        assert_eq!(res[0].id, "/subtitle/3197651-3197651.zip");
        assert_eq!(res[0].language, "en");
        assert_eq!(res[0].release, "The.Show.S01E02.1080p.WEB.h264-GRP");
        assert!(!res[0].hearing_impaired);
        assert!(res[1].hearing_impaired);
        assert_eq!((res[0].season, res[0].episode), (Some(1), Some(2)));
        assert_eq!(p.quota().unwrap().remaining, Some(250));
    }

    #[test]
    fn search_errors_and_empty() {
        let mock = MockTransport::new(vec![
            MockTransport::json(
                200,
                &[],
                r#"{"status":false,"error":"can't find any subtitles for this movie"}"#,
            ),
            MockTransport::json(200, &[], r#"{"status":false,"error":"Invalid API key"}"#),
            MockTransport::json(500, &[], "oops"),
        ]);
        let p = SubDl::with_transport("k", mock);
        let q = Query {
            query: Some("x".into()),
            ..Default::default()
        };
        assert!(p.search(&q).unwrap().is_empty());
        assert!(matches!(p.search(&q), Err(Error::Auth(_))));
        assert!(matches!(
            p.search(&q),
            Err(Error::Status { status: 500, .. })
        ));
        assert!(matches!(
            p.search(&Query::default()),
            Err(Error::InvalidQuery(_))
        ));
    }

    #[test]
    fn transport_errors_do_not_leak_key() {
        #[derive(Debug)]
        struct Failing;
        impl HttpTransport for Failing {
            fn execute(&self, req: &HttpRequest) -> Result<super::super::HttpResponse> {
                Err(Error::Http(format!("connect failed for {}", req.url)))
            }
        }
        let p = SubDl::with_transport("SECRETKEY", Arc::new(Failing));
        let e = p
            .search(&Query {
                query: Some("x".into()),
                ..Default::default()
            })
            .unwrap_err();
        assert!(!e.to_string().contains("SECRETKEY"), "{e}");
    }

    #[test]
    fn download_extracts_zip() {
        let zip = test_zip::build(&[("Show.S01E02.srt", b"BODY"), ("Show.S01E01.srt", b"WRONG")]);
        let mock = MockTransport::new(vec![MockTransport::raw(200, &[], &zip)]);
        let p = SubDl::with_transport("k", mock.clone());
        let r = SubtitleResult {
            provider: "subdl".into(),
            id: "/subtitle/1-2.zip".into(),
            season: Some(1),
            episode: Some(2),
            ..Default::default()
        };
        assert_eq!(p.download(&r).unwrap(), b"BODY");
        assert_eq!(
            mock.requests()[0].url,
            "https://dl.subdl.com/subtitle/1-2.zip"
        );
        assert!(
            !mock.requests()[0]
                .headers
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("authorization"))
        );
    }

    #[test]
    fn download_rejects_bad_paths_and_traversal_zip() {
        let mock = MockTransport::new(vec![MockTransport::raw(
            200,
            &[],
            &test_zip::build(&[("../x.srt", b"y")]),
        )]);
        let p = SubDl::with_transport("k", mock.clone());
        for bad in [
            "https://evil.example/x.zip",
            "/subtitle/../x.zip",
            "/other/1.zip",
            "/subtitle/1.zip?x=1",
            "/subtitle/1.exe",
        ] {
            let r = SubtitleResult {
                provider: "subdl".into(),
                id: bad.into(),
                ..Default::default()
            };
            assert!(
                matches!(p.download(&r), Err(Error::InvalidQuery(_))),
                "{bad}"
            );
        }
        assert!(mock.requests().is_empty());
        let r = SubtitleResult {
            provider: "subdl".into(),
            id: "/subtitle/1-1.zip".into(),
            ..Default::default()
        };
        assert!(matches!(p.download(&r), Err(Error::UnsafeArchive(_))));
        let other = SubtitleResult {
            provider: "opensubtitles".into(),
            ..Default::default()
        };
        assert!(matches!(p.download(&other), Err(Error::WrongProvider)));
    }

    #[test]
    #[ignore = "live network test; set KINORA_SUBDL_KEY"]
    fn live_search() {
        let key = std::env::var("KINORA_SUBDL_KEY").expect("KINORA_SUBDL_KEY");
        let p = SubDl::new(key);
        let q = Query {
            query: Some("breakdance".into()),
            languages: vec!["en".into()],
            ..Default::default()
        };
        println!("{} results", p.search(&q).expect("live search").len());
    }
}
