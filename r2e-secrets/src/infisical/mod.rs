//! First-class Infisical API v3 [`SecretProvider`](r2e_core::SecretProvider).
//!
//! Built directly on top of [`PollingSecretEngine`] and [`TokenManager`] from
//! this crate:
//! - Reads `infisical.*` (or a custom config prefix) from `application.yaml`
//!   during Phase 2 boot.
//! - Authenticates via **Universal Auth** (`POST /api/v1/auth/universal-auth/login`)
//!   with proactive single-flight token renewal + transparent `401` retry, or via
//!   a static Bearer `token`.
//! - Batch-fetches all secrets in a single call at boot and on each poll tick
//!   (`GET /api/v3/secrets/raw`), and fetches single secrets on demand for
//!   `LiveConfig::refresh()` (`GET /api/v3/secrets/raw/{name}`).

mod config;

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use r2e_core::config::{
    ConfigError, DisabledSecretSource, SecretProvider, SecretProviderContext, SecretSource,
    SecretString,
};
use serde::{Deserialize, Serialize};
use url::Url;

use crate::http::{
    build_http_client, load_ca_cert_pem, send_authed, HttpAuth, TokenExchanger, TokenManager,
    TokenResponse,
};
use crate::polling::{PollingConfig, PollingSecretEngine, SecretFetcher};

pub use config::InfisicalConfig;

const DEFAULT_PREFIX: &str = "infisical";
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);

/// Infisical API v3 [`SecretProvider`].
///
/// Register on `AppBuilder`:
/// ```ignore
/// AppBuilder::new()
///     .with_secret_provider(InfisicalSecretProvider::new())
///     .load_config::<AppConfig>()
///     .try_build_state()
///     .await?
/// ```
pub struct InfisicalSecretProvider {
    prefix: String,
    config_prefix: String,
    explicit_config: Option<InfisicalConfig>,
}

impl Default for InfisicalSecretProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl InfisicalSecretProvider {
    /// Create a provider handling `${infisical:<SECRET_NAME>}` and reading
    /// `infisical.*` from `application.yaml`.
    #[must_use]
    pub fn new() -> Self {
        Self {
            prefix: DEFAULT_PREFIX.to_string(),
            config_prefix: DEFAULT_PREFIX.to_string(),
            explicit_config: None,
        }
    }

    /// Customize the placeholder prefix (e.g. `"infisical-shared"` for a second
    /// Infisical project in the same application). Also updates the default
    /// YAML config section prefix unless [`config_prefix`](Self::config_prefix)
    /// is called separately.
    #[must_use]
    pub fn prefix(mut self, prefix: impl Into<String>) -> Self {
        let prefix = prefix.into();
        self.config_prefix = prefix.clone();
        self.prefix = prefix;
        self
    }

    /// Override the YAML section prefix read during Phase 2.
    #[must_use]
    pub fn config_prefix(mut self, config_prefix: impl Into<String>) -> Self {
        self.config_prefix = config_prefix.into();
        self
    }

    /// Supply [`InfisicalConfig`] programmatically instead of reading from YAML.
    #[must_use]
    pub fn with_config(mut self, config: InfisicalConfig) -> Self {
        self.explicit_config = Some(config);
        self
    }
}

impl SecretProvider for InfisicalSecretProvider {
    fn prefix(&self) -> &str {
        &self.prefix
    }

    fn build<'a>(
        self: Box<Self>,
        ctx: SecretProviderContext<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<Arc<dyn SecretSource>, ConfigError>> + Send + 'a>> {
        Box::pin(async move {
            // Check `<config_prefix>.enabled == false` BEFORE parsing required
            // fields (`url`, `project-id`, `environment`, credentials) so
            // `infisical.enabled: false` in `application-dev.yaml` works cleanly.
            if self.explicit_config.is_none()
                && ctx
                    .bootstrap_config
                    .try_get::<bool>(&format!("{}.enabled", self.config_prefix))
                    == Some(false)
            {
                tracing::info!(
                    secret.prefix = %self.prefix,
                    "Infisical secret provider disabled via configuration"
                );
                return Ok(Arc::new(DisabledSecretSource) as Arc<dyn SecretSource>);
            }
            let cfg = match self.explicit_config {
                Some(c) => c,
                None => ctx.section::<InfisicalConfig>(&self.config_prefix)?,
            };
            if !cfg.enabled {
                tracing::info!(
                    secret.prefix = %self.prefix,
                    "Infisical secret provider disabled via configuration"
                );
                return Ok(Arc::new(DisabledSecretSource) as Arc<dyn SecretSource>);
            }
            let base_url = Url::parse(cfg.url.trim_end_matches('/')).map_err(|e| {
                ConfigError::Load(format!(
                    "secret provider '{}': invalid infisical.url: {e}",
                    self.prefix
                ))
            })?;
            let ca_pem = load_ca_cert_pem(cfg.ca_cert_path.as_deref())?;
            let client =
                build_http_client(cfg.timeout.unwrap_or(DEFAULT_TIMEOUT), ca_pem.as_deref())?;
            let auth = build_infisical_auth(&self.prefix, &client, &base_url, &cfg)?;

            let fetcher = InfisicalFetcher {
                prefix: self.prefix,
                client,
                base_url,
                project_id: cfg.project_id,
                environment: cfg.environment,
                secret_path: cfg.secret_path,
                recursive: cfg.recursive,
                include_imports: cfg.include_imports,
                auth,
            };
            let polling = PollingConfig::default()
                .with_poll_interval(cfg.poll_interval)
                .with_cache_ttl(cfg.cache_ttl);
            Ok(Arc::new(PollingSecretEngine::new(fetcher, polling)) as Arc<dyn SecretSource>)
        })
    }
}

fn build_infisical_auth(
    prefix: &str,
    client: &reqwest::Client,
    base_url: &Url,
    cfg: &InfisicalConfig,
) -> Result<HttpAuth, ConfigError> {
    if let (Some(client_id), Some(client_secret)) = (&cfg.client_id, &cfg.client_secret) {
        let login_url = join_path(base_url, "/api/v1/auth/universal-auth/login")?;
        let exchanger = Arc::new(InfisicalUniversalAuth {
            prefix: prefix.to_string(),
            client: client.clone(),
            login_url,
            client_id: client_id.clone(),
            client_secret: client_secret.clone(),
        });
        return Ok(HttpAuth::Token(Arc::new(TokenManager::new(exchanger))));
    }
    if let Some(token) = &cfg.token {
        return Ok(HttpAuth::Bearer(token.clone()));
    }
    Err(ConfigError::Load(format!(
        "secret provider '{prefix}': configure either 'token' or both 'client-id' and 'client-secret'"
    )))
}

struct InfisicalUniversalAuth {
    prefix: String,
    client: reqwest::Client,
    login_url: Url,
    client_id: String,
    client_secret: SecretString,
}

#[derive(Serialize)]
struct UniversalAuthRequest<'a> {
    #[serde(rename = "clientId")]
    client_id: &'a str,
    #[serde(rename = "clientSecret")]
    client_secret: &'a str,
}

#[derive(Deserialize)]
struct UniversalAuthResponse {
    #[serde(rename = "accessToken")]
    access_token: SecretString,
    #[serde(rename = "expiresIn")]
    expires_in: u64,
}

impl TokenExchanger for InfisicalUniversalAuth {
    fn exchange<'a>(
        &'a self,
    ) -> Pin<Box<dyn Future<Output = Result<TokenResponse, ConfigError>> + Send + 'a>> {
        Box::pin(async move {
            let payload = UniversalAuthRequest {
                client_id: &self.client_id,
                client_secret: self.client_secret.expose_secret(),
            };
            let body = r2e_core::json::to_vec(&payload).map_err(|_| {
                ConfigError::Load(format!(
                    "secret provider '{}': failed to serialize Universal Auth payload",
                    self.prefix
                ))
            })?;
            let resp = self
                .client
                .post(self.login_url.clone())
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(body)
                .send()
                .await
                .map_err(|e| {
                    ConfigError::Load(format!(
                        "secret provider '{}': Universal Auth login request failed: {}",
                        self.prefix,
                        e.without_url()
                    ))
                })?;
            let status = resp.status();
            if !status.is_success() {
                return Err(ConfigError::Load(format!(
                    "secret provider '{}': Universal Auth login failed with HTTP {}",
                    self.prefix,
                    status.as_u16()
                )));
            }
            let bytes = resp.bytes().await.map_err(|e| {
                ConfigError::Load(format!(
                    "secret provider '{}': failed to read Universal Auth response: {}",
                    self.prefix,
                    e.without_url()
                ))
            })?;
            let parsed: UniversalAuthResponse =
                r2e_core::json::from_slice(&bytes).map_err(|_| {
                    ConfigError::Load(format!(
                        "secret provider '{}': invalid Universal Auth response JSON",
                        self.prefix
                    ))
                })?;
            Ok(TokenResponse {
                access_token: parsed.access_token,
                expires_in: Duration::from_secs(parsed.expires_in),
            })
        })
    }
}

struct InfisicalFetcher {
    prefix: String,
    client: reqwest::Client,
    base_url: Url,
    project_id: String,
    environment: String,
    secret_path: String,
    recursive: bool,
    include_imports: bool,
    auth: HttpAuth,
}

#[derive(Deserialize)]
struct SecretItem {
    #[serde(rename = "secretKey")]
    secret_key: String,
    #[serde(rename = "secretValue")]
    secret_value: SecretString,
}

#[derive(Deserialize)]
struct ListSecretsResponse {
    #[serde(default)]
    secrets: Vec<SecretItem>,
    #[serde(default)]
    imports: Vec<ImportedSecrets>,
}

#[derive(Deserialize)]
struct ImportedSecrets {
    #[serde(default)]
    secrets: Vec<SecretItem>,
}

#[derive(Deserialize)]
struct SingleSecretResponse {
    secret: SecretItem,
}

impl InfisicalFetcher {
    fn list_url(&self) -> Result<Url, ConfigError> {
        let mut url = join_path(&self.base_url, "/api/v3/secrets/raw")?;
        self.append_common_query(&mut url);
        if self.recursive {
            url.query_pairs_mut().append_pair("recursive", "true");
        }
        Ok(url)
    }

    fn single_url(&self, secret_name: &str) -> Result<Url, ConfigError> {
        let mut url = join_path(&self.base_url, "/api/v3/secrets/raw")?;
        url.path_segments_mut()
            .map_err(|()| {
                ConfigError::Load(format!(
                    "secret provider '{}': base URL cannot be a base",
                    self.prefix
                ))
            })?
            .push(secret_name);
        self.append_common_query(&mut url);
        Ok(url)
    }

    fn append_common_query(&self, url: &mut Url) {
        url.query_pairs_mut()
            .append_pair("workspaceId", &self.project_id)
            .append_pair("environment", &self.environment)
            .append_pair("secretPath", &self.secret_path)
            .append_pair(
                "include_imports",
                if self.include_imports { "true" } else { "false" },
            );
    }
}

impl SecretFetcher for InfisicalFetcher {
    fn fetch_one<'a>(
        &'a self,
        reference: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<SecretString, ConfigError>> + Send + 'a>> {
        Box::pin(async move {
            let url = self.single_url(reference)?;
            let resp = send_authed(&self.auth, || self.client.get(url.clone())).await?;
            let status = resp.status();
            if status == reqwest::StatusCode::NOT_FOUND {
                return Err(ConfigError::NotFound(format!("{}:{reference}", self.prefix)));
            }
            if !status.is_success() {
                return Err(ConfigError::Load(format!(
                    "secret provider '{}' returned HTTP {} for '{}'",
                    self.prefix,
                    status.as_u16(),
                    reference
                )));
            }
            let bytes = resp.bytes().await.map_err(|e| {
                ConfigError::Load(format!(
                    "secret provider '{}': failed to read response body: {}",
                    self.prefix,
                    e.without_url()
                ))
            })?;
            let parsed: SingleSecretResponse = r2e_core::json::from_slice(&bytes).map_err(|_| {
                ConfigError::Load(format!(
                    "secret provider '{}': invalid secret response JSON",
                    self.prefix
                ))
            })?;
            Ok(parsed.secret.secret_value)
        })
    }

    fn fetch_batch<'a>(
        &'a self,
        references: &'a [&'a str],
    ) -> Pin<Box<dyn Future<Output = Result<HashMap<String, SecretString>, ConfigError>> + Send + 'a>>
    {
        let requested: Vec<String> = references.iter().map(|r| (*r).to_string()).collect();
        Box::pin(async move {
            let url = self.list_url()?;
            let resp = send_authed(&self.auth, || self.client.get(url.clone())).await?;
            let status = resp.status();
            if !status.is_success() {
                return Err(ConfigError::Load(format!(
                    "secret provider '{}' list secrets returned HTTP {}",
                    self.prefix,
                    status.as_u16()
                )));
            }
            let bytes = resp.bytes().await.map_err(|e| {
                ConfigError::Load(format!(
                    "secret provider '{}': failed to read list response body: {}",
                    self.prefix,
                    e.without_url()
                ))
            })?;
            let parsed: ListSecretsResponse = r2e_core::json::from_slice(&bytes).map_err(|_| {
                ConfigError::Load(format!(
                    "secret provider '{}': invalid list secrets JSON",
                    self.prefix
                ))
            })?;

            // Imported secrets have lower precedence than direct folder secrets
            // (matching Infisical's override semantics).
            let mut all = HashMap::new();
            for import in parsed.imports {
                for item in import.secrets {
                    all.insert(item.secret_key, item.secret_value);
                }
            }
            for item in parsed.secrets {
                all.insert(item.secret_key, item.secret_value);
            }

            let mut out = HashMap::with_capacity(requested.len());
            for name in requested {
                if let Some(val) = all.remove(&name) {
                    out.insert(name, val);
                }
            }
            Ok(out)
        })
    }
}

fn join_path(base: &Url, suffix: &str) -> Result<Url, ConfigError> {
    let mut url = base.clone();
    let trimmed_base = url.path().trim_end_matches('/');
    let trimmed_suffix = suffix.trim_start_matches('/');
    let full = if trimmed_base.is_empty() {
        format!("/{trimmed_suffix}")
    } else {
        format!("{trimmed_base}/{trimmed_suffix}")
    };
    url.set_path(&full);
    Ok(url)
}
