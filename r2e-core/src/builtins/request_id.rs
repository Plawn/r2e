//! Request ID middleware — propagates or generates a unique identifier per request.
//!
//! # Behavior
//!
//! 1. Reads `X-Request-Id` from the incoming request headers; if absent, generates a UUID v4.
//! 2. Stores the ID as an Axum request extension (extractable in handlers).
//! 3. Copies the ID into the response `X-Request-Id` header.
//!
//! # Usage
//!
//! ```ignore
//! use r2e_core::RequestId;
//!
//! // As a plugin
//! AppBuilder::new()
//!     .plugin(RequestIdPlugin)
//!     .build_state()
//!     .await
//!     // ...
//!
//! // As an extractor in handlers
//! #[get("/")]
//! async fn handler(&self, req_id: RequestId) -> String {
//!     format!("request: {}", req_id)
//! }
//! ```

use crate::http::response::Response;
use crate::plugin::Plugin;

pub use crate::runtime::request_id::RequestId;
use crate::runtime::request_id::{resolve_request_id_from, X_REQUEST_ID};

/// Middleware function that injects the request ID.
async fn request_id_middleware(
    mut req: crate::http::Request,
    next: crate::http::middleware::Next,
) -> Response {
    let (_, header_val) = resolve_request_id_from(&mut req, false);

    let mut response = next.run(req).await;
    response
        .headers_mut()
        .insert(X_REQUEST_ID.clone(), header_val);
    response
}

/// Plugin that installs the Request ID middleware.
///
/// ```ignore
/// .plugin(RequestIdPlugin)
/// ```
///
/// [`HttpTrace`](crate::builtins::HttpTrace) **includes this behaviour**
/// (`trace.request-id`, on by default): it resolves or mints the id, publishes
/// it as the `RequestId` extension *and* the inbound `x-request-id` header, and
/// echoes it on the response. Installing both plugins in either order is
/// harmless — they agree on one id per request — so reach for this one only
/// when you want request ids **without** request tracing.
pub struct RequestIdPlugin;

impl Plugin for RequestIdPlugin {
    type Provided = ();
    type Deps = ();
    type Config = ();
    type Controllers = ();

    async fn build(
        self,
        _deps: Self::Deps,
        _config: Option<Self::Config>,
        ctx: &mut crate::plugin::PluginBuildContext,
    ) -> Result<Self::Provided, crate::plugin::PluginBuildError> {
        ctx.add_layer_in(crate::plugin::LayerSlot::Trace, |routes| {
            routes.middleware_fn(request_id_middleware)
        });
        Ok(())
    }
}
