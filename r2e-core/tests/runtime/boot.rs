//! Boot surface: `launch` / `launch_with`, the boot error report and exit
//! contract, `BootableApp::into_routes`, `r2e_config`, the task registry and
//! the serve-hook `ServeContext`, and the "scheduled tasks but no scheduler"
//! warning.

use std::fmt;
use std::time::Duration;

use http_body_util::BodyExt;
use r2e_core::builder::{
    boot_error_report, exit_on_boot_error, launch, launch_with, App, BootableApp, LaunchOptions,
    TaskRegistryHandle,
};
use r2e_core::beans::BootError;
use r2e_core::prelude::*;
use tower::ServiceExt;

use super::shutdown_budget::{capturing, current_thread_rt};

// ── Task registry ──────────────────────────────────────────────────────────

struct TagA;
struct TagB;

fn values(tasks: Vec<Box<dyn std::any::Any + Send>>) -> Vec<u8> {
    let mut v: Vec<u8> = tasks
        .into_iter()
        .map(|t| *t.downcast::<u8>().expect("u8 task"))
        .collect();
    v.sort_unstable();
    v
}

#[test]
fn task_registry_hands_each_owner_its_own_tasks() {
    let registry = TaskRegistryHandle::new();
    registry.add_boxed_for::<TagA>(vec![Box::new(1u8), Box::new(2u8)]);
    registry.add_boxed_for::<TagB>(vec![Box::new(3u8)]);
    registry.add_boxed(vec![Box::new(4u8)]);

    // A clone shares the backing store.
    let clone = registry.clone();
    assert_eq!(values(clone.take_of::<TagA>()), vec![1, 2]);
    assert!(registry.take_of::<TagA>().is_empty(), "take_of drains");
    // The anonymous lane is not reachable by an owner tag.
    assert_eq!(values(registry.take_all()), vec![3, 4]);
    assert!(registry.take_all().is_empty(), "take_all drains");
}

// ── Boot error report ──────────────────────────────────────────────────────

#[derive(Debug)]
struct Chain {
    msg: String,
    source: Option<Box<Chain>>,
}

impl Chain {
    fn new(msg: &str, source: Option<Chain>) -> Self {
        Self {
            msg: msg.into(),
            source: source.map(Box::new),
        }
    }
}

impl fmt::Display for Chain {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.msg)
    }
}

impl std::error::Error for Chain {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source.as_deref().map(|s| s as _)
    }
}

#[test]
fn boot_error_report_prints_one_line_per_new_cause() {
    // "pool: connect refused" already spells its cause out, so that cause is
    // not repeated; the deeper one is.
    let err: BootError = Box::new(Chain::new(
        "boot failed",
        Some(Chain::new(
            "pool: connect refused",
            Some(Chain::new(
                "connect refused",
                Some(Chain::new("os error 61", None)),
            )),
        )),
    ));
    assert_eq!(
        boot_error_report(&err),
        "error: boot failed\n  caused by: pool: connect refused\n  caused by: os error 61"
    );
}

#[test]
fn boot_error_report_without_cause_is_one_line() {
    let err: BootError = Box::new(Chain::new("port taken", None));
    assert_eq!(boot_error_report(&err), "error: port taken");
}

/// Re-entry point for the exit-status test below: when the env flag is set,
/// this test (run in a child process) feeds a boot error to
/// `exit_on_boot_error`, which must exit the process with status 1.
#[test]
fn exit_on_boot_error_child() {
    if std::env::var_os("R2E_TEST_EXIT_ON_BOOT_ERROR").is_none() {
        exit_on_boot_error(Ok(()));
        return;
    }
    exit_on_boot_error(Err(Box::new(Chain::new("child boot failure", None))));
}

#[test]
fn exit_on_boot_error_exits_with_status_one_and_the_report() {
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "boot::exit_on_boot_error_child", "--nocapture"])
        .env("R2E_TEST_EXIT_ON_BOOT_ERROR", "1")
        .output()
        .expect("spawn the test binary");
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("error: child boot failure"), "{stderr}");
}

// ── launch / launch_with ───────────────────────────────────────────────────

struct FailingSetup;

impl App for FailingSetup {
    type Env = ();

    async fn setup() -> Result<(), BootError> {
        Err("setup refused".into())
    }

    async fn build(b: AppBuilder, _env: ()) -> Result<impl BootableApp, BootError> {
        Ok(b.build_state().await)
    }
}

#[r2e_core::test]
async fn launch_returns_the_setup_error() {
    let err = launch::<FailingSetup>().await.unwrap_err();
    assert_eq!(err.to_string(), "setup refused");
}

#[r2e_core::test]
async fn launch_with_returns_the_setup_error() {
    let err = launch_with::<FailingSetup>(LaunchOptions::default())
        .await
        .unwrap_err();
    assert_eq!(err.to_string(), "setup refused");
}

// ── BootableApp / r2e_config ───────────────────────────────────────────────

#[r2e_core::test]
async fn bootable_into_routes_carries_the_app_routes() {
    let app = AppBuilder::new().build_state().await.merge_router(
        r2e_core::http::Routes::new().route(
            "/ping",
            r2e_core::http::routing::get(|_, _| async { "pong" }),
        ),
    );
    let routes = BootableApp::into_routes(app);
    let req = r2e_core::http::Request::builder()
        .uri("/ping")
        .body(r2e_core::http::Body::empty())
        .unwrap();
    let resp = routes.oneshot(req).await.unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&body[..], b"pong");
}

#[test]
fn r2e_config_is_visible_once_loaded() {
    let builder = AppBuilder::new()
        .override_config_value("app.name", "boot")
        .load_config::<()>();
    let config = builder.r2e_config().expect("config loaded");
    assert_eq!(config.get::<String>("app.name").unwrap(), "boot");
}

// ── ServeContext hands serve hooks the plugin's task registry ──────────────

struct RegistryPlugin {
    seen: r2e_core::rt::sync::oneshot::Sender<Vec<u8>>,
}

impl r2e_core::plugin::Plugin for RegistryPlugin {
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
        let registry = TaskRegistryHandle::new();
        registry.add_boxed_for::<TagA>(vec![Box::new(7u8)]);
        ctx.store_data(registry);
        let seen = self.seen;
        ctx.on_serve(move |serve| {
            let _ = seen.send(values(serve.task_registry().take_of::<TagA>()));
        });
        Ok(())
    }
}

#[r2e_core::test]
async fn serve_hooks_see_the_plugin_task_registry() {
    let (tx, rx) = r2e_core::rt::sync::oneshot::channel();
    let listener = r2e_core::rt::bind_tcp("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = AppBuilder::new()
        .plugin(RegistryPlugin { seen: tx })
        .build_state()
        .await
        .prepare(&addr.to_string());
    let stop = app.stop_handle();
    let server = r2e_core::rt::spawn(async move { app.run_with_listener(listener).await.is_ok() });

    let seen = r2e_core::rt::timeout(Duration::from_secs(10), rx)
        .await
        .expect("the serve hook ran")
        .expect("the hook reported");
    assert_eq!(seen, vec![7], "the hook drains the registry the plugin stored");

    stop.stop();
    assert!(server.await.unwrap(), "the server stops cleanly");
}

// ── No scheduler warning for a controller without scheduled tasks ──────────

#[controller]
struct PlainController {}

#[routes]
impl PlainController {
    #[get("/plain")]
    async fn plain(&self) -> &'static str {
        "plain"
    }
}

#[test]
fn a_controller_without_scheduled_tasks_does_not_ask_for_a_scheduler() {
    let (captured, subscriber) = capturing();
    tracing::subscriber::with_default(subscriber, || {
        current_thread_rt().block_on(async {
            let _app = AppBuilder::new()
                .build_state()
                .await
                .register_controller::<PlainController>();
        })
    });
    assert!(
        !captured.contains("no scheduler installed"),
        "{}",
        captured.dump()
    );
}
