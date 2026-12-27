use std::collections::HashMap;
use std::fmt;
use std::sync::RwLock;
use std::time::{Duration, Instant};

use r2e_core::SecretString;

struct CacheEntry {
    value: SecretString,
    fetched_at: Instant,
}

/// Thread-safe in-memory secret cache with optional TTL and explicit
/// invalidation.
///
/// `Debug` prints only the entry count and TTL — never secret names or values.
pub struct SecretCache {
    ttl: Option<Duration>,
    entries: RwLock<HashMap<String, CacheEntry>>,
}

impl fmt::Debug for SecretCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let len = self.entries.read().map(|m| m.len()).unwrap_or(0);
        f.debug_struct("SecretCache")
            .field("len", &len)
            .field("ttl", &self.ttl)
            .finish()
    }
}

impl SecretCache {
    #[must_use]
    pub fn new(ttl: Option<Duration>) -> Self {
        Self {
            ttl,
            entries: RwLock::new(HashMap::new()),
        }
    }

    #[must_use]
    pub fn ttl(&self) -> Option<Duration> {
        self.ttl
    }

    /// Return a cached secret if present and not expired.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<SecretString> {
        let guard = self.entries.read().unwrap();
        let entry = guard.get(name)?;
        if let Some(ttl) = self.ttl
            && entry.fetched_at.elapsed() >= ttl
        {
            return None;
        }
        Some(entry.value.clone())
    }

    /// Insert or replace a single secret entry stamped with `Instant::now()`.
    pub fn insert(&self, name: impl Into<String>, value: SecretString) {
        let mut guard = self.entries.write().unwrap();
        guard.insert(
            name.into(),
            CacheEntry {
                value,
                fetched_at: Instant::now(),
            },
        );
    }

    /// Insert or replace a batch of secrets stamped with the same timestamp.
    pub fn insert_batch<I>(&self, entries: I)
    where
        I: IntoIterator<Item = (String, SecretString)>,
    {
        let now = Instant::now();
        let mut guard = self.entries.write().unwrap();
        for (name, value) in entries {
            guard.insert(
                name,
                CacheEntry {
                    value,
                    fetched_at: now,
                },
            );
        }
    }

    /// Evict a single secret (used before on-demand refresh).
    pub fn invalidate(&self, name: &str) {
        self.entries.write().unwrap().remove(name);
    }

    /// Evict all cached secrets.
    pub fn invalidate_all(&self) {
        self.entries.write().unwrap().clear();
    }
}
