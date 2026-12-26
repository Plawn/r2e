//! Token-bucket rate limiting for R2E — global, per-IP or per-user budgets.
//!
//! Enabled in the `r2e` facade by feature `rate-limit` and reachable as
//! `r2e::r2e_rate_limit`.
//!
//! # Main types
//!
//! - Guards, declared on route methods:
//!   - [`PreRateLimit`] (`#[pre_guard]`, before JWT validation):
//!     `PreRateLimit::global(max, window_secs)` and
//!     `PreRateLimit::per_ip(max, window_secs)`;
//!   - [`RateLimit`] (`#[guard]`, after identity extraction):
//!     `RateLimit::per_user(max, window_secs)`;
//!   - [`ConfiguredPreRateLimit`] / [`ConfiguredRateLimit`] — the same, with
//!     the budget read from a config section.
//! - [`RateLimitRegistry`] — the bean the guards resolve from the graph at
//!   controller registration; provide one with
//!   `.provide(RateLimitRegistry::default())` (or `RateLimitRegistry::new(backend)`
//!   for a custom [`RateLimitBackend`]).
//! - [`InMemoryRateLimiter`] — the default backend, **single-process**: N
//!   replicas allow up to N × `max` per window. Implement [`RateLimitBackend`]
//!   over a shared store for a cluster-wide limit.
//! - [`RateLimiter`] — the generic keyed token bucket, usable on its own.
//!
//! ```rust,ignore
//! use r2e::prelude::*;
//! use r2e::r2e_rate_limit::{PreRateLimit, RateLimit};
//!
//! #[routes]
//! impl AuthController {
//!     #[post("/login")]
//!     #[pre_guard(PreRateLimit::per_ip(5, 60))]   // 5 requests / 60 s per client IP
//!     async fn login(&self) -> &'static str { "ok" }
//!
//!     #[get("/data")]
//!     #[guard(RateLimit::per_user(30, 60))]       // 30 requests / 60 s per user
//!     async fn data(&self) -> &'static str { "ok" }
//! }
//! ```
//!
//! See the crate README and
//! [`docs/book/src/security/rate-limiting.md`](https://github.com/plawn/r2e/blob/master/docs/book/src/security/rate-limiting.md).

pub mod guard;
pub use guard::{
    ConfiguredPreRateLimit, ConfiguredRateLimit, IpSource, PreAuthRateLimitGuard, PreRateLimit,
    RateLimit, RateLimitGuard, RateLimitKeyKind, RateLimited,
};

use dashmap::DashMap;
use std::hash::Hash;
use std::sync::Arc;
use std::time::{Duration, Instant};

struct TokenBucket {
    tokens: f64,
    last_refill: Instant,
}

/// Refill tokens based on elapsed time and try to consume one.
/// Returns `true` if a token was consumed, `false` if rate-limited.
///
/// A zero-length `window` would make the refill rate infinite (the bucket would
/// return to capacity on every call, disabling the limit). Constructors reject
/// it up front; here the last line of defence is to refill **nothing**, so a
/// zero window fails closed instead of open.
#[inline]
fn refill_and_try_consume(
    tokens: &mut f64,
    last_refill: &mut Instant,
    max_tokens: f64,
    window: Duration,
) -> bool {
    let now = Instant::now();
    let elapsed = now.duration_since(*last_refill);
    let refill = if window.is_zero() {
        0.0
    } else {
        (elapsed.as_secs_f64() / window.as_secs_f64()) * max_tokens
    };
    *tokens = (*tokens + refill).min(max_tokens);
    *last_refill = now;

    if *tokens >= 1.0 {
        *tokens -= 1.0;
        true
    } else {
        false
    }
}

/// A token-bucket rate limiter keyed by an arbitrary type.
///
/// Each key gets its own independent bucket. Tokens refill at a constant rate.
#[derive(Clone)]
pub struct RateLimiter<K> {
    buckets: Arc<DashMap<K, TokenBucket>>,
    max_tokens: f64,
    window: Duration,
}

impl<K: Eq + Hash + Clone> RateLimiter<K> {
    /// Create a rate limiter that allows `max` requests per `window`.
    ///
    /// # Panics
    ///
    /// If `window` is zero: a zero-length window refills the bucket to capacity
    /// on every call, which silently disables the limit.
    #[track_caller]
    pub fn new(max: u64, window: Duration) -> Self {
        assert!(
            !window.is_zero(),
            "rate limit: `window` must be greater than zero — a zero-length window refills \
             the bucket on every request, which disables the limit entirely"
        );
        Self {
            buckets: Arc::new(DashMap::new()),
            max_tokens: max as f64,
            window,
        }
    }

    /// Try to consume one token for the given key.
    ///
    /// Returns `true` if the request is allowed, `false` if rate-limited.
    pub fn try_acquire(&self, key: &K) -> bool {
        // Fast path: mutate the existing bucket in place without cloning `K`.
        if let Some(mut entry) = self.buckets.get_mut(key) {
            let bucket = entry.value_mut();
            return refill_and_try_consume(
                &mut bucket.tokens,
                &mut bucket.last_refill,
                self.max_tokens,
                self.window,
            );
        }

        let mut entry = self
            .buckets
            .entry(key.clone())
            .or_insert_with(|| TokenBucket {
                tokens: self.max_tokens,
                last_refill: Instant::now(),
            });

        let bucket = entry.value_mut();
        refill_and_try_consume(
            &mut bucket.tokens,
            &mut bucket.last_refill,
            self.max_tokens,
            self.window,
        )
    }
}

// ---------------------------------------------------------------------------
// Pluggable rate-limit backend
// ---------------------------------------------------------------------------

/// Trait for pluggable rate-limiting backends.
pub trait RateLimitBackend: Send + Sync + 'static {
    /// Try to acquire a permit. Returns `true` if allowed, `false` if rate-limited.
    fn try_acquire(&self, key: &str, max: u64, window_secs: u64) -> bool;
}

/// Per-key bucket with heterogeneous max/window.
struct ConfiguredBucket {
    tokens: f64,
    max_tokens: f64,
    window: Duration,
    last_refill: Instant,
}

/// In-memory token-bucket backend. Each key gets its own bucket; when a call
/// presents a different `max`/`window_secs` than the bucket was created with
/// (config-resolved budgets, a live config change, two sites sharing a key),
/// the bucket is re-tuned in place and its token count clamped to the new
/// maximum — the budget is never silently frozen at the first call.
///
/// **Single-process only.** Buckets live in this process's memory, so N
/// replicas behind a load balancer allow up to N × `max` requests per window.
/// Implement [`RateLimitBackend`] over a shared store (Redis, …) for a
/// cluster-wide limit.
///
/// A `window_secs` of 0 is rejected by every constructor in this crate; should
/// one reach the backend anyway (a hand-rolled guard), the bucket simply never
/// refills — fail closed, never unlimited.
#[derive(Clone)]
pub struct InMemoryRateLimiter {
    buckets: Arc<DashMap<String, ConfiguredBucket>>,
}

impl InMemoryRateLimiter {
    pub fn new() -> Self {
        Self {
            buckets: Arc::new(DashMap::new()),
        }
    }
}

impl Default for InMemoryRateLimiter {
    fn default() -> Self {
        Self::new()
    }
}

#[inline]
fn acquire_configured(bucket: &mut ConfiguredBucket, max_tokens: f64, window: Duration) -> bool {
    // Re-tune the bucket when the caller's budget differs from the one it
    // was created with (config-resolved budgets can change at any time).
    if bucket.max_tokens != max_tokens {
        bucket.max_tokens = max_tokens;
        bucket.tokens = bucket.tokens.min(max_tokens);
    }
    bucket.window = window;
    refill_and_try_consume(
        &mut bucket.tokens,
        &mut bucket.last_refill,
        bucket.max_tokens,
        bucket.window,
    )
}

impl RateLimitBackend for InMemoryRateLimiter {
    fn try_acquire(&self, key: &str, max: u64, window_secs: u64) -> bool {
        let max_tokens = max as f64;
        let window = Duration::from_secs(window_secs);

        // Fast path: existing bucket found by `&str` borrow — zero allocation.
        if let Some(mut bucket) = self.buckets.get_mut(key) {
            return acquire_configured(&mut bucket, max_tokens, window);
        }

        let mut entry = self
            .buckets
            .entry(key.to_string())
            .or_insert_with(|| ConfiguredBucket {
                tokens: max_tokens,
                max_tokens,
                window,
                last_refill: Instant::now(),
            });

        acquire_configured(entry.value_mut(), max_tokens, window)
    }
}

/// Clonable handle to a rate-limit backend.
/// Place in the application state with an `impl FromRef`.
#[derive(Clone)]
pub struct RateLimitRegistry {
    backend: Arc<dyn RateLimitBackend>,
}

impl RateLimitRegistry {
    pub fn new(backend: impl RateLimitBackend) -> Self {
        Self {
            backend: Arc::new(backend),
        }
    }

    pub fn try_acquire(&self, key: &str, max: u64, window_secs: u64) -> bool {
        self.backend.try_acquire(key, max, window_secs)
    }
}

impl Default for RateLimitRegistry {
    fn default() -> Self {
        Self::new(InMemoryRateLimiter::new())
    }
}
