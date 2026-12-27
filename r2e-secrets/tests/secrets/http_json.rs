use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use r2e_core::config::{LiveConfig, LiveConfigRegistry, R2eConfig, SecretString};
use r2e_core::http::routing::get;
use r2e_core::http::{Json, Request, Routes, StatusCode};
use r2e_core::AppBuilder;
use r2e_secrets::HttpJsonSecretProvider;

async fn spawn_mock_http_server(routes: Routes) -> (String, r2e_core::rt::CancelToken) {
    let listener = r2e_core::rt::TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let token = r2e_core::rt::CancelToken::new();
    let shutdown = token.clone();
    r2e_core::rt::spawn(async move {
        let _ = r2e_core::http::server::serve(
            listener,
            routes,
            async move {
                shutdown.cancelled().await;
            },
            r2e_core::http::server::ServeOptions::default(),
        )
        .await;
    });
    (format!("http://{addr}"), token)
}

#[r2e_core::test]
async fn http_json_bulk_mode_with_nested_data_path_and_custom_header_auth() {
    let state: Arc<RwLock<HashMap<String, String>>> = Arc::new(RwLock::new(HashMap::from([
        ("DB_PASS".to_string(), "vault-kv-v1".to_string()),
        ("API_KEY".to_string(), "key-abc".to_string()),
    ])));
    let state_clone = state.clone();

    let routes = Routes::new().route(
        "/v1/secret/data/prod",
        get(move |_state: (), req: Request| {
            let state = state_clone.clone();
            async move {
                let tok = req
                    .headers()
                    .get("x-vault-token")
                    .and_then(|v| v.to_str().ok());
                if tok != Some("s.test-vault-tok") {
                    return (
                        StatusCode::UNAUTHORIZED,
                        Json(serde_json::json!({"error": "unauthorized"})),
                    );
                }
                let data = state.read().unwrap().clone();
                (
                    StatusCode::OK,
                    Json(serde_json::json!({
                        "data": {
                            "data": data
                        }
                    })),
                )
            }
        }),
    );

    let (base_url, server_shutdown) = spawn_mock_http_server(routes).await;

    let yaml = format!(
        r#"
vault:
  url: "{base_url}/v1/secret/data/prod"
  mode: "bulk"
  data-path: "data.data"
  auth-header-name: "X-Vault-Token"
  auth-header-value: "s.test-vault-tok"

app:
  dsn: "postgres://u:${{vault:DB_PASS}}@db/app"
  api-key: "${{vault:API_KEY}}"
"#
    );

    let app = AppBuilder::new()
        .override_config(R2eConfig::from_yaml_str(&yaml).unwrap())
        .with_secret_provider(HttpJsonSecretProvider::new("vault"))
        .load_config::<()>()
        .try_build_state()
        .await
        .expect("bulk HTTP/JSON secret provider should boot");

    let cfg: R2eConfig = r2e_core::BeanAccess::get(app.state());
    assert_eq!(
        cfg.get::<String>("app.dsn").unwrap(),
        "postgres://u:vault-kv-v1@db/app"
    );
    assert!(cfg.is_secret("app.dsn"));
    assert_eq!(
        cfg.get::<SecretString>("app.api-key")
            .unwrap()
            .expose_secret(),
        "key-abc"
    );

    // Rotate upstream secret and verify on-demand refresh.
    state
        .write()
        .unwrap()
        .insert("DB_PASS".into(), "vault-kv-v2".into());
    let live: LiveConfigRegistry = r2e_core::BeanAccess::get(app.state());
    let dsn: LiveConfig<SecretString> = live.live_config("app.dsn");
    assert_eq!(
        dsn.refresh().await.unwrap().expose_secret(),
        "postgres://u:vault-kv-v2@db/app"
    );

    server_shutdown.cancel();
}

#[r2e_core::test]
async fn http_json_per_key_mode_handles_404_with_default_fallback() {
    let routes = Routes::new().route(
        "/secrets/{key}",
        get(|_state: (), req: Request| async move {
            let auth = req
                .headers()
                .get("authorization")
                .and_then(|v| v.to_str().ok());
            if auth != Some("Bearer static-bearer") {
                return (StatusCode::UNAUTHORIZED, Json(serde_json::json!({})));
            }
            let key = req
                .uri()
                .path()
                .strip_prefix("/secrets/")
                .unwrap_or_default();
            if key == "FOUND_KEY" {
                (
                    StatusCode::OK,
                    Json(serde_json::json!({"secret": {"value": "per-key-val"}})),
                )
            } else {
                (
                    StatusCode::NOT_FOUND,
                    Json(serde_json::json!({"error": "not found"})),
                )
            }
        }),
    );

    let (base_url, server_shutdown) = spawn_mock_http_server(routes).await;

    let yaml = format!(
        r#"
remote:
  url: "{base_url}/secrets/{{key}}"
  mode: "per-key"
  data-path: "/secret/value"
  bearer-token: "static-bearer"

app:
  found: "${{remote:FOUND_KEY}}"
  missing_with_default: "${{remote:NO_SUCH_KEY:local-fallback}}"
"#
    );

    let app = AppBuilder::new()
        .override_config(R2eConfig::from_yaml_str(&yaml).unwrap())
        .with_secret_provider(HttpJsonSecretProvider::new("remote"))
        .load_config::<()>()
        .try_build_state()
        .await
        .expect("per-key HTTP/JSON provider should boot");

    let cfg: R2eConfig = r2e_core::BeanAccess::get(app.state());
    assert_eq!(cfg.get::<String>("app.found").unwrap(), "per-key-val");
    assert!(cfg.is_secret("app.found"));
    assert_eq!(
        cfg.get::<String>("app.missing_with_default").unwrap(),
        "local-fallback"
    );

    server_shutdown.cancel();
}

#[r2e_core::test]
async fn http_json_disabled_mode_and_per_key_url_encoding() {
    // Disabled mode boots cleanly without `url` when placeholders carry defaults.
    let disabled_yaml = r#"
vault:
  enabled: false

app:
  pass: "${vault:SECRET_KEY:dev-default}"
"#;
    let disabled_app = AppBuilder::new()
        .override_config(R2eConfig::from_yaml_str(disabled_yaml).unwrap())
        .with_secret_provider(HttpJsonSecretProvider::new("vault"))
        .load_config::<()>()
        .try_build_state()
        .await
        .expect("disabled HTTP/JSON provider should boot with default fallback");
    let dcfg: R2eConfig = r2e_core::BeanAccess::get(disabled_app.state());
    assert_eq!(dcfg.get::<String>("app.pass").unwrap(), "dev-default");

    // Special characters (slash, space, query delimiter) in per-key reference are percent-encoded.
    let routes = Routes::new().route(
        "/secrets/{key}",
        get(|_state: (), req: Request| async move {
            let raw_path = req.uri().path();
            if raw_path == "/secrets/dir%2Fmy%20key%3Fx%3D1" && req.uri().query().is_none() {
                (
                    StatusCode::OK,
                    Json(serde_json::json!({"value": "encoded-ok"})),
                )
            } else {
                (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({"got": raw_path})),
                )
            }
        }),
    );

    let (base_url, server_shutdown) = spawn_mock_http_server(routes).await;
    let yaml = format!(
        r#"
remote:
  url: "{base_url}/secrets/{{key}}"
  mode: "per-key"
  data-path: "value"

app:
  tricky: "${{remote:dir/my key?x=1}}"
"#
    );
    let app = AppBuilder::new()
        .override_config(R2eConfig::from_yaml_str(&yaml).unwrap())
        .with_secret_provider(HttpJsonSecretProvider::new("remote"))
        .load_config::<()>()
        .try_build_state()
        .await
        .expect("percent-encoded per-key lookup should succeed");

    let cfg: R2eConfig = r2e_core::BeanAccess::get(app.state());
    assert_eq!(cfg.get::<String>("app.tricky").unwrap(), "encoded-ok");

    server_shutdown.cancel();
}
