# Lot Q2 — r2e-executor, r2e-scheduler

Baseline: run 46878474115 (2026-12-02).

| Crate | Before | After |
|---|---|---|
| r2e-executor | 8 missed + 1 timeout | 1 equivalent |
| r2e-scheduler | 6 missed + 3 timeouts | 1 unreachable + 3 timeouts (infinite loops) |
| **Total** | **14 + 4 T** | **2 classified + 3 T by construction** |

No production bug found.

Checked locally:
- `r2e-executor/src/lib.rs`, every mutant: 1 missed, 27 caught, 30 unviable.
- r2e-scheduler, every mutant matching the 6 baseline missed ones (9): 1 missed, 8 caught.

CI verification uses the labels `mutants:r2e-executor` and
`mutants:r2e-scheduler`.

## r2e-executor

| Mutant(s) | Test |
|---|---|
| `lib.rs:250` `==` → `!=` (`RunningGuard::drop` wakes the drain) | `executor::graceful_shutdown_wakes_on_the_last_job_alone` |
| `lib.rs:498` `max_concurrent` → 0, 1; `:503` `is_shut_down` → `true` | `executor::accessors_report_the_configuration_and_shutdown_state` |
| T `lib.rs:508` `shutdown` → `()` | `executor::shutdown_aborts_queued_submissions`, now bounded (see below) |
| `lib.rs:404` `report_scheduled_panic` → `()` | `panic::a_panic_caught_outside_a_job_reports_the_scheduled_origin` |
| `lib.rs:514` `shutdown_timeout` → `Default` | `shutdown_phase::the_plugin_drains_running_jobs_within_the_configured_timeout` |
| `lib.rs:574` delete `!` (disabled-plugin warning) | `shutdown_phase::an_enabled_plugin_does_not_warn_about_being_disabled` |

Notes:

- **Why `:250` `==` → `!=` survived.** `graceful_shutdown_drains_running_jobs`
  drains four jobs that end together. Under the mutant the drops at
  `prev = 4, 3, 2` still notify, and by the time the drain is polled the last
  job has also finished, so it reads `drain_count == 0` and returns. The new
  test runs a single job, so the only drop is the one that takes the count
  from 1 to 0. If that drop does not notify, the drain sits out its timeout.
- **Why `:508` timed out.** `shutdown_aborts_queued_submissions` awaited the
  queued job's handle without a bound. When `shutdown` is a no-op, that job
  waits for a permit forever. The await is now wrapped in a 2 s timeout, and
  the test also asserts that `try_submit` returns `RejectedError::Shutdown`.
- **`:514`.** The plugin's after-drain hook calls `shutdown()` when the
  timeout is zero and `shutdown_graceful(timeout)` otherwise. The test boots an
  app whose service submits a 300 ms job, then shuts it down. It asserts the job
  finished before `shutdown()` returned. With a zero timeout the pool is only
  closed and nothing waits.
- **`:574`.** The `!ctx.enabled()` check only gates a `warn!`. The test
  captures events while it builds an enabled plugin, and asserts that the
  warning is absent.

### Equivalent (1)

- `lib.rs:250` `&&` → `||`. The drop then also notifies when
  `prev == 1` before shutdown, or when `prev > 1` during shutdown.
  `notify_waiters` only wakes futures that already exist, and the drain loop
  re-reads `drain_count` after every wakeup. An extra notification therefore
  costs one loop iteration and nothing else.

## r2e-scheduler

| Mutant(s) | Test |
|---|---|
| `lib.rs:436` `==` → `!=` (`upsert`) | `driver_edge_test::next_run::the_driver_registers_every_job_with_its_schedule_and_deadline` |
| `lib.rs:876` `format_schedule` → `""`, `"xyzzy"` | same test (asserts both schedule strings) |
| `driver.rs:234` `>=` → `<` (`instant_to_datetime`) | same test (a 2 h deadline must project to ~2 h from now, not to "now") |
| `types.rs:380` `log_if_err` → `()` | `scheduler::types::scheduled_result_err_logs_the_task_and_error` |

The upsert mutant needed two jobs and a registry that starts empty. Every
existing driver test either uses a single job, or reads only the first job
the driver registered.

### Unreachable (1)

- `manual.rs:176`: the match guard `error.is_panic()` is replaced by `true` in
  `ManualJobs::run`. Both arms panic, and the guarded arm also counts a
  `panic_count`, so the two arms differ only for a `JoinError` that is not a
  panic. The pool never produces one for a scheduled job. A failing job is a
  panic, and so is a job abandoned in the queue at shutdown
  (`spawn_job` panics with "executor shut down while job was queued").
  Cancellation would require aborting the `JobHandle`, which `run` owns and
  never exposes. It would also happen if the runtime were torn down under a
  pending `run`, which drops `run` too.

### Timeouts by construction (3)

- `driver.rs:260` `<=` → `>` in `compute_next`. `while next > now` keeps
  adding the period to a future deadline until `Instant` overflows. That takes
  about 10^19 synchronous iterations with no await, so the driver task never
  yields.
- `driver.rs:285` `wait_until` → `()`, and `driver.rs:293` `next_command` →
  `None`. The driver's `select!` arm is then always ready, so the loop spins
  without ever reaching a pending await.

All three pin a runtime worker in a loop that never yields. A bounded test
cannot fail fast here: dropping the runtime at the end of the test waits for
that worker, so a failed assertion still hangs. cargo-mutants reports them as
timeouts (detected), not as missed.
