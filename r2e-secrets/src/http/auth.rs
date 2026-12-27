use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use r2e_core::config::{ConfigError, SecretString};
use r2e_core::rt::sync::Mutex as AsyncMutex;

/// Result of exchanging bootstrap credentials for a short-lived bearer token.
#[derive(Clone, Debug)]
pub struct TokenResponse {
    pub access_token: SecretString,
    pub expires_in: Duration,
}

/// Async credential-to-token exchange (e.g. Infisical Universal Auth, Vault
/// AppRole, OAuth2 `client_credentials`).
pub trait TokenExchanger: Send + Sync + 'static {
    fn exchange<'a>(
        &'a self,
    ) -> Pin<Box<dyn Future<Output = Result<TokenResponse, ConfigError>> + Send + 'a>>;
}

struct CachedToken {
    token: SecretString,
    renew_after: Instant,
}

/// Single-flight bearer-token cache with proactive renewal and `401` invalidation.
///
/// Concurrent callers observing an expired token share a single
/// [`TokenExchanger::exchange`] call; [`invalidate_if_matches`](Self::invalidate_if_matches)
/// ensures two concurrent `401` responses do not evict a freshly renewed token.
pub struct TokenManager {
    exchanger: Arc<dyn TokenExchanger>,
    state: AsyncMutex<Option<CachedToken>>,
}

impl fmt::Debug for TokenManager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TokenManager").finish_non_exhaustive()
    }
}

impl TokenManager {
    #[must_use]
    pub fn new(exchanger: Arc<dyn TokenExchanger>) -> Self {
        Self {
            exchanger,
            state: AsyncMutex::new(None),
        }
    }

    /// Return a valid bearer token, exchanging credentials if absent or near expiry.
    pub async fn get_token(&self) -> Result<SecretString, ConfigError> {
        let mut guard = self.state.lock().await;
        if let Some(cached) = guard.as_ref()
            && Instant::now() < cached.renew_after
        {
            return Ok(cached.token.clone());
        }
        let resp = self.exchanger.exchange().await?;
        let skew = proactive_skew(resp.expires_in);
        let renew_after = Instant::now() + resp.expires_in.saturating_sub(skew);
        let token = resp.access_token;
        *guard = Some(CachedToken {
            token: token.clone(),
            renew_after,
        });
        Ok(token)
    }

    /// Evict the cached token only if it still matches `rejected` (safe under
    /// concurrent `401` retries).
    pub async fn invalidate_if_matches(&self, rejected: &SecretString) {
        let mut guard = self.state.lock().await;
        if let Some(cached) = guard.as_ref()
            && &cached.token == rejected
        {
            *guard = None;
        }
    }
}

/// Proactive renewal margin: `min(30s, expires_in / 4)` so short-lived tokens
/// still cache cleanly while long-lived tokens renew 30 seconds before expiry.
fn proactive_skew(expires_in: Duration) -> Duration {
    let quarter = expires_in / 4;
    std::cmp::min(Duration::from_secs(30), quarter)
}

/// Authentication strategy for HTTP secret backends.
#[derive(Clone, Debug)]
pub enum HttpAuth {
    None,
    Bearer(SecretString),
    Header { name: String, value: SecretString },
    Token(Arc<TokenManager>),
}

/// Read an optional custom CA certificate PEM file from disk (for self-hosted
/// Infisical, internal Vault, or corporate PKI endpoints).
pub fn load_ca_cert_pem(path: Option<&std::path::Path>) -> Result<Option<Vec<u8>>, ConfigError> {
    let Some(path) = path else {
        return Ok(None);
    };
    let bytes = std::fs::read(path).map_err(|e| {
        ConfigError::Load(format!(
            "failed to read CA certificate file '{}': {e}",
            path.display()
        ))
    })?;
    Ok(Some(bytes))
}

/// Build a `reqwest::Client` configured with `timeout` and optional custom CA PEM.
pub fn build_http_client(
    timeout: Duration,
    ca_cert_pem: Option<&[u8]>,
) -> Result<reqwest::Client, ConfigError> {
    let mut builder = reqwest::Client::builder().timeout(timeout);
    if let Some(pem) = ca_cert_pem {
        let cert = reqwest::Certificate::from_pem(pem)
            .map_err(|e| ConfigError::Load(format!("invalid CA certificate PEM: {e}")))?;
        builder = builder.add_root_certificate(cert);
    }
    builder
        .build()
        .map_err(|e| ConfigError::Load(format!("failed to build HTTP client: {e}")))
}

/// Send an HTTP request with [`HttpAuth`], transparently retrying once after
/// refreshing the token when `HttpAuth::Token` receives `401 Unauthorized`.
pub async fn send_authed<F>(
    auth: &HttpAuth,
    mut build_request: F,
) -> Result<reqwest::Response, ConfigError>
where
    F: FnMut() -> reqwest::RequestBuilder,
{
    let (req, used_token) = apply_auth(auth, build_request()).await?;
    let resp = req.send().await.map_err(|e| {
        ConfigError::Load(format!(
            "secret backend HTTP request failed: {}",
            e.without_url()
        ))
    })?;

    if resp.status() == reqwest::StatusCode::UNAUTHORIZED
        && let (HttpAuth::Token(mgr), Some(rejected)) = (auth, used_token)
    {
        mgr.invalidate_if_matches(&rejected).await;
        let (retry_req, _) = apply_auth(auth, build_request()).await?;
        return retry_req.send().await.map_err(|e| {
            ConfigError::Load(format!(
                "secret backend HTTP retry failed: {}",
                e.without_url()
            ))
        });
    }

    Ok(resp)
}

async fn apply_auth(
    auth: &HttpAuth,
    req: reqwest::RequestBuilder,
) -> Result<(reqwest::RequestBuilder, Option<SecretString>), ConfigError> {
    match auth {
        HttpAuth::None => Ok((req, None)),
        HttpAuth::Bearer(token) => Ok((req.bearer_auth(token.expose_secret()), None)),
        HttpAuth::Header { name, value } => {
            Ok((req.header(name.as_str(), value.expose_secret()), None))
        }
        HttpAuth::Token(mgr) => {
            let token = mgr.get_token().await?;
            let authed = req.bearer_auth(token.expose_secret());
            Ok((authed, Some(token)))
        }
    }
}
