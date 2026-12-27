mod de;
mod loader;
pub mod layered;
mod runtime;
pub mod secret_string;
pub mod secrets;
mod serde_config;
pub(crate) mod templates;
mod tree;
pub mod typed;
pub mod validation;
pub mod value;

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

pub use layered::Layered;
pub use runtime::{
    supervise_config_watch, supervise_config_watch_with_backoff, ConfigProvider,
    ConfigProviderContext, ConfigUpdateSink, ConfigWatchContext, LiveConfig, LiveConfigReceiver,
    LiveConfigRegistry, LiveConfigSnapshot, SecretProviderStatus, SecretUpdateSink,
};
pub use secret_string::SecretString;
pub use secrets::{
    supervise_secret_watch, supervise_secret_watch_with_backoff, DefaultSecretResolver,
    DisabledSecretSource, InMemorySecretSource, SecretProvider, SecretProviderContext, SecretRef,
    SecretResolver, SecretSource, SecretWatchContext,
};
pub use serde_config::SerdeConfig;
pub use typed::{ConfigProperties, NoChildren, PropertyMeta};
pub use validation::{
    validate_declared_keys, validate_declared_sections, validate_keys, validate_section,
    validate_section_keys, ConfigErrorReport, ConfigValidationError, MissingKeyError,
    SectionValidator,
};
pub use value::{deserialize_value, ConfigValue, FromConfigValue};

/// Config key storing the active application profile.
pub(crate) const PROFILE_KEY: &str = "r2e.profile";

/// Environment variable selecting the active application profile.
pub(crate) const PROFILE_ENV: &str = "R2E_PROFILE";

/// Fallback profile name when no profile is forced, set via env, or in config.
pub(crate) const DEFAULT_PROFILE: &str = "default";

/// Resolve the active profile: forced (`with_profile`) > `R2E_PROFILE` env >
/// `r2e.profile` config > `"default"`.
pub(crate) fn resolve_profile(forced: Option<&str>, config: Option<&R2eConfig>) -> String {
    forced
        .map(str::to_string)
        .or_else(|| std::env::var(PROFILE_ENV).ok())
        .or_else(|| config.and_then(|c| c.try_get::<String>(PROFILE_KEY)))
        .unwrap_or_else(|| DEFAULT_PROFILE.to_string())
}

/// How a bean/producer/controller consumes one of its declared config keys.
///
/// R2E has exactly **two freshness modes** for configuration, and this enum is
/// the discriminator between them:
///
/// - **Copied** ([`Required`](ConfigKeyKind::Required) /
///   [`Optional`](ConfigKeyKind::Optional) /
///   [`Section`](ConfigKeyKind::Section)) — the value is read once at
///   construction and stored in the bean. Freshness comes from *rebuilding*:
///   the key participates in the bean's dev-reload fingerprint, so editing it
///   under `r2e dev` reconstructs the declaring bean and its dependents.
/// - **Subscribed** ([`Live`](ConfigKeyKind::Live)) — the bean holds a
///   `LiveConfig<T>` handle bound to a registry slot. Freshness comes from
///   *push*: the value is delivered through the slot, so the key must **not**
///   be fingerprinted (rebuilding would be pointless churn that also throws
///   away the bean's in-memory state).
///
/// Presence validation is orthogonal and only applies to `Required`.
///
/// One entry's `key` is an **exact** config key for every kind except
/// [`Section`](ConfigKeyKind::Section), where it is a dotted **prefix**.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConfigKeyKind {
    /// `#[config("key")]` on a non-`Option` field/param: the value must be
    /// present at startup, and it is fingerprinted.
    Required,
    /// `#[config("key")]` on an `Option<T>` field/param: absence is allowed,
    /// but the value is still fingerprinted (editing it rebuilds the bean).
    Optional,
    /// `#[config_section(prefix = "…")]` — a typed [`ConfigProperties`] struct
    /// copied out of the config at construction. The entry's key is the
    /// **prefix**, not an exact key: the declaring bean is fingerprinted over
    /// *every* config key under that prefix
    /// ([`R2eConfig::prefix_fingerprint`]), so editing any field of the section
    /// rebuilds it.
    ///
    /// Never presence-validated: a section validates itself at construction —
    /// `ConfigProperties::from_config` reports a missing or mistyped field and
    /// the generated init panics with the section name. Adding a second,
    /// key-level presence check here would be redundant and could not even name
    /// the required keys (they live in the struct, not in the attribute).
    Section,
    /// `#[live_config("key")]`: the value is subscribed, never presence-
    /// validated, and deliberately **excluded** from the bean fingerprint.
    Live,
}

impl ConfigKeyKind {
    /// Whether the key must be present in the configuration at startup.
    ///
    /// `Section` is deliberately **not** required: construction *is* its
    /// validator (see the variant docs).
    pub fn is_required(self) -> bool {
        matches!(self, ConfigKeyKind::Required)
    }

    /// Whether the key participates in the declaring bean's dev-reload
    /// fingerprint (i.e. whether editing it should rebuild the bean).
    pub fn is_fingerprinted(self) -> bool {
        !matches!(self, ConfigKeyKind::Live)
    }

    /// Whether the entry's key is a dotted **prefix** covering a whole config
    /// section rather than one exact key. Drives the fingerprint split in
    /// `BeanRegistry::compute_reg_fingerprint`.
    pub fn is_prefix(self) -> bool {
        matches!(self, ConfigKeyKind::Section)
    }
}

/// A single validation error detail from typed config validation (e.g., garde).
#[derive(Debug, Clone)]
pub struct ConfigValidationDetail {
    pub key: String,
    pub message: String,
}

/// Error type for configuration operations.
#[derive(Debug)]
pub enum ConfigError {
    /// The requested key was not found in the configuration.
    NotFound(String),
    /// The value could not be converted to the requested type.
    TypeMismatch { key: String, expected: &'static str },
    /// An I/O or YAML parsing error occurred while loading config files.
    Load(String),
    /// Serde deserialization failed (used by `deserialize_value` / `FromConfigValue` derive).
    Deserialize { key: String, message: String },
    /// Validation errors from typed config (e.g., garde constraints).
    Validation(Vec<ConfigValidationDetail>),
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ConfigError::NotFound(key) => write!(f, "Config key not found: {key}"),
            ConfigError::TypeMismatch { key, expected } => {
                write!(f, "Config type mismatch for '{key}': expected {expected}")
            }
            ConfigError::Load(msg) => write!(f, "Config load error: {msg}"),
            ConfigError::Deserialize { key, message } => {
                write!(f, "Config deserialization error for '{key}': {message}")
            }
            ConfigError::Validation(details) => {
                write!(f, "Config validation errors:")?;
                for detail in details {
                    write!(f, "\n  - {}: {}", detail.key, detail.message)?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for ConfigError {}

/// Application configuration loaded from YAML files, `.env` files, and environment variables.
///
/// Resolution order (lowest to highest priority):
/// 1. `application.yaml`
/// 2. `.env` file (loaded into process environment)
/// 3. Environment variables prefixed with `R2E_` (e.g., `R2E_SERVER_PORT=8080`
///    sets `server.port`). The prefix is stripped, the remainder is
///    lowercased, and `_` is replaced with `.`. The mapping is strict (no
///    fuzzy matching): a key containing `-` or an in-segment `_`
///    (`security.jwt.jwks-url`) is not addressable via any `R2E_` var — use
///    a `${VAR}` placeholder in YAML for env-driven values of such keys.
///    Unprefixed env vars are ignored so the config namespace does not
///    collide with the general process environment.
///
/// `.env` files never overwrite already-set environment variables.
#[derive(Debug, Clone)]
pub struct R2eConfig {
    values: Arc<HashMap<String, ConfigValue>>,
    /// YAML paths of the flat keys whose dotted form is ambiguous (see
    /// [`loader::KeyPaths`]); read by [`tree`](Self::tree) only.
    paths: Arc<loader::KeyPaths>,
}

/// Default base config file name used by [`R2eConfig::load`].
pub const DEFAULT_CONFIG_FILE: &str = "application.yaml";

/// Derive the profile overlay file for a base config file:
/// `<stem>-<profile>.<ext>` next to the base file (`patina.yaml` + `test`
/// → `patina-test.yaml`; an extension-less base gets `-<profile>` appended).
fn profile_file_for(base: &Path, profile: &str) -> std::path::PathBuf {
    let stem = base
        .file_stem()
        .map(|s| s.to_string_lossy())
        .unwrap_or_default();
    let name = match base.extension() {
        Some(ext) => format!("{stem}-{profile}.{}", ext.to_string_lossy()),
        None => format!("{stem}-{profile}"),
    };
    base.with_file_name(name)
}

/// Overlay `R2E_`-prefixed environment variables onto a config values map.
///
/// The mapping is **strict**: the prefix is stripped, the remainder is
/// lowercased, and every `_` becomes `.` (`R2E_SERVER_PORT` → `server.port`).
/// No fuzzy/relaxed matching against existing keys — a silently mis-mapped
/// setting is worse than an unaddressable one. Consequence: a key containing
/// `-` or an in-segment `_` (`security.jwt.jwks-url`, `database.max_idle`)
/// cannot be targeted by any `R2E_` var; env-driven values for such keys go
/// through `${VAR}` placeholders in YAML instead.
fn env_overlay_key(env_key: &str) -> Option<String> {
    env_key
        .strip_prefix("R2E_")
        .filter(|rest| !rest.is_empty())
        .map(|rest| rest.to_lowercase().replace('_', "."))
}

fn apply_env_overlay<I: IntoIterator<Item = (String, String)>>(
    values: &mut HashMap<String, ConfigValue>,
    env: I,
) {
    for (env_key, env_val) in env {
        if let Some(config_key) = env_overlay_key(&env_key) {
            values.insert(config_key, ConfigValue::String(env_val));
        }
    }
}

// ── Constructors ─────────────────────────────────────────────────────────

impl R2eConfig {
    /// Load configuration with a custom secret resolver.
    ///
    /// Looks for `application.yaml` in the current working directory,
    /// overlays the profile file (see
    /// [`load_profiled_with_resolver`](Self::load_profiled_with_resolver)),
    /// resolves `${...}` placeholders in string values, then overlays
    /// environment variables.
    pub fn load_with_resolver(resolver: &dyn SecretResolver) -> Result<Self, ConfigError> {
        Self::load_profiled_with_resolver(None, resolver)
    }

    /// Load configuration for a specific profile.
    ///
    /// Same pipeline as
    /// [`load_from_with_resolver`](Self::load_from_with_resolver), with the
    /// default `application.yaml` base file — except a missing base file is
    /// tolerated here (apps may run on env vars alone).
    pub fn load_profiled_with_resolver(
        profile: Option<&str>,
        resolver: &dyn SecretResolver,
    ) -> Result<Self, ConfigError> {
        // The default base file is optional: apps may run on env vars alone.
        Self::load_impl(Path::new(DEFAULT_CONFIG_FILE), profile, resolver, false)
    }

    /// Load configuration from a custom base file, for a specific profile,
    /// with a custom secret resolver. This is the full form every other
    /// `load*` constructor delegates to.
    ///
    /// Resolution order (lowest to highest priority):
    /// 1. The base file (e.g. `patina.yaml`)
    /// 2. Its profile sibling `<stem>-{profile}.<ext>` (e.g.
    ///    `patina-test.yaml`, when the file exists and the profile is not
    ///    `default`)
    /// 3. `${...}` secret placeholders resolved in string values
    /// 4. `R2E_`-prefixed environment variables (strict `_`→`.` mapping)
    ///
    /// The profile itself is resolved as: `profile` argument >
    /// `R2E_PROFILE` env var > `r2e.profile` key in the base file >
    /// `"default"`. The resolved profile is written back to the
    /// `r2e.profile` key so downstream consumers agree on it.
    ///
    /// # Errors
    ///
    /// Unlike [`load`](Self::load) — where the default `application.yaml` is
    /// optional — an explicitly requested base file that does not exist is
    /// `ConfigError::Load` (a typo'd name would otherwise silently yield an
    /// empty config). The profile sibling stays optional.
    pub fn load_from_with_resolver(
        file: impl AsRef<Path>,
        profile: Option<&str>,
        resolver: &dyn SecretResolver,
    ) -> Result<Self, ConfigError> {
        Self::load_impl(file.as_ref(), profile, resolver, true)
    }

    /// Raw pre-placeholder YAML values + paths + resolved profile, used by
    /// `AppBuilder::load_config` Phase 1 so Phase 2 can run bootstrap and async
    /// secret resolution cleanly without re-reading disk.
    pub(crate) fn load_raw_impl(
        file: &Path,
        profile: Option<&str>,
        require_file: bool,
    ) -> Result<RawLoadedConfig, ConfigError> {
        let mut flat = loader::Flat::default();

        // 1. Load base config. `is_file()` (not `exists()`) so a directory
        // path gets this clear error instead of a raw "Is a directory" io
        // error from the read.
        if require_file && !file.is_file() {
            return Err(ConfigError::Load(format!(
                "config file not found (or not a regular file): {}",
                file.display()
            )));
        }
        loader::load_yaml_file(file, &mut flat)?;

        // 2. Load .env file (does NOT overwrite existing env vars)
        let _ = dotenvy::dotenv();

        // 3. Overlay the profile-specific file.
        let resolved_profile = profile
            .map(str::to_string)
            .or_else(|| std::env::var(PROFILE_ENV).ok())
            .or_else(|| match flat.values.get(PROFILE_KEY) {
                Some(ConfigValue::String(s)) => Some(s.clone()),
                _ => None,
            });
        if let Some(ref p) = resolved_profile {
            if p != DEFAULT_PROFILE {
                loader::load_yaml_file(&profile_file_for(file, p), &mut flat)?;
            }
            flat.values
                .insert(PROFILE_KEY.to_string(), ConfigValue::String(p.clone()));
        }

        Ok(RawLoadedConfig {
            values: flat.values,
            paths: flat.paths,
        })
    }

    pub(crate) fn into_raw(self) -> RawLoadedConfig {
        RawLoadedConfig {
            values: (*self.values).clone(),
            paths: (*self.paths).clone(),
        }
    }

    pub(crate) fn from_raw_parts(
        values: HashMap<String, ConfigValue>,
        paths: Arc<loader::KeyPaths>,
    ) -> Self {
        Self {
            values: Arc::new(values),
            paths,
        }
    }

    /// Load configuration asynchronously using a set of [`SecretProvider`]s
    /// (two-phase: YAML + `env:`/`file:` bootstrap → provider `build()` → async
    /// batch secret resolution → `R2E_` env overlay).
    ///
    /// Useful for standalone callers (`App::setup`, CLI tools, tests) that want
    /// the same two-phase async loading outside `AppBuilder`.
    pub async fn load_with_secret_providers(
        file: Option<&Path>,
        profile: Option<&str>,
        providers: Vec<Box<dyn SecretProvider>>,
    ) -> Result<Self, ConfigError> {
        let (path, require_file) = match file {
            Some(p) => (p, true),
            None => (Path::new(DEFAULT_CONFIG_FILE), false),
        };
        let raw = Self::load_raw_impl(path, profile, require_file)?;
        let paths = Arc::new(raw.paths);
        let mut deferred_prefixes = HashSet::new();
        for p in &providers {
            secrets::validate_secret_prefix(p.prefix())?;
            if !deferred_prefixes.insert(p.prefix().to_string()) {
                return Err(ConfigError::Load(format!(
                    "Duplicate secret provider prefix '{}'",
                    p.prefix()
                )));
            }
        }

        // Phase 2a: bootstrap resolution on a clone (keeps `raw.values` intact
        // so Phase 2c compiles templates in one pass without double-interpolation
        // or loss of `file:` taint).
        let mut raw_values = raw.values;
        let mut bootstrap_values = raw_values.clone();
        templates::resolve_bootstrap_values(&mut bootstrap_values, &deferred_prefixes, false)?;
        let mut bootstrap = Self::from_raw_parts(bootstrap_values, Arc::clone(&paths));
        bootstrap.apply_current_env_overlay();

        // Phase 2b: connect providers using bootstrap config (skip unused
        // providers that have no config section in YAML).
        let referenced = templates::scan_referenced_prefixes(&raw_values, &deferred_prefixes);
        let resolved_profile = resolve_profile(profile, Some(&bootstrap));
        let mut connected = HashMap::with_capacity(providers.len());
        for provider in providers {
            let prefix = provider.prefix().to_string();
            let supports_default = provider.supports_default();
            if !referenced.contains(&prefix) && !bootstrap.has_prefix(&prefix) {
                continue;
            }
            let source = provider
                .build(SecretProviderContext {
                    profile: &resolved_profile,
                    bootstrap_config: &bootstrap,
                })
                .await?;
            connected.insert(
                prefix,
                templates::ConnectedSource {
                    supports_default,
                    source,
                },
            );
        }

        // Phase 2c: compile & resolve external secret placeholders in one pass
        let _graph = templates::resolve_secrets_async(&mut raw_values, &connected).await?;
        let mut final_cfg = Self::from_raw_parts(raw_values, paths);
        final_cfg.apply_current_env_overlay();
        Ok(final_cfg)
    }

    fn load_impl(
        file: &Path,
        profile: Option<&str>,
        resolver: &dyn SecretResolver,
        require_file: bool,
    ) -> Result<Self, ConfigError> {
        let RawLoadedConfig { mut values, paths } =
            Self::load_raw_impl(file, profile, require_file)?;

        // 4. Resolve ${...} placeholders in string values
        resolve_string_values(&mut values, resolver)?;

        // 5. Overlay environment variables.
        apply_env_overlay(&mut values, std::env::vars());

        Ok(R2eConfig {
            values: Arc::new(values),
            paths: Arc::new(paths),
        })
    }

    /// Load configuration (default resolver: env + file).
    ///
    /// Looks for `application.yaml` in the current working directory,
    /// overlays `application-{profile}.yaml` when a profile is active,
    /// then overlays environment variables.
    pub fn load() -> Result<Self, ConfigError> {
        Self::load_with_resolver(&DefaultSecretResolver)
    }

    /// [`load`](Self::load) with an explicit profile (wins over `R2E_PROFILE`).
    pub fn load_profiled(profile: Option<&str>) -> Result<Self, ConfigError> {
        Self::load_profiled_with_resolver(profile, &DefaultSecretResolver)
    }

    /// Load configuration from a custom base file instead of
    /// `application.yaml` (e.g. `R2eConfig::load_from("patina.yaml")`).
    ///
    /// The profile overlay file is derived from the base name
    /// (`patina.yaml` + profile `test` → `patina-test.yaml`); secret
    /// resolution and the env overlay apply exactly as in
    /// [`load`](Self::load). A missing base file is an error (see
    /// [`load_from_with_resolver`](Self::load_from_with_resolver)).
    pub fn load_from(file: impl AsRef<Path>) -> Result<Self, ConfigError> {
        Self::load_from_with_resolver(file, None, &DefaultSecretResolver)
    }

    /// [`load_from`](Self::load_from) with an explicit profile (wins over
    /// `R2E_PROFILE`).
    pub fn load_profiled_from(
        file: impl AsRef<Path>,
        profile: Option<&str>,
    ) -> Result<Self, ConfigError> {
        Self::load_from_with_resolver(file, profile, &DefaultSecretResolver)
    }

    /// Apply the `R2E_`-prefixed environment overlay to an existing values
    /// map. Exposed for testing the overlay behaviour without mutating the
    /// process environment.
    #[doc(hidden)]
    pub fn apply_env_overlay_for_test<I: IntoIterator<Item = (String, String)>>(
        values: &mut HashMap<String, ConfigValue>,
        env: I,
    ) {
        apply_env_overlay(values, env);
    }

    /// Re-apply the current process `R2E_` environment overlay.
    #[doc(hidden)]
    pub fn apply_current_env_overlay(&mut self) {
        apply_env_overlay(Arc::make_mut(&mut self.values), std::env::vars());
    }

    /// Return the config keys addressed by current `R2E_` environment vars,
    /// using the same strict mapping as the env overlay.
    #[doc(hidden)]
    #[must_use]
    pub fn current_env_overlay_keys() -> Vec<String> {
        std::env::vars()
            .filter_map(|(key, _)| env_overlay_key(&key))
            .collect()
    }

    /// Resolve `${...}` placeholders in current string values.
    #[doc(hidden)]
    pub fn resolve_placeholders_with(
        &mut self,
        resolver: &dyn SecretResolver,
    ) -> Result<(), ConfigError> {
        resolve_string_values(Arc::make_mut(&mut self.values), resolver)
    }

    /// Create a config from a YAML string (useful for testing).
    #[cfg(feature = "yaml")]
    pub fn from_yaml_str(yaml: &str) -> Result<Self, ConfigError> {
        let mut flat = loader::Flat::default();
        loader::load_yaml_str(yaml, &mut flat)?;
        Ok(R2eConfig {
            values: Arc::new(flat.values),
            paths: Arc::new(flat.paths),
        })
    }

    /// Create an empty config (useful for testing).
    pub fn empty() -> Self {
        R2eConfig {
            values: Arc::new(HashMap::new()),
            paths: Arc::default(),
        }
    }

    /// Set a value programmatically.
    pub fn set(&mut self, key: &str, value: ConfigValue) {
        Arc::make_mut(&mut self.values).insert(key.to_string(), value);
    }

    /// Borrow the raw, unconverted value for a key.
    ///
    /// The lazy-seed path of [`LiveConfigRegistry`]: a live slot created on
    /// first access reads its boot value straight out of the config map, with
    /// no typed conversion and no intermediate materialization.
    pub(crate) fn raw(&self, key: &str) -> Option<&ConfigValue> {
        self.values.get(key)
    }
}

// ── Methods ──────────────────────────────────────────────────────────────

impl R2eConfig {
    /// Get a typed value for the given dot-separated key.
    ///
    /// # Errors
    ///
    /// Returns `ConfigError::NotFound` if the key does not exist, or
    /// `ConfigError::TypeMismatch` if the value cannot be converted.
    pub fn get<V: FromConfigValue>(&self, key: &str) -> Result<V, ConfigError> {
        let value = self
            .values
            .get(key)
            .ok_or_else(|| ConfigError::NotFound(key.to_string()))?;
        V::from_config_value(value, key)
    }

    /// Try to get a typed value, returning `None` if the key is missing.
    ///
    /// Unlike [`get`](Self::get), this does not return an error on missing keys.
    /// Type mismatches still return `None`.
    pub fn try_get<V: FromConfigValue>(&self, key: &str) -> Option<V> {
        self.get(key).ok()
    }

    /// Resolve an **optional** typed value: `Ok(None)` when the key is absent or
    /// explicitly `null`, `Ok(Some(v))` when present, `Err` on a type mismatch.
    ///
    /// This is the primitive behind `#[config("key")] x: Option<T>`. Unlike
    /// [`try_get`](Self::try_get) — which is fail-open and swallows a type
    /// mismatch into `None` — `get_opt` reports a mistyped value as an error so
    /// the caller can fail loudly. Absence is the only condition that maps to
    /// `None`.
    pub fn get_opt<V: FromConfigValue>(&self, key: &str) -> Result<Option<V>, ConfigError> {
        match self.values.get(key) {
            None | Some(ConfigValue::Null) => Ok(None),
            Some(value) => V::from_config_value(value, key).map(Some),
        }
    }

    /// Get a typed value, returning a default if the key is missing.
    pub fn get_or<V: FromConfigValue>(&self, key: &str, default: V) -> V {
        self.get(key).unwrap_or(default)
    }

    /// Check whether a key exists in the config.
    pub fn contains_key(&self, key: &str) -> bool {
        self.values.contains_key(key)
    }

    /// Returns `true` if `key` exists and holds a [`ConfigValue::Secret`] (or a
    /// container holding at least one secret value).
    #[must_use]
    pub fn is_secret(&self, key: &str) -> bool {
        self.values.get(key).is_some_and(ConfigValue::is_secret)
    }

    /// Check whether any key lives under the given prefix.
    ///
    /// Returns `true` when a key equal to `prefix` holds a non-null value or
    /// any key starts with `"{prefix}."`. This is how section presence is
    /// detected: a section is "present" when it contributes at least one
    /// key, whether from YAML or from the `R2E_` env overlay. An empty YAML
    /// section (`tls:` with no content, flattened to a `Null` at the exact
    /// key) counts as absent.
    pub fn has_prefix(&self, prefix: &str) -> bool {
        match self.values.get(prefix) {
            Some(ConfigValue::Null) | None => {}
            // An empty YAML table (`tls: {}`) contributes no key either.
            Some(ConfigValue::Map(map)) if map.is_empty() => {}
            Some(_) => return true,
        }
        let dotted = format!("{prefix}.");
        self.values.keys().any(|k| k.starts_with(&dotted))
    }

    /// List the distinct immediate child segments under a prefix, sorted.
    ///
    /// For keys `upstreams.npm.url` and `upstreams.docker.url` with prefix
    /// `"upstreams"`, returns `["docker", "npm"]`. Keys equal to the prefix
    /// itself are ignored. This is the enumeration primitive for map-shaped
    /// config sections.
    pub fn sub_keys(&self, prefix: &str) -> Vec<String> {
        let dotted = format!("{prefix}.");
        let mut segments: Vec<String> = self
            .values
            .keys()
            .filter_map(|k| k.strip_prefix(&dotted))
            .map(|rest| match rest.find('.') {
                Some(i) => rest[..i].to_string(),
                None => rest.to_string(),
            })
            .collect();
        segments.sort();
        segments.dedup();
        segments
    }

    /// Rebuild the subtree under `prefix` (the whole config for `None`) as a
    /// nested [`ConfigValue`] — `Map`s, `List`s and leaves — from the flat
    /// keys. Third dynamic-shape primitive next to
    /// [`has_prefix`](Self::has_prefix) and [`sub_keys`](Self::sub_keys); the
    /// building block of [`SerdeConfig`].
    ///
    /// **Flat keys are the source of truth.** A YAML sequence is stored both
    /// as a `List` under its parent key and element by element (`key.0`,
    /// `key.1`, …); the `R2E_` env overlay and `override_config_value` only
    /// write flat keys. The tree therefore always merges indexed keys over
    /// the parent list:
    ///
    /// - a node without dotted children yields its leaf value (`None` if
    ///   absent; `Some(Null)` for an empty YAML key such as `tls:`);
    /// - a node with children yields a `Map`, unless it is a list: the exact
    ///   key holds a `List` (YAML sequence — the list seeds length and element
    ///   values, then `key.N[.rest]` entries override element by element), or
    ///   every child segment is a decimal index forming `0..n` (env-only
    ///   list). An empty YAML list (`[]`) stays `List([])`;
    /// - a scalar at the exact key **and** children under it
    ///   (`R2E_A=1` next to `a.b`): the children win and the scalar is
    ///   dropped — the same reading as `has_prefix`.
    ///
    /// **A subtree loaded from YAML comes back as written.** An empty table
    /// (`limits: {}`) is an empty `Map`; a mapping key keeps its dots
    /// (`gpt-4.1` is one key, not `gpt-4` → `1`) and a digit-only mapping key
    /// (`"0"`) stays a key instead of turning its parent into a list. A key
    /// written afterwards by an override (`R2eConfig::set`, a provider,
    /// `override_config_value`) is only known by its dotted form: it replaces
    /// the YAML key of the same name, or lands under the longest YAML map key
    /// it starts with (`models.gpt-4.1.timeout` goes under `gpt-4.1`).
    ///
    /// Returns `None` when nothing lives at or under the prefix.
    pub fn tree(&self, prefix: Option<&str>) -> Option<ConfigValue> {
        tree::build(&self.values, &self.paths, prefix)
    }

    /// Fingerprint of the **entire** config — every key and value,
    /// order-independent.
    ///
    /// Folded into the dev-reload graph fingerprint so that any config edit
    /// invalidates the cached state: without it, an edit no bean declares in
    /// `config_keys()` would hit the full-reuse fast path and serve a stale
    /// `R2eConfig` instance out of the cached bean graph.
    pub fn full_fingerprint(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut keys: Vec<&str> = self.values.keys().map(String::as_str).collect();
        keys.sort_unstable();
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        for key in keys {
            key.hash(&mut hasher);
            self.values[key].hash(&mut hasher);
        }
        hasher.finish()
    }

    /// Fingerprint of every key under a dotted `prefix` — the section
    /// counterpart of [`config_fingerprint`](Self::config_fingerprint).
    ///
    /// A `#[config_section(prefix = "db")]` field copies a whole subtree out of
    /// the config, so the declaring bean must be rebuilt when *any* key under
    /// that subtree moves. Exact-key hashing cannot express that: the section's
    /// field set lives in the typed struct, not in the attribute. This hashes
    /// the prefix itself, then every key equal to `prefix` or starting with
    /// `"{prefix}."` together with its value, keys sorted — same shape and same
    /// hasher as [`full_fingerprint`](Self::full_fingerprint), so adding or
    /// removing a key inside the section moves the digest just like editing one
    /// does.
    pub fn prefix_fingerprint(&self, prefix: &str) -> u64 {
        use std::hash::{Hash, Hasher};
        let dotted = format!("{prefix}.");
        let mut keys: Vec<&str> = self
            .values
            .keys()
            .map(String::as_str)
            .filter(|key| *key == prefix || key.starts_with(&dotted))
            .collect();
        keys.sort_unstable();
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        prefix.hash(&mut hasher);
        for key in keys {
            key.hash(&mut hasher);
            self.values[key].hash(&mut hasher);
        }
        hasher.finish()
    }

    /// Compute a fingerprint (hash) over a set of config keys.
    ///
    /// Returns a `u64` hash of the values at the given keys. Used by the
    /// dev-reload bean cache to detect config changes.
    pub fn config_fingerprint(&self, keys: &[&str]) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        for &key in keys {
            key.hash(&mut hasher);
            match self.values.get(key) {
                Some(v) => {
                    1u8.hash(&mut hasher);
                    v.hash(&mut hasher);
                }
                None => {
                    0u8.hash(&mut hasher);
                }
            }
        }
        hasher.finish()
    }
}

// ── PluginConfig trait ───────────────────────────────────────────────────

/// The typed-configuration surface of a [`Plugin`](crate::Plugin).
///
/// A plugin names a `Config` type (its [`Plugin::Config`](crate::Plugin::Config))
/// plus a section prefix
/// ([`Plugin::CONFIG_PREFIX`](crate::Plugin::CONFIG_PREFIX)). At `build` time
/// — inside `build_state()`, as a graph node, when [`R2eConfig`] is guaranteed
/// loaded — the framework loads and validates that section and hands the plugin
/// an `Option<Config>` (see the loading rules on
/// [`Plugin::build`](crate::Plugin::build)).
///
/// This trait is implemented for two shapes, mirroring [`LoadableConfig`]:
///
/// - `()` — the "no config" case. `type Config = ();` (the default surface);
///   loading always yields nothing and validation always passes.
/// - any `T: ConfigProperties` — the section is read via
///   [`ConfigProperties::from_config`] and validated via
///   [`validate_section`](crate::config::validate_section), so a plugin section
///   produces exactly the same missing-key / type-mismatch boot errors a
///   controller's `#[config(section)]` does.
///
/// Because the `ConfigProperties` impl is blanket, plugin authors never write a
/// `PluginConfig` impl by hand: a `#[derive(ConfigProperties)]` struct is a
/// valid `type Config` out of the box.
pub trait PluginConfig: Send + Sized + 'static {
    /// Construct the config from the loaded [`R2eConfig`] at the given prefix.
    fn plugin_load(config: &R2eConfig, prefix: &str) -> Result<Self, ConfigError>;

    /// Validate the section at `prefix` — the same missing-key / type-mismatch
    /// walk controllers use. An empty vec means the section is valid.
    fn plugin_validate(config: &R2eConfig, prefix: &str) -> Vec<MissingKeyError>;
}

impl PluginConfig for () {
    fn plugin_load(_config: &R2eConfig, _prefix: &str) -> Result<(), ConfigError> {
        Ok(())
    }

    fn plugin_validate(_config: &R2eConfig, _prefix: &str) -> Vec<MissingKeyError> {
        Vec::new()
    }
}

impl<T: ConfigProperties + Send + 'static> PluginConfig for T {
    fn plugin_load(config: &R2eConfig, prefix: &str) -> Result<T, ConfigError> {
        T::from_config(config, Some(prefix))
    }

    fn plugin_validate(config: &R2eConfig, prefix: &str) -> Vec<MissingKeyError> {
        validate_section::<T>(config, Some(prefix))
    }
}

/// Resolve `${...}` placeholders in every string value. Missing variables
/// are gathered over the whole config so one error names them all.
fn resolve_string_values(
    values: &mut HashMap<String, ConfigValue>,
    resolver: &dyn SecretResolver,
) -> Result<(), ConfigError> {
    let mut missing = secrets::Missing::default();
    for value in values.values_mut() {
        resolve_in_value(value, resolver, &mut missing)?;
    }
    missing.into_result()
}

/// Resolve `${...}` placeholders in one value, recursing through containers.
///
/// Values resolved from `file:` references are tainted as [`ConfigValue::Secret`].
fn resolve_in_value(
    value: &mut ConfigValue,
    resolver: &dyn SecretResolver,
    missing: &mut secrets::Missing,
) -> Result<(), ConfigError> {
    match value {
        ConfigValue::String(s) => {
            if s.contains("${") {
                let (rendered, tainted) =
                    secrets::resolve_collecting_tainted(s, resolver, missing)?;
                if tainted {
                    *value = ConfigValue::Secret(SecretString::new(rendered));
                } else {
                    *s = rendered;
                }
            }
        }
        ConfigValue::List(items) => {
            for item in items {
                resolve_in_value(item, resolver, missing)?;
            }
        }
        ConfigValue::Map(entries) => {
            for entry in entries.values_mut() {
                resolve_in_value(entry, resolver, missing)?;
            }
        }
        ConfigValue::Secret(_)
        | ConfigValue::Integer(_)
        | ConfigValue::Float(_)
        | ConfigValue::Bool(_)
        | ConfigValue::Null => {}
    }
    Ok(())
}

/// Raw pre-placeholder YAML values + ambiguous key paths captured during
/// Phase 1 (`load_config`) and consumed during Phase 2 (`try_build_state`).
pub(crate) struct RawLoadedConfig {
    pub(crate) values: HashMap<String, ConfigValue>,
    pub(crate) paths: loader::KeyPaths,
}

impl R2eConfig {
    /// Returns `true` if `self` and `other` share the same copy-on-write value store.
    #[doc(hidden)]
    pub fn shares_backing_store(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.values, &other.values)
    }
}
