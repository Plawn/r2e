use std::time::Duration;

use r2e_core::config::SecretString;
use r2e_core::prelude::ConfigProperties;

/// Configuration for [`InfisicalSecretProvider`](super::InfisicalSecretProvider),
/// read from `application.yaml` (default section: `infisical.*`).
///
/// ```yaml
/// infisical:
///   url: "https://app.infisical.com"
///   project-id: "proj_123"
///   environment: "${APP_ENV:prod}"
///   secret-path: "/"
///   client-id: "${INFISICAL_CLIENT_ID}"
///   client-secret: "${INFISICAL_CLIENT_SECRET}"
///   # or static token:
///   # token: "${INFISICAL_TOKEN}"
///   poll-interval: "30s"
///   timeout: "10s"
///   include-imports: true
/// ```
#[derive(ConfigProperties, Clone, Debug)]
pub struct InfisicalConfig {
    /// Base URL of the Infisical instance (e.g. `"https://app.infisical.com"`
    /// or self-hosted `"https://secrets.internal"`).
    pub url: String,
    /// Infisical project / workspace ID (`workspaceId` in API v3).
    #[config(key = "project-id")]
    pub project_id: String,
    /// Target environment slug (e.g. `"dev"`, `"staging"`, `"prod"`).
    pub environment: String,
    /// Secret folder path inside the environment (default: `"/"`).
    #[config(key = "secret-path", default = "/")]
    pub secret_path: String,
    /// Universal Auth machine identity client ID.
    #[config(key = "client-id")]
    pub client_id: Option<String>,
    /// Universal Auth machine identity client secret.
    #[config(key = "client-secret")]
    pub client_secret: Option<SecretString>,
    /// Static bearer / service token (alternative to Universal Auth).
    pub token: Option<SecretString>,
    /// Optional periodic polling interval for runtime secret rotation.
    #[config(key = "poll-interval")]
    pub poll_interval: Option<Duration>,
    /// HTTP request timeout (defaults to 10s).
    pub timeout: Option<Duration>,
    /// Optional in-memory cache TTL.
    #[config(key = "cache-ttl")]
    pub cache_ttl: Option<Duration>,
    /// Whether to include imported secrets (`include_imports=true`, default `true`).
    #[config(key = "include-imports", default = true)]
    pub include_imports: bool,
}
