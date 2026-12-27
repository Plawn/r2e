//! Embedded OAuth/JWT issuer plugin for R2E.
//!
//! Provides local RS256 access-token issuance without an external identity provider.
//! Install as a `Plugin` and `AuthenticatedUser` works out-of-the-box.
//!
//! Public clients can use the browser Authorization Code flow with mandatory
//! PKCE S256. This remains a focused OAuth access-token issuer rather than a
//! complete federated OpenID Provider: it does not issue ID tokens or provide
//! upstream SSO/federation.
//!
//! # Quick start
//!
//! ```ignore
//! use r2e::prelude::*;
//! use r2e::r2e_oidc::{OidcServer, InMemoryUserStore, OidcUser};
//!
//! let users = InMemoryUserStore::new()
//!     .add_user("alice", "password123", OidcUser {
//!         sub: "user-1".into(),
//!         email: Some("alice@example.com".into()),
//!         roles: vec!["admin".into()],
//!         ..Default::default()
//!     });
//!
//! let oidc = OidcServer::new()
//!     .enable_password_grant_for_development()
//!     .with_user_store(users);
//!
//! AppBuilder::new()
//!     .plugin(oidc)
//!     .build_state().await
//!     .register_controller::<UserController>()
//!     .serve("0.0.0.0:3000").await.unwrap();
//! ```
//!
//! # Hot-reload support
//!
//! With hot-reload (`r2e dev`), `main()` is re-executed on each code patch.
//! Using `OidcServer` directly would regenerate RSA keys every time, invalidating
//! all previously issued tokens.
//!
//! Call [`OidcServer::build()`] once in `setup()` to get an [`OidcRuntime`] — a
//! `Clone`-able handle that preserves keys and state across hot-reload cycles:
//!
//! ```ignore
//! // setup() — called once
//! let oidc = OidcServer::new()
//!     .enable_password_grant_for_development()
//!     .with_user_store(users)
//!     .build();
//!
//! // main(env) — called on each hot-patch
//! AppBuilder::new()
//!     .plugin(oidc.clone()) // same keys, same state
//!     .build_state().await
//! ```

pub mod client;
pub mod config;
pub mod error;
pub mod keys;
pub mod store;
pub mod token;

mod authorization;
mod handlers;
mod secret;
mod state;

use std::sync::Arc;

use r2e_core::http::routing::{get, post};
use r2e_core::http::Routes;
use r2e_core::plugin::{PluginBuildContext, PluginBuildError};
use r2e_core::Plugin;
use r2e_security::{JwtClaimsValidator, SecurityConfig};

pub use client::ClientRegistry;
pub use config::OidcServerConfig;
pub use error::OidcError;
pub use store::{InMemoryUserStore, OidcUser, StoreResult, UserStore, UserStoreError};

/// Embedded OAuth/JWT issuer plugin.
///
/// Generates RSA keys, provides `Arc<JwtClaimsValidator>` to the bean graph,
/// and exposes token, metadata, JWKS, and userinfo endpoints.
pub struct OidcServer {
    config: OidcServerConfig,
    user_store: Option<Box<dyn store::UserStoreErased>>,
    client_registry: ClientRegistry,
    signing_key_pem: Option<String>,
}

impl OidcServer {
    /// Create a new local token issuer with default configuration.
    ///
    /// Defaults: issuer = `http://localhost:3000`, audience = `r2e-app`, TTL = 3600s.
    pub fn new() -> Self {
        Self {
            config: OidcServerConfig::default(),
            user_store: None,
            client_registry: ClientRegistry::new(),
            signing_key_pem: None,
        }
    }

    /// Set the JWT issuer claim.
    pub fn issuer(mut self, issuer: impl Into<String>) -> Self {
        self.config.issuer = issuer.into();
        self
    }

    /// Set the JWT audience claim.
    pub fn audience(mut self, audience: impl Into<String>) -> Self {
        self.config.audience = audience.into();
        self
    }

    /// Set the token time-to-live in seconds.
    pub fn token_ttl(mut self, secs: u64) -> Self {
        self.config.token_ttl_secs = secs;
        self
    }

    /// Set the lifetime of one-time authorization codes (default 300s).
    pub fn authorization_code_ttl(mut self, secs: u64) -> Self {
        self.config.authorization_code_ttl_secs = secs;
        self
    }

    /// Set the base path for OIDC endpoints.
    pub fn base_path(mut self, path: impl Into<String>) -> Self {
        self.config.base_path = path.into();
        self
    }

    /// Set the key ID (`kid`) included in JWT headers and JWKS.
    pub fn key_id(mut self, kid: impl Into<String>) -> Self {
        self.config.kid = kid.into();
        self
    }

    /// Load the signing key from a PKCS#8 PEM private key.
    ///
    /// Persisting the key avoids invalidating every issued token on process
    /// restart. If no explicit `kid` is configured, one is derived from the
    /// public key.
    pub fn with_signing_key_pem(mut self, pem: impl Into<String>) -> Self {
        self.signing_key_pem = Some(pem.into());
        self
    }

    /// Explicitly enable the resource owner password credentials grant.
    ///
    /// This grant is intended for local development fixtures only.
    pub fn enable_password_grant_for_development(mut self) -> Self {
        self.config.password_grant_enabled = true;
        self
    }

    /// Restrict the scopes the development password grant may issue.
    ///
    /// Defaults to [`DEFAULT_USER_SCOPE`](token::DEFAULT_USER_SCOPE)
    /// (`openid profile email roles`). A `scope` parameter naming anything
    /// outside this set is rejected with `invalid_scope`; omitting `scope`
    /// grants the whole set. Client-bound grants use their client's own
    /// allowlist instead — see [`ClientRegistry::with_scopes`].
    pub fn password_grant_scopes(
        mut self,
        scopes: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        self.config.password_grant_scopes = scopes.into_iter().map(Into::into).collect();
        self
    }

    /// Limit concurrent Argon2 password/client-secret verifications.
    pub fn max_credential_verifications(mut self, max: usize) -> Self {
        self.config.max_credential_verifications = max;
        self
    }

    /// Set the user store (required).
    pub fn with_user_store(mut self, store: impl UserStore) -> Self {
        self.user_store = Some(Box::new(store));
        self
    }

    /// Set the client registry for `client_credentials` grant support.
    pub fn with_client_registry(mut self, registry: ClientRegistry) -> Self {
        self.client_registry = registry;
        self
    }
}

impl Default for OidcServer {
    fn default() -> Self {
        Self::new()
    }
}

impl OidcServer {
    /// Build the OIDC runtime, performing expensive one-time setup (RSA keygen,
    /// state construction). The returned `OidcRuntime` is `Clone` and can be
    /// reused across hot-reload cycles.
    pub fn build(self) -> OidcRuntime {
        self.try_build()
            .expect("invalid local token issuer configuration")
    }

    /// Build the runtime, returning configuration/key errors instead of panicking.
    pub fn try_build(self) -> Result<OidcRuntime, OidcError> {
        self.config.validate()?;
        let issuer = self.config.canonical_issuer();

        // 1. Generate RSA-2048 key pair.
        let key_pair = Arc::new(match &self.signing_key_pem {
            Some(pem) => keys::OidcKeyPair::from_pkcs8_pem(
                pem,
                (!self.config.kid.is_empty()).then_some(self.config.kid.as_str()),
            )?,
            None => keys::OidcKeyPair::generate(
                (!self.config.kid.is_empty()).then_some(self.config.kid.as_str()),
            )?,
        });

        // 2. Create JwtClaimsValidator with the public key.
        let security_config = SecurityConfig::new("local", &issuer, &self.config.audience);
        let decoding_key = key_pair.decoding_key();
        let claims_validator = Arc::new(JwtClaimsValidator::new_with_static_key(
            decoding_key,
            security_config,
        ));

        // 3. Build internal OIDC state.
        let user_store = self.user_store.ok_or_else(|| {
            OidcError::Configuration(
                "OidcServer: user store is required; call .with_user_store()".into(),
            )
        })?;
        let token_service =
            token::TokenService::new(key_pair.clone(), self.config.clone(), issuer.clone());
        let oidc_state = Arc::new(state::OidcState::new(
            key_pair,
            token_service,
            user_store,
            self.client_registry,
            self.config,
            issuer,
            claims_validator.clone(),
        )?);

        let base_path = oidc_state.config.base_path.clone();

        Ok(OidcRuntime {
            state: oidc_state,
            claims_validator,
            base_path,
        })
    }
}

/// Pre-built OIDC runtime holding all expensive state (RSA keys, user store,
/// client registry). `Clone`-able and reusable across hot-reload cycles.
///
/// # Usage
///
/// ```ignore
/// // setup() — once
/// let oidc = OidcServer::new()
///     .enable_password_grant_for_development()
///     .with_user_store(users)
///     .build();
///
/// // main(env) — hot-patched, called multiple times
/// AppBuilder::new()
///     .plugin(oidc.clone())
///     .build_state().await
/// ```
#[derive(Clone)]
pub struct OidcRuntime {
    state: Arc<state::OidcState>,
    claims_validator: Arc<JwtClaimsValidator>,
    base_path: String,
}

impl OidcRuntime {
    /// Return the local validator backed by this runtime's signing key.
    ///
    /// This is the zero-network bridge for protecting another in-process
    /// transport, such as `McpServer::with_token_validator`.
    pub fn claims_validator(&self) -> Arc<JwtClaimsValidator> {
        Arc::clone(&self.claims_validator)
    }
}

impl Plugin for OidcRuntime {
    type Provided = (Arc<JwtClaimsValidator>,);
    type Deps = ();
    type Config = ();
    type Controllers = ();

    async fn build(
        self,
        _deps: Self::Deps,
        _config: Option<Self::Config>,
        ctx: &mut PluginBuildContext,
    ) -> Result<Self::Provided, PluginBuildError> {
        let OidcRuntime {
            state,
            claims_validator,
            base_path,
        } = self;
        // Routes-stage mount: the issuer endpoints land inside the layer
        // stack (tracing, metrics, catch-panic) like controller routes do.
        ctx.after_routes(move |routes| routes.register_routes(oidc_routes(state, &base_path)));
        Ok((claims_validator,))
    }
}

impl Plugin for OidcServer {
    type Provided = (Arc<JwtClaimsValidator>,);
    type Deps = ();
    type Config = ();
    type Controllers = ();

    async fn build(
        self,
        deps: Self::Deps,
        config: Option<Self::Config>,
        ctx: &mut PluginBuildContext,
    ) -> Result<Self::Provided, PluginBuildError> {
        // Build the runtime, then delegate to its plugin `build` (fully
        // qualified: `OidcServer::build` is the inherent builder method).
        let runtime = self.try_build()?;
        Plugin::build(runtime, deps, config, ctx).await
    }
}

/// Build the OIDC Axum router.
fn oidc_routes(state: Arc<state::OidcState>, base_path: &str) -> Routes {
    let router = Routes::new()
        .route("/oauth/token", post(handlers::token_handler))
        .route(
            "/oauth/authorize",
            get(handlers::authorize_form_handler).post(handlers::authorize_handler),
        )
        .route(
            "/.well-known/openid-configuration",
            get(handlers::discovery_handler),
        )
        .route("/.well-known/jwks.json", get(handlers::jwks_handler))
        .route(
            "/userinfo",
            get(handlers::userinfo_handler).post(handlers::userinfo_handler),
        )
        .with_state(state);

    if base_path.is_empty() {
        router
    } else {
        Routes::new().nest(base_path, router)
    }
}

pub mod prelude {
    //! Re-exports of the most commonly used OIDC types.
    pub use crate::{InMemoryUserStore, OidcRuntime, OidcServer, OidcUser, UserStore};
}
