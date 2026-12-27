//! Identity helpers for gRPC calls.
//!
//! - **Declarative** — an `#[inject(identity)]` parameter or struct field on
//!   a `#[grpc_routes]` service. It follows the HTTP identity contract to
//!   the letter: the call is seen as request [`Parts`](r2e_core::http::Parts)
//!   (see [`head`](crate::head)), and the identity type is extracted through
//!   [`FromRequestPartsVia`](r2e_core::web::extract::FromRequestPartsVia)
//!   against the application state — `AuthenticatedUser` reads the
//!   `authorization` metadata (the same header) with the
//!   `Arc<JwtClaimsValidator>` bean, compile-checked at
//!   `register_grpc_service()`. There is no gRPC-specific identity trait.
//! - **Manual** — [`extract_jwt_claims_from_metadata`] /
//!   [`GrpcIdentityExtractor`] over any [`JwtClaimsValidatorLike`], for
//!   handlers that want the raw [`StandardClaims`] from a [`MetadataMap`].

use std::sync::Arc;

use r2e_core::http::header::{HeaderValue, WWW_AUTHENTICATE};
use r2e_core::{Rejection, RejectionKind, StandardClaims};
use tonic::metadata::MetadataMap;
use tonic::Status;

use crate::status::rejection_to_status;

/// **Removed.** gRPC identity goes through the HTTP contract now.
///
/// An `#[inject(identity)]` type on a `#[grpc_routes]` service is extracted
/// through [`FromRequestPartsVia`](r2e_core::web::extract::FromRequestPartsVia)
/// (or axum's `FromRequestParts`) from the call's request head, with the
/// application state — the validator is a bean. This empty trait is kept for
/// one release so an old `impl GrpcIdentity for …` fails to build pointing
/// at the migration guide, `docs/migration/grpc-identity.md`.
///
/// Its sealed supertrait has no impls, so any impl fails with an E0277
/// naming the page — even under `#[allow(deprecated)]`, where the
/// deprecation note is silenced.
#[deprecated(
    since = "0.10.0",
    note = "`GrpcIdentity` was removed: implement `FromRequestPartsVia` (or `FromRequestParts`) \
            for the identity type instead — the validator becomes a bean. \
            See docs/migration/grpc-identity.md"
)]
pub trait GrpcIdentity: sealed::__GrpcIdentityRemoved {}

mod sealed {
    /// Unsatisfiable on purpose: no type implements it, and it cannot be
    /// named outside this crate, so `impl GrpcIdentity for T` never builds.
    #[doc(hidden)]
    #[diagnostic::on_unimplemented(
        message = "`GrpcIdentity` was removed (r2e-grpc 0.10): implement `FromRequestPartsVia` / `FromRequestParts` for `{Self}` instead",
        note = "see docs/migration/grpc-identity.md"
    )]
    pub trait __GrpcIdentityRemoved {}
}

/// Extract and validate a JWT from gRPC metadata.
///
/// Looks for the `authorization` metadata key with a `Bearer ` prefix,
/// then validates the token using the provided `JwtClaimsValidator`.
///
/// Returns the validated [`StandardClaims`], or a gRPC `Status` projected from
/// the validator's rejection (carrying the RFC 6750 challenge as
/// `www-authenticate` metadata — bare `Bearer` when the call presented no
/// bearer token, `Bearer error="invalid_token"` when a token was refused, or
/// `Status::unavailable` when an upstream JWKS fetch failed).
pub async fn extract_jwt_claims_from_metadata<V: JwtClaimsValidatorLike>(
    metadata: &MetadataMap,
    validator: &V,
) -> Result<StandardClaims, Status> {
    let token = extract_bearer_token(metadata)?;
    validator.validate(token).await.map_err(|e| {
        if let Ok(status) = e.downcast::<Status>() {
            return *status;
        }
        tracing::debug!("gRPC JWT validation failed");
        rejection_to_status(
            Rejection::new(RejectionKind::Unauthenticated, "JWT validation failed")
                .header(WWW_AUTHENTICATE, HeaderValue::from_static(INVALID_TOKEN_CHALLENGE)),
        )
    })
}

/// `WWW-Authenticate` value of a 401 whose request presented no Bearer
/// credentials (RFC 6750 §3: no error code without a token).
const BEARER_CHALLENGE: &str = "Bearer";

/// `WWW-Authenticate` value of a 401 whose Bearer token was refused.
const INVALID_TOKEN_CHALLENGE: &str =
    r#"Bearer error="invalid_token", error_description="The access token is invalid""#;

fn unauthenticated(message: &'static str) -> Rejection {
    Rejection::new(RejectionKind::Unauthenticated, message)
        .header(WWW_AUTHENTICATE, HeaderValue::from_static(BEARER_CHALLENGE))
}

/// Extract the bearer token string from gRPC metadata as a typed
/// [`Rejection`] (`Unauthenticated` kind, with a `WWW-Authenticate: Bearer`
/// header) — the form a hand-written extractor over a [`MetadataMap`] uses.
///
/// Matches the `Bearer` scheme case-insensitively (RFC 9110 §11.1) and trims
/// surrounding whitespace, matching `r2e_security::extractor::extract_bearer_token`.
pub fn bearer_token(metadata: &MetadataMap) -> Result<&str, Rejection> {
    let auth_header = metadata
        .get("authorization")
        .ok_or_else(|| unauthenticated("Missing authorization metadata"))?;

    let auth_str = auth_header
        .to_str()
        .map_err(|_| unauthenticated("Invalid authorization metadata encoding"))?;

    let (scheme, token) = auth_str
        .split_once(' ')
        .ok_or_else(|| unauthenticated("Authorization must use Bearer scheme"))?;
    if !scheme.eq_ignore_ascii_case("Bearer") {
        return Err(unauthenticated("Authorization must use Bearer scheme"));
    }
    Ok(token.trim())
}

/// Extract the bearer token string from gRPC metadata.
///
/// Returns the token without the `Bearer ` prefix, or a
/// `Status::unauthenticated` ([`bearer_token`] projected by
/// [`rejection_to_status`]).
pub fn extract_bearer_token(metadata: &MetadataMap) -> Result<&str, Status> {
    bearer_token(metadata).map_err(rejection_to_status)
}

/// Trait abstracting JWT claims validation.
///
/// This allows the gRPC identity extraction to work with any validator
/// that can validate tokens and return [`StandardClaims`]. The primary
/// implementation is `r2e_security::JwtClaimsValidator` (behind
/// `r2e-security`'s `grpc` feature — on by default through `r2e`'s `grpc` +
/// `security` features); the trait also allows testing with mock validators.
pub trait JwtClaimsValidatorLike: Send + Sync {
    fn validate(
        &self,
        token: &str,
    ) -> impl std::future::Future<
        Output = Result<StandardClaims, Box<dyn std::error::Error + Send + Sync>>,
    > + Send;
}

/// Wrapper to use a gRPC identity extractor with any type that holds an
/// `Arc<JwtClaimsValidator>` in the app state.
///
/// This is used by generated code to extract identity from gRPC requests.
pub struct GrpcIdentityExtractor;

impl GrpcIdentityExtractor {
    /// Extract identity claims from gRPC metadata using a validator from the app state.
    ///
    /// The `validator` is typically obtained via `Arc<JwtClaimsValidator>::from_ref(state)`.
    pub async fn extract_claims<V: JwtClaimsValidatorLike>(
        metadata: &MetadataMap,
        validator: &V,
    ) -> Result<StandardClaims, Status> {
        extract_jwt_claims_from_metadata(metadata, validator).await
    }
}

/// Blanket implementation for `Arc<T>` where `T` implements `JwtClaimsValidatorLike`.
impl<T: JwtClaimsValidatorLike> JwtClaimsValidatorLike for Arc<T> {
    fn validate(
        &self,
        token: &str,
    ) -> impl std::future::Future<
        Output = Result<StandardClaims, Box<dyn std::error::Error + Send + Sync>>,
    > + Send {
        (**self).validate(token)
    }
}
