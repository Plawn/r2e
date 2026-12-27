//! A serde `Deserializer` over [`ConfigValue`] that coerces strings the way
//! [`FromConfigValue`](super::FromConfigValue) does.
//!
//! Every `R2E_*` override and every resolved `${VAR}` placeholder lands in the
//! config map as a `ConfigValue::String`. Deserializing through
//! `serde_json::Value` would reject `"8080"` for a `u16` field, making env
//! overrides second-class for serde-typed config. Here the **typed hints**
//! coerce:
//!
//! - `deserialize_{i*,u*}` / `deserialize_f*` / `deserialize_bool` on a
//!   `String` parse it (bool: `true`/`1`/`yes`, `false`/`0`/`no`,
//!   case-insensitive);
//! - `deserialize_str` / `deserialize_string` accept an integer, float or bool
//!   and format it;
//! - `deserialize_seq` on a single scalar yields a one-element sequence
//!   (`Vec<T>` from one value, like `FromConfigValue for Vec<T>`);
//! - `deserialize_option` on `Null` yields `None`; struct / map / seq hints on
//!   `Null` read as empty (an empty YAML section `tls:` is an absent one).
//!
//! `deserialize_any` never coerces, so `#[serde(untagged)]` enums, internally
//! tagged enums, `#[serde(flatten)]` and `serde_json::Value` fields see the
//! value as stored. Map keys are strings and are not parsed.

use std::cell::RefCell;
use std::collections::hash_map;
use std::fmt;

use serde::de::value::BorrowedStrDeserializer;
use serde::de::{
    self, DeserializeSeed, EnumAccess, IntoDeserializer, MapAccess, SeqAccess, VariantAccess,
    Visitor,
};

use super::value::ConfigValue;

/// Error produced by [`ValueDeserializer`].
#[derive(Debug)]
pub(crate) struct DeError(String);

impl fmt::Display for DeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for DeError {}

impl de::Error for DeError {
    fn custom<T: fmt::Display>(msg: T) -> Self {
        DeError(msg.to_string())
    }
}

/// Deserialize `T` from a borrowed [`ConfigValue`].
pub(crate) fn from_value<'de, T: de::Deserialize<'de>>(
    value: &'de ConfigValue,
) -> Result<T, DeError> {
    T::deserialize(ValueDeserializer::new(value))
}

/// The values a deserialization skipped: every node handed to
/// `deserialize_ignored_any`, i.e. a key no field of the target type read
/// (serde's derive sends an unknown struct field there).
///
/// Nodes are recorded by address — the tree is borrowed for the whole
/// deserialization, so an address identifies one node — and turned back into
/// key paths by [`paths`](Self::paths). Recording here, inside the one
/// deserializer every config value goes through, is what keeps the coercions
/// of a tracked read identical to those of a normal one.
#[derive(Default)]
pub(crate) struct IgnoredLog(RefCell<Vec<*const ConfigValue>>);

impl IgnoredLog {
    /// The dotted path, relative to `tree`, of every recorded node, sorted.
    /// `tree` must be the value the tracked deserializer was built over.
    pub(crate) fn paths(&self, tree: &ConfigValue) -> Vec<String> {
        fn walk(
            node: &ConfigValue,
            path: &mut Vec<String>,
            ignored: &[*const ConfigValue],
            out: &mut Vec<String>,
        ) {
            if ignored.contains(&std::ptr::from_ref(node)) {
                out.push(path.join("."));
                return;
            }
            match node {
                ConfigValue::Map(map) => {
                    for (key, value) in map {
                        path.push(key.clone());
                        walk(value, path, ignored, out);
                        path.pop();
                    }
                }
                ConfigValue::List(items) => {
                    for (index, value) in items.iter().enumerate() {
                        path.push(index.to_string());
                        walk(value, path, ignored, out);
                        path.pop();
                    }
                }
                _ => {}
            }
        }

        let ignored = self.0.borrow();
        let mut out = Vec::new();
        if !ignored.is_empty() {
            walk(tree, &mut Vec::new(), &ignored, &mut out);
            out.sort();
        }
        out
    }
}

/// Serde deserializer over a borrowed [`ConfigValue`].
#[derive(Clone, Copy)]
pub(crate) struct ValueDeserializer<'de> {
    value: &'de ConfigValue,
    /// Where skipped values are recorded, when the caller asked for them.
    ignored: Option<&'de IgnoredLog>,
}

impl<'de> ValueDeserializer<'de> {
    pub(crate) fn new(value: &'de ConfigValue) -> Self {
        Self {
            value,
            ignored: None,
        }
    }

    /// Like [`new`](Self::new), recording every skipped value into `ignored`.
    pub(crate) fn tracking(value: &'de ConfigValue, ignored: &'de IgnoredLog) -> Self {
        Self {
            value,
            ignored: Some(ignored),
        }
    }

    /// The deserializer of a value nested in this one: same log.
    fn child(self, value: &'de ConfigValue) -> Self {
        Self { value, ..self }
    }
}

use super::value::parse_bool_str as parse_bool;

macro_rules! coerce_signed {
    ($($method:ident),+) => {
        $(
            fn $method<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DeError> {
                match self.value {
                    ConfigValue::String(s) => match s.parse::<i64>() {
                        Ok(i) => visitor.visit_i64(i),
                        Err(_) => self.deserialize_any(visitor),
                    },
                    ConfigValue::Secret(s) => match s.expose_secret().parse::<i64>() {
                        Ok(i) => visitor.visit_i64(i),
                        Err(_) => Err(de::Error::custom(
                            "invalid secret value: expected signed integer",
                        )),
                    },
                    _ => self.deserialize_any(visitor),
                }
            }
        )+
    };
}

macro_rules! coerce_unsigned {
    ($($method:ident),+) => {
        $(
            fn $method<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DeError> {
                match self.value {
                    ConfigValue::String(s) => {
                        if let Ok(i) = s.parse::<i64>() {
                            visitor.visit_i64(i)
                        } else if let Ok(u) = s.parse::<u64>() {
                            visitor.visit_u64(u)
                        } else {
                            self.deserialize_any(visitor)
                        }
                    }
                    ConfigValue::Secret(s) => {
                        let raw = s.expose_secret();
                        if let Ok(i) = raw.parse::<i64>() {
                            visitor.visit_i64(i)
                        } else if let Ok(u) = raw.parse::<u64>() {
                            visitor.visit_u64(u)
                        } else {
                            Err(de::Error::custom(
                                "invalid secret value: expected unsigned integer",
                            ))
                        }
                    }
                    _ => self.deserialize_any(visitor),
                }
            }
        )+
    };
}

macro_rules! coerce_float {
    ($($method:ident),+) => {
        $(
            fn $method<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DeError> {
                match self.value {
                    ConfigValue::String(s) => match s.parse::<f64>() {
                        Ok(f) => visitor.visit_f64(f),
                        Err(_) => self.deserialize_any(visitor),
                    },
                    ConfigValue::Secret(s) => match s.expose_secret().parse::<f64>() {
                        Ok(f) => visitor.visit_f64(f),
                        Err(_) => Err(de::Error::custom(
                            "invalid secret value: expected floating-point number",
                        )),
                    },
                    _ => self.deserialize_any(visitor),
                }
            }
        )+
    };
}

impl<'de> de::Deserializer<'de> for ValueDeserializer<'de> {
    type Error = DeError;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DeError> {
        match self.value {
            ConfigValue::String(s) => visitor.visit_borrowed_str(s),
            ConfigValue::Secret(s) => visitor.visit_borrowed_str(s.expose_secret()),
            ConfigValue::Integer(i) => visitor.visit_i64(*i),
            ConfigValue::Float(f) => visitor.visit_f64(*f),
            ConfigValue::Bool(b) => visitor.visit_bool(*b),
            ConfigValue::Null => visitor.visit_unit(),
            ConfigValue::List(items) => visit_seq(items, self.ignored, visitor),
            ConfigValue::Map(map) => visit_map(map.iter(), self.ignored, visitor),
        }
    }

    coerce_signed!(
        deserialize_i8,
        deserialize_i16,
        deserialize_i32,
        deserialize_i64
    );
    coerce_unsigned!(
        deserialize_u8,
        deserialize_u16,
        deserialize_u32,
        deserialize_u64
    );
    coerce_float!(deserialize_f32, deserialize_f64);

    fn deserialize_bool<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DeError> {
        match self.value {
            ConfigValue::String(s) => match parse_bool(s) {
                Some(b) => visitor.visit_bool(b),
                None => self.deserialize_any(visitor),
            },
            ConfigValue::Secret(s) => match parse_bool(s.expose_secret()) {
                Some(b) => visitor.visit_bool(b),
                None => Err(de::Error::custom("invalid secret value: expected bool")),
            },
            _ => self.deserialize_any(visitor),
        }
    }

    fn deserialize_str<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DeError> {
        match self.value {
            ConfigValue::Integer(i) => visitor.visit_string(i.to_string()),
            ConfigValue::Float(f) => visitor.visit_string(f.to_string()),
            ConfigValue::Bool(b) => visitor.visit_string(b.to_string()),
            _ => self.deserialize_any(visitor),
        }
    }

    fn deserialize_string<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DeError> {
        self.deserialize_str(visitor)
    }

    fn deserialize_char<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DeError> {
        if let ConfigValue::Secret(s) = self.value {
            let mut chars = s.expose_secret().chars();
            return match (chars.next(), chars.next()) {
                (Some(c), None) => visitor.visit_char(c),
                _ => Err(de::Error::custom(
                    "invalid secret value: expected a single character",
                )),
            };
        }
        self.deserialize_str(visitor)
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DeError> {
        match self.value {
            ConfigValue::Null => visitor.visit_none(),
            _ => visitor.visit_some(self),
        }
    }

    fn deserialize_unit<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DeError> {
        self.deserialize_any(visitor)
    }

    fn deserialize_unit_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, DeError> {
        self.deserialize_unit(visitor)
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, DeError> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_seq<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DeError> {
        match self.value {
            ConfigValue::List(items) => visit_seq(items, self.ignored, visitor),
            ConfigValue::Null => visit_seq(&[], self.ignored, visitor),
            ConfigValue::Map(_) => self.deserialize_any(visitor),
            scalar => visit_seq(std::slice::from_ref(scalar), self.ignored, visitor),
        }
    }

    fn deserialize_tuple<V: Visitor<'de>>(
        self,
        _len: usize,
        visitor: V,
    ) -> Result<V::Value, DeError> {
        self.deserialize_seq(visitor)
    }

    fn deserialize_tuple_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _len: usize,
        visitor: V,
    ) -> Result<V::Value, DeError> {
        self.deserialize_seq(visitor)
    }

    fn deserialize_map<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DeError> {
        match self.value {
            ConfigValue::Null => visit_map(Default::default(), self.ignored, visitor),
            _ => self.deserialize_any(visitor),
        }
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, DeError> {
        self.deserialize_map(visitor)
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, DeError> {
        match self.value {
            ConfigValue::String(s) => visitor.visit_enum(BorrowedStrDeserializer::new(s)),
            ConfigValue::Secret(s) => visitor
                .visit_enum(BorrowedStrDeserializer::new(s.expose_secret()))
                .map_err(|_: DeError| {
                    de::Error::custom("invalid secret value: unknown enum variant")
                }),
            ConfigValue::Map(map) if map.len() == 1 => {
                let (variant, value) = map.iter().next().expect("len == 1");
                visitor.visit_enum(EnumDeserializer {
                    variant,
                    value: self.child(value),
                })
            }
            other => Err(de::Error::invalid_type(unexpected(other), &visitor)),
        }
    }

    fn deserialize_identifier<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DeError> {
        self.deserialize_str(visitor)
    }

    fn deserialize_bytes<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DeError> {
        self.deserialize_any(visitor)
    }

    fn deserialize_byte_buf<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DeError> {
        self.deserialize_any(visitor)
    }

    fn deserialize_ignored_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DeError> {
        if let Some(ignored) = self.ignored {
            ignored.0.borrow_mut().push(std::ptr::from_ref(self.value));
        }
        visitor.visit_unit()
    }
}

fn unexpected(value: &ConfigValue) -> de::Unexpected<'_> {
    match value {
        ConfigValue::String(s) => de::Unexpected::Str(s),
        ConfigValue::Secret(_) => de::Unexpected::Other("redacted secret"),
        ConfigValue::Integer(i) => de::Unexpected::Signed(*i),
        ConfigValue::Float(f) => de::Unexpected::Float(*f),
        ConfigValue::Bool(b) => de::Unexpected::Bool(*b),
        ConfigValue::Null => de::Unexpected::Unit,
        ConfigValue::List(_) => de::Unexpected::Seq,
        ConfigValue::Map(_) => de::Unexpected::Map,
    }
}

fn visit_seq<'de, V: Visitor<'de>>(
    items: &'de [ConfigValue],
    ignored: Option<&'de IgnoredLog>,
    visitor: V,
) -> Result<V::Value, DeError> {
    let mut seq = SeqDeserializer {
        iter: items.iter(),
        consumed: 0,
        ignored,
    };
    let value = visitor.visit_seq(&mut seq)?;
    let remaining = seq.iter.len();
    if remaining == 0 {
        Ok(value)
    } else {
        Err(de::Error::invalid_length(
            seq.consumed + remaining,
            &"fewer elements in sequence",
        ))
    }
}

fn visit_map<'de, V: Visitor<'de>>(
    iter: hash_map::Iter<'de, String, ConfigValue>,
    ignored: Option<&'de IgnoredLog>,
    visitor: V,
) -> Result<V::Value, DeError> {
    visitor.visit_map(MapDeserializer {
        iter,
        value: None,
        ignored,
    })
}

struct SeqDeserializer<'de> {
    iter: std::slice::Iter<'de, ConfigValue>,
    consumed: usize,
    ignored: Option<&'de IgnoredLog>,
}

impl<'de> SeqAccess<'de> for SeqDeserializer<'de> {
    type Error = DeError;

    fn next_element_seed<T: DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> Result<Option<T::Value>, DeError> {
        match self.iter.next() {
            Some(value) => {
                self.consumed += 1;
                seed.deserialize(ValueDeserializer {
                    value,
                    ignored: self.ignored,
                })
                .map(Some)
            }
            None => Ok(None),
        }
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.iter.len())
    }
}

struct MapDeserializer<'de> {
    iter: hash_map::Iter<'de, String, ConfigValue>,
    value: Option<&'de ConfigValue>,
    ignored: Option<&'de IgnoredLog>,
}

impl<'de> MapAccess<'de> for MapDeserializer<'de> {
    type Error = DeError;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, DeError> {
        match self.iter.next() {
            Some((key, value)) => {
                self.value = Some(value);
                seed.deserialize(BorrowedStrDeserializer::new(key))
                    .map(Some)
            }
            None => Ok(None),
        }
    }

    fn next_value_seed<T: DeserializeSeed<'de>>(&mut self, seed: T) -> Result<T::Value, DeError> {
        let value = self
            .value
            .take()
            .ok_or_else(|| <DeError as de::Error>::custom("value requested before key"))?;
        seed.deserialize(ValueDeserializer {
            value,
            ignored: self.ignored,
        })
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.iter.len())
    }
}

/// Externally tagged enum: `{ variant: value }`.
struct EnumDeserializer<'de> {
    variant: &'de str,
    value: ValueDeserializer<'de>,
}

impl<'de> EnumAccess<'de> for EnumDeserializer<'de> {
    type Error = DeError;
    type Variant = VariantDeserializer<'de>;

    fn variant_seed<V: DeserializeSeed<'de>>(
        self,
        seed: V,
    ) -> Result<(V::Value, Self::Variant), DeError> {
        let variant = seed.deserialize(self.variant.into_deserializer())?;
        Ok((variant, VariantDeserializer(self.value)))
    }
}

struct VariantDeserializer<'de>(ValueDeserializer<'de>);

impl<'de> VariantAccess<'de> for VariantDeserializer<'de> {
    type Error = DeError;

    fn unit_variant(self) -> Result<(), DeError> {
        match self.0.value {
            ConfigValue::Null => Ok(()),
            other => Err(de::Error::invalid_type(unexpected(other), &"unit variant")),
        }
    }

    fn newtype_variant_seed<T: DeserializeSeed<'de>>(self, seed: T) -> Result<T::Value, DeError> {
        seed.deserialize(self.0)
    }

    fn tuple_variant<V: Visitor<'de>>(self, _len: usize, visitor: V) -> Result<V::Value, DeError> {
        de::Deserializer::deserialize_seq(self.0, visitor)
    }

    fn struct_variant<V: Visitor<'de>>(
        self,
        _fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, DeError> {
        de::Deserializer::deserialize_map(self.0, visitor)
    }
}
