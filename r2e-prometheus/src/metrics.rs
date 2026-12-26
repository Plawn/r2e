use dashmap::DashMap;
use prometheus::{
    exponential_buckets, histogram_opts, opts, Encoder, Histogram, HistogramVec, IntCounter,
    IntCounterVec, IntGauge, Registry, TextEncoder,
};
use std::sync::OnceLock;

use crate::recorder::{
    status_label_static, HELP_DURATION_SECONDS, HELP_IN_FLIGHT, HELP_REQUESTS_TOTAL, LABEL_METHOD,
    LABEL_PATH, LABEL_STATUS, METRIC_DURATION_SECONDS, METRIC_IN_FLIGHT, METRIC_REQUESTS_TOTAL,
};

static METRICS: OnceLock<Metrics> = OnceLock::new();
static SERIES_CACHE: OnceLock<SeriesCache> = OnceLock::new();

/// Maximum number of distinct label-tuples cached per metric family.
///
/// Route labels are already bounded by the registered route set, but direct
/// callers of [`record_request`] can pass arbitrary paths; capping the cache
/// keeps memory strictly bounded while still falling through to Prometheus.
const MAX_CACHED_SERIES: usize = 4096;

struct SeriesCache {
    totals: DashMap<Box<str>, IntCounter>,
    durations: DashMap<Box<str>, Histogram>,
}

impl SeriesCache {
    fn new() -> Self {
        Self {
            totals: DashMap::new(),
            durations: DashMap::new(),
        }
    }
}

fn series_cache() -> &'static SeriesCache {
    SERIES_CACHE.get_or_init(SeriesCache::new)
}

/// Stack-allocated key formatter for zero-allocation steady-state lookups.
/// Returns `Some(len)` when the formatted key fits in `buf`.
fn format_two(buf: &mut [u8; 256], a: &str, b: &str) -> Option<usize> {
    let total = a.len().checked_add(1)?.checked_add(b.len())?;
    if total > buf.len() {
        return None;
    }
    buf[..a.len()].copy_from_slice(a.as_bytes());
    buf[a.len()] = 0;
    buf[a.len() + 1..total].copy_from_slice(b.as_bytes());
    Some(total)
}

fn format_three(buf: &mut [u8; 256], a: &str, b: &str, c: &str) -> Option<usize> {
    let ab = a.len().checked_add(1)?.checked_add(b.len())?;
    let total = ab.checked_add(1)?.checked_add(c.len())?;
    if total > buf.len() {
        return None;
    }
    buf[..a.len()].copy_from_slice(a.as_bytes());
    buf[a.len()] = 0;
    buf[a.len() + 1..ab].copy_from_slice(b.as_bytes());
    buf[ab] = 0;
    buf[ab + 1..total].copy_from_slice(c.as_bytes());
    Some(total)
}

/// Global metrics instance.
pub struct Metrics {
    pub registry: Registry,
    pub http_requests_total: IntCounterVec,
    pub http_request_duration_seconds: HistogramVec,
    pub http_requests_in_flight: IntGauge,
}

impl Metrics {
    fn new(config: &MetricsConfig) -> Self {
        let registry = Registry::new();

        let prefix = config
            .namespace
            .as_ref()
            .map(|s| format!("{}_", s))
            .unwrap_or_default();

        let http_requests_total = IntCounterVec::new(
            opts!(
                format!("{prefix}{METRIC_REQUESTS_TOTAL}"),
                HELP_REQUESTS_TOTAL
            ),
            &[LABEL_METHOD, LABEL_PATH, LABEL_STATUS],
        )
        .expect("metric can be created");

        let http_request_duration_seconds = HistogramVec::new(
            histogram_opts!(
                format!("{prefix}{METRIC_DURATION_SECONDS}"),
                HELP_DURATION_SECONDS,
                config.buckets.clone()
            ),
            &[LABEL_METHOD, LABEL_PATH],
        )
        .expect("metric can be created");

        let http_requests_in_flight = IntGauge::new(
            format!("{prefix}{METRIC_IN_FLIGHT}"),
            HELP_IN_FLIGHT,
        )
        .expect("metric can be created");

        registry
            .register(Box::new(http_requests_total.clone()))
            .expect("metric can be registered");
        registry
            .register(Box::new(http_request_duration_seconds.clone()))
            .expect("metric can be registered");
        registry
            .register(Box::new(http_requests_in_flight.clone()))
            .expect("metric can be registered");

        Self {
            registry,
            http_requests_total,
            http_request_duration_seconds,
            http_requests_in_flight,
        }
    }
}

/// Configuration for metrics.
#[derive(Clone)]
pub struct MetricsConfig {
    pub namespace: Option<String>,
    pub buckets: Vec<f64>,
    pub exclude_paths: Vec<String>,
}

impl Default for MetricsConfig {
    fn default() -> Self {
        Self {
            namespace: None,
            // Default buckets: 1ms to 10s
            buckets: exponential_buckets(0.001, 2.0, 14).unwrap(),
            exclude_paths: vec![],
        }
    }
}

/// Initialize global metrics with the given config.
/// Returns the metrics instance (or existing one if already initialized).
pub fn init_metrics(config: &MetricsConfig) -> &'static Metrics {
    METRICS.get_or_init(|| Metrics::new(config))
}

/// Returns `true` if metrics have been initialized.
pub fn is_initialized() -> bool {
    METRICS.get().is_some()
}

/// Get the global metrics instance, lazily initializing with defaults.
///
/// Normally `init_metrics` runs first (from the plugin's `configure` step with
/// the merged builder/file config). Lazy default-init exists for the disabled
/// plugin case (`prometheus.enabled = false` skips `configure`, but the
/// `PrometheusRegistry` bean stays injectable and must not panic): callers get
/// a real registry that simply is not exported at the metrics endpoint.
pub fn metrics() -> &'static Metrics {
    METRICS.get_or_init(|| Metrics::new(&MetricsConfig::default()))
}

/// Get the global prometheus Registry (lazily default-initialized; see
/// [`metrics`]).
pub fn registry() -> &'static Registry {
    &metrics().registry
}

/// Encode all metrics to Prometheus text format.
pub fn encode_metrics() -> String {
    let encoder = TextEncoder::new();
    let metric_families = metrics().registry.gather();
    let mut buffer = Vec::new();
    encoder.encode(&metric_families, &mut buffer).unwrap();
    String::from_utf8(buffer).unwrap()
}

/// Render the status-code label without allocating.
///
/// `with_label_values` wants `&str`, and the naive `status.to_string()` is a
/// heap allocation on every single request — the only one left on this path,
/// since `with_label_values` itself just hashes the values and looks the
/// metric up. The value is drawn from a tiny bounded set, so it renders into
/// a stack buffer instead.
fn status_label<'a>(status: u16, buf: &'a mut [u8; 5]) -> &'a str {
    if let Some(s) = status_label_static(status) {
        return s;
    }
    use std::io::Write as _;
    let cap = buf.len();
    let written = {
        let mut cursor = &mut buf[..];
        // Infallible: a `u16` is at most 5 digits.
        let _ = write!(cursor, "{status}");
        cap - cursor.len()
    };
    // `write!` of a `u16` emits ASCII digits only, so this never fails.
    std::str::from_utf8(&buf[..written]).unwrap_or("")
}

/// Record an HTTP request.
///
/// Resolved `IntCounter` / `Histogram` handles are cached per `(method, path, status)`
/// and `(method, path)` in a bounded sharded map so steady-state requests avoid
/// the `prometheus` crate's global `RwLock` + label-vector hashing on every hit
/// with zero heap allocation.
pub fn record_request(method: &str, path: &str, status: u16, duration_secs: f64) {
    let m = metrics();
    let cache = series_cache();
    let mut status_buf = [0u8; 5];
    let status_str = status_label(status, &mut status_buf);

    let mut key_buf = [0u8; 256];
    if let Some(len) = format_three(&mut key_buf, method, path, status_str) {
        // SAFETY: `method`, `path`, `status_str` are valid UTF-8 and `\0` is ASCII.
        let key = std::str::from_utf8(&key_buf[..len]).expect("UTF-8 segments + NUL");
        if let Some(counter) = cache.totals.get(key) {
            counter.inc();
        } else {
            let counter = m
                .http_requests_total
                .with_label_values(&[method, path, status_str]);
            counter.inc();
            if cache.totals.len() < MAX_CACHED_SERIES {
                cache.totals.insert(Box::<str>::from(key), counter);
            }
        }
    } else {
        m.http_requests_total
            .with_label_values(&[method, path, status_str])
            .inc();
    }

    if let Some(len) = format_two(&mut key_buf, method, path) {
        let key = std::str::from_utf8(&key_buf[..len]).expect("UTF-8 segments + NUL");
        if let Some(hist) = cache.durations.get(key) {
            hist.observe(duration_secs);
        } else {
            let hist = m
                .http_request_duration_seconds
                .with_label_values(&[method, path]);
            hist.observe(duration_secs);
            if cache.durations.len() < MAX_CACHED_SERIES {
                cache.durations.insert(Box::<str>::from(key), hist);
            }
        }
    } else {
        m.http_request_duration_seconds
            .with_label_values(&[method, path])
            .observe(duration_secs);
    }
}

/// Increment in-flight requests counter.
pub fn inc_in_flight() {
    metrics().http_requests_in_flight.inc();
}

/// Decrement in-flight requests counter.
pub fn dec_in_flight() {
    metrics().http_requests_in_flight.dec();
}
