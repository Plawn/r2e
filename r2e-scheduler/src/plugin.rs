//! [`Scheduler`] plugin, [`SchedulerConfig`], and driver wiring.

use std::any::Any;
use std::future::Future;
use std::time::Duration;

use r2e_core::builder::{ScheduledTaskMarker, TaskRegistryHandle};
use r2e_core::plugin::{PluginBuildContext, PluginBuildError, PluginSetupContext};
use r2e_core::prelude::ConfigProperties;
use r2e_core::rt::{self, CancelToken};
use r2e_core::Plugin;
use r2e_executor::{ExecutorConfig, PoolExecutor};

use crate::driver::{jobs_driver, SchedulerCommands};
use crate::handle::SchedulerHandle;
use crate::manual;
use crate::registry::{ScheduledJobInfo, ScheduledJobRegistry};
use crate::types::extract_tasks;
use crate::format_schedule;

/// Scheduler plugin — provides `CancelToken` and `ScheduledJobRegistry`,
/// and installs the scheduler runtime.
///
/// Install this plugin **before** `build_state()` to:
/// - Provide a `CancelToken` bean for injection via `#[inject]`
/// - Provide a [`ScheduledJobRegistry`] bean for querying registered jobs
/// - Automatically set up the scheduler backend
///
/// This plugin provides **two** beans (`CancelToken` and
/// `ScheduledJobRegistry`) via a tuple `Provided` type.
///
/// # Requires the Executor plugin
///
/// Scheduled tick bodies run on the shared [`PoolExecutor`] (the Quarkus
/// model — one pool for background work), not inline in each job's timer loop.
/// The Scheduler therefore **requires** a `PoolExecutor` bean in the final
/// graph — install `.plugin(Executor)` (or any provider of `PoolExecutor`)
/// somewhere in the builder chain. This is enforced at compile time via the
/// plugin's `Deps`: a missing `PoolExecutor` is a guided compile error at
/// `build_state()`, not a runtime failure. Running ticks on the pool also means
/// a panicking tick body is contained in its pool job — the pool reports it
/// once (one `r2e::panic` line + the app's `on_panic` hook, with
/// `PanicOrigin::Scheduled`) and the driver keeps ticking every job instead of
/// dying.
///
/// # Example
///
/// ```ignore
/// use r2e_scheduler::Scheduler;
/// use r2e_executor::Executor;
///
/// AppBuilder::new()
///     .plugin(Scheduler)  // Before build_state()!
///     .plugin(Executor)   // Required: scheduled ticks run on the shared pool
///     .build_state()
///     .await
///     .register_controller::<ScheduledJobs>()
///     .serve("0.0.0.0:3000")
/// ```
///
/// In controllers, inject the token or job registry directly:
///
/// ```ignore
/// #[controller(state = Services)]
/// pub struct MyController {
///     #[inject] cancel: CancelToken,
///     #[inject] jobs: ScheduledJobRegistry,
/// }
/// ```
///
/// Or extract the `SchedulerHandle` as a handler parameter:
///
/// ```ignore
/// #[get("/status")]
/// async fn status(&self, scheduler: SchedulerHandle) -> Json<bool> {
///     Json(scheduler.is_cancelled())
/// }
/// ```
pub struct Scheduler;

/// Typed configuration for the [`Scheduler`] plugin, read from the `scheduler.*`
/// YAML section.
///
/// Every field is optional. `executor` selects which pool ticks run on:
/// - `"shared"` (default) — the app-wide [`PoolExecutor`] from the `Executor`
///   plugin (resolved via the plugin's `Deps`).
/// - `"dedicated"` — a private pool sized by the keys below, so scheduled work
///   never contends with other background jobs. The sizing keys are used **only**
///   in dedicated mode (ignored under `shared`) and mirror `ExecutorConfig`.
///
/// An unrecognized `executor` value is a boot panic.
///
/// ```yaml
/// scheduler:
///   enabled: true            # standard <prefix>.enabled gate (see below)
///   executor: dedicated
///   max-concurrent: 8        # dedicated only
///   queue-capacity: 256      # dedicated only
///   shutdown-timeout: 10s    # dedicated only
/// ```
///
/// Because [`CONFIG_PREFIX`](Scheduler) is `Some("scheduler")`, the standard
/// `scheduler.enabled = false` gate applies: the plugin's surface effects
/// (starting tasks) are skipped, while its provided beans remain in the graph.
#[derive(ConfigProperties, Clone, Debug, Default)]
pub struct SchedulerConfig {
    /// Pool selection: `"shared"` (default) or `"dedicated"`.
    #[config(key = "executor")]
    pub executor: Option<String>,
    /// Dedicated-pool max concurrency (mirrors `ExecutorConfig::max_concurrent`).
    #[config(key = "max-concurrent")]
    pub max_concurrent: Option<u64>,
    /// Dedicated-pool queue capacity (mirrors `ExecutorConfig::queue_capacity`).
    #[config(key = "queue-capacity")]
    pub queue_capacity: Option<u64>,
    /// Dedicated-pool graceful-shutdown timeout (mirrors `ExecutorConfig::shutdown_timeout`).
    #[config(key = "shutdown-timeout")]
    pub shutdown_timeout: Option<Duration>,
}

impl Plugin for Scheduler {
    type Provided = (CancelToken, ScheduledJobRegistry);
    // `PoolExecutor` stays a hard `Deps` requirement even when the config
    // selects a dedicated pool — a type-level requirement cannot be made
    // config-conditional. In dedicated mode the shared pool is simply not used
    // to run ticks (a private pool is built instead).
    type Deps = (PoolExecutor,);
    type Config = SchedulerConfig;
    type Controllers = ();
    const CONFIG_PREFIX: Option<&'static str> = Some("scheduler");

    fn setup(&mut self, ctx: &mut PluginSetupContext) {
        // The task registry must exist while controllers/beans register their
        // `#[scheduled]` methods, even when `scheduler.enabled = false` (tasks
        // are collected but never started then) — so it is stored here, not as
        // an enabled-gated build effect.
        ctx.store_data(TaskRegistryHandle::new());
    }

    async fn build(
        self,
        (shared_executor,): Self::Deps,
        config: Option<Self::Config>,
        ctx: &mut PluginBuildContext,
    ) -> Result<Self::Provided, PluginBuildError> {
        let token = CancelToken::new();
        let job_registry = ScheduledJobRegistry::new();

        // Resolve which pool ticks run on. Dedicated mode builds a private pool
        // and registers its own graceful drain — that drain intentionally
        // captures the pool it just built (nothing else owns it; it is not a
        // bean, so there is no graph copy to prefer).
        let executor = resolve_executor(config, shared_executor, ctx)?;

        // Cleanup lane: cancelling the scheduler is disposal, not surface, so it
        // survives `scheduler.enabled = false`. It resolves the token through
        // the graph handle for the same reason the serve hook does (below) — a
        // pinned `CancelToken` is the one the app can observe.
        let graph = ctx.graph();
        let built_token = token.clone();
        ctx.on_shutdown(move || {
            graph.bean::<CancelToken>().unwrap_or(built_token).cancel();
        });

        // Surface lane: the handle extension and the driver start. Both are
        // registered from `after_build` so the token and registry they use are
        // the ones the GRAPH exposes, not the instances this `build` just made.
        // Under a partial pin (`override_bean(ScheduledJobRegistry::new())` in a
        // test) the plugin still runs and still provides its own values, but the
        // graph — and therefore every reader — sees the pinned ones; a captured
        // instance would leave the driver writing job stats nobody can read.
        // Falling back to the built value keeps this total: `try_get` can only
        // miss if the projection was dropped, in which case ours is all there is.
        let fallback_token = token.clone();
        let fallback_registry = job_registry.clone();
        ctx.after_build(move |dctx| {
            let token = dctx
                .bean_context()
                .try_get::<CancelToken>()
                .unwrap_or(fallback_token);
            let registry = dctx
                .bean_context()
                .try_get::<ScheduledJobRegistry>()
                .unwrap_or(fallback_registry);

            // Runtime command channel: sender lives on the handle (extension),
            // receiver moves straight into the serve hook. Built here so the
            // handle's token is the same one the driver waits on.
            let (handle, commands) = SchedulerHandle::channel(token.clone());

            // An in-process start (`TestApp::boot`) never runs the serve hook
            // below, so nothing would ever reach the collected tasks. Leave
            // them — and the pool ticks run on — on the registry bean, where
            // `testing::SchedulerTestExt` fires them one tick at a time. The
            // task registry is shared plugin data: borrow a clone and put it
            // back for the serve hook and the controllers still to register.
            if let Some(tasks) = dctx.take_data::<TaskRegistryHandle>() {
                dctx.store_data(tasks.clone());
                registry.manual.set(manual::ManualState::Dormant {
                    tasks,
                    executor: executor.clone(),
                });
            }
            dctx.add_layer(Box::new(move |router| {
                router.layer(r2e_core::http::Extension(handle))
            }));

            // Start scheduled tasks at serve time. Drains only scheduler-owned
            // tasks from the shared registry so hooks for other subsystems
            // don't see them. The driver goes through `ServeContext::track`,
            // never a bare spawn: tracked tasks own a clone of the bean graph
            // while they run (so a tick resolving a `GraphHandle` always sees a
            // live graph) and the framework cancels + drains them on every exit
            // path, including a boot aborted by a later startup hook.
            dctx.on_serve(move |serve_ctx| {
                // The driver owns the jobs from here on.
                registry.manual.set(manual::ManualState::Driven);
                let tasks = serve_ctx.task_registry().take_of::<ScheduledTaskMarker>();
                if let Some(driver) = scheduled_tasks_driver(
                    tasks,
                    token,
                    serve_ctx.shutdown_token(),
                    registry,
                    executor,
                    commands,
                ) {
                    serve_ctx.track_named("scheduler driver", driver);
                }
            });
        });

        Ok((token, job_registry))
    }
}

/// Resolve the [`PoolExecutor`] scheduled ticks run on from the `scheduler.*`
/// config: the shared pool (default) or a private, dedicated pool.
///
/// An unrecognized `executor` value fails the boot, consistent with plugin
/// config validation style.
fn resolve_executor(
    config: Option<SchedulerConfig>,
    shared: PoolExecutor,
    ctx: &mut PluginBuildContext,
) -> Result<PoolExecutor, PluginBuildError> {
    let config = config.unwrap_or_default();
    Ok(match config.executor.as_deref() {
        None | Some("shared") => shared,
        Some("dedicated") => {
            let defaults = ExecutorConfig::default();
            let exec_config = ExecutorConfig {
                max_concurrent: config.max_concurrent.unwrap_or(defaults.max_concurrent),
                queue_capacity: config.queue_capacity.unwrap_or(defaults.queue_capacity),
                shutdown_timeout: config.shutdown_timeout.unwrap_or(defaults.shutdown_timeout),
            };
            // Same app-wide `on_panic` slot as the shared pool: a tick panic on
            // the private pool must still reach the hook.
            let pool = PoolExecutor::with_panic_hook_slot(exec_config, ctx.panic_hook_slot());
            // Share the exact post-drain shutdown hook with the `Executor` plugin (#1071).
            pool.register_shutdown_drain(ctx);
            pool
        }
        Some(other) => {
            return Err(format!(
                "Invalid `scheduler.executor` value {other:?}: expected \"shared\" or \"dedicated\""
            )
            .into())
        }
    })
}

/// Build the driver future for the scheduled tasks collected at registration.
///
/// Returns `None` when there is nothing to schedule, so the caller tracks a
/// task only when one is warranted (an empty driver would still hold the graph
/// alive until shutdown).
fn scheduled_tasks_driver(
    boxed_tasks: Vec<Box<dyn Any + Send>>,
    token: CancelToken,
    app_shutdown: CancelToken,
    job_registry: ScheduledJobRegistry,
    executor: PoolExecutor,
    commands: SchedulerCommands,
) -> Option<impl Future<Output = ()> + Send + 'static> {
    let tasks = extract_tasks(boxed_tasks);
    if tasks.is_empty() {
        return None;
    }

    // Populate the job registry with task metadata before conversion. The
    // driver then keeps the runtime stats on these entries current.
    for task in &tasks {
        job_registry.register(ScheduledJobInfo::new(
            task.name().to_string(),
            format_schedule(task.schedule()),
        ));
    }

    // Bind the count to a plain statement: `tracing::info!(field = expr, …)`
    // evaluates `expr` inside a macro-internal region that coverage tooling
    // does not attribute to this line even when executed.
    let count = tasks.len();
    tracing::info!(count, "Starting scheduled tasks");
    let jobs: Vec<_> = tasks.into_iter().map(|t| t.into_job()).collect();
    let driver = jobs_driver(jobs, token.clone(), executor, job_registry, commands);

    // Two independent signals must stop this driver, so the wrapper relays one
    // into the other:
    //
    // - the scheduler's OWN token (a bean: the plugin's sync shutdown hook
    //   cancels it early in the shutdown sequence, and application code can
    //   cancel it directly). It is what `jobs_driver` waits on;
    // - the APP shutdown token, cancelled on every exit of `run()` — including
    //   the ones no hook survives: a panic unwinding out of the serving
    //   lifecycle, or the whole `run()` future being dropped by an `r2e dev`
    //   hot patch. Without the relay the driver would keep ticking (and keep
    //   the previous cycle's bean graph alive) with nobody left to stop it.
    //
    // The relay branch is disarmed after it fires: `cancelled()` stays ready
    // forever, and the driver still has to be polled to completion while it
    // drains its in-flight ticks.
    Some(async move {
        let driver = driver;
        rt::pin!(driver);
        let mut relayed = false;
        loop {
            rt::select! {
                _ = &mut driver => break,
                _ = app_shutdown.cancelled(), if !relayed => {
                    relayed = true;
                    token.cancel();
                }
            }
        }
    })
}
