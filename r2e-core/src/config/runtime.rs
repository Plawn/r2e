use std::collections::{HashMap, HashSet};
use std::fmt;
use std::future::Future;
use std::marker::PhantomData;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant, SystemTime};

use arc_swap::ArcSwapOption;

use crate::rt::sync::{watch, Mutex as AsyncMutex};
use crate::rt::CancelToken;

use super::secret_string::SecretString;
use super::secrets::{DefaultSecretResolver, SecretRef, SecretResolver, SecretSource};
use super::templates::{SecretEntry, SecretGraphData};
use super::{ConfigError, ConfigValue, FromConfigValue, R2eConfig};

/// Health and sync status snapshot of one registered external secret provider.
///
/// Returned by [`LiveConfigRegistry::secret_provider_statuses`] for health
/// indicators (`/health/ready`), admin endpoints, or Prometheus gauges.
#[derive(Clone, Debug)]
pub struct SecretProviderStatus {
    /// Placeholder prefix owned by this provider (e.g. `"infisical"`, `"vault"`).
    pub prefix: String,
    /// Number of distinct secret references used by YAML templates under this prefix.
    pub referenced_count: usize,
    /// Number of dependent live-config keys currently serving a stale cached value.
    pub stale_keys: usize,
    /// Most recent provider-wide or per-secret error, if any key is currently stale.
    pub last_error: Option<String>,
    /// Timestamp of the last successful boot load, poll sync, or refresh.
    pub last_sync_at: Option<SystemTime>,
}

impl SecretProviderStatus {
    /// Returns `true` when no dependent key is stale and no provider error is active.
    #[must_use]
    pub fn is_healthy(&self) -> bool {
        self.stale_keys == 0 && self.last_error.is_none()
    }
}

/// Context passed to boot-time config providers.
#[derive(Clone, Copy, Debug)]
pub struct ConfigProviderContext<'a> {
    pub profile: &'a str,
}

/// Context passed to runtime provider watchers.
#[derive(Clone, Debug)]
pub struct ConfigWatchContext {
    profile: String,
    shutdown: CancelToken,
}

impl ConfigWatchContext {
    #[must_use]
    pub fn new(profile: impl Into<String>, shutdown: crate::rt::CancelToken) -> Self {
        Self {
            profile: profile.into(),
            shutdown,
        }
    }

    #[must_use]
    pub fn profile(&self) -> &str {
        &self.profile
    }

    #[must_use]
    pub fn shutdown_token(&self) -> crate::rt::CancelToken {
        self.shutdown.clone()
    }
}

/// External source of configuration values.
pub trait ConfigProvider: Send + Sync + 'static {
    /// Load provider values asynchronously during `try_build_state()`, after
    /// Phase-1 YAML bootstrap (`env:`/`file:` resolved) and before typed config
    /// is built.
    ///
    /// `config` already carries the Phase-1 bootstrap configuration, so a
    /// provider can read its own connection settings from `application.yaml`.
    fn load<'a>(
        &'a self,
        config: &'a mut R2eConfig,
        ctx: ConfigProviderContext<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<(), ConfigError>> + Send + 'a>>;

    /// Watch for runtime updates.
    ///
    /// Providers that do not support runtime watching can keep the default
    /// implementation.
    ///
    /// The return value is a **contract**, because the watch task is
    /// supervised (see [`supervise_config_watch`]):
    ///
    /// - `Ok(())` — done watching on purpose (the default impl, or a one-shot
    ///   provider that pushes once). The supervisor stops; the provider is not
    ///   called again.
    /// - `Err(_)` — the watch broke (connection dropped, lease expired, …).
    ///   The supervisor logs it and calls `watch` again after a capped
    ///   exponential backoff, so a transient failure does not silently disable
    ///   runtime config updates for the rest of the process' life.
    ///
    /// Long-lived watchers should therefore run until
    /// [`ConfigWatchContext::shutdown_token`] fires and return `Ok(())` then —
    /// returning `Ok(())` early means "never call me again".
    fn watch(
        self: Arc<Self>,
        _ctx: ConfigWatchContext,
        _sink: ConfigUpdateSink,
    ) -> Pin<Box<dyn Future<Output = Result<(), ConfigError>> + Send + 'static>> {
        Box::pin(async { Ok(()) })
    }
}

/// First retry delay after a failed [`ConfigProvider::watch`].
const WATCH_BACKOFF_INITIAL: Duration = Duration::from_secs(1);
/// Cap for the exponential retry delay.
const WATCH_BACKOFF_MAX: Duration = Duration::from_secs(30);
/// A watch attempt that ran at least this long is considered healthy: the next
/// failure restarts from [`WATCH_BACKOFF_INITIAL`] instead of the grown delay.
const WATCH_HEALTHY_AFTER: Duration = Duration::from_secs(60);

/// Run one provider's [`watch`](ConfigProvider::watch) under supervision until
/// shutdown.
///
/// A watch task used to be started exactly once and never restarted: a
/// provider whose watch returned an error stopped feeding the
/// [`LiveConfigRegistry`] for the whole life of the process (and under
/// `r2e dev`, serve hooks are skipped from the second hot-patch cycle on, so
/// nothing would have restarted it there either). This supervisor restarts a
/// **failed** watch with a capped exponential backoff and treats `Ok(())` as a
/// deliberate end — see [`ConfigProvider::watch`] for the contract.
///
/// Cancellation is honoured at every point of the cycle: before an attempt,
/// **during** the in-flight `watch` future, and during the retry sleep. A
/// provider that never resolves therefore cannot hold up a graceful drain.
pub async fn supervise_config_watch(
    provider: Arc<dyn ConfigProvider>,
    ctx: ConfigWatchContext,
    sink: ConfigUpdateSink,
) {
    supervise_config_watch_with_backoff(
        provider,
        ctx,
        sink,
        WATCH_BACKOFF_INITIAL,
        WATCH_BACKOFF_MAX,
    )
    .await;
}

/// [`supervise_config_watch`] with explicit backoff bounds — tests only.
#[doc(hidden)]
pub async fn supervise_config_watch_with_backoff(
    provider: Arc<dyn ConfigProvider>,
    ctx: ConfigWatchContext,
    sink: ConfigUpdateSink,
    initial_backoff: Duration,
    max_backoff: Duration,
) {
    let shutdown = ctx.shutdown_token();
    let mut delay = initial_backoff;
    loop {
        if shutdown.is_cancelled() {
            return;
        }
        let started = Instant::now();
        let outcome = crate::rt::select! {
            biased;
            () = shutdown.cancelled() => return,
            outcome = provider.clone().watch(ctx.clone(), sink.clone()) => outcome,
        };
        match outcome {
            Ok(()) => return,
            Err(error) => {
                if shutdown.is_cancelled() {
                    return;
                }
                if started.elapsed() >= WATCH_HEALTHY_AFTER {
                    delay = initial_backoff;
                }
                tracing::warn!(
                    error = %error,
                    retry_in_ms = delay.as_millis() as u64,
                    "config provider watch failed — restarting"
                );
                crate::rt::select! {
                    () = shutdown.cancelled() => return,
                    () = crate::rt::sleep(delay) => {}
                }
                delay = std::cmp::min(delay.saturating_mul(2), max_backoff);
            }
        }
    }
}

/// A versioned snapshot of one live-config value.
///
/// Secret values are stored as [`ConfigValue::Secret`] and automatically
/// redacted in `Debug` output.
#[derive(Debug, Clone, Default)]
pub struct LiveConfigSnapshot {
    value: Option<ConfigValue>,
    version: u64,
    updated_at: Option<SystemTime>,
    last_error: Option<String>,
    #[cfg(feature = "dev-reload")]
    runtime_write: bool,
}

impl LiveConfigSnapshot {
    #[must_use]
    pub fn version(&self) -> u64 {
        self.version
    }

    #[must_use]
    pub fn updated_at(&self) -> Option<SystemTime> {
        self.updated_at
    }

    #[must_use]
    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    /// A previously published value is still being served while the latest
    /// refresh failed. Purely derived: an error with no value behind it is a
    /// plain failure, not staleness.
    #[must_use]
    pub fn is_stale(&self) -> bool {
        self.last_error.is_some() && self.value.is_some()
    }

    /// Returns `true` if this snapshot carries a secret value (resolved from an
    /// external [`SecretSource`](super::SecretSource), `${file:...}`, or pushed
    /// as a [`SecretString`]).
    #[must_use]
    pub fn is_secret(&self) -> bool {
        self.value.as_ref().is_some_and(ConfigValue::is_secret)
    }

    pub fn get<T: FromConfigValue>(&self, key: &str) -> Result<T, ConfigError> {
        let value = self
            .value
            .as_ref()
            .ok_or_else(|| ConfigError::NotFound(key.to_string()))?;
        T::from_config_value(value, key)
    }
}

/// Structural value equality for `ConfigValue` (including `SecretString`
/// constant-time equality and `f64::to_bits` equality).
fn config_value_eq(a: &ConfigValue, b: &ConfigValue) -> bool {
    match (a, b) {
        (ConfigValue::String(x), ConfigValue::String(y)) => x == y,
        (ConfigValue::Secret(x), ConfigValue::Secret(y)) => x == y,
        (ConfigValue::Integer(x), ConfigValue::Integer(y)) => x == y,
        (ConfigValue::Float(x), ConfigValue::Float(y)) => x.to_bits() == y.to_bits(),
        (ConfigValue::Bool(x), ConfigValue::Bool(y)) => x == y,
        (ConfigValue::Null, ConfigValue::Null) => true,
        (ConfigValue::List(xs), ConfigValue::List(ys)) => {
            xs.len() == ys.len() && xs.iter().zip(ys.iter()).all(|(x, y)| config_value_eq(x, y))
        }
        (ConfigValue::Map(xs), ConfigValue::Map(ys)) => {
            xs.len() == ys.len()
                && xs
                    .iter()
                    .all(|(k, v)| ys.get(k).is_some_and(|yv| config_value_eq(v, yv)))
        }
        _ => false,
    }
}

#[derive(Clone)]
struct LiveSlot {
    sender: watch::Sender<LiveConfigSnapshot>,
}

impl LiveSlot {
    fn publish(&self, value: Option<ConfigValue>, _runtime_write: bool) {
        // Increment under the watch write lock. Two writers must never
        // publish different values under the same typed-cache version.
        self.sender.send_modify(|snapshot| {
            snapshot.value = value;
            snapshot.version = snapshot.version.saturating_add(1);
            snapshot.updated_at = Some(SystemTime::now());
            snapshot.last_error = None;
            #[cfg(feature = "dev-reload")]
            {
                snapshot.runtime_write = _runtime_write;
            }
        });
    }

    /// Publish `value` only if it actually changed; if unchanged, still clears
    /// any stale `last_error` in place without bumping `version` or waking
    /// `LiveConfigReceiver::changed()` (avoiding spurious downstream resource
    /// rebuilds such as dropping DB pools on an unchanged poll tick).
    ///
    /// Returns `true` iff the value actually changed.
    fn publish_if_changed(&self, value: ConfigValue, _runtime_write: bool) -> bool {
        let mut changed = false;
        self.sender.send_if_modified(|snapshot| {
            let same = snapshot
                .value
                .as_ref()
                .is_some_and(|existing| config_value_eq(existing, &value));
            if same {
                // Clear staleness silently in place; do not wake subscribers.
                snapshot.last_error = None;
                return false;
            }
            snapshot.value = Some(value);
            snapshot.version = snapshot.version.saturating_add(1);
            snapshot.updated_at = Some(SystemTime::now());
            snapshot.last_error = None;
            #[cfg(feature = "dev-reload")]
            {
                snapshot.runtime_write = _runtime_write;
            }
            changed = true;
            true
        });
        changed
    }

    fn set_error(&self, error: String) {
        self.sender.send_if_modified(|snapshot| {
            snapshot.last_error = Some(error);
            // Mutates `last_error` in place without spuriously firing value-change
            // notifications (consumers inspecting `snapshot().is_stale()` observe it immediately).
            false
        });
    }

    fn clear_error(&self) {
        self.sender.send_if_modified(|snapshot| {
            snapshot.last_error = None;
            false
        });
    }
}

/// The boot config a registry seeds its lazy slots from.
///
/// Behind an `RwLock` because a dev-reload cycle **swaps** it (see
/// [`LiveConfigRegistry::reseed`]) — the registry instance is stable for the
/// whole process, only its boot snapshot moves.
struct BootSnapshot {
    /// Boot config snapshot, kept for lazy slot seeding. `R2eConfig` is
    /// `Arc`-backed, so this is a pointer clone, not a map copy.
    config: R2eConfig,
    /// Timestamp stamped on lazily seeded boot values, so `updated_at`
    /// reports boot time rather than first-access time.
    at: SystemTime,
}

#[cfg(feature = "dev-reload")]
struct ReloadCheckpoint {
    boot: BootSnapshot,
    pinned: HashSet<String>,
    slots: HashMap<String, LiveConfigSnapshot>,
    has_providers: bool,
    secrets: SecretGraphData,
    refresh_cooldown: Duration,
}

#[derive(Default)]
struct PinState {
    keys: HashSet<String>,
    #[cfg(feature = "dev-reload")]
    checkpoint: Option<ReloadCheckpoint>,
}

/// Cloneable error payload shared across coalesced single-flight refresh waiters.
#[derive(Clone)]
enum RefreshErr {
    NotFound(String),
    Load(String),
}

impl RefreshErr {
    fn from_config_error(err: &ConfigError) -> Self {
        match err {
            ConfigError::NotFound(k) => Self::NotFound(k.clone()),
            other => Self::Load(other.to_string()),
        }
    }

    fn into_config_error(self) -> ConfigError {
        match self {
            Self::NotFound(k) => ConfigError::NotFound(k),
            Self::Load(m) => ConfigError::Load(m),
        }
    }
}

/// Single-flight coordination cell for one in-flight `SecretSource::refresh`.
struct InFlightRefresh {
    done: watch::Sender<Option<Result<bool, RefreshErr>>>,
}

struct LiveConfigRegistryInner {
    boot: RwLock<BootSnapshot>,
    slots: RwLock<HashMap<String, LiveSlot>>,
    /// Lock ordering across all methods: `pinned` → `secrets` → `slots`.
    pinned: RwLock<PinState>,
    secrets: RwLock<SecretGraphData>,
    refresh_cooldown: RwLock<Duration>,
    last_refresh_at: RwLock<HashMap<SecretRef, Instant>>,
    inflight_refreshes: AsyncMutex<HashMap<SecretRef, Arc<InFlightRefresh>>>,
    /// Whether at least one [`ConfigProvider`] or [`SecretSource`](super::SecretSource)
    /// is registered on the app that owns this registry.
    has_providers: AtomicBool,
}

impl Default for LiveConfigRegistryInner {
    fn default() -> Self {
        Self {
            boot: RwLock::new(BootSnapshot {
                config: R2eConfig::empty(),
                at: SystemTime::now(),
            }),
            slots: RwLock::default(),
            pinned: RwLock::default(),
            secrets: RwLock::default(),
            refresh_cooldown: RwLock::new(Duration::ZERO),
            last_refresh_at: RwLock::default(),
            inflight_refreshes: AsyncMutex::new(HashMap::new()),
            has_providers: AtomicBool::new(false),
        }
    }
}

/// Registry of runtime-updatable ("live") config and secret values.
///
/// Provided automatically by `load_config`. Values pushed by config providers
/// through [`ConfigUpdateSink`] or rotated secrets pushed through
/// [`SecretUpdateSink`] land here and become visible to every [`LiveConfig`]
/// handle for the impacted keys.
///
/// Secret-derived values are stored as [`ConfigValue::Secret`] so they stay
/// redacted in `Debug` output and snapshots.
#[derive(Clone, Default)]
pub struct LiveConfigRegistry {
    inner: Arc<LiveConfigRegistryInner>,
}

impl LiveConfigRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Build a registry over a boot config snapshot.
    ///
    /// Slots are **lazy**: no watch channel is created here. A slot is
    /// materialized on first access (handle creation, `get`, `set`, …) and
    /// seeded from `config` if the key was present at boot.
    #[must_use]
    pub fn from_config(config: &R2eConfig, pinned: HashSet<String>) -> Self {
        Self::from_config_with_secrets(config, pinned, SecretGraphData::default(), Duration::ZERO)
    }

    /// Internal constructor seeding the registry with both the boot config and
    /// the compiled [`SecretGraphData`] (templates, reverse index, connected
    /// sources for on-demand refresh).
    pub(crate) fn from_config_with_secrets(
        config: &R2eConfig,
        pinned: HashSet<String>,
        secrets: SecretGraphData,
        refresh_cooldown: Duration,
    ) -> Self {
        Self {
            inner: Arc::new(LiveConfigRegistryInner {
                boot: RwLock::new(BootSnapshot {
                    config: config.clone(),
                    at: SystemTime::now(),
                }),
                slots: RwLock::default(),
                pinned: RwLock::new(PinState {
                    keys: pinned,
                    #[cfg(feature = "dev-reload")]
                    checkpoint: None,
                }),
                secrets: RwLock::new(secrets),
                refresh_cooldown: RwLock::new(refresh_cooldown),
                last_refresh_at: RwLock::default(),
                inflight_refreshes: AsyncMutex::new(HashMap::new()),
                has_providers: AtomicBool::new(false),
            }),
        }
    }

    /// Record that the owning app registered at least one [`ConfigProvider`]
    /// or [`SecretProvider`](super::SecretProvider).
    pub(crate) fn mark_has_providers(&self) {
        self.inner.has_providers.store(true, Ordering::Relaxed);
    }

    /// Whether `key` looks like a **dead** live key: nothing can ever give it a
    /// value.
    #[doc(hidden)]
    #[must_use]
    pub fn is_dead_key(&self, key: &str) -> bool {
        if self.inner.has_providers.load(Ordering::Relaxed) {
            return false;
        }
        if let Some(slot) = self.inner.slots.read().unwrap().get(key)
            && slot.sender.borrow().value.is_some()
        {
            return false;
        }
        self.inner.boot.read().unwrap().config.raw(key).is_none()
    }

    /// Re-seed this registry for a new dev-reload cycle, keeping its identity.
    #[cfg(feature = "dev-reload")]
    pub(crate) fn reseed_with_secrets(
        &self,
        config: &R2eConfig,
        pinned: HashSet<String>,
        secret_graph: SecretGraphData,
        refresh_cooldown: Duration,
    ) {
        // Lock ordering: pinned -> secrets -> slots.
        let mut pins = self.inner.pinned.write().unwrap();
        let old_secrets = std::mem::replace(&mut *self.inner.secrets.write().unwrap(), secret_graph);
        let old_cooldown =
            std::mem::replace(&mut *self.inner.refresh_cooldown.write().unwrap(), refresh_cooldown);
        let slots = self.inner.slots.read().unwrap();
        let previous = std::mem::replace(
            &mut *self.inner.boot.write().unwrap(),
            BootSnapshot {
                config: config.clone(),
                at: SystemTime::now(),
            },
        );
        let old_pins = std::mem::replace(&mut pins.keys, pinned);
        let fingerprint = |value: Option<&ConfigValue>| {
            use std::hash::{DefaultHasher, Hash, Hasher};
            let mut hasher = DefaultHasher::new();
            value.hash(&mut hasher);
            hasher.finish()
        };
        let mut snapshots = HashMap::with_capacity(slots.len());
        for (key, slot) in slots.iter() {
            let current = slot.sender.borrow().clone();
            let before = if old_pins.contains(key) || pins.keys.contains(key) {
                current.value.as_ref()
            } else {
                previous.config.raw(key)
            };
            let after = config.raw(key);
            if fingerprint(before) != fingerprint(after) {
                slot.publish(after.cloned(), false);
            }
            snapshots.insert(key.clone(), current);
        }
        pins.checkpoint.get_or_insert(ReloadCheckpoint {
            boot: previous,
            pinned: old_pins,
            slots: snapshots,
            has_providers: self.inner.has_providers.load(Ordering::Relaxed),
            secrets: old_secrets,
            refresh_cooldown: old_cooldown,
        });
    }

    #[cfg(feature = "dev-reload")]
    pub(crate) fn finish_reload(&self, commit: bool) {
        let mut pins = self.inner.pinned.write().unwrap();
        let Some(mut old) = pins.checkpoint.take() else {
            return;
        };
        if commit {
            return;
        }

        *self.inner.secrets.write().unwrap() = old.secrets;
        *self.inner.refresh_cooldown.write().unwrap() = old.refresh_cooldown;
        let slots = self.inner.slots.read().unwrap();
        *self.inner.boot.write().unwrap() = old.boot;
        pins.keys = old.pinned;
        self.inner
            .has_providers
            .store(old.has_providers, Ordering::Relaxed);
        for (key, slot) in slots.iter() {
            let previous = old.slots.remove(key);
            slot.sender.send_if_modified(|current| {
                if (current.runtime_write && !pins.keys.contains(key))
                    || previous
                        .as_ref()
                        .is_some_and(|s| s.version == current.version)
                {
                    return false;
                }
                let mut restored = previous.unwrap_or_else(|| self.boot_snapshot(key));
                restored.version = current.version.saturating_add(1);
                *current = restored;
                true
            });
        }
    }

    /// Create a typed handle bound to `key`'s slot.
    #[must_use]
    pub fn live_config<T: FromConfigValue + Clone + Send + Sync + 'static>(
        &self,
        key: impl Into<String>,
    ) -> LiveConfig<T> {
        let key: Arc<str> = Arc::from(key.into());
        if self.is_dead_key(&key) {
            tracing::warn!(
                config.key = %key,
                "live config key '{key}' has no value and no config provider is registered: \
                 it will stay unset unless something calls `LiveConfigRegistry::set`. \
                 Check the key for a typo, or register a `ConfigProvider` that supplies it."
            );
        }
        LiveConfig {
            slot: self.slot(&key),
            key,
            cache: Arc::new(ArcSwapOption::empty()),
            registry: self.clone(),
        }
    }

    pub fn get<T: FromConfigValue>(&self, key: &str) -> Result<T, ConfigError> {
        self.snapshot(key).get::<T>(key)
    }

    #[must_use]
    pub fn snapshot(&self, key: &str) -> LiveConfigSnapshot {
        self.slot(key).sender.borrow().clone()
    }

    pub fn set(&self, key: impl Into<String>, value: impl Into<ConfigValue>) -> bool {
        let key = key.into();
        let value = value.into();
        let pins = self.inner.pinned.read().unwrap();
        if pins.keys.contains(&key) {
            return false;
        }
        self.slot(&key).publish(Some(value), true);
        true
    }

    /// Pin `key` **and** publish `value`, bypassing the pin check.
    pub(crate) fn pin_set(&self, key: impl Into<String>, value: impl Into<ConfigValue>) {
        let key = key.into();
        let value = value.into();
        let mut pins = self.inner.pinned.write().unwrap();
        pins.keys.insert(key.clone());
        self.slot(&key).publish(Some(value), false);
    }

    pub fn set_error(&self, key: impl Into<String>, error: impl ToString) {
        let key = key.into();
        let error = error.to_string();
        self.slot(&key).set_error(error);
    }

    // ── Secret template propagation ─────────────────────────────────────

    /// Update one or more secrets for `prefix` atomically and re-render every
    /// dependent YAML key once. Returns the number of YAML keys whose rendered
    /// value actually changed.
    pub(crate) fn update_secrets_for_prefix<I, K, V>(&self, prefix: &str, entries: I) -> usize
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<SecretString>,
    {
        // Lock ordering: pinned -> secrets -> slots.
        let pins = self.inner.pinned.read().unwrap();
        let mut secrets = self.inner.secrets.write().unwrap();
        let mut affected_keys: Vec<String> = Vec::new();
        let mut seen_keys: HashSet<String> = HashSet::new();

        for (name, secret) in entries {
            let secret_ref = SecretRef::new(prefix, name.into());
            secrets.secrets.insert(
                secret_ref.clone(),
                SecretEntry {
                    value: Some(secret.into()),
                    last_error: None,
                },
            );
            if let Some(keys) = secrets.dependents.get(&secret_ref) {
                for key in keys {
                    if !pins.keys.contains(key) && seen_keys.insert(key.clone()) {
                        affected_keys.push(key.clone());
                    }
                }
            }
        }
        secrets
            .last_sync_at
            .insert(prefix.to_string(), SystemTime::now());
        secrets.prefix_errors.remove(prefix);

        let mut updated_count = 0usize;
        for key in affected_keys {
            if let Some(tpl) = secrets.templates.get(&key)
                && let Some(rendered) = tpl.render_runtime(&secrets.secrets)
                && self.slot(&key).publish_if_changed(rendered, true)
            {
                updated_count += 1;
            }
        }
        updated_count
    }

    /// Propagate a refresh error on one `(prefix, name)` secret ref to every
    /// dependent YAML key (`is_stale() == true`, last known value preserved).
    pub(crate) fn set_secret_error(&self, prefix: &str, name: &str, error: String) {
        let secret_ref = SecretRef::new(prefix, name);
        let pins = self.inner.pinned.read().unwrap();
        let mut secrets = self.inner.secrets.write().unwrap();
        secrets
            .secrets
            .entry(secret_ref.clone())
            .or_default()
            .last_error = Some(error.clone());
        let keys: Vec<String> = secrets
            .dependents
            .get(&secret_ref)
            .cloned()
            .unwrap_or_default();
        drop(secrets);
        for key in keys {
            if !pins.keys.contains(&key) {
                self.slot(&key).set_error(error.clone());
            }
        }
    }

    /// Propagate a provider-wide outage to all dependent YAML keys of `prefix`.
    pub(crate) fn set_prefix_error(&self, prefix: &str, error: String) {
        let pins = self.inner.pinned.read().unwrap();
        let mut secrets = self.inner.secrets.write().unwrap();
        secrets
            .prefix_errors
            .insert(prefix.to_string(), error.clone());
        for (secret_ref, entry) in secrets.secrets.iter_mut() {
            if secret_ref.prefix == prefix {
                entry.last_error = Some(error.clone());
            }
        }
        let keys = secrets.keys_for_prefix(prefix);
        drop(secrets);
        for key in keys {
            if !pins.keys.contains(&key) {
                self.slot(&key).set_error(error.clone());
            }
        }
    }

    /// Clear stale errors for every secret ref and dependent key of `prefix`.
    pub(crate) fn clear_prefix_errors(&self, prefix: &str) {
        let pins = self.inner.pinned.read().unwrap();
        let mut secrets = self.inner.secrets.write().unwrap();
        secrets.prefix_errors.remove(prefix);
        secrets
            .last_sync_at
            .insert(prefix.to_string(), SystemTime::now());
        for (secret_ref, entry) in secrets.secrets.iter_mut() {
            if secret_ref.prefix == prefix {
                entry.last_error = None;
            }
        }
        let keys = secrets.keys_for_prefix(prefix);
        drop(secrets);
        for key in keys {
            if !pins.keys.contains(&key) {
                self.slot(&key).clear_error();
            }
        }
    }

    // ── Dynamic runtime secret lookup & provider observability ──────────

    /// Access the connected [`SecretSource`] registered under `prefix`, if any.
    ///
    /// Allows application services to reuse the exact same authenticated,
    /// pooled, cached secret client booted by `AppBuilder`.
    #[must_use]
    pub fn secret_source(&self, prefix: &str) -> Option<Arc<dyn SecretSource>> {
        self.inner.secrets.read().unwrap().sources.get(prefix).cloned()
    }

    /// Resolve a runtime-discovered secret from the connected provider `prefix`
    /// (for references not statically written in `application.yaml`, e.g.
    /// per-tenant or database-stored secret references).
    pub async fn resolve_secret(
        &self,
        prefix: &str,
        name: &str,
    ) -> Result<SecretString, ConfigError> {
        if prefix == "env" || prefix == "file" {
            let full = format!("{prefix}:{name}");
            return DefaultSecretResolver
                .resolve(&full)
                .map(SecretString::new);
        }
        let source = self
            .secret_source(prefix)
            .ok_or_else(|| ConfigError::NotFound(format!("{prefix}:{name}")))?;
        source.resolve(name).await
    }

    /// Resolve a runtime secret reference string such as
    /// `"infisical:TENANT_42_PASS"`, `"file:/run/secrets/key"`, or `"env:API_KEY"`.
    pub async fn resolve_secret_ref(&self, reference: &str) -> Result<SecretString, ConfigError> {
        let trimmed = reference.trim();
        if let Some((prefix, name)) = trimmed.split_once(':') {
            return self.resolve_secret(prefix.trim(), name.trim()).await;
        }
        DefaultSecretResolver
            .resolve(trimmed)
            .map(SecretString::new)
    }

    /// Snapshot health and sync status for every connected external secret
    /// provider, sorted by prefix.
    #[must_use]
    pub fn secret_provider_statuses(&self) -> Vec<SecretProviderStatus> {
        // Lock ordering: secrets -> slots.
        let secrets = self.inner.secrets.read().unwrap();
        let slots = self.inner.slots.read().unwrap();
        let mut prefixes: Vec<&String> = secrets.sources.keys().collect();
        prefixes.sort();
        prefixes
            .into_iter()
            .map(|prefix| {
                let referenced_count = secrets
                    .references_by_prefix
                    .get(prefix)
                    .map_or(0, Vec::len);
                let keys = secrets.keys_for_prefix(prefix);
                let mut stale_keys = 0usize;
                let mut key_error: Option<String> = None;
                for key in &keys {
                    if let Some(slot) = slots.get(key) {
                        let snap = slot.sender.borrow();
                        if snap.is_stale() {
                            stale_keys += 1;
                            if key_error.is_none() {
                                key_error = snap.last_error.clone();
                            }
                        }
                    }
                }
                let last_error = secrets
                    .prefix_errors
                    .get(prefix)
                    .cloned()
                    .or(key_error);
                SecretProviderStatus {
                    prefix: prefix.clone(),
                    referenced_count,
                    stale_keys,
                    last_error,
                    last_sync_at: secrets.last_sync_at.get(prefix).copied(),
                }
            })
            .collect()
    }

    /// Returns `true` if any secret provider currently has stale keys or an
    /// active provider error.
    #[must_use]
    pub fn has_stale_secrets(&self) -> bool {
        self.secret_provider_statuses()
            .iter()
            .any(|s| !s.is_healthy())
    }

    // ── On-demand refresh (cancellation-safe single-flight) ─────────────

    /// Force an on-demand refresh of one `(prefix, name)` secret reference via
    /// its [`SecretSource::refresh`](super::SecretSource::refresh), re-rendering
    /// all dependent YAML keys.
    ///
    /// Concurrent callers refreshing the same `SecretRef` are coalesced
    /// (*single-flight*): the upstream fetch runs in a spawned task so one
    /// caller timing out or cancelling its request never aborts the shared
    /// refresh for other concurrent waiters.
    ///
    /// Returns `Ok(true)` if at least one dependent YAML key changed value,
    /// `Ok(false)` if unchanged (or within the configured refresh cooldown).
    pub async fn refresh_secret(&self, prefix: &str, name: &str) -> Result<bool, ConfigError> {
        let secret_ref = SecretRef::new(prefix, name);

        // Cooldown check (skipped when cooldown is zero).
        let cooldown = *self.inner.refresh_cooldown.read().unwrap();
        if !cooldown.is_zero()
            && let Some(last) = self.inner.last_refresh_at.read().unwrap().get(&secret_ref)
            && last.elapsed() < cooldown
        {
            return Ok(false);
        }

        // Single-flight coordination: spawn the leader task so cancelling one
        // caller's future never aborts the refresh for coalesced waiters.
        let cell = {
            let mut inflight = self.inner.inflight_refreshes.lock().await;
            if let Some(existing) = inflight.get(&secret_ref) {
                Arc::clone(existing)
            } else {
                let (tx, _) = watch::channel(None);
                let cell = Arc::new(InFlightRefresh { done: tx });
                inflight.insert(secret_ref.clone(), Arc::clone(&cell));

                let registry = self.clone();
                let ref_for_task = secret_ref.clone();
                let cell_for_task = Arc::clone(&cell);
                crate::rt::spawn(async move {
                    let source = registry
                        .inner
                        .secrets
                        .read()
                        .unwrap()
                        .sources
                        .get(&ref_for_task.prefix)
                        .cloned();
                    let outcome: Result<bool, ConfigError> = match source {
                        None => Err(ConfigError::NotFound(ref_for_task.to_string())),
                        Some(source) => match source.refresh(&ref_for_task.name).await {
                            Ok(fresh) => {
                                let changed_keys = registry.update_secrets_for_prefix(
                                    &ref_for_task.prefix,
                                    [(ref_for_task.name.clone(), fresh)],
                                );
                                registry
                                    .inner
                                    .last_refresh_at
                                    .write()
                                    .unwrap()
                                    .insert(ref_for_task.clone(), Instant::now());
                                Ok(changed_keys > 0)
                            }
                            Err(err) => {
                                registry.set_secret_error(
                                    &ref_for_task.prefix,
                                    &ref_for_task.name,
                                    err.to_string(),
                                );
                                Err(err)
                            }
                        },
                    };

                    let shared_result = match outcome {
                        Ok(changed) => Ok(changed),
                        Err(ref err) => Err(RefreshErr::from_config_error(err)),
                    };
                    {
                        let mut map = registry.inner.inflight_refreshes.lock().await;
                        map.remove(&ref_for_task);
                    }
                    let _ = cell_for_task.done.send(Some(shared_result));
                });

                cell
            }
        };

        let mut rx = cell.done.subscribe();
        loop {
            if let Some(outcome) = rx.borrow().clone() {
                return outcome.map_err(RefreshErr::into_config_error);
            }
            if rx.changed().await.is_err() {
                return Err(ConfigError::Load(format!(
                    "In-flight refresh for '{secret_ref}' terminated unexpectedly"
                )));
            }
        }
    }

    /// Force an on-demand refresh of all secret references feeding `key`.
    ///
    /// Returns `Ok(true)` if `key` (or any sibling sharing its secret ref)
    /// changed value, `Ok(false)` if `key` is static/pinned or unchanged.
    pub async fn refresh_key(&self, key: &str) -> Result<bool, ConfigError> {
        if self.inner.pinned.read().unwrap().keys.contains(key) {
            return Ok(false);
        }
        let refs = self.inner.secrets.read().unwrap().refs_for_key(key);
        if refs.is_empty() {
            return Ok(false);
        }
        let mut any_changed = false;
        for secret_ref in refs {
            if self
                .refresh_secret(&secret_ref.prefix, &secret_ref.name)
                .await?
            {
                any_changed = true;
            }
        }
        Ok(any_changed)
    }

    /// Refresh all referenced secrets owned by `prefix` in a single batch call
    /// ([`SecretSource::refresh_batch`](super::SecretSource::refresh_batch)) and
    /// return the number of YAML keys whose value changed.
    pub async fn refresh_prefix(&self, prefix: &str) -> Result<usize, ConfigError> {
        let (source, refs) = {
            let secrets = self.inner.secrets.read().unwrap();
            let source = secrets.sources.get(prefix).cloned();
            let refs = secrets
                .references_by_prefix
                .get(prefix)
                .cloned()
                .unwrap_or_default();
            (source, refs)
        };
        let Some(source) = source else {
            return Err(ConfigError::NotFound(format!("secret provider '{prefix}'")));
        };
        if refs.is_empty() {
            return Ok(0);
        }

        let borrowed: Vec<&str> = refs.iter().map(String::as_str).collect();
        let fetched = match source.refresh_batch(&borrowed).await {
            Ok(map) => map,
            Err(err) => {
                self.set_prefix_error(prefix, err.to_string());
                return Err(err);
            }
        };

        let mut present: Vec<(String, SecretString)> = Vec::with_capacity(fetched.len());
        let mut missing: Vec<String> = Vec::new();
        for name in &refs {
            if let Some(secret) = fetched.get(name) {
                present.push((name.clone(), secret.clone()));
            } else {
                missing.push(name.clone());
            }
        }

        let updated = self.update_secrets_for_prefix(prefix, present);
        for name in missing {
            self.set_secret_error(
                prefix,
                &name,
                format!("secret '{prefix}:{name}' is no longer present in backend"),
            );
        }

        let now = Instant::now();
        {
            let mut last_map = self.inner.last_refresh_at.write().unwrap();
            for name in refs {
                last_map.insert(SecretRef::new(prefix, name), now);
            }
        }
        Ok(updated)
    }

    /// Resolve the slot for `key`, creating (and boot-seeding) it on first use.
    fn slot(&self, key: &str) -> LiveSlot {
        if let Some(slot) = self.inner.slots.read().unwrap().get(key).cloned() {
            return slot;
        }
        let mut slots = self.inner.slots.write().unwrap();
        slots
            .entry(key.to_string())
            .or_insert_with(|| {
                let (sender, _) = watch::channel(self.boot_snapshot(key));
                LiveSlot { sender }
            })
            .clone()
    }

    /// Initial snapshot for a freshly created slot: the boot value at version 1,
    /// or the empty default when the key was absent at boot.
    fn boot_snapshot(&self, key: &str) -> LiveConfigSnapshot {
        let boot = self.inner.boot.read().unwrap();
        match boot.config.raw(key) {
            Some(value) => LiveConfigSnapshot {
                value: Some(value.clone()),
                version: 1,
                updated_at: Some(boot.at),
                last_error: None,
                #[cfg(feature = "dev-reload")]
                runtime_write: false,
            },
            None => LiveConfigSnapshot::default(),
        }
    }
}

/// Sink handed to [`ConfigProvider::watch`] for runtime updates by final YAML key.
#[derive(Clone)]
pub struct ConfigUpdateSink {
    registry: LiveConfigRegistry,
}

impl ConfigUpdateSink {
    #[must_use]
    pub fn new(registry: LiveConfigRegistry) -> Self {
        Self { registry }
    }

    pub fn set(&self, key: impl Into<String>, value: impl Into<ConfigValue>) -> bool {
        self.registry.set(key, value)
    }

    pub fn set_error(&self, key: impl Into<String>, error: impl ToString) {
        self.registry.set_error(key, error);
    }

    #[must_use]
    pub fn registry(&self) -> LiveConfigRegistry {
        self.registry.clone()
    }
}

/// Prefix-scoped sink handed to [`SecretSource::watch`](super::SecretSource::watch)
/// for pushing rotated secret values by **secret name** (decoupled from YAML paths).
///
/// Updates automatically re-render every YAML template referencing the updated
/// secret(s) — including interpolated strings, lists, and 1-to-N fan-out — and
/// publish the redacted [`ConfigValue::Secret`] into [`LiveConfigRegistry`].
#[derive(Clone)]
pub struct SecretUpdateSink {
    prefix: Arc<str>,
    registry: LiveConfigRegistry,
}

impl SecretUpdateSink {
    #[must_use]
    pub fn new(prefix: impl Into<String>, registry: LiveConfigRegistry) -> Self {
        Self {
            prefix: Arc::from(prefix.into()),
            registry,
        }
    }

    #[must_use]
    pub fn prefix(&self) -> &str {
        &self.prefix
    }

    /// Push a rotated value for `name` (the secret name within this provider's
    /// prefix). Returns the number of dependent YAML keys whose value changed.
    pub fn set(&self, name: impl Into<String>, value: impl Into<SecretString>) -> usize {
        self.registry
            .update_secrets_for_prefix(&self.prefix, [(name.into(), value.into())])
    }

    /// Atomically push multiple rotated secrets and re-render the deduplicated
    /// union of impacted YAML keys once — prevents half-rotated connection URLs
    /// when e.g. both host and password rotate together.
    pub fn set_many<I, K, V>(&self, entries: I) -> usize
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<SecretString>,
    {
        self.registry
            .update_secrets_for_prefix(&self.prefix, entries)
    }

    /// Record a refresh failure for one secret reference, marking every
    /// dependent live key as stale (`is_stale() == true`) while keeping its
    /// last known value.
    pub fn set_error(&self, name: &str, error: impl ToString) {
        let error = error.to_string();
        self.registry.set_secret_error(&self.prefix, name, error);
    }

    /// Record a provider-wide outage, marking every dependent live key of this
    /// prefix as stale (`is_stale() == true`) while keeping its last known value.
    pub fn set_all_errors(&self, error: impl ToString) {
        let error = error.to_string();
        self.registry.set_prefix_error(&self.prefix, error);
    }

    /// Clear stale errors for this prefix once the backend becomes healthy again
    /// (useful when a poll succeeds with unchanged secret values).
    pub fn mark_healthy(&self) {
        self.registry.clear_prefix_errors(&self.prefix);
    }

    #[must_use]
    pub fn registry(&self) -> LiveConfigRegistry {
        self.registry.clone()
    }
}

/// One cached typed conversion, tagged with the snapshot version it came from.
struct LiveCacheEntry<T> {
    version: u64,
    value: T,
}

/// Typed handle for one runtime-updatable config value.
///
/// The slot is resolved **once**, at handle creation — reads never touch the
/// registry's slot map. Each read compares the watch snapshot's version against
/// a shared typed cache and only runs [`FromConfigValue`] when the version
/// moved, so a per-request read costs an atomic load plus a `T` clone.
pub struct LiveConfig<T> {
    key: Arc<str>,
    slot: LiveSlot,
    /// Shared with every clone of this handle: one conversion per version per
    /// handle *family*, not per clone.
    cache: Arc<ArcSwapOption<LiveCacheEntry<T>>>,
    registry: LiveConfigRegistry,
}

impl<T> fmt::Debug for LiveConfig<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LiveConfig")
            .field("key", &self.key)
            .finish_non_exhaustive()
    }
}

impl<T> Clone for LiveConfig<T> {
    fn clone(&self) -> Self {
        Self {
            key: Arc::clone(&self.key),
            slot: self.slot.clone(),
            cache: Arc::clone(&self.cache),
            registry: self.registry.clone(),
        }
    }
}

impl<T: FromConfigValue + Clone + Send + Sync + 'static> LiveConfig<T> {
    #[must_use]
    pub fn key(&self) -> &str {
        &self.key
    }

    /// Read the current value, converting only when the snapshot version moved.
    pub fn get(&self) -> Result<T, ConfigError> {
        let (version, raw) = {
            let snapshot = self.slot.sender.borrow();
            if let Some(entry) = self.cache.load().as_ref()
                && entry.version == snapshot.version
            {
                drop(snapshot);
                return Ok(entry.value.clone());
            }
            (snapshot.version, snapshot.value.clone())
        };
        let raw = raw.ok_or_else(|| ConfigError::NotFound(self.key.to_string()))?;
        let converted = T::from_config_value(&raw, &self.key)?;
        self.cache.store(Some(Arc::new(LiveCacheEntry {
            version,
            value: converted.clone(),
        })));
        Ok(converted)
    }

    /// Force an on-demand refresh of any external secret references feeding this
    /// key (single-flight deduplicated), then return the up-to-date typed value.
    pub async fn refresh(&self) -> Result<T, ConfigError> {
        self.registry.refresh_key(&self.key).await?;
        self.get()
    }

    #[must_use]
    pub fn snapshot(&self) -> LiveConfigSnapshot {
        self.slot.sender.borrow().clone()
    }

    #[must_use]
    pub fn subscribe(&self) -> LiveConfigReceiver<T> {
        LiveConfigReceiver {
            key: Arc::clone(&self.key),
            receiver: self.slot.sender.subscribe(),
            _marker: PhantomData,
        }
    }
}

/// Watch receiver for one typed live-config value.
pub struct LiveConfigReceiver<T> {
    key: Arc<str>,
    receiver: watch::Receiver<LiveConfigSnapshot>,
    _marker: PhantomData<T>,
}

impl<T: FromConfigValue> LiveConfigReceiver<T> {
    pub async fn changed(&mut self) -> Result<(), watch::error::RecvError> {
        self.receiver.changed().await
    }

    pub fn borrow_and_update(&mut self) -> Result<T, ConfigError> {
        let snapshot = self.receiver.borrow_and_update().clone();
        snapshot.get::<T>(&self.key)
    }

    #[must_use]
    pub fn snapshot(&self) -> LiveConfigSnapshot {
        self.receiver.borrow().clone()
    }

    /// Deliver the current value, then every subsequent one, until `shutdown`
    /// fires or the registry is dropped.
    pub async fn drive<F, Fut>(mut self, shutdown: crate::rt::CancelToken, mut on_value: F)
    where
        F: FnMut(Result<T, ConfigError>) -> Fut,
        Fut: Future<Output = ()>,
    {
        on_value(self.borrow_and_update()).await;
        loop {
            crate::rt::select! {
                _ = shutdown.cancelled() => break,
                changed = self.changed() => {
                    if changed.is_err() {
                        break;
                    }
                    on_value(self.borrow_and_update()).await;
                }
            }
        }
    }
}
