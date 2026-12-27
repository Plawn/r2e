//! The recorder seam: *what* the HTTP tracking layer records into.
//!
//! The layer ([`crate::HttpMetricsLayer`]) owns the request-side semantics —
//! which requests are tracked, the bounded `method`/`path` labels, the
//! cancellation-safe in-flight gauge — and delegates the actual metric writes
//! to an [`HttpMetricsRecorder`]. Two implementations ship:
//!
//! - [`PrometheusRecorder`] (default): writes into this crate's global
//!   `prometheus::Registry`, which the [`crate::Prometheus`] plugin also
//!   exposes at `/metrics`.
//! - [`crate::MetricsFacadeRecorder`] (feature `metrics-facade`): writes
//!   through the [`metrics`](https://docs.rs/metrics) facade macros, so an
//!   application that already owns a `metrics` recorder/exporter gets R2E's
//!   HTTP metrics without adopting the `prometheus` crate.

/// Canonical HTTP metric names, descriptions, and label keys shared by both
/// the `prometheus` crate backend and the `metrics` facade backend.
pub(crate) const METRIC_REQUESTS_TOTAL: &str = "http_requests_total";
pub(crate) const HELP_REQUESTS_TOTAL: &str = "Total number of HTTP requests";
pub(crate) const METRIC_DURATION_SECONDS: &str = "http_request_duration_seconds";
pub(crate) const HELP_DURATION_SECONDS: &str = "HTTP request duration in seconds";
pub(crate) const METRIC_IN_FLIGHT: &str = "http_requests_in_flight";
pub(crate) const HELP_IN_FLIGHT: &str = "Number of HTTP requests currently being processed";

pub(crate) const LABEL_METHOD: &str = "method";
pub(crate) const LABEL_PATH: &str = "path";
pub(crate) const LABEL_STATUS: &str = "status";

/// Static status-code label for common HTTP status codes (zero allocation).
pub(crate) fn status_label_static(status: u16) -> Option<&'static str> {
    match status {
        200 => Some("200"),
        201 => Some("201"),
        202 => Some("202"),
        204 => Some("204"),
        301 => Some("301"),
        302 => Some("302"),
        304 => Some("304"),
        400 => Some("400"),
        401 => Some("401"),
        403 => Some("403"),
        404 => Some("404"),
        405 => Some("405"),
        409 => Some("409"),
        422 => Some("422"),
        429 => Some("429"),
        500 => Some("500"),
        502 => Some("502"),
        503 => Some("503"),
        504 => Some("504"),
        _ => None,
    }
}

/// Sink for the HTTP request metrics produced by [`crate::HttpMetricsLayer`].
///
/// Implementations must be cheap to clone: the layer clones the recorder into
/// every wrapped service and into every in-flight guard.
pub trait HttpMetricsRecorder: Clone + Send + Sync + 'static {
    /// Record one completed (or failed) request.
    ///
    /// `method` and `path` are already bounded label values
    /// (`r2e_core::http::labels`); `path` is a route template or the
    /// `unmatched` sentinel.
    fn record_request(&self, method: &'static str, path: &str, status: u16, duration_secs: f64);

    /// Increment the concurrent-requests gauge.
    fn inc_in_flight(&self);

    /// Decrement the concurrent-requests gauge.
    fn dec_in_flight(&self);
}

/// Records into this crate's process-global `prometheus::Registry` — the
/// historical (and default) behavior of [`crate::PrometheusLayer`].
#[derive(Clone, Copy, Debug, Default)]
pub struct PrometheusRecorder;

impl HttpMetricsRecorder for PrometheusRecorder {
    fn record_request(&self, method: &'static str, path: &str, status: u16, duration_secs: f64) {
        crate::metrics::record_request(method, path, status, duration_secs);
    }

    fn inc_in_flight(&self) {
        crate::metrics::inc_in_flight();
    }

    fn dec_in_flight(&self) {
        crate::metrics::dec_in_flight();
    }
}
