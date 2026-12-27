//! [`AppBuilderSchedulerExt`] — dynamic task registration on [`AppBuilder`].

use r2e_core::builder::{ScheduledTaskMarker, TaskRegistryHandle};
use r2e_core::{AppBuilder, BeanContext};

use crate::types::ScheduledTaskDef;

/// Extension trait for `AppBuilder` to register scheduled tasks dynamically —
/// the runtime counterpart of `#[scheduled]` for tasks whose set is only known
/// at startup (e.g. driven by configuration).
///
/// Requires `.plugin(Scheduler)` before `build_state()`; tasks registered here
/// are started by the scheduler's serve hook alongside `#[scheduled]` tasks
/// (and show up in [`ScheduledJobRegistry`](crate::ScheduledJobRegistry)).
/// Registration must happen before `serve()` — the task registry is drained
/// once at serve time.
///
/// # Example
///
/// ```ignore
/// use r2e_scheduler::{AppBuilderSchedulerExt, ScheduledTaskDef, Scheduler};
///
/// let app = AppBuilder::new()
///     .plugin(Scheduler)
///     .provide(sync_service.clone())
///     .build_state()
///     .await;
///
/// // e.g. one sync task per configured source
/// let app = sources.iter().fold(app, |app, source| {
///     let svc = sync_service.clone();
///     let source = source.clone();
///     app.schedule_task(ScheduledTaskDef::new(
///         format!("sync_{}", source.name),
///         source.schedule.clone(), // ScheduleConfig, e.g. from #[config(...)]
///         svc,
///         move |svc| {
///             let source = source.clone();
///             async move { svc.sync(&source).await }
///         },
///     ))
/// });
/// ```
pub trait AppBuilderSchedulerExt: Sized {
    /// Register a single dynamic scheduled task.
    ///
    /// # Panics
    ///
    /// Panics if the [`Scheduler`](crate::Scheduler) plugin was not installed
    /// before `build_state()`.
    fn schedule_task<T: Clone + Send + Sync + 'static>(self, task: ScheduledTaskDef<T>) -> Self {
        self.schedule_tasks([task])
    }

    /// Register a batch of dynamic scheduled tasks.
    ///
    /// # Panics
    ///
    /// Panics if the [`Scheduler`](crate::Scheduler) plugin was not installed
    /// before `build_state()`.
    fn schedule_tasks<T: Clone + Send + Sync + 'static>(
        self,
        tasks: impl IntoIterator<Item = ScheduledTaskDef<T>>,
    ) -> Self;

    /// Register a single dynamic scheduled task built from the resolved bean
    /// graph — the closure receives the [`BeanContext`] so task state can be
    /// pulled by type instead of threaded through a `let` at the call site.
    ///
    /// ```ignore
    /// app.schedule_task_with(|ctx| ScheduledTaskDef::new(
    ///     "sync_users",
    ///     "5m".parse().unwrap(),
    ///     ctx.get::<SyncService>(),
    ///     |svc| async move { svc.sync().await },
    /// ))
    /// ```
    ///
    /// # Panics
    ///
    /// Panics if the [`Scheduler`](crate::Scheduler) plugin was not installed
    /// before `build_state()`, or if the closure requests a bean that is not in
    /// the graph (`BeanContext::get` panics; use `try_get` for optional beans).
    fn schedule_task_with<T, F>(self, build: F) -> Self
    where
        T: Clone + Send + Sync + 'static,
        F: FnOnce(&BeanContext) -> ScheduledTaskDef<T>,
    {
        self.schedule_tasks_with(move |ctx| [build(ctx)])
    }

    /// Register a batch of dynamic scheduled tasks built from the resolved
    /// bean graph — the config-driven case in one call:
    ///
    /// ```ignore
    /// app.schedule_tasks_with(|ctx| {
    ///     let svc = ctx.get::<SyncService>();
    ///     sources
    ///         .iter()
    ///         .map(|source| {
    ///             let source = source.clone();
    ///             ScheduledTaskDef::new(
    ///                 format!("sync_{}", source.name),
    ///                 source.schedule.clone(),
    ///                 svc.clone(),
    ///                 move |svc| {
    ///                     let source = source.clone();
    ///                     async move { svc.sync(&source).await }
    ///                 },
    ///             )
    ///         })
    ///         .collect::<Vec<_>>()
    /// })
    /// ```
    ///
    /// # Panics
    ///
    /// Same conditions as [`schedule_task_with`](Self::schedule_task_with).
    fn schedule_tasks_with<T, I, F>(self, build: F) -> Self
    where
        T: Clone + Send + Sync + 'static,
        I: IntoIterator<Item = ScheduledTaskDef<T>>,
        F: FnOnce(&BeanContext) -> I;
}

impl<S: Clone + Send + Sync + 'static> AppBuilderSchedulerExt for AppBuilder<S> {
    fn schedule_tasks<T: Clone + Send + Sync + 'static>(
        self,
        tasks: impl IntoIterator<Item = ScheduledTaskDef<T>>,
    ) -> Self {
        let registry = self
            .get_plugin_data::<TaskRegistryHandle>()
            .expect(
                "Scheduler not installed. Add `.plugin(Scheduler)` before build_state() to register dynamic scheduled tasks.",
            )
            .clone();

        let boxed: Vec<_> = tasks
            .into_iter()
            .map(ScheduledTaskDef::into_boxed_any)
            .collect();
        registry.add_boxed_for::<ScheduledTaskMarker>(boxed);

        self
    }

    fn schedule_tasks_with<T, I, F>(self, build: F) -> Self
    where
        T: Clone + Send + Sync + 'static,
        I: IntoIterator<Item = ScheduledTaskDef<T>>,
        F: FnOnce(&BeanContext) -> I,
    {
        let tasks: Vec<_> = build(self.bean_context()).into_iter().collect();
        self.schedule_tasks(tasks)
    }
}
