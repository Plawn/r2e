//! `ScopePolicy`: how scopes and roles come out of real-world token shapes
//! (plain OAuth, Entra `scp`, Auth0 `permissions`, Keycloak realm/client
//! roles) — exercised through the validator, never by poking claims.

use std::sync::Arc;

use r2e_mcp::auth::{McpAuthError, ScopePolicy};
use r2e_mcp::McpTokenValidator;
use serde_json::json;

use crate::fixtures::{pinned, test_jwt};

fn policy_validator(policy: ScopePolicy) -> McpTokenValidator {
    McpTokenValidator::jwt(Arc::new(test_jwt().claims_validator()), policy)
}

async fn scopes_of(validator: &McpTokenValidator, token: &str) -> Vec<String> {
    let principal = validator.validate(token).await.expect("valid token");
    principal.scopes.to_vec()
}

async fn roles_of(validator: &McpTokenValidator, token: &str) -> Vec<String> {
    let principal = validator.validate(token).await.expect("valid token");
    principal.user.roles.clone()
}

#[tokio::test]
async fn default_ladder_reads_the_scope_claim() {
    let token = test_jwt()
        .token_builder("alice")
        .scopes(&["mcp:read", "mcp:write"])
        .build();
    let validator = pinned(&test_jwt());
    assert_eq!(scopes_of(&validator, &token).await, ["mcp:read", "mcp:write"]);
    let principal = validator.validate(&token).await.unwrap();
    assert!(principal.has_scope("mcp:read"));
    assert!(!principal.has_scope("mcp:admin"));
}

#[tokio::test]
async fn default_ladder_falls_back_to_scp_string() {
    // Entra-style: `scp` as a space-separated string.
    let token = test_jwt()
        .token_builder("alice")
        .claim("scp", "mcp:read mcp:write")
        .build();
    assert_eq!(
        scopes_of(&pinned(&test_jwt()), &token).await,
        ["mcp:read", "mcp:write"]
    );
}

#[tokio::test]
async fn default_ladder_accepts_scp_array() {
    // Okta-style: `scp` as a string array.
    let token = test_jwt()
        .token_builder("alice")
        .claim("scp", json!(["mcp:read", "mcp:admin"]))
        .build();
    assert_eq!(
        scopes_of(&pinned(&test_jwt()), &token).await,
        ["mcp:read", "mcp:admin"]
    );
}

#[tokio::test]
async fn configured_scope_claim_is_authoritative() {
    // Auth0 RBAC: `permissions` array; a configured claim also means the
    // default ladder is IGNORED even when `scope` is present.
    let token = test_jwt()
        .token_builder("alice")
        .scopes(&["should:not:appear"])
        .claim("permissions", json!(["read:x", "write:x"]))
        .build();
    let validator = policy_validator(ScopePolicy {
        scope_claim: Some("permissions".into()),
        ..ScopePolicy::default()
    });
    assert_eq!(scopes_of(&validator, &token).await, ["read:x", "write:x"]);
}

fn scope_claim(claim: &str) -> McpTokenValidator {
    policy_validator(ScopePolicy {
        scope_claim: Some(claim.into()),
        ..ScopePolicy::default()
    })
}

/// #1647: `scope-claim` resolves like `roles-claim` (#1484).
#[r2e_core::test]
async fn scope_claim_walks_a_dotted_path_through_custom_claims() {
    let token = test_jwt()
        .token_builder("alice")
        .scopes(&["should:not:appear"])
        .claim("a", json!({ "b": "mcp:read mcp:write", "c": ["mcp:admin"] }))
        .build();
    // A space-separated string and an array, as for a top-level claim.
    assert_eq!(
        scopes_of(&scope_claim("a.b"), &token).await,
        ["mcp:read", "mcp:write"]
    );
    assert_eq!(scopes_of(&scope_claim("a.c"), &token).await, ["mcp:admin"]);
    // Authoritative: a path leading nowhere reads nothing, never the ladder.
    assert!(scopes_of(&scope_claim("a.missing"), &token).await.is_empty());
}

#[r2e_core::test]
async fn scope_claim_without_a_dot_reads_the_named_claim() {
    let token = test_jwt()
        .token_builder("alice")
        .scopes(&["from:scope"])
        .claim("scp", json!(["from:scp"]))
        .claim("permissions", "read:x write:x")
        .build();
    assert_eq!(scopes_of(&scope_claim("scope"), &token).await, ["from:scope"]);
    assert_eq!(scopes_of(&scope_claim("scp"), &token).await, ["from:scp"]);
    assert_eq!(
        scopes_of(&scope_claim("permissions"), &token).await,
        ["read:x", "write:x"]
    );
    assert!(scopes_of(&scope_claim("absent"), &token).await.is_empty());
}

#[r2e_core::test]
async fn scope_claim_named_roles_reads_the_typed_claim() {
    // `roles` is a typed field, not a custom claim: the name lookup alone
    // read nothing; the shared resolution reaches it, as for `roles-claim`.
    let token = test_jwt()
        .token_builder("alice")
        .roles(&["Task.Write"])
        .build();
    assert_eq!(scopes_of(&scope_claim("roles"), &token).await, ["Task.Write"]);
}

#[r2e_core::test]
async fn scope_claim_literally_named_with_dots_wins_over_the_path() {
    let token = test_jwt()
        .token_builder("alice")
        .claim("a", json!({ "b": ["from-path"] }))
        .claim("a.b", json!(["from-literal"]))
        .build();
    assert_eq!(scopes_of(&scope_claim("a.b"), &token).await, ["from-literal"]);
}

#[r2e_core::test]
async fn scope_claim_reads_a_typed_keycloak_path() {
    let token = test_jwt()
        .token_builder("alice")
        .realm_roles(&["mcp:read"])
        .build();
    assert_eq!(
        scopes_of(&scope_claim("realm_access.roles"), &token).await,
        ["mcp:read"]
    );
}

#[tokio::test]
async fn default_roles_merge_flat_and_keycloak_realm_roles() {
    let token = test_jwt()
        .token_builder("alice")
        .roles(&["admin", "user"])
        .realm_roles(&["user", "auditor"])
        .build();
    // Merged, unique, order preserved (flat claim first).
    assert_eq!(
        roles_of(&pinned(&test_jwt()), &token).await,
        ["admin", "user", "auditor"]
    );
}

#[tokio::test]
async fn roles_claim_replaces_the_default_sources() {
    let token = test_jwt()
        .token_builder("alice")
        .roles(&["admin"])
        .claim("groups", json!(["team-a", "team-b"]))
        .build();
    let validator = policy_validator(ScopePolicy {
        roles_claim: Some("groups".into()),
        ..ScopePolicy::default()
    });
    assert_eq!(roles_of(&validator, &token).await, ["team-a", "team-b"]);
}

fn roles_claim(claim: &str) -> McpTokenValidator {
    policy_validator(ScopePolicy {
        roles_claim: Some(claim.into()),
        ..ScopePolicy::default()
    })
}

/// #1484: `roles-claim: realm_access.roles` (the natural Keycloak spelling)
/// used to look up a top-level claim literally named so and read `[]`.
#[r2e_core::test]
async fn roles_claim_accepts_the_keycloak_realm_path() {
    let token = test_jwt()
        .token_builder("alice")
        .roles(&["flat"])
        .realm_roles(&["admin", "auditor"])
        .build();
    assert_eq!(
        roles_of(&roles_claim("realm_access.roles"), &token).await,
        ["admin", "auditor"]
    );
}

#[r2e_core::test]
async fn roles_claim_accepts_a_keycloak_client_path() {
    let token = test_jwt()
        .token_builder("alice")
        .client_roles("my.api", &["uploader"])
        .client_roles("other-api", &["ignored"])
        .build();
    assert_eq!(
        roles_of(&roles_claim("resource_access.my.api.roles"), &token).await,
        ["uploader"]
    );
}

#[r2e_core::test]
async fn roles_claim_named_roles_reads_the_typed_claim() {
    // `roles` is a typed field of the claims, not a custom one: it must
    // still be reachable by name (the Entra recipe is `roles-claim: roles`).
    let token = test_jwt()
        .token_builder("alice")
        .roles(&["Task.Write"])
        .realm_roles(&["not-merged"])
        .build();
    assert_eq!(
        roles_of(&roles_claim("roles"), &token).await,
        ["Task.Write"]
    );
}

#[r2e_core::test]
async fn roles_claim_walks_a_dotted_path_through_custom_claims() {
    let token = test_jwt()
        .token_builder("alice")
        .claim("app", json!({ "authz": { "groups": ["team-a", "team-b"] } }))
        .build();
    assert_eq!(
        roles_of(&roles_claim("app.authz.groups"), &token).await,
        ["team-a", "team-b"]
    );
    // A path that leads nowhere reads nothing, like an absent claim.
    assert!(roles_of(&roles_claim("app.authz.missing"), &token)
        .await
        .is_empty());
}

#[r2e_core::test]
async fn a_claim_literally_named_with_dots_wins_over_the_path() {
    let token = test_jwt()
        .token_builder("alice")
        .realm_roles(&["from-path"])
        .claim("realm_access.roles", json!(["from-literal"]))
        .build();
    assert_eq!(
        roles_of(&roles_claim("realm_access.roles"), &token).await,
        ["from-literal"]
    );
}

#[tokio::test]
async fn client_roles_for_merges_keycloak_resource_access() {
    let token = test_jwt()
        .token_builder("alice")
        .roles(&["user"])
        .client_roles("mcp-api", &["uploader"])
        .client_roles("other-api", &["ignored"])
        .build();
    let validator = policy_validator(ScopePolicy {
        client_roles_for: Some("mcp-api".into()),
        ..ScopePolicy::default()
    });
    assert_eq!(roles_of(&validator, &token).await, ["user", "uploader"]);
}

#[tokio::test]
async fn disabled_validator_rejects_everything() {
    let err = McpTokenValidator::disabled()
        .validate("anything")
        .await
        .unwrap_err();
    match err {
        McpAuthError::InvalidToken(reason) => {
            assert_eq!(reason, "token validation is not configured")
        }
        other => panic!("expected InvalidToken, got {other:?}"),
    }
}
