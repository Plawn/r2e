//! External secret provider engine, generic HTTP/JSON provider, and
//! Infisical API v3 backend for R2E.
//!
//! # Architecture
//!
//! `r2e-secrets` is organized in three opt-in layers:
//!
//! 1. **Core engine** (always available, zero HTTP dependencies with
//!    `default-features = false`): [`SecretFetcher`], [`SecretCache`],
//!    [`PollingConfig`], and [`PollingSecretEngine`] implementing
//!    [`r2e_core::SecretSource`] with TTL caching, cache-bypassing on-demand
//!    `refresh()`, jittered polling, atomic `set_many` rotation, and
//!    `is_stale()` / `mark_healthy()` handling. Implement [`SecretFetcher`]
//!    to plug any custom vault (AWS Secrets Manager SDK, Vault KV, K8s, …).
//! 2. **HTTP transport & generic provider** (feature `http`, enabled by
//!    default): [`http::HttpAuth`], [`http::TokenExchanger`],
//!    [`http::TokenManager`] (proactive single-flight renewal + transparent
//!    `401` retry), and [`HttpJsonSecretProvider`].
//! 3. **Infisical API v3 backend** (feature `infisical`, enabled by default):
//!    [`InfisicalSecretProvider`] + [`InfisicalConfig`] (Universal Auth or
//!    static token, single-call batch fetch, single-secret on-demand refresh).

pub mod cache;
#[cfg(feature = "http")]
pub mod http;
#[cfg(feature = "infisical")]
pub mod infisical;
pub mod polling;
pub mod prelude;

pub use cache::SecretCache;
#[cfg(feature = "http")]
pub use http::{
    HttpAuth, HttpJsonSecretConfig, HttpJsonSecretProvider, TokenExchanger, TokenManager,
    TokenResponse,
};
#[cfg(feature = "infisical")]
pub use infisical::{InfisicalConfig, InfisicalSecretProvider};
pub use polling::{PollingConfig, PollingSecretEngine, SecretFetcher};
