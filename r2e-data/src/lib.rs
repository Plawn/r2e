//! Shared datasource configuration, compile-time tag markers, rotating pool
//! state machine, and per-tenant DSN lookup contract shared by
//! `r2e-data-sqlx` and `r2e-data-diesel`.

use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use arc_swap::ArcSwap;
use r2e_core::config::LiveConfig;
use r2e_core::rt::CancelToken;
use r2e_core::prelude::ConfigProperties;

/// Compile-time name of a datasource, and with it the config section and the
/// bean type of its pool.
///
/// Implement it through [`datasource_tag!`] rather than by hand — the macro
/// keeps [`NAME`](Self::NAME) and [`CONFIG_PREFIX`](Self::CONFIG_PREFIX) in
/// step, which nothing else can (a `const` cannot concatenate strings).
pub trait DataSourceTag: Send + Sync + 'static {
    /// The datasource's name, or `None` for the app's default (unnamed) one.
    const NAME: Option<&'static str>;

    /// The YAML section the datasource reads: `datasource` for the default
    /// tag, `datasource.<name>` for a named one.
    const CONFIG_PREFIX: &'static str;
}

/// The app's single, unnamed datasource — config section `datasource`.
///
/// It is the default `Tag` of `DbPool`, so `DbPool<Postgres>` /
/// `DbPool<PgConnection>` is the default datasource's pool.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DefaultDataSource;

impl DataSourceTag for DefaultDataSource {
    const NAME: Option<&'static str> = None;
    const CONFIG_PREFIX: &'static str = "datasource";
}

/// Declare a named datasource tag: a zero-sized marker type implementing
/// [`DataSourceTag`], reading `datasource.<name>.*`.
///
/// ```ignore
/// r2e_data_sqlx::datasource_tag!(pub Reporting = "reporting");
/// ```
#[macro_export]
macro_rules! datasource_tag {
    ($(#[$meta:meta])* $vis:vis $name:ident = $key:literal) => {
        $(#[$meta])*
        #[derive(::core::fmt::Debug, ::core::clone::Clone, ::core::marker::Copy, Default)]
        $vis struct $name;

        impl $crate::DataSourceTag for $name {
            const NAME: ::core::option::Option<&'static str> = ::core::option::Option::Some($key);
            const CONFIG_PREFIX: &'static str = ::core::concat!("datasource.", $key);
        }
    };
}

/// The `datasource.*` (or `datasource.<name>.*`) configuration section shared
/// by SQLx and Diesel datasource plugins.
#[derive(ConfigProperties, Clone, Debug, Default)]
pub struct DataSourceConfig {
    /// Connection URL. Read as a **live** value too: the pool rotates onto a
    /// new URL published for this key at runtime.
    pub url: Option<String>,

    /// Maximum size of the connection pool.
    #[config(key = "max-connections")]
    pub max_connections: Option<u32>,

    /// Minimum number of idle connections the pool maintains.
    #[config(key = "min-connections")]
    pub min_connections: Option<u32>,

    /// How long acquiring a connection waits before timing out. Accepts an
    /// integer (seconds) or a duration string like `"10s"`, `"1m"`.
    #[config(key = "acquire-timeout")]
    pub acquire_timeout: Option<Duration>,

    /// Run attached migrations during boot. Default: `false`.
    #[config(key = "migrate-at-start", default = false)]
    pub migrate_at_start: bool,
}

/// Canonical health-indicator name for a datasource (`"db"` for the default
/// datasource, `"db:<name>"` for a named tag).
#[must_use]
pub fn datasource_health_name<Tag: DataSourceTag>(override_name: Option<String>) -> String {
    override_name.unwrap_or_else(|| match Tag::NAME {
        Some(tag) => format!("db:{tag}"),
        None => "db".to_string(),
    })
}

/// Active pool snapshot together with the monotonic generation and URL it was
/// built from — stored atomically in one `ArcSwap` cell so readers never
/// observe a torn `(pool, generation)` pair.
pub struct PoolGeneration<P> {
    pub pool: P,
    pub generation: u64,
    pub url: String,
}

/// Lock-free rotating pool core shared by SQLx and Diesel `DbPool` facades.
///
/// Owns the `ArcSwap<PoolGeneration<P>>`, the `LiveConfig<String>` URL handle,
/// and the last rotation error slot.
pub struct RotatingPoolCore<P> {
    current: ArcSwap<PoolGeneration<P>>,
    url: LiveConfig<String>,
    last_error: Mutex<Option<String>>,
}

impl<P: Clone> RotatingPoolCore<P> {
    /// Create a new rotating core at generation `0`.
    pub fn new(pool: P, initial_url: String, url: LiveConfig<String>) -> Self {
        Self {
            current: ArcSwap::from_pointee(PoolGeneration {
                pool,
                generation: 0,
                url: initial_url,
            }),
            url,
            last_error: Mutex::new(None),
        }
    }

    /// Clone the currently active pool and its generation as one consistent pair.
    #[must_use]
    pub fn snapshot(&self) -> (P, u64) {
        let current = self.current.load();
        (current.pool.clone(), current.generation)
    }

    /// Clone the currently active pool.
    #[must_use]
    pub fn current(&self) -> P {
        self.current.load().pool.clone()
    }

    /// Current pool generation. Incremented after each successful rotation.
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.current.load().generation
    }

    /// Whether the active generation was already built from `url`.
    #[must_use]
    pub fn is_on_url(&self, url: &str) -> bool {
        self.current.load().url == url
    }

    /// Last rotation error, if any.
    #[must_use]
    pub fn last_error(&self) -> Option<String> {
        self.last_error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Atomically publish `new_pool` for `url`, bumping the generation via
    /// `rcu` and clearing `last_error`. Returns the replaced `PoolGeneration`
    /// so backends that need to close old pools (SQLx) can do so.
    pub fn publish(&self, new_pool: P, url: String) -> Arc<PoolGeneration<P>> {
        let old = self.current.rcu(|current| {
            Arc::new(PoolGeneration {
                pool: new_pool.clone(),
                generation: current.generation + 1,
                url: url.clone(),
            })
        });
        *self.last_error.lock().unwrap_or_else(|e| e.into_inner()) = None;
        old
    }

    /// Record a rotation or live-config read error.
    pub fn record_error(&self, error: impl ToString) {
        *self.last_error.lock().unwrap_or_else(|e| e.into_inner()) = Some(error.to_string());
    }

    /// Drive the live-URL subscription until `shutdown`, invoking `rotate` on
    /// each URL update and recording any config or rotation error.
    pub async fn drive_rotation<F, Fut, E>(&self, shutdown: CancelToken, rotate: F)
    where
        F: Fn(String) -> Fut,
        Fut: Future<Output = Result<(), E>>,
        E: ToString,
    {
        self.url
            .subscribe()
            .drive(shutdown, |url| async {
                match url {
                    Ok(url) => {
                        if let Err(error) = rotate(url).await {
                            self.record_error(error);
                        }
                    }
                    Err(error) => self.record_error(error),
                }
            })
            .await;
    }
}

/// Shared per-tenant DSN lookup contract used by SQLx and Diesel `PoolSource`.
#[cfg(feature = "tenant")]
pub mod tenant {
    use std::future::Future;

    use r2e_tenant::{BoxError, BoxFuture, TenantId};

    /// Boxed per-tenant DSN lookup behind SQLx and Diesel `PoolSource`.
    pub trait DsnLookup: Send + Sync + 'static {
        fn dsn(&self, tenant: TenantId) -> BoxFuture<'static, Result<Option<String>, BoxError>>;
    }

    impl<F, Fut> DsnLookup for F
    where
        F: Fn(TenantId) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Option<String>, BoxError>> + Send + 'static,
    {
        fn dsn(&self, tenant: TenantId) -> BoxFuture<'static, Result<Option<String>, BoxError>> {
            Box::pin(self(tenant))
        }
    }
}
