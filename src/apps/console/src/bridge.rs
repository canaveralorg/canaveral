//! Runs the SDK's futures on a small tokio runtime that the application owns,
//! and hands their results to GPUI.
//!
//! The rule: dropping the task that [`run`] returns aborts the future. A view
//! that starts a change must therefore not own the task that sends it. Keep a
//! mutation in application state instead, as [`crate::api::Mutations`] does.

use std::{
    future::Future,
    panic,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
};

use gpui_kit::{App, Global, Task};
use tokio::{runtime::Runtime, task::AbortHandle};

/// The runtime, as a GPUI global. It ends with the application.
pub struct Bridge {
    runtime: Option<Runtime>,
    pending: Arc<AtomicUsize>,
}

impl Global for Bridge {}

impl Drop for Bridge {
    fn drop(&mut self) {
        // Quitting does not wait for a request that is still out.
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

/// Starts the runtime once.
pub fn init(cx: &mut App) {
    if cx.has_global::<Bridge>() {
        return;
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("canaveral-sdk")
        .enable_io()
        .enable_time()
        .build()
        .expect("the SDK's runtime starts");
    cx.set_global(Bridge {
        runtime: Some(runtime),
        pending: Arc::default(),
    });
}

/// Runs `future` on the runtime. Dropping the returned task aborts it.
pub fn run<T: Send + 'static>(
    cx: &App,
    future: impl Future<Output = T> + Send + 'static,
) -> Task<T> {
    let bridge = cx.global::<Bridge>();
    let runtime = bridge.runtime.as_ref().expect("the runtime runs");
    let handle = runtime.spawn(future);
    let guard = Guard::new(&bridge.pending, handle.abort_handle());
    cx.background_executor().spawn(async move {
        let result = handle.await;
        drop(guard);
        match result {
            Ok(output) => output,
            Err(error) if error.is_panic() => panic::resume_unwind(error.into_panic()),
            // Only a dropped task or a stopped runtime cancels, and then
            // nobody waits for this.
            Err(_) => std::future::pending().await,
        }
    })
}

/// Runs a short blocking function, such as reading a file, off the UI thread.
pub fn run_blocking<T: Send + 'static>(
    cx: &App,
    work: impl FnOnce() -> T + Send + 'static,
) -> Task<T> {
    run(cx, async move {
        tokio::task::spawn_blocking(work)
            .await
            .unwrap_or_else(|error| panic::resume_unwind(error.into_panic()))
    })
}

/// How many tasks of [`run`] have not handed back their result yet. A program
/// that draws the window without a display waits until this is zero.
pub fn pending(cx: &App) -> usize {
    cx.global::<Bridge>().pending.load(Ordering::SeqCst)
}

/// Aborts the future when its GPUI task is dropped, and counts it until then.
struct Guard {
    pending: Arc<AtomicUsize>,
    abort: AbortHandle,
}

impl Guard {
    fn new(pending: &Arc<AtomicUsize>, abort: AbortHandle) -> Self {
        pending.fetch_add(1, Ordering::SeqCst);
        Self {
            pending: pending.clone(),
            abort,
        }
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.abort.abort();
        self.pending.fetch_sub(1, Ordering::SeqCst);
    }
}
