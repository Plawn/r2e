//! [`McpAuthorizer`]: the `mcp.auth` request check as a bean, so a route
//! outside the MCP endpoint is judged — and refused — exactly like `/mcp`.

use std::sync::{Arc, OnceLock};

use r2e_core::http::layers::origin_allowed;
use r2e_core::http::{HeaderMap, Response, StatusCode, AUTHORIZATION};

use super::basic::{basic_credentials, BasicCredentials};
use super::clients::ClientPolicy;
use super::error::{
    auth_error_response, AuthFailure, Challenges, McpAuthError, MISSING_CREDENTIALS,
};
use super::validator::{McpPrincipal, McpTokenValidator};
use crate::request_log::AuthClient;

/// Everything one request check needs, prebuilt once at plugin build time.
pub(crate) struct AuthPolicy {
    /// Filled by the plugin's `after_build` from the bean context, so a
    /// test-pinned validator (`override_bean`) is RESOLVED, not captured.
    pub validator: Arc<OnceLock<McpTokenValidator>>,
    /// Whether bearer tokens are accepted at all (`mcp.auth.issuer` set).
    /// Off ⇒ `Authorization: Bearer …` is an unsupported scheme and the
    /// validator slot is never read.
    pub oauth: bool,
    /// `mcp.auth.basic` credentials, when configured.
    pub basic: Option<BasicCredentials>,
    /// The `WWW-Authenticate` challenge(s) every 401 carries.
    pub challenges: Challenges,
    /// Server-wide `mcp.auth.required-scopes` — enforced at HTTP level.
    pub required_scopes: Arc<[String]>,
    /// `enforce-azp` + per-client `allowed-scopes` — applied to every
    /// validated bearer token, before `required_scopes`.
    pub client_policy: ClientPolicy,
    /// `mcp.allowed-origins` — when set, a present `Origin` header must
    /// match (DNS-rebinding guard); requests without `Origin` (non-browser
    /// clients) pass.
    pub allowed_origins: Option<Arc<[String]>>,
}

/// The `mcp.auth` request check, provided as a bean by
/// [`McpServer`](crate::McpServer).
///
/// It is the single code path the `/mcp` auth layer runs, so a REST API
/// served next to the MCP endpoint can be judged with the same validator
/// and refused with the same response:
///
/// - credential read (`Authorization: Bearer …`, and `Basic …` under
///   `mcp.auth.basic`), with the `mcp.allowed-origins` check first;
/// - token validation through the [`McpTokenValidator`] bean (a pinned
///   validator included);
/// - the client policy (`enforce-azp`, per-client `allowed-scopes`);
/// - the server-wide `required-scopes`;
/// - on refusal, the `/mcp` response itself: status (401, 403, 503), the
///   `WWW-Authenticate` challenge(s) with `resource_metadata`, and the
///   OAuth JSON body — logged like an `/mcp` rejection.
///
/// ```ignore
/// #[controller(path = "/api")]
/// pub struct Api {
///     #[inject] auth: McpAuthorizer,
/// }
///
/// #[routes]
/// impl Api {
///     #[get("/me")]
///     async fn me(&self, headers: HeaderMap) -> Result<String, Response> {
///         let principal = self.auth.authorize(&headers).await?;
///         Ok(principal.user.sub.clone())
///     }
/// }
/// ```
///
/// Without `mcp.auth` (or with `mcp.enabled: false`) the provided bean is
/// disabled: [`authorize`](Self::authorize) fails closed with a 503 and no
/// challenge — a route protected through it never becomes public by
/// removing the section. [`is_enabled`](Self::is_enabled) tells the two
/// apart.
#[derive(Clone)]
pub struct McpAuthorizer {
    policy: Option<Arc<AuthPolicy>>,
}

impl McpAuthorizer {
    pub(crate) fn new(policy: AuthPolicy) -> Self {
        Self {
            policy: Some(Arc::new(policy)),
        }
    }

    /// The bean provided when `mcp.auth` is absent or the plugin disabled.
    pub(crate) fn disabled() -> Self {
        Self { policy: None }
    }

    /// Whether `mcp.auth` is configured (OAuth and/or Basic).
    pub fn is_enabled(&self) -> bool {
        self.policy.is_some()
    }

    /// Authenticate a request from its headers, exactly as the `/mcp` layer
    /// does; on refusal, the response `/mcp` would have answered.
    ///
    /// CORS preflight (`OPTIONS`) is the caller's business: the `/mcp`
    /// layer lets it through without calling this.
    pub async fn authorize(&self, headers: &HeaderMap) -> Result<McpPrincipal, Response> {
        match self.check(headers).await {
            Ok(principal) => Ok(principal),
            Err(failure) => Err(self.reject(&failure)),
        }
    }

    /// The check without the rendering: `Err` keeps the logged cause.
    pub(crate) async fn check(&self, headers: &HeaderMap) -> Result<McpPrincipal, AuthFailure> {
        match &self.policy {
            Some(policy) => policy.check(headers).await,
            None => Err(AuthFailure::new(
                McpAuthError::Upstream("mcp.auth is not configured".into()),
                "auth_disabled",
            )
            .with_detail("McpAuthorizer used without an `mcp.auth` section")),
        }
    }

    /// Render a refusal as the OAuth-shaped response and log it.
    pub(crate) fn reject(&self, failure: &AuthFailure) -> Response {
        let response = match &self.policy {
            Some(policy) => auth_error_response(&failure.error, &policy.challenges),
            None => auth_error_response(
                &failure.error,
                &Challenges {
                    resource_metadata_url: None,
                    basic_realm: None,
                },
            ),
        };
        log_rejection(failure, response.status());
        response
    }
}

impl std::fmt::Debug for McpAuthorizer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpAuthorizer")
            .field("enabled", &self.is_enabled())
            .finish()
    }
}

impl AuthPolicy {
    async fn check(&self, headers: &HeaderMap) -> Result<McpPrincipal, AuthFailure> {
        // Origin allowlist (browser clients only — no header, no check).
        if let Some(allowed) = &self.allowed_origins
            && let Some(origin) = headers.get("origin").and_then(|v| v.to_str().ok())
            && !origin_allowed(allowed, origin)
        {
            return Err(AuthFailure::from(McpAuthError::InvalidOrigin).with_detail(origin));
        }

        let header = match headers.get(AUTHORIZATION) {
            None => return Err(McpAuthError::MissingToken.into()),
            Some(value) => value.to_str().map_err(|_| {
                AuthFailure::new(McpAuthError::MissingToken, "malformed_header")
                    .with_detail("Authorization header is not visible ASCII")
            })?,
        };

        // The scheme selects the path: Basic when configured and presented,
        // otherwise the bearer path (its own scheme check keeps a stray
        // `Basic` on an OAuth-only endpoint a 401, as before).
        let principal = match (&self.basic, basic_credentials(header)) {
            (Some(basic), Some(encoded)) => basic
                .authenticate(encoded)
                .map_err(|e| AuthFailure::new(e, "basic_credentials"))?,
            _ if self.oauth => {
                let bearer =
                    r2e_security::extractor::extract_bearer_token(header).map_err(|_| {
                        AuthFailure::new(McpAuthError::MissingToken, "malformed_header")
                            .with_detail("Authorization header is not `Bearer <token>`")
                    })?;
                let Some(validator) = self.validator.get() else {
                    // after_build has not run — a wiring bug, never a client
                    // error; `log_rejection` reports it (cause + detail).
                    return Err(AuthFailure::new(
                        McpAuthError::Upstream("authentication not initialised".into()),
                        "validator_not_initialised",
                    )
                    .with_detail("after_build did not run"));
                };
                let principal = validator.validate_detailed(bearer).await?;
                // From here on the token is genuine: a rejection still names
                // the client it was issued to.
                let client = AuthClient::of(&principal);
                let principal = match self.client_policy.apply(principal) {
                    Ok(principal) => principal,
                    Err(failure) => return Err(failure.with_client(client)),
                };
                if let Err(e) = check_required_scopes(&principal, &self.required_scopes) {
                    return Err(AuthFailure::from(e).with_client(client));
                }
                return Ok(principal);
            }
            _ => {
                return Err(AuthFailure::new(
                    McpAuthError::InvalidToken("unsupported authorization scheme"),
                    "unsupported_scheme",
                ))
            }
        };

        check_required_scopes(&principal, &self.required_scopes)?;

        Ok(principal)
    }
}

/// Server-wide `mcp.auth.required-scopes`: every one must be granted to the
/// principal. Shared by the HTTP layer and the loopback transport so a
/// session opened in-process meets exactly the policy an HTTP one does.
pub(crate) fn check_required_scopes(
    principal: &McpPrincipal,
    required: &[String],
) -> Result<(), McpAuthError> {
    let missing: Vec<String> = required
        .iter()
        .filter(|s| !principal.has_scope(s))
        .cloned()
        .collect();
    if missing.is_empty() {
        Ok(())
    } else {
        Err(McpAuthError::InsufficientScope { missing })
    }
}

const LOG_TARGET: &str = "r2e_mcp::auth::layer";

/// Log a rejection with its cause — never the token or credentials.
///
/// One rule for the level: a request with **no** `Authorization` header is
/// the first leg of every OAuth flow (the client fetches the challenge), so
/// it is DEBUG; every other rejection — a credential that was presented and
/// refused, or an IdP outage — is WARN.
///
/// Logged under the layer's target (`r2e_mcp::auth::layer`), where these
/// lines lived before the check moved here: existing log filters keep
/// matching, and an app route refused through [`McpAuthorizer`] logs
/// exactly like `/mcp`.
fn log_rejection(failure: &AuthFailure, status: StatusCode) {
    let reason = failure.error.description();
    if failure.cause == MISSING_CREDENTIALS {
        tracing::debug!(
            target: LOG_TARGET,
            cause = failure.cause,
            status = status.as_u16(),
            "MCP request without credentials; answering with the OAuth challenge"
        );
    } else {
        // Debug-escaped: `detail` can carry client-controlled text (a
        // `kid`, an `Origin`), which must not forge log lines. `None`
        // leaves the field out instead of printing `detail=""`.
        let detail = failure.detail.as_deref().map(tracing::field::debug);
        tracing::warn!(
            target: LOG_TARGET,
            cause = failure.cause,
            status = status.as_u16(),
            reason,
            detail,
            "MCP request rejected"
        );
    }
}
