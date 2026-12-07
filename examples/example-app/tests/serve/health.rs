//! `Health` / `AdvancedHealth` on the serve path. `example-app`'s in-process
//! `TestApp` tests already assert `/health`; these add the real listener and
//! the advanced probes (liveness always up, readiness down when a readiness
//! check fails).
//!
//! No `enabled = false` case: `Health` and `AdvancedHealth` have `type Config
//! = ()` and no `CONFIG_PREFIX`, so there is no gate to exercise.

use r2e::builtins::health::{HealthIndicator, HealthStatus};
use r2e::prelude::*;

use crate::support::Served;

#[r2e::test]
async fn simple_health_answers_on_the_wire() {
    let app = AppBuilder::new().plugin(Health).build_state().await;
    let served = Served::start(app).await;

    let health = served.get("/health").await;
    assert_eq!(health.status, 200);
    assert_eq!(health.text(), "OK");

    served.stop().await;
}

struct AlwaysDown;

impl HealthIndicator for AlwaysDown {
    fn name(&self) -> &str {
        "always-down"
    }

    async fn check(&self) -> HealthStatus {
        HealthStatus::Down("serve-e2e".into())
    }
}

#[r2e::test]
async fn advanced_health_probes_answer_on_the_wire() {
    let app = AppBuilder::new()
        .plugin(Health::builder().check(AlwaysDown).build())
        .build_state()
        .await;
    let served = Served::start(app).await;

    let aggregate = served.get("/health").await;
    assert_eq!(aggregate.status, 503, "{}", aggregate.text());
    assert!(aggregate.text().contains("always-down"), "{}", aggregate.text());

    assert_eq!(served.get("/health/live").await.status, 200);
    assert_eq!(served.get("/health/ready").await.status, 503);

    served.stop().await;
}
