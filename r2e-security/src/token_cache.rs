//! Opt-in bounded cache for validated JWT claims.
//!
//! Disabled by default on [`JwtClaimsValidator`](crate::JwtClaimsValidator).
//! When enabled via [`JwtClaimsValidator::with_token_cache`], repeated
//! presentations of the same bearer token skip asymmetric signature
//! verification and JSON claims deserialization until `min(token_exp + leeway,
//! now + ttl)`.

use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use dashmap::DashMap;
use r2e_core::StandardClaims;
use sha2::{Digest, Sha256};

/// Configuration for the opt-in bounded cache of validated JWT claims.
///
/// Enable on [`JwtClaimsValidator`](crate::JwtClaimsValidator) via
/// [`with_token_cache`](crate::JwtClaimsValidator::with_token_cache).
///
/// # Security properties
///
/// - **Hashed keys only:** raw bearer tokens are never stored in memory; cache
///   keys are SHA-256 digests (`[u8; 32]`).
/// - **Token expiry respected:** each entry's effective expiry is clamped to
///   `min(token.exp + leeway, now + ttl)` so a cached token is never accepted
///   past its `exp` claim.
/// - **Invalid tokens never cached:** only tokens that passed full signature
///   and claim verification are inserted.
/// - **Bounded memory:** capped at `max_entries` with expired-entry sweeping
///   and bounded eviction to resist token-spray attacks.
/// - **Revocation trade-off:** a revoked token stays accepted until `ttl`
///   elapses (or `clear_token_cache()` is called). Keep `ttl` short (e.g.
///   5–60 s).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TokenCacheConfig {
    ttl: Duration,
    max_entries: usize,
}

/// Default `max_entries` used by [`TokenCacheConfig::from_config`] when
/// `security.jwt.token-cache-ttl` is set without an explicit
/// `security.jwt.token-cache-max-entries`.
pub const DEFAULT_TOKEN_CACHE_MAX_ENTRIES: usize = 10_000;

impl TokenCacheConfig {
    /// Create a token cache configuration.
    ///
    /// Passing a zero `ttl` or zero `max_entries` disables caching.
    #[must_use]
    pub const fn new(ttl: Duration, max_entries: usize) -> Self {
        Self { ttl, max_entries }
    }

    /// Load optional validated-token cache settings from [`r2e_core::R2eConfig`]:
    ///
    /// - `security.jwt.token-cache-ttl`: duration (e.g. `30s`, `1m`, or integer seconds).
    ///   Absent or zero disables the cache and returns `Ok(None)`.
    /// - `security.jwt.token-cache-max-entries`: maximum cached tokens
    ///   (defaults to [`DEFAULT_TOKEN_CACHE_MAX_ENTRIES`] = 10 000 when TTL is set;
    ///   `0` disables the cache).
    pub fn from_config(config: &r2e_core::R2eConfig) -> Result<Option<Self>, r2e_core::ConfigError> {
        if !config.contains_key("security.jwt.token-cache-ttl") {
            return Ok(None);
        }
        let ttl = config.get::<Duration>("security.jwt.token-cache-ttl")?;
        let max_entries = if config.contains_key("security.jwt.token-cache-max-entries") {
            let n = config.get::<u64>("security.jwt.token-cache-max-entries")?;
            usize::try_from(n).unwrap_or(usize::MAX)
        } else {
            DEFAULT_TOKEN_CACHE_MAX_ENTRIES
        };
        let cfg = Self::new(ttl, max_entries);
        Ok(cfg.is_enabled().then_some(cfg))
    }

    /// Maximum duration a validated token stays cached (always clamped by the
    /// token's own `exp`).
    #[must_use]
    pub const fn ttl(&self) -> Duration {
        self.ttl
    }

    /// Maximum number of validated tokens retained in memory.
    #[must_use]
    pub const fn max_entries(&self) -> usize {
        self.max_entries
    }

    /// Returns `true` when caching is actually active (`ttl > 0` and
    /// `max_entries > 0`).
    #[must_use]
    pub const fn is_enabled(&self) -> bool {
        !self.ttl.is_zero() && self.max_entries > 0
    }
}

struct CachedClaims {
    claims: Arc<StandardClaims>,
    expires_at: Instant,
}

pub(crate) struct TokenCache {
    entries: DashMap<[u8; 32], CachedClaims>,
    ttl: Duration,
    max_entries: usize,
}

/// SHA-256 digest of a raw bearer token — used as a collision-resistant cache
/// key so validated-token caches never need to retain plaintext tokens in heap
/// memory. Shared with `r2e-mcp`'s opaque token cache.
#[inline]
pub fn sha256_token(token: &str) -> [u8; 32] {
    Sha256::digest(token.as_bytes()).into()
}

impl TokenCache {
    pub(crate) fn new(config: TokenCacheConfig) -> Option<Self> {
        if !config.is_enabled() {
            return None;
        }
        Some(Self {
            entries: DashMap::new(),
            ttl: config.ttl,
            max_entries: config.max_entries,
        })
    }

    #[inline]
    pub(crate) fn key(token: &str) -> [u8; 32] {
        sha256_token(token)
    }

    /// Look up a cached validated claim set, lazily evicting expired entries.
    pub(crate) fn get(&self, key: &[u8; 32]) -> Option<Arc<StandardClaims>> {
        if let Some(entry) = self.entries.get(key) {
            if Instant::now() < entry.expires_at {
                return Some(Arc::clone(&entry.claims));
            }
            drop(entry);
            self.entries.remove(key);
        }
        None
    }

    /// Insert validated claims, clamping expiry to `min(exp + leeway, now + ttl)`.
    pub(crate) fn insert(&self, key: [u8; 32], claims: Arc<StandardClaims>, leeway_secs: u64) {
        let Some(exp) = claims.exp.and_then(|e| u64::try_from(e).ok()) else {
            return;
        };
        let effective_exp_secs = exp.saturating_add(leeway_secs);
        let exp_time = UNIX_EPOCH + Duration::from_secs(effective_exp_secs);
        let Ok(remaining_until_exp) = exp_time.duration_since(SystemTime::now()) else {
            // Already at or past expiry — never cache.
            return;
        };
        let effective_ttl = remaining_until_exp.min(self.ttl);
        if effective_ttl.is_zero() {
            return;
        }
        let expires_at = Instant::now() + effective_ttl;

        if !self.entries.contains_key(&key) && self.entries.len() >= self.max_entries {
            self.evict_for_capacity();
        }

        self.entries
            .insert(key, CachedClaims { claims, expires_at });
    }

    /// Drop expired entries first; if still at or above capacity, evict a
    /// bounded batch so repeated misses stay amortized O(1) under token spray.
    fn evict_for_capacity(&self) {
        let now = Instant::now();
        self.entries.retain(|_, entry| now < entry.expires_at);

        let len = self.entries.len();
        if len < self.max_entries {
            return;
        }

        // Remove enough entries to drop strictly below `max_entries`, with a
        // small batch floor (~1/8th) so the next inserts don't immediately
        // re-scan.
        let batch = (self.max_entries / 8).max(1);
        let to_evict = (len - self.max_entries + 1).max(batch);
        let victims: Vec<[u8; 32]> = self
            .entries
            .iter()
            .take(to_evict)
            .map(|entry| *entry.key())
            .collect();
        for key in victims {
            self.entries.remove(&key);
        }
    }

    pub(crate) fn clear(&self) {
        self.entries.clear();
    }

    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }
}
