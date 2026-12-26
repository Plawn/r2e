use std::sync::Arc;

use jsonwebtoken::{decode, decode_header, DecodingKey, Validation};
use r2e_core::StandardClaims;
use serde::de::DeserializeOwned;
use tracing::{debug, warn};

use crate::config::SecurityConfig;
use crate::error::{msg, SecurityError};
use crate::identity::{DefaultIdentityBuilder, IdentityBuilder, IdentityBuilderWith};
use crate::jwks::JwksCache;
use crate::openid::RoleExtractor;
use crate::token_cache::{TokenCache, TokenCacheConfig};

/// Source of decoding keys: either a JWKS cache or a static key for testing.
enum KeySource {
    Jwks(Arc<JwksCache>),
    Static(Arc<DecodingKey>),
}

/// A deserializable JWT claim set that exposes its subject for validation.
///
/// Implement this trait on application-specific claim structs to deserialize
/// directly into a typed representation with [`JwtClaimsValidator::validate_as`].
///
/// [`StandardClaims`] is the default claim set. [`serde_json::Value`] also
/// implements the trait, as the escape hatch for fully dynamic claim handling
/// (`validator.validate_as::<serde_json::Value>(token)`).
pub trait JwtClaimSet: DeserializeOwned + Send {
    /// Return the JWT subject (`sub`) when present.
    fn subject(&self) -> Option<&str>;
}

impl JwtClaimSet for StandardClaims {
    fn subject(&self) -> Option<&str> {
        // `sub` is `#[serde(default)]`, so an absent subject deserializes to
        // the empty string; report it as absent so validation rejects it.
        Some(self.sub.as_str()).filter(|s| !s.is_empty())
    }
}

impl JwtClaimSet for serde_json::Value {
    fn subject(&self) -> Option<&str> {
        self.get("sub").and_then(serde_json::Value::as_str)
    }
}

/// Low-level JWT claims validator.
///
/// Validates JWT tokens and returns raw claims without building an identity.
/// Use this when you need to implement custom identity extraction logic,
/// or when you want multiple identity types backed by the same validator.
///
/// For most use cases, prefer [`JwtValidator`] which combines validation
/// with identity building.
///
/// # Example
///
/// ```ignore
/// // Validate and get the typed claims
/// let claims = claims_validator.validate(token).await?;
/// let sub = claims.sub.clone();
///
/// // Build different identity types from the same claims
/// let light_user = AuthenticatedUser::from_claims(claims.clone());
/// let full_user = db_lookup(&sub, &pool).await?;
/// ```
pub struct JwtClaimsValidator {
    key_source: KeySource,
    config: SecurityConfig,
    /// One prepared [`Validation`] per allowed algorithm, built once at
    /// construction.
    ///
    /// `Validation` owns three `HashSet<String>`s (required claims, issuers,
    /// audiences) plus a `Vec<Algorithm>`, so cloning it per request — which is
    /// what every authenticated HTTP, gRPC and MCP call used to do, purely to
    /// overwrite `algorithms` — costs a handful of heap allocations on the hot
    /// path. The allow-list is small and fixed, so the narrowed variants are
    /// materialized up front and borrowed per validation instead.
    validations: Vec<(jsonwebtoken::Algorithm, Validation)>,
    /// Optional bounded cache of validated [`StandardClaims`], keyed by the
    /// SHA-256 digest of the raw bearer token. Disabled (`None`) by default.
    token_cache: Option<TokenCache>,
}

impl JwtClaimsValidator {
    /// Build the per-algorithm [`Validation`] table.
    ///
    /// jsonwebtoken rejects any `Validation` whose algorithm list mixes key
    /// families (RSA + EC) once the key is known, so each entry is narrowed to
    /// exactly one algorithm — the same narrowing the request path used to do
    /// by cloning and mutating.
    fn build_validations(config: &SecurityConfig) -> Vec<(jsonwebtoken::Algorithm, Validation)> {
        config
            .allowed_algorithms
            .iter()
            .map(|&algorithm| {
                let mut validation = Self::build_validation(config);
                validation.algorithms = vec![algorithm];
                (algorithm, validation)
            })
            .collect()
    }

    fn build_validation(config: &SecurityConfig) -> Validation {
        // `algorithms` is replaced below, so this fallback is only needed to
        // construct a Validation when the configured allow-list is empty.
        let mut validation = Validation::new(
            config
                .allowed_algorithms
                .first()
                .copied()
                .unwrap_or(jsonwebtoken::Algorithm::RS256),
        );
        validation.algorithms = config.allowed_algorithms.clone();
        validation.set_issuer(&[&config.issuer]);
        if config.validate_audience {
            validation.set_audience(&config.audiences);
            validation.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
        } else {
            validation.validate_aud = false;
            validation.set_required_spec_claims(&["exp", "iss", "sub"]);
        }
        validation.validate_exp = true;
        validation.validate_nbf = true;
        validation.leeway = config.leeway_secs;
        validation
    }

    /// Create a new validator backed by a JWKS cache.
    pub fn new(jwks: Arc<JwksCache>, config: SecurityConfig) -> Self {
        let validations = Self::build_validations(&config);
        let token_cache = config.token_cache.and_then(TokenCache::new);
        Self {
            key_source: KeySource::Jwks(jwks),
            config,
            validations,
            token_cache,
        }
    }

    /// Create a new validator with a static decoding key (useful for testing).
    pub fn new_with_static_key(key: DecodingKey, config: SecurityConfig) -> Self {
        let validations = Self::build_validations(&config);
        let token_cache = config.token_cache.and_then(TokenCache::new);
        Self {
            key_source: KeySource::Static(Arc::new(key)),
            config,
            validations,
            token_cache,
        }
    }

    /// Enable the opt-in bounded cache of validated JWT claims.
    ///
    /// Repeated validations of the same bearer token via [`validate`](Self::validate)
    /// or [`validate_shared`](Self::validate_shared) skip signature verification
    /// and JSON deserialization until `min(token.exp + leeway, now + ttl)`.
    /// Passing a disabled [`TokenCacheConfig`] (zero `ttl` or zero `max_entries`)
    /// leaves caching disabled.
    #[must_use]
    pub fn with_token_cache(mut self, config: TokenCacheConfig) -> Self {
        self.config.token_cache = config.is_enabled().then_some(config);
        self.token_cache = TokenCache::new(config);
        self
    }

    /// Clear all cached validated JWTs (a no-op when the token cache is disabled).
    pub fn clear_token_cache(&self) {
        if let Some(cache) = &self.token_cache {
            cache.clear();
        }
    }

    /// Number of entries currently held in the validated-token cache (0 when disabled).
    #[doc(hidden)]
    pub fn token_cache_len(&self) -> usize {
        self.token_cache.as_ref().map_or(0, TokenCache::len)
    }

    /// Returns the security configuration.
    pub fn config(&self) -> &SecurityConfig {
        &self.config
    }

    /// Validate a JWT token and return the raw claims.
    ///
    /// This performs:
    /// 1. Header decoding to extract `kid` and algorithm
    /// 2. Key retrieval (from JWKS cache or static key)
    /// 3. Signature validation
    /// 4. Standard claims validation (iss, aud, exp, nbf)
    /// 5. Subject presence: the token is rejected if it has no non-empty `sub` claim
    ///
    /// Returns the validated claims as a typed [`StandardClaims`]. For a claim
    /// set of your own (or a fully dynamic `serde_json::Value`), use
    /// [`validate_as`](Self::validate_as).
    pub async fn validate(&self, token: &str) -> Result<StandardClaims, SecurityError> {
        if self.token_cache.is_some() {
            return self.validate_shared(token).await.map(|arc| (*arc).clone());
        }
        self.validate_as(token).await
    }

    /// Validate a JWT token and return shared [`StandardClaims`] behind an `Arc`.
    ///
    /// When [`with_token_cache`](Self::with_token_cache) is enabled, cache hits
    /// return an `Arc::clone` without re-verifying the signature or cloning the
    /// claims tree.
    pub async fn validate_shared(&self, token: &str) -> Result<Arc<StandardClaims>, SecurityError> {
        if let Some(cache) = &self.token_cache {
            let key = TokenCache::key(token);
            if let Some(claims) = cache.get(&key) {
                return Ok(claims);
            }
            let claims = Arc::new(self.validate_as::<StandardClaims>(token).await?);
            cache.insert(key, Arc::clone(&claims), self.config.leeway_secs);
            return Ok(claims);
        }
        Ok(Arc::new(self.validate_as::<StandardClaims>(token).await?))
    }

    /// Validate a JWT token and deserialize it into an application claim set.
    ///
    /// Signature, algorithm, issuer, audience, expiry and subject validation
    /// are identical to [`validate`](Self::validate). The token payload is
    /// deserialized straight into `C`, with no intermediate JSON tree.
    pub async fn validate_as<C: JwtClaimSet>(&self, token: &str) -> Result<C, SecurityError> {
        // Step 1: Decode header to get kid and algorithm
        let header = decode_header(token)
            .map_err(|e| SecurityError::InvalidToken(format!("{}{e}", msg::HEADER)))?;

        let algorithm = header.alg;
        debug!(?algorithm, kid = ?header.kid, "Decoded JWT header");

        if self.config.allowed_algorithms.is_empty() {
            return Err(SecurityError::ValidationFailed(format!(
                "{}no allowed JWT algorithms configured",
                msg::ALGORITHM
            )));
        }

        if !self.config.allowed_algorithms.contains(&algorithm) {
            return Err(SecurityError::ValidationFailed(format!(
                "{}{algorithm:?}",
                msg::ALGORITHM
            )));
        }

        // Step 2: Get the decoding key
        let decoding_key = match &self.key_source {
            KeySource::Static(key) => Arc::clone(key),
            KeySource::Jwks(jwks) => {
                let kid = header
                    .kid
                    .as_deref()
                    .ok_or_else(|| SecurityError::InvalidToken(msg::MISSING_KID.into()))?;
                jwks.get_shared_key(kid, algorithm).await?
            }
        };

        // Step 3: Decode and validate the token using the parameters prepared
        // once when the validator was constructed, already narrowed to this
        // algorithm. The allow-list check above guarantees the entry exists.
        let validation = self
            .validations
            .iter()
            .find(|(candidate, _)| *candidate == algorithm)
            .map(|(_, validation)| validation)
            .ok_or_else(|| {
                SecurityError::ValidationFailed(format!("{}{algorithm:?}", msg::ALGORITHM))
            })?;
        let token_data = decode::<C>(token, &decoding_key, validation).map_err(|e| {
            let err = match e.kind() {
                jsonwebtoken::errors::ErrorKind::ExpiredSignature => SecurityError::TokenExpired,
                jsonwebtoken::errors::ErrorKind::InvalidIssuer => {
                    SecurityError::ValidationFailed("Invalid issuer".into())
                }
                jsonwebtoken::errors::ErrorKind::InvalidAudience => {
                    SecurityError::ValidationFailed("Invalid audience".into())
                }
                jsonwebtoken::errors::ErrorKind::MissingRequiredClaim(claim) => {
                    SecurityError::ValidationFailed(format!("Missing required claim: {claim}"))
                }
                jsonwebtoken::errors::ErrorKind::InvalidSignature => {
                    SecurityError::InvalidToken(msg::SIGNATURE.into())
                }
                jsonwebtoken::errors::ErrorKind::ImmatureSignature => {
                    SecurityError::InvalidToken(msg::NOT_YET_VALID.into())
                }
                jsonwebtoken::errors::ErrorKind::InvalidSubject => {
                    SecurityError::InvalidToken(msg::SUBJECT.into())
                }
                _ => SecurityError::InvalidToken(e.to_string()),
            };
            warn!(error = %err, "JWT claim validation failed");
            err
        })?;

        // A token must identify its subject. Without a non-empty `sub`, any
        // authorization keyed on the user identity would operate on an empty or
        // ambiguous identifier, so reject it outright.
        let sub = token_data
            .claims
            .subject()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                warn!("JWT rejected: missing or empty 'sub' (subject) claim");
                SecurityError::ValidationFailed("Token has no 'sub' (subject) claim".into())
            })?;

        debug!(sub = %sub, "JWT validated");
        Ok(token_data.claims)
    }

    /// Create a full [`JwtValidator`] by combining this claims validator
    /// with an identity builder.
    ///
    /// # Example
    ///
    /// ```ignore
    /// let claims_validator = JwtClaimsValidator::new(jwks, config);
    ///
    /// // Create validators for different identity types
    /// let light_validator = claims_validator.with_identity_builder(DefaultIdentityBuilder::default());
    /// let custom_validator = claims_validator.with_identity_builder(MyIdentityBuilder::new(pool));
    /// ```
    pub fn with_identity_builder<B: IdentityBuilder>(self, builder: B) -> JwtValidator<B> {
        JwtValidator {
            claims_validator: Arc::new(self),
            identity_builder: builder,
        }
    }

    /// Create a full [`JwtValidator`] with a custom role extractor.
    ///
    /// This is a convenience method that creates an [`IdentityBuilderWith`]
    /// using the provided role extractor.
    pub fn with_role_extractor<R: RoleExtractor>(
        self,
        extractor: R,
    ) -> JwtValidator<IdentityBuilderWith<R>> {
        self.with_identity_builder(IdentityBuilderWith::new(extractor))
    }
}

/// JWT token validator with identity building.
///
/// Validates JWT tokens and builds an identity using the configured
/// [`IdentityBuilder`]. This is the main entry point for JWT authentication.
///
/// # Multiple identity types
///
/// If you need different identity types for different endpoints (e.g., a light
/// `AuthenticatedUser` for most endpoints and a full `DbUser` with database
/// lookup for others), use [`JwtClaimsValidator`] directly and implement
/// custom `FromRequestParts` extractors.
///
/// # Example
///
/// ```ignore
/// // Default: produces AuthenticatedUser
/// let validator = JwtValidator::new(jwks, config);
///
/// // Custom identity builder
/// let validator = JwtValidator::from_jwks(jwks, config, MyIdentityBuilder::new());
/// ```
pub struct JwtValidator<B: IdentityBuilder = DefaultIdentityBuilder> {
    claims_validator: Arc<JwtClaimsValidator>,
    identity_builder: B,
}

impl JwtValidator {
    /// Create a new JwtValidator backed by a JWKS cache.
    ///
    /// Uses the default identity builder which produces [`AuthenticatedUser`](crate::AuthenticatedUser).
    pub fn new(jwks: Arc<JwksCache>, config: SecurityConfig) -> Self {
        JwtClaimsValidator::new(jwks, config)
            .with_identity_builder(DefaultIdentityBuilder::default())
    }

    /// Create a new JwtValidator with a static decoding key (useful for testing).
    pub fn new_with_static_key(key: DecodingKey, config: SecurityConfig) -> Self {
        JwtClaimsValidator::new_with_static_key(key, config)
            .with_identity_builder(DefaultIdentityBuilder::default())
    }
}

impl<B: IdentityBuilder> JwtValidator<B> {
    /// Create a JwtValidator backed by a JWKS cache with a custom identity builder.
    pub fn from_jwks(jwks: Arc<JwksCache>, config: SecurityConfig, identity_builder: B) -> Self {
        JwtClaimsValidator::new(jwks, config).with_identity_builder(identity_builder)
    }

    /// Create a JwtValidator with a static decoding key and a custom identity builder.
    pub fn from_static_key(key: DecodingKey, config: SecurityConfig, identity_builder: B) -> Self {
        JwtClaimsValidator::new_with_static_key(key, config).with_identity_builder(identity_builder)
    }

    /// Returns a reference to the underlying claims validator.
    ///
    /// Use this to share the same JWT validation logic across multiple
    /// identity types.
    pub fn claims_validator(&self) -> &Arc<JwtClaimsValidator> {
        &self.claims_validator
    }

    /// Returns the security configuration.
    pub fn config(&self) -> &SecurityConfig {
        self.claims_validator.config()
    }

    /// Validate a JWT token and return the identity on success.
    pub async fn validate(&self, token: &str) -> Result<B::Identity, SecurityError> {
        let claims = self.claims_validator.validate(token).await?;
        self.identity_builder.build(claims).await
    }

    /// Validate a JWT token and return raw claims without building an identity.
    ///
    /// This is useful when you need the claims for custom processing
    /// in addition to or instead of the built identity.
    pub async fn validate_claims(&self, token: &str) -> Result<StandardClaims, SecurityError> {
        self.claims_validator.validate(token).await
    }
}
