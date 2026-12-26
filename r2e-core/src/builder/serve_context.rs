//! Serve-time hook context ([`ServeContext`]) and [`ServeHook`].

use std::sync::Arc;

use crate::rt::CancelToken;

use super::shutdown::{ServiceHandles, UNNAMED_TRACKED_TASK};
use super::TaskRegistryHandle;

pub(crate) use crate::runtime::listener::ReleaseGuard;
pub use crate::runtime::listener::{BoundListener, HandoverIncoming};

/// A serve hook, called when the server starts. Receives a [`ServeContext`]
/// tying the hook into the app's shutdown sequence.
///
/// `each_cycle` marks a hook registered through
/// [`DeferredContext::on_serve_each_cycle`](crate::plugin::DeferredContext::on_serve_each_cycle):
/// it also runs on `r2e dev` hot-patch cycles, which skip the rest of the
/// startup lifecycle (see `PreparedApp::start_lifecycle`).
#[doc(hidden)]
pub struct ServeHook {
    pub(crate) hook: Box<dyn FnOnce(ServeContext) + Send>,
    pub(crate) each_cycle: bool,
}

/// Context handed to serve hooks ([`DeferredContext::on_serve`]) when the
/// server starts.
///
/// Ties serve-time subsystems into the app's lifecycle:
/// - [`task_registry`](Self::task_registry) — the shared task registry; each
///   hook drains the tasks it owns (`take_of::<Tag>()` for tagged tasks, or
///   `take_all()` for single-consumer subsystems).
/// - [`shutdown_token`](Self::shutdown_token) — cancelled when graceful
///   shutdown begins (after drain hooks), while in-flight HTTP requests are
///   still finishing. Use it to stop accepting new work.
/// - [`track`](Self::track) / [`track_named`](Self::track_named) — spawn a task
///   whose completion is awaited after the HTTP drain, before user shutdown
///   hooks (bounded **per handle** by
///   [`AppBuilder::shutdown_grace_period`](crate::AppBuilder::shutdown_grace_period)).
///   Track any server-like task that drains on the shutdown token so the
///   process doesn't exit mid-drain. Prefer `track_named`: the label is what
///   the grace-period warning names when that task is the one holding shutdown
///   up.
pub struct ServeContext {
    pub(super) tasks: TaskRegistryHandle,
    pub(super) shutdown: CancelToken,
    pub(super) handles: ServiceHandles,
    /// The resolved bean graph, cloned into every task `track` spawns — see
    /// [`ServeContext::track`].
    pub(super) graph: Arc<crate::beans::BeanContext>,
}

impl ServeContext {
    /// The shared task registry (scheduled tasks, tagged subsystem tasks).
    pub fn task_registry(&self) -> TaskRegistryHandle {
        self.tasks.clone()
    }

    /// Token cancelled when graceful shutdown begins.
    pub fn shutdown_token(&self) -> crate::rt::CancelToken {
        self.shutdown.clone()
    }

    /// Bind the TCP listener a serve hook serves its own port from.
    ///
    /// In production this is a plain (async) bind and the returned
    /// [`BoundListener::handover`] token never fires. Inside the `r2e dev`
    /// hot-patch loop it goes through the same process-global listener store
    /// the HTTP port uses, namespaced by `owner` (so a gRPC transport and the
    /// HTTP server asking for the same address string get *different*
    /// sockets): the socket is bound once and every later cycle receives a
    /// clone of it, so the port stays open — and stays the *same* port, even
    /// for `:0` — across patches. Taking the socket cancels the handover
    /// token handed to the previous cycle and then **waits for that holder
    /// to acknowledge** (its [`HandoverIncoming`] ending or being dropped,
    /// or its [`BoundListener::stop_signal`] resolving) before returning:
    /// the previous server has stopped accepting before the new cycle's
    /// server starts, so no queued connection is answered with stale routes.
    /// The wait is bounded (5 s): a holder that never acknowledges is logged
    /// and overridden — fail-open, so a stuck task cannot wedge the dev
    /// loop; only then can the old server still take a queued connection.
    /// Serve through [`BoundListener::into_incoming`] to take part in that
    /// protocol.
    ///
    /// Pair it with
    /// [`on_serve_each_cycle`](crate::plugin::DeferredContext::on_serve_each_cycle):
    /// a hook that only runs once cannot re-serve the port after a patch.
    /// The future borrows nothing from the context, so a hook can move it
    /// into the task it tracks.
    pub fn bind_tcp(
        &self,
        owner: &'static str,
        addr: &str,
    ) -> impl std::future::Future<Output = Result<BoundListener, crate::beans::BootError>>
           + Send
           + 'static
           + use<> {
        let addr = addr.to_string();
        async move {
            #[cfg(feature = "dev-reload")]
            if crate::runtime::dev::hot_reload_loop_active() {
                return crate::runtime::dev::bind_listener(owner, addr).await;
            }
            #[cfg(not(feature = "dev-reload"))]
            let _ = owner;
            Ok(BoundListener {
                listener: crate::rt::bind_tcp(&addr).await?,
                handover: CancelToken::new(),
                release: ReleaseGuard(CancelToken::new()),
            })
        }
    }

    /// Spawn a tracked task: its completion is awaited after the HTTP drain
    /// completes, before user shutdown hooks.
    ///
    /// **Every task a serve hook starts belongs here** — a bare `rt::spawn` is
    /// neither cancelled, nor awaited, nor graph-owning.
    ///
    /// The task is expected to stop when
    /// [`shutdown_token`](Self::shutdown_token) fires: `run()` cancels it and
    /// then joins the tracked handles on every exit it controls — the normal
    /// shutdown *and* an aborted boot (a startup hook returning `Err` after
    /// this hook ran, a serve error) — bounded by `shutdown_grace_period` when
    /// one is configured.
    ///
    /// Takes the **future**, not a `JobHandle`, on purpose: the task is
    /// wrapped so it owns a strong reference to the bean graph for its whole
    /// lifetime, which makes `GraphHandle` resolution inside it sound even on
    /// the exits where nothing joins it (the grace period elapsing, or the
    /// whole `run()` future being dropped by an `r2e dev` hot patch). A
    /// pre-spawned handle could not be given that ownership after the fact.
    ///
    /// Prefer [`track_named`](Self::track_named): an unnamed task that eats the
    /// grace period is reported as `<unnamed>` and tells the operator nothing.
    pub fn track<F>(&self, fut: F)
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        self.track_named(UNNAMED_TRACKED_TASK, fut);
    }

    /// [`track`](Self::track), with a label used in shutdown diagnostics.
    ///
    /// `name` identifies the task in the `shutdown_grace_period` warning that
    /// fires when *this* handle is the one that did not finish in time —
    /// without it the operator only learns that "a background task" hung.
    /// Use a stable, human-readable name (`"grpc server"`,
    /// `"scheduler driver"`, …).
    pub fn track_named<F>(&self, name: &'static str, fut: F)
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        self.handles
            .spawn_owning(name, Arc::clone(&self.graph), fut);
    }
}
