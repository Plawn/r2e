//! `Prometheus` on the serve path: `/metrics` answers and carries the HTTP
//! metric of a request served before it; `layer_only()` and
//! `prometheus.expose_endpoint: false` track without exposing; and
//! `prometheus.enabled: false` exposes nothing and tracks nothing.
//!
//! Every test here shares the process-global registry, so each one asserts on
//! a route label only it produces.

use r2e::config::R2eConfig;
use r2e::http::routing::get;
use r2e::http::Routes;
use r2e::prelude::*;
use r2e::r2e_prometheus::{encode_metrics, Prometheus};

use crate::support::Served;

fn probe_route<S: Clone + Send + Sync + 'static>(path: &'static str) -> Routes<S> {
    Routes::new().route(path, get(|_, _| async { "ok" }))
}

#[r2e::test]
async fn metrics_endpoint_answers_and_carries_the_http_metric_of_a_served_request() {
    let app = AppBuilder::new()
        .plugin(Prometheus::new("/metrics"))
        .build_state()
        .await
        .register_controller::<crate::support::PingController>();
    let served = Served::start(app).await;

    let ping = served.get("/api/ping").await;
    assert_eq!(ping.status, 200);
    assert_eq!(ping.text(), "pong");

    let metrics = served.get("/metrics").await;
    assert_eq!(metrics.status, 200, "/metrics must answer: {}", metrics.text());
    let body = metrics.text();
    let line = body
        .lines()
        .find(|l| l.starts_with("http_requests_total{") && l.contains("path=\"/api/ping\""))
        .unwrap_or_else(|| panic!("no http_requests_total sample for /api/ping in:\n{body}"));
    assert!(line.contains("method=\"GET\""), "{line}");
    assert!(line.contains("status=\"200\""), "{line}");
    assert!(
        body.contains("http_request_duration_seconds"),
        "the latency histogram is exported too:\n{body}"
    );

    served.stop().await;
}

#[r2e::test]
async fn layer_only_tracks_on_the_serve_path_but_exposes_no_endpoint() {
    let app = AppBuilder::new()
        .plugin(Prometheus::layer_only())
        .build_state()
        .await
        .register_routes(probe_route("/serve-layer-only"));
    let served = Served::start(app).await;

    assert_eq!(served.get("/serve-layer-only").await.status, 200);
    assert_eq!(
        served.get("/metrics").await.status,
        404,
        "layer-only mode must not mount /metrics"
    );
    assert!(
        encode_metrics().contains("path=\"/serve-layer-only\""),
        "layer-only mode still records served requests"
    );

    served.stop().await;
}

#[r2e::test]
async fn expose_endpoint_false_tracks_on_the_serve_path_but_exposes_no_endpoint() {
    let config = R2eConfig::from_yaml_str("prometheus:\n  expose_endpoint: false\n").unwrap();
    let app = AppBuilder::new()
        .override_config(config)
        .load_config::<()>()
        .plugin(Prometheus::new("/metrics"))
        .build_state()
        .await
        .register_routes(probe_route("/serve-expose-false"));
    let served = Served::start(app).await;

    assert_eq!(served.get("/serve-expose-false").await.status, 200);
    assert_eq!(
        served.get("/metrics").await.status,
        404,
        "`prometheus.expose_endpoint: false` must not mount /metrics"
    );
    assert!(encode_metrics().contains("path=\"/serve-expose-false\""));

    served.stop().await;
}

#[r2e::test]
async fn enabled_false_serves_no_endpoint_and_tracks_nothing() {
    let config = R2eConfig::from_yaml_str("prometheus:\n  enabled: false\n").unwrap();
    let app = AppBuilder::new()
        .override_config(config)
        .load_config::<()>()
        .plugin(Prometheus::new("/metrics"))
        .build_state()
        .await
        .register_routes(probe_route("/serve-disabled"));
    let served = Served::start(app).await;

    assert_eq!(served.get("/serve-disabled").await.status, 200);
    assert_eq!(
        served.get("/metrics").await.status,
        404,
        "`prometheus.enabled: false` must not mount /metrics"
    );
    // No tracking layer either. (The global registry may have been initialized
    // by another test of this binary; the label is what proves the absence.
    // "The registry is never initialized" is `serve_prometheus_disabled`.)
    assert!(
        !encode_metrics().contains("path=\"/serve-disabled\""),
        "a disabled plugin must not track requests"
    );

    served.stop().await;
}
