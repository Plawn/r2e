use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;

use super::secret_string::SecretString;
use super::ConfigError;

/// Deserialize any `T: DeserializeOwned` from a `ConfigValue` via serde.
///
/// This is the runtime helper used by `#[derive(FromConfigValue)]`. Strings
/// are coerced on typed hints exactly like the built-in [`FromConfigValue`]
/// impls (`"8080"` → `u16`, `"yes"` → `bool`, a single scalar → one-element
/// `Vec`), so env overrides and resolved `${VAR}` placeholders bind to
/// non-string fields. `deserialize_any` (untagged / internally tagged enums,
/// `#[serde(flatten)]`, `serde_json::Value`) sees the value as stored.
pub fn deserialize_value<T: serde::de::DeserializeOwned>(
    value: &ConfigValue,
    key: &str,
) -> Result<T, ConfigError> {
    super::de::from_value(value).map_err(|e| ConfigError::Deserialize {
        key: key.to_string(),
        message: e.to_string(),
    })
}

/// A single configuration value that can be converted to various types.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum ConfigValue {
    String(String),
    /// Sensitive string value whose contents are redacted in `Debug` output and
    /// in deserialization error messages.
    Secret(SecretString),
    Integer(i64),
    Float(f64),
    Bool(bool),
    Null,
    List(Vec<ConfigValue>),
    Map(HashMap<String, ConfigValue>),
}

impl ConfigValue {
    /// Returns `true` if this value is a [`Secret`](ConfigValue::Secret), or a
    /// container (`List` / `Map`) that contains at least one secret value.
    #[must_use]
    pub fn is_secret(&self) -> bool {
        match self {
            ConfigValue::Secret(_) => true,
            ConfigValue::List(items) => items.iter().any(ConfigValue::is_secret),
            ConfigValue::Map(map) => map.values().any(ConfigValue::is_secret),
            ConfigValue::String(_)
            | ConfigValue::Integer(_)
            | ConfigValue::Float(_)
            | ConfigValue::Bool(_)
            | ConfigValue::Null => false,
        }
    }

    /// Borrow the underlying string slice for either `String` or `Secret`.
    pub(crate) fn as_str(&self) -> Option<&str> {
        match self {
            ConfigValue::String(s) => Some(s.as_str()),
            ConfigValue::Secret(s) => Some(s.expose_secret()),
            _ => None,
        }
    }
}

impl Hash for ConfigValue {
    fn hash<H: Hasher>(&self, state: &mut H) {
        std::mem::discriminant(self).hash(state);
        match self {
            ConfigValue::String(s) => s.hash(state),
            ConfigValue::Secret(s) => s.hash(state),
            ConfigValue::Integer(i) => i.hash(state),
            ConfigValue::Float(f) => f.to_bits().hash(state),
            ConfigValue::Bool(b) => b.hash(state),
            ConfigValue::Null => {}
            ConfigValue::List(items) => {
                items.len().hash(state);
                for item in items {
                    item.hash(state);
                }
            }
            ConfigValue::Map(map) => {
                // Sort keys for deterministic hashing
                let mut pairs: Vec<_> = map.iter().collect();
                pairs.sort_by_key(|(k, _)| *k);
                pairs.len().hash(state);
                for (k, v) in pairs {
                    k.hash(state);
                    v.hash(state);
                }
            }
        }
    }
}

#[cfg(feature = "yaml")]
impl ConfigValue {
    pub(crate) fn from_yaml(value: &yaml_rust2::Yaml) -> Self {
        match value {
            yaml_rust2::Yaml::Boolean(b) => ConfigValue::Bool(*b),
            yaml_rust2::Yaml::Integer(i) => ConfigValue::Integer(*i),
            yaml_rust2::Yaml::Real(s) => {
                if let Some(f) = value.as_f64() {
                    ConfigValue::Float(f)
                } else {
                    ConfigValue::String(s.clone())
                }
            }
            yaml_rust2::Yaml::String(s) => ConfigValue::String(s.clone()),
            yaml_rust2::Yaml::Null => ConfigValue::Null,
            yaml_rust2::Yaml::Array(seq) => {
                ConfigValue::List(seq.iter().map(ConfigValue::from_yaml).collect())
            }
            yaml_rust2::Yaml::Hash(map) => {
                let mut result = HashMap::new();
                for (k, v) in map {
                    result.insert(super::loader::mapping_key(k), ConfigValue::from_yaml(v));
                }
                ConfigValue::Map(result)
            }
            other => ConfigValue::String(format!("{other:?}")),
        }
    }
}

// ── Ergonomic conversions into ConfigValue ─────────────────────────────────
//
// Let call sites pass plain literals: `override_config_value("app.port", 8080)`.

impl From<&str> for ConfigValue {
    fn from(v: &str) -> Self {
        ConfigValue::String(v.to_string())
    }
}

impl From<String> for ConfigValue {
    fn from(v: String) -> Self {
        ConfigValue::String(v)
    }
}

impl From<SecretString> for ConfigValue {
    fn from(v: SecretString) -> Self {
        ConfigValue::Secret(v)
    }
}

impl From<i64> for ConfigValue {
    fn from(v: i64) -> Self {
        ConfigValue::Integer(v)
    }
}

impl From<i32> for ConfigValue {
    fn from(v: i32) -> Self {
        ConfigValue::Integer(v as i64)
    }
}

impl From<u16> for ConfigValue {
    fn from(v: u16) -> Self {
        ConfigValue::Integer(v as i64)
    }
}

impl From<f64> for ConfigValue {
    fn from(v: f64) -> Self {
        ConfigValue::Float(v)
    }
}

impl From<bool> for ConfigValue {
    fn from(v: bool) -> Self {
        ConfigValue::Bool(v)
    }
}

/// Trait for converting a `ConfigValue` into a concrete type.
#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot be used as a config value type",
    label = "not a valid config value type",
    note = "built-in types: String, i64, f64, bool, Option<T>, Vec<T>. Implement `FromConfigValue` for custom types."
)]
pub trait FromConfigValue: Sized {
    fn from_config_value(value: &ConfigValue, key: &str) -> Result<Self, ConfigError>;
}

impl FromConfigValue for String {
    fn from_config_value(value: &ConfigValue, key: &str) -> Result<Self, ConfigError> {
        match value {
            ConfigValue::String(s) => Ok(s.clone()),
            ConfigValue::Secret(s) => Ok(s.expose_secret().to_string()),
            ConfigValue::Integer(i) => Ok(i.to_string()),
            ConfigValue::Float(f) => Ok(f.to_string()),
            ConfigValue::Bool(b) => Ok(b.to_string()),
            ConfigValue::Null => Err(ConfigError::TypeMismatch {
                key: key.to_string(),
                expected: "String",
            }),
            ConfigValue::List(_) => Err(ConfigError::TypeMismatch {
                key: key.to_string(),
                expected: "String",
            }),
            ConfigValue::Map(_) => Err(ConfigError::TypeMismatch {
                key: key.to_string(),
                expected: "String",
            }),
        }
    }
}

impl FromConfigValue for SecretString {
    fn from_config_value(value: &ConfigValue, key: &str) -> Result<Self, ConfigError> {
        match value {
            ConfigValue::Secret(s) => Ok(s.clone()),
            ConfigValue::String(s) => Ok(SecretString::new(s.clone())),
            ConfigValue::Integer(i) => Ok(SecretString::new(i.to_string())),
            ConfigValue::Float(f) => Ok(SecretString::new(f.to_string())),
            ConfigValue::Bool(b) => Ok(SecretString::new(b.to_string())),
            ConfigValue::Null | ConfigValue::List(_) | ConfigValue::Map(_) => {
                Err(ConfigError::TypeMismatch {
                    key: key.to_string(),
                    expected: "SecretString",
                })
            }
        }
    }
}

impl FromConfigValue for i64 {
    fn from_config_value(value: &ConfigValue, key: &str) -> Result<Self, ConfigError> {
        match value {
            ConfigValue::Integer(i) => Ok(*i),
            v if v.as_str().is_some() => {
                v.as_str()
                    .unwrap()
                    .parse()
                    .map_err(|_| ConfigError::TypeMismatch {
                        key: key.to_string(),
                        expected: "i64",
                    })
            }
            _ => Err(ConfigError::TypeMismatch {
                key: key.to_string(),
                expected: "i64",
            }),
        }
    }
}

impl FromConfigValue for f64 {
    fn from_config_value(value: &ConfigValue, key: &str) -> Result<Self, ConfigError> {
        match value {
            ConfigValue::Float(f) => Ok(*f),
            ConfigValue::Integer(i) => Ok(*i as f64),
            v if v.as_str().is_some() => {
                v.as_str()
                    .unwrap()
                    .parse()
                    .map_err(|_| ConfigError::TypeMismatch {
                        key: key.to_string(),
                        expected: "f64",
                    })
            }
            _ => Err(ConfigError::TypeMismatch {
                key: key.to_string(),
                expected: "f64",
            }),
        }
    }
}

/// Shared string-to-bool coercion used by both [`FromConfigValue`] and the
/// serde [`ValueDeserializer`](super::de).
pub(crate) fn parse_bool_str(s: &str) -> Option<bool> {
    match s.to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" => Some(true),
        "false" | "0" | "no" => Some(false),
        _ => None,
    }
}

impl FromConfigValue for bool {
    fn from_config_value(value: &ConfigValue, key: &str) -> Result<Self, ConfigError> {
        match value {
            ConfigValue::Bool(b) => Ok(*b),
            v if v.as_str().is_some() => {
                parse_bool_str(v.as_str().unwrap()).ok_or_else(|| ConfigError::TypeMismatch {
                    key: key.to_string(),
                    expected: "bool",
                })
            }
            _ => Err(ConfigError::TypeMismatch {
                key: key.to_string(),
                expected: "bool",
            }),
        }
    }
}

impl<T: FromConfigValue> FromConfigValue for Option<T> {
    fn from_config_value(value: &ConfigValue, key: &str) -> Result<Self, ConfigError> {
        match value {
            ConfigValue::Null => Ok(None),
            v => T::from_config_value(v, key).map(Some),
        }
    }
}

impl<T: FromConfigValue> FromConfigValue for Vec<T> {
    fn from_config_value(value: &ConfigValue, key: &str) -> Result<Self, ConfigError> {
        match value {
            ConfigValue::List(items) => items
                .iter()
                .enumerate()
                .map(|(i, v)| T::from_config_value(v, &format!("{key}[{i}]")))
                .collect(),
            // Fallback: single value -> vec of one
            other => Ok(vec![T::from_config_value(other, key)?]),
        }
    }
}

// ── Integer types via i64 with range check ──────────────────────────────

macro_rules! impl_from_config_int {
    ($($ty:ty),+) => {
        $(
            impl FromConfigValue for $ty {
                fn from_config_value(value: &ConfigValue, key: &str) -> Result<Self, ConfigError> {
                    let i = i64::from_config_value(value, key)?;
                    <$ty>::try_from(i).map_err(|_| ConfigError::TypeMismatch {
                        key: key.to_string(),
                        expected: stringify!($ty),
                    })
                }
            }
        )+
    };
}

impl_from_config_int!(u8, u16, u32, i8, i16, i32, usize);

impl FromConfigValue for u64 {
    fn from_config_value(value: &ConfigValue, key: &str) -> Result<Self, ConfigError> {
        match value {
            ConfigValue::Integer(i) => u64::try_from(*i).map_err(|_| ConfigError::TypeMismatch {
                key: key.to_string(),
                expected: "u64",
            }),
            v if v.as_str().is_some() => {
                v.as_str()
                    .unwrap()
                    .parse::<u64>()
                    .map_err(|_| ConfigError::TypeMismatch {
                        key: key.to_string(),
                        expected: "u64",
                    })
            }
            _ => Err(ConfigError::TypeMismatch {
                key: key.to_string(),
                expected: "u64",
            }),
        }
    }
}

impl FromConfigValue for f32 {
    fn from_config_value(value: &ConfigValue, key: &str) -> Result<Self, ConfigError> {
        let f = f64::from_config_value(value, key)?;
        Ok(f as f32)
    }
}

impl FromConfigValue for PathBuf {
    fn from_config_value(value: &ConfigValue, key: &str) -> Result<Self, ConfigError> {
        String::from_config_value(value, key).map(PathBuf::from)
    }
}

impl FromConfigValue for std::time::Duration {
    fn from_config_value(value: &ConfigValue, key: &str) -> Result<Self, ConfigError> {
        match value {
            ConfigValue::Integer(secs) => {
                let secs = u64::try_from(*secs).map_err(|_| ConfigError::TypeMismatch {
                    key: key.to_string(),
                    expected: "Duration (positive integer seconds or string like \"30s\", \"5m\")",
                })?;
                Ok(std::time::Duration::from_secs(secs))
            }
            v if v.as_str().is_some() => parse_duration_string(v.as_str().unwrap()).ok_or_else(
                || ConfigError::TypeMismatch {
                    key: key.to_string(),
                    expected: "Duration (positive integer seconds or string like \"30s\", \"5m\", \"1h\")",
                },
            ),
            _ => Err(ConfigError::TypeMismatch {
                key: key.to_string(),
                expected: "Duration",
            }),
        }
    }
}

fn parse_duration_string(s: &str) -> Option<std::time::Duration> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let (num, suffix) = s
        .find(|c: char| !c.is_ascii_digit())
        .map(|i| (&s[..i], s[i..].trim()))
        .unwrap_or((s, ""));
    let n: u64 = num.parse().ok()?;
    let secs = match suffix {
        "" | "s" | "sec" | "secs" => n,
        "ms" | "millis" => return Some(std::time::Duration::from_millis(n)),
        "m" | "min" | "mins" => n * 60,
        "h" | "hr" | "hrs" | "hour" | "hours" => n * 3600,
        _ => return None,
    };
    Some(std::time::Duration::from_secs(secs))
}

impl<V: FromConfigValue> FromConfigValue for HashMap<String, V> {
    fn from_config_value(value: &ConfigValue, key: &str) -> Result<Self, ConfigError> {
        match value {
            ConfigValue::Map(map) => map
                .iter()
                .map(|(k, v)| {
                    let val = V::from_config_value(v, &format!("{key}.{k}"))?;
                    Ok((k.clone(), val))
                })
                .collect(),
            _ => Err(ConfigError::TypeMismatch {
                key: key.to_string(),
                expected: "HashMap<String, _>",
            }),
        }
    }
}
