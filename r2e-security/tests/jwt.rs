use r2e_security::config::SecurityConfig;
use r2e_security::error::{SecurityError, SecurityErrorKind};
use r2e_security::jwt::{JwtClaimSet, JwtClaimsValidator, JwtValidator};

use jsonwebtoken::{encode, Algorithm, DecodingKey, EncodingKey, Header};

const TEST_SECRET: &[u8] = b"r2e-test-secret-do-not-use-in-production";
const TEST_ISSUER: &str = "test-issuer";
const TEST_AUDIENCE: &str = "test-audience";

#[derive(serde::Deserialize)]
struct TypedClaims {
    sub: String,
    tenant_id: String,
}

impl JwtClaimSet for TypedClaims {
    fn subject(&self) -> Option<&str> {
        Some(&self.sub)
    }
}

fn test_config() -> SecurityConfig {
    SecurityConfig::new("unused", TEST_ISSUER, TEST_AUDIENCE)
        .with_allowed_algorithm(Algorithm::HS256)
}

fn test_claims_validator() -> JwtClaimsValidator {
    JwtClaimsValidator::new_with_static_key(DecodingKey::from_secret(TEST_SECRET), test_config())
}

fn test_validator() -> JwtValidator {
    JwtValidator::new_with_static_key(DecodingKey::from_secret(TEST_SECRET), test_config())
}

fn make_token(sub: &str, roles: &[&str], email: Option<&str>, exp_offset: i64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let exp = if exp_offset <= 0 {
        0u64
    } else {
        now + exp_offset as u64
    };

    let mut claims = serde_json::json!({
        "sub": sub,
        "roles": roles,
        "iss": TEST_ISSUER,
        "aud": TEST_AUDIENCE,
        "exp": exp,
    });
    if let Some(e) = email {
        claims["email"] = serde_json::Value::String(e.to_string());
    }

    encode(
        &Header::new(Algorithm::HS256),
        &claims,
        &EncodingKey::from_secret(TEST_SECRET),
    )
    .unwrap()
}

fn valid_token(sub: &str, roles: &[&str]) -> String {
    make_token(sub, roles, None, 3600)
}

fn encode_claims(claims: &serde_json::Value) -> String {
    encode(
        &Header::new(Algorithm::HS256),
        claims,
        &EncodingKey::from_secret(TEST_SECRET),
    )
    .unwrap()
}

// ── JwtClaimsValidator ──

#[r2e_core::test]
async fn validate_valid_token() {
    let validator = test_claims_validator();
    let token = valid_token("user-1", &["admin"]);
    let claims = validator.validate(&token).await.unwrap();
    assert_eq!(claims.sub, "user-1");
    assert_eq!(claims.roles.as_deref(), Some(&["admin".to_string()][..]));
}

#[r2e_core::test]
async fn validate_typed_claims() {
    let validator = test_claims_validator();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let claims = serde_json::json!({
        "sub": "user-1",
        "tenant_id": "tenant-a",
        "iss": TEST_ISSUER,
        "aud": TEST_AUDIENCE,
        "exp": now + 3600,
    });

    let claims: TypedClaims = validator
        .validate_as(&encode_claims(&claims))
        .await
        .unwrap();

    assert_eq!(claims.sub, "user-1");
    assert_eq!(claims.tenant_id, "tenant-a");
}

#[r2e_core::test]
async fn validate_expired_token() {
    let validator = test_claims_validator();
    let token = make_token("user-1", &["admin"], None, 0);
    let result = validator.validate(&token).await;
    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(
        matches!(err, SecurityError::TokenExpired),
        "expected TokenExpired, got: {err}"
    );
    assert_eq!(err.kind(), SecurityErrorKind::TokenExpired);
}

#[r2e_core::test]
async fn validate_token_before_not_before() {
    let validator = test_claims_validator();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let claims = serde_json::json!({
        "sub": "user-1", "roles": ["admin"],
        "iss": TEST_ISSUER, "aud": TEST_AUDIENCE,
        "exp": now + 3600,
        "nbf": now + 3600,
    });
    let token = encode(
        &Header::new(Algorithm::HS256),
        &claims,
        &EncodingKey::from_secret(TEST_SECRET),
    )
    .unwrap();

    let result = validator.validate(&token).await;
    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(matches!(err, SecurityError::InvalidToken(_)));
    // `nbf` is a claim check, not a malformed token.
    assert_eq!(err.kind(), SecurityErrorKind::Claims);
}

#[r2e_core::test]
async fn validate_invalid_signature() {
    let validator = test_claims_validator();

    // Token signed with a different secret
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let claims = serde_json::json!({
        "sub": "user-1", "roles": ["admin"],
        "iss": TEST_ISSUER, "aud": TEST_AUDIENCE,
        "exp": now + 3600,
    });
    let token = encode(
        &Header::new(Algorithm::HS256),
        &claims,
        &EncodingKey::from_secret(b"different-secret"),
    )
    .unwrap();

    let result = validator.validate(&token).await;
    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(
        matches!(err, SecurityError::InvalidToken(_)),
        "expected InvalidToken, got: {err}"
    );
    assert_eq!(err.kind(), SecurityErrorKind::InvalidSignature);
}

#[r2e_core::test]
async fn validate_disallowed_algorithm() {
    let config = SecurityConfig::new("unused", TEST_ISSUER, TEST_AUDIENCE);
    let validator =
        JwtClaimsValidator::new_with_static_key(DecodingKey::from_secret(TEST_SECRET), config);
    let token = valid_token("user-1", &["admin"]);
    let result = validator.validate(&token).await;
    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(matches!(err, SecurityError::ValidationFailed(_)));
    assert_eq!(err.kind(), SecurityErrorKind::AlgorithmRefused);
}

#[r2e_core::test]
async fn validate_empty_allowed_algorithms() {
    let config = SecurityConfig::new("unused", TEST_ISSUER, TEST_AUDIENCE)
        .with_allowed_algorithms(std::iter::empty::<Algorithm>());
    let validator =
        JwtClaimsValidator::new_with_static_key(DecodingKey::from_secret(TEST_SECRET), config);
    let token = valid_token("user-1", &["admin"]);
    let result = validator.validate(&token).await;
    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(matches!(err, SecurityError::ValidationFailed(_)));
    assert_eq!(err.kind(), SecurityErrorKind::AlgorithmRefused);
}

#[r2e_core::test]
async fn validate_wrong_issuer() {
    let validator = test_claims_validator();

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let claims = serde_json::json!({
        "sub": "user-1", "roles": ["admin"],
        "iss": "wrong-issuer", "aud": TEST_AUDIENCE,
        "exp": now + 3600,
    });
    let token = encode(
        &Header::new(Algorithm::HS256),
        &claims,
        &EncodingKey::from_secret(TEST_SECRET),
    )
    .unwrap();

    let result = validator.validate(&token).await;
    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(
        matches!(err, SecurityError::ValidationFailed(_)),
        "expected ValidationFailed, got: {err}"
    );
    assert_eq!(err.kind(), SecurityErrorKind::Claims);
}

#[r2e_core::test]
async fn validate_wrong_audience() {
    let validator = test_claims_validator();

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let claims = serde_json::json!({
        "sub": "user-1", "roles": ["admin"],
        "iss": TEST_ISSUER, "aud": "wrong-audience",
        "exp": now + 3600,
    });
    let token = encode(
        &Header::new(Algorithm::HS256),
        &claims,
        &EncodingKey::from_secret(TEST_SECRET),
    )
    .unwrap();

    let result = validator.validate(&token).await;
    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(
        matches!(err, SecurityError::ValidationFailed(_)),
        "expected ValidationFailed, got: {err}"
    );
}

#[r2e_core::test]
async fn validate_missing_issuer() {
    let validator = test_claims_validator();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let claims = serde_json::json!({
        "sub": "user-1",
        "aud": TEST_AUDIENCE,
        "exp": now + 3600,
    });

    let err = validator
        .validate(&encode_claims(&claims))
        .await
        .unwrap_err();
    assert!(matches!(&err, SecurityError::ValidationFailed(_)));
    assert!(err.to_string().contains("iss"));
}

#[r2e_core::test]
async fn validate_missing_audience() {
    let validator = test_claims_validator();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let claims = serde_json::json!({
        "sub": "user-1",
        "iss": TEST_ISSUER,
        "exp": now + 3600,
    });

    let err = validator
        .validate(&encode_claims(&claims))
        .await
        .unwrap_err();
    assert!(matches!(&err, SecurityError::ValidationFailed(_)));
    assert!(err.to_string().contains("aud"));
}

#[r2e_core::test]
async fn validate_missing_sub() {
    let validator = test_claims_validator();

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let claims = serde_json::json!({
        "roles": ["admin"],
        "iss": TEST_ISSUER, "aud": TEST_AUDIENCE,
        "exp": now + 3600,
    });
    let token = encode(
        &Header::new(Algorithm::HS256),
        &claims,
        &EncodingKey::from_secret(TEST_SECRET),
    )
    .unwrap();

    let result = validator.validate(&token).await;
    let err = result.unwrap_err();
    assert!(
        matches!(err, SecurityError::ValidationFailed(_)),
        "expected ValidationFailed, got: {err}"
    );
    assert!(
        err.to_string().contains("sub"),
        "error should mention sub: {err}"
    );
}

#[r2e_core::test]
async fn validate_empty_sub() {
    let validator = test_claims_validator();
    // exp_offset>0 keeps it unexpired; sub is explicitly empty.
    let token = make_token("", &["admin"], None, 3600);

    let result = validator.validate(&token).await;
    let err = result.unwrap_err();
    assert!(
        matches!(err, SecurityError::ValidationFailed(_)),
        "expected ValidationFailed, got: {err}"
    );
}

#[r2e_core::test]
async fn validate_malformed_token() {
    let validator = test_claims_validator();
    let result = validator.validate("not.a.jwt").await;
    assert!(result.is_err());
    assert!(matches!(
        result.unwrap_err(),
        SecurityError::InvalidToken(_)
    ));
}

#[r2e_core::test]
async fn validate_empty_token() {
    let validator = test_claims_validator();
    let result = validator.validate("").await;
    assert!(result.is_err());
    assert!(matches!(
        result.unwrap_err(),
        SecurityError::InvalidToken(_)
    ));
}

// ── JwtValidator with Identity Builder ──

#[r2e_core::test]
async fn validate_returns_authenticated_user() {
    let validator = test_validator();
    let token = make_token("alice", &["admin", "user"], Some("alice@example.com"), 3600);

    let user = validator.validate(&token).await.unwrap();
    assert_eq!(user.sub, "alice");
    assert_eq!(user.email.as_deref(), Some("alice@example.com"));
    assert_eq!(user.roles, vec!["admin", "user"]);
}

#[r2e_core::test]
async fn validate_claims_passthrough() {
    let validator = test_validator();
    let token = valid_token("user-1", &["admin"]);

    let claims = validator.validate_claims(&token).await.unwrap();
    assert_eq!(claims.sub, "user-1");
}

#[test]
fn claims_validator_accessor() {
    let validator = test_validator();
    let cv = validator.claims_validator();
    assert_eq!(cv.config().issuer, TEST_ISSUER);
}

#[test]
fn config_accessor() {
    let validator = test_validator();
    assert_eq!(validator.config().audience(), TEST_AUDIENCE);
}

#[r2e_core::test]
async fn validate_deserializes_keycloak_shaped_token_into_standard_claims() {
    let validator = test_claims_validator();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let token = encode_claims(&serde_json::json!({
        "sub": "kc-user",
        "iss": TEST_ISSUER,
        "aud": TEST_AUDIENCE,
        "exp": now + 3600,
        "iat": now,
        "email": "kc@example.com",
        "preferred_username": "kcuser",
        "scope": "openid profile",
        "realm_access": { "roles": ["realm-admin"] },
        "resource_access": { "my-api": { "roles": ["api-reader"] } },
        "tenant_id": "acme",
    }));

    let claims = validator.validate(&token).await.unwrap();

    assert_eq!(claims.sub, "kc-user");
    assert_eq!(claims.email.as_deref(), Some("kc@example.com"));
    assert_eq!(claims.preferred_username.as_deref(), Some("kcuser"));
    assert_eq!(claims.iat, Some(now));
    assert_eq!(claims.realm_roles(), ["realm-admin"]);
    assert_eq!(claims.client_roles("my-api"), ["api-reader"]);
    assert_eq!(claims.scopes().collect::<Vec<_>>(), ["openid", "profile"]);
    // Unknown claims survive in `extra`.
    assert_eq!(
        claims.get("tenant_id").and_then(|v| v.as_str()),
        Some("acme")
    );
}

#[r2e_core::test]
async fn validate_as_value_is_still_the_dynamic_escape_hatch() {
    let validator = test_claims_validator();
    let token = valid_token("user-1", &["admin"]);

    let claims: serde_json::Value = validator.validate_as(&token).await.unwrap();
    assert_eq!(claims["sub"].as_str().unwrap(), "user-1");
    assert_eq!(claims["roles"][0].as_str().unwrap(), "admin");
}

// ── audiences / skip_audience_validation / leeway ──

fn claims_validator_with(config: SecurityConfig) -> JwtClaimsValidator {
    JwtClaimsValidator::new_with_static_key(DecodingKey::from_secret(TEST_SECRET), config)
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

#[r2e_core::test]
async fn any_of_multiple_configured_audiences_accepts_the_token() {
    // `aud` validation is a membership test: a token carrying ANY configured
    // audience passes, including when the token's `aud` is itself an array
    // (the Keycloak/Auth0 shape).
    let config = test_config().with_audiences(["other-api", TEST_AUDIENCE]);
    let validator = claims_validator_with(config);

    let single = serde_json::json!({
        "sub": "u", "iss": TEST_ISSUER, "aud": "other-api", "exp": now_secs() + 3600,
    });
    validator.validate(&encode_claims(&single)).await.unwrap();

    let array = serde_json::json!({
        "sub": "u", "iss": TEST_ISSUER,
        "aud": ["account", TEST_AUDIENCE],
        "exp": now_secs() + 3600,
    });
    validator.validate(&encode_claims(&array)).await.unwrap();
}

#[r2e_core::test]
async fn with_audiences_replaces_the_constructor_audience() {
    let config = test_config().with_audiences(["only-this"]);
    let validator = claims_validator_with(config);

    // The constructor audience no longer passes once replaced.
    let token = valid_token("u", &[]);
    assert!(validator.validate(&token).await.is_err());
}

#[r2e_core::test]
async fn skip_audience_validation_accepts_a_token_without_aud() {
    let config = test_config().skip_audience_validation();
    let validator = claims_validator_with(config);

    let no_aud = serde_json::json!({
        "sub": "u", "iss": TEST_ISSUER, "exp": now_secs() + 3600,
    });
    validator.validate(&encode_claims(&no_aud)).await.unwrap();

    let wrong_aud = serde_json::json!({
        "sub": "u", "iss": TEST_ISSUER, "aud": "someone-else", "exp": now_secs() + 3600,
    });
    validator
        .validate(&encode_claims(&wrong_aud))
        .await
        .unwrap();
}

#[r2e_core::test]
async fn skip_audience_validation_still_enforces_issuer_and_exp() {
    let config = test_config().skip_audience_validation();
    let validator = claims_validator_with(config);

    let wrong_iss = serde_json::json!({
        "sub": "u", "iss": "evil", "exp": now_secs() + 3600,
    });
    assert!(validator
        .validate(&encode_claims(&wrong_iss))
        .await
        .is_err());

    let expired = serde_json::json!({
        "sub": "u", "iss": TEST_ISSUER, "exp": 0,
    });
    assert!(validator.validate(&encode_claims(&expired)).await.is_err());
}

#[r2e_core::test]
async fn leeway_tolerates_a_slightly_future_nbf() {
    // A fresh token from a slightly-ahead IdP clock (nbf a few seconds in the
    // future) is rejected with zero leeway and accepted with one.
    let claims = serde_json::json!({
        "sub": "u", "iss": TEST_ISSUER, "aud": TEST_AUDIENCE,
        "exp": now_secs() + 3600,
        "nbf": now_secs() + 30,
    });
    let token = encode_claims(&claims);

    let strict = claims_validator_with(test_config());
    assert!(strict.validate(&token).await.is_err());

    let lenient = claims_validator_with(test_config().with_leeway(60));
    lenient.validate(&token).await.unwrap();
}

#[r2e_core::test]
async fn leeway_tolerates_a_slightly_expired_token() {
    let claims = serde_json::json!({
        "sub": "u", "iss": TEST_ISSUER, "aud": TEST_AUDIENCE,
        "exp": now_secs() - 30,
    });
    let token = encode_claims(&claims);

    let strict = claims_validator_with(test_config());
    assert!(matches!(
        strict.validate(&token).await.unwrap_err(),
        SecurityError::TokenExpired
    ));

    let lenient = claims_validator_with(test_config().with_leeway(60));
    lenient.validate(&token).await.unwrap();
}

/// A mixed-family allow-list (e.g. the RS256+ES256+PS256 default of resource
/// servers) must still validate a token whose algorithm is allowed:
/// jsonwebtoken rejects a `Validation` mixing key families once the key is
/// known, so the validator narrows the list to the token's algorithm.
#[r2e_core::test]
async fn mixed_family_allowed_algorithms_still_validate() {
    let config = SecurityConfig::new("unused", TEST_ISSUER, TEST_AUDIENCE)
        .with_allowed_algorithms([Algorithm::HS256, Algorithm::ES256]);
    let validator =
        JwtClaimsValidator::new_with_static_key(DecodingKey::from_secret(TEST_SECRET), config);
    let token = valid_token("user-1", &["admin"]);
    let claims = validator
        .validate(&token)
        .await
        .expect("token must validate");
    assert_eq!(claims.sub, "user-1");
}

// ── Default allow-list (RS256 + ES256 + PS256) against a JWKS ──

/// A P-256 key pair generated for these tests only (`openssl genpkey
/// -algorithm EC -pkeyopt ec_paramgen_curve:P-256`): PKCS#8 private key and
/// the public point's base64url `x`/`y` as published in the JWKS.
const EC_P256_PRIVATE_PEM: &str = "\
-----BEGIN PRIVATE KEY-----
MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgpUHvALUKLh1yni6N
NxWOmvtvuVCob5mcdkheE77c/oWhRANCAASHf4iVwMdCwyTPdyCalMQIc0tL6Jzv
4qGYwan9xuUK0r8pWP7/ApPRV1npWsidnAyrrjLfchw5pJAQ807H0BE9
-----END PRIVATE KEY-----
";
const EC_P256_X: &str = "h3-IlcDHQsMkz3cgmpTECHNLS-ic7-KhmMGp_cblCtI";
const EC_P256_Y: &str = "vylY_v8Ck9FXWelayJ2cDKuuMt9yHDmkkBDzTsfQET0";
const EC_KID: &str = "ec-p256";

/// A 2048-bit RSA key (test only), used to sign an RS256 token that claims
/// the EC key's `kid`.
const RSA_PRIVATE_PEM: &str = "\
-----BEGIN PRIVATE KEY-----
MIIEvgIBADANBgkqhkiG9w0BAQEFAASCBKgwggSkAgEAAoIBAQC5m/rVG4Hy7SBn
d3Xu7Zhiw2KeM3EwnbDz6HgWzhFlsYZFwlIe7MPmpyB5f+0eUrGoLXpMlWxxVott
Wti+4LyCeOFXOA2/wgvUECD7z+KAt/VGw41oXuI/AdG1feTxufOLyRn0VcBFDzMh
V0MKvqzsiYl86Hc5/NpWxhZdsxPdPcB0UTUm8iQ5jpG7SLwquHr+KXmcJVmLsGQs
pM60Py3EaQEMUKTdQmge1rxlyAcK6GFbygZSp+1+lvGM3Lk79Vn434ddbt+84iwm
zFfLBRWAP2a+iNwUcAbYd5Z3Q4TBEWSUwukUrtIQcwFrLMshjIYlFKtrekTt3j8m
rMcgeMxFAgMBAAECggEAHUGCxfhyATJzOxvPUPvOWzLk5n7BRqJ0c92eoCmXAGp8
+Z3ph8pWDpMlQUFyxKbQLewNLOkYkLzNeU0qgNu3mvEmw7KoKCOT7bclG8vmrddR
J/hG376k9r14qpzPa3Kd+tiV6LdjeP8uVgEFJjpr01TSgQe7Uz6Rw7+xYs+JQAPo
/j4PgbfrhcILbl+afkZfoE0b3AjcedGNkNsNlaJ4npxwRcC8Et/srLGE2R2/sG7j
W8ZTDeN3KGWUuJvyY5rt2/Rvqdgrz47mq2YfFJKzZmKiIhe6AUbqVOLWo+vI45Ot
hUjKg19qJlc8QzjGQVyLZl4wOlbMZWLCEIQCg0jS+QKBgQDi0OsHF+EEpJVB7m2Z
WUKG9ktJlxL3JdwbmTQ6OzjXLl4hy9SVVVkt2pMjP/j/K44Yz0tmZ7+ix9C0Uk1u
HIRnBbAG2nuzl8qOJegRgN6E4DM6pltF3O5nuTulfpFCXcAbJSULnKWuWH1hiRfn
51VPGr9Yck4ky5oQSojl40CrxwKBgQDRfcDwQe8kGasehdqrH41/r7loJd2V7Yko
vtfDGIWDnQE8FMsewcCx8wXzlkFnxmhQteOEZ3MlMnf/tvMkE8LLB1nW5TDKHP7h
AdBWeuC6ul2LSiR26rVTsKCE5v3GfirY5qmd7F112lKkVST1nMeHEHCei8Ijf+oW
sMT89o6PkwKBgQDgUFl/5F/HpbVvRQvjMuGWdBI1L1G0Vx79tGBwjo1CUjsKFXmi
TowpyxblL6ljQoH/i1M4bbaamB6Rlyu4kD9pW7igrobUMHREbLy8QsTOiKRhhpCR
4VNuBUU2AJxMFEefEPc4Kq24ZQ9q3Jhl4uT9nKhMIo+h2DH/lpcZM8yLlQKBgA1f
0emEzBep69rPAN7b7NSyC0wy3qqrt436YRv7fMqiQ2nqie00wXCa605Z0WMmr5I3
iobxc9B0IGUa8PrkqBL+LSYjC7Jbl4oV648Z2S8SptY1rY5J/bmSFS1m8dyyQVoH
n9yNMopLnesP5IQptjNRQV9d3M8XY4J/VpQvyXoxAoGBAMWEwyK12emRNDTH4JHr
ITT/SwLFy8KNeX2sCHuyS1QbNiv40mKTJ4rRrXlaEJKNAZWR2dLr2rYrxzluqwO+
GSZ9LP4C4F3l70pMSkC32gnAm7J5DtJpc9GOPNJlRKumssyB+AECbBXKA5Ayn4s+
6oN5gYZ97rI7SGHA2MrpBkTh
-----END PRIVATE KEY-----
";

/// Serve a JWKS holding only the EC key, on every connection, until the
/// test's runtime ends.
async fn serve_ec_jwks() -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let body = format!(
        r#"{{"keys":[{{"kid":"{EC_KID}","kty":"EC","crv":"P-256","alg":"ES256","use":"sig","x":"{EC_P256_X}","y":"{EC_P256_Y}"}}]}}"#
    );
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len(),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    // Detached: lives as long as the test's runtime.
    drop(r2e_core::rt::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let mut request = [0_u8; 1024];
            let _ = stream.read(&mut request).await;
            let _ = stream.write_all(response.as_bytes()).await;
            let _ = stream.shutdown().await;
        }
    }));
    format!("http://{address}/jwks.json")
}

/// A JWKS-backed validator with the DEFAULT allow-list (no
/// `with_allowed_algorithm*` call).
async fn default_jwks_validator() -> JwtClaimsValidator {
    let config = SecurityConfig::new(serve_ec_jwks().await, TEST_ISSUER, TEST_AUDIENCE)
        .allow_insecure_jwks_url();
    assert_eq!(
        config.allowed_algorithms,
        r2e_security::DEFAULT_ALLOWED_ALGORITHMS.to_vec()
    );
    let jwks = std::sync::Arc::new(
        r2e_security::JwksCache::new(config.clone())
            .await
            .expect("JWKS fetch"),
    );
    JwtClaimsValidator::new(jwks, config)
}

fn sign_with_kid(algorithm: Algorithm, kid: &str, key: &EncodingKey) -> String {
    let mut header = Header::new(algorithm);
    header.kid = Some(kid.to_string());
    let claims = serde_json::json!({
        "sub": "ec-user",
        "iss": TEST_ISSUER,
        "aud": TEST_AUDIENCE,
        "exp": now_secs() + 3600,
    });
    encode(&header, &claims, key).unwrap()
}

#[r2e_core::test]
async fn default_config_accepts_an_es256_token_from_the_jwks() {
    let validator = default_jwks_validator().await;
    let key = EncodingKey::from_ec_pem(EC_P256_PRIVATE_PEM.as_bytes()).unwrap();
    let token = sign_with_kid(Algorithm::ES256, EC_KID, &key);
    let claims = validator
        .validate(&token)
        .await
        .expect("an ES256 token must pass the default allow-list");
    assert_eq!(claims.sub, "ec-user");
}

/// Algorithm confusion: an HS256 token "signed" with the public key material
/// as HMAC secret must not pass — HS* is not in the default allow-list.
#[r2e_core::test]
async fn default_config_refuses_an_hs256_token() {
    let validator = default_jwks_validator().await;
    let secret = format!("{EC_P256_X}{EC_P256_Y}");
    let token = sign_with_kid(
        Algorithm::HS256,
        EC_KID,
        &EncodingKey::from_secret(secret.as_bytes()),
    );
    let err = validator.validate(&token).await.unwrap_err();
    assert_eq!(err.kind(), SecurityErrorKind::AlgorithmRefused, "{err}");
}

/// RS256 is allowed, but the `kid` names an EC key: the key family must
/// match the token's algorithm.
#[r2e_core::test]
async fn default_config_refuses_an_rs256_token_naming_an_ec_kid() {
    let validator = default_jwks_validator().await;
    let key = EncodingKey::from_rsa_pem(RSA_PRIVATE_PEM.as_bytes()).unwrap();
    let token = sign_with_kid(Algorithm::RS256, EC_KID, &key);
    let err = validator.validate(&token).await.unwrap_err();
    assert_eq!(err.kind(), SecurityErrorKind::SigningKeyUnusable, "{err}");
}

// ── SecurityError::kind: the finer category, without parsing messages ──

#[r2e_core::test]
async fn malformed_token_kind() {
    let validator = test_claims_validator();
    let err = validator.validate("not.a.jwt").await.unwrap_err();
    assert!(matches!(err, SecurityError::InvalidToken(_)), "{err}");
    assert_eq!(err.kind(), SecurityErrorKind::MalformedToken);
}

#[test]
fn variant_only_kinds() {
    assert_eq!(
        SecurityError::MissingAuthHeader.kind(),
        SecurityErrorKind::MissingAuthHeader
    );
    assert_eq!(
        SecurityError::InvalidAuthScheme.kind(),
        SecurityErrorKind::InvalidAuthScheme
    );
    assert_eq!(
        SecurityError::UnknownKeyId("k1".into()).kind(),
        SecurityErrorKind::UnknownKid
    );
    assert_eq!(
        SecurityError::JwksFetchError("timeout".into()).kind(),
        SecurityErrorKind::JwksUnavailable
    );
    // A message built outside this crate's producers falls back to the
    // variant's coarse category.
    assert_eq!(
        SecurityError::ValidationFailed("custom".into()).kind(),
        SecurityErrorKind::Claims
    );
    assert_eq!(
        SecurityError::InvalidToken("custom".into()).kind(),
        SecurityErrorKind::MalformedToken
    );
}

/// The untyped claim set reads its subject from `sub`: an empty one is
/// refused like on the typed paths.
#[r2e_core::test]
async fn untyped_claims_with_an_empty_sub_are_refused() {
    let validator = test_claims_validator();
    let token = make_token("", &["admin"], None, 3600);
    assert!(validator
        .validate_as::<serde_json::Value>(&token)
        .await
        .is_err());

    let token = make_token("alice", &["admin"], None, 3600);
    let claims = validator
        .validate_as::<serde_json::Value>(&token)
        .await
        .unwrap();
    assert_eq!(claims.subject(), Some("alice"));
}

// ── Validated-JWT cache (RT-5) ──────────────────────────────────────────────

#[r2e_core::test]
async fn token_cache_is_disabled_by_default() {
    let validator = test_claims_validator();
    let token = make_token("alice", &["user"], None, 3600);

    let claims = validator.validate(&token).await.unwrap();
    assert_eq!(claims.sub, "alice");
    assert_eq!(validator.token_cache_len(), 0);
}

#[r2e_core::test]
async fn token_cache_hits_and_returns_shared_claims() {
    use r2e_security::TokenCacheConfig;
    use std::sync::Arc;
    use std::time::Duration;

    let validator = test_claims_validator()
        .with_token_cache(TokenCacheConfig::new(Duration::from_secs(60), 64));
    let token = make_token("alice", &["admin"], Some("alice@example.com"), 3600);

    let first = validator.validate_shared(&token).await.unwrap();
    assert_eq!(validator.token_cache_len(), 1);

    let second = validator.validate_shared(&token).await.unwrap();
    assert!(
        Arc::ptr_eq(&first, &second),
        "cache hit must return the same Arc<StandardClaims>"
    );

    let owned = validator.validate(&token).await.unwrap();
    assert_eq!(owned.sub, "alice");
    assert_eq!(owned.email.as_deref(), Some("alice@example.com"));

    validator.clear_token_cache();
    assert_eq!(validator.token_cache_len(), 0);
}

#[r2e_core::test]
async fn token_cache_respects_token_exp_shorter_than_cache_ttl() {
    use r2e_security::TokenCacheConfig;
    use std::time::Duration;

    // Cache TTL is 60s, but the token expires in 1s: the cache must clamp to
    // the token's own `exp` and reject once it passes (jsonwebtoken compares
    // whole Unix seconds with `now > exp`, so wait >2s to cross `exp + 1`).
    let validator = test_claims_validator()
        .with_token_cache(TokenCacheConfig::new(Duration::from_secs(60), 64));
    let token = make_token("short-lived", &[], None, 1);

    assert!(validator.validate(&token).await.is_ok());
    assert_eq!(validator.token_cache_len(), 1);

    r2e_core::rt::sleep(Duration::from_millis(2100)).await;

    let err = validator.validate(&token).await.unwrap_err();
    assert!(
        matches!(err, SecurityError::TokenExpired),
        "expired token must be rejected even while cache TTL (60s) has not elapsed: {err}"
    );
    assert_eq!(validator.token_cache_len(), 0);
}

#[r2e_core::test]
async fn token_cache_respects_ttl_shorter_than_token_exp() {
    use r2e_security::TokenCacheConfig;
    use std::sync::Arc;
    use std::time::Duration;

    let validator = test_claims_validator()
        .with_token_cache(TokenCacheConfig::new(Duration::from_millis(50), 64));
    let token = make_token("alice", &[], None, 3600);

    let first = validator.validate_shared(&token).await.unwrap();
    r2e_core::rt::sleep(Duration::from_millis(80)).await;
    let second = validator.validate_shared(&token).await.unwrap();

    assert!(
        !Arc::ptr_eq(&first, &second),
        "after cache TTL elapses, token must be re-validated into a fresh Arc"
    );
}

#[r2e_core::test]
async fn token_cache_never_caches_invalid_or_tampered_tokens() {
    use r2e_security::TokenCacheConfig;
    use std::time::Duration;

    let validator = test_claims_validator()
        .with_token_cache(TokenCacheConfig::new(Duration::from_secs(60), 64));
    let valid = make_token("alice", &[], None, 3600);
    assert!(validator.validate(&valid).await.is_ok());
    assert_eq!(validator.token_cache_len(), 1);

    // Tamper the signature (last char) — must miss cache and fail verification.
    let mut tampered = valid.clone();
    let replacement = if tampered.ends_with('a') { 'b' } else { 'a' };
    tampered.pop();
    tampered.push(replacement);

    assert!(validator.validate(&tampered).await.is_err());
    assert!(validator.validate("not.a.jwt").await.is_err());
    let expired = make_token("bob", &[], None, -60);
    assert!(validator.validate(&expired).await.is_err());

    assert_eq!(
        validator.token_cache_len(),
        1,
        "invalid, tampered, and expired tokens must never enter the cache"
    );
}

#[r2e_core::test]
async fn token_cache_enforces_max_entries_bound() {
    use r2e_security::TokenCacheConfig;
    use std::time::Duration;

    let max_entries = 4;
    let validator = test_claims_validator()
        .with_token_cache(TokenCacheConfig::new(Duration::from_secs(60), max_entries));

    for i in 0..20 {
        let token = make_token(&format!("user-{i}"), &[], None, 3600);
        assert!(validator.validate(&token).await.is_ok());
        assert!(
            validator.token_cache_len() <= max_entries,
            "cache size {} exceeded max_entries {max_entries}",
            validator.token_cache_len()
        );
    }
}

#[r2e_core::test]
async fn token_cache_zero_ttl_or_capacity_disables_caching() {
    use r2e_security::TokenCacheConfig;
    use std::time::Duration;

    let token = make_token("alice", &[], None, 3600);

    let zero_ttl = test_claims_validator()
        .with_token_cache(TokenCacheConfig::new(Duration::ZERO, 64));
    assert!(zero_ttl.validate(&token).await.is_ok());
    assert_eq!(zero_ttl.token_cache_len(), 0);

    let zero_cap = test_claims_validator()
        .with_token_cache(TokenCacheConfig::new(Duration::from_secs(60), 0));
    assert!(zero_cap.validate(&token).await.is_ok());
    assert_eq!(zero_cap.token_cache_len(), 0);
}

#[r2e_core::test]
async fn security_config_with_token_cache_wires_validator() {
    use r2e_security::TokenCacheConfig;
    use std::sync::Arc;
    use std::time::Duration;

    let config = test_config().with_token_cache(TokenCacheConfig::new(Duration::from_secs(30), 64));
    let validator =
        JwtValidator::new_with_static_key(DecodingKey::from_secret(TEST_SECRET), config);
    let token = make_token("alice", &["admin"], None, 3600);

    let first = validator
        .claims_validator()
        .validate_shared(&token)
        .await
        .unwrap();
    let second = validator
        .claims_validator()
        .validate_shared(&token)
        .await
        .unwrap();
    assert!(Arc::ptr_eq(&first, &second));
    assert_eq!(validator.claims_validator().token_cache_len(), 1);
}

#[test]
fn token_cache_config_loads_from_r2e_config() {
    use r2e_core::R2eConfig;
    use r2e_security::TokenCacheConfig;
    use std::time::Duration;

    // Absent → None (disabled by default).
    let empty = R2eConfig::empty();
    assert_eq!(TokenCacheConfig::from_config(&empty).unwrap(), None);

    // TTL only → default max entries (10_000).
    let ttl_only = R2eConfig::from_yaml_str("security:\n  jwt:\n    token-cache-ttl: 30s\n").unwrap();
    let cfg = TokenCacheConfig::from_config(&ttl_only).unwrap().unwrap();
    assert_eq!(cfg.ttl(), Duration::from_secs(30));
    assert_eq!(cfg.max_entries(), 10_000);

    // Explicit TTL + max entries.
    let full = R2eConfig::from_yaml_str(
        "security:\n  jwt:\n    token-cache-ttl: 45\n    token-cache-max-entries: 512\n",
    )
    .unwrap();
    let sec = test_config().with_token_cache_from_config(&full).unwrap();
    assert_eq!(
        sec.token_cache,
        Some(TokenCacheConfig::new(Duration::from_secs(45), 512))
    );

    // Zero TTL or zero max-entries → disabled.
    let zero_ttl = R2eConfig::from_yaml_str("security:\n  jwt:\n    token-cache-ttl: 0s\n").unwrap();
    assert_eq!(TokenCacheConfig::from_config(&zero_ttl).unwrap(), None);
    let zero_cap = R2eConfig::from_yaml_str(
        "security:\n  jwt:\n    token-cache-ttl: 30s\n    token-cache-max-entries: 0\n",
    )
    .unwrap();
    assert_eq!(TokenCacheConfig::from_config(&zero_cap).unwrap(), None);
}
