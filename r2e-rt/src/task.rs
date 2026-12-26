//! Task spawning, join handles, and task-group primitives.

use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};

/// A set of `!Send` tasks pinned to the thread that runs it, re-exported.
///
/// This is the worker-local executor behind per-worker services: a sharded
/// worker drives `LocalSet::run_until(..)` on its `current_thread` runtime, and
/// [`spawn_local`] places tasks on it. Not wrapped: the only operations used
/// (`run_until`, `spawn_local`) are already exposed by the free functions here.
pub use tokio::task::LocalSet;

/// A collection of spawned tasks awaited as a group.
///
/// Re-exported from tokio: `JoinSet` is a container, not a runtime flavour, and
/// callers use its full method surface (`spawn`, `join_next`, `abort_all`,
/// `shutdown`, `len`).
pub use tokio::task::JoinSet;

/// The error returned when a [`JobHandle`] is awaited and the task failed.
///
/// The inner `tokio::task::JoinError` is private to keep the public API
/// decoupled from tokio.
pub struct JoinError(tokio::task::JoinError);

impl JoinError {
    /// Returns `true` if the task panicked.
    pub fn is_panic(&self) -> bool {
        self.0.is_panic()
    }

    /// Returns `true` if the task was cancelled via [`JobHandle::abort`].
    pub fn is_cancelled(&self) -> bool {
        self.0.is_cancelled()
    }

    /// Consumes the error, returning the panic payload of the task.
    ///
    /// Panics if the task did not panic — check [`JoinError::is_panic`] first.
    pub fn into_panic(self) -> Box<dyn std::any::Any + Send + 'static> {
        self.0.into_panic()
    }
}

impl std::fmt::Debug for JoinError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl std::fmt::Display for JoinError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl std::error::Error for JoinError {}

/// An opaque handle to a spawned task.
///
/// Returned by [`spawn`]. Implements `Future<Output = Result<T, JoinError>>`.
///
/// The inner `tokio::task::JoinHandle<T>` is private to decouple callers from
/// tokio's type.
#[expect(
    clippy::disallowed_types,
    reason = "this IS the sanctioned wrapper the workspace-wide deny points to"
)]
pub struct JobHandle<T>(pub(crate) tokio::task::JoinHandle<T>);

impl<T> JobHandle<T> {
    /// Abort the task. The task will receive a cancellation signal and resolve
    /// to `Err(JoinError::is_cancelled())` when awaited.
    pub fn abort(&self) {
        self.0.abort();
    }

    /// Returns `true` if the task has finished (succeeded, panicked, or was
    /// aborted).
    pub fn is_finished(&self) -> bool {
        self.0.is_finished()
    }
}

impl<T> Future for JobHandle<T> {
    type Output = Result<T, JoinError>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        Pin::new(&mut self.0).poll(cx).map_err(JoinError)
    }
}

/// Spawn an async task on the runtime, returning a [`JobHandle<T>`].
///
/// Equivalent to `tokio::spawn`.
#[expect(
    clippy::disallowed_methods,
    reason = "this IS the sanctioned wrapper the workspace-wide deny points to"
)]
pub fn spawn<F, T>(future: F) -> JobHandle<T>
where
    F: Future<Output = T> + Send + 'static,
    T: Send + 'static,
{
    JobHandle(tokio::spawn(future))
}

/// Spawn a `!Send` task on the current thread's [`LocalSet`], returning a
/// [`JobHandle<T>`].
///
/// Equivalent to `tokio::task::spawn_local`. The task is pinned to the calling
/// thread and never migrates — it may own `Rc`/`RefCell` state. This is the
/// worker-local spawn used by per-worker services (`WorkerContext::spawn_local`
/// in r2e-core); it is **not** a general-purpose spawn: outside a `LocalSet`
/// context it panics, and it must never be reached from a request handler
/// (handlers run on plain runtimes, not inside a `LocalSet`).
///
/// # Panics
///
/// If called outside a [`LocalSet`] context.
#[expect(
    clippy::disallowed_methods,
    reason = "this IS the sanctioned wrapper the workspace-wide deny points to"
)]
pub fn spawn_local<F>(future: F) -> JobHandle<F::Output>
where
    F: Future + 'static,
    F::Output: 'static,
{
    JobHandle(tokio::task::spawn_local(future))
}

/// Run a blocking closure on the runtime's blocking thread pool, returning a
/// [`JobHandle<T>`].
///
/// Equivalent to `tokio::task::spawn_blocking`.
#[expect(
    clippy::disallowed_methods,
    reason = "this IS the sanctioned wrapper the workspace-wide deny points to"
)]
pub fn spawn_blocking<F, T>(f: F) -> JobHandle<T>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    JobHandle(tokio::task::spawn_blocking(f))
}

/// Yield back to the scheduler, letting other ready tasks run.
///
/// Equivalent to `tokio::task::yield_now`.
pub async fn yield_now() {
    tokio::task::yield_now().await;
}

/// Run a blocking section inside an async task without starving the runtime.
///
/// Tells the runtime this thread is about to block so it can move the other
/// tasks it was driving elsewhere. Only valid on a multi-thread runtime — it
/// **panics** on a `current_thread` one, so gate it on
/// [`RuntimeHandle::is_multi_thread`](crate::RuntimeHandle::is_multi_thread).
///
/// Equivalent to `tokio::task::block_in_place`.
pub fn block_in_place<F, T>(f: F) -> T
where
    F: FnOnce() -> T,
{
    tokio::task::block_in_place(f)
}

/// Whether the calling thread is currently driven by a runtime.
///
/// The non-panicking probe behind [`current_handle`](crate::current_handle):
/// synchronous paths that may run outside a runtime (a `Drop` impl detaching
/// cleanup work) check this before spawning.
#[must_use]
#[expect(
    clippy::disallowed_types,
    reason = "this IS the sanctioned wrapper the workspace-wide deny points to"
)]
pub fn in_runtime() -> bool {
    tokio::runtime::Handle::try_current().is_ok()
}
