//! Listener accept loops that survive transient accept failures.

use std::future::Future;
use std::io;
use std::time::Duration;

/// Accept the next peer, backing off after a failed accept instead of
/// stopping the listener.
pub async fn accept_resilient<T, F, Attempt>(
    mut accept: F,
    retry_at: &mut tokio::time::Instant,
) -> T
where
    F: FnMut() -> Attempt,
    Attempt: Future<Output = io::Result<T>>,
{
    loop {
        if *retry_at > tokio::time::Instant::now() {
            tokio::time::sleep_until(*retry_at).await;
        }
        match accept().await {
            Ok(peer) => return peer,
            Err(error) => {
                *retry_at = tokio::time::Instant::now() + accept_backoff(&error);
                tracing::warn!(kind = ?error.kind(), "listener accept failed");
            }
        }
    }
}

fn accept_backoff(error: &io::Error) -> Duration {
    match error.raw_os_error() {
        Some(libc::ECONNABORTED | libc::EINTR) => Duration::from_millis(10),
        _ => Duration::from_millis(100),
    }
}
