//! Where the pool drains in the shutdown sequence (#1071).
//!
//! The executor's drain used to run at step 2 (plugin async hooks), while the
//! listener was still serving: once the pool had begun draining every `submit`
//! came back `RejectedError::Shutdown`, so an in-flight handler — or a sink
//! fed by one — could not hand its work to the pool. The drain now runs at
//! step 5, after the HTTP drain and after the `AfterDrain` services have been
//! stopped, so a sink that flushes through the pool on cancellation is served.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use r2e_core::rt::CancelToken;
use r2e_core::type_list::{TCons, TNil};
use r2e_core::{AppBuilder, BeanContext, ServiceComponent, SpawnService, StopPhase};
use r2e_executor::{Executor, PoolExecutor};

static FLUSHED: AtomicBool = AtomicBool::new(false);
static FLUSH_ERROR: Mutex<Option<String>> = Mutex::new(None);

/// An after-drain sink whose last act is to push a flush job through the pool
/// and wait for it. Before #1071 that `submit` was refused: the pool was
/// already draining by the time anything after step 2 ran.
struct FlushThroughPool {
    pool: PoolExecutor,
}

impl ServiceComponent for FlushThroughPool {
    type Deps = TCons<PoolExecutor, TNil>;

    fn from_context(ctx: &BeanContext) -> Self {
        FlushThroughPool {
            pool: ctx.get::<PoolExecutor>(),
        }
    }

    fn stop_phase() -> StopPhase {
        StopPhase::AfterDrain
    }

    async fn start(self, shutdown: CancelToken) {
        shutdown.cancelled().await;
        match self.pool.submit_named("final-flush", async {
            tokio::time::sleep(Duration::from_millis(20)).await;
            FLUSHED.store(true, Ordering::SeqCst);
        }) {
            Ok(handle) => {
                if let Err(e) = handle.await {
                    *FLUSH_ERROR.lock().unwrap() = Some(format!("flush job failed: {e:?}"));
                }
            }
            Err(rejected) => {
                *FLUSH_ERROR.lock().unwrap() = Some(format!("submit rejected: {rejected:?}"));
            }
        }
    }
}

#[tokio::test]
async fn an_after_drain_sink_can_still_submit_to_the_pool_when_told_to_stop() {
    let app = AppBuilder::new()
        .plugin(Executor)
        .build_state()
        .await
        .spawn_service::<FlushThroughPool>()
        .prepare("127.0.0.1:0")
        .start_in_process()
        .await
        .expect("boot");
    tokio::time::sleep(Duration::from_millis(50)).await;

    tokio::time::timeout(Duration::from_secs(10), app.shutdown())
        .await
        .expect("shutdown must complete");

    assert_eq!(
        FLUSH_ERROR.lock().unwrap().take(),
        None,
        "the pool must accept a submit from an after-drain service: it drains only after \
         those services have been stopped"
    );
    assert!(
        FLUSHED.load(Ordering::SeqCst),
        "the flush job must have run to completion before the pool drained"
    );
}

static LONG_JOB_DONE: AtomicBool = AtomicBool::new(false);

/// Submits a job that outlives the shutdown request, then waits to be stopped.
struct StartsALongJob {
    pool: PoolExecutor,
}

impl ServiceComponent for StartsALongJob {
    type Deps = TCons<PoolExecutor, TNil>;

    fn from_context(ctx: &BeanContext) -> Self {
        StartsALongJob {
            pool: ctx.get::<PoolExecutor>(),
        }
    }

    async fn start(self, shutdown: CancelToken) {
        self.pool
            .submit_detached(async {
                tokio::time::sleep(Duration::from_millis(300)).await;
                LONG_JOB_DONE.store(true, Ordering::SeqCst);
            });
        shutdown.cancelled().await;
    }
}

#[r2e_core::test]
async fn the_plugin_drains_running_jobs_within_the_configured_timeout() {
    // The default `shutdown_timeout` is 30 s, so the plugin's drain waits for
    // the job; a zero timeout would only `shutdown()` and return at once.
    let app = AppBuilder::new()
        .plugin(Executor)
        .build_state()
        .await
        .spawn_service::<StartsALongJob>()
        .prepare("127.0.0.1:0")
        .start_in_process()
        .await
        .expect("boot");
    tokio::time::sleep(Duration::from_millis(50)).await;

    tokio::time::timeout(Duration::from_secs(10), app.shutdown())
        .await
        .expect("shutdown must complete");
    assert!(
        LONG_JOB_DONE.load(Ordering::SeqCst),
        "shutdown must wait for the running job before returning"
    );
}

/// Records the `message` of every event.
#[derive(Clone, Default)]
struct Messages(std::sync::Arc<Mutex<Vec<String>>>);

struct MessageVisitor<'a>(&'a mut String);

impl tracing::field::Visit for MessageVisitor<'_> {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            *self.0 = format!("{value:?}");
        }
    }
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Messages {
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        let mut message = String::new();
        event.record(&mut MessageVisitor(&mut message));
        self.0.lock().unwrap().push(message);
    }
}

#[r2e_core::test(flavor = "current_thread")]
async fn an_enabled_plugin_does_not_warn_about_being_disabled() {
    use tracing_subscriber::layer::SubscriberExt;

    let messages = Messages::default();
    let _guard = tracing::subscriber::set_default(
        tracing_subscriber::Registry::default().with(messages.clone()),
    );
    let _state = AppBuilder::new().plugin(Executor).build_state().await;

    let seen = messages.0.lock().unwrap().clone();
    assert!(
        !seen.iter().any(|m| m.contains("executor.enabled = false")),
        "the disabled-plugin warning fired for an enabled plugin: {seen:?}"
    );
}
