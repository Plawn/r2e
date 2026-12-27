use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use r2e_core::config::{LiveConfig, LiveConfigRegistry, R2eConfig, SecretString};
use r2e_core::http::extract::FromRequest;
use r2e_core::http::routing::{get, post};
use r2e_core::http::{Json, Request, Routes, StatusCode};
use r2e_core::AppBuilder;
use r2e_secrets::InfisicalSecretProvider;

struct MockInfisicalState {
    valid_token: RwLock<String>,
    login_calls: AtomicUsize,
    list_calls: AtomicUsize,
    single_calls: AtomicUsize,
    fail_list: AtomicBool,
    secrets: RwLock<HashMap<String, String>>,
}

fn parse_query(query: Option<&str>) -> HashMap<String, String> {
    let Some(q) = query else {
        return HashMap::new();
    };
    url::form_urlencoded::parse(q.as_bytes())
        .into_owned()
        .collect()
}

async fn spawn_mock_infisical(
    state: Arc<MockInfisicalState>,
) -> (String, r2e_core::rt::CancelToken) {
    let login_state = state.clone();
    let list_state = state.clone();
    let single_state = state.clone();

    let routes = Routes::new()
        .route(
            "/api/v1/auth/universal-auth/login",
            post(move |_state: (), req: Request| {
                let st = login_state.clone();
                async move {
                    let Json(body) = Json::<serde_json::Value>::from_request(req, &())
                        .await
                        .expect("valid JSON body");
                    let cid = body.get("clientId").and_then(|v| v.as_str());
                    let csec = body.get("clientSecret").and_then(|v| v.as_str());
                    if cid != Some("cid-123") || csec != Some("csec-456") {
                        return (
                            StatusCode::UNAUTHORIZED,
                            Json(serde_json::json!({"message": "invalid credentials"})),
                        );
                    }
                    let n = st.login_calls.fetch_add(1, Ordering::SeqCst) + 1;
                    let tok = format!("inf-tok-{n}");
                    *st.valid_token.write().unwrap() = tok.clone();
                    (
                        StatusCode::OK,
                        Json(serde_json::json!({
                            "accessToken": tok,
                            "expiresIn": 3600,
                            "tokenType": "Bearer"
                        })),
                    )
                }
            }),
        )
        .route(
            "/api/v3/secrets/raw",
            get(move |_state: (), req: Request| {
                let st = list_state.clone();
                async move {
                    let expected = format!("Bearer {}", *st.valid_token.read().unwrap());
                    if req
                        .headers()
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        != Some(expected.as_str())
                    {
                        return (
                            StatusCode::UNAUTHORIZED,
                            Json(serde_json::json!({"message": "token expired"})),
                        );
                    }
                    let q = parse_query(req.uri().query());
                    if q.get("workspaceId").map(String::as_str) != Some("proj_123")
                        || q.get("environment").map(String::as_str) != Some("prod")
                    {
                        return (
                            StatusCode::BAD_REQUEST,
                            Json(serde_json::json!({"message": "wrong query params"})),
                        );
                    }
                    st.list_calls.fetch_add(1, Ordering::SeqCst);
                    if st.fail_list.load(Ordering::SeqCst) {
                        return (
                            StatusCode::SERVICE_UNAVAILABLE,
                            Json(serde_json::json!({"message": "infisical down"})),
                        );
                    }
                    let secrets: Vec<serde_json::Value> = st
                        .secrets
                        .read()
                        .unwrap()
                        .iter()
                        .map(|(k, v)| serde_json::json!({"secretKey": k, "secretValue": v}))
                        .collect();
                    (
                        StatusCode::OK,
                        Json(serde_json::json!({
                            "secrets": secrets,
                            "imports": [{
                                "secrets": [
                                    {"secretKey": "IMPORTED_KEY", "secretValue": "from-import"},
                                    {"secretKey": "STORE_DB_PASS", "secretValue": "overridden-by-direct"}
                                ]
                            }]
                        })),
                    )
                }
            }),
        )
        .route(
            "/api/v3/secrets/raw/{name}",
            get(move |_state: (), req: Request| {
                let st = single_state.clone();
                async move {
                    let expected = format!("Bearer {}", *st.valid_token.read().unwrap());
                    if req
                        .headers()
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        != Some(expected.as_str())
                    {
                        return (
                            StatusCode::UNAUTHORIZED,
                            Json(serde_json::json!({"message": "token expired"})),
                        );
                    }
                    let name = req
                        .uri()
                        .path()
                        .strip_prefix("/api/v3/secrets/raw/")
                        .unwrap_or_default()
                        .to_string();
                    st.single_calls.fetch_add(1, Ordering::SeqCst);
                    match st.secrets.read().unwrap().get(&name).cloned() {
                        Some(val) => (
                            StatusCode::OK,
                            Json(serde_json::json!({
                                "secret": {"secretKey": name, "secretValue": val}
                            })),
                        ),
                        None => (
                            StatusCode::NOT_FOUND,
                            Json(serde_json::json!({"message": "not found"})),
                        ),
                    }
                }
            }),
        );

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
async fn infisical_universal_auth_boot_401_retry_on_demand_refresh_and_polling() {
    let state = Arc::new(MockInfisicalState {
        valid_token: RwLock::new(String::new()),
        login_calls: AtomicUsize::new(0),
        list_calls: AtomicUsize::new(0),
        single_calls: AtomicUsize::new(0),
        fail_list: AtomicBool::new(false),
        secrets: RwLock::new(HashMap::from([
            ("STORE_DB_PASS".into(), "store-v1".into()),
            ("PROD_RO_PASS".into(), "ro-v1".into()),
        ])),
    });

    let (base_url, server_shutdown) = spawn_mock_infisical(state.clone()).await;

    let yaml = format!(
        r#"
infisical:
  url: "{base_url}"
  project-id: "proj_123"
  environment: "prod"
  secret-path: "/"
  client-id: "cid-123"
  client-secret: "csec-456"
  poll-interval: "40ms"
  timeout: "5s"

pyle:
  store:
    url: "postgres://pyle:${{infisical:STORE_DB_PASS}}@db.internal/pyle"
  imported: "${{infisical:IMPORTED_KEY}}"
  databases:
    prod:
      roles:
        ro:
          password: "${{infisical:PROD_RO_PASS}}"
"#
    );

    let app = AppBuilder::new()
        .override_config(R2eConfig::from_yaml_str(&yaml).unwrap())
        .with_secret_provider(InfisicalSecretProvider::new())
        .load_config::<()>()
        .try_build_state()
        .await
        .expect("Infisical Universal Auth boot should succeed");

    let cfg: R2eConfig = r2e_core::BeanAccess::get(app.state());
    assert_eq!(
        cfg.get::<String>("pyle.store.url").unwrap(),
        "postgres://pyle:store-v1@db.internal/pyle"
    );
    // Direct secret overrides imported secret of the same name; non-overridden import resolves.
    assert_eq!(cfg.get::<String>("pyle.imported").unwrap(), "from-import");
    assert!(cfg.is_secret("pyle.store.url"));
    assert!(cfg.is_secret("pyle.databases.prod.roles.ro.password"));
    assert_eq!(state.login_calls.load(Ordering::SeqCst), 1);
    assert_eq!(state.list_calls.load(Ordering::SeqCst), 1);

    // Simulate server-side token revocation -> transparent 401 re-login on `refresh()`!
    *state.valid_token.write().unwrap() = "revoked-on-server".into();
    state
        .secrets
        .write()
        .unwrap()
        .insert("PROD_RO_PASS".into(), "ro-v2-refreshed".into());

    let live: LiveConfigRegistry = r2e_core::BeanAccess::get(app.state());
    let ro_pass: LiveConfig<SecretString> =
        live.live_config("pyle.databases.prod.roles.ro.password");
    let store_url: LiveConfig<SecretString> = live.live_config("pyle.store.url");
    assert_eq!(
        ro_pass.refresh().await.unwrap().expose_secret(),
        "ro-v2-refreshed"
    );
    assert_eq!(state.login_calls.load(Ordering::SeqCst), 2);
    assert_eq!(state.single_calls.load(Ordering::SeqCst), 1);

    // Boot the real serve path (runs `serve_hooks`, which starts the supervised
    // `SecretProviderWatch` polling Infisical).
    let app_listener = r2e_core::rt::TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap();
    let prepared = app.prepare("127.0.0.1:0");
    let app_stop = prepared.stop_handle();
    let serve_task = r2e_core::rt::spawn(async move {
        let _ = prepared.run_with_listener(app_listener).await;
    });

    // Rotate STORE_DB_PASS in Infisical -> polling updates interpolated `pyle.store.url`.
    state
        .secrets
        .write()
        .unwrap()
        .insert("STORE_DB_PASS".into(), "store-v2-polled".into());
    r2e_core::rt::sleep(Duration::from_millis(140)).await;
    assert_eq!(
        store_url.get().unwrap().expose_secret(),
        "postgres://pyle:store-v2-polled@db.internal/pyle"
    );

    // Simulate temporary Infisical outage -> `is_stale() == true`, value preserved.
    state.fail_list.store(true, Ordering::SeqCst);
    r2e_core::rt::sleep(Duration::from_millis(120)).await;
    assert!(store_url.snapshot().is_stale());
    assert_eq!(
        store_url.get().unwrap().expose_secret(),
        "postgres://pyle:store-v2-polled@db.internal/pyle"
    );

    // Infisical recovers -> `is_stale() == false`.
    state.fail_list.store(false, Ordering::SeqCst);
    for _ in 0..30 {
        if !store_url.snapshot().is_stale() {
            break;
        }
        r2e_core::rt::sleep(Duration::from_millis(25)).await;
    }
    assert!(!store_url.snapshot().is_stale());

    app_stop.stop();
    r2e_core::rt::timeout(Duration::from_secs(2), serve_task)
        .await
        .expect("app serve task must shut down cleanly")
        .unwrap();
    server_shutdown.cancel();
}

#[r2e_core::test]
async fn infisical_static_token_mode_and_custom_prefix() {
    let state = Arc::new(MockInfisicalState {
        valid_token: RwLock::new("static-svc-token".into()),
        login_calls: AtomicUsize::new(0),
        list_calls: AtomicUsize::new(0),
        single_calls: AtomicUsize::new(0),
        fail_list: AtomicBool::new(false),
        secrets: RwLock::new(HashMap::from([(
            "SHARED_KEY".into(),
            "shared-secret".into(),
        )])),
    });

    let (base_url, server_shutdown) = spawn_mock_infisical(state.clone()).await;

    let yaml = format!(
        r#"
infisical-shared:
  url: "{base_url}"
  project-id: "proj_123"
  environment: "prod"
  token: "static-svc-token"

app:
  key: "${{infisical-shared:SHARED_KEY}}"
"#
    );

    let app = AppBuilder::new()
        .override_config(R2eConfig::from_yaml_str(&yaml).unwrap())
        .with_secret_provider(InfisicalSecretProvider::new().prefix("infisical-shared"))
        .load_config::<()>()
        .try_build_state()
        .await
        .expect("Infisical static token mode should succeed");

    let cfg: R2eConfig = r2e_core::BeanAccess::get(app.state());
    assert_eq!(cfg.get::<String>("app.key").unwrap(), "shared-secret");
    assert_eq!(state.login_calls.load(Ordering::SeqCst), 0);
    assert_eq!(state.list_calls.load(Ordering::SeqCst), 1);

    server_shutdown.cancel();
}

#[r2e_core::test]
async fn infisical_disabled_mode_boots_without_credentials_and_supports_defaults() {
    let yaml_with_default = r#"
infisical:
  enabled: false

app:
  pass: "${infisical:DB_PASS:local-dev-pass}"
"#;
    let app = AppBuilder::new()
        .override_config(R2eConfig::from_yaml_str(yaml_with_default).unwrap())
        .with_secret_provider(InfisicalSecretProvider::new())
        .load_config::<()>()
        .try_build_state()
        .await
        .expect("disabled Infisical should boot cleanly when placeholders have defaults");

    let cfg: R2eConfig = r2e_core::BeanAccess::get(app.state());
    assert_eq!(cfg.get::<String>("app.pass").unwrap(), "local-dev-pass");

    // Un-defaulted placeholder still fails fast even when disabled.
    let yaml_missing = r#"
infisical:
  enabled: false

app:
  pass: "${infisical:REQUIRED_PASS}"
"#;
    let err = AppBuilder::new()
        .override_config(R2eConfig::from_yaml_str(yaml_missing).unwrap())
        .with_secret_provider(InfisicalSecretProvider::new())
        .load_config::<()>()
        .try_build_state()
        .await
        .err()
        .expect("un-defaulted placeholder must still fail fast when disabled");
    assert!(err.to_string().contains("infisical:REQUIRED_PASS"));
}

#[r2e_core::test]
async fn infisical_recursive_option_sends_recursive_query_param() {
    let saw_recursive = Arc::new(AtomicBool::new(false));
    let flag = saw_recursive.clone();

    let routes = Routes::new().route(
        "/api/v3/secrets/raw",
        get(move |_state: (), req: Request| {
            let flag = flag.clone();
            async move {
                let q = parse_query(req.uri().query());
                if q.get("recursive").map(String::as_str) == Some("true") {
                    flag.store(true, Ordering::SeqCst);
                }
                (
                    StatusCode::OK,
                    Json(serde_json::json!({
                        "secrets": [{"secretKey": "NESTED_SECRET", "secretValue": "nested-val"}],
                        "imports": []
                    })),
                )
            }
        }),
    );

    let listener = r2e_core::rt::TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let shutdown = r2e_core::rt::CancelToken::new();
    let shut_clone = shutdown.clone();
    r2e_core::rt::spawn(async move {
        let _ = r2e_core::http::server::serve(
            listener,
            routes,
            async move {
                shut_clone.cancelled().await;
            },
            r2e_core::http::server::ServeOptions::default(),
        )
        .await;
    });

    let yaml = format!(
        r#"
infisical:
  url: "http://{addr}"
  project-id: "proj_123"
  environment: "prod"
  recursive: true
  token: "static-tok"

app:
  val: "${{infisical:NESTED_SECRET}}"
"#
    );

    let app = AppBuilder::new()
        .override_config(R2eConfig::from_yaml_str(&yaml).unwrap())
        .with_secret_provider(InfisicalSecretProvider::new())
        .load_config::<()>()
        .try_build_state()
        .await
        .unwrap();

    let cfg: R2eConfig = r2e_core::BeanAccess::get(app.state());
    assert_eq!(cfg.get::<String>("app.val").unwrap(), "nested-val");
    assert!(
        saw_recursive.load(Ordering::SeqCst),
        "expected recursive=true query parameter on list secrets endpoint"
    );

    shutdown.cancel();
}
