use jsonwebtoken::Algorithm;

use crate::token_cache::TokenCacheConfig;

/// JWT signature algorithms accepted by default ([`SecurityConfig::new`]):
/// RS256, ES256 and PS256.
///
/// Asymmetric only: an HMAC (`HS*`) algorithm against a JWKS makes no sense
/// and allowing it by default would invite key-confusion attacks. Each
/// algorithm is still bound to its key family — a token is only checked
/// against a JWKS key whose `kty` matches its `alg` (RSA for RS256/PS256,
/// EC for ES256). Shared with `r2e-mcp`'s `mcp.auth.allowed-algorithms`
/// default.
pub const DEFAULT_ALLOWED_ALGORITHMS: [Algorithm; 3] =
    [Algorithm::RS256, Algorithm::ES256, Algorithm::PS256];

/// Security configuration for JWT validation and JWKS cache.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct SecurityConfig {
    /// URL of the JWKS endpoint (e.g., https://auth.example.com/.well-known/jwks.json)
    pub jwks_url: String,

    /// Expected issuer in the "iss" claim
    pub issuer: String,

    /// Accepted audiences for the "aud" claim (a token passes when its `aud`
    /// contains ANY of these — `jsonwebtoken` performs a membership test, so
    /// array-shaped `aud` values as sent by Keycloak/Auth0 work out of the
    /// box).
    pub audiences: Vec<String>,

    /// Validate the "aud" claim at all (default: `true`).
    ///
    /// Disable ONLY when the token deliberately carries no usable audience
    /// (e.g. opaque-token flows validated upstream) — an unchecked audience
    /// lets any token minted by the issuer for another service replay here.
    pub validate_audience: bool,

    /// Clock-skew leeway in seconds applied to `exp` and `nbf` (default: 0).
    ///
    /// Fresh tokens minted by a slightly-ahead IdP clock (common with
    /// containerised IdPs) fail `nbf` without a small leeway; 60 is a
    /// typical production value.
    pub leeway_secs: u64,

    /// JWKS cache TTL in seconds (default: 3600)
    pub jwks_cache_ttl_secs: u64,

    /// Maximum time in seconds that an expired cached key may still be used
    /// after the cache TTL elapses (default: 3600).
    ///
    /// Once this grace period expires, authentication fails closed until a
    /// successful JWKS refresh prevents revoked keys from remaining trusted
    /// indefinitely during an upstream outage.
    pub jwks_max_stale_secs: u64,

    /// Minimum interval between JWKS refresh attempts in seconds (default: 10)
    pub jwks_min_refresh_interval_secs: u64,

    /// Total timeout for a JWKS HTTP request in seconds (default: 10).
    /// Bounds how long request authentication can block on a slow JWKS endpoint.
    pub jwks_request_timeout_secs: u64,

    /// TCP connect timeout for a JWKS HTTP request in seconds (default: 5).
    pub jwks_connect_timeout_secs: u64,

    /// Maximum accepted size of a JWKS HTTP response body in bytes (default: 1 MiB).
    /// Protects against a compromised/hostile endpoint returning an unbounded body.
    pub jwks_max_response_bytes: u64,

    /// Allow fetching the JWKS over a non-HTTPS URL. Default: `false`.
    /// Enable only for local development — an `http://` JWKS URL lets a network
    /// MITM substitute signing keys and forge tokens.
    pub allow_insecure_jwks_url: bool,

    /// Allowed JWT algorithms. Tokens using other algorithms are rejected.
    /// Default: [`DEFAULT_ALLOWED_ALGORITHMS`] (RS256, ES256, PS256).
    pub allowed_algorithms: Vec<Algorithm>,

    /// Opt-in bounded cache of validated JWT claims (`None` = disabled).
    ///
    /// See [`TokenCacheConfig`] for security properties (SHA-256 keys,
    /// expiry clamped to `min(exp + leeway, now + ttl)`, bounded capacity).
    pub token_cache: Option<TokenCacheConfig>,
}

impl SecurityConfig {
    /// Create a new SecurityConfig with the given parameters and default cache TTL of 3600s.
    pub fn new(
        jwks_url: impl Into<String>,
        issuer: impl Into<String>,
        audience: impl Into<String>,
    ) -> Self {
        Self {
            jwks_url: jwks_url.into(),
            issuer: issuer.into(),
            audiences: vec![audience.into()],
            validate_audience: true,
            leeway_secs: 0,
            jwks_cache_ttl_secs: 3600,
            jwks_max_stale_secs: 3600,
            jwks_min_refresh_interval_secs: 10,
            jwks_request_timeout_secs: 10,
            jwks_connect_timeout_secs: 5,
            jwks_max_response_bytes: 1024 * 1024,
            allow_insecure_jwks_url: false,
            allowed_algorithms: DEFAULT_ALLOWED_ALGORITHMS.to_vec(),
            token_cache: None,
        }
    }

    /// The first accepted audience (compat accessor for the common
    /// single-audience configuration).
    pub fn audience(&self) -> &str {
        self.audiences.first().map(String::as_str).unwrap_or("")
    }

    /// Replace the accepted audiences (ANY match passes).
    pub fn with_audiences(mut self, audiences: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.audiences = audiences.into_iter().map(Into::into).collect();
        self
    }

    /// Disable `aud` validation. See [`SecurityConfig::validate_audience`]
    /// for why this is almost never what you want.
    pub fn skip_audience_validation(mut self) -> Self {
        self.validate_audience = false;
        self
    }

    /// Set the clock-skew leeway in seconds applied to `exp`/`nbf`.
    pub fn with_leeway(mut self, leeway_secs: u64) -> Self {
        self.leeway_secs = leeway_secs;
        self
    }

    /// Set the JWKS cache TTL in seconds.
    pub fn with_cache_ttl(mut self, ttl_secs: u64) -> Self {
        self.jwks_cache_ttl_secs = ttl_secs;
        self
    }

    /// Set the grace period during which an expired cached key may be used.
    pub fn with_max_stale(mut self, max_stale_secs: u64) -> Self {
        self.jwks_max_stale_secs = max_stale_secs;
        self
    }

    /// Set the minimum interval between JWKS refresh attempts.
    pub fn with_min_refresh_interval(mut self, interval_secs: u64) -> Self {
        self.jwks_min_refresh_interval_secs = interval_secs;
        self
    }

    /// Set the total timeout for JWKS HTTP requests.
    pub fn with_request_timeout(mut self, timeout_secs: u64) -> Self {
        self.jwks_request_timeout_secs = timeout_secs;
        self
    }

    /// Set the TCP connect timeout for JWKS HTTP requests.
    pub fn with_connect_timeout(mut self, timeout_secs: u64) -> Self {
        self.jwks_connect_timeout_secs = timeout_secs;
        self
    }

    /// Set the maximum accepted JWKS response body size in bytes.
    pub fn with_max_response_bytes(mut self, max_bytes: u64) -> Self {
        self.jwks_max_response_bytes = max_bytes;
        self
    }

    /// Allow fetching the JWKS over a non-HTTPS URL (local development only).
    pub fn allow_insecure_jwks_url(mut self) -> Self {
        self.allow_insecure_jwks_url = true;
        self
    }

    /// Set the allowed JWT algorithms. Empty lists will cause validation to fail.
    pub fn with_allowed_algorithms(
        mut self,
        algorithms: impl IntoIterator<Item = Algorithm>,
    ) -> Self {
        self.allowed_algorithms = algorithms.into_iter().collect();
        self
    }

    /// Convenience method to allow a single algorithm.
    pub fn with_allowed_algorithm(mut self, algorithm: Algorithm) -> Self {
        self.allowed_algorithms = vec![algorithm];
        self
    }

    /// Enable the opt-in bounded cache of validated JWT claims.
    ///
    /// Passing a disabled [`TokenCacheConfig`] (zero TTL or zero capacity)
    /// clears `token_cache` to `None`.
    pub fn with_token_cache(mut self, cache: TokenCacheConfig) -> Self {
        self.token_cache = cache.is_enabled().then_some(cache);
        self
    }

    /// Populate [`token_cache`](Self::token_cache) from `security.jwt.token-cache-ttl`
    /// and `security.jwt.token-cache-max-entries` in [`r2e_core::R2eConfig`].
    pub fn with_token_cache_from_config(
        mut self,
        config: &r2e_core::R2eConfig,
    ) -> Result<Self, r2e_core::ConfigError> {
        self.token_cache = TokenCacheConfig::from_config(config)?;
        Ok(self)
    }
}
