//! `PreparedApp` / `RunningApp` surface: accessors, `has_shutdown_work`, the
//! drop warning, panicking tasks on the shutdown path and plugin shutdown
//! hooks.
//!
//! Log assertions use the capturing subscriber of `shutdown_budget`, so each
//! test drives a current-thread runtime under `with_default`: every event of
//! the shutdown path is emitted on the thread that installed it.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use http_body_util::BodyExt;
use r2e_core::builder::{AppBuilder, SpawnService};
use r2e_core::http::routing::get;
use r2e_core::rt::CancelToken;
use r2e_core::runtime::service::ServiceComponent;
use r2e_core::runtime::worker_set::WorkerSet;
use r2e_core::type_list::TNil;
use r2e_core::{RunningApp, StopPhase};
use tower::ServiceExt;

use super::shutdown_budget::{capturing, current_thread_rt, Captured};

type Log = Arc<Mutex<Vec<&'static str>>>;

/// Run `f` on a fresh current-thread runtime under a capturing subscriber.
fn captured<F, Fut>(f: F) -> Captured
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let (captured, subscriber) = capturing();
    tracing::subscriber::with_default(subscriber, || current_thread_rt().block_on(f()));
    captured
}

async fn body_of(routes: &r2e_core::http::Routes, path: &str) -> (u16, String) {
    let req = r2e_core::http::Request::builder()
        .uri(path)
        .body(r2e_core::http::Body::empty())
        .unwrap();
    let resp = routes.clone().oneshot(req).await.unwrap();
    let status = resp.status().as_u16();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

fn ping_routes<S: Clone + Send + Sync + 'static>() -> r2e_core::http::Routes<S> {
    r2e_core::http::Routes::new().route("/ping", get(|_, _| async { "pong" }))
}

async fn start_bare() -> RunningApp {
    AppBuilder::new()
        .with_state(())
        .prepare("127.0.0.1:0")
        .start_in_process()
        .await
        .expect("boot")
}

// ── Plugin fixture: one kind of shutdown hook each ─────────────────────────

#[derive(Clone, Copy)]
enum HookKind {
    Sync,
    Async,
    AfterDrain,
}

struct HookPlugin {
    kind: HookKind,
    log: Log,
}

impl r2e_core::plugin::Plugin for HookPlugin {
    type Provided = ();
    type Deps = ();
    type Config = ();
    type Controllers = ();

    async fn build(
        self,
        _deps: (),
        _config: Option<()>,
        ctx: &mut r2e_core::plugin::PluginBuildContext,
    ) -> Result<(), r2e_core::plugin::PluginBuildError> {
        let log = self.log;
        match self.kind {
            HookKind::Sync => ctx.on_shutdown(move || log.lock().unwrap().push("sync")),
            HookKind::Async => ctx.on_shutdown_async(move || async move {
                log.lock().unwrap().push("async");
            }),
            HookKind::AfterDrain => ctx.on_shutdown_after_drain_async(move || async move {
                log.lock().unwrap().push("after-drain");
            }),
        }
        Ok(())
    }
}

async fn start_with_plugin(kind: HookKind, log: &Log) -> RunningApp {
    AppBuilder::new()
        .plugin(HookPlugin {
            kind,
            log: Arc::clone(log),
        })
        .build_state()
        .await
        .prepare("127.0.0.1:0")
        .start_in_process()
        .await
        .expect("boot")
}

// ── PreparedApp accessors ──────────────────────────────────────────────────

#[r2e_core::test]
async fn prepared_app_exposes_its_address_routes_and_worker_set() {
    let workers = WorkerSet::new();
    workers.configure(3);
    let mut prepared = AppBuilder::new()
        .provide(workers)
        .build_state()
        .await
        .merge_router(ping_routes())
        .prepare("127.0.0.1:4321");

    assert_eq!(prepared.addr(), "127.0.0.1:4321");
    assert_eq!(prepared.worker_set().workers(), 3, "the provided WorkerSet");
    assert_eq!(body_of(prepared.routes(), "/ping").await, (200, "pong".into()));

    let extra = std::mem::take(prepared.routes_mut())
        .route("/extra", get(|_, _| async { "added" }));
    *prepared.routes_mut() = extra;
    assert_eq!(body_of(prepared.routes(), "/extra").await, (200, "added".into()));
    assert_eq!(body_of(prepared.routes(), "/ping").await, (200, "pong".into()));
}

// ── RunningApp accessors ───────────────────────────────────────────────────

#[r2e_core::test]
async fn running_app_exposes_its_routes_budgets_and_handles() {
    let app = AppBuilder::new()
        .with_state(())
        .merge_router(ping_routes())
        .drain_timeout(Duration::from_millis(1234))
        .shutdown_grace_period(Duration::from_millis(567))
        .prepare("127.0.0.1:0")
        .start_in_process()
        .await
        .expect("boot");

    assert_eq!(body_of(app.routes(), "/ping").await, (200, "pong".into()));
    assert_eq!(app.drain_timeout(), Some(Duration::from_millis(1234)));
    assert_eq!(app.shutdown_grace_period(), Some(Duration::from_millis(567)));

    // The handle is the app's own: stopping it is visible through a second
    // call, which a fresh detached handle would not be.
    app.stop_handle().stop();
    assert!(app.stop_handle().is_stopped());

    let token = app.shutdown_token();
    assert!(!token.is_cancelled());
    app.shutdown().await;
    assert!(token.is_cancelled(), "shutdown cancels the app's own token");
}

#[r2e_core::test]
async fn running_app_track_named_runs_the_task_and_counts_as_work() {
    let app = start_bare().await;
    assert!(!app.has_shutdown_work());

    let (started_tx, started_rx) = r2e_core::rt::sync::oneshot::channel();
    let token = app.shutdown_token();
    app.track_named("tracked", async move {
        let _ = started_tx.send(());
        token.cancelled().await;
    });
    started_rx.await.expect("the tracked task runs");
    assert!(app.has_shutdown_work(), "a live tracked task is work");
    app.shutdown().await;
}

#[r2e_core::test]
async fn running_app_serve_tracked_serves_the_routes() {
    use r2e_core::rt::io::{AsyncReadExt as _, AsyncWriteExt as _};

    let app = AppBuilder::new()
        .with_state(())
        .merge_router(ping_routes())
        .prepare("127.0.0.1:0")
        .start_in_process()
        .await
        .expect("boot");
    let listener = r2e_core::rt::bind_tcp("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    app.serve_tracked(listener, std::future::pending::<()>());

    let mut sock = r2e_core::rt::TcpStream::connect(addr).await.unwrap();
    sock.write_all(b"GET /ping HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let mut response = String::new();
    r2e_core::rt::timeout(Duration::from_secs(5), sock.read_to_string(&mut response))
        .await
        .expect("response before timeout")
        .unwrap();
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(response.ends_with("pong"), "{response}");
    app.shutdown().await;
}

// ── has_shutdown_work: each kind of work on its own ────────────────────────

#[r2e_core::test]
async fn a_bare_app_has_no_shutdown_work() {
    let app = start_bare().await;
    assert!(!app.has_shutdown_work());
    app.shutdown().await;
}

#[r2e_core::test]
async fn an_on_drain_hook_alone_is_shutdown_work() {
    let app = AppBuilder::new()
        .with_state(())
        .on_drain(|_| async {})
        .prepare("127.0.0.1:0")
        .start_in_process()
        .await
        .expect("boot");
    assert!(app.has_shutdown_work());
    app.shutdown().await;
}

#[r2e_core::test]
async fn an_on_stop_hook_alone_is_shutdown_work() {
    let app = AppBuilder::new()
        .with_state(())
        .on_stop(|_| async {})
        .prepare("127.0.0.1:0")
        .start_in_process()
        .await
        .expect("boot");
    assert!(app.has_shutdown_work());
    app.shutdown().await;
}

#[r2e_core::test]
async fn each_plugin_shutdown_hook_alone_is_shutdown_work_and_runs() {
    for (kind, label) in [
        (HookKind::Sync, "sync"),
        (HookKind::Async, "async"),
        (HookKind::AfterDrain, "after-drain"),
    ] {
        let log: Log = Arc::default();
        let app = start_with_plugin(kind, &log).await;
        assert!(app.has_shutdown_work(), "a {label} plugin hook is work");
        app.shutdown().await;
        assert_eq!(*log.lock().unwrap(), vec![label], "the {label} hook ran");
    }
}

// ── Dropping without shutdown(): warn only when something is lost ──────────

const DROP_WARNING: &str = "app dropped without `shutdown().await`";

#[test]
fn dropping_a_bare_app_is_silent() {
    let captured = captured(|| async {
        drop(start_bare().await);
    });
    assert!(!captured.contains(DROP_WARNING), "{}", captured.dump());
}

#[test]
fn dropping_an_app_with_one_pending_hook_warns() {
    let drain = captured(|| async {
        let app = AppBuilder::new()
            .with_state(())
            .on_drain(|_| async {})
            .prepare("127.0.0.1:0")
            .start_in_process()
            .await
            .expect("boot");
        drop(app);
    });
    assert!(drain.contains(DROP_WARNING), "on_drain: {}", drain.dump());

    let stop = captured(|| async {
        let app = AppBuilder::new()
            .with_state(())
            .on_stop(|_| async {})
            .prepare("127.0.0.1:0")
            .start_in_process()
            .await
            .expect("boot");
        drop(app);
    });
    assert!(stop.contains(DROP_WARNING), "on_stop: {}", stop.dump());

    for kind in [HookKind::Sync, HookKind::Async, HookKind::AfterDrain] {
        let log: Log = Arc::default();
        let plugin = captured(|| async {
            drop(start_with_plugin(kind, &log).await);
        });
        assert!(plugin.contains(DROP_WARNING), "plugin hook: {}", plugin.dump());
        assert!(log.lock().unwrap().is_empty(), "a dropped app runs no hook");
    }
}

#[test]
fn dropping_an_app_with_a_live_task_warns_and_counts_it() {
    let captured = captured(|| async {
        let app = start_bare().await;
        let (started_tx, started_rx) = r2e_core::rt::sync::oneshot::channel();
        app.track_named("forever", async move {
            let _ = started_tx.send(());
            std::future::pending::<()>().await;
        });
        started_rx.await.unwrap();
        drop(app);
    });
    assert!(captured.contains(DROP_WARNING), "{}", captured.dump());
    assert!(captured.contains("aborted_tasks=1"), "{}", captured.dump());
}

// ── Panicking tasks on the shutdown path are named as panics ───────────────

#[test]
fn a_panicking_tracked_task_is_reported_as_a_panic() {
    let captured = captured(|| async {
        let app = start_bare().await;
        app.track_named("boom", async {
            panic!("tracked task blew up");
        });
        r2e_core::rt::sleep(Duration::from_millis(20)).await;
        app.shutdown().await;
    });
    assert!(
        captured.contains("background task panicked"),
        "{}",
        captured.dump()
    );
    assert!(!captured.contains("join error"), "{}", captured.dump());
}

struct PanickingAfterDrain;

impl ServiceComponent for PanickingAfterDrain {
    type Deps = TNil;

    fn from_context(_ctx: &r2e_core::beans::BeanContext) -> Self {
        PanickingAfterDrain
    }

    fn stop_phase() -> StopPhase {
        StopPhase::AfterDrain
    }

    #[allow(clippy::manual_async_fn)]
    fn start(self, shutdown: CancelToken) -> impl std::future::Future<Output = ()> + Send {
        async move {
            shutdown.cancelled().await;
            panic!("after-drain service blew up");
        }
    }
}

#[test]
fn a_panicking_after_drain_service_is_reported_as_a_panic() {
    let captured = captured(|| async {
        let app = AppBuilder::new()
            .with_state(())
            .spawn_service::<PanickingAfterDrain>()
            .prepare("127.0.0.1:0")
            .start_in_process()
            .await
            .expect("boot");
        r2e_core::rt::sleep(Duration::from_millis(20)).await;
        app.shutdown().await;
    });
    assert!(
        captured.contains("Stopping after-drain services"),
        "{}",
        captured.dump()
    );
    assert!(
        captured.contains("after-drain service panicked"),
        "{}",
        captured.dump()
    );
    assert!(!captured.contains("join error"), "{}", captured.dump());
}

#[test]
fn shutting_down_without_after_drain_services_says_nothing_about_them() {
    let captured = captured(|| async {
        start_bare().await.shutdown().await;
    });
    assert!(
        !captured.contains("Stopping after-drain services"),
        "{}",
        captured.dump()
    );
}

// ── serve / serve_auto surface the bind failure ────────────────────────────

#[r2e_core::test]
async fn serve_returns_the_bind_error() {
    let result = AppBuilder::new()
        .with_state(())
        .serve("256.0.0.1:1")
        .await;
    assert!(result.is_err(), "an unbindable address is a boot error");
}

#[r2e_core::test]
async fn serve_auto_returns_the_bind_error_of_the_configured_address() {
    let result = AppBuilder::new()
        .override_config_value("server.host", "256.0.0.1")
        .override_config_value("server.port", 1)
        .load_config::<()>()
        .build_state()
        .await
        .serve_auto()
        .await;
    assert!(result.is_err(), "the configured address is the one bound");
}

#[test]
fn dropping_an_app_aborts_every_live_tracked_task() {
    // Tracking a second task prunes only *finished* handles: both stay
    // tracked, so both are aborted (and counted) on drop.
    let captured = captured(|| async {
        let app = start_bare().await;
        for name in ["first", "second"] {
            let (started_tx, started_rx) = r2e_core::rt::sync::oneshot::channel();
            app.track_named(name, async move {
                let _ = started_tx.send(());
                std::future::pending::<()>().await;
            });
            started_rx.await.unwrap();
        }
        drop(app);
    });
    assert!(captured.contains("aborted_tasks=2"), "{}", captured.dump());
}

struct IdleAfterDrain;

impl ServiceComponent for IdleAfterDrain {
    type Deps = TNil;

    fn from_context(_ctx: &r2e_core::beans::BeanContext) -> Self {
        IdleAfterDrain
    }

    fn stop_phase() -> StopPhase {
        StopPhase::AfterDrain
    }

    #[allow(clippy::manual_async_fn)]
    fn start(self, _shutdown: CancelToken) -> impl std::future::Future<Output = ()> + Send {
        std::future::pending()
    }
}

#[test]
fn dropping_an_app_counts_its_live_after_drain_services() {
    let captured = captured(|| async {
        let app = AppBuilder::new()
            .with_state(())
            .spawn_service::<IdleAfterDrain>()
            .prepare("127.0.0.1:0")
            .start_in_process()
            .await
            .expect("boot");
        r2e_core::rt::sleep(Duration::from_millis(20)).await;
        drop(app);
    });
    assert!(captured.contains(DROP_WARNING), "{}", captured.dump());
    assert!(captured.contains("aborted_tasks=1"), "{}", captured.dump());
}

#[derive(Clone, Copy)]
enum FailAt {
    PostConstruct,
    OnStart,
}

#[r2e_core::prelude::controller]
struct FailedBoot {
    #[inject]
    phase: FailAt,
}

#[r2e_core::prelude::routes]
impl FailedBoot {
    #[get("/")]
    async fn index(&self) {}

    #[post_construct]
    fn initialize(&self) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        match self.phase {
            FailAt::PostConstruct => Err("initialize failed".into()),
            FailAt::OnStart => Ok(()),
        }
    }

    #[on_start]
    fn start(&self) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        Err("start failed".into())
    }
}

#[r2e_core::test]
async fn failed_controller_boot_signals_plugins_without_running_disposers() {
    use r2e_core::RegisterController;
    for (phase, message) in [
        (FailAt::OnStart, "start failed"),
        (FailAt::PostConstruct, "initialize failed"),
    ] {
        for kind in [HookKind::Sync, HookKind::Async, HookKind::AfterDrain] {
            let log = Log::default();
            let app = AppBuilder::new()
                .provide(phase)
                .plugin(HookPlugin {
                    kind,
                    log: log.clone(),
                })
                .build_state()
                .await
                .register_controller::<FailedBoot>()
                .on_stop(|_| async { panic!("aborted start must skip on_stop") });
            let err = app
                .prepare("127.0.0.1:0")
                .start_in_process()
                .await
                .err()
                .expect("boot failed");
            assert!(err.to_string().contains(message), "{err}");
            let expected = if matches!(kind, HookKind::Sync) {
                vec!["sync"]
            } else {
                vec![]
            };
            assert_eq!(*log.lock().unwrap(), expected, "{message}");
        }
    }
}
