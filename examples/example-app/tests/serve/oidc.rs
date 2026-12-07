//! The embedded OIDC issuer (`OidcServer`) on the serve path: discovery, JWKS
//! and the token endpoint answer on the wire, and a token it issues is
//! accepted by an identity-protected controller of the same served app (the
//! `Arc<JwtClaimsValidator>` it provides is the one the app validates with).
//!
//! No `enabled = false` case: `OidcServer`/`OidcRuntime` have `type Config =
//! ()` and no `CONFIG_PREFIX`, so there is no gate to exercise (documented in
//! `docs/claude/plugins.md` § Enabled gate).

use r2e::prelude::*;
use r2e::r2e_oidc::{ClientRegistry, InMemoryUserStore, OidcServer};
use r2e::r2e_security::AuthenticatedUser;

use crate::support::Served;

const ISSUER: &str = "http://localhost:9999";
const AUDIENCE: &str = "serve-e2e";

#[controller(path = "/oidc-protected")]
pub struct WhoAmI;

#[routes]
impl WhoAmI {
    #[get("/me")]
    async fn me(&self, #[inject(identity)] user: AuthenticatedUser) -> String {
        user.sub
    }
}

#[r2e::test]
async fn issuer_endpoints_answer_on_the_wire_and_issued_tokens_authenticate() {
    let oidc = OidcServer::new()
        .issuer(ISSUER)
        .audience(AUDIENCE)
        .with_user_store(InMemoryUserStore::new())
        .with_client_registry(ClientRegistry::new().add_client("svc", "svc-secret"));
    let app = AppBuilder::new()
        .plugin(oidc)
        .build_state()
        .await
        .register_controller::<WhoAmI>();
    let served = Served::start(app).await;

    // Discovery.
    let discovery = served.get("/.well-known/openid-configuration").await;
    assert_eq!(discovery.status, 200, "{}", discovery.text());
    let doc = discovery.json();
    assert_eq!(doc["issuer"], ISSUER);
    assert!(
        doc["jwks_uri"]
            .as_str()
            .is_some_and(|u| u.ends_with("/.well-known/jwks.json")),
        "{doc}"
    );
    assert!(
        doc["token_endpoint"]
            .as_str()
            .is_some_and(|u| u.ends_with("/oauth/token")),
        "{doc}"
    );

    // JWKS.
    let jwks = served.get("/.well-known/jwks.json").await;
    assert_eq!(jwks.status, 200, "{}", jwks.text());
    let keys = jwks.json();
    let key = &keys["keys"][0];
    assert_eq!(key["kty"], "RSA", "{keys}");
    assert!(key["n"].is_string() && key["e"].is_string(), "{keys}");

    // Token endpoint (client_credentials, client_secret_post).
    let form = b"grant_type=client_credentials&client_id=svc&client_secret=svc-secret";
    let token = served
        .request(
            "POST",
            "/oauth/token",
            &[("Content-Type", "application/x-www-form-urlencoded")],
            Some(form),
        )
        .await;
    assert_eq!(token.status, 200, "{}", token.text());
    let token = token.json();
    assert_eq!(token["token_type"], "Bearer", "{token}");
    let access = token["access_token"]
        .as_str()
        .unwrap_or_else(|| panic!("no access_token in {token}"))
        .to_owned();

    // The issued token authenticates against the served app…
    let me = served
        .get_with(
            "/oidc-protected/me",
            &[("Authorization", &format!("Bearer {access}"))],
        )
        .await;
    assert_eq!(me.status, 200, "{}", me.text());
    assert_eq!(me.text(), "client:svc", "client_credentials tokens carry `client:<id>` as sub");
    // …and the route is really protected.
    assert_eq!(served.get("/oidc-protected/me").await.status, 401);

    // A bad secret is refused by the token endpoint.
    let refused = served
        .request(
            "POST",
            "/oauth/token",
            &[("Content-Type", "application/x-www-form-urlencoded")],
            Some(b"grant_type=client_credentials&client_id=svc&client_secret=wrong"),
        )
        .await;
    assert_eq!(refused.status, 401, "{}", refused.text());

    served.stop().await;
}
