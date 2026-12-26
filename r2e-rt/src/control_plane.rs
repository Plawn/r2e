//! Control-plane / data-plane routing for sharded worker threads.

use std::future::Future;

use crate::runtime::RuntimeHandle;
use crate::task::JobHandle;

thread_local! {
    /// The control-plane runtime handle for this thread, if any.
    ///
    /// This is a thread-local (not a global `OnceLock`) on purpose: a process
    /// can run several r2e apps with distinct runtimes (the test suite does this
    /// constantly). A global handle would pin the first app's runtime and make
    /// later apps spawn onto a possibly-dropped runtime. The thread-local is set
    /// only on sharded worker threads (see [`set_control_plane`]), scoping the
    /// control plane to the app that created the worker.
    static CONTROL_PLANE: std::cell::RefCell<Option<RuntimeHandle>> =
        const { std::cell::RefCell::new(None) };
}

/// Register `handle` as the control-plane runtime for the current thread.
///
/// Called by each sharded worker thread at startup so that work initiated from
/// within a request handler (anything reaching [`spawn_ctl`], including
/// lazy-bean first-touch) is routed onto the caller's main multi-thread runtime
/// rather than the worker's `current_thread` runtime.
pub fn set_control_plane(handle: RuntimeHandle) {
    CONTROL_PLANE.with(|cp| *cp.borrow_mut() = Some(handle));
}

/// Returns the control-plane handle registered for the current thread, if any.
///
/// Callers outside the facade should prefer [`spawn_ctl`]; this is exposed for
/// the one place that needs to *block* on the control plane rather than spawn
/// onto it (lazy-bean first-touch resolution).
pub fn control_plane_handle() -> Option<RuntimeHandle> {
    CONTROL_PLANE.with(|cp| cp.borrow().clone())
}

/// The handle of the runtime currently driving this thread.
///
/// Shorthand for [`RuntimeHandle::current`]. Panics if called outside a runtime
/// context.
#[must_use]
pub fn current_handle() -> RuntimeHandle {
    RuntimeHandle::current()
}

/// Spawn a task on the control-plane runtime, returning a [`JobHandle<T>`].
///
/// When a control-plane handle has been registered on the current thread (only
/// on sharded worker threads, via [`set_control_plane`]), the future is spawned
/// onto that runtime — keeping background work off the HTTP worker runtimes.
/// When no handle is registered (the default, non-sharded path), this is
/// byte-for-byte equivalent to [`spawn`](crate::spawn).
#[expect(
    clippy::disallowed_methods,
    reason = "this IS the sanctioned wrapper the workspace-wide deny points to"
)]
pub fn spawn_ctl<F, T>(future: F) -> JobHandle<T>
where
    F: Future<Output = T> + Send + 'static,
    T: Send + 'static,
{
    match control_plane_handle() {
        Some(handle) => handle.spawn(future),
        None => JobHandle(tokio::spawn(future)),
    }
}
