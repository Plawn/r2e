//! Reusable HTTP transport, token-exchange auth manager, and generic
//! JSON secret provider (`HttpJsonSecretProvider`).

mod auth;
mod json_provider;

pub use auth::{
    build_http_client, load_ca_cert_pem, send_authed, HttpAuth, TokenExchanger, TokenManager,
    TokenResponse,
};
pub use json_provider::{HttpJsonSecretConfig, HttpJsonSecretProvider};
