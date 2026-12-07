//! IdP-agnostic OAuth 2.1 resource-server layer for the MCP endpoint.
//!
//! Enabled by the presence of the `mcp.auth` config section (or
//! [`McpServer::with_auth`](crate::McpServer::with_auth)). Two keys are
//! enough for any OIDC IdP:
//!
//! ```yaml
//! server:
//!   public-url: https://api.example.com
//! mcp:
//!   auth:
//!     issuer: https://id.example.com/realms/acme
//!     public-client-id: mcp-public   # optional; enables the DCR shim
//! ```
//!
//! What that buys:
//! - RFC 9728 protected-resource metadata (`/.well-known/oauth-protected-resource`)
//!   so MCP clients (Claude, Inspector) discover the authorization server;
//! - bearer-token validation on every MCP request (`WWW-Authenticate`
//!   challenges per RFC 9110/6750, resource-bound audience per RFC 8707);
//! - a static Dynamic Client Registration shim for IdPs that block anonymous
//!   DCR (Keycloak, Google, Entra) — clients "register" and receive the
//!   pre-configured public client id;
//! - per-tool scope requirements (`#[tool(scopes = "...")]`) and `#[roles]`
//!   over the validated principal;
//! - optionally, HTTP Basic (`mcp.auth.basic`) — alone, for machine-to-machine
//!   deployments without an IdP, or next to OAuth ([`McpBasicAuthConfig`]).
//!
//! Module map: [`config`] (the `mcp.auth.*` section), [`discovery`] (OIDC
//! metadata probe + cache), [`validator`] ([`McpPrincipal`],
//! [`McpTokenValidator`] — an overridable bean), [`extract`] (the
//! `#[inject(identity)]` extractor for [`McpPrincipal`], marker
//! [`ViaMcpAuth`]), [`opaque`] (introspection /
//! userinfo backends for opaque tokens), [`authorizer`] ([`McpAuthorizer`],
//! the request check as a bean — for app routes next to `/mcp`),
//! [`layer`] (the tower layer),
//! [`wellknown`] (PRM), [`shim`] (DCR), [`tools`] (per-tool checks),
//! [`error`] (challenge building).

pub mod authorizer;
pub(crate) mod basic;
pub(crate) mod clients;
pub mod config;
pub mod discovery;
pub mod error;
pub mod extract;
pub mod layer;
pub mod opaque;
pub(crate) mod setup;
pub mod shim;
pub mod tools;
pub mod validator;
pub mod wellknown;

pub use authorizer::McpAuthorizer;
pub use config::{
    AudienceMode, DiscoveryMode, McpAuthConfig, McpBasicAuthConfig, McpPublicClientConfig,
    TokenValidationMode,
};
pub use discovery::{DiscoveryClient, OAuthServerMetadata};
pub use error::McpAuthError;
pub use extract::ViaMcpAuth;
pub use layer::McpAuthLayer;
pub use opaque::{IntrospectionBackend, UserinfoBackend};
pub use tools::ToolRequirements;
pub use validator::{McpPrincipal, McpTokenValidator, ScopePolicy, TokenValidatorBackend};
