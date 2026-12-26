//! Request ID extractor and resolution helpers shared between
//! [`HttpTraceLayer`](super::http_trace::HttpTraceLayer) and
//! [`RequestIdPlugin`](crate::builtins::request_id::RequestIdPlugin).

use crate::http::extract::FromRequestParts;
use crate::http::header::Parts;
use crate::http::response::{IntoHttpResponse, IntoResponse, Response};
use crate::http::{HeaderName, HeaderValue};

pub(crate) static X_REQUEST_ID: HeaderName = HeaderName::from_static("x-request-id");

/// Resolve the request id from an existing [`RequestId`] extension, the
/// incoming `x-request-id` header, or by minting a fresh UUID v4.
///
/// Publishes minted ids on the inbound `x-request-id` request header rather
/// than unconditionally allocating a `String` and inserting a [`RequestId`]
/// extension on every request. [`RequestId`]'s `FromRequestParts` extractor
/// reads `parts.extensions` first (honoring explicit overrides) and falls back
/// to the `x-request-id` header, so handlers extracting `RequestId` see the
/// exact same id while routes that do not extract it pay zero extra
/// allocations.
pub(crate) fn resolve_request_id_from<B>(
    req: &mut crate::http::Request<B>,
    write_req_header: bool,
) -> HeaderValue {
    if let Some(header) = req
        .extensions()
        .get::<RequestId>()
        .and_then(|id| HeaderValue::from_str(&id.0).ok())
    {
        if write_req_header {
            req.headers_mut()
                .insert(X_REQUEST_ID.clone(), header.clone());
        }
        return header;
    }

    if let Some(header) = req
        .headers()
        .get(&X_REQUEST_ID)
        .filter(|value| value.to_str().is_ok())
        .cloned()
    {
        return header;
    }

    let header = fresh_request_id();
    req.headers_mut()
        .insert(X_REQUEST_ID.clone(), header.clone());
    header
}

/// Generate a fresh UUID v4 into a stack buffer and build the matching
/// `HeaderValue` backed by a single [`bytes::Bytes`] allocation via
/// [`HeaderValue::from_maybe_shared`] — no intermediate `String`.
pub(crate) fn fresh_request_id() -> HeaderValue {
    let mut buf = [0u8; uuid::fmt::Hyphenated::LENGTH];
    let encoded = uuid::Uuid::new_v4().as_hyphenated().encode_lower(&mut buf);
    let bytes = bytes::Bytes::copy_from_slice(encoded.as_bytes());
    // `encode_lower` writes only `[0-9a-f-]`, which is valid UTF-8 and valid
    // visible ASCII for a `HeaderValue`.
    HeaderValue::from_maybe_shared(bytes).expect("hyphenated UUID is always a valid header value")
}

/// A request identifier — either propagated from the incoming `X-Request-Id` header
/// or generated as a UUID v4.
#[derive(Debug, Clone)]
pub struct RequestId(pub String);

impl std::fmt::Display for RequestId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl<S: Send + Sync> FromRequestParts<S> for RequestId {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        if let Some(id) = parts.extensions.get::<RequestId>() {
            return Ok(id.clone());
        }
        if let Some(id) = parts
            .headers
            .get(&X_REQUEST_ID)
            .and_then(|value| value.to_str().ok())
        {
            return Ok(RequestId(id.to_owned()));
        }
        Ok(RequestId(uuid::Uuid::new_v4().to_string()))
    }
}

impl IntoHttpResponse for RequestId {
    fn into_http_response(self) -> Response {
        self.0.into_response()
    }
}

crate::http::impl_into_response!(RequestId);
