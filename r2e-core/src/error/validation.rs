use serde::{Deserialize, Serialize};

use super::{Rejection, RejectionKind};

/// A field-level validation error.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FieldError {
    pub field: String,
    pub message: String,
    pub code: String,
}

/// Container for validation errors, the `response` of `HttpError::Validation`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ValidationErrorResponse {
    pub errors: Vec<FieldError>,
}

#[cfg(feature = "validation")]
impl ValidationErrorResponse {
    /// Flatten a `garde` report into field errors (`code` is always
    /// `"validation"`; an empty path renders as `value`).
    #[must_use]
    pub fn from_report(report: &garde::Report) -> Self {
        let iter = report.iter();
        let mut errors: Vec<FieldError> = Vec::with_capacity(iter.size_hint().0);
        for (path, error) in iter {
            let rendered = path.to_string();
            let field = if rendered.is_empty() {
                String::from("value")
            } else {
                rendered
            };
            errors.push(FieldError {
                field,
                message: error.message().to_owned(),
                code: "validation".to_string(),
            });
        }
        Self { errors }
    }
}

impl From<ValidationErrorResponse> for Rejection {
    fn from(v: ValidationErrorResponse) -> Self {
        let details = serde_json::to_value(&v.errors).unwrap_or(serde_json::Value::Null);
        Self::new(RejectionKind::Validation, "Validation failed").with_details(details)
    }
}

#[cfg(feature = "validation")]
impl From<&garde::Report> for Rejection {
    fn from(report: &garde::Report) -> Self {
        ValidationErrorResponse::from_report(report).into()
    }
}

#[cfg(feature = "validation")]
impl From<garde::Report> for Rejection {
    fn from(report: garde::Report) -> Self {
        Self::from(&report)
    }
}
