use jsonwebtoken::Algorithm;
use r2e_security::config::SecurityConfig;

#[test]
fn config_new_required_fields() {
    let config = SecurityConfig::new(
        "https://auth.example.com/.well-known/jwks.json",
        "my-issuer",
        "my-audience",
    );
    assert_eq!(
        config.jwks_url,
        "https://auth.example.com/.well-known/jwks.json"
    );
    assert_eq!(config.issuer, "my-issuer");
    assert_eq!(config.audiences, vec!["my-audience".to_string()]);
    assert_eq!(config.audience(), "my-audience");
    assert!(config.validate_audience);
    assert_eq!(config.leeway_secs, 0);
    assert_eq!(config.jwks_cache_ttl_secs, 3600); // default
    assert_eq!(config.jwks_max_stale_secs, 3600); // default
    assert_eq!(config.jwks_min_refresh_interval_secs, 10); // default
    assert_eq!(
        config.allowed_algorithms,
        vec![Algorithm::RS256, Algorithm::ES256, Algorithm::PS256]
    ); // default
    assert_eq!(
        config.allowed_algorithms,
        r2e_security::DEFAULT_ALLOWED_ALGORITHMS.to_vec()
    );
}

#[test]
fn config_with_cache_ttl() {
    let config = SecurityConfig::new("url", "iss", "aud").with_cache_ttl(300);
    assert_eq!(config.jwks_cache_ttl_secs, 300);
}

#[test]
fn config_with_max_stale() {
    let config = SecurityConfig::new("url", "iss", "aud").with_max_stale(900);
    assert_eq!(config.jwks_max_stale_secs, 900);
}

#[test]
fn config_fields_accessible() {
    let config = SecurityConfig::new("u", "i", "a")
        .with_cache_ttl(60)
        .with_max_stale(30)
        .with_min_refresh_interval(5)
        .with_allowed_algorithm(Algorithm::HS256);
    // All fields are pub, verify they're accessible and cloneable
    let cloned = config.clone();
    assert_eq!(cloned.jwks_url, "u");
    assert_eq!(cloned.issuer, "i");
    assert_eq!(cloned.audience(), "a");
    assert_eq!(cloned.jwks_cache_ttl_secs, 60);
    assert_eq!(cloned.jwks_max_stale_secs, 30);
    assert_eq!(cloned.jwks_min_refresh_interval_secs, 5);
    assert_eq!(cloned.allowed_algorithms, vec![Algorithm::HS256]);
}
