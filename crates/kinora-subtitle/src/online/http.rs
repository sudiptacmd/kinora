//! Minimal blocking HTTP abstraction.

use super::USER_AGENT;
use crate::error::{Error, Result};
use std::time::Duration;

/// Maximum accepted response body (5 MiB).
pub const MAX_RESPONSE_BYTES: usize = 5 * 1024 * 1024;
/// Global per-request timeout.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// HTTP method.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    /// GET.
    Get,
    /// POST (body is sent as given; callers set `Content-Type`).
    Post,
}

/// A request to execute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpRequest {
    /// Method.
    pub method: Method,
    /// Absolute `https://` URL.
    pub url: String,
    /// Header name/value pairs.
    pub headers: Vec<(String, String)>,
    /// Optional body.
    pub body: Option<Vec<u8>>,
}

/// A response with the body fully read (capped at [`MAX_RESPONSE_BYTES`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResponse {
    /// Status code (non-2xx is *not* an error at this layer).
    pub status: u16,
    /// Header name/value pairs.
    pub headers: Vec<(String, String)>,
    /// Body bytes.
    pub body: Vec<u8>,
}

impl HttpResponse {
    /// Case-insensitive header lookup.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// Executes HTTP requests. Implement this to stub the network in tests.
pub trait HttpTransport: Send + Sync + std::fmt::Debug {
    /// Perform the request. Must enforce timeouts and the body size cap.
    fn execute(&self, req: &HttpRequest) -> Result<HttpResponse>;
}

/// Default transport: blocking `ureq` with rustls, HTTPS only, 10 s timeout, 5 MiB body cap.
#[derive(Debug, Clone)]
pub struct UreqTransport {
    agent: ureq::Agent,
}

impl Default for UreqTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl UreqTransport {
    /// Create the transport.
    pub fn new() -> Self {
        let config = ureq::Agent::config_builder()
            .timeout_global(Some(REQUEST_TIMEOUT))
            .http_status_as_error(false)
            .https_only(true)
            .user_agent(USER_AGENT)
            .build();
        Self {
            agent: config.into(),
        }
    }
}

impl HttpTransport for UreqTransport {
    fn execute(&self, req: &HttpRequest) -> Result<HttpResponse> {
        let map = |e: ureq::Error| match e {
            ureq::Error::BodyExceedsLimit(_) => Error::ResponseTooLarge {
                max: MAX_RESPONSE_BYTES,
            },
            other => Error::Http(other.to_string()),
        };
        let mut resp = match req.method {
            Method::Get => {
                let mut b = self.agent.get(&req.url);
                for (k, v) in &req.headers {
                    b = b.header(k, v);
                }
                b.call().map_err(map)?
            }
            Method::Post => {
                let mut b = self.agent.post(&req.url);
                for (k, v) in &req.headers {
                    b = b.header(k, v);
                }
                b.send(req.body.as_deref().unwrap_or(&[])).map_err(map)?
            }
        };
        let status = resp.status().as_u16();
        let headers = resp
            .headers()
            .iter()
            .filter_map(|(k, v)| Some((k.as_str().to_owned(), v.to_str().ok()?.to_owned())))
            .collect();
        let body = resp
            .body_mut()
            .with_config()
            .limit(MAX_RESPONSE_BYTES as u64)
            .read_to_vec()
            .map_err(map)?;
        Ok(HttpResponse {
            status,
            headers,
            body,
        })
    }
}
