//! Shutdown task lanes, roots, sync-hook cell, and bounded drain helpers.
//!
//! Co-locates every shutdown primitive used by `AppBuilder`, `PreparedApp`,
//! and `RunningApp` with unified lock-poison recovery.

use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::rt::CancelToken;

/// Label used for tracked tasks registered through the unnamed
/// [`ServeContext::track`](super::ServeContext::track).
pub(super) const UNNAMED_TRACKED_TASK: &str = "<unnamed>";

/// A tracked task handle plus the name shutdown diagnostics report it under.
pub(super) struct TrackedHandle {
    /// Human-readable name of the task, from `track_named` /
    /// `spawn_service`'s component type name. [`UNNAMED_TRACKED_TASK`] when
    /// the caller did not give one.
    pub(super) label: &'static str,
    pub(super) handle: crate::rt::JobHandle<()>,
}

/// Shared collection of JobHandles awaited after the HTTP drain: services
/// spawned via [`AppBuilder::spawn_service`](super::AppBuilder::spawn_service)
/// and serve-hook tasks registered through [`ServeContext::track`](super::ServeContext::track).
/// Shutdown awaits their completion, each handle bounded on its own by
/// `shutdown_grace_period`, before returning.
#[derive(Clone, Default)]
pub(super) struct ServiceHandles(Arc<Mutex<Vec<TrackedHandle>>>);

impl ServiceHandles {
    /// Spawn `fut` as a tracked task that **owns the bean graph while it
    /// runs**, under the diagnostic name `label`.
    pub(super) fn spawn_owning<F>(
        &self,
        label: &'static str,
        graph: Arc<crate::beans::BeanContext>,
        fut: F,
    ) where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        self.push(TrackedHandle {
            label,
            handle: crate::rt::spawn(async move {
                let _graph_keepalive = graph;
                fut.await;
            }),
        });
    }

    /// [`spawn_owning`](Self::spawn_owning) on the **control plane**.
    #[cfg(feature = "ws")]
    pub(super) fn spawn_owning_ctl<F>(
        &self,
        label: &'static str,
        graph: Arc<crate::beans::BeanContext>,
        fut: F,
    ) where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        self.push(TrackedHandle {
            label,
            handle: crate::rt::spawn_ctl(async move {
                let _graph_keepalive = graph;
                fut.await;
            }),
        });
    }

    fn push(&self, handle: TrackedHandle) {
        let mut handles = self.0.lock().unwrap_or_else(|e| e.into_inner());
        // Drop what has already finished. Services and serve-hook tasks are
        // registered once at boot, but WebSocket sessions push one handle per
        // connection: without this the vector would grow for the lifetime of
        // the process on a long-running server.
        handles.retain(|h| !h.handle.is_finished());
        handles.push(handle);
    }

    pub(super) fn drain(&self) -> Vec<TrackedHandle> {
        std::mem::take(&mut *self.0.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// Whether any tracked task is still running.
    pub(super) fn has_live(&self) -> bool {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|h| !h.handle.is_finished())
    }

    /// Abort every tracked task and clear the lane, returning how many were
    /// still running.
    pub(super) fn abort_all(&self) -> usize {
        let handles = self.drain();
        let mut aborted = 0;
        for h in handles {
            if !h.handle.is_finished() {
                aborted += 1;
                h.handle.abort();
            }
        }
        aborted
    }
}

/// One service on the **after-drain** lane: a [`StopPhase::AfterDrain`](crate::StopPhase::AfterDrain)
/// [`ServiceComponent`](crate::ServiceComponent).
pub(super) struct PostDrainEntry {
    /// [`stop_order`](crate::ServiceComponent::stop_order): lowest stops first.
    pub(super) order: i32,
    /// Diagnostic name (the component type name).
    pub(super) label: &'static str,
    /// This service's private token — a child of the [`PostDrainRoot`].
    pub(super) token: CancelToken,
    pub(super) handle: crate::rt::JobHandle<()>,
}

/// Shared collection of the `AfterDrain` services, stopped **after** the HTTP
/// drain and the tracked-handle join.
#[derive(Clone, Default)]
pub(super) struct PostDrainServices(Arc<Mutex<Vec<PostDrainEntry>>>);

impl PostDrainServices {
    /// Spawn `fut` as an after-drain service that **owns the bean graph while
    /// it runs**.
    pub(super) fn spawn_owning<F>(
        &self,
        label: &'static str,
        order: i32,
        graph: Arc<crate::beans::BeanContext>,
        token: CancelToken,
        fut: F,
    ) where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        let handle = crate::rt::spawn(async move {
            let _graph_keepalive = graph;
            fut.await;
        });
        let mut entries = self.0.lock().unwrap_or_else(|e| e.into_inner());
        entries.retain(|e| !e.handle.is_finished());
        entries.push(PostDrainEntry {
            order,
            label,
            token,
            handle,
        });
    }

    /// Take every entry, **sorted by `order`** (stable, so services sharing
    /// an order keep registration order).
    pub(super) fn drain(&self) -> Vec<PostDrainEntry> {
        let mut entries = std::mem::take(&mut *self.0.lock().unwrap_or_else(|e| e.into_inner()));
        entries.sort_by_key(|e| e.order);
        entries
    }

    /// Whether any after-drain service is still running.
    pub(super) fn has_live(&self) -> bool {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|e| !e.handle.is_finished())
    }

    /// Cancel and abort every after-drain service, returning how many were
    /// still running.
    pub(super) fn abort_all(&self) -> usize {
        let mut aborted = 0;
        for e in self.drain() {
            e.token.cancel();
            if !e.handle.is_finished() {
                aborted += 1;
                e.handle.abort();
            }
        }
        aborted
    }
}

/// Get-or-insert a cloneable value in the type-erased `plugin_data` map.
pub(super) fn plugin_data_or_default<D: Default + Clone + Send + Sync + 'static>(
    data: &mut HashMap<TypeId, Box<dyn Any + Send + Sync>>,
) -> D {
    data.entry(TypeId::of::<D>())
        .or_insert_with(|| Box::new(D::default()))
        .downcast_ref::<D>()
        .expect("plugin_data type mismatch")
        .clone()
}

/// Root of the **after-drain** service tokens, memoized in `plugin_data` like
/// [`ShutdownRoot`] — and deliberately *not* a child of it.
#[derive(Clone, Default)]
pub(super) struct PostDrainRoot(pub(super) CancelToken);

/// Get-or-insert the one [`PostDrainRoot`] for this app.
pub(super) fn post_drain_root(data: &mut HashMap<TypeId, Box<dyn Any + Send + Sync>>) -> CancelToken {
    plugin_data_or_default::<PostDrainRoot>(data).0
}

/// The app-scope shutdown token, created lazily and memoized in `plugin_data`.
#[derive(Clone, Default)]
pub(super) struct ShutdownRoot(pub(super) CancelToken);

/// Get-or-insert the one [`ShutdownRoot`] for this app.
pub(super) fn shutdown_root(data: &mut HashMap<TypeId, Box<dyn Any + Send + Sync>>) -> CancelToken {
    plugin_data_or_default::<ShutdownRoot>(data).0
}

/// The plugin sync shutdown hooks, as `PreparedApp` receives them.
pub(super) type SyncShutdownHooks = Vec<Box<dyn FnOnce() + Send>>;

/// Run-once holder for the plugin *sync* shutdown hooks.
#[derive(Clone)]
pub(super) struct PluginShutdownCell(Arc<Mutex<Option<SyncShutdownHooks>>>);

impl PluginShutdownCell {
    pub(super) fn new(hooks: SyncShutdownHooks) -> Self {
        Self(Arc::new(Mutex::new(Some(hooks))))
    }

    fn pop(&self) -> Option<Box<dyn FnOnce() + Send>> {
        let mut guard = self.0.lock().unwrap_or_else(|e| e.into_inner());
        match guard.as_mut() {
            Some(hooks) if !hooks.is_empty() => Some(hooks.remove(0)),
            _ => None,
        }
    }

    /// Whether any hook is still waiting to be fired.
    pub(super) fn is_pending(&self) -> bool {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|hooks| !hooks.is_empty())
    }

    pub(super) fn fire(&self) {
        while let Some(hook) = self.pop() {
            if let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(hook)) {
                let msg = crate::error::panic::panic_message(payload.as_ref());
                tracing::error!(panic = %msg, "plugin shutdown hook panicked; continuing shutdown");
            }
        }
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

/// Release the WebSocket session registry claimed at the start of this run.
#[cfg(feature = "ws")]
pub(super) fn disarm_ws_sessions(graph: &Arc<crate::beans::BeanContext>) {
    if let Some(sessions) = graph.try_get::<super::WsSessions>() {
        sessions.disarm();
    }
}

/// Await one `JobHandle` under an optional grace period, logging panics, join
/// errors, or grace-period overflows uniformly across shutdown lanes.
async fn join_bounded(
    handle: crate::rt::JobHandle<()>,
    grace: Option<Duration>,
    phase: &'static str,
    kind: &'static str,
    label: &'static str,
    order: Option<i32>,
) {
    let joined = match grace {
        Some(g) => crate::rt::timeout(g, handle).await.ok(),
        None => Some(handle.await),
    };
    match joined {
        Some(Ok(())) => {}
        Some(Err(e)) if e.is_panic() => {
            tracing::warn!(service = label, ?order, error = %e, "{kind} panicked");
        }
        Some(Err(e)) if e.is_cancelled() => {}
        Some(Err(e)) => {
            tracing::warn!(service = label, ?order, error = %e, "{kind} join error");
        }
        None => tracing::warn!(
            phase,
            service = label,
            ?order,
            grace_ms = grace.map(|g| g.as_millis() as u64),
            "shutdown_grace_period elapsed before this {kind} \
             finished; abandoning it and continuing shutdown"
        ),
    }
}

pub(super) async fn drain_tracked_handles(handles: &ServiceHandles, grace: Option<Duration>) {
    let handles = handles.drain();
    if handles.is_empty() {
        return;
    }
    tracing::info!(count = handles.len(), "Awaiting background tasks to finish");
    let mut set = crate::rt::JoinSet::new();
    for TrackedHandle { label, handle } in handles {
        set.spawn(join_bounded(
            handle,
            grace,
            "tracked-handle join",
            "background task",
            label,
            None,
        ));
    }
    while set.join_next().await.is_some() {}
}

/// Stop the [`AfterDrain`](crate::StopPhase::AfterDrain) services, **one at a
/// time** in `stop_order`.
pub(super) async fn stop_post_drain_services(
    lane: &PostDrainServices,
    root: &CancelToken,
    grace: Option<Duration>,
) {
    let entries = lane.drain();
    if !entries.is_empty() {
        tracing::info!(count = entries.len(), "Stopping after-drain services");
    }
    for PostDrainEntry {
        order,
        label,
        token,
        handle,
    } in entries
    {
        token.cancel();
        join_bounded(
            handle,
            grace,
            "after-drain service stop",
            "after-drain service",
            label,
            Some(order),
        )
        .await;
    }
    root.cancel();
}

/// Shared post-drain phase: stop `AfterDrain` services in `stop_order`, then
/// await plugin after-drain hooks (e.g. the executor pool drain).
pub(super) async fn finish_post_drain(
    lane: &PostDrainServices,
    root: &CancelToken,
    post_drain_async_hooks: Vec<crate::plugin::AsyncShutdownHook>,
    grace: Option<Duration>,
) {
    stop_post_drain_services(lane, root, grace).await;
    for hook in post_drain_async_hooks {
        hook().await;
    }
}

/// Wind down work already started by the serve hooks when the boot aborts.
pub(super) async fn abort_started_work(
    cancel: &CancelToken,
    plugin_hooks: &PluginShutdownCell,
    handles: &ServiceHandles,
    post_drain: &PostDrainServices,
    post_drain_root: &CancelToken,
    grace: Option<Duration>,
    reason: &'static str,
) {
    cancel.cancel();
    plugin_hooks.fire();
    drain_tracked_handles(handles, grace).await;
    stop_post_drain_services(post_drain, post_drain_root, grace).await;
    tracing::warn!(reason, "R2E boot aborted; background tasks wound down");
}
