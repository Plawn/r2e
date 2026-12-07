//! The tower layer enforcing `mcp.auth.*` (OAuth bearer and/or HTTP Basic)
//! on the MCP endpoint.
//!
//! Modelled on `r2e-prometheus/src/layer.rs`, but with a BOXED response
//! future: token validation is async and must complete *before* the inner
//! service is called (Prometheus only observes around the call and can stay
//! allocation-free). MCP traffic is a few long-lived requests, not a hot
//! request path — the box is irrelevant there.
//!
//! Mounted only around the MCP service itself (inside the plugin's
//! Routes-stage `after_routes` closure); the well-known routes are merged
//! NEXT TO the service and never pass through here.
//!
//! It also owns the session ↔ principal binding: an `initialize` that opens
//! a session records it under the `Mcp-Session-Id` of the response, and any
//! later request presenting that id — POST, the standalone SSE `GET`,
//! `DELETE` — from another subject gets rmcp's own 404 "session not found"
//! (no oracle that the session exists).

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use r2e_core::http::response::IntoResponse;
use r2e_core::http::{Extensions, Method, Request, Response};
use tower::{Layer, Service};

use super::authorizer::McpAuthorizer;
use super::validator::McpPrincipal;
use crate::request_log::{AuthClient, AuthOutcome};
use crate::session::{session_not_found, SessionBindings, SessionLink};

/// The streamable-HTTP session header (rmcp's `HEADER_SESSION_ID`).
const SESSION_ID: &str = crate::session::SESSION_ID_HEADER;

/// Everything the auth service needs per request, prebuilt once at plugin
/// build time.
pub(crate) struct AuthState {
    /// The request check — the SAME value the plugin provides as the
    /// [`McpAuthorizer`] bean, so `/mcp` and an app route protected through
    /// the bean cannot drift.
    pub authorizer: McpAuthorizer,
    /// Session id → session, shared by every worker (the layer is built
    /// once, before the router is cloned per worker).
    pub bindings: SessionBindings,
}

/// Tower layer enforcing `mcp.auth.*` on the MCP endpoint.
#[derive(Clone)]
pub struct McpAuthLayer {
    state: Arc<AuthState>,
}

impl McpAuthLayer {
    pub(crate) fn new(state: AuthState) -> Self {
        Self {
            state: Arc::new(state),
        }
    }
}

impl<S> Layer<S> for McpAuthLayer {
    type Service = McpAuthService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        McpAuthService {
            inner,
            state: self.state.clone(),
        }
    }
}

/// The service produced by [`McpAuthLayer`].
#[derive(Clone)]
pub struct McpAuthService<S> {
    inner: S,
    state: Arc<AuthState>,
}

/// Deposit the authenticated principal in the request extensions — what
/// rmcp copies into each JSON-RPC message's `RequestContext.extensions`, so
/// tools read it via `ToolCall.parts` / identity params
/// (`#[inject(identity)] McpPrincipal`, marker `ViaMcpAuth`).
///
/// Two extensions, ONE `AuthenticatedUser`: the identity is deposited as
/// `Arc<AuthenticatedUser>` — a refcount bump, not a second copy of the
/// claims tree — and the principal holds the same `Arc`. Extracting the
/// principal clones `Arc`s; `ToolCall::identity::<T>()` materializes an
/// owned `T` only when a member asks for one by hand.
pub(crate) fn deposit_principal(extensions: &mut Extensions, principal: McpPrincipal) {
    extensions.insert(Arc::clone(&principal.user));
    extensions.insert(principal);
}

impl<S> Service<Request> for McpAuthService<S>
where
    S: Service<Request> + Clone + Send + 'static,
    S::Response: IntoResponse,
    S::Future: Send,
{
    type Response = Response;
    type Error = S::Error;
    type Future = Pin<Box<dyn Future<Output = Result<Response, S::Error>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, mut req: Request) -> Self::Future {
        // Standard tower clone dance: the clone made in `poll_ready`-ready
        // state is the one that serves this call.
        let clone = self.inner.clone();
        let mut inner = std::mem::replace(&mut self.inner, clone);

        let state = self.state.clone();

        // CORS preflight carries no Authorization header by design.
        if req.method() == Method::OPTIONS {
            return Box::pin(async move { inner.call(req).await.map(IntoResponse::into_response) });
        }

        Box::pin(async move {
            // Only the headers cross the await — `Request`'s body is not
            // `Sync`, so borrowing the whole request here would un-`Send`
            // the boxed future.
            match state.authorizer.check(req.headers()).await {
                Ok(principal) => {
                    let link = match req.headers().get(SESSION_ID) {
                        Some(id) => {
                            let id = id.to_str().unwrap_or_default();
                            if !state.bindings.admits(id, Some(&principal.user.sub)) {
                                tracing::warn!(
                                    caller = %principal.user.sub,
                                    "MCP session id presented by a different principal; \
                                     request refused"
                                );
                                let mut response = session_not_found();
                                response
                                    .extensions_mut()
                                    .insert(AuthOutcome("session_mismatch"));
                                if let Some(client) = AuthClient::of(&principal) {
                                    response.extensions_mut().insert(client);
                                }
                                return Ok(response);
                            }
                            None
                        }
                        None => {
                            let link = SessionLink::default();
                            req.extensions_mut().insert(link.clone());
                            Some(link)
                        }
                    };

                    let client = AuthClient::of(&principal);
                    deposit_principal(req.extensions_mut(), principal);
                    let mut response = inner.call(req).await?.into_response();
                    response
                        .extensions_mut()
                        .insert(AuthOutcome("authenticated"));
                    if let Some(client) = client {
                        response.extensions_mut().insert(client);
                    }
                    if let Some(opened) = link.and_then(|link| link.take())
                        && let Some(id) = response
                            .headers()
                            .get(SESSION_ID)
                            .and_then(|v| v.to_str().ok())
                    {
                        state.bindings.insert(id, opened);
                    }
                    Ok(response)
                }
                Err(failure) => {
                    let mut response = state.authorizer.reject(&failure);
                    response.extensions_mut().insert(AuthOutcome(failure.cause));
                    if let Some(client) = failure.client {
                        response.extensions_mut().insert(client);
                    }
                    Ok(response)
                }
            }
        })
    }
}
