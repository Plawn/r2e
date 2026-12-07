//! `McpAuthorizer` (#1486): an app route outside the MCP endpoint, judged by
//! the `/mcp` request check — same validator, same client policy, same
//! required scopes, and on refusal the very response `/mcp` answers.

use r2e_core::http::{Body, HeaderMap, Response, Routes, StatusCode};
use r2e_core::prelude::*;
use r2e_core::AppBuilder;
use r2e_mcp::auth::{McpAuthConfig, McpPublicClientConfig};
use r2e_mcp::{AppBuilderMcpExt, McpAuthorizer, McpServer};
use r2e_test::TestJwt;

use crate::fixtures::{offline_auth, pinned, send, test_jwt, SecuredTools, ISSUER, RESOURCE};
use crate::support;

// ── The REST API next to `/mcp` ────────────────────────────────────────────

#[controller(path = "/api")]
pub struct RestApi {
    #[inject]
    auth: McpAuthorizer,
}

#[routes]
impl RestApi {
    /// The caller and its effective scopes, or the `/mcp` refusal.
    #[get("/me")]
    async fn me(&self, headers: HeaderMap) -> Result<String, Response> {
        let principal = self.auth.authorize(&headers).await?;
        Ok(format!(
            "{} [{}]",
            principal.user.sub,
            principal.scopes.join(" ")
        ))
    }
}

async fn app(plugin: McpServer) -> Routes {
    AppBuilder::new()
        .plugin(plugin)
        .build_state()
        .await
        .register_mcp_service::<SecuredTools>()
        .register_controller::<RestApi>()
        .build()
}

/// Offline auth with the validator pinned to [`test_jwt`].
async fn pinned_app(auth: McpAuthConfig) -> Routes {
    app(McpServer::new()
        .with_auth(auth)
        .with_token_validator(pinned(&test_jwt())))
    .await
}

/// A response reduced to what a client sees of a refusal.
#[derive(Debug, PartialEq)]
struct Refusal {
    status: StatusCode,
    challenges: Vec<String>,
    content_type: Option<String>,
    body: String,
}

impl Refusal {
    fn of((status, headers, body): (StatusCode, HeaderMap, String)) -> Self {
        Self {
            status,
            challenges: headers
                .get_all("www-authenticate")
                .iter()
                .map(|v| v.to_str().unwrap().to_owned())
                .collect(),
            content_type: headers
                .get("content-type")
                .map(|v| v.to_str().unwrap().to_owned()),
            body,
        }
    }
}

fn auth_headers(token: Option<&str>) -> Vec<(&'static str, String)> {
    token
        .map(|t| vec![("authorization", format!("Bearer {t}"))])
        .unwrap_or_default()
}

async fn mcp_refusal(router: &Routes, token: Option<&str>) -> Refusal {
    let mut headers = vec![
        ("content-type", "application/json".to_owned()),
        ("accept", "application/json, text/event-stream".to_owned()),
    ];
    headers.extend(auth_headers(token));
    let headers: Vec<(&str, &str)> = headers.iter().map(|(k, v)| (*k, v.as_str())).collect();
    Refusal::of(
        send(
            router,
            "POST",
            "/mcp",
            &headers,
            Body::from(support::initialize_body().to_string()),
        )
        .await,
    )
}

async fn rest_call(router: &Routes, token: Option<&str>) -> (StatusCode, HeaderMap, String) {
    let headers = auth_headers(token);
    let headers: Vec<(&str, &str)> = headers.iter().map(|(k, v)| (*k, v.as_str())).collect();
    send(router, "GET", "/api/me", &headers, Body::empty()).await
}

/// Assert `/api/me` refuses `token` with exactly the `/mcp` response, and
/// that this response has `status`.
async fn assert_same_refusal(router: &Routes, token: Option<&str>, status: StatusCode) {
    let mcp = mcp_refusal(router, token).await;
    let rest = Refusal::of(rest_call(router, token).await);
    assert_eq!(mcp.status, status, "{mcp:?}");
    assert_eq!(rest, mcp);
}

// ── Refusals: identical to `/mcp` ──────────────────────────────────────────

#[r2e_core::test]
async fn no_token_gets_the_mcp_challenge() {
    let router = pinned_app(offline_auth()).await;
    assert_same_refusal(&router, None, StatusCode::UNAUTHORIZED).await;
    let rest = Refusal::of(rest_call(&router, None).await);
    assert!(
        rest.challenges[0].contains("resource_metadata="),
        "{rest:?}"
    );
}

#[r2e_core::test]
async fn bad_signature_audience_issuer_and_expiry_match_mcp() {
    let router = pinned_app(offline_auth()).await;
    let jwt = test_jwt();
    let forged = TestJwt::with_config(b"another-secret", ISSUER, RESOURCE).token("alice", &[]);
    let cases = [
        ("signature", forged),
        ("audience", jwt.wrong_audience_token("alice")),
        ("issuer", jwt.wrong_issuer_token("alice")),
        ("expired", jwt.token_builder("alice").expired().build()),
        ("malformed", TestJwt::malformed_token()),
    ];
    for (case, token) in cases {
        let mcp = mcp_refusal(&router, Some(&token)).await;
        let rest = Refusal::of(rest_call(&router, Some(&token)).await);
        assert_eq!(mcp.status, StatusCode::UNAUTHORIZED, "{case}: {mcp:?}");
        assert_eq!(rest, mcp, "{case}");
    }
}

#[r2e_core::test]
async fn unreachable_issuer_is_the_same_503_without_challenge() {
    // No pinned validator: the lazy JWT backend fetches the dead JWKS URL.
    let router = app(McpServer::new().with_auth(offline_auth())).await;
    let token = test_jwt().token("alice", &[]);
    assert_same_refusal(&router, Some(&token), StatusCode::SERVICE_UNAVAILABLE).await;
    let rest = Refusal::of(rest_call(&router, Some(&token)).await);
    assert!(rest.challenges.is_empty(), "{rest:?}");
}

#[r2e_core::test]
async fn required_scopes_refuse_like_mcp() {
    let router = pinned_app(McpAuthConfig {
        required_scopes: Some(vec!["mcp:write".into()]),
        ..offline_auth()
    })
    .await;
    let token = test_jwt()
        .token_builder("alice")
        .scopes(&["mcp:read"])
        .build();
    assert_same_refusal(&router, Some(&token), StatusCode::FORBIDDEN).await;

    let token = test_jwt()
        .token_builder("alice")
        .scopes(&["mcp:write"])
        .build();
    let (status, _, body) = rest_call(&router, Some(&token)).await;
    assert_eq!(
        (status, body.as_str()),
        (StatusCode::OK, "alice [mcp:write]")
    );
}

// ── Client policy: enforce-azp, allowed-scopes ─────────────────────────────

fn clients_auth() -> McpAuthConfig {
    McpAuthConfig {
        public_clients: Some(vec![
            McpPublicClientConfig {
                client_id: "mcp-saas".into(),
                redirect_uri_allowlist: vec!["https://claude.ai/api/mcp/auth_callback".into()],
                ..Default::default()
            },
            McpPublicClientConfig {
                client_id: "mcp-local-cli".into(),
                redirect_uri_allowlist: vec!["http://127.0.0.1:*".into()],
                allowed_scopes: Some(vec!["mcp".into(), "mcp:read".into()]),
                ..Default::default()
            },
        ]),
        scopes_supported: Some(vec!["mcp".into(), "mcp:read".into(), "mcp:write".into()]),
        enforce_azp: Some(true),
        ..offline_auth()
    }
}

fn token_for(azp: &str, scopes: &[&str]) -> String {
    test_jwt()
        .token_builder("alice")
        .scopes(scopes)
        .claim("azp", azp)
        .build()
}

#[r2e_core::test]
async fn enforce_azp_refuses_an_undeclared_client_like_mcp() {
    let router = pinned_app(clients_auth()).await;
    let token = token_for("some-other-client", &["mcp"]);
    assert_same_refusal(&router, Some(&token), StatusCode::UNAUTHORIZED).await;
}

#[r2e_core::test]
async fn allowed_scopes_cap_the_rest_principal() {
    let router = pinned_app(clients_auth()).await;
    let token = token_for("mcp-local-cli", &["mcp", "mcp:read", "mcp:write"]);
    let (status, _, body) = rest_call(&router, Some(&token)).await;
    assert_eq!(
        (status, body.as_str()),
        (StatusCode::OK, "alice [mcp mcp:read]")
    );

    let token = token_for("mcp-saas", &["mcp", "mcp:write"]);
    let (status, _, body) = rest_call(&router, Some(&token)).await;
    assert_eq!(
        (status, body.as_str()),
        (StatusCode::OK, "alice [mcp mcp:write]")
    );
}

#[r2e_core::test]
async fn required_scopes_apply_after_the_client_cap() {
    let router = pinned_app(McpAuthConfig {
        required_scopes: Some(vec!["mcp:write".into()]),
        ..clients_auth()
    })
    .await;
    // The token carries `mcp:write`, but its client is capped below it.
    let token = token_for("mcp-local-cli", &["mcp:read", "mcp:write"]);
    assert_same_refusal(&router, Some(&token), StatusCode::FORBIDDEN).await;
}

// ── Without `mcp.auth` ─────────────────────────────────────────────────────

#[r2e_core::test]
async fn without_mcp_auth_the_authorizer_fails_closed() {
    // No MCP service: the fixture's scoped tools would refuse to boot
    // without `mcp.auth`.
    let router = AppBuilder::new()
        .plugin(McpServer::new())
        .build_state()
        .await
        .register_controller::<RestApi>()
        .build();
    let token = test_jwt().token("alice", &[]);
    let (status, headers, _) = rest_call(&router, Some(&token)).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(headers.get("www-authenticate").is_none());
}
