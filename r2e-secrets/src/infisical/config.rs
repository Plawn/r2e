use std::path::PathBuf;
use std::time::Duration;

use r2e_core::config::SecretString;
use r2e_core::prelude::ConfigProperties;

/// Configuration for [`InfisicalSecretProvider`](super::InfisicalSecretProvider),
/// read from `application.yaml` (default section: `infisical.*`).
///
/// ```yaml
/// infisical:
///   enabled: true
///   url: "https://app.infisical.com"
///   project-id: "proj_123"
///   environment: "${APP_ENV:prod}"
///   secret-path: "/"
///   recursive: false
///   client-id: "${INFISICAL_CLIENT_ID}"
///   client-secret: "${INFISICAL_CLIENT_SECRET}"
///   # or static token:
///   # token: "${INFISICAL_TOKEN}"
///   poll-interval: "30s"
///   timeout: "10s"
///   include-imports: true
///   ca-cert-path: "/etc/ssl/certs/internal-ca.pem"
/// ```
#[derive(ConfigProperties, Clone, Debug)]
pub struct InfisicalConfig {
    /// Set to `false` (e.g. in `application-dev.yaml`) to disable Infisical
    /// without requiring `url`, `project-id`, `environment`, or credentials.
    /// Disabled providers return [`r2e_core::DisabledSecretSource`]:
    /// placeholders with `:default` fall back cleanly while un-defaulted
    /// placeholders still fail fast.
    #[config(default = true)]
    pub enabled: bool,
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
    /// Whether to recursively list secrets in sub-folders (`recursive=true`, default `false`).
    #[config(default = false)]
    pub recursive: bool,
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
    /// Optional path to a custom CA certificate PEM file (for self-hosted instances).
    #[config(key = "ca-cert-path")]
    pub ca_cert_path: Option<PathBuf>,
}
