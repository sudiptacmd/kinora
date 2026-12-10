//! Keeps a host's room code published: publish after binding, refresh when the ticket changes and
//! periodically before the TTL, delete when the session ends. Everything is best effort; if the
//! service is unavailable the host still has the full ticket.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use tokio::sync::Notify;
use tokio::task::{AbortHandle, spawn_blocking};

use crate::code::{CodeClient, CodeError, Published, RoomCode};
use crate::{Result, runtime};

const RETRY_AFTER_FAILURE: Duration = Duration::from_secs(60);
const POLL_TICKET: Duration = Duration::from_secs(30);
/// Server TTL is 12 h; refresh well before.
const REFRESH_EVERY: Duration = Duration::from_secs(3 * 3600);

/// Whether the host's short room code is available.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodeStatus {
    /// No code service is configured; only the full ticket exists.
    Off,
    /// Asking the service for a code.
    Publishing,
    /// Guests can type this code.
    Ready(RoomCode),
    /// The service could not be reached; share the full ticket. Publishing is retried.
    Failed,
}

type Shared<T> = Arc<Mutex<T>>;

/// Owns the background publisher for one hosted room. Dropping it removes the code.
pub(crate) struct HostCode {
    status: Shared<CodeStatus>,
    published: Shared<Option<Published>>,
    client: Option<Arc<CodeClient>>,
    task: Option<AbortHandle>,
}

impl HostCode {
    /// `notify` is called (from the runtime) whenever the status changes.
    pub(crate) fn start(
        client: Option<Arc<CodeClient>>,
        initial_ticket: String,
        ticket_source: impl Fn() -> Result<String> + Send + 'static,
        refresh_now: Arc<Notify>,
        notify: impl Fn(CodeStatus) + Send + 'static,
    ) -> Self {
        let Some(active) = client.clone() else {
            return Self {
                status: Arc::new(Mutex::new(CodeStatus::Off)),
                published: Arc::default(),
                client,
                task: None,
            };
        };
        let status = Arc::new(Mutex::new(CodeStatus::Publishing));
        let published: Shared<Option<Published>> = Arc::default();
        let task = tokio::spawn(run(
            active,
            initial_ticket,
            ticket_source,
            refresh_now,
            Arc::clone(&status),
            Arc::clone(&published),
            notify,
        ));
        Self {
            status,
            published,
            client,
            task: Some(task.abort_handle()),
        }
    }

    pub(crate) fn status(&self) -> CodeStatus {
        self.status
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl Drop for HostCode {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
        let published = self
            .published
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let (Some(client), Some(published)) = (self.client.take(), published)
            && let Ok(runtime) = runtime::runtime()
        {
            // Fire and forget: the 5 s client timeout bounds it, and the server TTL is the backstop.
            runtime.spawn_blocking(move || {
                let _ = client.remove(&published);
            });
        }
    }
}

fn set(status: &Shared<CodeStatus>, notify: &impl Fn(CodeStatus), next: CodeStatus) {
    let mut guard = status.lock().unwrap_or_else(PoisonError::into_inner);
    if *guard != next {
        *guard = next.clone();
        drop(guard);
        notify(next);
    }
}

async fn run(
    client: Arc<CodeClient>,
    mut ticket: String,
    source: impl Fn() -> Result<String> + Send + 'static,
    refresh_now: Arc<Notify>,
    status: Shared<CodeStatus>,
    shared: Shared<Option<Published>>,
    notify: impl Fn(CodeStatus) + Send + 'static,
) {
    let mut last_push = Instant::now();
    loop {
        let current = shared
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let Some(published) = current else {
            let (c, t) = (Arc::clone(&client), ticket.clone());
            match spawn_blocking(move || c.publish(&t)).await {
                Ok(Ok(published)) => {
                    let code = published.code.clone();
                    *shared.lock().unwrap_or_else(PoisonError::into_inner) = Some(published);
                    last_push = Instant::now();
                    set(&status, &notify, CodeStatus::Ready(code));
                }
                _ => {
                    set(&status, &notify, CodeStatus::Failed);
                    tokio::time::sleep(RETRY_AFTER_FAILURE).await;
                    if let Ok(latest) = source() {
                        ticket = latest;
                    }
                }
            }
            continue;
        };
        // A ticket change (relay or network switch) pings `refresh_now` so guests that type the
        // code get the new addresses at once instead of after the next poll.
        tokio::select! {
            () = tokio::time::sleep(POLL_TICKET) => {}
            () = refresh_now.notified() => {}
        }
        let latest = source().unwrap_or_else(|_| ticket.clone());
        if latest == ticket && last_push.elapsed() < REFRESH_EVERY {
            continue;
        }
        let (c, p, t) = (Arc::clone(&client), published, latest.clone());
        match spawn_blocking(move || c.refresh(&p, &t)).await {
            Ok(Ok(_)) => {
                ticket = latest;
                last_push = Instant::now();
            }
            Ok(Err(CodeError::NotFound)) => {
                // Expired or evicted: get a new code.
                *shared.lock().unwrap_or_else(PoisonError::into_inner) = None;
                ticket = latest;
                set(&status, &notify, CodeStatus::Publishing);
            }
            // Transient: keep the code and retry on the next poll.
            _ => {}
        }
    }
}
