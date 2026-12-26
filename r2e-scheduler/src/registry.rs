//! [`ScheduledJobInfo`] and [`ScheduledJobRegistry`] — live per-job metadata and stats.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::manual;

/// Information about a registered scheduled job, including live runtime stats.
///
/// The metadata (`name`, `schedule`) is fixed at registration; the remaining
/// fields are updated by the driver as the job runs. Timestamps are wall-clock
/// ([`chrono::DateTime<Utc>`]) since they are user-facing.
#[derive(Clone, Debug)]
pub struct ScheduledJobInfo {
    /// The name of the scheduled task.
    pub name: String,
    /// Human-readable schedule description (e.g., "every 30s", "cron: 0 */5 * * * *").
    pub schedule: String,
    /// Wall-clock time the job most recently fired, or `None` if it never has.
    pub last_run: Option<chrono::DateTime<chrono::Utc>>,
    /// Wall duration of the most recent completed tick (submit → completion).
    pub last_duration: Option<Duration>,
    /// The deadline the job currently holds, as wall-clock time — `Some` **iff
    /// a live driver holds one for it**. That is the invariant this field
    /// carries, and it is about the deadline, not about the fire: for a
    /// **paused** job the value is when the job *would* fire were it resumed;
    /// the cadence keeps advancing on the heap and each of those deadlines is
    /// re-armed instead of submitted, so the instant shown is real even though
    /// the fire is skipped.
    ///
    /// `None` means the job holds no deadline: a spent cron, a next fire that
    /// is not representable on the monotonic clock (an absurd interval or
    /// initial delay — logged at `WARN`), a job disabled by a tick-factory
    /// panic that consumed its deadline, an [`OverlapPolicy::Skip`](crate::OverlapPolicy::Skip)
    /// job **while its tick runs** (the deadline that fired is spent; the job
    /// is re-armed, and a fresh `next_run` published, when the tick completes),
    /// a deadline consumed by a submission that never ran (the pool was closed),
    /// **and every job once the driver has stopped** — cancelled or stopped by a
    /// closed pool, the driver clears every published deadline on its way out,
    /// because nothing is left that could fire one. A job with a *recomputable*
    /// schedule is revived by [`SchedulerHandle::resume`](crate::SchedulerHandle::resume)
    /// (which re-arms it from now); one whose schedule is spent stays `None`
    /// and `resume` reports `false`.
    pub next_run: Option<chrono::DateTime<chrono::Utc>>,
    /// Number of ticks whose body actually ran (scheduled and trigger-now).
    /// Ticks suppressed by a skip predicate count in [`skip_count`](Self::skip_count) instead.
    pub run_count: u64,
    /// Number of ticks suppressed by the job's skip predicate
    /// (`#[scheduled(skip_if = "...")]` / [`ScheduledTaskDef::with_skip_if`](crate::ScheduledTaskDef::with_skip_if)).
    pub skip_count: u64,
    /// Number of panics attributed to this job: tick *bodies* that panicked
    /// (contained by the pool) plus tick *factory* panics — the user closure
    /// raising while the driver builds the tick, which also disables the job
    /// (see [`paused`](Self::paused)).
    pub panic_count: u64,
    /// Whether the job is currently paused: explicitly via
    /// [`SchedulerHandle::pause`](crate::SchedulerHandle::pause), or
    /// automatically because its tick factory panicked (a construction failure
    /// repeats on every fire, so the driver disables the job instead of looping
    /// on it). Either way the job never fires while this is set, and
    /// [`SchedulerHandle::resume`](crate::SchedulerHandle::resume) is the way
    /// back — keeping the deadline the job still holds, or re-arming it from
    /// now when it holds none. Pair this with
    /// [`next_run`](Self::next_run): `paused` + `next_run: None` is a job that
    /// is both stopped and off the clock.
    pub paused: bool,
}

impl ScheduledJobInfo {
    /// Create a job info entry with zeroed stats.
    pub fn new(name: impl Into<String>, schedule: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            schedule: schedule.into(),
            last_run: None,
            last_duration: None,
            next_run: None,
            run_count: 0,
            skip_count: 0,
            panic_count: 0,
            paused: false,
        }
    }
}

/// Registry of scheduled jobs, queryable at runtime.
///
/// Provided as a bean by the [`Scheduler`](crate::Scheduler) plugin — inject it
/// via `#[inject]` to list registered jobs at runtime (e.g., for admin endpoints).
///
/// # Example
///
/// ```ignore
/// #[controller(path = "/admin", state = Services)]
/// pub struct AdminController {
///     #[inject] jobs: ScheduledJobRegistry,
/// }
///
/// #[routes]
/// impl AdminController {
///     #[get("/jobs")]
///     async fn list_jobs(&self) -> Json<Vec<ScheduledJobInfo>> {
///         Json(self.jobs.list_jobs())
///     }
/// }
/// ```
#[derive(Clone)]
pub struct ScheduledJobRegistry {
    inner: Arc<Mutex<Vec<ScheduledJobInfo>>>,
    /// The jobs of an app no driver runs (an in-process start), for the
    /// `testing` feature to fire by hand — see the `manual` module.
    pub(crate) manual: manual::ManualSlot,
}

impl ScheduledJobRegistry {
    /// Create a new empty job registry.
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(Vec::new())),
            manual: manual::ManualSlot::default(),
        }
    }

    /// The jobs left undriven by an in-process start, converted on first use.
    #[cfg(feature = "testing")]
    pub(crate) fn manual_jobs(&self) -> Result<Arc<manual::ManualJobs>, manual::Unavailable> {
        self.manual.jobs(self)
    }

    /// Register a job in the registry.
    pub fn register(&self, info: ScheduledJobInfo) {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(info);
    }

    /// List all registered jobs (a snapshot of their current stats).
    pub fn list_jobs(&self) -> Vec<ScheduledJobInfo> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Snapshot of a single job by name.
    pub fn job(&self, name: &str) -> Option<ScheduledJobInfo> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|i| i.name == name)
            .cloned()
    }

    /// Insert a bare entry for `name` if none exists yet (idempotent).
    pub(crate) fn upsert(&self, name: &str, schedule: &str) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !g.iter().any(|i| i.name == name) {
            g.push(ScheduledJobInfo::new(name, schedule));
        }
    }

    /// Mutate the entry named `name` in place (no-op if absent). Used by the
    /// driver to keep runtime stats current.
    #[doc(hidden)] // pub for tests only; not part of the public API
    pub fn update_job(&self, name: &str, f: impl FnOnce(&mut ScheduledJobInfo)) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(info) = g.iter_mut().find(|i| i.name == name) {
            f(info);
        }
    }
}

impl Default for ScheduledJobRegistry {
    fn default() -> Self {
        Self::new()
    }
}
