use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::rt::CancelToken;

use super::runtime::SecretUpdateSink;
use super::secret_string::SecretString;
use super::{ConfigError, ConfigProperties, R2eConfig};

/// Trait for synchronous secret resolution backends.
///
/// Used by [`resolve_placeholders`] and [`R2eConfig::load_with_resolver`], or
/// adapted for a prefix on `AppBuilder::with_secret_resolver(prefix, resolver)`.
/// For async/network secret providers (Infisical, Vault, AWS, HTTP) implement
/// [`SecretProvider`] + [`SecretSource`] instead.
pub trait SecretResolver: Send + Sync {
    fn resolve(&self, reference: &str) -> Result<String, ConfigError>;
}

/// Default resolver: env vars and file references.
///
/// Supports the following reference formats:
/// - `${VAR_NAME}` — resolves from environment variable
/// - `${env:VAR_NAME}` — explicit env var resolution
/// - `${file:/path/to/secret}` — reads from file (trimmed)
pub struct DefaultSecretResolver;

impl SecretResolver for DefaultSecretResolver {
    fn resolve(&self, reference: &str) -> Result<String, ConfigError> {
        if let Some(path) = reference.strip_prefix("file:") {
            std::fs::read_to_string(path.trim())
                .map(|s| s.trim().to_string())
                .map_err(|e| ConfigError::Load(format!("Secret file '{}': {}", path.trim(), e)))
        } else if let Some(var) = reference.strip_prefix("env:") {
            std::env::var(var.trim())
                .map_err(|_| ConfigError::NotFound(format!("env:{}", var.trim())))
        } else {
            // Default: env var
            std::env::var(reference.trim())
                .map_err(|_| ConfigError::NotFound(reference.trim().to_string()))
        }
    }
}

// ── Async secret providers & sources ────────────────────────────────────────

/// Canonical identifier of a secret inside an external provider:
/// `<prefix>:<name>` (e.g. `infisical:PROD_DB_PASS`).
///
/// `Debug` and `Display` only ever print the reference name, never the secret value.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct SecretRef {
    pub prefix: String,
    pub name: String,
}

impl SecretRef {
    #[must_use]
    pub fn new(prefix: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            prefix: prefix.into(),
            name: name.into(),
        }
    }
}

impl fmt::Display for SecretRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.prefix, self.name)
    }
}

impl fmt::Debug for SecretRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SecretRef({}:{})", self.prefix, self.name)
    }
}

/// Context handed to [`SecretProvider::build`] during Phase 2a of config loading.
///
/// `bootstrap_config` already contains the loaded `application.yaml`, its
/// profile overlay, resolved bootstrap placeholders (`env:`, `file:`, `${VAR}`),
/// `R2E_*` environment overrides, and `override_config_value` entries — allowing
/// a provider to read its own settings (URL, project ID, auth credentials,
/// poll interval, timeouts) directly from `application.yaml`.
#[derive(Clone, Copy)]
pub struct SecretProviderContext<'a> {
    pub profile: &'a str,
    pub bootstrap_config: &'a R2eConfig,
}

impl<'a> SecretProviderContext<'a> {
    /// Parse a typed [`ConfigProperties`] section from the Phase-1 bootstrap config.
    pub fn section<C: ConfigProperties>(&self, prefix: &str) -> Result<C, ConfigError> {
        C::from_config(self.bootstrap_config, Some(prefix))
    }

    /// Returns `true` if any key exists under `prefix` in the bootstrap config.
    #[must_use]
    pub fn has_section(&self, prefix: &str) -> bool {
        self.bootstrap_config.has_prefix(prefix)
    }
}

/// Context handed to [`SecretSource::watch`].
#[derive(Clone, Debug)]
pub struct SecretWatchContext {
    profile: String,
    prefix: String,
    references: Arc<[String]>,
    shutdown: CancelToken,
}

impl SecretWatchContext {
    #[must_use]
    pub fn new(
        profile: impl Into<String>,
        prefix: impl Into<String>,
        references: Vec<String>,
        shutdown: CancelToken,
    ) -> Self {
        Self {
            profile: profile.into(),
            prefix: prefix.into(),
            references: Arc::from(references),
            shutdown,
        }
    }

    #[must_use]
    pub fn profile(&self) -> &str {
        &self.profile
    }

    #[must_use]
    pub fn prefix(&self) -> &str {
        &self.prefix
    }

    /// Sorted, deduplicated secret names actually referenced in `application.yaml`
    /// under this provider's prefix (e.g. `["PROD_RO_PASS", "STORE_DB_PASS"]`).
    #[must_use]
    pub fn references(&self) -> &[String] {
        &self.references
    }

    #[must_use]
    pub fn shutdown_token(&self) -> CancelToken {
        self.shutdown.clone()
    }
}

/// Connected async backend resolving, refreshing, and optionally watching
/// secrets for one placeholder prefix (e.g. `"infisical"`, `"vault"`, `"aws"`).
pub trait SecretSource: Send + Sync + 'static {
    /// Resolve one secret reference (the part **after** `<prefix>:`).
    ///
    /// Return `Err(ConfigError::NotFound(_))` when the secret does not exist so
    /// placeholders with a `:default` can fall back cleanly. Any other error
    /// (transport, TLS, auth) fails boot fast.
    fn resolve<'a>(
        &'a self,
        reference: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<SecretString, ConfigError>> + Send + 'a>>;

    /// Batch-resolve multiple secret references at boot.
    ///
    /// Return every found secret in the map. A requested reference absent from
    /// the returned map is treated as `NotFound` (falling back to `:default` if
    /// declared, or contributing to the aggregated boot `NotFound` error).
    /// Returning `Err(e)` aborts boot immediately without falling back to defaults.
    ///
    /// Network providers (Infisical, Vault KV, HTTP bulk) can override this to
    /// fetch all referenced secrets in a single round-trip.
    fn resolve_batch<'a>(
        &'a self,
        references: &'a [&'a str],
    ) -> Pin<Box<dyn Future<Output = Result<HashMap<String, SecretString>, ConfigError>> + Send + 'a>>
    {
        let owned: Vec<String> = references.iter().map(|r| (*r).to_string()).collect();
        Box::pin(async move {
            let mut out = HashMap::with_capacity(owned.len());
            for reference in owned {
                match self.resolve(&reference).await {
                    Ok(secret) => {
                        out.insert(reference, secret);
                    }
                    Err(ConfigError::NotFound(_)) => {}
                    Err(e) => return Err(e),
                }
            }
            Ok(out)
        })
    }

    /// On-demand refresh for a single secret reference (called by
    /// `LiveConfig::refresh` / `LiveConfigRegistry::refresh_secret`).
    ///
    /// Providers with an internal cache should override this to bypass or
    /// invalidate cached entries before fetching from the upstream vault.
    fn refresh<'a>(
        &'a self,
        reference: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<SecretString, ConfigError>> + Send + 'a>> {
        self.resolve(reference)
    }

    /// On-demand batch refresh for multiple secret references (called by
    /// `LiveConfigRegistry::refresh_prefix`).
    ///
    /// Network providers (Infisical, Vault KV, HTTP bulk) should override this
    /// to invalidate cached entries and fetch all references in a single
    /// round-trip instead of N sequential calls.
    fn refresh_batch<'a>(
        &'a self,
        references: &'a [&'a str],
    ) -> Pin<Box<dyn Future<Output = Result<HashMap<String, SecretString>, ConfigError>> + Send + 'a>>
    {
        let owned: Vec<String> = references.iter().map(|r| (*r).to_string()).collect();
        Box::pin(async move {
            let mut out = HashMap::with_capacity(owned.len());
            for reference in owned {
                match self.refresh(&reference).await {
                    Ok(secret) => {
                        out.insert(reference, secret);
                    }
                    Err(ConfigError::NotFound(_)) => {}
                    Err(e) => return Err(e),
                }
            }
            Ok(out)
        })
    }

    /// Watch for runtime secret rotations under supervision
    /// ([`supervise_secret_watch`]).
    ///
    /// Return contract (identical to [`ConfigProvider::watch`](super::ConfigProvider::watch)):
    /// - `Ok(())` — done watching on purpose (the default, or a one-shot watcher).
    /// - `Err(e)` — transient failure; the supervisor marks all dependent keys
    ///   stale (`is_stale() == true`) while keeping their last known values,
    ///   then restarts `watch` with capped exponential backoff.
    fn watch(
        self: Arc<Self>,
        _ctx: SecretWatchContext,
        _sink: SecretUpdateSink,
    ) -> Pin<Box<dyn Future<Output = Result<(), ConfigError>> + Send + 'static>> {
        Box::pin(async { Ok(()) })
    }
}

/// Boot-time factory registered via `AppBuilder::with_secret_provider`.
///
/// Receives the Phase-1 bootstrap configuration (`application.yaml` with `env:`
/// and `file:` already resolved) so the provider can configure itself from YAML
/// and connect asynchronously before Phase-2 secret placeholder resolution runs.
pub trait SecretProvider: Send + Sync + 'static {
    /// Placeholder prefix owned by this provider (e.g. `"infisical"`, `"vault"`).
    /// Used in `${<prefix>:<ref>}` placeholders.
    fn prefix(&self) -> &str;

    /// Whether `${<prefix>:<name>:<default>}` splits on the first `:` after
    /// `<prefix>:` to parse a default value (default: `true`).
    ///
    /// Providers whose native reference syntax contains colons (e.g. AWS ARNs)
    /// can return `false` so the entire string after `<prefix>:` is treated as
    /// the secret reference verbatim.
    fn supports_default(&self) -> bool {
        true
    }

    /// Initialize/connect the [`SecretSource`] from the Phase-1 bootstrap config.
    fn build<'a>(
        self: Box<Self>,
        ctx: SecretProviderContext<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<Arc<dyn SecretSource>, ConfigError>> + Send + 'a>>;
}

/// Validate a custom secret provider prefix.
///
/// Must be non-empty, ASCII alphanumeric plus `-` or `_`, and must not collide
/// with the built-in bootstrap prefixes `env` and `file`.
pub(crate) fn validate_secret_prefix(prefix: &str) -> Result<(), ConfigError> {
    if prefix.is_empty() {
        return Err(ConfigError::Load(
            "Secret provider prefix must not be empty".to_string(),
        ));
    }
    if prefix.eq_ignore_ascii_case("env") || prefix.eq_ignore_ascii_case("file") {
        return Err(ConfigError::Load(format!(
            "Secret provider prefix '{prefix}' is reserved for the built-in bootstrap resolver"
        )));
    }
    if !prefix
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(ConfigError::Load(format!(
            "Secret provider prefix '{prefix}' contains invalid characters (allowed: ASCII letters, digits, '-', '_')"
        )));
    }
    Ok(())
}

/// Adapter wrapping an already-constructed [`SecretSource`] as a [`SecretProvider`].
pub(crate) struct StaticSecretSourceProvider {
    prefix: String,
    supports_default: bool,
    source: Arc<dyn SecretSource>,
}

impl StaticSecretSourceProvider {
    pub(crate) fn new(prefix: String, source: Arc<dyn SecretSource>) -> Self {
        Self {
            prefix,
            supports_default: true,
            source,
        }
    }
}

impl SecretProvider for StaticSecretSourceProvider {
    fn prefix(&self) -> &str {
        &self.prefix
    }

    fn supports_default(&self) -> bool {
        self.supports_default
    }

    fn build<'a>(
        self: Box<Self>,
        _ctx: SecretProviderContext<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<Arc<dyn SecretSource>, ConfigError>> + Send + 'a>> {
        Box::pin(async move { Ok(self.source) })
    }
}

/// Adapter bridging a synchronous [`SecretResolver`] into an async [`SecretSource`].
pub(crate) struct SyncSecretResolverSource<R: SecretResolver + 'static> {
    resolver: R,
}

impl<R: SecretResolver + 'static> SyncSecretResolverSource<R> {
    pub(crate) fn new(resolver: R) -> Self {
        Self { resolver }
    }
}

impl<R: SecretResolver + 'static> SecretSource for SyncSecretResolverSource<R> {
    fn resolve<'a>(
        &'a self,
        reference: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<SecretString, ConfigError>> + Send + 'a>> {
        let res = self.resolver.resolve(reference).map(SecretString::new);
        Box::pin(async move { res })
    }
}

/// Inert [`SecretSource`] that reports every reference as `NotFound` and
/// performs no network or background watch activity.
///
/// Returned by providers when disabled via config (`<prefix>.enabled: false`)
/// so placeholders with `:default` fallbacks and dev/test overrides continue to
/// work while un-defaulted secret references still fail fast at boot.
#[derive(Clone, Copy, Debug, Default)]
pub struct DisabledSecretSource;

impl SecretSource for DisabledSecretSource {
    fn resolve<'a>(
        &'a self,
        reference: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<SecretString, ConfigError>> + Send + 'a>> {
        let name = reference.to_string();
        Box::pin(async move { Err(ConfigError::NotFound(name)) })
    }

    fn resolve_batch<'a>(
        &'a self,
        _references: &'a [&'a str],
    ) -> Pin<Box<dyn Future<Output = Result<HashMap<String, SecretString>, ConfigError>> + Send + 'a>>
    {
        Box::pin(async { Ok(HashMap::new()) })
    }

    fn refresh_batch<'a>(
        &'a self,
        _references: &'a [&'a str],
    ) -> Pin<Box<dyn Future<Output = Result<HashMap<String, SecretString>, ConfigError>> + Send + 'a>>
    {
        Box::pin(async { Ok(HashMap::new()) })
    }
}

/// Thread-safe in-memory [`SecretSource`] designed for tests, local dev, and
/// `AppBuilder::override_secret_source`.
///
/// `Clone` shares the underlying map (`Arc<RwLock<...>>`), so a test can keep a
/// handle to mutate secrets via [`set`](Self::set) / [`remove`](Self::remove)
/// and exercise `LiveConfig::refresh()` after boot. `Debug` never prints values.
#[derive(Clone, Default)]
pub struct InMemorySecretSource {
    values: Arc<std::sync::RwLock<HashMap<String, SecretString>>>,
}

impl fmt::Debug for InMemorySecretSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let len = self.values.read().map(|m| m.len()).unwrap_or(0);
        f.debug_struct("InMemorySecretSource")
            .field("len", &len)
            .finish()
    }
}

impl InMemorySecretSource {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Insert or update a secret in place.
    pub fn set(&self, name: impl Into<String>, value: impl Into<SecretString>) -> &Self {
        self.values
            .write()
            .unwrap()
            .insert(name.into(), value.into());
        self
    }

    /// Remove a secret so subsequent resolutions/refreshes return `NotFound`.
    pub fn remove(&self, name: &str) -> Option<SecretString> {
        self.values.write().unwrap().remove(name)
    }
}

impl<K, V, const N: usize> From<[(K, V); N]> for InMemorySecretSource
where
    K: Into<String>,
    V: Into<SecretString>,
{
    fn from(entries: [(K, V); N]) -> Self {
        let map = entries
            .into_iter()
            .map(|(k, v)| (k.into(), v.into()))
            .collect();
        Self {
            values: Arc::new(std::sync::RwLock::new(map)),
        }
    }
}

impl<K, V> FromIterator<(K, V)> for InMemorySecretSource
where
    K: Into<String>,
    V: Into<SecretString>,
{
    fn from_iter<T: IntoIterator<Item = (K, V)>>(iter: T) -> Self {
        let map = iter
            .into_iter()
            .map(|(k, v)| (k.into(), v.into()))
            .collect();
        Self {
            values: Arc::new(std::sync::RwLock::new(map)),
        }
    }
}

impl SecretSource for InMemorySecretSource {
    fn resolve<'a>(
        &'a self,
        reference: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<SecretString, ConfigError>> + Send + 'a>> {
        let found = self.values.read().unwrap().get(reference).cloned();
        let name = reference.to_string();
        Box::pin(async move { found.ok_or(ConfigError::NotFound(name)) })
    }

    fn resolve_batch<'a>(
        &'a self,
        references: &'a [&'a str],
    ) -> Pin<Box<dyn Future<Output = Result<HashMap<String, SecretString>, ConfigError>> + Send + 'a>>
    {
        let guard = self.values.read().unwrap();
        let mut out = HashMap::with_capacity(references.len());
        for &name in references {
            if let Some(val) = guard.get(name) {
                out.insert(name.to_string(), val.clone());
            }
        }
        Box::pin(async move { Ok(out) })
    }

    fn refresh_batch<'a>(
        &'a self,
        references: &'a [&'a str],
    ) -> Pin<Box<dyn Future<Output = Result<HashMap<String, SecretString>, ConfigError>> + Send + 'a>>
    {
        self.resolve_batch(references)
    }
}

// ── Watch supervision for SecretSource ──────────────────────────────────────

const SECRET_WATCH_BACKOFF_INITIAL: Duration = Duration::from_secs(1);
const SECRET_WATCH_BACKOFF_MAX: Duration = Duration::from_secs(30);
const SECRET_WATCH_HEALTHY_AFTER: Duration = Duration::from_secs(60);

/// Run one [`SecretSource::watch`] under supervision until shutdown.
///
/// Mirrors [`supervise_config_watch`](super::supervise_config_watch): restarts
/// failed watches with capped exponential backoff, stops on `Ok(())` or
/// shutdown cancellation, and marks all dependent live-config keys stale
/// (`is_stale() == true`) whenever the watch returns `Err`.
pub async fn supervise_secret_watch(
    source: Arc<dyn SecretSource>,
    ctx: SecretWatchContext,
    sink: SecretUpdateSink,
) {
    supervise_secret_watch_with_backoff(
        source,
        ctx,
        sink,
        SECRET_WATCH_BACKOFF_INITIAL,
        SECRET_WATCH_BACKOFF_MAX,
    )
    .await;
}

/// [`supervise_secret_watch`] with explicit backoff bounds — tests only.
#[doc(hidden)]
pub async fn supervise_secret_watch_with_backoff(
    source: Arc<dyn SecretSource>,
    ctx: SecretWatchContext,
    sink: SecretUpdateSink,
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
            outcome = source.clone().watch(ctx.clone(), sink.clone()) => outcome,
        };
        match outcome {
            Ok(()) => return,
            Err(error) => {
                if shutdown.is_cancelled() {
                    return;
                }
                sink.set_all_errors(&error);
                if started.elapsed() >= SECRET_WATCH_HEALTHY_AFTER {
                    delay = initial_backoff;
                }
                tracing::warn!(
                    secret.prefix = %ctx.prefix(),
                    error = %error,
                    retry_in_ms = delay.as_millis() as u64,
                    "secret provider watch failed — restarting"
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

// ── Synchronous placeholder resolution ──────────────────────────────────────

/// How deep a resolved value may itself resolve placeholders. A cycle is
/// caught by name long before; this bounds a custom resolver that keeps
/// producing new references.
pub(crate) const MAX_DEPTH: usize = 32;

/// Resolve `${...}` placeholders in a string value.
///
/// - `${VAR}` / `${env:VAR}` — the environment variable; `${file:/path}` — the
///   trimmed file content.
/// - `${VAR:default}` / `${env:VAR:default}` — everything after the colon is
///   the default, **verbatim**, used when `VAR` is not set (a variable set to
///   the empty string stays empty). `${VAR:-1}` therefore yields `-1` and
///   `${VAR:}` the empty string: there is no shell-style `:-` operator.
///   `file:` references take no default (`:` belongs to the path).
/// - Placeholders nest: a default may hold one (`${A:${B:x}}`), and a resolved
///   value is rendered in turn. A value that refers back to itself is an
///   error naming the chain (`A -> B -> A`) instead of a hang.
///
/// When variables are missing, the `ConfigError::NotFound` names **all** of
/// them (comma-separated), not only the first.
pub fn resolve_placeholders(
    value: &str,
    resolver: &dyn SecretResolver,
) -> Result<String, ConfigError> {
    let mut missing = Missing::default();
    let (rendered, _) = resolve_collecting_tainted(value, resolver, &mut missing)?;
    missing.into_result()?;
    Ok(rendered)
}

/// The references that could not be resolved, gathered so one error names
/// them all.
#[derive(Default)]
pub(crate) struct Missing(pub(crate) Vec<String>);

impl Missing {
    pub(crate) fn push(&mut self, name: impl Into<String>) {
        self.0.push(name.into());
    }

    pub(crate) fn into_result(mut self) -> Result<(), ConfigError> {
        if self.0.is_empty() {
            return Ok(());
        }
        self.0.sort();
        self.0.dedup();
        Err(ConfigError::NotFound(self.0.join(", ")))
    }
}

/// [`resolve_placeholders`], with missing references recorded in `missing`
/// (and rendered empty) instead of failing, and a `bool` indicating whether
/// at least one `file:` secret reference contributed to the output.
pub(crate) fn resolve_collecting_tainted(
    value: &str,
    resolver: &dyn SecretResolver,
    missing: &mut Missing,
) -> Result<(String, bool), ConfigError> {
    let mut renderer = Renderer {
        resolver,
        stack: Vec::new(),
        missing,
        tainted: false,
    };
    let rendered = renderer.render(value)?;
    Ok((rendered, renderer.tainted))
}

struct Renderer<'a> {
    resolver: &'a dyn SecretResolver,
    /// References currently being rendered, outermost first.
    stack: Vec<String>,
    missing: &'a mut Missing,
    /// Set when any resolved value came from a `file:` reference.
    tainted: bool,
}

impl Renderer<'_> {
    fn render(&mut self, text: &str) -> Result<String, ConfigError> {
        let mut out = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(start) = rest.find("${") {
            out.push_str(&rest[..start]);
            let body = &rest[start + 2..];
            let end = closing_brace(body)
                .ok_or_else(|| ConfigError::Load("Unclosed placeholder".into()))?;
            let resolved = self.reference(&body[..end])?;
            out.push_str(&resolved);
            rest = &body[end + 1..];
        }
        out.push_str(rest);
        Ok(out)
    }

    /// Resolve one reference — the text between `${` and its `}`.
    fn reference(&mut self, reference: &str) -> Result<String, ConfigError> {
        // The whole text first: a custom resolver may use colons in its own
        // reference syntax (`vault:secret/path`).
        if let Some(value) = self.lookup(reference)? {
            if reference.starts_with("file:") {
                self.tainted = true;
            }
            return self.nested(reference, &value);
        }
        // `file:` takes no default: the colon is part of the path syntax.
        if !reference.starts_with("file:") {
            // For `env:VAR:default`, skip the colon of the `env:` prefix.
            let from = if reference.starts_with("env:") { 4 } else { 0 };
            if let Some(colon) = reference[from..].find(':') {
                let (name, default) = (&reference[..from + colon], &reference[from + colon + 1..]);
                return match self.lookup(name)? {
                    Some(value) => self.nested(name, &value),
                    None => self.render(default),
                };
            }
        }
        self.missing.0.push(reference.trim().to_string());
        Ok(String::new())
    }

    fn lookup(&self, reference: &str) -> Result<Option<String>, ConfigError> {
        match self.resolver.resolve(reference) {
            Ok(value) => Ok(Some(value)),
            Err(ConfigError::NotFound(_)) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Render the placeholders of a resolved value, refusing a reference that
    /// is already being rendered.
    fn nested(&mut self, reference: &str, value: &str) -> Result<String, ConfigError> {
        // Secret file values are opaque — do not expand `${...}` inside them.
        if reference.starts_with("file:") || !value.contains("${") {
            return Ok(value.to_string());
        }
        let name = reference.trim();
        if self.stack.iter().any(|seen| seen == name) || self.stack.len() >= MAX_DEPTH {
            let mut chain = self.stack.clone();
            chain.push(name.to_string());
            return Err(ConfigError::Load(format!(
                "Placeholder cycle {}",
                chain.join(" -> ")
            )));
        }
        self.stack.push(name.to_string());
        let rendered = self.render(value);
        self.stack.pop();
        rendered
    }
}

/// Index of the `}` closing a placeholder whose body starts at `body[0]`,
/// skipping the placeholders nested inside it.
pub(crate) fn closing_brace(body: &str) -> Option<usize> {
    let bytes = body.as_bytes();
    let mut depth = 0usize;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'$' if bytes.get(i + 1) == Some(&b'{') => {
                depth += 1;
                i += 1;
            }
            b'}' if depth == 0 => return Some(i),
            b'}' => depth -= 1,
            _ => {}
        }
        i += 1;
    }
    None
}
