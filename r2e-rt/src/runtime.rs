//! Runtime construction, handles, and identity wrappers.

use std::future::Future;
use std::time::Duration;

use crate::task::JobHandle;

/// A driving runtime, built by [`RuntimeBuilder`].
///
/// Wraps `tokio::runtime::Runtime` so `#[r2e::main]` / `#[r2e::test]` can emit
/// `::r2e_rt::` paths instead of `::tokio::runtime::` ones.
#[derive(Debug)]
pub struct Runtime(tokio::runtime::Runtime);

impl Runtime {
    /// Run `future` to completion on this runtime, blocking the current thread.
    pub fn block_on<F: Future>(&self, future: F) -> F::Output {
        self.0.block_on(future)
    }

    /// A handle to this runtime, for spawning onto it from elsewhere.
    #[must_use]
    pub fn handle(&self) -> RuntimeHandle {
        RuntimeHandle(self.0.handle().clone())
    }

    /// The identity of this runtime — see [`RuntimeId`].
    #[must_use]
    pub fn id(&self) -> RuntimeId {
        RuntimeId(self.0.handle().id())
    }

    /// Shut the runtime down, waiting at most `timeout` for blocking tasks.
    ///
    /// Async tasks are dropped at once; only `spawn_blocking` work — which
    /// cannot be cancelled — is waited on. Use this instead of letting a
    /// long-lived runtime leak when it is parked in a `static`: dropping the
    /// value is not an option there, and its worker threads and detached tasks
    /// would otherwise run until the process exits.
    ///
    /// # Panics
    ///
    /// If called from inside this runtime (a runtime cannot shut itself down).
    pub fn shutdown_timeout(self, timeout: std::time::Duration) {
        self.0.shutdown_timeout(timeout);
    }

    /// Shut the runtime down without waiting for blocking tasks to finish.
    ///
    /// [`shutdown_timeout`](Self::shutdown_timeout) with a zero timeout: it
    /// returns immediately and lets any in-flight `spawn_blocking` work run to
    /// completion on threads nobody is waiting for.
    pub fn shutdown_background(self) {
        self.0.shutdown_background();
    }
}

/// The identity of a runtime, comparable across threads.
///
/// The one thing it is for: asserting that two pieces of work run on the *same*
/// reactor. A resource registered with a runtime's I/O driver (a socket, a
/// timer, a connection pool's keep-alive task) goes inert — not erroring, just
/// never waking — once that runtime is gone, so code that amortises such a
/// resource across several `block_on` calls wants to prove they share a
/// reactor rather than discover it as an unexplained timeout.
/// See `r2e-test`'s `SuiteCell`, which uses it to guard `#[r2e::test_suite]`.
///
/// # Only unique among *live* runtimes
///
/// An id identifies a runtime for as long as that runtime exists; once it is
/// dropped the id may be handed out again to a later, unrelated runtime. So an
/// id is proof of shared identity only when compared against a runtime you know
/// to still be alive — which is how the suite guard uses it: the runtime it
/// names is owned by the suite and outlives every comparison. Do not cache an
/// id past the life of its runtime and treat a later match as meaningful.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct RuntimeId(tokio::runtime::Id);

impl std::fmt::Display for RuntimeId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&self.0, f)
    }
}

/// A cloneable handle to a runtime, used to reach it from another thread.
///
/// Wraps `tokio::runtime::Handle` so the sharded worker plumbing and the
/// lazy-bean off-runtime resolution path never name `tokio::runtime`.
#[expect(
    clippy::disallowed_types,
    reason = "this IS the sanctioned wrapper the workspace-wide deny points to"
)]
#[derive(Clone, Debug)]
pub struct RuntimeHandle(tokio::runtime::Handle);

impl RuntimeHandle {
    /// The handle of the runtime driving the current thread.
    ///
    /// # Panics
    ///
    /// If the calling thread is not driven by a runtime — use
    /// [`try_current`](Self::try_current) (or [`in_runtime`](crate::in_runtime))
    /// when that is possible.
    #[must_use]
    #[expect(
        clippy::disallowed_types,
        reason = "this IS the sanctioned wrapper the workspace-wide deny points to"
    )]
    pub fn current() -> Self {
        Self(tokio::runtime::Handle::current())
    }

    /// The handle of the runtime driving the current thread, or `None`.
    #[must_use]
    #[expect(
        clippy::disallowed_types,
        reason = "this IS the sanctioned wrapper the workspace-wide deny points to"
    )]
    pub fn try_current() -> Option<Self> {
        tokio::runtime::Handle::try_current().ok().map(Self)
    }

    /// Spawn a task onto *this* runtime, wherever the caller runs.
    ///
    /// Unlike [`spawn`](crate::spawn), which uses the current thread's runtime.
    #[expect(
        clippy::disallowed_methods,
        reason = "this IS the sanctioned wrapper the workspace-wide deny points to"
    )]
    pub fn spawn<F, T>(&self, future: F) -> JobHandle<T>
    where
        F: Future<Output = T> + Send + 'static,
        T: Send + 'static,
    {
        JobHandle(self.0.spawn(future))
    }

    /// Drive `future` to completion on this runtime, blocking the calling
    /// thread.
    ///
    /// # Panics
    ///
    /// If called from a thread already being driven by a runtime — wrap it in
    /// [`block_in_place`](crate::block_in_place) when that is the case.
    pub fn block_on<F: Future>(&self, future: F) -> F::Output {
        self.0.block_on(future)
    }

    /// The identity of the runtime behind this handle — see [`RuntimeId`].
    #[must_use]
    pub fn id(&self) -> RuntimeId {
        RuntimeId(self.0.id())
    }

    /// Whether this runtime is the work-stealing multi-thread flavour.
    ///
    /// The two things that need to know: [`block_in_place`](crate::block_in_place)
    /// (panics on `current_thread`) and the sharded control-plane check.
    #[must_use]
    pub fn is_multi_thread(&self) -> bool {
        self.0.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread
    }
}

/// Builder for a [`Runtime`].
///
/// Deliberately minimal: exactly the knobs `#[r2e::main]`, `#[r2e::test]` and
/// `#[r2e::test_suite]` accept (see `r2e-macros/src/util/runtime_args.rs`), so
/// the macros never have to name `tokio::runtime::Builder`.
#[derive(Debug)]
pub struct RuntimeBuilder(tokio::runtime::Builder);

impl RuntimeBuilder {
    /// A runtime driving all tasks on the calling thread.
    #[must_use]
    pub fn new_current_thread() -> Self {
        Self(tokio::runtime::Builder::new_current_thread())
    }

    /// A work-stealing runtime over a pool of worker threads.
    #[must_use]
    pub fn new_multi_thread() -> Self {
        Self(tokio::runtime::Builder::new_multi_thread())
    }

    /// Number of worker threads (multi-thread flavour only).
    #[must_use]
    pub fn worker_threads(mut self, n: usize) -> Self {
        self.0.worker_threads(n);
        self
    }

    /// Upper bound on threads spawned for blocking work.
    #[must_use]
    pub fn max_blocking_threads(mut self, n: usize) -> Self {
        self.0.max_blocking_threads(n);
        self
    }

    /// Stack size, in bytes, of each spawned thread.
    #[must_use]
    pub fn thread_stack_size(mut self, n: usize) -> Self {
        self.0.thread_stack_size(n);
        self
    }

    /// Name given to each spawned thread.
    #[must_use]
    pub fn thread_name(mut self, name: impl Into<String>) -> Self {
        self.0.thread_name(name.into());
        self
    }

    /// Ticks between polls of the global task queue.
    #[must_use]
    pub fn global_queue_interval(mut self, n: u32) -> Self {
        self.0.global_queue_interval(n);
        self
    }

    /// Ticks between polls of the I/O and timer drivers.
    #[must_use]
    pub fn event_interval(mut self, n: u32) -> Self {
        self.0.event_interval(n);
        self
    }

    /// How long an idle blocking thread is kept alive.
    #[must_use]
    pub fn thread_keep_alive(mut self, duration: Duration) -> Self {
        self.0.thread_keep_alive(duration);
        self
    }

    /// Start the clock paused, auto-advancing when every task is idle.
    ///
    /// Requires the `test-util` feature (it maps onto `tokio/test-util`, which
    /// changes timer behaviour and is therefore not on by default).
    #[cfg(feature = "test-util")]
    #[must_use]
    pub fn start_paused(mut self, paused: bool) -> Self {
        self.0.start_paused(paused);
        self
    }

    /// Enable the I/O, time and signal drivers.
    #[must_use]
    pub fn enable_all(mut self) -> Self {
        self.0.enable_all();
        self
    }

    /// Build the runtime.
    pub fn build(mut self) -> std::io::Result<Runtime> {
        self.0.build().map(Runtime)
    }
}

/// Run `future` to completion on a fresh single-threaded runtime, blocking the
/// calling thread.
///
/// For the synchronous entry points that need to reach async code once (CLI
/// commands, build helpers, `main` shims). Inside an async context, `.await`
/// instead — calling this from a runtime thread panics, exactly as tokio's own
/// `Runtime::block_on` does.
///
/// # Panics
///
/// If the runtime cannot be built, or if called from within a runtime.
pub fn block_on<F: Future>(future: F) -> F::Output {
    RuntimeBuilder::new_current_thread()
        .enable_all()
        .build()
        .expect("failed to build r2e runtime")
        .block_on(future)
}
