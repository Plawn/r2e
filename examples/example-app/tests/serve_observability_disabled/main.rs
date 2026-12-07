//! `observability.tracing.enabled: false` on the serve path (W4, Tasker
//! #1365) — the OTLP export switch. `Observability` has no
//! `<prefix>.enabled` gate (`type Config = ()`, no `CONFIG_PREFIX`); this key
//! and `trace.enabled` (see `serve_observability`) are its two switches.
//!
//! Promise when switched off: no OpenTelemetry layer is contributed and
//! nothing is exported, while the HTTP trace layer itself stays mounted (the
//! request id is still echoed — that layer is governed by `trace.enabled`).
//!
//! Its own target: the contribution goes to the one-shot process-global
//! subscriber, so this must be the process's first (and only) boot.

#[path = "../support/mod.rs"]
mod support;

use std::time::Duration;

use opentelemetry_sdk::trace::InMemorySpanExporter;
use r2e::config::R2eConfig;
use r2e::prelude::*;
use r2e::r2e_observability::{Observability, ObservabilityConfig};

use support::{PingController, Served};

#[r2e::test]
async fn export_switched_off_exports_nothing_but_keeps_the_trace_layer() {
    let config =
        R2eConfig::from_yaml_str("observability:\n  tracing:\n    enabled: false\n").unwrap();
    let observability_config = ObservabilityConfig::from_r2e_config(&config, "serve-e2e-off");
    let exporter = InMemorySpanExporter::default();
    let app = AppBuilder::new()
        .override_config(config)
        .load_config::<()>()
        .plugin(Observability::new(observability_config).with_span_exporter(exporter.clone()))
        .build_state()
        .await
        .register_controller::<PingController>();
    let served = Served::start(app).await;

    let resp = served
        .get_with(
            "/api/ping",
            &[(
                "traceparent",
                "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
            )],
        )
        .await;
    assert_eq!(resp.status, 200);
    assert!(
        resp.header("x-request-id").is_some(),
        "the HTTP trace layer stays mounted when only the export is off: {:?}",
        resp.headers
    );

    r2e::rt::sleep(Duration::from_millis(300)).await;
    let exported = exporter.get_finished_spans().unwrap();
    assert!(
        exported.is_empty(),
        "`observability.tracing.enabled: false` still exported spans: {:?}",
        exported.iter().map(|s| s.name.to_string()).collect::<Vec<_>>()
    );

    served.stop().await;
}
