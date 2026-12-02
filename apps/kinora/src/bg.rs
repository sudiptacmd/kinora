//! Runs blocking work (disk IO, decoding, PNG encoding) on a short-lived thread and hands the result
//! back as a future, so it never blocks the UI thread or the async executor.

use std::future::Future;

pub fn run<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> impl Future<Output = Option<T>> {
    let (tx, rx) = async_channel::bounded(1);
    let spawned = std::thread::Builder::new()
        .name("kinora-bg".into())
        .spawn(move || {
            let _ = tx.send_blocking(work());
        });
    async move {
        spawned.ok()?;
        rx.recv().await.ok()
    }
}
