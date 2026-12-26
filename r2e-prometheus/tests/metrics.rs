use r2e_prometheus::prometheus::IntCounter;
use r2e_prometheus::{encode_metrics, init_metrics, is_initialized, registry, MetricsConfig};

// NOTE: All tests share the same process-level OnceLock<Metrics>.
// The first call to init_metrics() wins; subsequent calls return the existing instance.

#[test]
fn is_initialized_returns_true_after_init() {
    let config = MetricsConfig::default();
    init_metrics(&config);
    assert!(is_initialized());
}

#[test]
fn registry_returns_valid_registry() {
    let config = MetricsConfig::default();
    init_metrics(&config);
    let reg = registry();
    // Should be able to gather metrics from it
    let families = reg.gather();
    assert!(
        !families.is_empty(),
        "built-in HTTP metrics should be registered"
    );
}

#[test]
fn custom_collector_appears_in_encode() {
    let config = MetricsConfig::default();
    init_metrics(&config);

    let counter = IntCounter::new("test_custom_counter", "A test counter").unwrap();
    counter.inc();

    registry()
        .register(Box::new(counter))
        .expect("should register custom collector");

    let output = encode_metrics();
    assert!(
        output.contains("test_custom_counter"),
        "custom counter should appear in metrics output"
    );
}

#[test]
fn record_request_accumulates_through_cached_handles_and_long_paths() {
    use r2e_prometheus::{metrics, HttpMetricsRecorder, PrometheusRecorder};

    init_metrics(&MetricsConfig::default());
    let recorder = PrometheusRecorder;

    for _ in 0..5 {
        recorder.record_request("GET", "/cached-series-test", 200, 0.01);
    }
    recorder.record_request("GET", "/cached-series-test", 404, 0.02);

    // Path exceeding the 256-byte stack key buffer still records cleanly via fallback.
    let long_path = format!("/{}", "a".repeat(300));
    recorder.record_request("POST", &long_path, 201, 0.05);

    let m = metrics();
    assert_eq!(
        m.http_requests_total
            .with_label_values(&["GET", "/cached-series-test", "200"])
            .get(),
        5
    );
    assert_eq!(
        m.http_requests_total
            .with_label_values(&["GET", "/cached-series-test", "404"])
            .get(),
        1
    );
    assert_eq!(
        m.http_request_duration_seconds
            .with_label_values(&["GET", "/cached-series-test"])
            .get_sample_count(),
        6
    );
    assert_eq!(
        m.http_requests_total
            .with_label_values(&["POST", &long_path, "201"])
            .get(),
        1
    );
}
