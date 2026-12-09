//! MCP tool errors and their mapping onto the wire.
//!
//! Two failure planes exist in MCP, and the mapping is part of the contract:
//!
//! - **Domain failures** ([`McpError::Tool`]) are *results*: they become
//!   `CallToolResult { is_error: true }` so the calling agent can read the
//!   message and self-correct (retry with different arguments, pick another
//!   tool).
//! - **Protocol failures** (every other variant) become JSON-RPC error
//!   responses (`ErrorData`) — the call itself was invalid or could not be
//!   served.
//!
//! The named variants pick the code for you. [`McpError::Rpc`] is the
//! exception: it carries a finished JSON-RPC error — code, message, `data` —
//! and reaches the client as written, for a server that owns its error
//! codes or relays another server's.

use std::borrow::Cow;
use std::fmt;

use r2e_core::http::response::IntoHttpResponse;
use r2e_core::{HttpError, Rejection, RejectionKind};
use rmcp::model::{CallToolResult, ContentBlock, ErrorCode, ErrorData};

/// Error type returned by MCP tool methods.
///
/// Return `Err(McpError::tool(...))` (or any `Result<_, E: Into<McpError>>`)
/// from a `#[tool]` method; the dispatcher maps it per the table on
/// [the module docs](self). A member declared `-> Result<X, E>` may also use
/// an HTTP error type — a `#[derive(ApiError)]` enum, any `IntoHttpResponse`
/// type — as `E`: it is projected by [`http_error_to_mcp`].
#[derive(Debug, Clone)]
pub enum McpError {
    /// A domain-level tool failure, reported **inside** the tool result
    /// (`is_error: true`) so agents can read it and adapt.
    Tool {
        /// Human/agent-readable failure description.
        message: String,
        /// Optional structured detail, surfaced as `structuredContent`.
        data: Option<serde_json::Value>,
    },
    /// The tool arguments failed schema/deserialization or semantic
    /// validation (JSON-RPC `-32602`).
    InvalidParams(String),
    /// The addressed entity does not exist (JSON-RPC `-32002`,
    /// `RESOURCE_NOT_FOUND`).
    NotFound(String),
    /// Authentication is missing or invalid.
    Unauthorized(String),
    /// The caller is authenticated but not allowed.
    Forbidden(String),
    /// Unexpected server-side failure (JSON-RPC `-32603`).
    Internal(String),
    /// A JSON-RPC error sent as written: its code, message and `data` reach
    /// the client untouched, from a tool, a resource, a prompt or an
    /// extension method alike. Build one with [`McpError::rpc`] or convert
    /// an [`ErrorData`] (`?` works: `From<ErrorData>`).
    ///
    /// From a tool this is a protocol error, not an `is_error` result — the
    /// calling agent does not get to read it and retry; prefer
    /// [`McpError::Tool`] for a failure the agent can act on.
    Rpc(ErrorData),
}

impl McpError {
    /// A domain-level tool failure (see [`McpError::Tool`]).
    pub fn tool(message: impl Into<String>) -> Self {
        McpError::Tool {
            message: message.into(),
            data: None,
        }
    }

    /// A domain-level tool failure with structured detail.
    pub fn tool_with_data(message: impl Into<String>, data: serde_json::Value) -> Self {
        McpError::Tool {
            message: message.into(),
            data: Some(data),
        }
    }

    /// A JSON-RPC error with a code of the caller's choosing (see
    /// [`McpError::Rpc`]).
    pub fn rpc(code: i32, message: impl Into<String>, data: Option<serde_json::Value>) -> Self {
        McpError::Rpc(ErrorData::new(ErrorCode(code), message.into(), data))
    }

    /// Map this error onto the wire: domain failures become an
    /// `is_error` tool result (`Ok`), protocol failures a JSON-RPC error
    /// (`Err`). See the module docs for why the split matters.
    pub fn into_call_result(self) -> Result<CallToolResult, ErrorData> {
        match self {
            McpError::Tool { message, data } => {
                let mut result = CallToolResult::error(vec![ContentBlock::text(message)]);
                result.structured_content = data;
                Ok(result)
            }
            McpError::InvalidParams(msg) => {
                Err(ErrorData::new(ErrorCode::INVALID_PARAMS, msg, None))
            }
            McpError::NotFound(msg) => {
                Err(ErrorData::new(ErrorCode::RESOURCE_NOT_FOUND, msg, None))
            }
            McpError::Unauthorized(msg) => Err(ErrorData::new(
                ErrorCode::INVALID_REQUEST,
                msg,
                Some(serde_json::Value::String("unauthorized".into())),
            )),
            McpError::Forbidden(msg) => Err(ErrorData::new(
                ErrorCode::INVALID_REQUEST,
                msg,
                Some(serde_json::Value::String("forbidden".into())),
            )),
            McpError::Internal(msg) => Err(ErrorData::new(ErrorCode::INTERNAL_ERROR, msg, None)),
            McpError::Rpc(error) => Err(error),
        }
    }

    /// Map this error onto a plain JSON-RPC error — the resource/prompt
    /// paths, where MCP has no in-result error plane: [`McpError::Tool`]
    /// degrades to `INTERNAL_ERROR` (its message preserved, structured data
    /// attached), every other variant maps exactly as
    /// [`into_call_result`](Self::into_call_result) does.
    pub fn into_error_data(self) -> ErrorData {
        match self {
            McpError::Tool { message, data } => {
                ErrorData::new(ErrorCode::INTERNAL_ERROR, message, data)
            }
            other => match other.into_call_result() {
                Err(data) => data,
                // Unreachable: only `Tool` maps to `Ok`, handled above.
                Ok(_) => ErrorData::new(ErrorCode::INTERNAL_ERROR, "tool error", None),
            },
        }
    }
}

impl fmt::Display for McpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            McpError::Tool { message, .. } => write!(f, "tool error: {message}"),
            McpError::InvalidParams(m) => write!(f, "invalid params: {m}"),
            McpError::NotFound(m) => write!(f, "not found: {m}"),
            McpError::Unauthorized(m) => write!(f, "unauthorized: {m}"),
            McpError::Forbidden(m) => write!(f, "forbidden: {m}"),
            McpError::Internal(m) => write!(f, "internal error: {m}"),
            McpError::Rpc(error) => write!(f, "{} (code {})", error.message, error.code.0),
        }
    }
}

impl std::error::Error for McpError {}

/// A finished JSON-RPC error passes through as [`McpError::Rpc`].
impl From<ErrorData> for McpError {
    fn from(error: ErrorData) -> Self {
        McpError::Rpc(error)
    }
}

/// [`HttpError`] maps by status so services shared between HTTP controllers
/// and MCP tools (`Result<_, HttpError>` methods) keep their semantics: 401 →
/// [`McpError::Unauthorized`], 403 → [`Forbidden`](McpError::Forbidden),
/// 404 → [`NotFound`](McpError::NotFound), 400/422 →
/// [`InvalidParams`](McpError::InvalidParams), 5xx →
/// [`Internal`](McpError::Internal), anything else a domain
/// [`Tool`](McpError::Tool) failure.
impl From<HttpError> for McpError {
    fn from(err: HttpError) -> Self {
        fn msg(m: Cow<'static, str>) -> String {
            m.into_owned()
        }
        match err {
            HttpError::NotFound(m) => McpError::NotFound(msg(m)),
            HttpError::Unauthorized(m) => McpError::Unauthorized(msg(m)),
            HttpError::Forbidden(m) => McpError::Forbidden(msg(m)),
            HttpError::BadRequest(m) => McpError::InvalidParams(msg(m)),
            HttpError::Internal(m) => McpError::Internal(msg(m)),
            HttpError::Validation { response, .. } => match serde_json::to_value(&response) {
                Ok(data) => McpError::Tool {
                    message: "validation failed".to_string(),
                    data: Some(data),
                },
                Err(_) => McpError::InvalidParams("validation failed".to_string()),
            },
            HttpError::Custom { status, body } => {
                let message = body
                    .get("error")
                    .and_then(|v| v.as_str())
                    .unwrap_or("request failed")
                    .to_string();
                from_status(status.as_u16(), message)
            }
            HttpError::WithSource {
                status, message, ..
            } => from_status(status.as_u16(), message.into_owned()),
            // `HttpError` is #[non_exhaustive]; future variants degrade to a
            // generic internal error rather than breaking this crate.
            other => McpError::Internal(other.to_string()),
        }
    }
}

/// A framework [`Rejection`] (guard denial, identity failure, …) maps **by
/// kind** — the wire-neutral meaning, not the HTTP status it would have
/// rendered as:
///
/// | kind | `McpError` |
/// |---|---|
/// | `Unauthenticated` | [`Unauthorized`](McpError::Unauthorized) |
/// | `Forbidden` | [`Forbidden`](McpError::Forbidden) |
/// | `NotFound` | [`NotFound`](McpError::NotFound) |
/// | request-shape kinds (`MissingContentType`, `UnsupportedMediaType`, `PayloadTooLarge`, `BodyRead`, `MalformedBody`, `InvalidBody`, `InvalidPath`, `InvalidQuery`, `InvalidForm`, `InvalidHeader`, `BadRequest`, `Validation`) | [`InvalidParams`](McpError::InvalidParams) |
/// | `Internal`, `Unavailable`, `Timeout` | [`Internal`](McpError::Internal) |
/// | `Conflict`, `RateLimited` | domain [`Tool`](McpError::Tool) failure (details as structured data) — the agent can retry |
/// | `Opaque` (and future kinds) | by [`Rejection::status`], as [`HttpError`] does |
///
/// The rejection message becomes the error message; an empty message falls
/// back to `request rejected with status N`.
impl From<Rejection> for McpError {
    fn from(mut rejection: Rejection) -> Self {
        let status = rejection.status.as_u16();
        let details = rejection.take_details();
        let message = if rejection.message.is_empty() {
            format!("request rejected with status {status}")
        } else {
            rejection.message.into_owned()
        };
        match rejection.kind {
            RejectionKind::Unauthenticated => McpError::Unauthorized(message),
            RejectionKind::Forbidden => McpError::Forbidden(message),
            RejectionKind::NotFound => McpError::NotFound(message),
            RejectionKind::MissingContentType
            | RejectionKind::UnsupportedMediaType
            | RejectionKind::PayloadTooLarge
            | RejectionKind::BodyRead
            | RejectionKind::MalformedBody
            | RejectionKind::InvalidBody
            | RejectionKind::InvalidPath
            | RejectionKind::InvalidQuery
            | RejectionKind::InvalidForm
            | RejectionKind::InvalidHeader
            | RejectionKind::BadRequest
            | RejectionKind::Validation => McpError::InvalidParams(message),
            RejectionKind::Internal | RejectionKind::Unavailable | RejectionKind::Timeout => {
                McpError::Internal(message)
            }
            RejectionKind::Conflict | RejectionKind::RateLimited => McpError::Tool {
                message,
                data: details,
            },
            // `Opaque` carries a foreign response whose status is all we
            // know; `RejectionKind` is #[non_exhaustive], so future kinds
            // degrade the same way instead of breaking this crate.
            _ => from_status(status, message),
        }
    }
}

pub(crate) fn from_status(status: u16, message: String) -> McpError {
    match status {
        401 => McpError::Unauthorized(message),
        403 => McpError::Forbidden(message),
        404 => McpError::NotFound(message),
        400 | 422 => McpError::InvalidParams(message),
        500..=599 => McpError::Internal(message),
        _ => McpError::tool(message),
    }
}

/// An HTTP error type (a `#[derive(ApiError)]` enum, any `IntoHttpResponse`)
/// as an [`McpError`]: rendered, read back with
/// [`Rejection::from_rendered`] and mapped by `From<Rejection>` — the
/// projection a member declared `-> Result<X, E>` applies when `E` has no
/// `Into<McpError>`. For a dynamic member or a method returning `McpError`:
/// `.map_err(http_error_to_mcp)?`.
#[must_use]
pub fn http_error_to_mcp<E: IntoHttpResponse>(error: E) -> McpError {
    McpError::from(Rejection::from_rendered(error.into_http_response()))
}

/// Error probe of a member returning `Result<_, E>`: autoref picks
/// `Into<McpError>` when `E` has it, else [`http_error_to_mcp`] (a blanket
/// `From<E: IntoHttpResponse>` would overlap the existing impls).
#[doc(hidden)]
pub struct McpErrorProbe<E>(core::cell::Cell<Option<E>>);

impl<E> McpErrorProbe<E> {
    #[doc(hidden)]
    pub fn new(error: E) -> Self {
        Self(core::cell::Cell::new(Some(error)))
    }
}

/// Probe step 1 — `E: Into<McpError>`.
#[doc(hidden)]
pub trait ViaIntoMcpError {
    fn __r2e_into_mcp_error(self) -> McpError;
}

impl<E: Into<McpError>> ViaIntoMcpError for McpErrorProbe<E> {
    fn __r2e_into_mcp_error(self) -> McpError {
        match self.0.into_inner() {
            Some(error) => error.into(),
            None => McpError::Internal("error already projected".to_owned()),
        }
    }
}

/// Probe step 2 — `E: IntoHttpResponse` (a `#[derive(ApiError)]` type).
#[doc(hidden)]
pub trait ViaHttpResponse {
    fn __r2e_into_mcp_error(self) -> McpError;
}

impl<E: IntoHttpResponse> ViaHttpResponse for &McpErrorProbe<E> {
    fn __r2e_into_mcp_error(self) -> McpError {
        match self.0.take() {
            Some(error) => http_error_to_mcp(error),
            None => McpError::Internal("error already projected".to_owned()),
        }
    }
}
