use r2e_core::http::body::to_bytes;
use r2e_core::http::{Body, Request, Response, Routes, StatusCode};
use r2e_oidc::{InMemoryUserStore, OidcServer, OidcUser};
use tower::ServiceExt;

async fn build_app() -> Routes {
    let users = InMemoryUserStore::new().add_user(
        "alice",
        "pass",
        OidcUser {
            sub: "u1".into(),
            ..Default::default()
        },
    );

    let oidc = OidcServer::new().with_user_store(users);

    r2e_core::AppBuilder::new()
        .plugin(oidc)
        .build_state()
        .await
        .build()
}

async fn body_json(resp: Response) -> serde_json::Value {
    let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[r2e_core::test]
async fn jwks_endpoint() {
    let app = build_app().await;
    let req = Request::get("/.well-known/jwks.json")
        .body(Body::empty())
        .unwrap();

    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let json = body_json(resp).await;
    let keys = json["keys"].as_array().unwrap();
    assert_eq!(keys.len(), 1);

    let key = &keys[0];
    assert_eq!(key["kty"], "RSA");
    assert_eq!(key["alg"], "RS256");
    assert_eq!(key["use"], "sig");
    assert!(key["kid"].as_str().unwrap().starts_with("rsa-"));
    assert!(key["n"].as_str().unwrap().len() > 100); // RSA-2048 modulus
    assert!(!key["e"].as_str().unwrap().is_empty());
}

const SIGNING_KEY: &str = include_str!("fixtures/signing-key.pem");

async fn jwks_of(oidc: OidcServer) -> serde_json::Value {
    let users = InMemoryUserStore::new().add_user(
        "alice",
        "pass",
        OidcUser {
            sub: "u1".into(),
            ..Default::default()
        },
    );
    let app = r2e_core::AppBuilder::new()
        .plugin(oidc.with_user_store(users))
        .build_state()
        .await
        .build();
    let resp = app
        .oneshot(
            Request::get("/.well-known/jwks.json")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    body_json(resp).await["keys"][0].clone()
}

/// An explicit `key_id` is published as-is, for a generated key and for a
/// configured PEM key alike.
#[r2e_core::test]
async fn an_explicit_key_id_is_published() {
    let generated = jwks_of(OidcServer::new().key_id("my-kid")).await;
    assert_eq!(generated["kid"], "my-kid");

    let pem = jwks_of(
        OidcServer::new()
            .with_signing_key_pem(SIGNING_KEY)
            .key_id("pem-kid"),
    )
    .await;
    assert_eq!(pem["kid"], "pem-kid");
}

/// A configured PEM key is the key actually published: two runtimes built
/// from it share the same modulus and derived `kid`.
#[r2e_core::test]
async fn a_configured_signing_key_survives_a_rebuild() {
    let first = jwks_of(OidcServer::new().with_signing_key_pem(SIGNING_KEY)).await;
    let second = jwks_of(OidcServer::new().with_signing_key_pem(SIGNING_KEY)).await;
    assert_eq!(first["n"], second["n"]);
    assert_eq!(first["kid"], second["kid"]);
    assert!(first["kid"].as_str().unwrap().starts_with("rsa-"));
}

#[test]
fn key_pair_kid_is_the_explicit_one_unless_empty() {
    use r2e_oidc::keys::OidcKeyPair;
    let explicit = OidcKeyPair::from_pkcs8_pem(SIGNING_KEY, Some("explicit")).unwrap();
    assert_eq!(explicit.kid(), "explicit");
    let derived = OidcKeyPair::from_pkcs8_pem(SIGNING_KEY, None).unwrap();
    assert!(derived.kid().starts_with("rsa-"), "{}", derived.kid());
    let empty = OidcKeyPair::from_pkcs8_pem(SIGNING_KEY, Some("")).unwrap();
    assert_eq!(empty.kid(), derived.kid());
}
