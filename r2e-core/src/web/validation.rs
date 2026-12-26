use crate::error::Rejection;

// ── Error types (defined in L1 `error::validation`, re-exported here) ──────

pub use crate::error::validation::{FieldError, ValidationErrorResponse};

// ── Autoref specialization for automatic validation ────────

/// Wrapper used by the autoref specialization trick in generated code.
///
/// The generated handler code calls:
/// ```ignore
/// (&__AutoValidator(&value)).__maybe_validate()
/// ```
///
/// Method resolution picks:
/// - `__DoValidate` (direct match) when `T: garde::Validate<Context = ()>` → runs validation
/// - `__SkipValidate` (autoref fallback) when `T` doesn't impl Validate → no-op
pub struct __AutoValidator<'a, T>(pub &'a T);

/// Matched when `T: garde::Validate<Context = ()>` (direct, higher priority).
///
/// The generated handler projects the rejection through the route's error
/// envelope.
pub trait __DoValidate {
    fn __maybe_validate(&self) -> Result<(), Rejection>;
}

#[cfg(feature = "validation")]
impl<T: garde::Validate> __DoValidate for __AutoValidator<'_, T>
where
    T::Context: Default,
{
    fn __maybe_validate(&self) -> Result<(), Rejection> {
        self.0.validate().map_err(|report| Rejection::from(&report))
    }
}

/// Fallback via autoref (lower priority) — no-op for types without Validate.
pub trait __SkipValidate {
    fn __maybe_validate(&self) -> Result<(), Rejection>;
}

impl<T> __SkipValidate for &__AutoValidator<'_, T> {
    fn __maybe_validate(&self) -> Result<(), Rejection> {
        Ok(())
    }
}

// Re-export garde::Validate for convenience.
#[cfg(feature = "validation")]
pub use garde::Validate;
