//! `Scheduler` on the serve path: its serve hook starts the driver, so a
//! `#[scheduled]` bean method ticks once the app is served (and only then —
//! `TestApp` never starts it); with `scheduler.enabled: false` the driver is
//! never started and the job never runs nor registers.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use r2e::config::R2eConfig;
use r2e::prelude::*;
use r2e::r2e_executor::Executor;
use r2e::r2e_scheduler::{ScheduledJobRegistry, Scheduler};
use r2e::type_list::BeanAccess;

use crate::support::{eventually, Served};

#[derive(Clone, Default)]
pub struct Ticks(Arc<AtomicUsize>);

impl Ticks {
    fn count(&self) -> usize {
        self.0.load(Ordering::SeqCst)
    }
}

#[derive(Clone)]
pub struct ServeTicker {
    ticks: Ticks,
}

#[bean]
impl ServeTicker {
    pub fn new(ticks: Ticks) -> Self {
        Self { ticks }
    }

    // 1h cadence: only the initial tick fires during a test.
    #[scheduled(every = "1h", name = "serve_e2e_tick")]
    async fn tick(&self) {
        self.ticks.0.fetch_add(1, Ordering::SeqCst);
    }
}

async fn served_ticker(yaml: &str) -> (Served, Ticks, ScheduledJobRegistry) {
    let ticks = Ticks::default();
    let app = AppBuilder::new()
        .override_config(R2eConfig::from_yaml_str(yaml).unwrap())
        .load_config::<()>()
        .plugin(Executor)
        .plugin(Scheduler)
        .provide(ticks.clone())
        .register::<ServeTicker>()
        .build_state()
        .await;
    let registry = app.state().get::<ScheduledJobRegistry>();
    (Served::start(app).await, ticks, registry)
}

#[r2e::test]
async fn serving_starts_the_driver_and_the_job_ticks() {
    let (served, ticks, registry) = served_ticker("scheduler:\n  enabled: true\n").await;

    assert!(
        eventually(Duration::from_secs(10), || ticks.count() >= 1).await,
        "the #[scheduled] job never ticked on a served app"
    );
    assert!(
        registry
            .list_jobs()
            .iter()
            .any(|job| job.name == "serve_e2e_tick"),
        "the served job is listed in the registry"
    );

    served.stop().await;
}

#[r2e::test]
async fn enabled_false_starts_no_driver_and_the_job_never_ticks() {
    let (served, ticks, registry) = served_ticker("scheduler:\n  enabled: false\n").await;

    // Give a (wrongly started) driver ample time for its immediate first tick.
    r2e::rt::sleep(Duration::from_millis(500)).await;
    assert_eq!(ticks.count(), 0, "a disabled scheduler ran a job");
    assert!(
        registry.list_jobs().is_empty(),
        "a disabled scheduler registered jobs: {:?}",
        registry.list_jobs().iter().map(|j| &j.name).collect::<Vec<_>>()
    );

    served.stop().await;
}
