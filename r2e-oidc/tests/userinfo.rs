use r2e_core::http::body::to_bytes;
use r2e_core::http::{Body, Request, Response, Routes, StatusCode};
use r2e_oidc::{InMemoryUserStore, OidcServer, OidcUser};
use tower::ServiceExt;

async fn build_app() -> Routes {
    let users = InMemoryUserStore::new().add_user(
        "alice",
        "password123",
        OidcUser {
            sub: "user-1".into(),
            email: Some("alice@example.com".into()),
            roles: vec!["admin".into()],
            ..Default::default()
        },
    );

    let oidc = OidcServer::new()
        .issuer("http://localhost:3000")
        .audience("test-app")
        .enable_password_grant_for_development()
        .with_user_store(users);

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

async fn get_token(app: &Routes) -> String {
    let req = Request::builder()
        .method("POST")
        .uri("/oauth/token")
        .header("content-type", "application/x-www-form-urlencoded")
        .body(Body::from(
            "grant_type=password&username=alice&password=password123",
        ))
        .unwrap();

    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let json = body_json(resp).await;
    json["access_token"].as_str().unwrap().to_string()
}

#[r2e_core::test]
async fn userinfo_success() {
    let app = build_app().await;
    let token = get_token(&app).await;

    let req = Request::get("/userinfo")
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();

    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let json = body_json(resp).await;
    assert_eq!(json["sub"], "user-1");
    assert_eq!(json["email"], "alice@example.com");
    assert_eq!(json["roles"], serde_json::json!(["admin"]));
}

#[r2e_core::test]
async fn userinfo_missing_auth_header() {
    let app = build_app().await;

    let req = Request::get("/userinfo").body(Body::empty()).unwrap();

    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

#[r2e_core::test]
async fn userinfo_invalid_token() {
    let app = build_app().await;

    let req = Request::get("/userinfo")
        .header("authorization", "Bearer invalid.token.here")
        .body(Body::empty())
        .unwrap();

    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    assert!(resp.headers().contains_key("www-authenticate"));
}

#[r2e_core::test]
async fn userinfo_accepts_case_insensitive_bearer_scheme() {
    let app = build_app().await;
    let token = get_token(&app).await;

    let req = Request::get("/userinfo")
        .header("authorization", format!("bearer   {token}"))
        .body(Body::empty())
        .unwrap();

    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}

#[r2e_core::test]
async fn userinfo_supports_post() {
    let app = build_app().await;
    let token = get_token(&app).await;

    let req = Request::post("/userinfo")
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();

    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}

/// A user token granted without `openid` (here: `profile` only) is valid but
/// not enough for `/userinfo`: 403 with an `insufficient_scope` challenge.
#[r2e_core::test]
async fn userinfo_requires_the_openid_scope() {
    let app = build_app().await;
    let req = Request::post("/oauth/token")
        .header("content-type", "application/x-www-form-urlencoded")
        .body(Body::from(
            "grant_type=password&username=alice&password=password123&scope=profile",
        ))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let token = body_json(resp).await["access_token"]
        .as_str()
        .unwrap()
        .to_string();

    let req = Request::get("/userinfo")
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        resp.headers()["www-authenticate"],
        r#"Bearer realm="r2e-oidc", error="insufficient_scope""#
    );
    let json = body_json(resp).await;
    assert_eq!(json["error"], "insufficient_scope");
    assert_eq!(
        json["error_description"],
        "userinfo requires the 'openid' scope"
    );
}

/// A token signed with the issuer's own key but carrying an empty `sub` is
/// rejected at validation, before any user lookup.
#[r2e_core::test]
async fn a_token_without_a_subject_is_invalid() {
    const SIGNING_KEY: &str = include_str!("fixtures/signing-key.pem");
    let users = InMemoryUserStore::new().add_user(
        "alice",
        "password123",
        OidcUser {
            sub: "user-1".into(),
            ..Default::default()
        },
    );
    let app = r2e_core::AppBuilder::new()
        .plugin(
            OidcServer::new()
                .issuer("http://localhost:3000")
                .audience("test-app")
                .with_signing_key_pem(SIGNING_KEY)
                .with_user_store(users),
        )
        .build_state()
        .await
        .build();

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let claims = serde_json::json!({
        "sub": "",
        "iss": "http://localhost:3000",
        "aud": "test-app",
        "iat": now,
        "exp": now + 600,
        "scope": "openid",
        "token_use": "access",
        "principal_type": "user",
    });
    let token = jsonwebtoken::encode(
        &jsonwebtoken::Header::new(jsonwebtoken::Algorithm::RS256),
        &claims,
        &jsonwebtoken::EncodingKey::from_rsa_pem(SIGNING_KEY.as_bytes()).unwrap(),
    )
    .unwrap();

    let req = Request::get("/userinfo")
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(body_json(resp).await["error_description"], "invalid access token");
}
