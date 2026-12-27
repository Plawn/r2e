use std::fmt;
use std::marker::PhantomData;
use std::sync::Arc;

use diesel::r2d2::{ConnectionManager, Pool, R2D2Connection};
use diesel::Connection;
use r2e_core::config::LiveConfig;
use r2e_core::rt::CancelToken;
use r2e_core::{BeanContext, ServiceComponent};
use r2e_data::{DataSourceTag, DefaultDataSource, RotatingPoolCore};

/// Error building or rotating a Diesel [`DbPool`].
#[derive(Debug, Clone)]
pub struct PoolError(pub String);

impl fmt::Display for PoolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for PoolError {}

/// Builds a fresh r2d2 pool for a given database URL. Cloned into a blocking
/// task on every rotation, since r2d2's pool builder itself is blocking.
pub type PoolFactory<Conn> =
    Arc<dyn Fn(String) -> Result<Pool<ConnectionManager<Conn>>, PoolError> + Send + Sync>;

/// Diesel r2d2 pool facade that can rotate to a new underlying pool at runtime.
///
/// The active pool is swapped atomically, so `current()` stays lock-free on the
/// per-request path. Unlike SQLx's async pool, r2d2 builds pools on a blocking
/// thread, so rotation rebuilds via a [`PoolFactory`] inside `spawn_blocking`.
/// `Tag` names the datasource the pool belongs to. It defaults to
/// [`DefaultDataSource`] (config section `datasource`), so `DbPool<Conn>` is
/// the app's single database; a named one — minted with
/// [`datasource_tag!`](crate::datasource_tag) — is a *different* bean type, so
/// several can be injected side by side.
pub struct DbPool<Conn, Tag = DefaultDataSource>
where
    Conn: Connection + R2D2Connection + 'static,
{
    inner: Arc<Inner<Conn>>,
    /// `fn() -> Tag` (not `Tag`): the marker must not make the pool's
    /// auto-traits depend on it, and the pool never holds a `Tag` value.
    tag: PhantomData<fn() -> Tag>,
}

impl<Conn, Tag> Clone for DbPool<Conn, Tag>
where
    Conn: Connection + R2D2Connection + 'static,
{
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
            tag: PhantomData,
        }
    }
}

struct Inner<Conn>
where
    Conn: Connection + R2D2Connection + 'static,
{
    core: RotatingPoolCore<Pool<ConnectionManager<Conn>>>,
    factory: PoolFactory<Conn>,
}

impl<Conn, Tag> DbPool<Conn, Tag>
where
    Conn: Connection + R2D2Connection + Send + 'static,
{
    /// Build the initial pool from a runtime live-config URL.
    pub async fn connect(url: LiveConfig<String>) -> Result<Self, PoolError> {
        Self::connect_with(default_factory::<Conn>(), url).await
    }

    /// Build the initial pool with an explicit pool factory, e.g. to customise
    /// r2d2 pool sizing per rotation.
    pub async fn connect_with(
        factory: PoolFactory<Conn>,
        url: LiveConfig<String>,
    ) -> Result<Self, PoolError> {
        let initial_url = url.get().map_err(|error| PoolError(error.to_string()))?;
        let current = build_pool(&factory, initial_url.clone()).await?;
        Ok(Self {
            inner: Arc::new(Inner {
                core: RotatingPoolCore::new(current, initial_url, url),
                factory,
            }),
            tag: PhantomData,
        })
    }

    /// Clone the currently active r2d2 pool and its generation as one
    /// consistent pair.
    #[must_use]
    pub fn snapshot(&self) -> (Pool<ConnectionManager<Conn>>, u64) {
        self.inner.core.snapshot()
    }

    /// Clone the currently active r2d2 pool.
    ///
    /// Prefer [`Self::snapshot`] when the generation matters: reading the pool
    /// and the generation separately can straddle a rotation.
    #[must_use]
    pub fn current(&self) -> Pool<ConnectionManager<Conn>> {
        self.inner.core.current()
    }

    /// Current pool generation. Incremented after each successful rotation.
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.inner.core.generation()
    }

    /// Last rotation error, if any.
    #[must_use]
    pub fn last_error(&self) -> Option<String> {
        self.inner.core.last_error()
    }

    /// Rotate to `url` now, bypassing the live-config watch loop.
    ///
    /// Exposed for tests and operational tooling; the supported path is the
    /// [`ServiceComponent`] loop reacting to the live-config value.
    #[doc(hidden)]
    pub async fn rotate_to(&self, url: impl Into<String>) -> Result<(), PoolError> {
        self.rotate_to_url(url.into()).await
    }

    async fn rotate_to_url(&self, url: String) -> Result<(), PoolError> {
        if self.inner.core.is_on_url(&url) {
            return Ok(());
        }
        let new_pool = build_pool(&self.inner.factory, url.clone()).await?;
        // Replacing the snapshot drops our handle to the old pool; any handle
        // handed out by `current()`/`snapshot()` and any in-flight
        // `PooledConnection` keeps the underlying r2d2 pool alive on its own,
        // so there is nothing to close and no closed-pool window to retry
        // around (unlike SQLx, whose rotation closes the old pool).
        let _old = self.inner.core.publish(new_pool, url);
        Ok(())
    }
}

impl<Conn, Tag> fmt::Debug for DbPool<Conn, Tag>
where
    Conn: Connection + R2D2Connection + 'static,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DbPool")
            .field("generation", &self.generation())
            .field("last_error", &self.last_error())
            .finish_non_exhaustive()
    }
}

impl<Conn, Tag> ServiceComponent for DbPool<Conn, Tag>
where
    Conn: Connection + R2D2Connection + Send + 'static,
    Tag: DataSourceTag,
{
    /// The pool is itself the bean: `from_context` reads it back by type.
    type Deps = r2e_core::type_list::TCons<Self, r2e_core::type_list::TNil>;

    fn from_context(ctx: &BeanContext) -> Self {
        ctx.get::<Self>()
    }

    async fn start(self, shutdown: CancelToken) {
        self.inner
            .core
            .drive_rotation(shutdown, |url| self.rotate_to_url(url))
            .await;
    }
}

pub(crate) fn default_factory<Conn>() -> PoolFactory<Conn>
where
    Conn: Connection + R2D2Connection + Send + 'static,
{
    Arc::new(|url| {
        let manager = ConnectionManager::<Conn>::new(url);
        Pool::builder()
            .build(manager)
            .map_err(|error| PoolError(error.to_string()))
    })
}

/// Run a (blocking) r2d2 pool build on Tokio's blocking pool.
pub(crate) async fn build_pool<Conn>(
    factory: &PoolFactory<Conn>,
    url: String,
) -> Result<Pool<ConnectionManager<Conn>>, PoolError>
where
    Conn: Connection + R2D2Connection + 'static,
{
    let factory = Arc::clone(factory);
    r2e_core::rt::spawn_blocking(move || factory(url))
        .await
        .map_err(|error| PoolError(format!("pool build task failed: {error}")))?
}
