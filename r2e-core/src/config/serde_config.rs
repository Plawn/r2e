//! [`SerdeConfig<T>`]: load any `serde::Deserialize` type as a typed config
//! section, without `#[derive(ConfigProperties)]`.

use std::ops::Deref;

use serde::de::DeserializeOwned;

use super::de::{IgnoredLog, ValueDeserializer};
use super::typed::ConfigProperties;
use super::value::ConfigValue;
use super::{ConfigError, R2eConfig};
use crate::type_list::{TCons, TNil};

/// A typed config section backed by **serde** instead of
/// `#[derive(ConfigProperties)]`.
///
/// Wrap any `T: DeserializeOwned + Clone` — typically a settings struct that
/// lives in a framework-free crate — and it becomes a full
/// [`ConfigProperties`] type: `load_config::<SerdeConfig<T>>()`,
/// `provide_config`, a plugin's `type Config`, a `#[config(section)]` field.
/// `T` itself is registered as a bean next to the wrapper, so beans and
/// controllers `#[inject] cfg: T` directly.
///
/// The section is rebuilt with [`R2eConfig::tree`] (flat keys are the source
/// of truth, so `R2E_*` overrides and `override_config_value` on indexed keys
/// such as `engines.0.key` are visible) and deserialized with serde, so every
/// serde attribute works (`untagged`, `default = "fn"`, `rename_all`, enums in
/// `Vec<struct>`, …). An absent section deserializes from an empty map.
///
/// Strings are coerced on typed fields with the same rules as
/// [`FromConfigValue`](super::FromConfigValue) — `R2E_APP_PORT=8080` binds to
/// a `u16`, `"yes"` to a `bool` — because every env override and resolved
/// `${VAR}` is stored as a string. Coercion does not apply below
/// `deserialize_any` (untagged / internally tagged enums, `#[serde(flatten)]`):
/// serde buffers those values as stored.
///
/// ```ignore
/// #[derive(serde::Deserialize, Clone, Debug)]
/// pub struct AppConfig {
///     pub name: String,
///     #[serde(default)]
///     pub engines: Vec<EngineConfig>,
/// }
///
/// AppBuilder::new()
///     .load_config::<SerdeConfig<AppConfig>>()   // provides SerdeConfig<AppConfig> AND AppConfig
///     // …
/// ```
///
/// Errors are reported as [`ConfigError::Deserialize`] whose `key` is the r2e
/// key of the offending value (`app.engines.1.weight`); a `missing field`
/// error carries the parent path as `key` and names the field in `message`.
///
/// Trade-offs compared to the derive: serde stops at the first error, so the
/// boot report lists one problem at a time instead of every missing key; and
/// there is no [`PropertyMeta`](super::PropertyMeta), so introspection
/// (`r2e doctor`, docs listing) cannot enumerate the section's fields.
#[derive(Clone, Debug)]
pub struct SerdeConfig<T>(pub T);

impl<T> SerdeConfig<T> {
    /// Unwrap the deserialized value.
    pub fn into_inner(self) -> T {
        self.0
    }
}

impl<T: DeserializeOwned> SerdeConfig<T> {
    /// The keys present under `prefix` that no field of `T` read: the typos
    /// and leftovers a plain `load_config::<SerdeConfig<T>>()` silently
    /// accepts.
    ///
    /// Deserializes `T` once more from the same tree, through the same
    /// deserializer as [`from_config`](ConfigProperties::from_config) (so the
    /// string coercions are identical), and returns every key serde skipped
    /// as a full r2e key (`memory.retentoin`), sorted. All of them at once: a
    /// skipped key is not an error for serde, so nothing stops at the first.
    /// A skipped subtree is reported once, by its root. What to do with the
    /// list — warn, or refuse to start — is the caller's decision.
    ///
    /// ```ignore
    /// let config = R2eConfig::load()?;
    /// let unread = SerdeConfig::<MemorySettings>::unread_keys(&config, Some("memory"))?;
    /// if !unread.is_empty() {
    ///     return Err(format!("unknown config keys: {}", unread.join(", ")).into());
    /// }
    /// ```
    ///
    /// # What is reported
    ///
    /// Exactly the keys serde hands to `deserialize_ignored_any`, which is
    /// what a derived `Deserialize` does with a field name it does not know.
    /// The list never contains a key `T` consumed, but it can miss some:
    ///
    /// - a struct with a `#[serde(flatten)]` field buffers every key it does
    ///   not name itself to offer it to the flattened fields, and drops the
    ///   leftovers silently: unknown keys **at that level, and inside the
    ///   flattened values,** are not reported (its named fields still are
    ///   checked);
    /// - the content of an internally tagged (`#[serde(tag = "…")]`),
    ///   adjacently tagged or `untagged` enum is buffered the same way:
    ///   unknown keys inside a variant are not reported;
    /// - a `HashMap<String, _>` or `serde_json::Value` field reads every key
    ///   by design.
    ///
    /// # Reading at the root
    ///
    /// With `prefix = None` the tree is the whole config, so every top-level
    /// section `T` does not declare is listed by its name — including the
    /// ones the framework and its plugins read themselves (`server`,
    /// `tracing`, `r2e`, `cors`, `mcp`, `datasource`, …). The list is returned
    /// as is: r2e cannot know which sections belong to plugins installed
    /// later, so filter out the roots your app does not own.
    ///
    /// # Errors
    ///
    /// The [`ConfigError::Deserialize`] that `from_config` would return, when
    /// the section does not deserialize at all.
    pub fn unread_keys(config: &R2eConfig, prefix: Option<&str>) -> Result<Vec<String>, ConfigError> {
        let tree = section_tree(config, prefix);
        let ignored = IgnoredLog::default();
        deserialize_tree::<T>(ValueDeserializer::tracking(&tree, &ignored), prefix)?;
        Ok(ignored
            .paths(&tree)
            .into_iter()
            .map(|path| match prefix {
                Some(prefix) => format!("{prefix}.{path}"),
                None => path,
            })
            .collect())
    }
}

impl<T> Deref for SerdeConfig<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T> ConfigProperties for SerdeConfig<T>
where
    T: DeserializeOwned + Clone + Send + Sync + 'static,
{
    type Children = TCons<T, TNil>;

    fn from_config(config: &R2eConfig, prefix: Option<&str>) -> Result<Self, ConfigError> {
        let tree = section_tree(config, prefix);
        deserialize_tree(ValueDeserializer::new(&tree), prefix).map(SerdeConfig)
    }

    fn register_children(&self, registry: &mut crate::beans::BeanRegistry) {
        registry.provide(self.0.clone());
    }
}

/// The tree a section deserializes from: an absent or `null` section reads as
/// an empty map.
fn section_tree(config: &R2eConfig, prefix: Option<&str>) -> ConfigValue {
    match config.tree(prefix) {
        None | Some(ConfigValue::Null) => ConfigValue::Map(Default::default()),
        Some(tree) => tree,
    }
}

/// Deserialize `T` from a tree rebuilt under `prefix`, naming the offending
/// r2e key on error.
fn deserialize_tree<'de, T: serde::Deserialize<'de>>(
    deserializer: ValueDeserializer<'de>,
    prefix: Option<&str>,
) -> Result<T, ConfigError> {
    serde_path_to_error::deserialize(deserializer).map_err(|err| {
        ConfigError::Deserialize {
            key: error_key(err.path(), prefix),
            message: err.into_inner().to_string(),
        }
    })
}

/// Map a serde path (`engines[1].backends[0].weight`) to the r2e key
/// (`<prefix>.engines.1.backends.0.weight`).
fn error_key(path: &serde_path_to_error::Path, prefix: Option<&str>) -> String {
    use serde_path_to_error::Segment;

    let segments: Vec<String> = prefix
        .map(str::to_string)
        .into_iter()
        .chain(path.iter().filter_map(|segment| match segment {
            Segment::Seq { index } => Some(index.to_string()),
            Segment::Map { key } => Some(key.clone()),
            Segment::Enum { variant } => Some(variant.clone()),
            Segment::Unknown => None,
        }))
        .collect();
    if segments.is_empty() {
        "<root>".to_string()
    } else {
        segments.join(".")
    }
}
