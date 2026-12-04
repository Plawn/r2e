use r2e_core::decorators::interceptors::{Interceptor, InterceptorContext};
use r2e_core::DecoratorSpec;
use r2e_utils::{Cache, CacheInvalidate, LogLevel, Logged, Timed};

fn test_ctx() -> InterceptorContext {
    InterceptorContext {
        method_name: "test_method",
        controller_name: "TestController",
    }
}

/// Resolve a bean context holding a shared in-memory cache store, mirroring
/// what `register_controller()` gives `DecoratorSpec::build`.
async fn store_ctx(
    store: std::sync::Arc<dyn r2e_cache::CacheStore>,
) -> r2e_core::beans::BeanContext {
    let mut registry = r2e_core::BeanRegistry::new();
    registry.provide(store);
    registry.resolve().await.expect("graph must resolve")
}

#[r2e_core::test]
async fn test_logged_interceptor() {
    let logged = Logged::info();
    let result = logged.around(test_ctx(), || async { 42 }).await;
    assert_eq!(result, 42);
}

#[r2e_core::test]
async fn test_logged_constructors() {
    assert_eq!(Logged::new().level, LogLevel::Info);
    assert_eq!(Logged::info().level, LogLevel::Info);
    assert_eq!(Logged::debug().level, LogLevel::Debug);
    assert_eq!(Logged::warn().level, LogLevel::Warn);
    assert_eq!(Logged::trace().level, LogLevel::Trace);
    assert_eq!(Logged::error().level, LogLevel::Error);
    assert_eq!(Logged::level(LogLevel::Warn).level, LogLevel::Warn);
}

#[r2e_core::test]
async fn test_timed_interceptor() {
    let timed = Timed::info();
    let result = timed.around(test_ctx(), || async { "hello" }).await;
    assert_eq!(result, "hello");
}

#[r2e_core::test]
async fn test_timed_with_threshold() {
    let timed = Timed::threshold_warn(1000);
    let ctx = InterceptorContext {
        method_name: "fast_method",
        controller_name: "TestController",
    };
    // Fast call should not log (threshold not exceeded)
    let result = timed.around(ctx, || async { 99 }).await;
    assert_eq!(result, 99);
}

#[r2e_core::test]
async fn test_timed_constructors() {
    assert_eq!(Timed::new().level, LogLevel::Info);
    assert!(Timed::new().threshold_ms.is_none());
    assert_eq!(Timed::info().level, LogLevel::Info);
    assert_eq!(Timed::debug().level, LogLevel::Debug);
    assert_eq!(Timed::warn().level, LogLevel::Warn);
    assert_eq!(Timed::threshold(100).threshold_ms, Some(100));
    assert_eq!(Timed::threshold_warn(200).level, LogLevel::Warn);
    assert_eq!(Timed::threshold_warn(200).threshold_ms, Some(200));
}

#[r2e_core::test]
async fn test_nested_interceptors() {
    let logged = Logged::debug();
    let timed = Timed::info();

    let result = logged
        .around(test_ctx(), move || async move {
            timed
                .around(test_ctx(), || async move { "nested_result" })
                .await
        })
        .await;
    assert_eq!(result, "nested_result");
}

#[r2e_core::test]
async fn test_cache_interceptor() {
    let store = r2e_cache::InMemoryStore::shared();
    let bean_ctx = store_ctx(store).await;

    let ctx = InterceptorContext {
        method_name: "cached_method",
        controller_name: "TestController",
    };

    let cache = Cache::ttl(60).build(&bean_ctx);
    // First call -- cache miss
    let result: r2e_core::http::Json<Vec<String>> = cache
        .around(ctx, || async {
            r2e_core::http::Json(vec!["a".to_string(), "b".to_string()])
        })
        .await;
    assert_eq!(result.0, vec!["a".to_string(), "b".to_string()]);

    // Second call -- cache hit (same key, same store)
    let cache2 = Cache::ttl(60).build(&bean_ctx);
    let ctx2 = InterceptorContext {
        method_name: "cached_method",
        controller_name: "TestController",
    };
    let result2: r2e_core::http::Json<Vec<String>> = cache2
        .around(ctx2, || async {
            // Should NOT be called because of cache hit
            r2e_core::http::Json(vec!["c".to_string()])
        })
        .await;
    assert_eq!(result2.0, vec!["a".to_string(), "b".to_string()]);
}

#[r2e_core::test]
async fn test_cache_invalidate_interceptor() {
    let store = r2e_cache::InMemoryStore::shared();
    let bean_ctx = store_ctx(store.clone()).await;

    let ctx = InterceptorContext {
        method_name: "create",
        controller_name: "TestController",
    };

    // Pre-populate cache under group prefix
    store
        .set(
            "mygroup:item1",
            bytes::Bytes::from("\"val\""),
            std::time::Duration::from_secs(60),
        )
        .await;

    let invalidator = CacheInvalidate::group("mygroup").build(&bean_ctx);
    let result = invalidator.around(ctx, || async { 42 }).await;
    assert_eq!(result, 42);

    // Entry should be gone
    assert_eq!(store.get("mygroup:item1").await, None);
}

// ── Log output ──────────────────────────────────────────────────────────────

/// One captured event: its level, `method` field and message.
type Captured = std::sync::Arc<std::sync::Mutex<Vec<(tracing::Level, String, String)>>>;

/// A minimal subscriber recording every event (no dependency on
/// `tracing-subscriber`). Installed per thread with `set_default`, so the
/// tests run on a current-thread runtime.
struct Capture(Captured);

#[derive(Default)]
struct Fields {
    method: String,
    message: String,
}

impl tracing::field::Visit for Fields {
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        if field.name() == "method" {
            self.method = value.to_string();
        }
    }
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        match field.name() {
            "message" => self.message = format!("{value:?}"),
            "method" => self.method = format!("{value:?}"),
            _ => {}
        }
    }
}

impl tracing::Subscriber for Capture {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        let mut fields = Fields::default();
        event.record(&mut fields);
        self.0
            .lock()
            .unwrap()
            .push((*event.metadata().level(), fields.method, fields.message));
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

fn capture() -> (Captured, tracing::subscriber::DefaultGuard) {
    let events = Captured::default();
    let guard = tracing::subscriber::set_default(Capture(events.clone()));
    (events, guard)
}

fn snapshot(events: &Captured) -> Vec<(tracing::Level, String, String)> {
    events.lock().unwrap().clone()
}

#[test]
fn log_at_level_emits_at_each_level() {
    let (events, _guard) = capture();
    for level in [
        LogLevel::Trace,
        LogLevel::Debug,
        LogLevel::Info,
        LogLevel::Warn,
        LogLevel::Error,
    ] {
        r2e_utils::log_at_level(level, "m", "hello");
    }
    let levels: Vec<_> = snapshot(&events).into_iter().map(|e| e.0).collect();
    assert_eq!(
        levels,
        [
            tracing::Level::TRACE,
            tracing::Level::DEBUG,
            tracing::Level::INFO,
            tracing::Level::WARN,
            tracing::Level::ERROR,
        ]
    );
    let all = snapshot(&events);
    assert!(all.iter().all(|e| e.1 == "m" && e.2 == "hello"), "{all:?}");
}

#[r2e_core::test(flavor = "current_thread")]
async fn logged_logs_entry_and_exit_at_its_level() {
    let (events, _guard) = capture();
    let result = Logged::warn().around(test_ctx(), || async { 7 }).await;
    assert_eq!(result, 7);

    let expected = |msg: &str| (tracing::Level::WARN, "test_method".to_string(), msg.to_string());
    assert_eq!(snapshot(&events), [expected("entering"), expected("exiting")]);
}

#[r2e_core::test(flavor = "current_thread")]
async fn timed_logs_the_elapsed_time() {
    let (events, _guard) = capture();
    Timed::debug().around(test_ctx(), || async {}).await;

    let all = snapshot(&events);
    assert_eq!(all.len(), 1, "{all:?}");
    assert_eq!(all[0].0, tracing::Level::DEBUG);
    assert_eq!(all[0].1, "test_method");
    assert!(all[0].2.starts_with("elapsed_ms="), "{all:?}");
}

#[r2e_core::test(flavor = "current_thread")]
async fn timed_logs_only_above_its_threshold() {
    let (events, _guard) = capture();

    // Well under the threshold: silent.
    Timed::threshold_warn(60_000)
        .around(test_ctx(), || async {})
        .await;
    assert_eq!(snapshot(&events), []);

    // Over a zero threshold: logged.
    Timed::threshold_warn(0)
        .around(test_ctx(), || async {
            std::thread::sleep(std::time::Duration::from_millis(5));
        })
        .await;
    let all = snapshot(&events);
    assert_eq!(all.len(), 1, "{all:?}");
    assert_eq!(all[0].0, tracing::Level::WARN);
}

// ── Cache keys ──────────────────────────────────────────────────────────────

async fn cached(cache: &impl Interceptor<r2e_core::http::Json<u32>>, method: &'static str, value: u32) -> u32 {
    let ctx = InterceptorContext {
        method_name: method,
        controller_name: "TestController",
    };
    cache
        .around(ctx, || async move { r2e_core::http::Json(value) })
        .await
        .0
}

/// Without a group, each method of each controller caches under its own key.
#[r2e_core::test]
async fn cache_keys_are_per_method_without_a_group() {
    let store = r2e_cache::InMemoryStore::shared();
    let bean_ctx = store_ctx(store.clone()).await;
    let cache = Cache::ttl(60).build(&bean_ctx);

    assert_eq!(cached(&cache, "first", 1).await, 1);
    assert_eq!(cached(&cache, "second", 2).await, 2);
    assert_eq!(cached(&cache, "first", 3).await, 1);
    assert!(store.get("__TestController_first:default").await.is_some());

    // An empty group is no group.
    let cache = Cache::ttl(60).group("").build(&bean_ctx);
    assert_eq!(cached(&cache, "third", 4).await, 4);
    assert!(store.get("__TestController_third:default").await.is_some());
}

/// A group replaces the per-method prefix, so `CacheInvalidate::group` can
/// clear it.
#[r2e_core::test]
async fn cache_keys_use_the_group_prefix() {
    let store = r2e_cache::InMemoryStore::shared();
    let bean_ctx = store_ctx(store.clone()).await;
    let cache = Cache::with_key(60, "list".to_string())
        .group("users")
        .build(&bean_ctx);

    assert_eq!(cached(&cache, "list", 1).await, 1);
    assert!(store.get("users:list").await.is_some());

    CacheInvalidate::group("users")
        .build(&bean_ctx)
        .around(test_ctx(), || async {})
        .await;
    assert_eq!(cached(&cache, "list", 2).await, 2);
}
