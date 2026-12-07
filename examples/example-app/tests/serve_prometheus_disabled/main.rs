//! `prometheus.enabled: false` on the serve path, in a fresh process (W4,
//! Tasker #1365): no `/metrics` route on the listener, and serving requests
//! never initializes the process-global metrics registry — which proves the
//! tracking layer is absent too (the layer records into that registry, so a
//! single tracked request would initialize it).
//!
//! Its own target: the registry is a process-wide `OnceLock`; any enabled
//! Prometheus test sharing the binary (see `serve/prometheus.rs`) would
//! initialize it and the assertion could only pass by accident.

#[path = "../support/mod.rs"]
mod support;

use r2e::config::R2eConfig;
use r2e::prelude::*;
use r2e::r2e_prometheus::{is_initialized, Prometheus};

use support::{PingController, Served};

#[r2e::test]
async fn a_disabled_plugin_serves_no_endpoint_and_never_touches_the_registry() {
    assert!(
        !is_initialized(),
        "pre-condition: nothing in this process initialized the metrics registry"
    );

    let config = R2eConfig::from_yaml_str("prometheus:\n  enabled: false\n").unwrap();
    let app = AppBuilder::new()
        .override_config(config)
        .load_config::<()>()
        .plugin(Prometheus::new("/metrics"))
        .build_state()
        .await
        .register_controller::<PingController>();
    let served = Served::start(app).await;

    for _ in 0..3 {
        assert_eq!(served.get("/api/ping").await.status, 200);
    }
    assert_eq!(
        served.get("/metrics").await.status,
        404,
        "`prometheus.enabled: false` must not mount /metrics"
    );
    assert!(
        !is_initialized(),
        "served requests initialized the global registry: a tracking layer is mounted"
    );

    served.stop().await;
}
