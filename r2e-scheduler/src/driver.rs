//! The single-driver scheduler runtime.
//!
//! Instead of spawning one Tokio task per schedule, the scheduler spawns
//! exactly ONE driver task ([`jobs_driver`]) that owns every schedule. The
//! driver keeps a min-heap of next-fire deadlines; when the earliest deadline
//! is reached it submits the due tick bodies to the shared
//! [`PoolExecutor`](r2e_executor::PoolExecutor) and tracks the resulting
//! handles in a [`FuturesUnordered`].
//!
//! Re-arming depends on each job's [`OverlapPolicy`]:
//! - [`Skip`](OverlapPolicy::Skip): a job is re-armed only when its own tick
//!   completes, so per-job ticks never overlap while different jobs still run
//!   concurrently.
//! - [`Concurrent`](OverlapPolicy::Concurrent): a job is re-armed at *fire*
//!   time (the next deadline is pushed back before the tick is even submitted),
//!   so a slow tick never holds back the following one — ticks may overlap.
//!
//! The driver also accepts runtime [`Command`]s (pause / resume / trigger-now)
//! and keeps the [`ScheduledJobRegistry`](crate::ScheduledJobRegistry) stats
//! current (run count, last/next run, last duration, panic count, paused flag).

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use futures_util::stream::FuturesUnordered;
use futures_util::StreamExt;

use r2e_core::rt::sync::{mpsc, oneshot};
use r2e_core::rt::{self, CancelToken, Instant, JoinError};
use r2e_executor::PoolExecutor;

use crate::types::{OverlapPolicy, ScheduleConfig, ScheduledJob, SkipFn};
use crate::ScheduledJobRegistry;

/// A runtime control command delivered to the driver via [`SchedulerHandle`].
///
/// Each command carries a oneshot reply channel; the boolean answer reports
/// whether the command applied. `false` covers more than an undelivered
/// command: an unknown job name, a driver that is shutting down (every command
/// dequeued after cancellation is refused), a `TriggerNow` on a `Skip` job with
/// a tick already in flight, on a closed executor pool, or whose tick factory
/// panicked, and a `Resume` of a schedule that can never fire again. The
/// per-command contract is documented on [`SchedulerHandle`], which is the
/// authority; keep the two in step.
pub(crate) enum Command {
    /// Stop firing a job on its schedule (its cadence still advances silently).
    Pause {
        name: String,
        reply: oneshot::Sender<bool>,
    },
    /// Resume a previously paused job.
    Resume {
        name: String,
        reply: oneshot::Sender<bool>,
    },
    /// Fire a job once, immediately, out of band (even when paused).
    TriggerNow {
        name: String,
        reply: oneshot::Sender<bool>,
    },
}

/// The receiving end of the runtime command channel, handed to [`start_jobs`].
///
/// Created by the [`Scheduler`](crate::Scheduler) plugin at install time and
/// threaded into the driver. Tests and direct `start_jobs` callers that don't
/// exercise runtime control use [`disconnected`](Self::disconnected), which
/// leaves the driver's command branch permanently inert.
pub struct SchedulerCommands {
    rx: Option<mpsc::Receiver<Command>>,
}

impl SchedulerCommands {
    /// Wrap a live command receiver.
    pub(crate) fn new(rx: mpsc::Receiver<Command>) -> Self {
        Self { rx: Some(rx) }
    }

    /// A handle that never delivers a command — the driver's command branch
    /// stays parked. For tests and direct `start_jobs` calls with no controller.
    pub fn disconnected() -> Self {
        Self { rx: None }
    }
}

/// Build the scheduler driver future for `jobs` — ONE future owning all
/// schedules: a min-heap of next-fire deadlines drives when each job's tick
/// body is submitted to `executor`.
///
/// This is the form the [`Scheduler`](crate::Scheduler) plugin uses: it hands
/// the future to `ServeContext::track`, which spawns it as a *tracked* task —
/// one that owns a clone of the bean graph while it runs and is drained (and
/// cancelled) by the framework on every exit path, including an aborted boot.
/// Spawning it any other way (see [`start_jobs`]) detaches it from both.
///
/// `registry` receives live stats updates (pass a fresh
/// [`ScheduledJobRegistry`] if you don't care). `commands` carries runtime
/// control; use [`SchedulerCommands::disconnected`] when none is wired.
///
/// Ticks run on the pool (not inline), so a panicking tick is contained in its
/// pool job and the driver keeps ticking. When the pool rejects a submission
/// (it has shut down), the driver stops — nothing can run anymore. On
/// cancellation the driver stops arming new ticks and then waits out the ones
/// already in flight before completing, so joining this future is enough to
/// know no scheduled work is still touching the app.
// Deliberately not an `async fn`: `Send + 'static` is part of the contract
// here — `ServeContext::track` requires it, and stating it in the signature
// makes "this future is trackable" a compile error to break, instead of
// something inferred at each call site.
#[allow(clippy::manual_async_fn)]
pub fn jobs_driver(
    jobs: Vec<ScheduledJob>,
    cancel: CancelToken,
    executor: PoolExecutor,
    registry: ScheduledJobRegistry,
    commands: SchedulerCommands,
) -> impl Future<Output = ()> + Send + 'static {
    async move {
        run_driver(jobs, cancel, executor, registry, commands).await;
    }
}

/// Spawn [`jobs_driver`] as a detached task.
///
/// Convenience for standalone drivers and tests: the caller owns the lifetime
/// through `cancel` and nothing else. The task is **not** tracked by the app —
/// it does not keep the bean graph alive and the framework will not drain it on
/// shutdown or on an aborted boot. Inside an R2E app, prefer building the
/// future with [`jobs_driver`] and handing it to `ServeContext::track` (what
/// the [`Scheduler`](crate::Scheduler) plugin does).
pub fn start_jobs(
    jobs: Vec<ScheduledJob>,
    cancel: CancelToken,
    executor: PoolExecutor,
    registry: ScheduledJobRegistry,
    commands: SchedulerCommands,
) {
    r2e_core::rt::spawn(jobs_driver(jobs, cancel, executor, registry, commands));
}

/// How a job computes its next fire time when it is re-armed.
///
/// `Clone` so `Resume` can PROBE the next fire without consuming it:
/// [`compute_next`] advances the interval anchor in place, and a probe must
/// leave the job exactly as it found it.
#[derive(Clone)]
enum Rearm {
    /// Fixed cadence with skip, anchored at the job's initial arming: `deadline`
    /// tracks the last scheduled fire time; the next fire is the smallest
    /// `deadline + k*period` strictly greater than "now" (reproduces tokio's
    /// [`MissedTickBehavior::Skip`](r2e_core::rt::MissedTickBehavior::Skip)).
    Interval { period: Duration, deadline: Instant },
    /// Cron schedule, parsed once at arming.
    Cron(Box<cron::Schedule>),
}

/// Per-job state retained by the driver.
struct JobRuntime {
    name: Arc<str>,
    run: Box<dyn Fn() -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>,
    /// Optional skip predicate evaluated at the start of every tick.
    skip: Option<SkipFn>,
    rearm: Rearm,
    overlap: OverlapPolicy,
    /// Paused jobs advance their cadence but never submit a scheduled tick.
    paused: bool,
    /// Number of ticks of this job currently running on the pool.
    in_flight: usize,
    /// How (and whether) a future fire is already accounted for.
    arm: ArmState,
}

/// Whether a job has a future fire accounted for — and, crucially, whether that
/// account is a fact or a promise.
///
/// This is what makes `Resume` a safe universal re-arm: it may push a deadline
/// only for a job in [`ArmState::Unarmed`]. Without the distinction, resuming a
/// job that was merely paused (its cadence keeps advancing on the heap) would
/// add a SECOND entry and the job would fire twice per period, for good.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ArmState {
    /// No deadline, and nothing running that would produce one. `Resume` may
    /// re-arm from now; `ScheduledJobInfo::next_run` reads `None`.
    Unarmed,
    /// A live heap entry: a fact. The job WILL fire at that instant unless it
    /// is paused, and `next_run` publishes it.
    Deadline,
    /// Armed by proxy: a `Skip` tick is in flight and its completion will call
    /// `arm_next`. A promise, not a fact — the re-arm yields a deadline only if
    /// the schedule still has one at completion time, so the job's deadline is
    /// consumed and `next_run` reads `None` for the duration of the tick.
    PendingRearm,
}

/// In-flight tick result: `(job index, re-arm on completion, wall duration,
/// skipped by predicate, join result)`.
type InFlight = FuturesUnordered<
    Pin<Box<dyn Future<Output = (usize, bool, Duration, bool, Result<(), JoinError>)> + Send>>,
>;

/// The next upcoming cron fire time as a runtime [`Instant`], or `None` if the
/// schedule has no further executions.
fn cron_next_instant(schedule: &cron::Schedule) -> Option<Instant> {
    let now_utc = Utc::now();
    let next = schedule.upcoming(Utc).next()?;
    let until = (next - now_utc).to_std().unwrap_or(Duration::ZERO);
    // `checked_add`: an occurrence far enough out to leave the monotonic
    // clock's range is treated as "no next occurrence" rather than a panic in
    // the driver loop.
    let Some(at) = Instant::now().checked_add(until) else {
        tracing::warn!(
            occurrence = %next,
            "Cron occurrence is beyond the monotonic clock's range; schedule exhausted"
        );
        return None;
    };
    Some(at)
}

/// Project a runtime [`Instant`] onto wall-clock time for user-facing stats.
fn instant_to_datetime(t: Instant) -> DateTime<Utc> {
    let now_inst = Instant::now();
    let now_utc = Utc::now();
    // `checked_add_signed`/`checked_sub_signed`: chrono's `+`/`-` PANIC when the
    // result leaves `DateTime<Utc>`'s range, and these projections are fed by
    // user-configured periods. A deadline that cannot be represented as a date
    // is reported as "now" — a stats artefact, never an unwind.
    if t >= now_inst {
        let d = chrono::Duration::from_std(t - now_inst).unwrap_or_default();
        now_utc.checked_add_signed(d).unwrap_or(now_utc)
    } else {
        let d = chrono::Duration::from_std(now_inst - t).unwrap_or_default();
        now_utc.checked_sub_signed(d).unwrap_or(now_utc)
    }
}

/// Advance a job's `rearm` state and return its next fire instant (`None` for an
/// exhausted cron schedule).
fn compute_next(rearm: &mut Rearm, now: Instant, name: &str) -> Option<Instant> {
    match rearm {
        Rearm::Interval { period, deadline } => {
            // `checked_add`, not `+`: `PositiveDuration` bounds the period from
            // below (non-zero) but not from above, so a configured period near
            // `u64::MAX` seconds would panic on overflow — inside the driver
            // loop, unwinding past the drain. An unrepresentable next fire is
            // treated like a spent cron: the job is simply never armed again.
            let Some(mut next) = deadline.checked_add(*period) else {
                tracing::warn!(
                    task = %name,
                    "Interval overflows the monotonic clock; schedule exhausted"
                );
                return None;
            };
            while next <= now {
                let Some(n) = next.checked_add(*period) else {
                    tracing::warn!(
                        task = %name,
                        "Interval overflows the monotonic clock; schedule exhausted"
                    );
                    return None;
                };
                next = n;
            }
            *deadline = next;
            Some(next)
        }
        Rearm::Cron(schedule) => match cron_next_instant(schedule) {
            Some(t) => Some(t),
            None => {
                tracing::warn!(task = %name, "No more upcoming cron executions");
                None
            }
        },
    }
}

/// Sleep until `deadline`, or park forever when the heap is empty.
async fn wait_until(deadline: Option<Instant>) {
    match deadline {
        Some(t) => rt::sleep_until(t).await,
        None => std::future::pending::<()>().await,
    }
}

/// Await the next command, or park forever when the channel is absent/closed.
async fn next_command(rx: &mut Option<mpsc::Receiver<Command>>) -> Option<Command> {
    match rx.as_mut() {
        Some(r) => r.recv().await,
        None => std::future::pending().await,
    }
}

/// A tick body ready to be submitted, plus the flag its skip predicate sets
/// when it suppresses the body.
type BuiltTick = (
    Pin<Box<dyn Future<Output = ()> + Send>>,
    Option<Arc<AtomicBool>>,
);

/// Outcome of one submission attempt.
///
/// Three cases, because two of them are *not* "stop the driver": only a closed
/// pool is terminal.
enum Submission {
    /// The tick is in flight and its completion is in `in_flight`.
    Submitted,
    /// The pool refuses new work — nothing can run anymore, so the driver stops
    /// (through the common drain).
    PoolClosed,
    /// The job's tick factory panicked **synchronously** (see [`build_tick`]).
    /// The job is disabled; the driver keeps running.
    FactoryPanicked,
}

/// Build the future for one tick — the part that runs **user code inline**.
///
/// `(runtime.run)()` and `(runtime.skip)()` are the closures built in
/// `ScheduledTaskDef::into_job`; calling them clones the task state and runs
/// whatever the user's closure body does before it returns its future. That all
/// happens on the driver's own stack, which is why the caller wraps this in
/// `catch_unwind`.
///
/// A job with a skip predicate evaluates it inside the pool job, before the
/// body: a `true` verdict suppresses the body and is recorded as a skip
/// (`skip_count`) instead of a run — `last_run`/`run_count` then move inside
/// the tick so they only reflect ticks whose body actually started.
fn build_tick(runtime: &JobRuntime, registry: &ScheduledJobRegistry) -> BuiltTick {
    let run_fut = (runtime.run)();
    match &runtime.skip {
        None => (run_fut, None),
        Some(skip) => {
            let skip_fut = skip();
            let flag = Arc::new(AtomicBool::new(false));
            let flag_in_tick = Arc::clone(&flag);
            let registry = registry.clone();
            let name = runtime.name.clone();
            let fut = Box::pin(async move {
                if skip_fut.await {
                    flag_in_tick.store(true, Ordering::Relaxed);
                    tracing::debug!(task = %name, "Scheduled tick skipped by skip predicate");
                    registry.update_job(&name, |i| i.skip_count += 1);
                } else {
                    registry.update_job(&name, |i| {
                        i.last_run = Some(Utc::now());
                        i.run_count += 1;
                    });
                    run_fut.await;
                }
            });
            (fut as Pin<Box<dyn Future<Output = ()> + Send>>, Some(flag))
        }
    }
}

/// Mutable state owned by the single scheduler driver task.
struct DriverState {
    runtimes: Vec<JobRuntime>,
    heap: BinaryHeap<Reverse<(Instant, usize)>>,
    executor: PoolExecutor,
    registry: ScheduledJobRegistry,
    in_flight: InFlight,
}

impl DriverState {
    fn new(
        jobs: Vec<ScheduledJob>,
        executor: PoolExecutor,
        registry: ScheduledJobRegistry,
    ) -> Self {
        let now = Instant::now();
        let mut runtimes: Vec<JobRuntime> = Vec::with_capacity(jobs.len());
        let mut heap: BinaryHeap<Reverse<(Instant, usize)>> = BinaryHeap::new();

        for job in jobs {
            let idx = runtimes.len();
            let (rearm, first): (Rearm, Option<Instant>) = match &job.schedule {
                // Fires immediately, matching tokio interval's immediate first tick.
                ScheduleConfig::Interval(period) => (
                    Rearm::Interval {
                        period: period.get(),
                        deadline: now,
                    },
                    Some(now),
                ),
                ScheduleConfig::IntervalWithDelay {
                    interval,
                    initial_delay,
                } => match now.checked_add(*initial_delay) {
                    Some(first) => (
                        Rearm::Interval {
                            period: interval.get(),
                            deadline: first,
                        },
                        Some(first),
                    ),
                    None => {
                        tracing::warn!(
                            task = %job.name,
                            "Initial delay overflows the monotonic clock; job never armed"
                        );
                        (
                            Rearm::Interval {
                                period: interval.get(),
                                deadline: now,
                            },
                            None,
                        )
                    }
                },
                ScheduleConfig::Cron(expr) => match expr.parse::<cron::Schedule>() {
                    Ok(schedule) => {
                        let first = cron_next_instant(&schedule);
                        (Rearm::Cron(Box::new(schedule)), first)
                    }
                    Err(e) => {
                        // Retire the job: log and skip without registering it.
                        tracing::error!(task = %job.name, error = %e, "Invalid cron expression");
                        continue;
                    }
                },
            };

            // Ensure the registry has an entry (idempotent: the plugin pre-registers
            // metadata; direct `start_jobs` callers get an entry auto-created here).
            registry.upsert(&job.name, &crate::format_schedule(&job.schedule));
            if let Some(t) = first {
                heap.push(Reverse((t, idx)));
                registry.update_job(&job.name, |i| i.next_run = Some(instant_to_datetime(t)));
            }
            runtimes.push(JobRuntime {
                name: job.name.into(),
                run: job.run,
                skip: job.skip,
                rearm,
                overlap: job.overlap,
                paused: false,
                in_flight: 0,
                arm: if first.is_some() {
                    ArmState::Deadline
                } else {
                    ArmState::Unarmed
                },
            });
        }

        Self {
            runtimes,
            heap,
            executor,
            registry,
            in_flight: FuturesUnordered::new(),
        }
    }

    /// Submit one tick of job `idx` to the pool and disable the job if its
    /// tick factory panicked. `rearm` records whether the tick's completion
    /// should re-arm the job (true only for `Skip` scheduled ticks).
    fn submit_tick(&mut self, idx: usize, rearm: bool) -> Submission {
        let start = Instant::now();
        // `AssertUnwindSafe` is sound here for the same reason as the plugin
        // shutdown cell: the closure borrows the job runtime and the registry
        // *immutably* and returns owned values. Nothing the driver relies on is
        // mutated inside the boundary, so a panic cannot leave the heap, the
        // in-flight set or the per-job counters half-updated.
        let built = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            build_tick(&self.runtimes[idx], &self.registry)
        }));
        let (fut, skipped_flag) = match built {
            Ok(built) => built,
            Err(payload) => {
                // Same seam as a tick-body panic: one `r2e::panic` line + the
                // app's `on_panic` hook (`PanicOrigin::Scheduled`). The warning
                // only adds what the report cannot say — the job is now disabled.
                self.executor
                    .report_scheduled_panic(&self.runtimes[idx].name, payload.as_ref());
                tracing::warn!(
                    task = %self.runtimes[idx].name,
                    "Scheduled tick factory panicked; disabling the job"
                );
                self.disable_after_factory_panic(idx);
                return Submission::FactoryPanicked;
            }
        };
        // Submitted with the task's name so the pool — the single reporter for a
        // job panic — tags the report `PanicOrigin::Scheduled { task }` and emits
        // the one `r2e::panic` line. The completion arm below only counts.
        match self.executor.submit_scheduled(&self.runtimes[idx].name, fut) {
            Ok(handle) => {
                self.runtimes[idx].in_flight += 1;
                // Skip-predicated jobs record last_run/run_count inside the tick
                // (only when the body actually runs); plain jobs record at submit.
                if skipped_flag.is_none() {
                    self.registry.update_job(&self.runtimes[idx].name, |i| {
                        i.last_run = Some(instant_to_datetime(start));
                        i.run_count += 1;
                    });
                }
                self.in_flight.push(Box::pin(async move {
                    let res = handle.await;
                    let skipped = skipped_flag.is_some_and(|f| f.load(Ordering::Relaxed));
                    (idx, rearm, start.elapsed(), skipped, res)
                }));
                Submission::Submitted
            }
            Err(_) => {
                tracing::info!("Executor shut down; stopping scheduler driver");
                Submission::PoolClosed
            }
        }
    }

    /// Disable a job whose tick factory panicked (see `ScheduledJobInfo::paused`).
    fn disable_after_factory_panic(&mut self, idx: usize) {
        self.runtimes[idx].paused = true;
        let unarmed = self.runtimes[idx].arm == ArmState::Unarmed;
        let name = self.runtimes[idx].name.clone();
        self.registry.update_job(&name, |i| {
            i.paused = true;
            i.panic_count += 1;
            if unarmed {
                i.next_run = None;
            }
        });
    }

    /// Push a job's next deadline onto the heap and mirror it into the registry.
    fn arm_next(&mut self, idx: usize, now: Instant) {
        let job = &mut self.runtimes[idx];
        let next = compute_next(&mut job.rearm, now, &job.name);
        if let Some(t) = next {
            self.heap.push(Reverse((t, idx)));
        }
        job.arm = if next.is_some() {
            ArmState::Deadline
        } else {
            ArmState::Unarmed
        };
        self.registry.update_job(&job.name, |i| {
            i.next_run = next.map(instant_to_datetime);
        });
    }

    /// Put a job that has no live deadline back on the clock, starting from now.
    fn rearm_from_now(&mut self, idx: usize) {
        let now = Instant::now();
        if let Rearm::Interval { deadline, .. } = &mut self.runtimes[idx].rearm {
            *deadline = now;
        }
        self.arm_next(idx, now);
    }

    /// Set/clear a job's paused flag. Returns `false` for an unknown job.
    fn set_paused(&mut self, name: &str, paused: bool) -> bool {
        match self.runtimes.iter_mut().find(|j| &*j.name == name) {
            Some(job) => {
                job.paused = paused;
                self.registry.update_job(name, |i| i.paused = paused);
                true
            }
            None => false,
        }
    }

    /// Process every due job on the heap. Returns `true` if the pool closed and
    /// the driver must stop.
    fn process_due(&mut self) -> bool {
        let now = Instant::now();
        while self.heap.peek().is_some_and(|Reverse((t, _))| *t <= now) {
            let Reverse((_, idx)) = self.heap.pop().unwrap();
            // Clearing `next_run` at the pop that spends the deadline is
            // truthful on every continuation (during `build_tick` and on
            // `PoolClosed`). Branches that keep the job on the clock republish
            // immediately via `arm_next`.
            self.runtimes[idx].arm = ArmState::Unarmed;
            self.registry.update_job(&self.runtimes[idx].name, |i| {
                i.next_run = None;
            });

            // Paused: advance cadence silently, never submit.
            if self.runtimes[idx].paused {
                self.arm_next(idx, now);
                continue;
            }

            match self.runtimes[idx].overlap {
                // Re-arm at fire time, then submit (completion won't re-arm).
                OverlapPolicy::Concurrent => {
                    self.arm_next(idx, now);
                    if matches!(self.submit_tick(idx, false), Submission::PoolClosed) {
                        return true;
                    }
                }
                OverlapPolicy::Skip => {
                    if self.runtimes[idx].in_flight > 0 {
                        // An out-of-band (trigger-now) tick is still running:
                        // skip this cadence tick but keep the schedule advancing.
                        self.arm_next(idx, now);
                    } else {
                        match self.submit_tick(idx, true) {
                            Submission::Submitted => {
                                self.runtimes[idx].arm = ArmState::PendingRearm;
                            }
                            Submission::PoolClosed => return true,
                            Submission::FactoryPanicked => {}
                        }
                    }
                }
            }
        }
        false
    }

    /// Record a completed tick and re-arm if needed.
    fn on_tick_complete(
        &mut self,
        idx: usize,
        rearm: bool,
        elapsed: Duration,
        skipped: bool,
        res: Result<(), JoinError>,
    ) {
        let panicked = res.as_ref().err().is_some_and(JoinError::is_panic);
        self.runtimes[idx].in_flight = self.runtimes[idx].in_flight.saturating_sub(1);
        self.registry.update_job(&self.runtimes[idx].name, |i| {
            if !skipped {
                i.last_duration = Some(elapsed);
            }
            if panicked {
                i.panic_count += 1;
            }
        });
        if rearm {
            self.arm_next(idx, Instant::now());
        }
    }

    /// Apply a runtime command. Returns `true` if `TriggerNow` found the pool
    /// closed and the driver must stop.
    fn handle_command(&mut self, cmd: Command) -> bool {
        match cmd {
            Command::Pause { name, reply } => {
                let ok = self.set_paused(&name, true);
                let _ = reply.send(ok);
                false
            }
            Command::Resume { name, reply } => {
                // Three states, three answers (`Deadline` -> true,
                // `PendingRearm` -> probe clone, `Unarmed` -> rearm_from_now).
                let ok = match self.runtimes.iter().position(|j| *j.name == *name) {
                    None => false,
                    Some(idx) => {
                        self.set_paused(&name, false);
                        match self.runtimes[idx].arm {
                            ArmState::Deadline => true,
                            ArmState::PendingRearm => {
                                let mut probe = self.runtimes[idx].rearm.clone();
                                compute_next(&mut probe, Instant::now(), &name).is_some()
                            }
                            ArmState::Unarmed => {
                                self.rearm_from_now(idx);
                                self.runtimes[idx].arm == ArmState::Deadline
                            }
                        }
                    }
                };
                let _ = reply.send(ok);
                false
            }
            Command::TriggerNow { name, reply } => {
                let mut pool_closed = false;
                let ok = match self.runtimes.iter().position(|j| *j.name == *name) {
                    None => false,
                    Some(idx)
                        if matches!(self.runtimes[idx].overlap, OverlapPolicy::Skip)
                            && self.runtimes[idx].in_flight > 0 =>
                    {
                        false
                    }
                    Some(idx) => match self.submit_tick(idx, false) {
                        Submission::Submitted => true,
                        Submission::PoolClosed => {
                            pool_closed = true;
                            false
                        }
                        Submission::FactoryPanicked => false,
                    },
                };
                let _ = reply.send(ok);
                pool_closed
            }
        }
    }

    fn clear_next_runs(&self) {
        for job in &self.runtimes {
            self.registry.update_job(&job.name, |i| {
                i.next_run = None;
            });
        }
    }
}

async fn run_driver(
    jobs: Vec<ScheduledJob>,
    cancel: CancelToken,
    executor: PoolExecutor,
    registry: ScheduledJobRegistry,
    commands: SchedulerCommands,
) {
    let mut state = DriverState::new(jobs, executor, registry);
    let mut command_rx = commands.rx;
    let count = state.runtimes.len();
    tracing::info!(count, "Scheduler driver started");

    // There is exactly one way out of this loop, and it is a `break 'driver`,
    // so every exit (cancellation or closed pool) runs the common drain below.
    'driver: loop {
        let next_deadline = state.heap.peek().map(|Reverse((t, _))| *t);

        rt::select! {
            // `biased`: cancellation is polled first so a queued command cannot
            // start brand-new work after cancellation has fired.
            biased;

            _ = cancel.cancelled() => {
                break 'driver;
            }
            _ = wait_until(next_deadline) => {
                if cancel.is_cancelled() || state.process_due() {
                    break 'driver;
                }
            }
            Some((idx, rearm, elapsed, skipped, res)) = state.in_flight.next(), if !state.in_flight.is_empty() => {
                state.on_tick_complete(idx, rearm, elapsed, skipped, res);
            }
            cmd = next_command(&mut command_rx) => {
                if cancel.is_cancelled() {
                    match cmd {
                        Some(Command::Pause { reply, .. })
                        | Some(Command::Resume { reply, .. })
                        | Some(Command::TriggerNow { reply, .. }) => {
                            let _ = reply.send(false);
                        }
                        None => command_rx = None,
                    }
                    continue 'driver;
                }
                match cmd {
                    Some(cmd) => {
                        if state.handle_command(cmd) {
                            break 'driver;
                        }
                    }
                    // Sender dropped: disable the branch so it can't busy-loop.
                    None => command_rx = None,
                }
            }
        }
    }

    // Close the command channel BEFORE draining so any tick calling a handle
    // method during drain fails fast instead of deadlocking.
    drop(command_rx.take());

    if !state.in_flight.is_empty() {
        tracing::debug!(
            count = state.in_flight.len(),
            "Draining in-flight scheduled ticks"
        );
        while state.in_flight.next().await.is_some() {}
    }

    state.clear_next_runs();
    tracing::info!(count, "Scheduler driver stopped");
}
