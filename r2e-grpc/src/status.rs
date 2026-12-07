//! Projection of a framework [`Rejection`] onto a [`tonic::Status`].
//!
//! The gRPC wire has no HTTP status; a rejection is mapped **by kind** to the
//! closest gRPC code (the table on [`rejection_to_status`]). This is the
//! gRPC counterpart of `From<Rejection> for HttpError` / `McpError` — a free
//! function rather than a `From` impl because `tonic::Status` is foreign to
//! this crate (orphan rule).
//!
//! Every other projection goes through that one table, so the gRPC code of a
//! failure cannot drift from its HTTP status: an [`HttpError`] is converted to
//! its [`Rejection`] first ([`IntoStatus`]), and a rendered HTTP error
//! response (what a `#[derive(ApiError)]` type produces) is read back as
//! `Rejection::from_status(status, body.error)` ([`response_to_status`]).

use r2e_core::http::response::{IntoHttpResponse, Response};
use r2e_core::http::StatusCode;
use r2e_core::serde_json::Value;
use r2e_core::{HttpError, Rejection, RejectionKind};
use tonic::metadata::MetadataMap;
use tonic::{Code, Status};

/// A value that projects onto a [`tonic::Status`] — the gRPC leg of "one
/// domain error, every port" (`IntoHttpResponse` for HTTP, `Into<McpError>`
/// for MCP).
///
/// `From<HttpError> for tonic::Status` cannot be written in this crate (both
/// types are foreign to it — orphan rule), so this trait carries the
/// conversion instead:
///
/// - [`Status`] — passed through unchanged;
/// - [`Rejection`] — [`rejection_to_status`];
/// - [`HttpError`] — `Rejection::from(err)`, then [`rejection_to_status`]:
///   the code follows the kind table and the message is the one the HTTP
///   body shows (`{"error": msg}`) — never the `source` of a `WithSource`
///   nor the JSON body of a `Custom`.
///
/// A `#[grpc_routes]` method may return `Result<tonic::Response<T>, E>` for
/// any such `E` — or for any `IntoHttpResponse` error, such as a
/// `#[derive(ApiError)]` enum (projected by [`response_to_status`]) — and the
/// generated tonic method maps the error. In a method that returns `Status`,
/// `.map_err(IntoStatus::into_status)?` does the same by hand. Implement it
/// for your own error type when the default projection does not fit (legal:
/// the type is local to your crate).
pub trait IntoStatus {
    /// Project `self` onto a gRPC status.
    fn into_status(self) -> Status;
}

impl IntoStatus for Status {
    fn into_status(self) -> Status {
        self
    }
}

impl IntoStatus for Rejection {
    fn into_status(self) -> Status {
        rejection_to_status(self)
    }
}

impl IntoStatus for HttpError {
    fn into_status(self) -> Status {
        rejection_to_status(Rejection::from(self))
    }
}

/// The largest rendered error body [`response_to_status`] reads.
const ERROR_BODY_LIMIT: usize = 64 * 1024;

/// Project a **rendered** HTTP error response onto a [`Status`] — the path a
/// `#[derive(ApiError)]` type (or any `IntoHttpResponse` error) takes.
///
/// The response is read back as `Rejection::from_status(status, message)` and
/// projected by [`rejection_to_status`], so the code follows the same table
/// as every other projection (409 → `Aborted`, 413 → `ResourceExhausted`,
/// 422 → `InvalidArgument`, …). The message is the `"error"` string of a
/// JSON body (the shape `ApiError` and `HttpError` render), else the status'
/// canonical reason; nothing else in the body is disclosed. The response
/// headers except `content-type` / `content-length` travel as trailing
/// metadata (a `Retry-After`, a `WWW-Authenticate`). Only a body that is
/// already complete and at most 64 KiB is read; any other keeps the
/// canonical reason.
#[must_use]
pub fn response_to_status(response: Response) -> Status {
    let (parts, body) = response.into_parts();
    let message = futures_util::FutureExt::now_or_never(r2e_core::http::body::to_bytes(
        body,
        ERROR_BODY_LIMIT,
    ))
    .and_then(Result::ok)
    .and_then(|bytes| r2e_core::json::from_slice::<Value>(&bytes).ok())
    .and_then(|value| match value.get("error") {
        Some(Value::String(m)) => Some(m.clone()),
        _ => None,
    })
    .unwrap_or_else(|| {
        parts
            .status
            .canonical_reason()
            .unwrap_or("Error")
            .to_owned()
    });
    let mut rejection = Rejection::from_status(parts.status, message);
    let mut headers = parts.headers;
    headers.remove(r2e_core::http::CONTENT_TYPE);
    headers.remove(r2e_core::http::CONTENT_LENGTH);
    if !headers.is_empty() {
        *rejection.headers_mut() = headers;
    }
    rejection_to_status(rejection)
}

/// [`response_to_status`] over any `IntoHttpResponse` error — the projection
/// a `#[derive(ApiError)]` type gets on a `#[grpc_routes]` method, usable by
/// hand as `.map_err(http_error_to_status)?` in a method returning `Status`.
#[must_use]
pub fn http_error_to_status<E: IntoHttpResponse>(error: E) -> Status {
    response_to_status(error.into_http_response())
}

/// The error-type probe of a `#[grpc_routes]` method returning
/// `Result<_, E>`: `StatusProbe::new(err).__r2e_into_status()` resolves by
/// autoref to [`IntoStatus`] when `E` implements it (by-value step) and to
/// [`http_error_to_status`] otherwise (`&StatusProbe` step) — a blanket impl
/// of both would overlap on `HttpError` and could not keep `Status` as the
/// identity (coherence: `tonic::Status` is foreign).
#[doc(hidden)]
pub struct StatusProbe<E>(core::cell::Cell<Option<E>>);

impl<E> StatusProbe<E> {
    #[doc(hidden)]
    pub fn new(error: E) -> Self {
        Self(core::cell::Cell::new(Some(error)))
    }
}

/// Probe step 1 — `E: IntoStatus`.
#[doc(hidden)]
pub trait ViaIntoStatus {
    fn __r2e_into_status(self) -> Status;
}

impl<E: IntoStatus> ViaIntoStatus for StatusProbe<E> {
    fn __r2e_into_status(self) -> Status {
        match self.0.into_inner() {
            Some(error) => error.into_status(),
            None => Status::internal("error already projected"),
        }
    }
}

/// Probe step 2 — `E: IntoHttpResponse` (a `#[derive(ApiError)]` type).
#[doc(hidden)]
pub trait ViaHttpResponse {
    fn __r2e_into_status(self) -> Status;
}

impl<E: IntoHttpResponse> ViaHttpResponse for &StatusProbe<E> {
    fn __r2e_into_status(self) -> Status {
        match self.0.take() {
            Some(error) => http_error_to_status(error),
            None => Status::internal("error already projected"),
        }
    }
}

/// Map a [`Rejection`] onto a [`Status`] **by kind**:
///
/// | kind | `tonic::Code` |
/// |---|---|
/// | `Unauthenticated` | `Unauthenticated` |
/// | `Forbidden` | `PermissionDenied` |
/// | `NotFound` | `NotFound` |
/// | `Conflict` | `Aborted` |
/// | `RateLimited`, `PayloadTooLarge` | `ResourceExhausted` |
/// | `Unavailable` | `Unavailable` |
/// | `Timeout` | `DeadlineExceeded` |
/// | `Internal` | `Internal` |
/// | every request-shape kind (`MissingContentType`, `UnsupportedMediaType`, `BodyRead`, `MalformedBody`, `InvalidBody`, `InvalidPath`, `InvalidQuery`, `InvalidForm`, `InvalidHeader`, `BadRequest`, `Validation`) | `InvalidArgument` |
/// | `Opaque` (and future kinds) | by [`Rejection::status`] via [`code_from_status`] |
///
/// The rejection message becomes the status message (an empty one falls back
/// to `request rejected with status N`); [`Rejection::headers`] travel as
/// trailing metadata, so a `WWW-Authenticate` or `Retry-After` set by a guard
/// reaches the client.
#[must_use]
pub fn rejection_to_status(mut rejection: Rejection) -> Status {
    let code = match rejection.kind {
        RejectionKind::Unauthenticated => Code::Unauthenticated,
        RejectionKind::Forbidden => Code::PermissionDenied,
        RejectionKind::NotFound => Code::NotFound,
        RejectionKind::Conflict => Code::Aborted,
        RejectionKind::RateLimited | RejectionKind::PayloadTooLarge => Code::ResourceExhausted,
        RejectionKind::Unavailable => Code::Unavailable,
        RejectionKind::Timeout => Code::DeadlineExceeded,
        RejectionKind::Internal => Code::Internal,
        RejectionKind::MissingContentType
        | RejectionKind::UnsupportedMediaType
        | RejectionKind::BodyRead
        | RejectionKind::MalformedBody
        | RejectionKind::InvalidBody
        | RejectionKind::InvalidPath
        | RejectionKind::InvalidQuery
        | RejectionKind::InvalidForm
        | RejectionKind::InvalidHeader
        | RejectionKind::BadRequest
        | RejectionKind::Validation => Code::InvalidArgument,
        // `Opaque` carries a foreign response whose status is all we know;
        // `RejectionKind` is #[non_exhaustive], so future kinds degrade the
        // same way instead of breaking this crate.
        _ => code_from_status(rejection.status),
    };
    let headers = rejection.take_headers();
    let message = if rejection.message.is_empty() {
        format!("request rejected with status {}", rejection.status.as_u16())
    } else {
        rejection.message.into_owned()
    };
    if headers.is_empty() {
        Status::new(code, message)
    } else {
        Status::with_metadata(code, message, MetadataMap::from_headers(headers))
    }
}

/// The status-only fallback of [`rejection_to_status`]: the gRPC code an HTTP
/// status maps to when no finer kind is known (401 → `Unauthenticated`,
/// 403 → `PermissionDenied`, 404 → `NotFound`, 409 → `Aborted`,
/// 429 → `ResourceExhausted`, other 4xx → `InvalidArgument`,
/// 503 → `Unavailable`, 504 → `DeadlineExceeded`, anything else → `Internal`).
#[must_use]
pub fn code_from_status(status: StatusCode) -> Code {
    match status {
        StatusCode::UNAUTHORIZED => Code::Unauthenticated,
        StatusCode::FORBIDDEN => Code::PermissionDenied,
        StatusCode::NOT_FOUND => Code::NotFound,
        StatusCode::CONFLICT => Code::Aborted,
        StatusCode::TOO_MANY_REQUESTS => Code::ResourceExhausted,
        StatusCode::SERVICE_UNAVAILABLE => Code::Unavailable,
        StatusCode::GATEWAY_TIMEOUT => Code::DeadlineExceeded,
        s if s.is_client_error() => Code::InvalidArgument,
        _ => Code::Internal,
    }
}
