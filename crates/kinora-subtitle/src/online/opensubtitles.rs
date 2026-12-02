//! OpenSubtitles REST API v1 (`api.opensubtitles.com`).

use super::{
    HttpRequest, HttpResponse, HttpTransport, Method, Query, Quota, SubtitleProvider,
    SubtitleResult, USER_AGENT, UreqTransport, check_status, json_str, json_u32, query_string,
    quota_from_headers,
};
use crate::error::{Error, Result};
use serde_json::Value;
use std::sync::{Arc, Mutex};

const DEFAULT_BASE: &str = "https://api.opensubtitles.com/api/v1";

/// OpenSubtitles provider. The API key is supplied by the caller; an optional user login
/// ([`OpenSubtitles::login`]) raises the download quota.
#[derive(Debug)]
pub struct OpenSubtitles {
    transport: Arc<dyn HttpTransport>,
    api_key: String,
    base: String,
    token: Mutex<Option<String>>,
    quota: Mutex<Option<Quota>>,
}

impl OpenSubtitles {
    /// Create a provider with the default HTTPS transport.
    pub fn new(api_key: impl Into<String>) -> Self {
        Self::with_transport(api_key, Arc::new(UreqTransport::new()))
    }

    /// Create a provider with a custom transport (tests, proxies).
    pub fn with_transport(api_key: impl Into<String>, transport: Arc<dyn HttpTransport>) -> Self {
        Self {
            transport,
            api_key: api_key.into(),
            base: DEFAULT_BASE.to_owned(),
            token: Mutex::new(None),
            quota: Mutex::new(None),
        }
    }

    /// Override the API base URL (no trailing slash).
    #[must_use]
    pub fn with_base_url(mut self, base: impl Into<String>) -> Self {
        self.base = base.into();
        self
    }

    /// Log in with an OpenSubtitles account to obtain a bearer token (higher quota). The
    /// password is only sent to the API's `/login` endpoint and is not stored.
    pub fn login(&self, username: &str, password: &str) -> Result<()> {
        let body = serde_json::json!({ "username": username, "password": password });
        let resp = self.send(Method::Post, "/login", Some(body.to_string().into_bytes()))?;
        check_status(&resp)?;
        let v: Value =
            serde_json::from_slice(&resp.body).map_err(|e| Error::BadResponse(e.to_string()))?;
        let token = json_str(&v, "token");
        if token.is_empty() {
            return Err(Error::Auth("login response had no token".into()));
        }
        *self.token.lock().unwrap_or_else(|e| e.into_inner()) = Some(token.to_owned());
        Ok(())
    }

    fn send(
        &self,
        method: Method,
        path_and_query: &str,
        body: Option<Vec<u8>>,
    ) -> Result<HttpResponse> {
        let mut headers = vec![
            ("Api-Key".to_owned(), self.api_key.clone()),
            ("User-Agent".to_owned(), USER_AGENT.to_owned()),
            ("Accept".to_owned(), "application/json".to_owned()),
        ];
        if body.is_some() {
            headers.push(("Content-Type".to_owned(), "application/json".to_owned()));
        }
        if let Some(t) = self
            .token
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            headers.push(("Authorization".to_owned(), format!("Bearer {t}")));
        }
        let resp = self.transport.execute(&HttpRequest {
            method,
            url: format!("{}{path_and_query}", self.base),
            headers,
            body,
        })?;
        if let Some(q) = quota_from_headers(&resp) {
            self.merge_quota(q);
        }
        Ok(resp)
    }

    fn merge_quota(&self, q: Quota) {
        let mut cur = self.quota.lock().unwrap_or_else(|e| e.into_inner());
        let old = cur.unwrap_or_default();
        *cur = Some(Quota {
            remaining: q.remaining.or(old.remaining),
            limit: q.limit.or(old.limit),
            reset_secs: q.reset_secs.or(old.reset_secs),
        });
    }
}

impl SubtitleProvider for OpenSubtitles {
    fn name(&self) -> &'static str {
        "opensubtitles"
    }

    fn search(&self, q: &Query) -> Result<Vec<SubtitleResult>> {
        let text = q.query.as_deref().map(str::trim).filter(|s| !s.is_empty());
        if q.moviehash.is_none() && text.is_none() {
            return Err(Error::InvalidQuery("need a moviehash or a title query"));
        }
        // The API wants parameters alphabetically ordered and lower-case.
        let mut params: Vec<(&str, String)> = Vec::new();
        if let Some(e) = q.episode {
            params.push(("episode_number", e.to_string()));
        }
        if !q.languages.is_empty() {
            let langs: Vec<String> = q.languages.iter().map(|l| l.to_ascii_lowercase()).collect();
            params.push(("languages", langs.join(",")));
        }
        if let Some(h) = &q.moviehash {
            params.push(("moviehash", h.to_ascii_lowercase()));
        }
        if let Some(t) = text {
            params.push(("query", t.to_lowercase()));
        }
        if let Some(s) = q.season {
            params.push(("season_number", s.to_string()));
        }
        if let Some(y) = q.year {
            params.push(("year", y.to_string()));
        }
        let resp = self.send(
            Method::Get,
            &format!("/subtitles?{}", query_string(&params)),
            None,
        )?;
        check_status(&resp)?;
        parse_search(&resp.body)
    }

    fn download(&self, r: &SubtitleResult) -> Result<Vec<u8>> {
        if r.provider != "opensubtitles" {
            return Err(Error::WrongProvider);
        }
        let file_id: u64 =
            r.id.parse()
                .map_err(|_| Error::InvalidQuery("result id is not a file id"))?;
        let body = serde_json::json!({ "file_id": file_id, "sub_format": "srt" });
        let resp = self.send(
            Method::Post,
            "/download",
            Some(body.to_string().into_bytes()),
        )?;
        check_status(&resp)?;
        let v: Value =
            serde_json::from_slice(&resp.body).map_err(|e| Error::BadResponse(e.to_string()))?;
        if let Some(rem) = json_u32(&v, "remaining") {
            self.merge_quota(Quota {
                remaining: Some(rem),
                limit: None,
                reset_secs: None,
            });
        }
        let link = json_str(&v, "link");
        if !link.starts_with("https://") {
            return Err(Error::BadResponse(
                "download response has no https link".into(),
            ));
        }
        // The file link is a plain pre-signed URL: no API key or token is sent to it.
        let file = self.transport.execute(&HttpRequest {
            method: Method::Get,
            url: link.to_owned(),
            headers: vec![("User-Agent".to_owned(), USER_AGENT.to_owned())],
            body: None,
        })?;
        check_status(&file)?;
        if file.body.is_empty() {
            return Err(Error::BadResponse("empty subtitle download".into()));
        }
        Ok(file.body)
    }

    fn quota(&self) -> Option<Quota> {
        *self.quota.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn parse_search(body: &[u8]) -> Result<Vec<SubtitleResult>> {
    let v: Value = serde_json::from_slice(body).map_err(|e| Error::BadResponse(e.to_string()))?;
    let data = v
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| Error::BadResponse("missing `data`".into()))?;
    let mut out = Vec::new();
    for item in data {
        let Some(attr) = item.get("attributes") else {
            continue;
        };
        let Some(file) = attr
            .get("files")
            .and_then(Value::as_array)
            .and_then(|f| f.first())
        else {
            continue;
        };
        let Some(file_id) = file.get("file_id").and_then(Value::as_u64) else {
            continue;
        };
        let details = attr.get("feature_details");
        let release = json_str(attr, "release");
        let file_name = match json_str(file, "file_name") {
            "" => release,
            n => n,
        };
        out.push(SubtitleResult {
            provider: "opensubtitles".into(),
            id: file_id.to_string(),
            file_name: file_name.to_owned(),
            release: release.to_owned(),
            language: json_str(attr, "language").to_ascii_lowercase(),
            hash_match: attr
                .get("moviehash_match")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            rating: attr
                .get("ratings")
                .and_then(Value::as_f64)
                .map(|r| r as f32),
            downloads: attr
                .get("download_count")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            hearing_impaired: attr
                .get("hearing_impaired")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            season: details
                .and_then(|d| json_u32(d, "season_number"))
                .filter(|&n| n > 0),
            episode: details
                .and_then(|d| json_u32(d, "episode_number"))
                .filter(|&n| n > 0),
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::super::testutil::MockTransport;
    use super::*;

    const SEARCH: &str = include_str!("../../tests/fixtures/opensubtitles_search.json");
    const DOWNLOAD: &str = include_str!("../../tests/fixtures/opensubtitles_download.json");

    fn provider(mock: &Arc<MockTransport>) -> OpenSubtitles {
        OpenSubtitles::with_transport("KEY123", mock.clone())
    }

    #[test]
    fn search_builds_request_and_parses_fixture() {
        let mock = MockTransport::new(vec![MockTransport::json(
            200,
            &[("X-RateLimit-Remaining", "39"), ("RateLimit-Limit", "40")],
            SEARCH,
        )]);
        let p = provider(&mock);
        let q = Query {
            moviehash: Some("8E245D9679D31E12".into()),
            query: Some("Break Dance".into()),
            year: Some(2000),
            season: Some(1),
            episode: Some(2),
            languages: vec!["EN".into(), "fr".into()],
        };
        let res = p.search(&q).unwrap();

        let req = &mock.requests()[0];
        assert_eq!(
            req.url,
            "https://api.opensubtitles.com/api/v1/subtitles?episode_number=2&languages=en%2Cfr&moviehash=8e245d9679d31e12&query=break%20dance&season_number=1&year=2000"
        );
        let hdr = |n: &str| {
            req.headers
                .iter()
                .find(|(k, _)| k == n)
                .map(|(_, v)| v.as_str())
        };
        assert_eq!(hdr("Api-Key"), Some("KEY123"));
        assert_eq!(hdr("User-Agent"), Some("Kinora v0.1"));
        assert_eq!(req.method, Method::Get);

        assert_eq!(res.len(), 2, "entry without files is skipped");
        assert_eq!(res[0].provider, "opensubtitles");
        assert_eq!(res[0].id, "1234567");
        assert_eq!(res[0].language, "en");
        assert!(res[0].hash_match);
        assert_eq!(res[0].downloads, 4321);
        assert_eq!(res[0].rating, Some(8.5));
        assert_eq!(res[0].release, "Breakdance.2000.720p.BluRay.x264-GRP");
        assert_eq!(res[0].file_name, "Breakdance.2000.720p.BluRay.x264-GRP.srt");
        assert_eq!((res[0].season, res[0].episode), (None, None));
        assert!(!res[1].hash_match);
        assert!(res[1].hearing_impaired);
        assert_eq!((res[1].season, res[1].episode), (Some(1), Some(2)));

        assert_eq!(
            p.quota(),
            Some(Quota {
                remaining: Some(39),
                limit: Some(40),
                reset_secs: None
            })
        );
    }

    #[test]
    fn search_requires_hash_or_query() {
        let mock = MockTransport::new(vec![]);
        assert!(matches!(
            provider(&mock).search(&Query::default()),
            Err(Error::InvalidQuery(_))
        ));
        assert!(mock.requests().is_empty());
    }

    #[test]
    fn search_errors() {
        let mock = MockTransport::new(vec![
            MockTransport::json(401, &[], r#"{"message":"Invalid API key"}"#),
            MockTransport::json(429, &[("Retry-After", "3")], "{}"),
            MockTransport::json(200, &[], "not json"),
            MockTransport::json(200, &[], r#"{"nodata":1}"#),
        ]);
        let p = provider(&mock);
        let q = Query {
            query: Some("x".into()),
            ..Default::default()
        };
        assert!(matches!(p.search(&q), Err(Error::Auth(m)) if m == "Invalid API key"));
        assert!(matches!(
            p.search(&q),
            Err(Error::RateLimited {
                retry_after_secs: Some(3)
            })
        ));
        assert!(matches!(p.search(&q), Err(Error::BadResponse(_))));
        assert!(matches!(p.search(&q), Err(Error::BadResponse(_))));
    }

    #[test]
    fn download_two_step_with_token() {
        let mock = MockTransport::new(vec![
            MockTransport::json(200, &[], r#"{"token":"TOK","status":200}"#),
            MockTransport::json(200, &[], DOWNLOAD),
            MockTransport::raw(200, &[], b"1\n00:00:01,000 --> 00:00:02,000\nhi\n"),
        ]);
        let p = provider(&mock);
        p.login("user", "pw").unwrap();
        let r = SubtitleResult {
            provider: "opensubtitles".into(),
            id: "1234567".into(),
            ..Default::default()
        };
        let bytes = p.download(&r).unwrap();
        assert!(bytes.starts_with(b"1\n00:00:01"));

        let reqs = mock.requests();
        assert_eq!(reqs[1].url, "https://api.opensubtitles.com/api/v1/download");
        assert_eq!(reqs[1].method, Method::Post);
        let body: Value = serde_json::from_slice(reqs[1].body.as_ref().unwrap()).unwrap();
        assert_eq!(body["file_id"], 1_234_567);
        assert!(
            reqs[1]
                .headers
                .iter()
                .any(|(k, v)| k == "Authorization" && v == "Bearer TOK")
        );
        // The pre-signed link must not receive credentials.
        assert_eq!(reqs[2].url, "https://dl.opensubtitles.com/file/abc.srt");
        assert!(
            !reqs[2]
                .headers
                .iter()
                .any(|(k, _)| k == "Api-Key" || k == "Authorization")
        );
        assert_eq!(p.quota().unwrap().remaining, Some(98));
    }

    #[test]
    fn download_failures() {
        let mock = MockTransport::new(vec![
            MockTransport::json(
                406,
                &[],
                r#"{"message":"You have downloaded your allowed 20 subtitles"}"#,
            ),
            MockTransport::json(200, &[], r#"{"link":"http://insecure/x"}"#),
        ]);
        let p = provider(&mock);
        let r = SubtitleResult {
            provider: "opensubtitles".into(),
            id: "1".into(),
            ..Default::default()
        };
        assert!(matches!(p.download(&r), Err(Error::QuotaExceeded(_))));
        assert!(matches!(p.download(&r), Err(Error::BadResponse(_))));
        let other = SubtitleResult {
            provider: "subdl".into(),
            ..Default::default()
        };
        assert!(matches!(p.download(&other), Err(Error::WrongProvider)));
        let bad_id = SubtitleResult {
            provider: "opensubtitles".into(),
            id: "abc".into(),
            ..Default::default()
        };
        assert!(matches!(p.download(&bad_id), Err(Error::InvalidQuery(_))));
    }

    #[test]
    #[ignore = "live network test; set KINORA_OPENSUBTITLES_KEY"]
    fn live_search() {
        let key = std::env::var("KINORA_OPENSUBTITLES_KEY").expect("KINORA_OPENSUBTITLES_KEY");
        let p = OpenSubtitles::new(key);
        let q = Query {
            moviehash: Some("8e245d9679d31e12".into()),
            query: Some("breakdance".into()),
            languages: vec!["en".into()],
            ..Default::default()
        };
        let res = p.search(&q).expect("live search");
        println!("{} results, quota {:?}", res.len(), p.quota());
    }
}
