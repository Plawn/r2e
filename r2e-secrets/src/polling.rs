use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use r2e_core::config::{
    ConfigError, SecretSource, SecretString, SecretUpdateSink, SecretWatchContext,
};

use crate::cache::SecretCache;

/// Minimal async backend contract for external secret stores.
///
/// Implement this trait (typically 20–40 lines) and wrap it in
/// [`PollingSecretEngine`] to obtain a full [`SecretSource`] with TTL caching,
/// cache-bypassing on-demand `refresh()`, jittered polling, atomic `set_many`
/// propagation, and `is_stale()` / `mark_healthy()` handling.
pub trait SecretFetcher: Send + Sync + 'static {
    /// Fetch one secret by name.
    ///
    /// Return `Err(ConfigError::NotFound(_))` if the secret does not exist.
    /// Any other error (transport, TLS, auth) is treated as a backend failure.
    fn fetch_one<'a>(
        &'a self,
        reference: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<SecretString, ConfigError>> + Send + 'a>>;

    /// Fetch multiple secrets in one round-trip (e.g. listing a folder/project
    /// in Infisical or reading a KV map in Vault).
    ///
    /// Return every found secret in the map; references absent from the map are
    /// treated as `NotFound`. The default implementation calls [`fetch_one`](Self::fetch_one)
    /// sequentially, ignoring `NotFound` and failing fast on backend errors.
    fn fetch_batch<'a>(
        &'a self,
        references: &'a [&'a str],
    ) -> Pin<Box<dyn Future<Output = Result<HashMap<String, SecretString>, ConfigError>> + Send + 'a>>
    {
        let owned: Vec<String> = references.iter().map(|r| (*r).to_string()).collect();
        Box::pin(async move {
            let mut out = HashMap::with_capacity(owned.len());
            for name in owned {
                match self.fetch_one(&name).await {
                    Ok(secret) => {
                        out.insert(name, secret);
                    }
                    Err(ConfigError::NotFound(_)) => {}
                    Err(err) => return Err(err),
                }
            }
            Ok(out)
        })
    }
}

/// Configuration for [`PollingSecretEngine`].
#[derive(Clone, Debug)]
pub struct PollingConfig {
    /// Periodic polling interval for runtime secret rotation. `None` (or zero)
    /// disables background polling; secrets are still resolved at boot and
    /// refreshable on demand via `LiveConfig::refresh()`.
    pub poll_interval: Option<Duration>,
    /// Optional in-memory TTL for cached secrets. `None` caches until refreshed
    /// or updated by a poll tick.
    pub cache_ttl: Option<Duration>,
    /// Proportional jitter applied to each poll sleep (`0.0` = no jitter,
    /// `0.1` = ±10%). Clamped to `[0.0, 0.5]`. Default: `0.1`.
    pub jitter_ratio: f64,
}

impl Default for PollingConfig {
    fn default() -> Self {
        Self {
            poll_interval: None,
            cache_ttl: None,
            jitter_ratio: 0.1,
        }
    }
}

impl PollingConfig {
    #[must_use]
    pub fn with_poll_interval(mut self, interval: Option<Duration>) -> Self {
        self.poll_interval = interval.filter(|d| !d.is_zero());
        self
    }

    #[must_use]
    pub fn with_cache_ttl(mut self, ttl: Option<Duration>) -> Self {
        self.cache_ttl = ttl.filter(|d| !d.is_zero());
        self
    }

    #[must_use]
    pub fn with_jitter_ratio(mut self, ratio: f64) -> Self {
        self.jitter_ratio = ratio.clamp(0.0, 0.5);
        self
    }
}

/// Reusable [`SecretSource`] implementation over any [`SecretFetcher`].
///
/// Provides:
/// - In-memory [`SecretCache`] with optional TTL.
/// - Single-round-trip `resolve_batch` at boot populating the cache.
/// - Cache-bypassing `refresh(reference)` for on-demand rotation recovery.
/// - Supervised background polling (`watch`) with jitter, atomic
///   `sink.set_many`, `sink.set_all_errors` on outage, and `sink.mark_healthy`
///   on recovery.
pub struct PollingSecretEngine<F: SecretFetcher> {
    fetcher: F,
    cache: SecretCache,
    config: PollingConfig,
}

impl<F: SecretFetcher> PollingSecretEngine<F> {
    #[must_use]
    pub fn new(fetcher: F, config: PollingConfig) -> Self {
        let cache = SecretCache::new(config.cache_ttl);
        Self {
            fetcher,
            cache,
            config,
        }
    }

    #[must_use]
    pub fn fetcher(&self) -> &F {
        &self.fetcher
    }

    #[must_use]
    pub fn cache(&self) -> &SecretCache {
        &self.cache
    }

    #[must_use]
    pub fn config(&self) -> &PollingConfig {
        &self.config
    }
}

impl<F: SecretFetcher> SecretSource for PollingSecretEngine<F> {
    fn resolve<'a>(
        &'a self,
        reference: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<SecretString, ConfigError>> + Send + 'a>> {
        Box::pin(async move {
            if let Some(cached) = self.cache.get(reference) {
                return Ok(cached);
            }
            let secret = self.fetcher.fetch_one(reference).await?;
            self.cache.insert(reference, secret.clone());
            Ok(secret)
        })
    }

    fn resolve_batch<'a>(
        &'a self,
        references: &'a [&'a str],
    ) -> Pin<Box<dyn Future<Output = Result<HashMap<String, SecretString>, ConfigError>> + Send + 'a>>
    {
        let owned: Vec<String> = references.iter().map(|r| (*r).to_string()).collect();
        Box::pin(async move {
            let mut out = HashMap::with_capacity(owned.len());
            let mut missing: Vec<String> = Vec::new();
            for name in owned {
                if let Some(cached) = self.cache.get(&name) {
                    out.insert(name, cached);
                } else {
                    missing.push(name);
                }
            }
            if !missing.is_empty() {
                let borrowed: Vec<&str> = missing.iter().map(String::as_str).collect();
                let fetched = self.fetcher.fetch_batch(&borrowed).await?;
                self.cache.insert_batch(
                    fetched
                        .iter()
                        .map(|(k, v)| (k.clone(), v.clone())),
                );
                out.extend(fetched);
            }
            Ok(out)
        })
    }

    fn refresh<'a>(
        &'a self,
        reference: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<SecretString, ConfigError>> + Send + 'a>> {
        Box::pin(async move {
            self.cache.invalidate(reference);
            let secret = self.fetcher.fetch_one(reference).await?;
            self.cache.insert(reference, secret.clone());
            Ok(secret)
        })
    }

    fn refresh_batch<'a>(
        &'a self,
        references: &'a [&'a str],
    ) -> Pin<Box<dyn Future<Output = Result<HashMap<String, SecretString>, ConfigError>> + Send + 'a>>
    {
        let owned: Vec<String> = references.iter().map(|r| (*r).to_string()).collect();
        Box::pin(async move {
            for name in &owned {
                self.cache.invalidate(name);
            }
            let borrowed: Vec<&str> = owned.iter().map(String::as_str).collect();
            let fetched = self.fetcher.fetch_batch(&borrowed).await?;
            self.cache
                .insert_batch(fetched.iter().map(|(k, v)| (k.clone(), v.clone())));
            Ok(fetched)
        })
    }

    fn watch(
        self: Arc<Self>,
        ctx: SecretWatchContext,
        sink: SecretUpdateSink,
    ) -> Pin<Box<dyn Future<Output = Result<(), ConfigError>> + Send + 'static>> {
        Box::pin(async move {
            let Some(interval) = self.config.poll_interval.filter(|d| !d.is_zero()) else {
                return Ok(());
            };
            let refs = ctx.references().to_vec();
            if refs.is_empty() {
                return Ok(());
            }
            let shutdown = ctx.shutdown_token();
            let mut had_error = false;
            let mut consecutive_errors: u32 = 0;
            let mut tick: u64 = 0;
            let max_backoff = std::cmp::max(interval.saturating_mul(8), Duration::from_secs(60));

            loop {
                tick = tick.wrapping_add(1);
                let base_wait = if consecutive_errors == 0 {
                    interval
                } else {
                    let shift = consecutive_errors.min(4);
                    interval
                        .saturating_mul(1u32 << shift)
                        .min(max_backoff)
                };
                let sleep_dur = jittered_duration(base_wait, self.config.jitter_ratio, tick);
                r2e_core::rt::select! {
                    biased;
                    () = shutdown.cancelled() => return Ok(()),
                    () = r2e_core::rt::sleep(sleep_dur) => {}
                }
                if shutdown.is_cancelled() {
                    return Ok(());
                }

                let borrowed: Vec<&str> = refs.iter().map(String::as_str).collect();
                match self.fetcher.fetch_batch(&borrowed).await {
                    Ok(fetched) => {
                        consecutive_errors = 0;
                        self.cache.insert_batch(
                            fetched
                                .iter()
                                .map(|(k, v)| (k.clone(), v.clone())),
                        );
                        if had_error {
                            sink.mark_healthy();
                            had_error = false;
                            tracing::info!(
                                secret.prefix = %ctx.prefix(),
                                "secret provider poll recovered"
                            );
                        }
                        // Push referenced keys present in `fetched` atomically.
                        let updates: Vec<(String, SecretString)> = refs
                            .iter()
                            .filter_map(|name| {
                                fetched.get(name).map(|v| (name.clone(), v.clone()))
                            })
                            .collect();
                        let updated_keys = sink.set_many(updates);
                        // Detect referenced secrets that disappeared from the backend
                        // and mark ONLY their dependent keys stale while preserving
                        // their last known values.
                        for name in &refs {
                            if !fetched.contains_key(name) {
                                self.cache.invalidate(name);
                                tracing::warn!(
                                    secret.prefix = %ctx.prefix(),
                                    secret.name = %name,
                                    "referenced secret disappeared from backend — keeping cached value (stale)"
                                );
                                sink.set_error(
                                    name,
                                    format!(
                                        "secret '{}:{}' is no longer present in backend",
                                        ctx.prefix(),
                                        name
                                    ),
                                );
                            }
                        }
                        if updated_keys > 0 {
                            tracing::info!(
                                secret.prefix = %ctx.prefix(),
                                updated_keys,
                                "rotated secrets applied to live config"
                            );
                        }
                    }
                    Err(err) => {
                        had_error = true;
                        consecutive_errors = consecutive_errors.saturating_add(1);
                        tracing::warn!(
                            secret.prefix = %ctx.prefix(),
                            consecutive_errors,
                            error = %err,
                            "secret provider poll failed — keeping cached values (stale)"
                        );
                        sink.set_all_errors(&err);
                    }
                }
            }
        })
    }
}

/// Deterministic-enough lightweight jitter without pulling `rand` into `r2e-secrets`.
fn jittered_duration(base: Duration, ratio: f64, tick: u64) -> Duration {
    let ratio = ratio.clamp(0.0, 0.5);
    if ratio == 0.0 || base.is_zero() {
        return base;
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64)
        .unwrap_or(0);
    // SplitMix64 mixing step -> uniform [0.0, 1.0)
    let mut z = nanos.wrapping_add(tick.wrapping_mul(0x9E37_79B9_7F4A_7C15));
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^= z >> 31;
    let unit = (z as f64) / (u64::MAX as f64); // [0.0, 1.0]
    let factor = 1.0 + (unit * 2.0 - 1.0) * ratio; // [1 - ratio, 1 + ratio]
    Duration::from_secs_f64((base.as_secs_f64() * factor).max(0.001))
}
