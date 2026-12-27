use std::fmt;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use serde::de;

/// Heap buffer whose bytes are zeroed in place when the last `Arc` drops.
struct SecretInner(String);

impl Drop for SecretInner {
    fn drop(&mut self) {
        // SAFETY: `String` owns a valid `Vec<u8>`; overwriting each byte with
        // `0u8` keeps the buffer valid UTF-8 (all NUL bytes) until deallocation,
        // and `write_volatile` + `SeqCst` fence prevents dead-store elimination.
        let bytes = unsafe { self.0.as_bytes_mut() };
        for byte in bytes.iter_mut() {
            unsafe { std::ptr::write_volatile(byte, 0) };
        }
        std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
    }
}

/// Sensitive string value whose contents are redacted from `Debug` output,
/// never exposed through `Display` or `serde::Serialize`, cloned in O(1) via
/// `Arc` (without duplicating secret bytes across heap allocations), and
/// zeroed on drop of the last handle.
///
/// Retrieve the raw value explicitly with [`expose_secret`](Self::expose_secret).
#[derive(Clone)]
pub struct SecretString(Arc<SecretInner>);

impl SecretString {
    /// Wrap a string as a secret value.
    #[must_use]
    pub fn new(value: impl Into<String>) -> Self {
        Self(Arc::new(SecretInner(value.into())))
    }

    /// Explicitly access the raw secret string slice.
    #[must_use]
    pub fn expose_secret(&self) -> &str {
        &self.0.0
    }

    /// Length of the secret in bytes.
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.0.len()
    }

    /// Returns `true` when the secret has zero length.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.0.is_empty()
    }
}

impl fmt::Debug for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretString([REDACTED])")
    }
}

/// Constant-time byte comparison to avoid trivial timing side channels.
impl PartialEq for SecretString {
    fn eq(&self, other: &Self) -> bool {
        let a = self.expose_secret().as_bytes();
        let b = other.expose_secret().as_bytes();
        if a.len() != b.len() {
            return false;
        }
        let mut diff = 0u8;
        for (&x, &y) in a.iter().zip(b.iter()) {
            diff |= x ^ y;
        }
        diff == 0
    }
}

impl Eq for SecretString {}

impl Hash for SecretString {
    fn hash<H: Hasher>(&self, state: &mut H) {
        // Non-reversible digest used by `R2eConfig::full_fingerprint()` and
        // `LiveConfigRegistry::reseed()` to detect changes without exposing bytes.
        self.expose_secret().hash(state);
    }
}

impl From<String> for SecretString {
    fn from(value: String) -> Self {
        Self::new(value)
    }
}

impl From<&str> for SecretString {
    fn from(value: &str) -> Self {
        Self::new(value)
    }
}

impl<'de> de::Deserialize<'de> for SecretString {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: de::Deserializer<'de>,
    {
        struct SecretVisitor;

        impl de::Visitor<'_> for SecretVisitor {
            type Value = SecretString;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a string")
            }

            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(SecretString::new(v))
            }

            fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
                Ok(SecretString::new(v))
            }
        }

        deserializer.deserialize_string(SecretVisitor)
    }
}
