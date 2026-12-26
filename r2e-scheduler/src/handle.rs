//! [`SchedulerHandle`] — runtime control handle and Axum request extractor.

use r2e_core::http::extract::FromRequestParts;
use r2e_core::http::header::Parts;
use r2e_core::http::StatusCode;
use r2e_core::rt::sync::mpsc;
use r2e_core::rt::{self, CancelToken};

use crate::driver::{Command, SchedulerCommands};

/// Handle to the scheduler runtime.
///
/// Can be extracted as an Axum handler parameter to check scheduler status
/// or trigger cancellation.
///
/// # Example
///
/// ```ignore
/// #[get("/scheduler/status")]
/// async fn status(&self, scheduler: SchedulerHandle) -> Json<bool> {
///     Json(scheduler.is_cancelled())
/// }
/// ```
#[derive(Clone)]
pub struct SchedulerHandle {
    cancel: CancelToken,
    /// Command channel to the driver. `None` for handles built via
    /// [`new`](Self::new) without a driver (runtime control is then a no-op).
    commands: Option<mpsc::Sender<Command>>,
}

impl SchedulerHandle {
    /// Create a new scheduler handle from a cancellation token.
    ///
    /// This handle carries no command channel, so [`pause`](Self::pause),
    /// [`resume`](Self::resume), and [`trigger_now`](Self::trigger_now) all
    /// return `false`. The [`Scheduler`](crate::Scheduler) plugin installs a
    /// fully-wired handle.
    pub fn new(cancel: CancelToken) -> Self {
        Self {
            cancel,
            commands: None,
        }
    }

    /// Create a handle wired to the driver's command channel (plugin-internal).
    pub(crate) fn with_commands(cancel: CancelToken, commands: mpsc::Sender<Command>) -> Self {
        Self {
            cancel,
            commands: Some(commands),
        }
    }

    /// Build a handle paired with the [`SchedulerCommands`] receiver to hand to
    /// [`start_jobs`](crate::start_jobs).
    ///
    /// The [`Scheduler`](crate::Scheduler) plugin wires this automatically; reach
    /// for it only when driving [`start_jobs`](crate::start_jobs) manually and
    /// you want runtime control ([`pause`](Self::pause) /
    /// [`resume`](Self::resume) / [`trigger_now`](Self::trigger_now)) to work.
    pub fn channel(cancel: CancelToken) -> (SchedulerHandle, SchedulerCommands) {
        let (tx, rx) = mpsc::channel(64);
        (
            SchedulerHandle::with_commands(cancel, tx),
            SchedulerCommands::new(rx),
        )
    }

    /// Cancel the scheduler and all running tasks.
    pub fn cancel(&self) {
        self.cancel.cancel();
    }

    /// Check if the scheduler has been cancelled.
    pub fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }

    /// Get the underlying cancellation token.
    pub fn token(&self) -> CancelToken {
        self.cancel.clone()
    }

    /// Pause a scheduled job by name. A paused job keeps advancing its cadence
    /// but never fires until [`resume`](Self::resume)d — so an ordinary
    /// pause → resume costs the job no fire beyond the ones it slept through,
    /// and never doubles its cadence.
    ///
    /// Returns `false` if the job is unknown, this handle has no driver, or
    /// the scheduler is shutting down (see the note on
    /// [`trigger_now`](Self::trigger_now)).
    pub async fn pause(&self, name: &str) -> bool {
        self.send(|reply| Command::Pause {
            name: name.to_string(),
            reply,
        })
        .await
    }

    /// Resume a paused job by name.
    ///
    /// # The resume contract
    ///
    /// A paused job — by `pause`, or disabled by a tick-factory panic — never
    /// fires. `resume` replies `true` **iff the job can fire again, as far as
    /// the driver can tell when the command is handled**: it keeps its
    /// already-scheduled deadline when one is still armed; when one of its
    /// ticks is in flight and due to re-arm the job on completion, it reports
    /// whether the schedule still yields a next occurrence; otherwise it
    /// re-arms from now (interval: now + period; cron: the next matching slot)
    /// and reports the outcome. A schedule that can never fire again — spent or
    /// overflowed — stays unarmed and `resume` replies `false`.
    ///
    /// The in-flight answer is a snapshot, not a promise: a cron's final slot
    /// can pass between the reply and the tick's completion, and the job then
    /// ends unarmed with `next_run: None`. No implementation can rule that out
    /// — but the *end state* is always honest, and
    /// [`ScheduledJobInfo::next_run`](crate::ScheduledJobInfo::next_run) is the
    /// authority on it.
    ///
    /// Which side a factory panic lands on depends on where it happened, and
    /// the contract covers both without the caller having to know:
    /// [`OverlapPolicy::Concurrent`](crate::OverlapPolicy::Concurrent) and
    /// `trigger_now` panic without touching the cadence, so the job keeps
    /// whatever deadline it holds *if any* — the `Concurrent` one was pushed
    /// before the tick was built and is kept and honoured, while a
    /// `trigger_now` on a job that holds none (spent, overflowed, or a `Skip`
    /// job with its deadline in flight) is re-armed from now like any other
    /// unarmed job. [`OverlapPolicy::Skip`](crate::OverlapPolicy::Skip) panics
    /// with its deadline already consumed, so the job is re-armed one full
    /// period from the resume.
    ///
    /// `false` therefore means "no revival": either the name is unknown, this
    /// handle has no driver, the scheduler is shutting down (see the note on
    /// [`trigger_now`](Self::trigger_now)), or the schedule is spent — in the
    /// last case the paused flag is still cleared, there is simply nothing left
    /// to fire.
    pub async fn resume(&self, name: &str) -> bool {
        self.send(|reply| Command::Resume {
            name: name.to_string(),
            reply,
        })
        .await
    }

    /// Fire a job once, immediately and out of band — allowed even when the job
    /// is paused. The out-of-band tick does not disturb the regular schedule.
    ///
    /// Returns `false` whenever no tick was started — the job is unknown, this
    /// handle has no driver, the scheduler is shutting down (see below), the job
    /// uses [`OverlapPolicy::Skip`](crate::OverlapPolicy::Skip) and a tick is
    /// already in flight, the executor pool is closed (the driver answers first,
    /// then stops: nothing can run again), or the tick factory panicked
    /// (contained, and the job is disabled exactly as it would be on a cadence
    /// fire).
    ///
    /// # Once shutdown has started
    ///
    /// Every runtime command returns `false` from the moment the driver is
    /// cancelled, including a command that was already queued when cancellation
    /// happened: the driver polls cancellation with priority (`biased` select)
    /// and refuses any command it still dequeues afterwards, then closes the
    /// command channel before draining its in-flight ticks. So commands resolve
    /// immediately instead of blocking on a driver that will never answer, and
    /// `trigger_now` can never start a tick once shutdown began. Calling any of
    /// them from *inside* a tick body during shutdown is therefore safe: a
    /// no-op, never a deadlock.
    pub async fn trigger_now(&self, name: &str) -> bool {
        self.send(|reply| Command::TriggerNow {
            name: name.to_string(),
            reply,
        })
        .await
    }

    async fn send(&self, make: impl FnOnce(rt::sync::oneshot::Sender<bool>) -> Command) -> bool {
        let Some(tx) = &self.commands else {
            return false;
        };
        let (reply_tx, reply_rx) = rt::sync::oneshot::channel();
        if tx.send(make(reply_tx)).await.is_err() {
            return false;
        }
        reply_rx.await.unwrap_or(false)
    }
}

// Named bridge point (plan §5.3b): `SchedulerHandle` is a documented
// route-method parameter, and route-method parameters are extracted by the
// HTTP backend itself — not through `FromRequestPartsVia`. Reached through
// `r2e_core::http`'s re-exported names, never the backend crate directly.
impl<S: Send + Sync> FromRequestParts<S> for SchedulerHandle {
    type Rejection = (StatusCode, &'static str);

    async fn from_request_parts(
        parts: &mut Parts,
        _state: &S,
    ) -> Result<Self, Self::Rejection> {
        parts.extensions.get::<SchedulerHandle>().cloned().ok_or((
            StatusCode::INTERNAL_SERVER_ERROR,
            "Scheduler not installed. Add `.plugin(Scheduler)` before build_state().",
        ))
    }
}
