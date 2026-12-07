//! Short room codes: an 8-hex-digit code looked up on a small rendezvous service
//! (`services/rendezvous`) that maps it to the host's full ticket.
//!
//! The code is a typing convenience, not a secret: the host still approves every guest, and the
//! ticket from the service is validated like any pasted ticket. The service is optional; when it
//! is unconfigured or unreachable the host simply shows the full ticket.

use std::fmt;
use std::io::Read;
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// Where released builds look up codes until the owner deploys the Worker. The `.invalid` TLD
/// is reserved, so [`CodeClient::new`] treats it as "not deployed" and never touches the network.
pub const DEFAULT_CODE_SERVER: &str = "https://kinora-rendezvous.sudiptadevelopermain.workers.dev";

const TIMEOUT: Duration = Duration::from_secs(5);
const MAX_RESPONSE: u64 = 16 * 1024;

/// An 8-digit hex room code, stored as 8 uppercase hex characters.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct RoomCode(String);

impl RoomCode {
    /// Parse `abcd1234`, `ABCD-1234` or `abcd 1234` (case, hyphens and whitespace are ignored).
    pub fn parse(input: &str) -> Option<Self> {
        let compact: String = input
            .chars()
            .filter(|c| !c.is_whitespace() && *c != '-')
            .map(|c| c.to_ascii_uppercase())
            .collect();
        (compact.len() == 8 && compact.bytes().all(|b| b.is_ascii_hexdigit()))
            .then_some(Self(compact))
    }

    /// The code without separators, e.g. `ABCD1234`.
    pub fn compact(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for RoomCode {
    /// The display form, `ABCD-1234`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}-{}", &self.0[..4], &self.0[4..])
    }
}

impl fmt::Debug for RoomCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "RoomCode({self})")
    }
}

/// True if `input` is a room code rather than a `kinora1-...` ticket.
pub fn looks_like_code(input: &str) -> bool {
    RoomCode::parse(input).is_some()
}

/// Why a rendezvous request failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CodeError {
    /// No such room (never existed, ended or expired).
    #[error("room code not found")]
    NotFound,
    /// The service refused or throttled the request.
    #[error("room code service refused the request ({0})")]
    Refused(u16),
    /// The service could not be reached or answered nonsense.
    #[error("room code service unavailable: {0}")]
    Unavailable(String),
}

/// A published room: the code to share and the secret that authorizes refreshing it.
#[derive(Clone)]
pub struct Published {
    /// The code to give to guests.
    pub code: RoomCode,
    token: String,
    /// Unix seconds when the code expires unless refreshed.
    pub expires_at: u64,
}

impl fmt::Debug for Published {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Published")
            .field("code", &self.code)
            .finish_non_exhaustive()
    }
}

#[derive(Serialize)]
struct TicketBody<'a> {
    ticket: &'a str,
}

#[derive(Deserialize)]
struct Created {
    code: String,
    token: String,
    expires_at: u64,
}

#[derive(Deserialize)]
struct Resolved {
    ticket: String,
}

/// A blocking client for the rendezvous service. Call from `spawn_blocking` or a worker thread.
#[derive(Clone)]
pub struct CodeClient {
    base: String,
    agent: ureq::Agent,
    not_found_retries: u32,
    retry_delay: Duration,
}

impl fmt::Debug for CodeClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CodeClient")
            .field("base", &self.base)
            .finish_non_exhaustive()
    }
}

impl CodeClient {
    /// A client for `base_url`, or `None` when codes are switched off: an empty URL, a URL that is
    /// not `https://` (plain `http://` is allowed for loopback only), or the reserved `.invalid`
    /// placeholder.
    pub fn new(base_url: &str) -> Option<Self> {
        let base = base_url.trim().trim_end_matches('/');
        let (secure, rest) = if let Some(rest) = base.strip_prefix("https://") {
            (true, rest)
        } else {
            (false, base.strip_prefix("http://")?)
        };
        let host = rest.split(['/', ':']).next().unwrap_or_default();
        if host.is_empty() || host == "invalid" || host.ends_with(".invalid") {
            return None;
        }
        let loopback = matches!(host, "localhost" | "127.0.0.1" | "[::1]");
        if !secure && !loopback {
            return None;
        }
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(TIMEOUT))
            .http_status_as_error(false)
            .https_only(!loopback)
            .max_redirects(0)
            .user_agent("kinora-together")
            .build()
            .into();
        Some(Self {
            base: base.to_owned(),
            agent,
            not_found_retries: 2,
            retry_delay: Duration::from_millis(1200),
        })
    }

    /// Tune how often [`Self::resolve`] re-asks after a 404 (KV is eventually consistent).
    pub fn with_not_found_retries(mut self, retries: u32, delay: Duration) -> Self {
        self.not_found_retries = retries;
        self.retry_delay = delay;
        self
    }

    /// Publish `ticket` and receive a fresh code.
    pub fn publish(&self, ticket: &str) -> Result<Published, CodeError> {
        let body = body_for(ticket)?;
        let response = self
            .agent
            .post(&format!("{}/v1/rooms", self.base))
            .header("content-type", "application/json")
            .send(&body)
            .map_err(unavailable)?;
        let (status, bytes) = read(response)?;
        match status {
            201 | 200 => {
                let created: Created = serde_json::from_slice(&bytes).map_err(bad_body)?;
                let code = RoomCode::parse(&created.code)
                    .ok_or_else(|| CodeError::Unavailable("service returned a bad code".into()))?;
                Ok(Published {
                    code,
                    token: created.token,
                    expires_at: created.expires_at,
                })
            }
            other => Err(refused(other)),
        }
    }

    /// Replace the ticket behind `published` and extend its lifetime. Returns
    /// [`CodeError::NotFound`] if the code already expired; publish again then.
    pub fn refresh(&self, published: &Published, ticket: &str) -> Result<u64, CodeError> {
        let body = body_for(ticket)?;
        let response = self
            .agent
            .put(&self.room_url(&published.code))
            .header("content-type", "application/json")
            .header("authorization", &format!("Bearer {}", published.token))
            .send(&body)
            .map_err(unavailable)?;
        let (status, bytes) = read(response)?;
        match status {
            200 => {
                #[derive(Deserialize)]
                struct Refreshed {
                    expires_at: u64,
                }
                Ok(serde_json::from_slice::<Refreshed>(&bytes)
                    .map_err(bad_body)?
                    .expires_at)
            }
            other => Err(refused(other)),
        }
    }

    /// Remove the room (best effort when a session ends).
    pub fn remove(&self, published: &Published) -> Result<(), CodeError> {
        let response = self
            .agent
            .delete(&self.room_url(&published.code))
            .header("authorization", &format!("Bearer {}", published.token))
            .call()
            .map_err(unavailable)?;
        match read(response)?.0 {
            200 | 204 | 404 => Ok(()),
            other => Err(refused(other)),
        }
    }

    /// Look up the ticket for `code`. The result is untrusted: callers must still parse it.
    pub fn resolve(&self, code: &RoomCode) -> Result<String, CodeError> {
        let mut attempt = 0;
        loop {
            let response = self
                .agent
                .get(&self.room_url(code))
                .call()
                .map_err(unavailable)?;
            let (status, bytes) = read(response)?;
            match status {
                200 => {
                    return Ok(serde_json::from_slice::<Resolved>(&bytes)
                        .map_err(bad_body)?
                        .ticket);
                }
                404 if attempt < self.not_found_retries => {
                    attempt += 1;
                    std::thread::sleep(self.retry_delay);
                }
                other => return Err(refused(other)),
            }
        }
    }

    fn room_url(&self, code: &RoomCode) -> String {
        format!("{}/v1/rooms/{}", self.base, code.compact())
    }
}

fn body_for(ticket: &str) -> Result<String, CodeError> {
    serde_json::to_string(&TicketBody { ticket }).map_err(bad_body)
}

fn read(mut response: ureq::http::Response<ureq::Body>) -> Result<(u16, Vec<u8>), CodeError> {
    let status = response.status().as_u16();
    let mut bytes = Vec::new();
    response
        .body_mut()
        .as_reader()
        .take(MAX_RESPONSE)
        .read_to_end(&mut bytes)
        .map_err(|e| CodeError::Unavailable(e.to_string()))?;
    Ok((status, bytes))
}

fn refused(status: u16) -> CodeError {
    if status == 404 {
        CodeError::NotFound
    } else {
        CodeError::Refused(status)
    }
}

fn unavailable(error: ureq::Error) -> CodeError {
    CodeError::Unavailable(error.to_string())
}

fn bad_body(error: impl fmt::Display) -> CodeError {
    CodeError::Unavailable(format!("unexpected response: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    #[test]
    fn parses_every_spelling() {
        for text in ["abcd1234", "ABCD-1234", " ab cd 12-34 ", "AbCd1234"] {
            let code = RoomCode::parse(text).unwrap();
            assert_eq!(code.compact(), "ABCD1234");
            assert_eq!(code.to_string(), "ABCD-1234");
        }
        for text in [
            "",
            "abcd123",
            "abcd12345",
            "ghij1234",
            "kinora1-abc",
            "abcd--12_4",
        ] {
            assert!(RoomCode::parse(text).is_none(), "{text}");
        }
        assert!(looks_like_code("0000-ffff"));
        assert!(!looks_like_code("kinora1-abcdefgh"));
    }

    #[test]
    fn client_is_off_without_a_real_https_server() {
        assert!(CodeClient::new("").is_none());
        assert!(CodeClient::new("https://rendezvous.kinora.invalid").is_none());
        assert!(CodeClient::new(DEFAULT_CODE_SERVER).is_some());
        assert!(CodeClient::new("http://example.org").is_none());
        assert!(CodeClient::new("ftp://example.org").is_none());
        assert!(CodeClient::new("https://rendezvous.example.org/").is_some());
        assert!(CodeClient::new("http://127.0.0.1:8787").is_some());
    }

    /// Serve canned responses; records each request's head and body.
    fn serve(responses: Vec<(u16, &'static str)>) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        std::thread::spawn(move || {
            for (status, body) in responses {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                let mut buf = vec![0u8; 16 * 1024];
                let mut len = 0;
                loop {
                    let n = stream.read(&mut buf[len..]).unwrap_or(0);
                    len += n;
                    let text = String::from_utf8_lossy(&buf[..len]).into_owned();
                    let complete = text.split_once("\r\n\r\n").is_some_and(|(head, rest)| {
                        let want = head
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase()
                                    .strip_prefix("content-length: ")
                                    .map(|v| v.trim().parse::<usize>().unwrap())
                            })
                            .unwrap_or(0);
                        rest.len() >= want
                    });
                    if n == 0 || complete {
                        log.lock().unwrap().push(text);
                        break;
                    }
                }
                let reply = format!(
                    "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(reply.as_bytes());
            }
        });
        (url, seen)
    }

    #[test]
    fn publish_refresh_remove_and_resolve_round_trip() {
        let (url, seen) = serve(vec![
            (
                201,
                r#"{"code":"ABCD1234","token":"tok_secret_value_123","expires_at":99}"#,
            ),
            (200, r#"{"ticket":"kinora1-abc"}"#),
            (200, r#"{"expires_at":100}"#),
            (204, ""),
        ]);
        let client = CodeClient::new(&url).unwrap();
        let published = client.publish("kinora1-abc").unwrap();
        assert_eq!(published.code.to_string(), "ABCD-1234");
        assert!(!format!("{published:?}").contains("tok_secret"));
        assert_eq!(client.resolve(&published.code).unwrap(), "kinora1-abc");
        assert_eq!(client.refresh(&published, "kinora1-def").unwrap(), 100);
        client.remove(&published).unwrap();
        let log = seen.lock().unwrap();
        assert!(log[0].starts_with("POST /v1/rooms "));
        assert!(log[0].ends_with(r#"{"ticket":"kinora1-abc"}"#));
        assert!(log[1].starts_with("GET /v1/rooms/ABCD1234 "));
        assert!(log[2].starts_with("PUT /v1/rooms/ABCD1234 "));
        assert!(
            log[2]
                .to_ascii_lowercase()
                .contains("authorization: bearer tok_secret_value_123")
        );
        assert!(log[3].starts_with("DELETE /v1/rooms/ABCD1234 "));
    }

    #[test]
    fn unknown_code_is_not_found_after_retries() {
        let (url, seen) = serve(vec![(404, r#"{"error":"not found"}"#); 3]);
        let client = CodeClient::new(&url)
            .unwrap()
            .with_not_found_retries(2, Duration::from_millis(5));
        let code = RoomCode::parse("00000000").unwrap();
        assert_eq!(client.resolve(&code), Err(CodeError::NotFound));
        assert_eq!(seen.lock().unwrap().len(), 3);
    }

    #[test]
    fn throttling_and_garbage_are_errors_not_panics() {
        let (url, _) = serve(vec![(429, "{}"), (200, "not json")]);
        let client = CodeClient::new(&url).unwrap();
        let code = RoomCode::parse("00000000").unwrap();
        assert_eq!(client.resolve(&code), Err(CodeError::Refused(429)));
        assert!(matches!(
            client.resolve(&code),
            Err(CodeError::Unavailable(_))
        ));
    }

    #[test]
    fn unreachable_server_fails_fast() {
        // Bind then drop to get a port nothing listens on.
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let client = CodeClient::new(&format!("http://127.0.0.1:{port}")).unwrap();
        let started = std::time::Instant::now();
        assert!(matches!(
            client.publish("kinora1-abc"),
            Err(CodeError::Unavailable(_))
        ));
        assert!(started.elapsed() < Duration::from_secs(6));
    }
}
