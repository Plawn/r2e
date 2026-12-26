use std::sync::Arc;

use r2e_core::http::header::{Parts, AUTHORIZATION};
use r2e_core::type_list::HasBean;
use r2e_core::web::extract::{FromRequestPartsVia, OptionalFromRequestPartsVia, ViaBean};
use r2e_core::{Rejection, StandardClaims};
use tracing::{debug, warn};

use crate::error::SecurityError;
use crate::identity::{AuthenticatedUser, IdentityBuilder};
use crate::jwt::{JwtClaimSet, JwtClaimsValidator, JwtValidator};

/// Extract a Bearer token from the Authorization header value.
pub fn extract_bearer_token(header_value: &str) -> Result<&str, SecurityError> {
    let (scheme, token) = header_value
        .split_once(' ')
        .ok_or(SecurityError::InvalidAuthScheme)?;
    if !scheme.eq_ignore_ascii_case("Bearer") {
        return Err(SecurityError::InvalidAuthScheme);
    }
    // Trim surrounding whitespace so e.g. "Bearer  <token>" (extra spaces) does
    // not leak into the token value.
    Ok(token.trim())
}

/// Extract the Bearer token from request headers.
///
/// Returns the raw token string without validation.
pub fn extract_bearer_token_from_parts(parts: &Parts) -> Result<&str, SecurityError> {
    let auth_header = parts.headers.get(AUTHORIZATION).ok_or_else(|| {
        warn!(uri = %parts.uri, "Missing Authorization header");
        SecurityError::MissingAuthHeader
    })?;

    let auth_value = auth_header
        .to_str()
        .map_err(|_| SecurityError::InvalidAuthScheme)?;

    extract_bearer_token(auth_value)
}

/// Extract and validate JWT claims from request parts.
///
/// This is the low-level extraction function that validates the JWT and returns
/// raw claims. Use this when implementing custom identity types that need
/// additional processing (e.g., database lookup).
///
/// # Example: Custom identity with database lookup
///
/// ```ignore
/// use r2e_security::{extract_jwt_claims, JwtClaimsValidator, AuthenticatedUser};
/// use r2e_core::http::extract::{FromRef, FromRequestParts};
///
/// pub struct DbUser {
///     pub claims: AuthenticatedUser,
///     pub profile: UserProfile,
/// }
///
/// impl<S> FromRequestParts<S> for DbUser
/// where
///     S: Send + Sync,
///     Arc<JwtClaimsValidator>: FromRef<S>,
///     SqlitePool: FromRef<S>,
/// {
///     type Rejection = r2e_core::Rejection;
///
///     async fn from_request_parts(
///         parts: &mut Parts,
///         state: &S,
///     ) -> Result<Self, Self::Rejection> {
///         // 1. Validate JWT and get claims (a failure keeps its
///         //    `WWW-Authenticate` challenge on the rejection)
///         let claims = extract_jwt_claims(parts, state).await?;
///         let sub = claims.sub.clone();
///
///         // 2. Build light identity from claims
///         let authenticated = AuthenticatedUser::from_claims(claims);
///
///         // 3. Database lookup (only for this identity type)
///         let pool = SqlitePool::from_ref(state);
///         let profile = sqlx::query_as!(UserProfile, "SELECT * FROM users WHERE sub = ?", sub)
///             .fetch_one(&pool)
///             .await
///             .map_err(|e| r2e_core::Rejection::internal(e.to_string()))?;
///
///         Ok(DbUser { claims: authenticated, profile })
///     }
/// }
/// ```
///
/// Now you can use both identity types in your controllers:
///
/// ```ignore
/// #[get("/light")]
/// async fn light(&self, user: AuthenticatedUser) -> Json<...> {
///     // No database round-trip
/// }
///
/// #[get("/full")]
/// async fn full(&self, user: DbUser) -> Json<...> {
///     // With database lookup
/// }
/// ```
pub async fn extract_jwt_claims<S, I>(
    parts: &Parts,
    state: &S,
) -> Result<StandardClaims, Rejection>
where
    S: HasBean<Arc<JwtClaimsValidator>, I> + Send + Sync,
{
    let token = extract_bearer_token_from_parts(parts)?;
    let validator: Arc<JwtClaimsValidator> = state.get_bean();

    let claims = validator.validate(token).await.map_err(|e| {
        warn!(uri = %parts.uri, error = %e, "JWT validation failed");
        Rejection::from(e)
    })?;

    debug!(uri = %parts.uri, "JWT claims extracted");
    Ok(claims)
}

/// Extract and validate JWT claims into a shared [`Arc<StandardClaims>`].
///
/// Like [`extract_jwt_claims`], honors [`JwtClaimsValidator`]'s opt-in token
/// cache; on cache hits it returns an `Arc::clone` without cloning the
/// [`StandardClaims`] fields or `extra` map.
pub async fn extract_jwt_claims_shared<S, I>(
    parts: &Parts,
    state: &S,
) -> Result<Arc<StandardClaims>, Rejection>
where
    S: HasBean<Arc<JwtClaimsValidator>, I> + Send + Sync,
{
    let token = extract_bearer_token_from_parts(parts)?;
    let validator: Arc<JwtClaimsValidator> = state.get_bean();

    let claims = validator.validate_shared(token).await.map_err(|e| {
        warn!(uri = %parts.uri, error = %e, "JWT validation failed");
        Rejection::from(e)
    })?;

    debug!(uri = %parts.uri, "JWT claims extracted (shared)");
    Ok(claims)
}

/// Extract, validate and deserialize JWT claims into an application claim set.
///
/// This is the generic counterpart of [`extract_jwt_claims`], for a claim set
/// of your own (or a fully dynamic `serde_json::Value`).
pub async fn extract_jwt_claims_as<S, I, C>(
    parts: &Parts,
    state: &S,
) -> Result<C, Rejection>
where
    S: HasBean<Arc<JwtClaimsValidator>, I> + Send + Sync,
    C: JwtClaimSet,
{
    let token = extract_bearer_token_from_parts(parts)?;
    let validator: Arc<JwtClaimsValidator> = state.get_bean();

    let claims = validator.validate_as(token).await.map_err(|e| {
        warn!(uri = %parts.uri, error = %e, "JWT validation failed");
        Rejection::from(e)
    })?;

    debug!(uri = %parts.uri, "JWT claims extracted");
    Ok(claims)
}

/// Extract and validate a JWT identity from request parts.
///
/// This is the shared extraction logic used by [`AuthenticatedUser`]'s
/// `FromRequestParts` implementation. Use it to implement `FromRequestParts`
/// for your own identity type backed by a custom [`IdentityBuilder`].
///
/// For custom identities that need additional processing (like database lookups),
/// prefer using [`extract_jwt_claims`] instead, which gives you access to raw
/// claims for custom handling.
///
/// # Example
///
/// ```ignore
/// impl<S> FromRequestParts<S> for MyUser
/// where
///     S: Send + Sync,
///     Arc<JwtValidator<MyIdentityBuilder>>: FromRef<S>,
/// {
///     type Rejection = r2e_core::Rejection;
///
///     async fn from_request_parts(
///         parts: &mut Parts,
///         state: &S,
///     ) -> Result<Self, Self::Rejection> {
///         extract_jwt_identity::<S, MyIdentityBuilder>(parts, state).await
///     }
/// }
/// ```
pub async fn extract_jwt_identity<S, B, I>(
    parts: &Parts,
    state: &S,
) -> Result<B::Identity, Rejection>
where
    S: HasBean<Arc<JwtValidator<B>>, I> + Send + Sync,
    B: IdentityBuilder + 'static,
{
    let token = extract_bearer_token_from_parts(parts)?;
    let validator: Arc<JwtValidator<B>> = state.get_bean();

    let identity = validator.validate(token).await.map_err(|e| {
        warn!(uri = %parts.uri, error = %e, "JWT validation failed");
        Rejection::from(e)
    })?;

    debug!(uri = %parts.uri, "Authenticated request");
    Ok(identity)
}

/// Request-extraction implementation for `AuthenticatedUser`.
///
/// This extracts the JWT from the `Authorization: Bearer <token>` header,
/// validates it using the `Arc<JwtClaimsValidator>` bean from the application
/// state, and returns an `AuthenticatedUser` on success.
///
/// The impl is written against R2E's [`FromRequestPartsVia`] rather than
/// axum's `FromRequestParts`: the validator is pulled from the state via a
/// [`HasBean`] bound whose index witness `I` must live in the trait generics
/// (E0207 forbids it on the impl) — it is parked in the [`ViaBean`] marker.
/// Generated controller code threads the marker invisibly; a missing
/// validator bean is a compile error at `register_controller()`.
impl<S, I> FromRequestPartsVia<S, ViaBean<I>> for AuthenticatedUser
where
    S: HasBean<Arc<JwtClaimsValidator>, I> + Send + Sync,
    I: Send + Sync,
{
    type Rejection = Rejection;

    async fn from_request_parts_via(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let claims = extract_jwt_claims(parts, state).await?;
        Ok(AuthenticatedUser::from_claims(claims))
    }
}

/// Optional extraction for `AuthenticatedUser`.
///
/// Enables `Option<AuthenticatedUser>` as an identity field or handler
/// parameter for endpoints that work both with and without authentication:
///
/// - No `Authorization` header → `Ok(None)`
/// - Valid JWT → `Ok(Some(user))`
/// - Invalid/expired JWT → `Err(Rejection)` (`Unauthenticated`, with its
///   `WWW-Authenticate: Bearer error="invalid_token"` challenge)
///
/// # Example
///
/// ```ignore
/// #[get("/whoami")]
/// async fn whoami(
///     &self,
///     #[inject(identity)] user: Option<AuthenticatedUser>,
/// ) -> Json<String> {
///     match user {
///         Some(u) => Json(format!("Hello, {}", u.sub())),
///         None => Json("Hello, anonymous".to_string()),
///     }
/// }
/// ```
impl<S, I> OptionalFromRequestPartsVia<S, ViaBean<I>> for AuthenticatedUser
where
    S: HasBean<Arc<JwtClaimsValidator>, I> + Send + Sync,
    I: Send + Sync,
{
    type Rejection = Rejection;

    async fn from_request_parts_via(
        parts: &mut Parts,
        state: &S,
    ) -> Result<Option<Self>, Self::Rejection> {
        if !parts.headers.contains_key(AUTHORIZATION) {
            return Ok(None);
        }

        let claims = extract_jwt_claims(parts, state).await?;
        Ok(Some(AuthenticatedUser::from_claims(claims)))
    }
}
