//! Managed task pool executor for R2E.
//!
//! Provides a bounded, configurable, injectable Tokio task pool, à la J2EE
//! `ManagedExecutorService`. Install with `.plugin(Executor)` before
//! `build_state()` to make `PoolExecutor` available for `#[inject]`.
//!
//! # Example
//!
//! ```ignore
//! use r2e_core::AppBuilder;
//! use r2e_executor::{Executor, PoolExecutor};
//!
//! AppBuilder::new()
//!     .plugin(Executor)
//!     .build_state()
//!     .await
//!     .register_controller::<MyController>()
//!     .serve("0.0.0.0:3000")
//!     .await
//! ```
//!
//! Inject and submit work:
//!
//! ```ignore
//! #[controller(state = Services)]
//! pub struct ReportController {
//!     #[inject] executor: PoolExecutor,
//! }
//!
//! #[routes]
//! impl ReportController {
//!     #[post("/reports")]
//!     async fn create(&self) -> Json<&'static str> {
//!         self.executor.submit_detached(async move {
//!             // long-running background work
//!         });
//!         Json("queued")
//!     }
//! }
//! ```

use std::any::Any;
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

use r2e_core::plugin::{Plugin, PluginBuildContext, PluginBuildError};
use r2e_core::rt::sync::{Notify, OwnedSemaphorePermit, Semaphore, TryAcquireError};
use r2e_core::rt::{self, CancelToken};
use r2e_core::runtime::panic::{report_caught_panic, PanicHookSlot, PanicOrigin};

pub use r2e_core::rt::{JobHandle, JoinError};

// ── Configuration ─────────────────────────────────────────────────────────

/// Configuration for the [`PoolExecutor`].
///
/// Reads from the `executor.*` section of `R2eConfig`.
///
/// # YAML example
///
/// ```yaml
/// executor:
///   max-concurrent: 32
///   queue-capacity: 1024
///   shutdown-timeout: 30s        # or: 30, "1m", "500ms"
/// ```
#[derive(r2e_macros::ConfigProperties, Clone, Debug)]
pub struct ExecutorConfig {
    /// Maximum number of jobs running concurrently. Acts as the semaphore size.
    #[config(key = "max-concurrent", default = 32)]
    pub max_concurrent: u64,

    /// Maximum number of jobs that can be queued waiting for a permit.
    /// `try_submit` rejects when `queued + running >= max_concurrent + queue_capacity`.
    #[config(key = "queue-capacity", default = 1024)]
    pub queue_capacity: u64,

    /// How long [`PoolExecutor::shutdown_graceful`] waits for in-flight jobs to finish.
    /// Accepts an integer (seconds) or a duration string like `"30s"`, `"1m"`.
    #[config(key = "shutdown-timeout", default = std::time::Duration::from_secs(30))]
    pub shutdown_timeout: Duration,
}

impl Default for ExecutorConfig {
    fn default() -> Self {
        Self {
            max_concurrent: 32,
            queue_capacity: 1024,
            shutdown_timeout: Duration::from_secs(30),
        }
    }
}

// ── Errors ────────────────────────────────────────────────────────────────

/// Reason a submission was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RejectedError {
    /// The pool is at capacity (`queued + running >= max_concurrent + queue_capacity`).
    QueueFull,
    /// The pool has been shut down and is no longer accepting work.
    Shutdown,
}

impl std::fmt::Display for RejectedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::QueueFull => write!(f, "executor queue is full"),
            Self::Shutdown => write!(f, "executor is shut down"),
        }
    }
}

impl std::error::Error for RejectedError {}

// ── Metrics ───────────────────────────────────────────────────────────────

/// Snapshot of executor counters at a point in time.
#[derive(Debug, Clone, Copy, Default)]
pub struct ExecutorMetrics {
    /// Number of jobs currently waiting for a permit.
    pub queued: u64,
    /// Number of jobs currently executing (holding a permit).
    pub running: u64,
    /// Cumulative count of jobs that completed (successfully or with panic).
    pub completed: u64,
    /// Cumulative count of submissions refused by `try_submit`.
    pub rejected: u64,
}

// ── PoolExecutor ──────────────────────────────────────────────────────────

/// What a job is called in a panic report: nothing (`submit`/`try_submit`/
/// `submit_detached`), a static method name (`#[async_exec]` via
/// [`PoolExecutor::submit_named`]), or a scheduled task's configured name
/// (the scheduler driver via [`PoolExecutor::submit_scheduled`]).
enum JobLabel {
    Unnamed,
    Named(&'static str),
    Scheduled(Arc<str>),
}

impl JobLabel {
    fn origin(&self) -> PanicOrigin<'_> {
        match self {
            JobLabel::Unnamed => PanicOrigin::Executor { job: None },
            JobLabel::Named(name) => PanicOrigin::Executor { job: Some(name) },
            JobLabel::Scheduled(task) => PanicOrigin::Scheduled { task },
        }
    }
}

/// Run `fut` with every `poll` under `catch_unwind`, so a panicking job hands
/// the payload back to the pool, which reports it (`report_caught_panic`)
/// before re-raising. The bookkeeping itself does not depend on this catch:
/// it lives in [`RunningGuard`] / [`QueuedGuard`] drops, which land on a
/// normal return, an unwind and a dropped future alike.
async fn catch_unwind<F: Future>(fut: F) -> Result<F::Output, Box<dyn Any + Send>> {
    let mut fut = std::pin::pin!(fut);
    std::future::poll_fn(move |cx| {
        match std::panic::catch_unwind(AssertUnwindSafe(|| fut.as_mut().poll(cx))) {
            Ok(Poll::Pending) => Poll::Pending,
            Ok(Poll::Ready(value)) => Poll::Ready(Ok(value)),
            Err(payload) => Poll::Ready(Err(payload)),
        }
    })
    .await
}

struct Inner {
    semaphore: Arc<Semaphore>,
    max_concurrent: u64,
    /// Total in-flight cap = max_concurrent + queue_capacity. Used by `try_submit`.
    cap: u64,
    shutdown: CancelToken,
    queued: AtomicU64,
    /// Jobs currently holding a permit. Used for the shutdown drain path
    /// (idle notification) — the running count for metrics is derived from the
    /// semaphore when the pool is open.
    drain_count: AtomicU64,
    completed: AtomicU64,
    rejected: AtomicU64,
    notify_idle: Notify,
    shutdown_timeout: Duration,
    /// The app's `on_panic` hook, shared through
    /// [`PluginBuildContext::panic_hook_slot`]. Read at panic time — the hook
    /// may be registered on the builder after the pool is built. Detached
    /// (never set) for a pool constructed with [`PoolExecutor::new`].
    panic_hook: PanicHookSlot,
}

// ── Bookkeeping guards ────────────────────────────────────────────────────
//
// Every counter a job touches is paired through an RAII guard rather than a
// `fetch_add` / `fetch_sub` pair around an `.await`. A job future can end
// three ways — return, unwind, or be *dropped* (`JobHandle::abort`, or the
// runtime tearing the task down) — and only a `Drop` impl runs on all three.
// Before #1066 an aborted job leaked its `drain_count` (so `shutdown_graceful`
// sat out its whole timeout on an idle pool) or its `queued` slot (so
// `try_submit` saw a fuller queue than there was).

/// `queued += 1` while a job waits for a permit; `-= 1` however the wait ends.
struct QueuedGuard(Arc<Inner>);

impl QueuedGuard {
    fn new(inner: &Arc<Inner>) -> Self {
        inner.queued.fetch_add(1, Ordering::Relaxed);
        Self(Arc::clone(inner))
    }
}

impl Drop for QueuedGuard {
    fn drop(&mut self) {
        self.0.queued.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Owns a job's permit for the time it runs. Created once the permit is held
/// (`drain_count += 1`); its drop releases the permit **first**, then
/// `drain_count -= 1`, `completed += 1`, and wakes `shutdown_graceful` when
/// this was the last in-flight job of a shutting-down pool.
///
/// The decrement is `Release` so a waiter woken by the notification and
/// re-reading `drain_count` with `Acquire` (see `shutdown_graceful`) observes
/// the permit already returned.
struct RunningGuard {
    inner: Arc<Inner>,
    permit: Option<OwnedSemaphorePermit>,
}

impl RunningGuard {
    fn new(inner: &Arc<Inner>, permit: OwnedSemaphorePermit) -> Self {
        inner.drain_count.fetch_add(1, Ordering::Relaxed);
        Self {
            inner: Arc::clone(inner),
            permit: Some(permit),
        }
    }
}

impl Drop for RunningGuard {
    fn drop(&mut self) {
        drop(self.permit.take());
        let prev = self.inner.drain_count.fetch_sub(1, Ordering::Release);
        self.inner.completed.fetch_add(1, Ordering::Relaxed);
        if prev == 1 && self.inner.shutdown.is_cancelled() {
            self.inner.notify_idle.notify_waiters();
        }
    }
}

/// Wait for a permit, counting the wait in `queued`.
///
/// `None` when the pool shut down before a permit was obtained — either the
/// semaphore was already closed, or the shutdown token fired while queued.
async fn acquire_permit(inner: &Arc<Inner>) -> Option<OwnedSemaphorePermit> {
    match inner.semaphore.clone().try_acquire_owned() {
        Ok(permit) => return Some(permit),
        Err(TryAcquireError::Closed) => return None,
        Err(TryAcquireError::NoPermits) => {}
    }
    let _queued = QueuedGuard::new(inner);
    rt::select! {
        biased;
        _ = inner.shutdown.cancelled() => None,
        permit = inner.semaphore.clone().acquire_owned() => permit.ok(),
    }
}

/// The body every pool job runs: acquire a permit, run `fut` under the
/// running guard, report a panic through the app hook and re-raise it.
///
/// `None` when the pool shut down before the job ran. Shared by the
/// handle-returning path (`spawn_job`) and the fire-and-forget path
/// (`submit_detached`) so the bookkeeping cannot drift between them.
async fn run_job<F: Future>(inner: Arc<Inner>, fut: F, label: JobLabel) -> Option<F::Output> {
    let permit = acquire_permit(&inner).await?;
    let _running = RunningGuard::new(&inner, permit);
    match catch_unwind(fut).await {
        Ok(value) => Some(value),
        Err(payload) => {
            report_caught_panic(
                payload.as_ref(),
                label.origin(),
                inner.panic_hook.get().as_ref(),
            );
            // Resume so the `JobHandle` still resolves to a panicked
            // `JoinError` (`is_panic() == true`); `_running` drops during the
            // unwind, so the permit, drain count and idle notification land
            // exactly as on a normal return.
            std::panic::resume_unwind(payload);
        }
    }
}

/// Cloneable handle to a managed Tokio task pool.
///
/// All clones share the same backing pool, semaphore, and metrics.
#[derive(Clone)]
pub struct PoolExecutor {
    inner: Arc<Inner>,
}

impl PoolExecutor {
    /// Build a [`PoolExecutor`] from an [`ExecutorConfig`].
    ///
    /// The pool's panic-hook slot is detached: job panics are still contained
    /// and logged, but no application `on_panic` hook fires. The `Executor`
    /// plugin constructs the pool with
    /// [`with_panic_hook_slot`](Self::with_panic_hook_slot) instead, wiring it
    /// to [`AppBuilder::on_panic`](r2e_core::AppBuilder::on_panic).
    pub fn new(config: ExecutorConfig) -> Self {
        Self::with_panic_hook_slot(config, PanicHookSlot::default())
    }

    /// Build a [`PoolExecutor`] whose job panics report through the given
    /// [`PanicHookSlot`] — the slot handed out by
    /// [`PluginBuildContext::panic_hook_slot`]. The slot is read at panic
    /// time, so a hook registered after construction is still seen.
    pub fn with_panic_hook_slot(config: ExecutorConfig, panic_hook: PanicHookSlot) -> Self {
        let max_concurrent = config.max_concurrent.max(1) as usize;
        Self {
            inner: Arc::new(Inner {
                semaphore: Arc::new(Semaphore::new(max_concurrent)),
                max_concurrent: max_concurrent as u64,
                cap: max_concurrent as u64 + config.queue_capacity,
                shutdown: CancelToken::new(),
                queued: AtomicU64::new(0),
                drain_count: AtomicU64::new(0),
                completed: AtomicU64::new(0),
                rejected: AtomicU64::new(0),
                notify_idle: Notify::new(),
                shutdown_timeout: config.shutdown_timeout,
                panic_hook,
            }),
        }
    }

    /// Submit a future to the pool.
    ///
    /// Returns a [`JobHandle`] that resolves to the job's result.
    /// Returns [`RejectedError::Shutdown`] if the pool has been shut down.
    ///
    /// This call always queues — use [`try_submit`](Self::try_submit) to apply backpressure.
    pub fn submit<F, T>(&self, fut: F) -> Result<JobHandle<T>, RejectedError>
    where
        F: Future<Output = T> + Send + 'static,
        T: Send + 'static,
    {
        self.submit_labeled(JobLabel::Unnamed, fut)
    }

    /// [`submit`](Self::submit) with a job name for the panic report.
    ///
    /// A panicking named job reaches the app's `on_panic` hook as
    /// [`PanicOrigin::Executor`] `{ job: Some(name) }` and its `r2e::panic`
    /// log line carries `job = name`; an unnamed job reports `job: None`
    /// (label `<unnamed>`). `#[async_exec]` submits through here with the
    /// method's name.
    pub fn submit_named<F, T>(
        &self,
        name: &'static str,
        fut: F,
    ) -> Result<JobHandle<T>, RejectedError>
    where
        F: Future<Output = T> + Send + 'static,
        T: Send + 'static,
    {
        self.submit_labeled(JobLabel::Named(name), fut)
    }

    /// [`submit`](Self::submit) tagging the job as a scheduled tick, so a
    /// panic reports as [`PanicOrigin::Scheduled`] `{ task }` rather than an
    /// executor job. Called by the scheduler driver; the pool stays the single
    /// reporter — the driver logs nothing of its own for a tick panic.
    ///
    /// Takes the driver's shared `Arc<str>` name so a tick costs a refcount
    /// bump, not a `String` allocation.
    #[doc(hidden)]
    pub fn submit_scheduled<F, T>(
        &self,
        task: &Arc<str>,
        fut: F,
    ) -> Result<JobHandle<T>, RejectedError>
    where
        F: Future<Output = T> + Send + 'static,
        T: Send + 'static,
    {
        self.submit_labeled(JobLabel::Scheduled(Arc::clone(task)), fut)
    }

    /// Report a scheduled-task panic caught *outside* a pool job — the
    /// scheduler driver catches a panicking tick factory on its own stack
    /// before any job exists. Goes through the same seam as a job panic (one
    /// `r2e::panic` line, the app's `on_panic` hook with
    /// [`PanicOrigin::Scheduled`]), so every tick-related panic reaches the
    /// hook regardless of where it unwound.
    #[doc(hidden)]
    pub fn report_scheduled_panic(&self, task: &str, payload: &(dyn Any + Send)) {
        report_caught_panic(
            payload,
            PanicOrigin::Scheduled { task },
            self.inner.panic_hook.get().as_ref(),
        );
    }

    fn submit_labeled<F, T>(&self, label: JobLabel, fut: F) -> Result<JobHandle<T>, RejectedError>
    where
        F: Future<Output = T> + Send + 'static,
        T: Send + 'static,
    {
        if self.inner.shutdown.is_cancelled() {
            self.inner.rejected.fetch_add(1, Ordering::Relaxed);
            return Err(RejectedError::Shutdown);
        }
        Ok(self.spawn_job(fut, label))
    }

    /// Submit a fire-and-forget future. No handle is returned.
    pub fn submit_detached<F>(&self, fut: F)
    where
        F: Future<Output = ()> + Send + 'static,
    {
        if self.inner.shutdown.is_cancelled() {
            self.inner.rejected.fetch_add(1, Ordering::Relaxed);
            return;
        }
        let inner = self.inner.clone();
        rt::spawn_ctl(async move {
            // A job dropped by shutdown before it ran is simply gone: there is
            // no handle to signal, unlike `spawn_job`.
            let _ = run_job(inner, fut, JobLabel::Unnamed).await;
        });
    }

    /// Try to submit a future, applying queue-depth backpressure.
    ///
    /// Returns [`RejectedError::QueueFull`] when the in-flight count would exceed
    /// `max_concurrent + queue_capacity`, or [`RejectedError::Shutdown`] when the
    /// pool has been shut down.
    pub fn try_submit<F, T>(&self, fut: F) -> Result<JobHandle<T>, RejectedError>
    where
        F: Future<Output = T> + Send + 'static,
        T: Send + 'static,
    {
        if self.inner.shutdown.is_cancelled() {
            self.inner.rejected.fetch_add(1, Ordering::Relaxed);
            return Err(RejectedError::Shutdown);
        }
        let queued = self.inner.queued.load(Ordering::Relaxed);
        let running = self.inner.max_concurrent - self.inner.semaphore.available_permits() as u64;
        if queued + running >= self.inner.cap {
            self.inner.rejected.fetch_add(1, Ordering::Relaxed);
            return Err(RejectedError::QueueFull);
        }
        Ok(self.spawn_job(fut, JobLabel::Unnamed))
    }

    fn spawn_job<F, T>(&self, fut: F, label: JobLabel) -> JobHandle<T>
    where
        F: Future<Output = T> + Send + 'static,
        T: Send + 'static,
    {
        let inner = self.inner.clone();
        rt::spawn_ctl(async move {
            match run_job(inner, fut, label).await {
                Some(value) => value,
                // Deliberately outside `catch_unwind`: this is the
                // cancellation signal that makes the `JobHandle` resolve to a
                // panicked `JoinError`, not a user-job panic, so it must not
                // reach the app's `on_panic` hook.
                None => panic!("executor shut down while job was queued"),
            }
        })
    }

    /// Read a snapshot of the executor's metrics.
    pub fn metrics(&self) -> ExecutorMetrics {
        let running = if self.inner.shutdown.is_cancelled() {
            self.inner.drain_count.load(Ordering::Relaxed)
        } else {
            self.inner.max_concurrent - self.inner.semaphore.available_permits() as u64
        };
        ExecutorMetrics {
            queued: self.inner.queued.load(Ordering::Relaxed),
            running,
            completed: self.inner.completed.load(Ordering::Relaxed),
            rejected: self.inner.rejected.load(Ordering::Relaxed),
        }
    }

    /// The pool's concurrency cap, as resolved from [`ExecutorConfig`].
    pub fn max_concurrent(&self) -> u64 {
        self.inner.max_concurrent
    }

    /// True once [`shutdown`](Self::shutdown) has been called.
    pub fn is_shut_down(&self) -> bool {
        self.inner.shutdown.is_cancelled()
    }

    /// Refuse new work and signal pending acquires to abandon. In-flight jobs continue.
    pub fn shutdown(&self) {
        self.inner.shutdown.cancel();
        self.inner.semaphore.close();
    }

    /// Configured graceful-shutdown timeout (from [`ExecutorConfig::shutdown_timeout`]).
    pub(crate) fn shutdown_timeout(&self) -> Duration {
        self.inner.shutdown_timeout
    }

    /// Cancel new submissions and await running jobs to finish, bounded by `timeout`.
    ///
    /// Returns `true` when the pool drained cleanly, `false` when the timeout elapsed
    /// while jobs were still running.
    pub async fn shutdown_graceful(&self, timeout: Duration) -> bool {
        self.shutdown();
        let drain = async {
            loop {
                let waiter = self.inner.notify_idle.notified();
                if self.inner.drain_count.load(Ordering::Acquire) == 0 {
                    return;
                }
                waiter.await;
            }
        };
        rt::timeout(timeout, drain).await.is_ok()
    }
}

// ── Plugin ────────────────────────────────────────────────────────────────

/// Plugin that builds a [`PoolExecutor`] from `R2eConfig` and provides it as a bean.
///
/// Reads the `executor.*` section (typed, validated at boot). Falls back to
/// [`ExecutorConfig::default`] when no config is loaded or the section is
/// absent. Install with `.plugin(Executor)` — position relative to
/// `load_config()` does not matter.
///
/// # `executor.enabled = false` is not an off-switch
///
/// The pool is a hard dependency: `#[async_exec]`, `#[derive(BackgroundService)]`
/// and the `Scheduler` plugin all take `PoolExecutor` through `Deps`, so the bean
/// must exist whether or not the plugin is "enabled". Disabling it therefore only
/// drops the plugin's *surface* effects — and this plugin has none: its single
/// effect is the graceful drain, which is a cleanup hook and survives the gate by
/// design (see `Plugin` § Disabled plugins).
///
/// What `enabled = false` buys you is nothing but a log line, so the build logs a
/// warning instead of silently pretending the pool went away. A pool that is never
/// submitted to is already inert — construction only allocates a semaphore and a
/// few counters; tasks are spawned per `submit`. To bound it instead, set
/// `executor.max-concurrent`.
pub struct Executor;

impl Plugin for Executor {
    type Provided = (PoolExecutor,);
    type Deps = ();
    type Config = ExecutorConfig;
    type Controllers = ();
    const CONFIG_PREFIX: Option<&'static str> = Some("executor");

    async fn build(
        self,
        _deps: (),
        config: Option<ExecutorConfig>,
        ctx: &mut PluginBuildContext,
    ) -> Result<(PoolExecutor,), PluginBuildError> {
        if !ctx.enabled() {
            // The pool bean is still built: it is a compile-time `Deps` of
            // `#[async_exec]`, `BackgroundService` and `Scheduler`, so it cannot
            // be withheld. Say so rather than let `enabled = false` read as an
            // off-switch. The drain hook below is cleanup, not surface, and runs
            // either way.
            tracing::warn!(
                "`executor.enabled = false` does not remove the pool — `PoolExecutor` is a \
                 required dependency of `#[async_exec]`, `#[derive(BackgroundService)]` and the \
                 Scheduler. The pool is built (inert until submitted to) and still drains on \
                 shutdown; use `executor.max-concurrent` to bound it."
            );
        }
        let executor =
            PoolExecutor::with_panic_hook_slot(config.unwrap_or_default(), ctx.panic_hook_slot());
        executor.register_shutdown_drain(ctx);

        Ok((executor,))
    }
}

impl PoolExecutor {
    /// Register the post-drain graceful shutdown hook for this pool on `ctx`.
    ///
    /// Runs **after** the HTTP drain, not at step 2 (#1071): a pool that has
    /// begun draining refuses every `submit` with `ShuttingDown`, and at step 2
    /// the listener is still serving — an in-flight handler (or an
    /// `AfterDrain` sink fed by one) submitting a job during the drain would
    /// be turned away. Here the last request has returned and the after-drain
    /// services are stopped, so nothing can still be producing.
    pub fn register_shutdown_drain(&self, ctx: &mut PluginBuildContext) {
        let shutdown_handle = self.clone();
        ctx.on_shutdown_after_drain_async(move || async move {
            let timeout = shutdown_handle.shutdown_timeout();
            if timeout.is_zero() {
                shutdown_handle.shutdown();
                return;
            }
            let _ = shutdown_handle.shutdown_graceful(timeout).await;
        });
    }
}
