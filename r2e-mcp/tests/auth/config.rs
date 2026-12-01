//! `mcp.auth.*` boot validation and canonical-resource resolution.
//!
//! Boot failures surface as panics from `build_state()`
//! ("Plugin 'mcp' failed to build: …"), asserted via `should_panic`; the
//! resolved resource is observed through the PRM document it feeds.

use r2e_core::http::StatusCode;
use r2e_core::AppBuilder;
use r2e_mcp::auth::{AudienceMode, DiscoveryMode, McpAuthConfig, TokenValidationMode};
use r2e_mcp::{AppBuilderMcpExt, McpServer};
use serde_json::Value;

use crate::fixtures::{
    self, offline_auth, pinned, secured_app_with, secured_plugin_app, test_jwt, ISSUER, RESOURCE,
};

// ── Boot rejections ────────────────────────────────────────────────────────

#[tokio::test]
#[should_panic(expected = "mcp.auth.issuer must not be empty")]
async fn empty_issuer_is_a_boot_error() {
    let _ = secured_app_with(McpAuthConfig {
        issuer: "   ".to_string(),
        ..offline_auth()
    })
    .await;
}

#[tokio::test]
#[should_panic(expected = "is not https")]
async fn plaintext_issuer_without_allow_insecure_is_a_boot_error() {
    let _ = secured_app_with(McpAuthConfig {
        allow_insecure: None,
        ..offline_auth()
    })
    .await;
}

#[tokio::test]
#[should_panic(expected = "introspection requires a confidential client")]
async fn introspection_without_client_credentials_is_a_boot_error() {
    let _ = secured_app_with(McpAuthConfig {
        token_validation: Some(TokenValidationMode::Introspection),
        ..offline_auth()
    })
    .await;
}

/// Half a confidential client is no client: the secret alone is missing.
#[r2e_core::test]
#[should_panic(expected = "introspection requires a confidential client")]
async fn introspection_with_a_client_id_but_no_secret_is_a_boot_error() {
    let _ = secured_app_with(McpAuthConfig {
        token_validation: Some(TokenValidationMode::Introspection),
        client_id: Some("rs-client".to_string()),
        ..offline_auth()
    })
    .await;
}

#[tokio::test]
#[should_panic(expected = "an explicit `mcp.auth.introspection-endpoint`")]
async fn offline_introspection_requires_an_explicit_endpoint() {
    let _ = secured_app_with(McpAuthConfig {
        token_validation: Some(TokenValidationMode::Introspection),
        client_id: Some("rs-client".to_string()),
        client_secret: Some("rs-secret".to_string()),
        ..offline_auth()
    })
    .await;
}

#[tokio::test]
#[should_panic(expected = "an explicit `mcp.auth.userinfo-endpoint`")]
async fn offline_userinfo_requires_an_explicit_endpoint() {
    let _ = secured_app_with(McpAuthConfig {
        token_validation: Some(TokenValidationMode::Userinfo),
        ..offline_auth()
    })
    .await;
}

#[tokio::test]
#[should_panic(expected = "requires the DCR shim")]
async fn extra_authorize_params_without_the_shim_is_a_boot_error() {
    // Without the shim no mirrored metadata advertises the redirect
    // endpoint — the params would silently do nothing.
    let _ = secured_app_with(McpAuthConfig {
        extra_authorize_params: Some(
            [("audience".to_string(), "https://api.example".to_string())]
                .into_iter()
                .collect(),
        ),
        ..offline_auth()
    })
    .await;
}

#[tokio::test]
#[should_panic(expected = "cannot be enforced with")]
async fn userinfo_with_an_audience_binding_is_a_boot_error() {
    let _ = secured_app_with(McpAuthConfig {
        token_validation: Some(TokenValidationMode::Userinfo),
        audience: Some(AudienceMode::Resource),
        userinfo_endpoint: Some("http://127.0.0.1:1/userinfo".to_string()),
        ..offline_auth()
    })
    .await;
}

#[tokio::test]
async fn opaque_validation_modes_boot_with_their_endpoints_configured() {
    use crate::fixtures::get;
    for auth in [
        McpAuthConfig {
            token_validation: Some(TokenValidationMode::Introspection),
            client_id: Some("rs-client".to_string()),
            client_secret: Some("rs-secret".to_string()),
            introspection_endpoint: Some("http://127.0.0.1:1/introspect".to_string()),
            ..offline_auth()
        },
        // Userinfo with `audience` unset: skip is forced, boot succeeds.
        McpAuthConfig {
            token_validation: Some(TokenValidationMode::Userinfo),
            userinfo_endpoint: Some("http://127.0.0.1:1/userinfo".to_string()),
            ..offline_auth()
        },
    ] {
        let app = secured_app_with(auth).await;
        // The auth layer is live: an unauthenticated MCP request is a 401.
        let (status, _, _) = get(&app, "/mcp", &[]).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
}

#[tokio::test]
#[should_panic(expected = "`client-id` requires `mcp.auth.public-client-id`")]
async fn client_id_audience_requires_public_client_id() {
    let _ = secured_app_with(McpAuthConfig {
        audience: Some(AudienceMode::ClientId),
        ..offline_auth()
    })
    .await;
}

#[tokio::test]
#[should_panic(expected = "unknown algorithm `HS999`")]
async fn unknown_algorithm_is_a_boot_error() {
    let _ = secured_app_with(McpAuthConfig {
        allowed_algorithms: Some(vec!["RS256".into(), "HS999".into()]),
        ..offline_auth()
    })
    .await;
}

#[tokio::test]
#[should_panic(expected = "requires `mcp.auth.public-client-id`")]
async fn forced_shim_requires_public_client_id() {
    let _ = secured_app_with(McpAuthConfig {
        shim: Some(true),
        ..offline_auth()
    })
    .await;
}

#[tokio::test]
#[should_panic(expected = "mcp.auth.registration-path must start with '/'")]
async fn relative_registration_path_is_a_boot_error() {
    let _ = secured_app_with(McpAuthConfig {
        public_client_id: Some("mcp-public".into()),
        registration_path: Some("oauth/register".into()),
        ..offline_auth()
    })
    .await;
}

#[tokio::test]
#[should_panic(expected = "requires an explicit `mcp.auth.jwks-url`")]
async fn discovery_off_requires_jwks_url() {
    let _ = secured_plugin_app(McpServer::new().with_auth(McpAuthConfig {
        jwks_url: None,
        ..offline_auth()
    }))
    .await;
}

#[tokio::test]
async fn discovery_off_with_validator_override_needs_no_jwks_url() {
    let router = secured_app_with(McpAuthConfig {
        jwks_url: None,
        ..offline_auth()
    })
    .await;
    assert_eq!(prm_resource(&router).await, RESOURCE);
}

#[tokio::test]
#[should_panic(expected = "OAuth discovery failed at boot")]
async fn eager_discovery_failure_is_a_boot_error() {
    // Eager (the non-dev default) probes the issuer at build; a dead one
    // (connection refused, no DNS) must abort startup with a pointer at
    // `discovery: lazy`.
    let _ = secured_app_with(McpAuthConfig {
        issuer: "http://127.0.0.1:1".to_string(),
        discovery: None,
        ..offline_auth()
    })
    .await;
}

// ── Scope and endpoint-URL validation (#1204) ─────────────────────────────

/// The 2026-11-01 `invalid_scope` incident: one entry holding two
/// space-separated scopes.
#[r2e_core::test]
#[should_panic(expected = "mcp.auth.scopes-supported: scope `openid profile` contains a space")]
async fn scope_with_a_space_is_a_boot_error() {
    let _ = secured_app_with(McpAuthConfig {
        scopes_supported: Some(vec!["openid profile".into(), "mcp".into()]),
        ..offline_auth()
    })
    .await;
}

/// What an unset `${VAR:}` placeholder leaves behind once the loader has
/// resolved it: an empty entry.
#[r2e_core::test]
#[should_panic(expected = "mcp.auth.required-scopes: empty scope entry")]
async fn empty_scope_is_a_boot_error() {
    let _ = secured_app_with(McpAuthConfig {
        required_scopes: Some(vec!["mcp".into(), String::new()]),
        ..offline_auth()
    })
    .await;
}

#[r2e_core::test]
#[should_panic(expected = "mcp.auth.required-scopes: scope `a\"b` contains the character '\"'")]
async fn scope_with_a_quote_is_a_boot_error() {
    let _ = secured_app_with(McpAuthConfig {
        required_scopes: Some(vec!["a\"b".into()]),
        ..offline_auth()
    })
    .await;
}

#[r2e_core::test]
#[should_panic(expected = "mcp.auth.scopes-supported: scope `a\\b` contains the character '\\\\'")]
async fn scope_with_a_backslash_is_a_boot_error() {
    let _ = secured_app_with(McpAuthConfig {
        scopes_supported: Some(vec!["a\\b".into()]),
        ..offline_auth()
    })
    .await;
}

#[r2e_core::test]
#[should_panic(expected = "mcp.auth.jwks-url: `not a url` is not an absolute URL")]
async fn non_url_jwks_url_is_a_boot_error() {
    let _ = secured_app_with(McpAuthConfig {
        jwks_url: Some("not a url".into()),
        ..offline_auth()
    })
    .await;
}

/// An empty `jwks-url` (what a `${MCP_JWKS_URL:}` placeholder resolves to)
/// means "resolve from discovery" and must keep booting.
#[r2e_core::test]
async fn empty_jwks_url_means_discovery_and_boots() {
    let _ = secured_app_with(McpAuthConfig {
        discovery: Some(DiscoveryMode::Lazy),
        jwks_url: Some(String::new()),
        ..offline_auth()
    })
    .await;
}

#[r2e_core::test]
#[should_panic(expected = "mcp.auth.token-endpoint is empty")]
async fn empty_explicit_endpoint_is_a_boot_error() {
    let _ = secured_app_with(McpAuthConfig {
        token_endpoint: Some(String::new()),
        ..offline_auth()
    })
    .await;
}

#[r2e_core::test]
#[should_panic(expected = "mcp.auth.token-endpoint: `/oauth/token` is not an absolute URL")]
async fn relative_endpoint_is_a_boot_error() {
    let _ = secured_app_with(McpAuthConfig {
        token_endpoint: Some("/oauth/token".into()),
        ..offline_auth()
    })
    .await;
}

#[r2e_core::test]
#[should_panic(expected = "mcp.auth.authorization-endpoint `http://idp.example/auth` is not https")]
async fn plaintext_endpoint_without_allow_insecure_is_a_boot_error() {
    let _ = secured_app_with(McpAuthConfig {
        issuer: "https://idp.example".into(),
        allow_insecure: None,
        jwks_url: Some("https://idp.example/jwks".into()),
        authorization_endpoint: Some("http://idp.example/auth".into()),
        ..offline_auth()
    })
    .await;
}

#[r2e_core::test]
#[should_panic(expected = "mcp.auth.userinfo-endpoint: `ftp://idp.example/me` has scheme `ftp`")]
async fn non_http_endpoint_scheme_is_a_boot_error() {
    let _ = secured_app_with(McpAuthConfig {
        userinfo_endpoint: Some("ftp://idp.example/me".into()),
        ..offline_auth()
    })
    .await;
}

/// Regression guard: well-formed scopes and https endpoints still boot.
#[r2e_core::test]
async fn valid_scopes_and_endpoints_boot() {
    let router = secured_app_with(McpAuthConfig {
        issuer: "https://idp.example".into(),
        allow_insecure: None,
        jwks_url: Some("https://idp.example/jwks".into()),
        authorization_endpoint: Some("https://idp.example/auth".into()),
        token_endpoint: Some("https://idp.example/token".into()),
        userinfo_endpoint: Some("https://idp.example/me".into()),
        introspection_endpoint: Some("https://idp.example/introspect".into()),
        scopes_supported: Some(vec![
            "openid".into(),
            "mcp:read".into(),
            "api://x/.default".into(),
        ]),
        required_scopes: Some(vec!["mcp:read".into()]),
        ..offline_auth()
    })
    .await;
    assert_eq!(prm_resource(&router).await, RESOURCE);
}

// ── Resource resolution ────────────────────────────────────────────────────

async fn prm_resource(router: &r2e_core::http::Routes) -> Value {
    let (status, _, body) =
        fixtures::get(router, "/.well-known/oauth-protected-resource", &[]).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    serde_json::from_str::<Value>(&body).unwrap()["resource"].clone()
}

/// Explicit `resource` wins and is canonicalised: scheme/host lowercased,
/// default port dropped, query/fragment stripped, trailing slash trimmed.
#[tokio::test]
async fn explicit_resource_is_canonicalized() {
    let router = secured_app_with(McpAuthConfig {
        resource: Some("http://LOCALHOST:80/mcp/?q=1#frag".to_string()),
        ..offline_auth()
    })
    .await;
    assert_eq!(prm_resource(&router).await, "http://localhost/mcp");
}

fn config_boot(auth_overrides: &[(&str, &str)]) -> AppBuilder {
    let mut builder = AppBuilder::new()
        .override_config_value("mcp.auth.issuer", ISSUER)
        .override_config_value("mcp.auth.allow-insecure", true)
        .override_config_value("mcp.auth.discovery", "off")
        .override_config_value("mcp.auth.jwks-url", fixtures::DEAD_JWKS);
    for (key, value) in auth_overrides {
        builder = builder.override_config_value(*key, *value);
    }
    builder
}

/// No explicit resource: `{server.public-url}{mcp.path}` is next in line.
#[tokio::test]
async fn resource_derives_from_public_url() {
    let router = config_boot(&[("server.public-url", "https://api.example.com/")])
        .load_config::<()>()
        .plugin(McpServer::new().with_token_validator(pinned(&test_jwt())))
        .build_state()
        .await
        .register_mcp_service::<fixtures::SecuredTools>()
        .build();
    assert_eq!(prm_resource(&router).await, "https://api.example.com/mcp");
}

/// Loopback bind without `server.public-url`: the dev fallback derives the
/// resource from `server.host`/`server.port`.
#[tokio::test]
async fn resource_falls_back_to_loopback_bind() {
    let router = config_boot(&[("server.host", "127.0.0.1")])
        .override_config_value("server.port", 8081u16)
        .load_config::<()>()
        .plugin(McpServer::new().with_token_validator(pinned(&test_jwt())))
        .build_state()
        .await
        .register_mcp_service::<fixtures::SecuredTools>()
        .build();
    assert_eq!(prm_resource(&router).await, "http://127.0.0.1:8081/mcp");
}

/// Non-loopback bind, no `server.public-url`, non-dev profile: refusing to
/// guess beats advertising a wrong resource URI.
#[tokio::test]
#[should_panic(expected = "cannot determine the canonical resource URI")]
async fn unresolvable_resource_is_a_boot_error() {
    let _ = config_boot(&[("server.host", "10.0.0.5")])
        .load_config::<()>()
        .plugin(McpServer::new().with_token_validator(pinned(&test_jwt())))
        .build_state()
        .await
        .register_mcp_service::<fixtures::SecuredTools>()
        .build();
}

// ── Origin allowlists share the `cors.*` grammar ───────────────────────────

/// A malformed `mcp.allowed-origins` entry used to boot and never match
/// (403 on every browser request); it is now a boot error naming the entry.
#[r2e_core::test]
#[should_panic(expected = "mcp.allowed-origins: entry rejected")]
async fn malformed_allowed_origin_is_a_boot_error() {
    let _ = AppBuilder::new()
        .override_config_value("mcp.allowed-origins", "http://localhost:5173/")
        .load_config::<()>()
        .plugin(McpServer::new())
        .build_state()
        .await;
}

/// Same grammar, same check, for the CORS reply list.
#[r2e_core::test]
#[should_panic(expected = "mcp.cors.allowed-origins: entry rejected")]
async fn malformed_cors_origin_is_a_boot_error() {
    let _ = AppBuilder::new()
        .plugin(McpServer::new().with_cors_allowed_origins(["app.example.com"]))
        .build_state()
        .await;
}

/// The wildcard form stays accepted on both lists.
#[r2e_core::test]
async fn port_wildcard_origins_boot() {
    let _ = AppBuilder::new()
        .override_config_value("mcp.allowed-origins", "http://localhost:*")
        .override_config_value("mcp.cors.allowed-origins", "https://[::1]:*")
        .load_config::<()>()
        .plugin(McpServer::new())
        .build_state()
        .await;
}

// ── Default CORS origins ───────────────────────────────────────────────────

async fn preflight_allow_origin(profile: &str, origin: &str) -> Option<String> {
    let router = AppBuilder::new()
        .with_profile(profile)
        .load_config::<()>()
        .plugin(McpServer::new())
        .build_state()
        .await
        .register_mcp_service::<crate::observability::OpenTools>()
        .build();
    let (_, headers, _) = fixtures::send(
        &router,
        "OPTIONS",
        "/mcp",
        &[
            ("origin", origin),
            ("access-control-request-method", "POST"),
        ],
        r2e_core::http::Body::empty(),
    )
    .await;
    headers
        .get("access-control-allow-origin")
        .map(|v| v.to_str().unwrap().to_string())
}

/// Unset `mcp.cors.allowed-origins`: Claude's origins always, localhost on
/// any port only under the `dev` profile.
#[r2e_core::test]
async fn default_cors_origins_add_localhost_only_under_dev() {
    for profile in ["dev", "prod"] {
        assert_eq!(
            preflight_allow_origin(profile, "https://claude.ai")
                .await
                .as_deref(),
            Some("https://claude.ai"),
            "{profile}"
        );
    }
    for origin in ["http://localhost:5173", "http://127.0.0.1:6274"] {
        assert_eq!(
            preflight_allow_origin("dev", origin).await.as_deref(),
            Some(origin),
            "dev: {origin}"
        );
        assert_eq!(
            preflight_allow_origin("prod", origin).await,
            None,
            "prod: {origin}"
        );
    }
}
