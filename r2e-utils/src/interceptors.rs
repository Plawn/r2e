use std::future::Future;
use std::time::Duration;

use r2e_core::decorators::interceptors::{Interceptor, InterceptorContext};

/// Log level for `Logged` and `Timed` interceptors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogLevel {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
}

/// Log a message at the given level using `tracing`.
pub fn log_at_level(level: LogLevel, method: &str, msg: &str) {
    log_args_at_level(level, method, format_args!("{}", msg))
}

/// Same as [`log_at_level`], but takes pre-formatted [`Arguments`] instead of a
/// `&str`.
///
/// The interceptors below log once per request; going through `&format!(..)`
/// would heap-allocate the message on every one of them, even when the level is
/// filtered out. `format_args!` renders straight into the subscriber's buffer.
///
/// [`Arguments`]: std::fmt::Arguments
fn log_args_at_level(level: LogLevel, method: &str, args: std::fmt::Arguments<'_>) {
    match level {
        LogLevel::Trace => tracing::trace!(method = method, "{}", args),
        LogLevel::Debug => tracing::debug!(method = method, "{}", args),
        LogLevel::Info => tracing::info!(method = method, "{}", args),
        LogLevel::Warn => tracing::warn!(method = method, "{}", args),
        LogLevel::Error => tracing::error!(method = method, "{}", args),
    }
}

// ---------------------------------------------------------------------------
// Logged
// ---------------------------------------------------------------------------

/// Logs entry and exit of a method at the specified level.
pub struct Logged {
    pub level: LogLevel,
}

impl Logged {
    pub fn new() -> Self {
        Logged {
            level: LogLevel::Info,
        }
    }
    pub fn info() -> Self {
        Logged {
            level: LogLevel::Info,
        }
    }
    pub fn debug() -> Self {
        Logged {
            level: LogLevel::Debug,
        }
    }
    pub fn warn() -> Self {
        Logged {
            level: LogLevel::Warn,
        }
    }
    pub fn trace() -> Self {
        Logged {
            level: LogLevel::Trace,
        }
    }
    pub fn error() -> Self {
        Logged {
            level: LogLevel::Error,
        }
    }
    pub fn level(level: LogLevel) -> Self {
        Logged { level }
    }
}

impl Default for Logged {
    fn default() -> Self {
        Self::new()
    }
}

impl r2e_core::SelfBuilt for Logged {}

impl<R: Send> Interceptor<R> for Logged {
    fn around<F, Fut>(&self, ctx: InterceptorContext, next: F) -> impl Future<Output = R> + Send
    where
        F: FnOnce() -> Fut + Send,
        Fut: Future<Output = R> + Send,
    {
        let level = self.level;
        let method_name = ctx.method_name;
        async move {
            log_at_level(level, method_name, "entering");
            let result = next().await;
            log_at_level(level, method_name, "exiting");
            result
        }
    }
}

// ---------------------------------------------------------------------------
// Timed
// ---------------------------------------------------------------------------

/// Measures and logs the execution time of a method.
///
/// If `threshold_ms` is set, only logs when execution exceeds the threshold.
pub struct Timed {
    pub level: LogLevel,
    pub threshold_ms: Option<u64>,
}

impl Timed {
    pub fn new() -> Self {
        Timed {
            level: LogLevel::Info,
            threshold_ms: None,
        }
    }
    pub fn info() -> Self {
        Timed {
            level: LogLevel::Info,
            threshold_ms: None,
        }
    }
    pub fn debug() -> Self {
        Timed {
            level: LogLevel::Debug,
            threshold_ms: None,
        }
    }
    pub fn warn() -> Self {
        Timed {
            level: LogLevel::Warn,
            threshold_ms: None,
        }
    }
    pub fn threshold(ms: u64) -> Self {
        Timed {
            level: LogLevel::Info,
            threshold_ms: Some(ms),
        }
    }
    pub fn threshold_warn(ms: u64) -> Self {
        Timed {
            level: LogLevel::Warn,
            threshold_ms: Some(ms),
        }
    }
}

impl Default for Timed {
    fn default() -> Self {
        Self::new()
    }
}

impl r2e_core::SelfBuilt for Timed {}

impl<R: Send> Interceptor<R> for Timed {
    fn around<F, Fut>(&self, ctx: InterceptorContext, next: F) -> impl Future<Output = R> + Send
    where
        F: FnOnce() -> Fut + Send,
        Fut: Future<Output = R> + Send,
    {
        let level = self.level;
        let threshold_ms = self.threshold_ms;
        let method_name = ctx.method_name;
        async move {
            let start = std::time::Instant::now();
            let result = next().await;
            let elapsed_ms = start.elapsed().as_millis() as u64;
            match threshold_ms {
                Some(threshold) if elapsed_ms <= threshold => {}
                _ => log_args_at_level(
                    level,
                    method_name,
                    format_args!("elapsed_ms={elapsed_ms}"),
                ),
            }
            result
        }
    }
}

// ---------------------------------------------------------------------------
// Cache
// ---------------------------------------------------------------------------

/// Caches the response of a method using the application's
/// [`CacheStore`](r2e_cache::CacheStore) bean.
///
/// `Cache` is the *spec*: the store (an `Arc<dyn CacheStore>` bean) is
/// declared in `Deps` — a missing store is a compile error at
/// `register_controller()` — and pulled once at wiring time into the built
/// [`CacheInterceptor`]. Provide one on the builder:
///
/// ```ignore
/// .provide(r2e_cache::InMemoryStore::shared())   // Arc<dyn CacheStore>
/// ```
///
/// Works with `r2e_core::http::Json<T>` where `T: Serialize + DeserializeOwned`.
///
/// # Usage
/// ```ignore
/// #[intercept(Cache::ttl(30))]
/// #[intercept(Cache::ttl(30).group("users"))]
/// #[intercept(Cache::with_key(30, format!("user:{}", id)))]
/// ```
pub struct Cache {
    ttl: Duration,
    key: Option<String>,
    group: Option<String>,
}

impl Cache {
    pub fn ttl(seconds: u64) -> Self {
        Cache {
            ttl: Duration::from_secs(seconds),
            key: None,
            group: None,
        }
    }

    pub fn with_key(seconds: u64, key: String) -> Self {
        Cache {
            ttl: Duration::from_secs(seconds),
            key: Some(key),
            group: None,
        }
    }

    pub fn group(mut self, group: &str) -> Self {
        self.group = Some(group.into());
        self
    }

    /// Build the cache key for one call site.
    ///
    /// This runs per request — the interceptor is built once but may be shared
    /// by every route of a controller (`#[intercept]` on the impl block), so
    /// the key cannot be precomputed: it depends on the `&'static str` method
    /// name the caller passes in. It is written as a single `format!` so at
    /// least only one `String` is allocated instead of two.
    fn full_key(&self, controller_name: &str, method_name: &str) -> String {
        let suffix = self.key.as_deref().unwrap_or("default");
        match self.group.as_deref().filter(|g| !g.is_empty()) {
            Some(prefix) => format!("{}:{}", prefix, suffix),
            None => format!("__{}_{}:{}", controller_name, method_name, suffix),
        }
    }
}

/// The built product of the [`Cache`] spec: holds the resolved store.
pub struct CacheInterceptor {
    store: std::sync::Arc<dyn r2e_cache::CacheStore>,
    config: Cache,
}

impl r2e_core::DecoratorSpec for Cache {
    type Product = CacheInterceptor;
    type Deps = r2e_core::type_list::TCons<
        std::sync::Arc<dyn r2e_cache::CacheStore>,
        r2e_core::type_list::TNil,
    >;

    fn build(self, ctx: &r2e_core::BeanContext) -> CacheInterceptor {
        CacheInterceptor {
            store: ctx.get(),
            config: self,
        }
    }
}

impl<R> Interceptor<R> for CacheInterceptor
where
    R: r2e_core::Cacheable,
{
    fn around<F, Fut>(&self, ctx: InterceptorContext, next: F) -> impl Future<Output = R> + Send
    where
        F: FnOnce() -> Fut + Send,
        Fut: Future<Output = R> + Send,
    {
        let store = self.store.clone();
        let key = self.config.full_key(ctx.controller_name, ctx.method_name);
        let ttl = self.config.ttl;
        async move {
            // Cache hit — use synchronous fast path when supported (avoids
            // boxing a `Future` on every in-memory lookup).
            let cached = match store.try_get_sync(&key) {
                Some(hit) => hit,
                None => store.get(&key).await,
            };
            if let Some(cached) = cached {
                if let Some(val) = R::from_cache(&cached) {
                    return val;
                }
                // Deserialization failed — remove stale entry
                if !store.try_remove_sync(&key) {
                    store.remove(&key).await;
                }
            }
            // Cache miss
            let result = next().await;
            if let Some(bytes) = result.to_cache() {
                if let Err(bytes) = store.try_set_sync(&key, bytes, ttl) {
                    store.set(&key, bytes, ttl).await;
                }
            }
            result
        }
    }
}

// ---------------------------------------------------------------------------
// CacheInvalidate
// ---------------------------------------------------------------------------

/// Invalidates all cache entries in a named group after the wrapped method executes.
///
/// Like [`Cache`], this is a spec: the store bean is resolved once at wiring
/// time into the built [`CacheInvalidateInterceptor`].
///
/// # Usage
/// ```ignore
/// #[intercept(CacheInvalidate::group("users"))]
/// ```
pub struct CacheInvalidate {
    group: String,
}

impl CacheInvalidate {
    pub fn group(name: &str) -> Self {
        CacheInvalidate { group: name.into() }
    }
}

/// The built product of the [`CacheInvalidate`] spec.
pub struct CacheInvalidateInterceptor {
    store: std::sync::Arc<dyn r2e_cache::CacheStore>,
    /// The group name with its `:` separator already appended, shared behind an
    /// `Arc` — it is fixed for the life of the interceptor, so neither the
    /// `String` clone nor the `format!` belongs on the per-request path.
    prefix: std::sync::Arc<str>,
}

impl r2e_core::DecoratorSpec for CacheInvalidate {
    type Product = CacheInvalidateInterceptor;
    type Deps = r2e_core::type_list::TCons<
        std::sync::Arc<dyn r2e_cache::CacheStore>,
        r2e_core::type_list::TNil,
    >;

    fn build(self, ctx: &r2e_core::BeanContext) -> CacheInvalidateInterceptor {
        CacheInvalidateInterceptor {
            store: ctx.get(),
            prefix: format!("{}:", self.group).into(),
        }
    }
}

impl<R: Send> Interceptor<R> for CacheInvalidateInterceptor {
    fn around<F, Fut>(&self, _ctx: InterceptorContext, next: F) -> impl Future<Output = R> + Send
    where
        F: FnOnce() -> Fut + Send,
        Fut: Future<Output = R> + Send,
    {
        let store = self.store.clone();
        let prefix = std::sync::Arc::clone(&self.prefix);
        async move {
            let result = next().await;
            if !store.try_remove_by_prefix_sync(&prefix) {
                store.remove_by_prefix(&prefix).await;
            }
            result
        }
    }
}

// ---------------------------------------------------------------------------
// Counted
// ---------------------------------------------------------------------------

/// Increments a named counter on each invocation, logged via `tracing`.
///
/// # Usage
/// ```ignore
/// #[intercept(Counted::new("user_list_total"))]
/// async fn list(&self) -> Json<Vec<User>> { ... }
/// ```
pub struct Counted {
    pub metric_name: String,
    pub level: LogLevel,
}

impl Counted {
    /// Create a counter with the given metric name.
    pub fn new(name: &str) -> Self {
        Self {
            metric_name: name.to_string(),
            level: LogLevel::Info,
        }
    }

    /// Set the log level for the counter event.
    pub fn with_level(mut self, level: LogLevel) -> Self {
        self.level = level;
        self
    }
}

impl r2e_core::SelfBuilt for Counted {}

impl<R: Send> Interceptor<R> for Counted {
    fn around<F, Fut>(&self, ctx: InterceptorContext, next: F) -> impl Future<Output = R> + Send
    where
        F: FnOnce() -> Fut + Send,
        Fut: Future<Output = R> + Send,
    {
        // Borrowed, not cloned: the metric name is fixed for the life of the
        // interceptor and this future is awaited in place at the call site.
        let metric_name = self.metric_name.as_str();
        let level = self.level;
        let method_name = ctx.method_name;
        async move {
            let result = next().await;
            log_args_at_level(
                level,
                method_name,
                format_args!("counted metric={metric_name}"),
            );
            result
        }
    }
}

// ---------------------------------------------------------------------------
// MetricTimed
// ---------------------------------------------------------------------------

/// Records the execution duration as a named metric, logged via `tracing`.
///
/// # Usage
/// ```ignore
/// #[intercept(MetricTimed::new("user_list_duration"))]
/// async fn list(&self) -> Json<Vec<User>> { ... }
/// ```
pub struct MetricTimed {
    pub metric_name: String,
    pub level: LogLevel,
}

impl MetricTimed {
    /// Create a duration metric with the given name.
    pub fn new(name: &str) -> Self {
        Self {
            metric_name: name.to_string(),
            level: LogLevel::Info,
        }
    }

    /// Set the log level for the duration event.
    pub fn with_level(mut self, level: LogLevel) -> Self {
        self.level = level;
        self
    }
}

impl r2e_core::SelfBuilt for MetricTimed {}

impl<R: Send> Interceptor<R> for MetricTimed {
    fn around<F, Fut>(&self, ctx: InterceptorContext, next: F) -> impl Future<Output = R> + Send
    where
        F: FnOnce() -> Fut + Send,
        Fut: Future<Output = R> + Send,
    {
        // Borrowed, not cloned — see `Counted` above.
        let metric_name = self.metric_name.as_str();
        let level = self.level;
        let method_name = ctx.method_name;
        async move {
            let start = std::time::Instant::now();
            let result = next().await;
            let elapsed_ms = start.elapsed().as_millis() as u64;
            log_args_at_level(
                level,
                method_name,
                format_args!("metric={metric_name} elapsed_ms={elapsed_ms}"),
            );
            result
        }
    }
}
