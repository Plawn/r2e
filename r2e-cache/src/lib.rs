//! Caching primitives for R2E.
//!
//! Enabled in the `r2e` facade by feature `cache` and reachable as
//! `r2e::r2e_cache`.
//!
//! # Main types
//!
//! - [`TtlCache`] — a thread-safe, `DashMap`-backed in-process cache whose
//!   entries expire after a fixed TTL and are evicted lazily on access (or
//!   eagerly with `evict_expired`).
//! - [`CacheStore`] — the pluggable async backend (`get`, `set`, `remove`,
//!   `clear`, `remove_by_prefix`) behind the `Cache` / `CacheInvalidate`
//!   interceptors of `r2e-utils`. It is an application **bean**
//!   (`Arc<dyn CacheStore>`), never a global: a missing store is a compile
//!   error at controller registration.
//! - [`InMemoryStore`] — the default `CacheStore`; [`InMemoryStore::shared`]
//!   returns it ready to provide.
//!
//! ```rust,ignore
//! use std::time::Duration;
//! use r2e::prelude::*;
//! use r2e::r2e_cache::{InMemoryStore, TtlCache};
//!
//! let cache = TtlCache::new(Duration::from_secs(60));
//! cache.insert("key", "value");
//! assert_eq!(cache.get(&"key"), Some("value"));
//!
//! AppBuilder::new()
//!     .provide(InMemoryStore::shared()) // Arc<dyn CacheStore>, read by #[intercept(Cache::ttl(..))]
//!     // ...
//!     .build_state()
//!     .await;
//! ```
//!
//! Implement [`CacheStore`] for another backend (Redis, Memcached, …) and
//! provide that instead. See the crate README and
//! [`docs/claude/subsystems.md`](https://github.com/plawn/r2e/blob/master/docs/claude/subsystems.md)
//! (section "Cache (r2e-cache)").

use bytes::Bytes;
use dashmap::DashMap;
use std::future::Future;
use std::hash::Hash;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A thread-safe TTL cache backed by `DashMap`.
///
/// Entries expire after the configured `ttl` and are lazily evicted on access.
#[derive(Clone)]
pub struct TtlCache<K, V> {
    inner: Arc<DashMap<K, (V, Instant)>>,
    ttl: Duration,
}

impl<K: Eq + Hash + Clone, V: Clone> TtlCache<K, V> {
    /// Create a new cache with the given time-to-live.
    pub fn new(ttl: Duration) -> Self {
        Self {
            inner: Arc::new(DashMap::new()),
            ttl,
        }
    }

    /// Get a cached value if it exists and hasn't expired.
    pub fn get(&self, key: &K) -> Option<V> {
        if let Some(entry) = self.inner.get(key) {
            let (val, inserted) = entry.value();
            if inserted.elapsed() < self.ttl {
                return Some(val.clone());
            }
            // Expired — drop the read guard before removing
            drop(entry);
            self.inner.remove(key);
        }
        None
    }

    /// Insert or update a value in the cache.
    pub fn insert(&self, key: K, value: V) {
        self.inner.insert(key, (value, Instant::now()));
    }

    /// Remove a specific entry from the cache.
    pub fn remove(&self, key: &K) {
        self.inner.remove(key);
    }

    /// Remove all entries from the cache.
    pub fn clear(&self) {
        self.inner.clear();
    }

    /// Remove all expired entries.
    pub fn evict_expired(&self) {
        self.inner
            .retain(|_, (_, inserted)| inserted.elapsed() < self.ttl);
    }

    /// Number of stored entries, expired ones included (they are only
    /// dropped by `get` or `evict_expired`).
    #[doc(hidden)]
    pub fn entry_count(&self) -> usize {
        self.inner.len()
    }
}

// ---------------------------------------------------------------------------
// CacheStore trait + InMemoryStore
// ---------------------------------------------------------------------------

/// Pluggable cache backend trait.
///
/// Implement this to swap the default in-memory store for Redis, Memcached,
/// etc. The store is an application **bean** (`Arc<dyn CacheStore>`) —
/// provide one on the builder and the `Cache`/`CacheInvalidate` interceptors
/// resolve it from the graph at controller registration:
///
/// ```ignore
/// AppBuilder::new().provide(InMemoryStore::shared())
/// ```
pub trait CacheStore: Send + Sync + 'static {
    fn get<'a>(&'a self, key: &'a str) -> Pin<Box<dyn Future<Output = Option<Bytes>> + Send + 'a>>;
    fn set<'a>(
        &'a self,
        key: &'a str,
        value: Bytes,
        ttl: Duration,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>>;
    fn remove<'a>(&'a self, key: &'a str) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>>;
    fn clear(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>>;
    fn remove_by_prefix<'a>(
        &'a self,
        prefix: &'a str,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>>;

    /// Optional synchronous fast path for [`get`](Self::get).
    ///
    /// Returns `Some(result)` when the backend resolved the lookup synchronously
    /// (avoiding a `Pin<Box<dyn Future>>` allocation), or `None` to fall back
    /// to [`get`](Self::get). Backends that require async I/O (Redis, …) inherit
    /// the default `None`.
    fn try_get_sync(&self, _key: &str) -> Option<Option<Bytes>> {
        None
    }

    /// Optional synchronous fast path for [`set`](Self::set).
    ///
    /// Returns `Ok(())` when the write completed synchronously, or `Err(value)`
    /// handing the payload back to the caller so it can fall back to
    /// [`set`](Self::set).
    fn try_set_sync(&self, _key: &str, value: Bytes, _ttl: Duration) -> Result<(), Bytes> {
        Err(value)
    }

    /// Optional synchronous fast path for [`remove`](Self::remove).
    ///
    /// Returns `true` when completed synchronously, `false` to fall back to
    /// [`remove`](Self::remove).
    fn try_remove_sync(&self, _key: &str) -> bool {
        false
    }

    /// Optional synchronous fast path for
    /// [`remove_by_prefix`](Self::remove_by_prefix).
    ///
    /// Returns `true` when completed synchronously, `false` to fall back to
    /// [`remove_by_prefix`](Self::remove_by_prefix).
    fn try_remove_by_prefix_sync(&self, _prefix: &str) -> bool {
        false
    }
}

/// Default in-memory cache store backed by `DashMap`.
///
/// Each entry stores `(value, inserted_at, ttl)` and is lazily evicted on access.
/// Construct with [`InMemoryStore::with_max_entries`] (or
/// [`InMemoryStore::shared_with_max_entries`]) to bound memory usage; expired
/// entries are swept first before evicting live ones.
#[derive(Clone)]
pub struct InMemoryStore {
    inner: Arc<DashMap<String, (Bytes, Instant, Duration)>>,
    max_entries: Option<usize>,
}

impl InMemoryStore {
    /// Create an unbounded in-memory store.
    pub fn new() -> Self {
        Self {
            inner: Arc::new(DashMap::new()),
            max_entries: None,
        }
    }

    /// Create an in-memory store capped at `max_entries` entries.
    ///
    /// When an insert would exceed `max_entries`, expired entries are swept
    /// first; if the map is still full, a bounded batch is evicted so repeated
    /// misses remain amortized O(1). A `max_entries` of `0` stores nothing.
    pub fn with_max_entries(max_entries: usize) -> Self {
        Self {
            inner: Arc::new(DashMap::new()),
            max_entries: Some(max_entries),
        }
    }

    /// Ready-to-provide store bean: `Arc<dyn CacheStore>`.
    ///
    /// ```ignore
    /// AppBuilder::new().provide(InMemoryStore::shared())
    /// ```
    pub fn shared() -> Arc<dyn CacheStore> {
        Arc::new(Self::new())
    }

    /// Ready-to-provide bounded store bean: `Arc<dyn CacheStore>`.
    pub fn shared_with_max_entries(max_entries: usize) -> Arc<dyn CacheStore> {
        Arc::new(Self::with_max_entries(max_entries))
    }

    /// Eagerly remove all expired entries.
    pub fn evict_expired(&self) {
        self.inner
            .retain(|_, (_, inserted, ttl)| inserted.elapsed() < *ttl);
    }

    /// Number of stored entries, expired ones included.
    #[doc(hidden)]
    pub fn entry_count(&self) -> usize {
        self.inner.len()
    }

    fn get_sync(&self, key: &str) -> Option<Bytes> {
        if let Some(entry) = self.inner.get(key) {
            let (val, inserted, ttl) = entry.value();
            if inserted.elapsed() < *ttl {
                return Some(val.clone());
            }
            drop(entry);
            self.inner.remove(key);
        }
        None
    }

    fn set_sync(&self, key: &str, value: Bytes, ttl: Duration) {
        if let Some(0) = self.max_entries {
            return;
        }
        let now = Instant::now();
        // Fast path: update an existing key in place without allocating a `String`.
        if let Some(mut entry) = self.inner.get_mut(key) {
            *entry.value_mut() = (value, now, ttl);
            return;
        }
        if let Some(max_entries) = self.max_entries
            && self.inner.len() >= max_entries
        {
            self.evict_for_capacity(max_entries);
        }
        self.inner.insert(key.to_string(), (value, now, ttl));
    }

    fn evict_for_capacity(&self, max_entries: usize) {
        self.evict_expired();
        let len = self.inner.len();
        if len < max_entries {
            return;
        }
        let batch = (max_entries / 8).max(1);
        let to_evict = (len - max_entries + 1).max(batch);
        let victims: Vec<String> = self
            .inner
            .iter()
            .take(to_evict)
            .map(|entry| entry.key().clone())
            .collect();
        for key in victims {
            self.inner.remove(&key);
        }
    }
}

impl Default for InMemoryStore {
    fn default() -> Self {
        Self::new()
    }
}

impl CacheStore for InMemoryStore {
    fn get<'a>(&'a self, key: &'a str) -> Pin<Box<dyn Future<Output = Option<Bytes>> + Send + 'a>> {
        let result = self.get_sync(key);
        Box::pin(std::future::ready(result))
    }

    fn set<'a>(
        &'a self,
        key: &'a str,
        value: Bytes,
        ttl: Duration,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        self.set_sync(key, value, ttl);
        Box::pin(std::future::ready(()))
    }

    fn remove<'a>(&'a self, key: &'a str) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        self.inner.remove(key);
        Box::pin(std::future::ready(()))
    }

    fn clear(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        self.inner.clear();
        Box::pin(std::future::ready(()))
    }

    fn remove_by_prefix<'a>(
        &'a self,
        prefix: &'a str,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        self.inner.retain(|k, _| !k.starts_with(prefix));
        Box::pin(std::future::ready(()))
    }

    fn try_get_sync(&self, key: &str) -> Option<Option<Bytes>> {
        Some(self.get_sync(key))
    }

    fn try_set_sync(&self, key: &str, value: Bytes, ttl: Duration) -> Result<(), Bytes> {
        self.set_sync(key, value, ttl);
        Ok(())
    }

    fn try_remove_sync(&self, key: &str) -> bool {
        self.inner.remove(key);
        true
    }

    fn try_remove_by_prefix_sync(&self, prefix: &str) -> bool {
        self.inner.retain(|k, _| !k.starts_with(prefix));
        true
    }
}
