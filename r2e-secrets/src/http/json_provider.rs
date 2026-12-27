use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use r2e_core::config::{
    ConfigError, DisabledSecretSource, SecretProvider, SecretProviderContext, SecretSource,
    SecretString,
};
use r2e_core::prelude::ConfigProperties;

use crate::http::auth::{build_http_client, load_ca_cert_pem, send_authed, HttpAuth};
use crate::polling::{PollingConfig, PollingSecretEngine, SecretFetcher};

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);

/// Configuration for [`HttpJsonSecretProvider`], read from `application.yaml`
/// under the provider's config prefix (defaults to the placeholder prefix, e.g. `http.*`).
///
/// ```yaml
/// http:
///   url: "https://vault.internal/v1/secret/data/prod"
///   mode: "bulk"              # "bulk" (default) or "per-key"
///   data-path: "data.data"    # optional dotted path or JSON Pointer ("/data/data")
///   bearer-token: "${VAULT_TOKEN}"
///   poll-interval: "30s"
///   timeout: "10s"
/// ```
#[derive(ConfigProperties, Clone, Debug)]
pub struct HttpJsonSecretConfig {
    /// Set to `false` (e.g. in `application-dev.yaml`) to disable this provider
    /// without requiring `url` or auth credentials. Disabled providers return
    /// [`DisabledSecretSource`]: placeholders with `:default` fall back cleanly
    /// while un-defaulted placeholders still fail fast.
    #[config(default = true)]
    pub enabled: bool,
    /// Endpoint URL (`bulk` mode) or base URL / template containing `{key}` (`per-key` mode).
    pub url: String,
    /// `"bulk"` (1 request returning a JSON object of key→value pairs) or
    /// `"per-key"` (1 request per secret ref).
    #[config(default = "bulk")]
    pub mode: String,
    /// Optional dotted path (e.g. `"data.data"`) or JSON Pointer (e.g. `"/data/data"`)
    /// pointing to the map (`bulk`) or scalar value (`per-key`).
    #[config(key = "data-path")]
    pub data_path: Option<String>,
    /// Static bearer token (`Authorization: Bearer <token>`).
    #[config(key = "bearer-token")]
    pub bearer_token: Option<SecretString>,
    /// Custom authentication header name (e.g. `"X-Vault-Token"` or `"X-Api-Key"`).
    #[config(key = "auth-header-name")]
    pub auth_header_name: Option<String>,
    /// Custom authentication header value (paired with `auth-header-name`).
    #[config(key = "auth-header-value")]
    pub auth_header_value: Option<SecretString>,
    /// Optional periodic polling interval for runtime secret rotation.
    #[config(key = "poll-interval")]
    pub poll_interval: Option<Duration>,
    /// HTTP request timeout (defaults to 10s).
    pub timeout: Option<Duration>,
    /// Optional in-memory cache TTL.
    #[config(key = "cache-ttl")]
    pub cache_ttl: Option<Duration>,
    /// Optional path to a custom CA certificate PEM file (e.g. corporate PKI).
    #[config(key = "ca-cert-path")]
    pub ca_cert_path: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FetchMode {
    Bulk,
    PerKey,
}

/// Generic HTTP/JSON [`SecretProvider`] supporting both single-call bulk JSON
/// endpoints (e.g. HashiCorp Vault KV v2 `data.data`, internal JSON vaults) and
/// per-key REST endpoints.
pub struct HttpJsonSecretProvider {
    prefix: String,
    config_prefix: String,
    explicit_config: Option<HttpJsonSecretConfig>,
    explicit_auth: Option<HttpAuth>,
}

impl Default for HttpJsonSecretProvider {
    fn default() -> Self {
        Self::new("http")
    }
}

impl HttpJsonSecretProvider {
    /// Create a provider handling `${<prefix>:<ref>}` and reading its YAML
    /// config from `<prefix>.*`.
    #[must_use]
    pub fn new(prefix: impl Into<String>) -> Self {
        let prefix = prefix.into();
        Self {
            config_prefix: prefix.clone(),
            prefix,
            explicit_config: None,
            explicit_auth: None,
        }
    }

    /// Override the YAML section prefix read during Phase 2.
    #[must_use]
    pub fn config_prefix(mut self, config_prefix: impl Into<String>) -> Self {
        self.config_prefix = config_prefix.into();
        self
    }

    /// Supply configuration programmatically instead of reading from YAML.
    #[must_use]
    pub fn with_config(mut self, config: HttpJsonSecretConfig) -> Self {
        self.explicit_config = Some(config);
        self
    }

    /// Override the HTTP authentication strategy (e.g. a custom [`TokenManager`](crate::http::TokenManager)).
    #[must_use]
    pub fn with_auth(mut self, auth: HttpAuth) -> Self {
        self.explicit_auth = Some(auth);
        self
    }
}

impl SecretProvider for HttpJsonSecretProvider {
    fn prefix(&self) -> &str {
        &self.prefix
    }

    fn build<'a>(
        self: Box<Self>,
        ctx: SecretProviderContext<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<Arc<dyn SecretSource>, ConfigError>> + Send + 'a>> {
        Box::pin(async move {
            // Check `<config_prefix>.enabled == false` BEFORE parsing required
            // fields (like `url`) so `enabled: false` in `application-dev.yaml`
            // works without dummy credentials or endpoints.
            if self.explicit_config.is_none()
                && ctx
                    .bootstrap_config
                    .try_get::<bool>(&format!("{}.enabled", self.config_prefix))
                    == Some(false)
            {
                tracing::info!(
                    secret.prefix = %self.prefix,
                    "HTTP/JSON secret provider disabled via configuration"
                );
                return Ok(Arc::new(DisabledSecretSource) as Arc<dyn SecretSource>);
            }
            let cfg = match self.explicit_config {
                Some(c) => c,
                None => ctx.section::<HttpJsonSecretConfig>(&self.config_prefix)?,
            };
            if !cfg.enabled {
                tracing::info!(
                    secret.prefix = %self.prefix,
                    "HTTP/JSON secret provider disabled via configuration"
                );
                return Ok(Arc::new(DisabledSecretSource) as Arc<dyn SecretSource>);
            }
            let mode = match cfg.mode.to_ascii_lowercase().as_str() {
                "bulk" => FetchMode::Bulk,
                "per-key" | "per_key" => FetchMode::PerKey,
                other => {
                    return Err(ConfigError::Load(format!(
                        "secret provider '{}': unsupported mode '{}' (expected 'bulk' or 'per-key')",
                        self.prefix, other
                    )));
                }
            };
            let auth = match self.explicit_auth {
                Some(a) => a,
                None => resolve_auth(&self.prefix, &cfg)?,
            };
            let ca_pem = load_ca_cert_pem(cfg.ca_cert_path.as_deref())?;
            let client =
                build_http_client(cfg.timeout.unwrap_or(DEFAULT_TIMEOUT), ca_pem.as_deref())?;
            let fetcher = HttpJsonFetcher {
                prefix: self.prefix,
                client,
                url: cfg.url,
                mode,
                data_path: cfg.data_path,
                auth,
            };
            let polling = PollingConfig::default()
                .with_poll_interval(cfg.poll_interval)
                .with_cache_ttl(cfg.cache_ttl);
            Ok(Arc::new(PollingSecretEngine::new(fetcher, polling)) as Arc<dyn SecretSource>)
        })
    }
}

fn resolve_auth(prefix: &str, cfg: &HttpJsonSecretConfig) -> Result<HttpAuth, ConfigError> {
    if let Some(token) = &cfg.bearer_token {
        return Ok(HttpAuth::Bearer(token.clone()));
    }
    match (&cfg.auth_header_name, &cfg.auth_header_value) {
        (Some(name), Some(value)) => Ok(HttpAuth::Header {
            name: name.clone(),
            value: value.clone(),
        }),
        (Some(_), None) | (None, Some(_)) => Err(ConfigError::Load(format!(
            "secret provider '{prefix}': 'auth-header-name' and 'auth-header-value' must both be set"
        ))),
        (None, None) => Ok(HttpAuth::None),
    }
}

struct HttpJsonFetcher {
    prefix: String,
    client: reqwest::Client,
    url: String,
    mode: FetchMode,
    data_path: Option<String>,
    auth: HttpAuth,
}

impl HttpJsonFetcher {
    async fn fetch_bulk_map(&self) -> Result<HashMap<String, SecretString>, ConfigError> {
        let resp = send_authed(&self.auth, || self.client.get(&self.url)).await?;
        let status = resp.status();
        if !status.is_success() {
            return Err(ConfigError::Load(format!(
                "secret provider '{}' returned HTTP {}",
                self.prefix,
                status.as_u16()
            )));
        }
        let bytes = resp.bytes().await.map_err(|e| {
            ConfigError::Load(format!(
                "secret provider '{}': failed to read HTTP body: {}",
                self.prefix,
                e.without_url()
            ))
        })?;
        let root: serde_json::Value = r2e_core::json::from_slice(&bytes).map_err(|_| {
            ConfigError::Load(format!(
                "secret provider '{}': invalid JSON payload",
                self.prefix
            ))
        })?;
        let target = navigate_path(&root, self.data_path.as_deref()).ok_or_else(|| {
            ConfigError::Load(format!(
                "secret provider '{}': JSON data-path not found in response",
                self.prefix
            ))
        })?;
        let obj = target.as_object().ok_or_else(|| {
            ConfigError::Load(format!(
                "secret provider '{}': expected JSON object at bulk endpoint",
                self.prefix
            ))
        })?;
        let mut out = HashMap::with_capacity(obj.len());
        for (k, v) in obj {
            if let Some(s) = json_scalar_to_secret(v) {
                out.insert(k.clone(), s);
            }
        }
        Ok(out)
    }

    async fn fetch_single_key(&self, reference: &str) -> Result<SecretString, ConfigError> {
        let encoded = encode_path_segment(reference);
        let url = if self.url.contains("{key}") {
            self.url.replace("{key}", &encoded)
        } else {
            let base = self.url.trim_end_matches('/');
            format!("{base}/{encoded}")
        };
        let resp = send_authed(&self.auth, || self.client.get(&url)).await?;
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
                "secret provider '{}': failed to read HTTP body: {}",
                self.prefix,
                e.without_url()
            ))
        })?;
        let root: serde_json::Value = r2e_core::json::from_slice(&bytes).map_err(|_| {
            ConfigError::Load(format!(
                "secret provider '{}': invalid JSON payload",
                self.prefix
            ))
        })?;
        let target = navigate_path(&root, self.data_path.as_deref())
            .ok_or_else(|| ConfigError::NotFound(format!("{}:{reference}", self.prefix)))?;
        json_scalar_to_secret(target).ok_or_else(|| {
            ConfigError::Load(format!(
                "secret provider '{}': expected scalar JSON value for '{}'",
                self.prefix, reference
            ))
        })
    }
}

impl SecretFetcher for HttpJsonFetcher {
    fn fetch_one<'a>(
        &'a self,
        reference: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<SecretString, ConfigError>> + Send + 'a>> {
        Box::pin(async move {
            match self.mode {
                FetchMode::Bulk => {
                    let map = self.fetch_bulk_map().await?;
                    map.get(reference)
                        .cloned()
                        .ok_or_else(|| ConfigError::NotFound(format!("{}:{reference}", self.prefix)))
                }
                FetchMode::PerKey => self.fetch_single_key(reference).await,
            }
        })
    }

    fn fetch_batch<'a>(
        &'a self,
        references: &'a [&'a str],
    ) -> Pin<Box<dyn Future<Output = Result<HashMap<String, SecretString>, ConfigError>> + Send + 'a>>
    {
        let owned: Vec<String> = references.iter().map(|r| (*r).to_string()).collect();
        Box::pin(async move {
            match self.mode {
                FetchMode::Bulk => {
                    let all = self.fetch_bulk_map().await?;
                    let mut out = HashMap::with_capacity(owned.len());
                    for name in owned {
                        if let Some(val) = all.get(&name) {
                            out.insert(name, val.clone());
                        }
                    }
                    Ok(out)
                }
                FetchMode::PerKey => {
                    let mut out = HashMap::with_capacity(owned.len());
                    for name in owned {
                        match self.fetch_single_key(&name).await {
                            Ok(val) => {
                                out.insert(name, val);
                            }
                            Err(ConfigError::NotFound(_)) => {}
                            Err(e) => return Err(e),
                        }
                    }
                    Ok(out)
                }
            }
        })
    }
}

fn navigate_path<'a>(
    root: &'a serde_json::Value,
    path: Option<&str>,
) -> Option<&'a serde_json::Value> {
    let Some(path) = path.filter(|p| !p.is_empty()) else {
        return Some(root);
    };
    if path.starts_with('/') {
        return root.pointer(path);
    }
    let mut cur = root;
    for segment in path.split('.') {
        cur = cur.get(segment)?;
    }
    Some(cur)
}

fn json_scalar_to_secret(val: &serde_json::Value) -> Option<SecretString> {
    match val {
        serde_json::Value::String(s) => Some(SecretString::new(s.clone())),
        serde_json::Value::Number(n) => Some(SecretString::new(n.to_string())),
        serde_json::Value::Bool(b) => Some(SecretString::new(b.to_string())),
        _ => None,
    }
}

/// RFC 3986 path-segment percent encoding that also neutralizes `.` / `..`
/// traversal segments and `/` / `?` / `#` URL delimiters.
fn encode_path_segment(segment: &str) -> String {
    if segment == "." {
        return "%2E".to_string();
    }
    if segment == ".." {
        return "%2E%2E".to_string();
    }
    let mut out = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            use std::fmt::Write as _;
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}
