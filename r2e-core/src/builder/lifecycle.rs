//! Shared startup and shutdown lifecycle phase runners.
//!
//! Single source of truth for the phase ordering shared by:
//! - `AppBuilder::try_build_with_consumers` & `PreparedApp::start_lifecycle`
//! - `PreparedApp::run_inner` & `RunningApp::shutdown`

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use crate::rt::CancelToken;

use super::shutdown::{
    drain_tracked_handles, finish_post_drain, PluginShutdownCell, PostDrainServices,
    ServiceHandles,
};
use super::{ConsumerReg, OnStartReg, PostConstructReg};

/// Failure phase reported by [`run_core_startup`] so callers can apply the
/// appropriate wind-down (none for `try_build_with_consumers`, cancel/abort
/// for `PreparedApp::start_lifecycle`).
pub(super) enum CoreStartupError {
    PostConstruct(crate::beans::BootError),
    OnStart(crate::beans::BootError),
}

impl CoreStartupError {
    pub(super) fn into_boot_error(self) -> crate::beans::BootError {
        match self {
            Self::PostConstruct(e) | Self::OnStart(e) => e,
        }
    }
}

/// Run the shared 3-step core startup sequence:
/// 1. Controller `#[post_construct]` hooks
/// 2. Event consumer registrations
/// 3. Order-sorted `#[on_start]` hooks
pub(super) async fn run_core_startup<T: Clone + Send + Sync + 'static>(
    state: &T,
    post_construct: Vec<PostConstructReg>,
    consumers: Vec<ConsumerReg<T>>,
    on_start: Vec<OnStartReg>,
) -> Result<(), CoreStartupError> {
    for pc in post_construct {
        pc.await.map_err(|e| {
            CoreStartupError::PostConstruct(
                format!("Controller #[post_construct] hook failed: {e}").into(),
            )
        })?;
    }
    for reg in consumers {
        reg(state.clone()).await;
    }
    for (_, hook) in super::typed::sort_on_start(on_start) {
        hook().await.map_err(|e| {
            CoreStartupError::OnStart(format!("#[on_start] hook failed: {e}").into())
        })?;
    }
    Ok(())
}

/// Run shutdown phases 1–2 (pre-drain):
/// 1. User `on_drain` hooks (still accepting traffic, nothing cancelled yet)
/// 2. Plugin sync shutdown hooks + ordered async disposers
pub(super) async fn run_pre_drain_shutdown<F, Fut>(
    drain_hooks: Vec<F>,
    plugin_shutdown: &PluginShutdownCell,
    async_shutdown_hooks: Vec<crate::plugin::AsyncShutdownHook>,
) where
    F: FnOnce() -> Fut,
    Fut: Future<Output = ()>,
{
    for hook in drain_hooks {
        hook().await;
    }
    plugin_shutdown.fire();
    for hook in async_shutdown_hooks {
        hook().await;
    }
}

/// Run shutdown phases 4–6 (post-drain):
/// 4. Join tracked handles under `shutdown_grace_period` (+ disarm WS sessions)
/// 5. Stop `AfterDrain` services in `stop_order`, then await plugin after-drain hooks
/// 6. User `on_stop` hooks (MUST-RUN, outside every budget)
pub(super) async fn run_post_drain_shutdown<F>(
    handles: &ServiceHandles,
    ws_graph: Option<&Arc<crate::beans::BeanContext>>,
    post_drain: &PostDrainServices,
    post_drain_root: &CancelToken,
    post_drain_async_hooks: Vec<crate::plugin::AsyncShutdownHook>,
    stop_hooks: Vec<F>,
    grace: Option<Duration>,
) where
    F: FnOnce() -> Pin<Box<dyn Future<Output = ()> + Send>>,
{
    drain_tracked_handles(handles, grace).await;
    #[cfg(feature = "ws")]
    if let Some(graph) = ws_graph {
        super::shutdown::disarm_ws_sessions(graph);
    }
    #[cfg(not(feature = "ws"))]
    let _ = ws_graph;
    finish_post_drain(post_drain, post_drain_root, post_drain_async_hooks, grace).await;
    for hook in stop_hooks {
        hook().await;
    }
}
