//! Room codes end to end: a host publishes to a mock rendezvous server, a guest joins by code.
//! No internet: the "server" is an in-process HTTP listener on loopback.

use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use kinora_together::{CodeStatus, Error, HostUiEvent, NetworkMode, TogetherService};

const TIMEOUT: Duration = Duration::from_secs(20);

type Rooms = Arc<Mutex<HashMap<String, String>>>;

/// A minimal in-memory copy of the Worker's API (one room per code, token ignored).
fn mock_server() -> (String, Rooms) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let rooms: Rooms = Arc::default();
    let shared = Arc::clone(&rooms);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let rooms = Arc::clone(&shared);
            std::thread::spawn(move || {
                let mut buf = vec![0u8; 64 * 1024];
                let mut len = 0;
                let text = loop {
                    let n = stream.read(&mut buf[len..]).unwrap_or(0);
                    len += n;
                    let text = String::from_utf8_lossy(&buf[..len]).into_owned();
                    if let Some((head, rest)) = text.split_once("\r\n\r\n") {
                        let want = head
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase()
                                    .strip_prefix("content-length: ")
                                    .and_then(|v| v.trim().parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        if rest.len() >= want {
                            break text;
                        }
                    }
                    if n == 0 {
                        return;
                    }
                };
                let (head, body) = text.split_once("\r\n\r\n").unwrap();
                let mut parts = head.lines().next().unwrap().split(' ');
                let (method, path) = (parts.next().unwrap(), parts.next().unwrap());
                let ticket = serde_json::from_str::<serde_json::Value>(body)
                    .ok()
                    .and_then(|v| v["ticket"].as_str().map(str::to_owned));
                let mut rooms = rooms.lock().unwrap();
                let (status, reply) = match method {
                    "POST" => {
                        rooms.insert("A1B2C3D4".into(), ticket.unwrap());
                        (201, r#"{"code":"A1B2C3D4","token":"tokentokentokentoken","expires_at":4102444800}"#.to_owned())
                    }
                    "GET" => match rooms.get(path.rsplit('/').next().unwrap()) {
                        Some(ticket) => (200, format!(r#"{{"ticket":"{ticket}"}}"#)),
                        None => (404, r#"{"error":"not found"}"#.into()),
                    },
                    "PUT" => {
                        rooms.insert(path.rsplit('/').next().unwrap().into(), ticket.unwrap());
                        (200, r#"{"expires_at":4102444800}"#.into())
                    }
                    "DELETE" => {
                        rooms.remove(path.rsplit('/').next().unwrap());
                        (204, String::new())
                    }
                    _ => (405, String::new()),
                };
                drop(rooms);
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
                    reply.len()
                );
            });
        }
    });
    (url, rooms)
}

struct TestFile(PathBuf);

impl TestFile {
    fn new() -> Self {
        let path =
            std::env::temp_dir().join(format!("kinora-room-code-{}.bin", std::process::id()));
        fs::write(&path, vec![7u8; 256 * 1024]).unwrap();
        Self(path)
    }
}

impl Drop for TestFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn wait_for<T>(mut probe: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(value) = probe() {
            return value;
        }
        assert!(start.elapsed() < TIMEOUT, "timed out");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn loopback() -> TogetherService {
    TogetherService::with_network(NetworkMode::Loopback)
}

#[test]
fn guest_joins_by_code_and_the_code_is_removed_when_the_room_ends() {
    let (url, rooms) = mock_server();
    let file = TestFile::new();
    let host = loopback()
        .with_code_server(&url)
        .host(&file.0, 1_000_000)
        .unwrap();

    let code = wait_for(|| match host.code_status() {
        CodeStatus::Ready(code) => Some(code),
        _ => None,
    });
    assert_eq!(code.to_string(), "A1B2-C3D4");
    assert_eq!(rooms.lock().unwrap()["A1B2C3D4"], host.ticket());
    // The UI is told about the change.
    assert!(std::iter::from_fn(|| host.try_recv()).any(|e| matches!(e, HostUiEvent::Code(_))));

    // Lowercase, dashed, with spaces: all resolve to the same room.
    let guest_service = loopback().with_code_server(&url);
    assert!(TogetherService::validate_ticket(" a1b2-c3d4 ").is_ok());
    let pending = guest_service.join_async(" a1b2-c3d4 ", None).unwrap();
    let request = wait_for(|| match host.try_recv() {
        Some(HostUiEvent::JoinRequest { peer, .. }) => Some(peer),
        _ => None,
    });
    assert!(host.approve(request), "the host still approves each join");
    let guest = pending.wait().unwrap();
    assert_eq!(guest.file_meta().name, host.file_meta().name);
    guest.leave().unwrap();

    drop(host);
    wait_for(|| rooms.lock().unwrap().is_empty().then_some(()));
}

#[test]
fn unreachable_code_server_leaves_the_full_ticket_working() {
    // A port nothing listens on.
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let url = format!("http://127.0.0.1:{port}");
    let file = TestFile::new();
    let host = loopback()
        .with_code_server(&url)
        .host(&file.0, 1_000_000)
        .unwrap();
    wait_for(|| (host.code_status() == CodeStatus::Failed).then_some(()));
    assert!(TogetherService::validate_ticket(host.ticket()).is_ok());

    // Resolving fails with a clean error well inside the timeout.
    let started = Instant::now();
    let error = loopback()
        .with_code_server(&url)
        .join("A1B2-C3D4", None)
        .unwrap_err();
    assert!(matches!(error, Error::Code(_)), "{error:?}");
    assert!(started.elapsed() < Duration::from_secs(6));
}

#[test]
fn codes_without_a_configured_server_fail_but_validate() {
    assert!(TogetherService::validate_ticket("A1B2C3D4").is_ok());
    assert!(TogetherService::validate_ticket("A1B2C3D").is_err());
    let service = loopback();
    assert!(!service.codes_enabled());
    assert!(matches!(
        service.join("A1B2C3D4", None),
        Err(Error::Code(_))
    ));
    // The placeholder URL is treated as "not deployed".
    assert!(
        !loopback()
            .with_code_server(kinora_together::DEFAULT_CODE_SERVER)
            .codes_enabled()
    );
}

#[test]
fn a_server_returning_a_junk_ticket_is_rejected_before_connecting() {
    let (url, rooms) = mock_server();
    rooms
        .lock()
        .unwrap()
        .insert("DEADBEEF".into(), "kinora1-not valid!".into());
    let error = loopback()
        .with_code_server(&url)
        .join("deadbeef", None)
        .unwrap_err();
    assert!(matches!(error, Error::InvalidTicket), "{error:?}");
}
