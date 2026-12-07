//! `Observability` on the serve path (W4, Tasker #1365), with no OTLP
//! collector: spans go to an in-memory exporter through the hidden
//! `Observability::with_span_exporter` seam.
//!
//! Promise: the HTTP trace layer is mounted on the served router — a request
//! over the wire gets a `request` span (OTel semconv shape), exported, whose
//! parent is the inbound W3C `traceparent` (context propagation), and its
//! request id is echoed. Absence: with `trace.enabled: false` no layer is
//! mounted — no request span, no echoed request id — even though the OTel
//! layer is live in the subscriber.
//!
//! Its own target, and ONE test: the plugin contributes the OpenTelemetry
//! layer to the process-global subscriber `build_state()` installs once per
//! process, so the enabled app must be the first boot of the binary and the
//! two boots must run in a fixed order.

#[path = "../support/mod.rs"]
mod support;

use std::time::Duration;

use opentelemetry_sdk::trace::{InMemorySpanExporter, SpanData};
use r2e::config::R2eConfig;
use r2e::prelude::*;
use r2e::r2e_observability::{Observability, ObservabilityConfig};

use support::{eventually, PingController, Served};

const TRACE_ID: &str = "4bf92f3577b34da6a3ce929d0e0e4736";
const PARENT_SPAN_ID: &str = "00f067aa0ba902b7";
const UNTRACED_TRACE_ID: &str = "0af7651916cd43dd8448eb211c80319c";

fn spans_of(exporter: &InMemorySpanExporter, trace_id: &str) -> Vec<SpanData> {
    exporter
        .get_finished_spans()
        .unwrap()
        .into_iter()
        .filter(|span| span.span_context.trace_id().to_string() == trace_id)
        .collect()
}

fn attribute(span: &SpanData, key: &str) -> Option<String> {
    span.attributes
        .iter()
        .find(|kv| kv.key.as_str() == key)
        .map(|kv| kv.value.as_str().into_owned())
}

#[r2e::test]
async fn the_trace_layer_is_mounted_on_the_serve_path_and_absent_when_disabled() {
    // ── Enabled: first boot of the process, installs the subscriber. ──
    let exporter = InMemorySpanExporter::default();
    let app = AppBuilder::new()
        .plugin(
            Observability::new(ObservabilityConfig::new("serve-e2e"))
                .with_span_exporter(exporter.clone()),
        )
        .build_state()
        .await
        .register_controller::<PingController>();
    let served = Served::start(app).await;

    let traceparent = format!("00-{TRACE_ID}-{PARENT_SPAN_ID}-01");
    let resp = served
        .get_with("/api/ping", &[("traceparent", traceparent.as_str())])
        .await;
    assert_eq!(resp.status, 200);
    assert_eq!(resp.text(), "pong");
    assert!(
        resp.header("x-request-id").is_some(),
        "the trace layer echoes the request id: {:?}",
        resp.headers
    );

    assert!(
        eventually(Duration::from_secs(5), || !spans_of(&exporter, TRACE_ID).is_empty()).await,
        "no span of the inbound trace was exported; exported: {:?}",
        exporter
            .get_finished_spans()
            .unwrap()
            .iter()
            .map(|s| s.name.to_string())
            .collect::<Vec<_>>()
    );
    let spans = spans_of(&exporter, TRACE_ID);
    let request = spans
        .iter()
        .find(|s| s.name == "request")
        .unwrap_or_else(|| panic!("no `request` span in {spans:?}"));
    assert_eq!(
        request.parent_span_id.to_string(),
        PARENT_SPAN_ID,
        "the inbound traceparent is the parent of the server span"
    );
    assert_eq!(attribute(request, "http.route").as_deref(), Some("/api/ping"));
    assert_eq!(attribute(request, "http.request.method").as_deref(), Some("GET"));

    served.stop().await;

    // ── `trace.enabled: false`: same plugin, no layer on the served router. ──
    // `observability.tracing.enabled: false` keeps this second plugin from
    // initializing a tracer provider of its own; the OTel layer installed by
    // the first boot is still live, so a mounted layer WOULD export a span.
    let config = R2eConfig::from_yaml_str(
        "trace:\n  enabled: false\nobservability:\n  tracing:\n    enabled: false\n",
    )
    .unwrap();
    let app = AppBuilder::new()
        .override_config(config.clone())
        .load_config::<()>()
        .plugin(Observability::from_config(&config, "serve-e2e-untraced"))
        .build_state()
        .await
        .register_controller::<PingController>();
    let served = Served::start(app).await;

    let traceparent = format!("00-{UNTRACED_TRACE_ID}-{PARENT_SPAN_ID}-01");
    let resp = served
        .get_with("/api/ping", &[("traceparent", traceparent.as_str())])
        .await;
    assert_eq!(resp.status, 200);
    assert!(
        resp.header("x-request-id").is_none(),
        "`trace.enabled: false` mounted the trace layer anyway: {:?}",
        resp.headers
    );
    r2e::rt::sleep(Duration::from_millis(300)).await;
    assert!(
        spans_of(&exporter, UNTRACED_TRACE_ID).is_empty(),
        "`trace.enabled: false` still produced a request span"
    );

    served.stop().await;
}
