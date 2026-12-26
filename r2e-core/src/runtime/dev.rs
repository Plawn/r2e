//! Dev-mode support endpoints.
//!
//! When enabled via `.plugin(DevReload)`, the server exposes:
//! - `GET /__r2e_dev/status` — Returns `"dev"` so tooling/scripts can
//!   detect that the server is running in dev mode.
//! - `GET /__r2e_dev/ping` — Returns a timestamp; can be polled by a
//!   browser script to detect when the server has restarted (the PID or
//!   boot-time changes).
//!
//! Pair with `r2e dev`, which supervises `dx serve --hot-patch`. Ordinary app
//! changes are patched into the running binary; cold changes to `env.rs`,
//! `src/env/**`, `Cargo.toml`, or `build.rs` restart the child process. Clients
//! polling `/__r2e_dev/ping` can detect those full restarts and refresh.

use crate::http::header::CONNECTION;
use crate::http::header::{HeaderValue, CACHE_CONTROL};
use crate::http::middleware::Next;
use crate::http::response::IntoResponse;
use crate::http::routing::get;
use crate::http::Request;
use crate::http::Response;
use crate::http::Routes;
use std::sync::OnceLock;
use std::time::SystemTime;

#[cfg(feature = "dev-reload")]
use std::any::Any;
#[cfg(feature = "dev-reload")]
use std::collections::HashMap;
#[cfg(feature = "dev-reload")]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(feature = "dev-reload")]
use std::sync::Mutex;

#[cfg(feature = "dev-reload")]
/// Cached listeners, keyed by `(owner, address)` — the owner namespaces the
/// address so the HTTP server and a plugin transport (gRPC) asking for the
/// same string (`"127.0.0.1:0"`!) never share one socket (task #997). Two
/// plugins picking the same owner label AND address deliberately share an
/// entry. Entries are never evicted: an owner that changes address between
/// patches leaves its old socket bound (unserved) until the process exits —
/// a dev-process-only cost.
static LISTENER_STORE: OnceLock<Mutex<HashMap<(&'static str, String), StoredListener>>> =
    OnceLock::new();

/// One cached socket plus the handover token of the cycle currently serving
/// it. The next cycle that asks for the same key cancels that token and waits
/// for the holder's release, so the previous server normally stops accepting
/// *before* the new one starts — the two clones of the fd would otherwise race
/// for queued connections. The wait is bounded by [`HANDOVER_ACK_TIMEOUT`]:
/// a holder that never releases is overridden (with a warning) and the race
/// is accepted rather than blocking the patch cycle.
#[cfg(feature = "dev-reload")]
struct StoredListener {
    listener: std::net::TcpListener,
    /// Handover token of the current holder — cancelled when the socket is
    /// taken again.
    holder: crate::rt::CancelToken,
    /// Fired by the current holder once it stopped accepting (its
    /// `HandoverIncoming` ended or was dropped).
    released: crate::rt::CancelToken,
}

/// Result of taking a cached listener: the bound socket plus, when a previous
/// holder existed, the token it fires once it stopped accepting.
#[cfg(feature = "dev-reload")]
#[doc(hidden)]
pub struct DevBind {
    pub bound: super::listener::BoundListener,
    pub previous_released: Option<crate::rt::CancelToken>,
}

/// How long [`bind_listener`] waits for the previous holder to acknowledge
/// the handover before overriding it.
#[cfg(feature = "dev-reload")]
const HANDOVER_ACK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Take the cached listener for `(owner, addr)` and wait for the previous
/// holder (if any) to stop accepting — the acknowledged handover behind
/// [`ServeContext::bind_tcp`](crate::builder::ServeContext::bind_tcp).
/// The wait is fail-open: after [`HANDOVER_ACK_TIMEOUT`] the previous holder
/// is overridden with a warning and the new listener is returned anyway.
///
/// The bind itself (which may resolve a hostname) runs on the blocking pool.
/// Public for the dev-reload test target.
#[doc(hidden)]
#[cfg(feature = "dev-reload")]
pub async fn bind_listener(
    owner: &'static str,
    addr: String,
) -> Result<super::listener::BoundListener, crate::beans::BootError> {
    let DevBind {
        bound,
        previous_released,
    } = crate::rt::spawn_blocking(move || get_or_bind_listener(owner, &addr))
        .await
        .map_err(|e| format!("listener bind task failed: {e}"))??;
    if let Some(previous) = previous_released
        && crate::rt::timeout(HANDOVER_ACK_TIMEOUT, previous.cancelled())
            .await
            .is_err()
        {
            tracing::warn!(
                owner,
                "previous holder of the dev listener did not stop accepting within \
                 {HANDOVER_ACK_TIMEOUT:?}; serving anyway (it may still answer queued \
                 connections with stale routes)"
            );
        }
    Ok(bound)
}

/// Whether this process is actually running inside the Subsecond hot-patch
/// loop (set by `r2e::launch!` before entering it).
///
/// The dev-reload state caches are process-global; they must engage ONLY
/// under the loop. Merely compiling with the `dev-reload` feature — e.g.
/// `cargo test --features dev-reload`, or an example's feature passthrough —
/// must keep every `build_state()` cold, or unrelated builds in one test
/// process would serve each other's cached graphs.
#[cfg(feature = "dev-reload")]
static HOT_RELOAD_LOOP: AtomicBool = AtomicBool::new(false);

/// Mark this process as running the Subsecond hot-patch loop, enabling the
/// dev-reload state caches (bean-graph fingerprinting, instance reuse,
/// lifecycle skip). Called by `r2e::launch!` before entering the loop.
#[cfg(feature = "dev-reload")]
pub fn mark_hot_reload_loop() {
    HOT_RELOAD_LOOP.store(true, Ordering::Release);
}

/// Undo [`mark_hot_reload_loop`] — **tests only**.
///
/// A test binary that drives hot-patch cycles by hand marks the loop, which is
/// a one-way switch in production (`r2e::launch!` marks it once and never
/// leaves the loop). Tests that need to assert the *production* path — where
/// every `build_state()` is cold and every `load_config` builds its own
/// `LiveConfigRegistry` — flip it back. Take the same serial lock the other
/// dev-reload tests use before calling this.
#[cfg(feature = "dev-reload")]
#[doc(hidden)]
pub fn unmark_hot_reload_loop() {
    HOT_RELOAD_LOOP.store(false, Ordering::Release);
}

/// Whether [`mark_hot_reload_loop`] has been called in this process.
#[cfg(feature = "dev-reload")]
pub(crate) fn hot_reload_loop_active() -> bool {
    HOT_RELOAD_LOOP.load(Ordering::Acquire)
}

// ── "once per process" startup hooks ────────────────────────────────────────

/// Set once a startup lifecycle of this process has finished running its
/// `on_start` phase.
///
/// Deliberately its OWN flag rather than a reader of `LIFECYCLE_INITIALIZED`:
/// the lifecycle skip is a dev-reload *optimisation* that a future cycle-aware
/// startup may narrow or drop (see the known dev-reload gaps in the roadmap),
/// whereas "run this exactly once per process" is a contract the user wrote
/// down. Keeping them separate means fixing the former cannot silently start
/// re-running the latter.
#[cfg(feature = "dev-reload")]
static ONCE_START_CONSUMED: AtomicBool = AtomicBool::new(false);

/// Whether a `once` startup hook has already run in this process.
///
/// Always `false` outside the hot-patch loop — production boots once, and a
/// test process that builds several apps must run each app's once-hooks — so
/// the guard only ever suppresses a hook on a *second hot-patch cycle*.
#[doc(hidden)]
pub fn once_start_consumed() -> bool {
    #[cfg(feature = "dev-reload")]
    {
        hot_reload_loop_active() && ONCE_START_CONSUMED.load(Ordering::Acquire)
    }
    #[cfg(not(feature = "dev-reload"))]
    {
        false
    }
}

/// Mark the `once` startup hooks as having run. No-op without `dev-reload`
/// (nothing ever reads the flag there).
pub(crate) fn mark_once_start_consumed() {
    #[cfg(feature = "dev-reload")]
    ONCE_START_CONSUMED.store(true, Ordering::Release);
}

/// Retrieve a cached listener for the given address, or bind a new one.
///
/// On first call for a given address, binds a `TcpListener`, stores it, and
/// returns a `try_clone()`. Subsequent calls (after hot-patch) return another
/// clone of the same listener, avoiding port conflicts.
/// The default port used by the Dioxus devserver (`dx serve`).
///
/// When `dx serve --hot-patch` is running, it listens on this port and
/// silently proxies/intercepts HTTP traffic. If the R2E app binds to the
/// same port, requests never reach the real application.
#[cfg(feature = "dev-reload")]
const DIOXUS_DEVSERVER_PORT: u16 = 8080;

/// Extract the port number from an address string like `"0.0.0.0:3000"`.
#[cfg(feature = "dev-reload")]
fn parse_port(addr: &str) -> Option<u16> {
    addr.rsplit(':').next().and_then(|p| p.parse().ok())
}

/// Bind — or take over — the cached listener for `(owner, addr)`. Sync and
/// non-waiting: cancels the previous holder and returns its `released` token
/// so the caller can wait for the acknowledgement ([`bind_listener`] does).
///
/// Public for the dev-reload test target; user code goes through
/// [`ServeContext::bind_tcp`](crate::builder::ServeContext::bind_tcp).
#[doc(hidden)]
#[cfg(feature = "dev-reload")]
pub fn get_or_bind_listener(
    owner: &'static str,
    addr: &str,
) -> Result<DevBind, crate::beans::BootError> {
    // Guard: prevent binding to the Dioxus devserver port.
    if let Some(port) = parse_port(addr)
        && port == DIOXUS_DEVSERVER_PORT {
            return Err(format!(
                "Cannot bind to port {port} in dev-reload mode: \
                 the Dioxus devserver (`dx serve`) uses this port. \
                 Your requests would be silently intercepted and never reach your app. \
                 Use a different port, e.g. .serve(\"0.0.0.0:3000\")"
            )
            .into());
        }

    let store = LISTENER_STORE.get_or_init(|| Mutex::new(HashMap::new()));
    // A cycle that panicked while holding the lock must not brick every
    // later cycle: the map is always left consistent, so recover it.
    let mut map = store
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let key = (owner, addr.to_string());
    let handover = crate::rt::CancelToken::new();
    let released = crate::rt::CancelToken::new();
    let (std_listener, previous_released) = if let Some(existing) = map.get_mut(&key) {
        // Clone first: a failed clone must leave the previous holder intact.
        let cloned = existing.listener.try_clone()?;
        // Hand over: the previous holder stops accepting; its `released`
        // token tells the caller when it actually did.
        let previous = std::mem::replace(&mut existing.released, released.clone());
        existing.holder.cancel();
        existing.holder = handover.clone();
        (cloned, Some(previous))
    } else {
        let l = std::net::TcpListener::bind(addr)?;
        l.set_nonblocking(true)?;
        let cloned = l.try_clone()?;
        map.insert(
            key,
            StoredListener {
                listener: l,
                holder: handover.clone(),
                released: released.clone(),
            },
        );
        (cloned, None)
    };
    Ok(DevBind {
        bound: super::listener::BoundListener {
            listener: crate::rt::TcpListener::from_std(std_listener)?,
            handover,
            release: super::listener::ReleaseGuard(released),
        },
        previous_released,
    })
}

// ── QUIC endpoint cache for dev-reload ─────────────────────────────────────

#[cfg(all(feature = "dev-reload", feature = "quic"))]
static QUIC_ENDPOINT_STORE: OnceLock<Mutex<HashMap<String, crate::http::quic::quinn::Endpoint>>> =
    OnceLock::new();

/// Retrieve a cached QUIC endpoint for the given address, or bind a new one.
///
/// On first call, binds a `quinn::Endpoint`, stores it, and returns a clone.
/// Subsequent calls (after hot-patch) return another clone of the same
/// endpoint — same UDP socket, no port conflicts.
///
/// Unlike the TCP [`get_or_bind_listener`], the endpoint is never closed
/// between hot-reload cycles; the accept loop just stops and restarts with
/// the new router.
#[cfg(all(feature = "dev-reload", feature = "quic"))]
pub(crate) fn get_or_bind_quic_endpoint(
    addr: std::net::SocketAddr,
    server_config: crate::http::quic::quinn::ServerConfig,
) -> Result<crate::http::quic::quinn::Endpoint, Box<dyn std::error::Error + Send + Sync>> {
    let key = addr.to_string();
    let store = QUIC_ENDPOINT_STORE.get_or_init(|| Mutex::new(HashMap::new()));
    let mut map = store
        .lock()
        .map_err(|e| format!("QUIC endpoint store poisoned: {e}"))?;
    if let Some(existing) = map.get(&key) {
        tracing::debug!(addr = %key, "dev-reload: reusing cached QUIC endpoint (cert changes require full restart)");
        Ok(existing.clone())
    } else {
        let endpoint = crate::http::quic::quinn::Endpoint::server(server_config, addr)?;
        map.insert(key, endpoint.clone());
        Ok(endpoint)
    }
}

// ── State cache for dev-reload ──────────────────────────────────────────────

/// Single authoritative lock-protected state for dev-reload cycle caching:
/// committed state/context/fingerprints, carried `LiveConfigRegistry`, and
/// any staged-but-uncommitted cycle.
#[cfg(feature = "dev-reload")]
#[derive(Default)]
struct DevCycleState {
    state: Option<Box<dyn Any + Send + Sync>>,
    ctx: Option<std::sync::Arc<crate::beans::BeanContext>>,
    live_config_registry: Option<crate::config::LiveConfigRegistry>,
    graph_fingerprint: Option<u64>,
    per_bean_fingerprints: HashMap<std::any::TypeId, u64>,
    staged: Option<StagedCycle>,
}

#[cfg(feature = "dev-reload")]
struct StagedCycle {
    state: Box<dyn Any + Send + Sync>,
    ctx: std::sync::Arc<crate::beans::BeanContext>,
    fingerprint: u64,
    per_bean: crate::beans::BeanFingerprints,
}

#[cfg(feature = "dev-reload")]
static CYCLE_STATE: OnceLock<Mutex<DevCycleState>> = OnceLock::new();

#[cfg(feature = "dev-reload")]
fn cycle_state() -> &'static Mutex<DevCycleState> {
    CYCLE_STATE.get_or_init(|| Mutex::new(DevCycleState::default()))
}

#[cfg(feature = "dev-reload")]
static LIFECYCLE_INITIALIZED: AtomicBool = AtomicBool::new(false);

/// Retrieve a previously cached application state, if any.
///
/// Returns `Some(T)` on subsequent dev-reload cycles (hot-patches) so beans
/// are not re-resolved. Returns `None` on the very first run.
#[cfg(feature = "dev-reload")]
pub(crate) fn get_cached_state<T: Clone + Send + Sync + 'static>() -> Option<T> {
    let guard = cycle_state().lock().ok()?;
    guard
        .state
        .as_ref()
        .and_then(|boxed| boxed.downcast_ref::<T>())
        .cloned()
}

/// The registry carried over from an earlier hot-patch cycle, if any.
///
/// Always `None` outside the hot-patch loop, so every non-dev `load_config`
/// keeps building its own registry.
#[cfg(feature = "dev-reload")]
pub(crate) fn carried_live_config_registry() -> Option<crate::config::LiveConfigRegistry> {
    if !hot_reload_loop_active() {
        return None;
    }
    cycle_state().lock().ok()?.live_config_registry.clone()
}

/// Carry `registry` into the next hot-patch cycle. No-op outside the loop.
#[cfg(feature = "dev-reload")]
pub(crate) fn carry_live_config_registry(registry: &crate::config::LiveConfigRegistry) {
    if !hot_reload_loop_active() {
        return;
    }
    let mut guard = cycle_state().lock().expect("dev cycle state poisoned");
    guard.live_config_registry = Some(registry.clone());
}

/// Retrieve the previous cycle's resolved bean context, if any.
#[cfg(feature = "dev-reload")]
pub(crate) fn get_cached_ctx() -> Option<std::sync::Arc<crate::beans::BeanContext>> {
    cycle_state().lock().ok()?.ctx.clone()
}

/// Returns `true` if lifecycle hooks (consumers, serve hooks, startup hooks)
/// have already been executed in a previous dev-reload cycle. Always `false`
/// outside the hot-patch loop: a test process building several apps must run
/// every app's lifecycle, not skip all but the first.
#[cfg(feature = "dev-reload")]
pub(crate) fn is_lifecycle_initialized() -> bool {
    hot_reload_loop_active() && LIFECYCLE_INITIALIZED.load(Ordering::Acquire)
}

/// Mark lifecycle hooks as having been executed.
#[cfg(feature = "dev-reload")]
pub(crate) fn mark_lifecycle_initialized() {
    LIFECYCLE_INITIALIZED.store(true, Ordering::Release);
}

/// Stage this cycle's resolved graph. Visible to nothing until
/// [`commit_dev_cycle`]; replaced wholesale if another `build_state()` runs
/// in the same cycle.
#[cfg(feature = "dev-reload")]
pub(crate) fn stage_cycle<T: Clone + Send + Sync + 'static>(
    state: &T,
    ctx: &std::sync::Arc<crate::beans::BeanContext>,
    fingerprint: u64,
    per_bean: crate::beans::BeanFingerprints,
) {
    let prev = {
        let mut guard = cycle_state().lock().expect("dev cycle state poisoned");
        guard.staged.replace(StagedCycle {
            state: Box::new(state.clone()),
            ctx: std::sync::Arc::clone(ctx),
            fingerprint,
            per_bean,
        })
    };
    drop(prev);
}

/// Promote the staged cycle into the live dev-reload caches atomically.
#[cfg(feature = "dev-reload")]
pub fn commit_dev_cycle() {
    // load_config runs even on graph cache hits and before staging can fail.
    if let Some(registry) = carried_live_config_registry() {
        registry.finish_reload(true);
    }
    let Some(store) = CYCLE_STATE.get() else {
        return;
    };
    let (old_state, old_ctx) = {
        let Ok(mut guard) = store.lock() else {
            return;
        };
        let Some(staged) = guard.staged.take() else {
            return;
        };
        let old_state = guard.state.replace(staged.state);
        let old_ctx = guard.ctx.replace(staged.ctx);
        guard.graph_fingerprint = Some(staged.fingerprint);
        guard.per_bean_fingerprints.clear();
        for (tid, _name, bean_fp) in staged.per_bean {
            guard.per_bean_fingerprints.insert(tid, bean_fp);
        }
        (old_state, old_ctx)
    };
    // Drop replaced state/context outside the lock so bean `Drop` impls
    // cannot deadlock if they touch dev caches.
    drop(old_state);
    drop(old_ctx);
}

/// Discard the staged cycle: a hot-patch cycle that failed to assemble leaves
/// the caches exactly as the last successful cycle left them, and the beans it
/// built are dropped here with the staged context.
#[cfg(feature = "dev-reload")]
pub fn rollback_dev_cycle() {
    if let Some(registry) = carried_live_config_registry() {
        registry.finish_reload(false);
    }
    let Some(store) = CYCLE_STATE.get() else {
        return;
    };
    let staged = store.lock().ok().and_then(|mut guard| guard.staged.take());
    drop(staged);
}

/// Whether a cycle is currently staged but not yet committed — **tests only**.
#[cfg(feature = "dev-reload")]
#[doc(hidden)]
pub fn has_staged_dev_cycle() -> bool {
    CYCLE_STATE
        .get()
        .and_then(|store| store.lock().ok().map(|g| g.staged.is_some()))
        .unwrap_or(false)
}

/// Force the next dev-reload cycle to rebuild the application state from
/// scratch (re-resolve all beans).
#[cfg(feature = "dev-reload")]
pub fn invalidate_state_cache() {
    let old = CYCLE_STATE.get().and_then(|store| {
        store
            .lock()
            .ok()
            .map(|mut guard| std::mem::take(&mut *guard))
    });
    if let Some(ref old) = old
        && let Some(ref registry) = old.live_config_registry
    {
        registry.finish_reload(false);
    }
    drop(old);
    LIFECYCLE_INITIALIZED.store(false, Ordering::Release);
    ONCE_START_CONSUMED.store(false, Ordering::Release);
}

/// Get the cached graph fingerprint from the previous dev-reload cycle.
#[cfg(feature = "dev-reload")]
pub(crate) fn get_cached_graph_fingerprint() -> Option<u64> {
    cycle_state().lock().ok()?.graph_fingerprint
}

/// Get the cached per-bean fingerprints from the previous cycle.
#[cfg(feature = "dev-reload")]
pub(crate) fn get_cached_per_bean_fingerprints() -> HashMap<std::any::TypeId, u64> {
    cycle_state()
        .lock()
        .map(|g| g.per_bean_fingerprints.clone())
        .unwrap_or_default()
}

// ── Boot time ───────────────────────────────────────────────────────────────

static BOOT_TIME: OnceLock<u64> = OnceLock::new();

fn boot_time() -> u64 {
    *BOOT_TIME.get_or_init(|| {
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64
    })
}

/// Create a router with dev-mode endpoints.
///
/// Intended to be merged into the main application via the
/// [`DevReload`](crate::builtins::DevReload) plugin.
pub fn dev_routes<T: Clone + Send + Sync + 'static>() -> Routes<T> {
    Routes::new()
        .route("/__r2e_dev/status", get(|_: T, _: Request| status_handler()))
        .route("/__r2e_dev/ping", get(|_: T, _: Request| ping_handler()))
}

async fn status_handler() -> impl IntoResponse {
    "dev"
}

async fn ping_handler() -> impl IntoResponse {
    let ts = boot_time();
    serde_json::json!({ "boot_time": ts, "status": "ok" }).to_string()
}

/// Middleware that adds dev-mode headers to every response:
///
/// - `Cache-Control: no-store` — prevents the browser from caching API
///   responses, so Swagger UI always shows fresh data.
/// - `Connection: close` — forces the browser to close the TCP connection
///   after each response. Without this, HTTP keep-alive lets the browser
///   reuse a connection bound to a *previous* server future. When subsecond
///   hot-patches, it drops the old server and starts a new one, but the old
///   connection handler tasks (spawned by the HTTP server) keep running.
///   The browser's keep-alive connection stays routed to stale handlers.
///
/// A `101 Switching Protocols` response (WebSocket upgrade) is left untouched:
/// the client handshake requires `Connection: upgrade`, and rewriting it to
/// `close` makes every `#[ws]` route fail under dev-reload.
pub async fn dev_headers_middleware(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    if response.status() == crate::http::header::StatusCode::SWITCHING_PROTOCOLS {
        return response;
    }
    let headers = response.headers_mut();
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(CONNECTION, HeaderValue::from_static("close"));
    response
}
