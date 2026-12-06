use r2e_core::http::{Body, Request, StatusCode};
use r2e_core::type_list::BeanAccess;
use r2e_core::{AppBuilder, R2eConfig};
use r2e_prometheus::prometheus::IntCounter;
use r2e_core::config::Layered;
use r2e_prometheus::{resolve_config, Prometheus, PrometheusConfig, PrometheusRegistry};
use tower::ServiceExt;

// ── Tests ──────────────────────────────────────────────────────────────────

#[r2e_core::test]
async fn plugin_provides_prometheus_registry() {
    let app = AppBuilder::new()
        .plugin(Prometheus::new("/metrics"))
        .build_state()
        .await;

    // The plugin registers `PrometheusRegistry` in the provision list, so it
    // must be present in the resolved HList state by type.
    let _registry: PrometheusRegistry = app.state().get::<PrometheusRegistry>();
}

#[r2e_core::test]
async fn builder_register_includes_custom_collectors() {
    let counter = IntCounter::new("plugin_test_counter", "test").unwrap();
    let counter_clone = counter.clone();

    let _app = AppBuilder::new()
        .plugin(
            Prometheus::builder()
                .endpoint("/metrics")
                .namespace("test")
                .register(Box::new(counter_clone))
                .build(),
        )
        .build_state()
        .await;

    // Increment the counter and verify it shows up in encoded output
    counter.inc();
    let output = r2e_prometheus::encode_metrics();
    assert!(
        output.contains("plugin_test_counter"),
        "custom counter registered via builder should appear in metrics output"
    );
}

#[r2e_core::test]
async fn registry_bean_can_register_at_runtime() {
    let app = AppBuilder::new()
        .plugin(Prometheus::new("/metrics"))
        .build_state()
        .await;

    // Access the registry through the global function
    let reg = r2e_prometheus::registry();
    let gauge = r2e_prometheus::prometheus::IntGauge::new("runtime_gauge", "registered at runtime")
        .unwrap();
    gauge.set(99);

    reg.register(Box::new(gauge))
        .expect("runtime registration should succeed");

    let output = r2e_prometheus::encode_metrics();
    assert!(
        output.contains("runtime_gauge"),
        "gauge registered at runtime should appear in output"
    );

    // Also verify the bean is present in the resolved HList state by type.
    let _registry: PrometheusRegistry = app.state().get::<PrometheusRegistry>();
}

// ── Typed config: precedence + loading + validation (Phase 4) ────────────────

fn file_config() -> PrometheusConfig {
    PrometheusConfig {
        endpoint: Some("/file".into()),
        expose_endpoint: Some(true),
        namespace: Some("file_ns".into()),
        buckets: Some(vec![9.0]),
        exclude_paths: Some(vec!["/file-skip".into()]),
    }
}

#[test]
fn resolve_config_builder_setting_wins_over_file() {
    // Every knob is set by BOTH the builder and file config; the builder wins.
    let mut builder = Layered::<PrometheusConfig>::new();
    builder.set(|c| {
        c.endpoint = Some("/builder".into());
        c.expose_endpoint = Some(false);
        c.namespace = Some("builder_ns".into());
        c.buckets = Some(vec![1.0, 2.0]);
        c.exclude_paths = Some(vec!["/builder-skip".into()]);
    });
    let (endpoint, expose, cfg) = resolve_config(builder.resolve(Some(file_config())));
    assert_eq!(endpoint, "/builder");
    assert!(!expose);
    assert_eq!(cfg.namespace.as_deref(), Some("builder_ns"));
    assert_eq!(cfg.buckets, vec![1.0, 2.0]);
    assert_eq!(cfg.exclude_paths, vec!["/builder-skip".to_string()]);
}

#[test]
fn resolve_config_file_wins_over_preset_and_default() {
    // Builder set nothing; the file supplies every knob, over the preset.
    let preset = PrometheusConfig {
        endpoint: Some("/preset".into()),
        expose_endpoint: Some(false),
        namespace: Some("preset_ns".into()),
        ..PrometheusConfig::default()
    };
    let (endpoint, expose, cfg) =
        resolve_config(Layered::with_preset(preset.clone()).resolve(Some(file_config())));
    assert_eq!(endpoint, "/file");
    assert!(expose);
    assert_eq!(cfg.namespace.as_deref(), Some("file_ns"));
    assert_eq!(cfg.buckets, vec![9.0]);
    assert_eq!(cfg.exclude_paths, vec!["/file-skip".to_string()]);

    // No file: the preset supplies what it set, defaults the rest.
    let (endpoint, expose, cfg) = resolve_config(Layered::with_preset(preset).resolve(None));
    assert_eq!(endpoint, "/preset");
    assert!(!expose);
    assert_eq!(cfg.namespace.as_deref(), Some("preset_ns"));
    assert!(cfg.exclude_paths.is_empty());
}

#[test]
fn resolve_config_falls_back_to_defaults() {
    // Neither builder nor file set anything → built-in defaults.
    let (endpoint, expose, cfg) = resolve_config(PrometheusConfig::default());
    assert_eq!(endpoint, "/metrics");
    assert!(expose, "the endpoint is mounted by default");
    assert_eq!(cfg.namespace, None);
    assert!(cfg.exclude_paths.is_empty());
    assert!(!cfg.buckets.is_empty(), "default buckets are populated");
}

async fn status_of(router: r2e_core::http::Routes, path: &str) -> StatusCode {
    let req = Request::builder()
        .method("GET")
        .uri(path)
        .body(Body::empty())
        .unwrap();
    router.oneshot(req).await.unwrap().status()
}

/// `/metrics` is mounted in the Routes stage, inside the layer stack: a layer
/// installed before the plugin (here `HttpTrace`, which echoes `x-request-id`)
/// wraps it like any controller route.
#[r2e_core::test]
async fn metrics_endpoint_is_served_inside_the_layer_stack() {
    // `HttpTrace` skips `/metrics` by default (scrape traffic); trace it here
    // so the wrap is observable.
    let router = AppBuilder::new()
        .plugin(
            r2e_core::HttpTrace::builder()
                .exclude_paths(Vec::<String>::new())
                .build(),
        )
        .plugin(Prometheus::new("/metrics"))
        .build_state()
        .await
        .build();

    let response = router
        .oneshot(Request::get("/metrics").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        response.headers().contains_key("x-request-id"),
        "HttpTrace installed before the plugin must wrap /metrics"
    );
}

#[r2e_core::test]
async fn endpoint_is_driven_by_file_config() {
    // The builder does NOT set an endpoint, so the `prometheus.endpoint` file
    // value drives the metrics route. This proves file config reaches
    // `configure`.
    let config = R2eConfig::from_yaml_str("prometheus:\n  endpoint: /custom-metrics\n").unwrap();
    let app = AppBuilder::new()
        .override_config(config)
        .load_config::<()>()
        .plugin(Prometheus::builder().build())
        .build_state()
        .await;

    let router = app.build();
    assert_eq!(
        status_of(router.clone(), "/custom-metrics").await,
        StatusCode::OK,
        "endpoint from file config is served"
    );
    assert_eq!(
        status_of(router, "/metrics").await,
        StatusCode::NOT_FOUND,
        "the default endpoint is not mounted when file config overrides it"
    );
}

#[r2e_core::test]
async fn builder_endpoint_wins_over_file_config() {
    // `Prometheus::new` sets the endpoint explicitly, so it beats file config.
    let config = R2eConfig::from_yaml_str("prometheus:\n  endpoint: /from-file\n").unwrap();
    let app = AppBuilder::new()
        .override_config(config)
        .load_config::<()>()
        .plugin(Prometheus::new("/from-builder"))
        .build_state()
        .await;

    let router = app.build();
    assert_eq!(
        status_of(router.clone(), "/from-builder").await,
        StatusCode::OK
    );
    assert_eq!(status_of(router, "/from-file").await, StatusCode::NOT_FOUND);
}

#[r2e_core::test]
#[should_panic(expected = "Invalid configuration for plugin")]
async fn malformed_config_section_panics_at_boot() {
    // `prometheus.buckets` is a scalar string where a list of floats is
    // required — the same class of error a malformed controller `#[config]`
    // produces. Boot must fail with a validation error naming the plugin.
    let config = R2eConfig::from_yaml_str("prometheus:\n  buckets: not-a-list\n").unwrap();
    let _app = AppBuilder::new()
        .override_config(config)
        .load_config::<()>()
        .plugin(Prometheus::builder().build())
        .build_state()
        .await;
}

#[r2e_core::test]
async fn disabled_via_config_skips_route_and_layer_but_keeps_registry() {
    // `prometheus.enabled: false` gates the plugin's surface effects: the
    // `configure` step (which mounts the /metrics route and the tracking layer)
    // is skipped. The `PrometheusRegistry` bean is still provided, because the
    // type-level provision list is fixed at compile time.
    let config = R2eConfig::from_yaml_str("prometheus:\n  enabled: false\n").unwrap();
    let app = AppBuilder::new()
        .override_config(config)
        .load_config::<()>()
        .plugin(Prometheus::new("/metrics"))
        .build_state()
        .await;

    // Registry bean survives the disable — and stays USABLE: its accessors
    // lazily default-initialize the global registry instead of panicking
    // ("beans remain in the graph" contract of the enabled gate). The global
    // is process-wide, so an enabled test may have initialized it first; the
    // assertion that matters here is "no panic + registrable".
    let registry: PrometheusRegistry = app.state().get::<PrometheusRegistry>();
    let counter = prometheus::Counter::new("disabled_plugin_probe", "probe").unwrap();
    registry
        .register(Box::new(counter))
        .expect("handle of a disabled plugin must accept collectors without panicking");

    // But the /metrics route was never mounted.
    let router = app.build();
    assert_eq!(
        status_of(router, "/metrics").await,
        StatusCode::NOT_FOUND,
        "disabled plugin mounts no /metrics route"
    );
}

#[r2e_core::test]
async fn enabled_true_via_config_mounts_route() {
    // Explicit `enabled: true` behaves like the default: the /metrics route is
    // mounted.
    let config = R2eConfig::from_yaml_str("prometheus:\n  enabled: true\n").unwrap();
    let app = AppBuilder::new()
        .override_config(config)
        .load_config::<()>()
        .plugin(Prometheus::new("/metrics"))
        .build_state()
        .await;

    assert_eq!(status_of(app.build(), "/metrics").await, StatusCode::OK);
}

// ── Builder setters: each lands in its tier ──────────────────────────────────

#[test]
fn builder_setters_land_in_the_explicit_tier() {
    let (cfg, collectors) = Prometheus::builder()
        .preset(PrometheusConfig {
            namespace: Some("preset_ns".into()),
            ..Default::default()
        })
        .namespace("app")
        .buckets(&[0.5, 1.0])
        .exclude_paths(&["/a"])
        .exclude_path("/b")
        .register_all([
            Box::new(IntCounter::new("parts_a", "a").unwrap())
                as Box<dyn r2e_prometheus::prometheus::core::Collector>,
            Box::new(IntCounter::new("parts_b", "b").unwrap()),
        ])
        .build()
        .into_parts();

    assert_eq!(cfg.preset().namespace.as_deref(), Some("preset_ns"));
    let explicit = cfg.explicit();
    assert_eq!(explicit.namespace.as_deref(), Some("app"));
    assert_eq!(explicit.buckets.as_deref(), Some(&[0.5, 1.0][..]));
    assert_eq!(
        explicit.exclude_paths.as_deref(),
        Some(&["/a".to_string(), "/b".to_string()][..])
    );
    assert_eq!(collectors.len(), 2, "register_all keeps every collector");
}

#[test]
fn preset_constructor_sits_below_the_file() {
    let (cfg, _) = Prometheus::preset(PrometheusConfig {
        namespace: Some("preset_ns".into()),
        buckets: Some(vec![2.0]),
        ..Default::default()
    })
    .into_parts();
    assert_eq!(cfg.preset().buckets.as_deref(), Some(&[2.0][..]));
    let merged = cfg.resolve(Some(PrometheusConfig {
        namespace: Some("file_ns".into()),
        ..Default::default()
    }));
    assert_eq!(merged.namespace.as_deref(), Some("file_ns"));
    assert_eq!(merged.buckets.as_deref(), Some(&[2.0][..]));
}

#[test]
fn an_empty_builder_exclusion_list_lets_the_file_supply_one() {
    let (cfg, _) = Prometheus::builder().exclude_paths(&[]).build().into_parts();
    assert!(cfg.explicit().exclude_paths.is_none());
    let (_, _, metrics) = resolve_config(cfg.resolve(Some(file_config())));
    assert_eq!(metrics.exclude_paths, vec!["/file-skip".to_string()]);
}

// ── The registry bean and the metrics endpoint ───────────────────────────────

#[r2e_core::test]
async fn the_registry_bean_registers_on_the_global_registry() {
    let app = AppBuilder::new()
        .plugin(Prometheus::new("/metrics"))
        .build_state()
        .await;
    let bean: PrometheusRegistry = app.state().get::<PrometheusRegistry>();

    assert!(
        std::ptr::eq(bean.inner(), r2e_prometheus::registry()),
        "inner() is the shared global registry"
    );

    let gauge = r2e_prometheus::prometheus::IntGauge::new("bean_gauge", "via the bean").unwrap();
    bean.register(Box::new(gauge.clone()))
        .expect("first registration succeeds");
    assert!(
        r2e_prometheus::registry()
            .gather()
            .iter()
            .any(|f| f.name() == "bean_gauge"),
        "the bean registers on the global registry"
    );
    assert!(
        bean.register(Box::new(gauge)).is_err(),
        "a duplicate registration is reported, not swallowed"
    );
}

#[r2e_core::test]
async fn the_metrics_endpoint_serves_the_text_exposition() {
    let app = AppBuilder::new()
        .plugin(Prometheus::new("/metrics"))
        .build_state()
        .await;
    let gauge =
        r2e_prometheus::prometheus::IntGauge::new("endpoint_gauge", "scraped").unwrap();
    gauge.set(7);
    r2e_prometheus::registry()
        .register(Box::new(gauge))
        .unwrap();
    let res = app
        .build()
        .oneshot(Request::get("/metrics").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(
        res.headers().get("content-type").unwrap(),
        "text/plain; version=0.0.4; charset=utf-8"
    );
    let body = r2e_core::http::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    let body = String::from_utf8(body.to_vec()).unwrap();
    assert!(
        body.contains("endpoint_gauge 7"),
        "the body is the registry's exposition: {body}"
    );
}
