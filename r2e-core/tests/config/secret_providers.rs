use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use r2e_core::config::{
    supervise_secret_watch_with_backoff, ConfigError, ConfigProperties, ConfigProvider,
    ConfigProviderContext, ConfigValue, DisabledSecretSource, InMemorySecretSource, LiveConfig,
    LiveConfigRegistry, R2eConfig, SecretProvider, SecretProviderContext, SecretResolver,
    SecretSource, SecretString, SecretUpdateSink, SecretWatchContext, SerdeConfig,
};
use r2e_core::rt::CancelToken;
use r2e_core::AppBuilder;

fn bean<T, S, Idx>(state: &S) -> T
where
    S: r2e_core::type_list::HasBean<T, Idx>,
{
    r2e_core::BeanAccess::get(state)
}

// ── Test helpers ───────────────────────────────────────────────────────────

/// In-memory mutable secret store implementing `SecretSource`, with call
/// counters for batch resolution, single resolution, and on-demand refresh.
struct MockSecretSource {
    values: RwLock<HashMap<String, SecretString>>,
    batch_calls: AtomicUsize,
    refresh_calls: AtomicUsize,
    refresh_batch_calls: AtomicUsize,
    refresh_delay: Duration,
    fail_with: RwLock<Option<String>>,
}

impl MockSecretSource {
    fn new(entries: &[(&str, &str)]) -> Arc<Self> {
        let map = entries
            .iter()
            .map(|(k, v)| ((*k).to_string(), SecretString::new(*v)))
            .collect();
        Arc::new(Self {
            values: RwLock::new(map),
            batch_calls: AtomicUsize::new(0),
            refresh_calls: AtomicUsize::new(0),
            refresh_batch_calls: AtomicUsize::new(0),
            refresh_delay: Duration::ZERO,
            fail_with: RwLock::new(None),
        })
    }

    fn with_refresh_delay(entries: &[(&str, &str)], delay: Duration) -> Arc<Self> {
        let mut s = Arc::try_unwrap(Self::new(entries)).ok().unwrap();
        s.refresh_delay = delay;
        Arc::new(s)
    }

    fn set(&self, name: &str, value: &str) {
        self.values
            .write()
            .unwrap()
            .insert(name.to_string(), SecretString::new(value));
    }

    fn remove(&self, name: &str) {
        self.values.write().unwrap().remove(name);
    }

    fn set_error(&self, msg: Option<&str>) {
        *self.fail_with.write().unwrap() = msg.map(str::to_string);
    }
}

struct ArcSource(Arc<MockSecretSource>);

impl SecretSource for ArcSource {
    fn resolve<'a>(
        &'a self,
        reference: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<SecretString, ConfigError>> + Send + 'a>> {
        Box::pin(async move {
            if let Some(err) = self.0.fail_with.read().unwrap().clone() {
                return Err(ConfigError::Load(err));
            }
            self.0
                .values
                .read()
                .unwrap()
                .get(reference)
                .cloned()
                .ok_or_else(|| ConfigError::NotFound(reference.to_string()))
        })
    }

    fn resolve_batch<'a>(
        &'a self,
        references: &'a [&'a str],
    ) -> Pin<Box<dyn Future<Output = Result<HashMap<String, SecretString>, ConfigError>> + Send + 'a>>
    {
        let owned: Vec<String> = references.iter().map(|r| (*r).to_string()).collect();
        Box::pin(async move {
            self.0.batch_calls.fetch_add(1, Ordering::SeqCst);
            if let Some(err) = self.0.fail_with.read().unwrap().clone() {
                return Err(ConfigError::Load(err));
            }
            let guard = self.0.values.read().unwrap();
            let mut out = HashMap::new();
            for name in owned {
                if let Some(val) = guard.get(&name) {
                    out.insert(name, val.clone());
                }
            }
            Ok(out)
        })
    }

    fn refresh<'a>(
        &'a self,
        reference: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<SecretString, ConfigError>> + Send + 'a>> {
        Box::pin(async move {
            self.0.refresh_calls.fetch_add(1, Ordering::SeqCst);
            if !self.0.refresh_delay.is_zero() {
                r2e_core::rt::sleep(self.0.refresh_delay).await;
            }
            if let Some(err) = self.0.fail_with.read().unwrap().clone() {
                return Err(ConfigError::Load(err));
            }
            self.0
                .values
                .read()
                .unwrap()
                .get(reference)
                .cloned()
                .ok_or_else(|| ConfigError::NotFound(reference.to_string()))
        })
    }

    fn refresh_batch<'a>(
        &'a self,
        references: &'a [&'a str],
    ) -> Pin<Box<dyn Future<Output = Result<HashMap<String, SecretString>, ConfigError>> + Send + 'a>>
    {
        let owned: Vec<String> = references.iter().map(|r| (*r).to_string()).collect();
        Box::pin(async move {
            self.0.refresh_batch_calls.fetch_add(1, Ordering::SeqCst);
            if let Some(err) = self.0.fail_with.read().unwrap().clone() {
                return Err(ConfigError::Load(err));
            }
            let guard = self.0.values.read().unwrap();
            let mut out = HashMap::new();
            for name in owned {
                if let Some(val) = guard.get(&name) {
                    out.insert(name, val.clone());
                }
            }
            Ok(out)
        })
    }
}

/// Provider that configures itself from `vault.*` in `application.yaml` during
/// Phase 2 (proving the chicken-and-egg problem is resolved).
struct YamlConfiguredVaultProvider {
    expected_url: String,
    expected_token: String,
    source: Arc<MockSecretSource>,
}

#[derive(r2e_macros::ConfigProperties, Clone, Debug)]
struct VaultBootstrapSettings {
    url: String,
    token: SecretString,
}

impl SecretProvider for YamlConfiguredVaultProvider {
    fn prefix(&self) -> &str {
        "vault"
    }

    fn build<'a>(
        self: Box<Self>,
        ctx: SecretProviderContext<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<Arc<dyn SecretSource>, ConfigError>> + Send + 'a>> {
        Box::pin(async move {
            let settings: VaultBootstrapSettings = ctx.section("vault")?;
            if settings.url != self.expected_url
                || settings.token.expose_secret() != self.expected_token
            {
                return Err(ConfigError::Load("bootstrap mismatch".into()));
            }
            Ok(Arc::new(ArcSource(self.source)) as Arc<dyn SecretSource>)
        })
    }
}

// ── Tests ──────────────────────────────────────────────────────────────────

#[r2e_core::test]
async fn two_phase_bootstrap_configures_provider_from_yaml_and_resolves_secrets() {
    let _env = crate::support::env_lock();
    crate::support::set_env("TEST_VAULT_BOOTSTRAP_TOK", "boot-token-123");

    let yaml = r#"
vault:
  url: "https://vault.internal"
  token: "${TEST_VAULT_BOOTSTRAP_TOK}"

pyle:
  store:
    url: "postgres://pyle:${vault:STORE_DB_PASS}@db.internal/pyle"
  databases:
    prod:
      roles:
        ro:
          password: "${vault:PROD_RO_PASS}"
"#;
    let source = MockSecretSource::new(&[
        ("STORE_DB_PASS", "s3cr3t-store"),
        ("PROD_RO_PASS", "ro-pass-v1"),
    ]);

    #[derive(r2e_macros::ConfigProperties, Clone, Debug)]
    struct PyleStore {
        url: SecretString,
    }
    #[derive(r2e_macros::ConfigProperties, Clone, Debug)]
    struct PyleRoot {
        #[config(section)]
        store: PyleStore,
    }

    let app = AppBuilder::new()
        .override_config(R2eConfig::from_yaml_str(yaml).unwrap())
        .with_secret_provider(YamlConfiguredVaultProvider {
            expected_url: "https://vault.internal".into(),
            expected_token: "boot-token-123".into(),
            source: source.clone(),
        })
        .load_config::<()>()
        .try_build_state()
        .await
        .expect("two-phase boot should succeed");

    crate::support::remove_env("TEST_VAULT_BOOTSTRAP_TOK");

    let cfg: R2eConfig = bean(app.state());
    assert_eq!(
        cfg.get::<String>("pyle.store.url").unwrap(),
        "postgres://pyle:s3cr3t-store@db.internal/pyle"
    );
    assert_eq!(
        cfg.get::<SecretString>("pyle.databases.prod.roles.ro.password")
            .unwrap()
            .expose_secret(),
        "ro-pass-v1"
    );
    assert!(cfg.is_secret("pyle.store.url"));
    assert!(cfg.is_secret("pyle.databases.prod.roles.ro.password"));
    assert!(!cfg.is_secret("vault.url"));
    // Both referenced secrets were fetched in a single batch call.
    assert_eq!(source.batch_calls.load(Ordering::SeqCst), 1);

    // Typed section binds `SecretString` cleanly.
    let pyle = PyleRoot::from_config(&cfg, Some("pyle")).unwrap();
    assert_eq!(
        pyle.store.url.expose_secret(),
        "postgres://pyle:s3cr3t-store@db.internal/pyle"
    );
}

#[r2e_core::test]
async fn secret_provider_registration_is_order_independent_with_load_config() {
    let yaml = r#"
app:
  secret: "${custom:API_KEY}"
"#;
    let source = MockSecretSource::new(&[("API_KEY", "after-load-ok")]);

    let app = AppBuilder::new()
        .override_config(R2eConfig::from_yaml_str(yaml).unwrap())
        .load_config::<()>()
        .with_secret_source("custom", ArcSource(source))
        .try_build_state()
        .await
        .expect("provider registered after load_config must work");

    let cfg: R2eConfig = bean(app.state());
    assert_eq!(
        cfg.get::<SecretString>("app.secret")
            .unwrap()
            .expose_secret(),
        "after-load-ok"
    );
}

#[r2e_core::test]
async fn multi_provider_composition_and_sync_resolver_bridge() {
    let _env = crate::support::env_lock();
    crate::support::set_env("TEST_COMP_ENV", "from-env");

    struct PrefixSyncResolver;
    impl SecretResolver for PrefixSyncResolver {
        fn resolve(&self, reference: &str) -> Result<String, ConfigError> {
            match reference {
                "SYNC_KEY" => Ok("from-sync".to_string()),
                _ => Err(ConfigError::NotFound(reference.to_string())),
            }
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let file_path = dir.path().join("tok.txt");
    std::fs::write(&file_path, "from-file\n").unwrap();

    let yaml = format!(
        r#"
a: "${{infisical:K1}}"
b: "${{vault:K2:fallback-b}}"
c: "${{sync:SYNC_KEY}}"
d: "${{env:TEST_COMP_ENV}}"
e: "${{file:{}}}"
"#,
        file_path.display()
    );

    let inf = MockSecretSource::new(&[("K1", "from-infisical")]);
    let vault = MockSecretSource::new(&[]); // K2 missing -> uses default

    let app = AppBuilder::new()
        .override_config(R2eConfig::from_yaml_str(&yaml).unwrap())
        .with_secret_source("infisical", ArcSource(inf))
        .with_secret_source("vault", ArcSource(vault))
        .with_secret_resolver("sync", PrefixSyncResolver)
        .load_config::<()>()
        .try_build_state()
        .await
        .unwrap();

    crate::support::remove_env("TEST_COMP_ENV");

    let cfg: R2eConfig = bean(app.state());
    assert_eq!(cfg.get::<String>("a").unwrap(), "from-infisical");
    assert!(cfg.is_secret("a"));
    assert_eq!(cfg.get::<String>("b").unwrap(), "fallback-b");
    assert_eq!(cfg.get::<String>("c").unwrap(), "from-sync");
    assert!(cfg.is_secret("c"));
    assert_eq!(cfg.get::<String>("d").unwrap(), "from-env");
    assert!(!cfg.is_secret("d"));
    assert_eq!(cfg.get::<String>("e").unwrap(), "from-file");
    // Decision #3: `${file:...}` is tainted as `ConfigValue::Secret`.
    assert!(cfg.is_secret("e"));
}

#[r2e_core::test]
async fn rejects_reserved_and_duplicate_secret_prefixes() {
    let err_reserved = AppBuilder::new()
        .override_config(R2eConfig::empty())
        .with_secret_source("env", ArcSource(MockSecretSource::new(&[])))
        .load_config::<()>()
        .try_build_state()
        .await
        .err()
        .expect("reserved 'env' prefix must fail");
    assert!(err_reserved.to_string().contains("reserved"));

    let err_dup = AppBuilder::new()
        .override_config(R2eConfig::empty())
        .with_secret_source("infisical", ArcSource(MockSecretSource::new(&[])))
        .with_secret_source("infisical", ArcSource(MockSecretSource::new(&[])))
        .load_config::<()>()
        .try_build_state()
        .await
        .err()
        .expect("duplicate prefix must fail");
    assert!(err_dup.to_string().contains("Duplicate"));
}

#[r2e_core::test]
async fn fail_fast_aggregates_missing_secrets_and_never_falls_back_on_transport_error() {
    let yaml = r#"
a: "${infisical:MISSING_1}"
b: "${vault:MISSING_2}"
"#;
    let err = AppBuilder::new()
        .override_config(R2eConfig::from_yaml_str(yaml).unwrap())
        .with_secret_source("infisical", ArcSource(MockSecretSource::new(&[])))
        .with_secret_source("vault", ArcSource(MockSecretSource::new(&[])))
        .load_config::<()>()
        .try_build_state()
        .await
        .err()
        .expect("missing secrets must fail boot");
    let msg = err.to_string();
    assert!(msg.contains("infisical:MISSING_1"), "got: {msg}");
    assert!(msg.contains("vault:MISSING_2"), "got: {msg}");

    // Transport/auth error must fail boot even when `:default` is present.
    let failing = MockSecretSource::new(&[]);
    failing.set_error(Some("401 Unauthorized"));
    let err_transport = AppBuilder::new()
        .override_config(R2eConfig::from_yaml_str("a: \"${infisical:KEY:default_val}\"\n").unwrap())
        .with_secret_source("infisical", ArcSource(failing))
        .load_config::<()>()
        .try_build_state()
        .await
        .err()
        .expect("transport error must not fall back to default");
    assert!(err_transport.to_string().contains("401 Unauthorized"));
}

#[r2e_core::test]
async fn external_secret_values_are_opaque_and_never_re_expanded() {
    let _env = crate::support::env_lock();
    crate::support::set_env("TEST_OPAQUE_ENV", "should-not-leak");

    let tricky = "p@ss${TEST_OPAQUE_ENV}${UNCLOSED";
    let source = MockSecretSource::new(&[("RAW_PASS", tricky)]);
    let app = AppBuilder::new()
        .override_config(R2eConfig::from_yaml_str("db:\n  pass: \"${infisical:RAW_PASS}\"\n").unwrap())
        .with_secret_source("infisical", ArcSource(source))
        .load_config::<()>()
        .try_build_state()
        .await
        .unwrap();

    crate::support::remove_env("TEST_OPAQUE_ENV");

    let cfg: R2eConfig = bean(app.state());
    assert_eq!(cfg.get::<String>("db.pass").unwrap(), tricky);
}

#[r2e_core::test]
async fn template_graph_propagates_rotations_interpolations_lists_and_respects_pins() {
    let yaml = r#"
pyle:
  url: "postgres://rw:${infisical:PASS}@${infisical:HOST}/app"
  mirror: "${infisical:PASS}"
  pinned: "${infisical:PASS}"
  endpoints:
    - "https://${infisical:PASS}@a.internal"
    - "https://public.internal"
"#;
    let source = MockSecretSource::new(&[("PASS", "v1"), ("HOST", "db1.internal")]);
    let app = AppBuilder::new()
        .override_config(R2eConfig::from_yaml_str(yaml).unwrap())
        .with_secret_source("infisical", ArcSource(source))
        .override_config_value("pyle.pinned", "pinned-val")
        .load_config::<()>()
        .try_build_state()
        .await
        .unwrap();

    let live: LiveConfigRegistry = bean(app.state());
    let url_handle: LiveConfig<SecretString> = live.live_config("pyle.url");
    let mirror_handle: LiveConfig<SecretString> = live.live_config("pyle.mirror");
    let pinned_handle: LiveConfig<String> = live.live_config("pyle.pinned");
    let list_handle: LiveConfig<Vec<String>> = live.live_config("pyle.endpoints");
    let mut url_rx = url_handle.subscribe();

    assert_eq!(
        url_handle.get().unwrap().expose_secret(),
        "postgres://rw:v1@db1.internal/app"
    );
    assert_eq!(mirror_handle.get().unwrap().expose_secret(), "v1");
    assert_eq!(pinned_handle.get().unwrap(), "pinned-val");
    assert_eq!(
        list_handle.get().unwrap(),
        vec![
            "https://v1@a.internal".to_string(),
            "https://public.internal".to_string(),
        ]
    );

    let sink = SecretUpdateSink::new("infisical", live.clone());

    // Atomic multi-secret rotation: PASS and HOST rotate together in ONE update!
    let updated = sink.set_many([("PASS", "v2"), ("HOST", "db2.internal")]);
    // pyle.url, pyle.mirror, pyle.endpoints, pyle.endpoints.0 changed (4 keys); pyle.pinned skipped.
    assert_eq!(updated, 4);

    // Subscriber observes the fully-rotated URL atomically (never v2@db1 or v1@db2).
    url_rx.changed().await.unwrap();
    assert_eq!(
        url_rx.borrow_and_update().unwrap().expose_secret(),
        "postgres://rw:v2@db2.internal/app"
    );
    assert_eq!(mirror_handle.get().unwrap().expose_secret(), "v2");
    assert_eq!(pinned_handle.get().unwrap(), "pinned-val");
    assert_eq!(
        list_handle.get().unwrap(),
        vec![
            "https://v2@a.internal".to_string(),
            "https://public.internal".to_string(),
        ]
    );

    // Deduplication: pushing the exact same value does NOT bump version or wake subscribers.
    let version_before = url_handle.snapshot().version();
    assert_eq!(sink.set("PASS", "v2"), 0);
    assert_eq!(url_handle.snapshot().version(), version_before);

    // Staleness on outage, cleared on recovery (even with unchanged value).
    sink.set_all_errors("vault unreachable");
    assert!(url_handle.snapshot().is_stale());
    assert_eq!(url_handle.snapshot().last_error(), Some("vault unreachable"));
    // Last known value is still served.
    assert_eq!(
        url_handle.get().unwrap().expose_secret(),
        "postgres://rw:v2@db2.internal/app"
    );
    sink.mark_healthy();
    assert!(!url_handle.snapshot().is_stale());
    assert_eq!(url_handle.snapshot().version(), version_before);
}

#[r2e_core::test]
async fn on_demand_refresh_is_single_flight_and_supports_cooldown() {
    let yaml = r#"
db:
  password: "${infisical:DB_PASS}"
"#;
    let source =
        MockSecretSource::with_refresh_delay(&[("DB_PASS", "v1")], Duration::from_millis(40));

    let app = AppBuilder::new()
        .override_config(R2eConfig::from_yaml_str(yaml).unwrap())
        .with_secret_source("infisical", ArcSource(source.clone()))
        .load_config::<()>()
        .try_build_state()
        .await
        .unwrap();

    let live: LiveConfigRegistry = bean(app.state());
    let pass: LiveConfig<SecretString> = live.live_config("db.password");
    assert_eq!(pass.get().unwrap().expose_secret(), "v1");

    // Rotate upstream secret.
    source.set("DB_PASS", "v2");

    // 20 concurrent callers call `pass.refresh().await` simultaneously.
    let mut handles = Vec::new();
    for _ in 0..20 {
        let p = pass.clone();
        handles.push(r2e_core::rt::spawn(async move { p.refresh().await }));
    }
    for h in handles {
        let fresh = h.await.unwrap().unwrap();
        assert_eq!(fresh.expose_secret(), "v2");
    }
    // Single-flight coalescing: exactly ONE upstream `refresh()` call occurred.
    assert_eq!(source.refresh_calls.load(Ordering::SeqCst), 1);

    // Cooldown test.
    let source2 = MockSecretSource::new(&[("DB_PASS", "c1")]);
    let app2 = AppBuilder::new()
        .override_config(R2eConfig::from_yaml_str(yaml).unwrap())
        .with_secret_source("infisical", ArcSource(source2.clone()))
        .with_secret_refresh_cooldown(Duration::from_secs(60))
        .load_config::<()>()
        .try_build_state()
        .await
        .unwrap();
    let live2: LiveConfigRegistry = bean(app2.state());
    let pass2: LiveConfig<SecretString> = live2.live_config("db.password");
    source2.set("DB_PASS", "c2");
    assert_eq!(pass2.refresh().await.unwrap().expose_secret(), "c2");
    assert_eq!(source2.refresh_calls.load(Ordering::SeqCst), 1);
    // Immediate second refresh within cooldown is skipped without calling upstream.
    source2.set("DB_PASS", "c3");
    assert_eq!(pass2.refresh().await.unwrap().expose_secret(), "c2");
    assert_eq!(source2.refresh_calls.load(Ordering::SeqCst), 1);
}

#[r2e_core::test]
async fn secrets_are_redacted_in_debug_snapshots_and_deserialization_errors() {
    let raw_secret = "SUPER_SECRET_PASSWORD_987654321";
    let yaml = r#"
app:
  password: "${infisical:PASS}"
  port: "${infisical:BAD_PORT}"
"#;
    let source = MockSecretSource::new(&[("PASS", raw_secret), ("BAD_PORT", raw_secret)]);

    let app = AppBuilder::new()
        .override_config(R2eConfig::from_yaml_str(yaml).unwrap())
        .with_secret_source("infisical", ArcSource(source))
        .load_config::<()>()
        .try_build_state()
        .await
        .unwrap();

    let cfg: R2eConfig = bean(app.state());
    let live: LiveConfigRegistry = bean(app.state());
    let handle: LiveConfig<SecretString> = live.live_config("app.password");
    let secret_val = handle.get().unwrap();
    let snap = handle.snapshot();
    assert!(snap.is_secret());

    for rendered in [
        format!("{secret_val:?}"),
        format!("{cfg:?}"),
        format!("{snap:?}"),
        format!("{handle:?}"),
        format!("{:?}", ConfigValue::Secret(secret_val.clone())),
    ] {
        assert!(
            !rendered.contains(raw_secret),
            "secret leaked in Debug output: {rendered}"
        );
    }
    assert!(format!("{secret_val:?}").contains("[REDACTED]"));
    assert!(format!("{cfg:?}").contains("[REDACTED]"));
    assert!(format!("{snap:?}").contains("[REDACTED]"));

    // TypeMismatch on `FromConfigValue` must not leak secret.
    let err_u16 = cfg.get::<u16>("app.port").unwrap_err();
    assert!(!err_u16.to_string().contains(raw_secret));
    assert!(!format!("{err_u16:?}").contains(raw_secret));

    // SerdeConfig deserialization failure on a secret must not leak secret.
    #[derive(serde::Deserialize, Clone, Debug)]
    #[allow(dead_code)]
    struct AppPorts {
        port: u16,
    }
    let err_serde = <SerdeConfig<AppPorts> as r2e_core::ConfigProperties>::from_config(
        &cfg,
        Some("app"),
    )
    .unwrap_err();
    assert!(
        !err_serde.to_string().contains(raw_secret),
        "secret leaked in SerdeConfig error: {err_serde}"
    );
}

#[r2e_core::test]
async fn supervise_secret_watch_marks_stale_on_error_and_recovers() {
    struct FlakySecretWatcher {
        attempts: Arc<AtomicUsize>,
    }

    impl SecretSource for FlakySecretWatcher {
        fn resolve<'a>(
            &'a self,
            reference: &'a str,
        ) -> Pin<Box<dyn Future<Output = Result<SecretString, ConfigError>> + Send + 'a>> {
            Box::pin(async move {
                if reference == "PASS" {
                    Ok(SecretString::new("boot-v1"))
                } else {
                    Err(ConfigError::NotFound(reference.to_string()))
                }
            })
        }

        fn watch(
            self: Arc<Self>,
            ctx: SecretWatchContext,
            sink: SecretUpdateSink,
        ) -> Pin<Box<dyn Future<Output = Result<(), ConfigError>> + Send + 'static>> {
            Box::pin(async move {
                assert_eq!(ctx.references(), &["PASS".to_string()]);
                let n = self.attempts.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    return Err(ConfigError::Load("temporary network glitch".into()));
                }
                sink.set("PASS", "rotated-v2");
                Ok(())
            })
        }
    }

    let attempts = Arc::new(AtomicUsize::new(0));
    let watcher = Arc::new(FlakySecretWatcher {
        attempts: attempts.clone(),
    });
    struct Wrapper(Arc<FlakySecretWatcher>);
    impl SecretSource for Wrapper {
        fn resolve<'a>(
            &'a self,
            r: &'a str,
        ) -> Pin<Box<dyn Future<Output = Result<SecretString, ConfigError>> + Send + 'a>> {
            self.0.resolve(r)
        }
    }

    let app = AppBuilder::new()
        .override_config(R2eConfig::from_yaml_str("db:\n  pass: \"${vault:PASS}\"\n").unwrap())
        .with_secret_source("vault", Wrapper(watcher.clone()))
        .load_config::<()>()
        .try_build_state()
        .await
        .unwrap();

    let live: LiveConfigRegistry = bean(app.state());
    let handle: LiveConfig<SecretString> = live.live_config("db.pass");
    assert_eq!(handle.get().unwrap().expose_secret(), "boot-v1");

    let watch_ctx =
        SecretWatchContext::new("test", "vault", vec!["PASS".into()], CancelToken::new());
    supervise_secret_watch_with_backoff(
        watcher,
        watch_ctx,
        SecretUpdateSink::new("vault", live.clone()),
        Duration::from_millis(5),
        Duration::from_millis(10),
    )
    .await;

    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    assert!(!handle.snapshot().is_stale());
    assert_eq!(handle.get().unwrap().expose_secret(), "rotated-v2");
}

#[r2e_core::test]
async fn async_config_provider_reads_bootstrap_config_and_injects_secret_placeholder() {
    struct AsyncBootstrapReadingProvider;
    impl ConfigProvider for AsyncBootstrapReadingProvider {
        fn load<'a>(
            &'a self,
            config: &'a mut R2eConfig,
            _ctx: ConfigProviderContext<'a>,
        ) -> Pin<Box<dyn Future<Output = Result<(), ConfigError>> + Send + 'a>> {
            Box::pin(async move {
                // Async yield proves true async execution inside `try_build_state`.
                r2e_core::rt::sleep(Duration::from_millis(1)).await;
                let env_name = config.get::<String>("app.env")?;
                config.set(
                    "app.dsn",
                    ConfigValue::String(format!("postgres://{env_name}:${{vault:PASS}}@db")),
                );
                Ok(())
            })
        }
    }

    let source = MockSecretSource::new(&[("PASS", "async-pass")]);
    let app = AppBuilder::new()
        .override_config(R2eConfig::from_yaml_str("app:\n  env: prod\n").unwrap())
        .with_config_provider(AsyncBootstrapReadingProvider)
        .with_secret_source("vault", ArcSource(source))
        .load_config::<()>()
        .try_build_state()
        .await
        .unwrap();

    let cfg: R2eConfig = bean(app.state());
    assert_eq!(
        cfg.get::<String>("app.dsn").unwrap(),
        "postgres://prod:async-pass@db"
    );
    assert!(cfg.is_secret("app.dsn"));
}

#[r2e_core::test]
async fn override_secret_source_and_in_memory_source_replace_app_provider() {
    struct FailingProvider {
        build_calls: Arc<AtomicUsize>,
    }
    impl SecretProvider for FailingProvider {
        fn prefix(&self) -> &str {
            "infisical"
        }
        fn build<'a>(
            self: Box<Self>,
            _ctx: SecretProviderContext<'a>,
        ) -> Pin<Box<dyn Future<Output = Result<Arc<dyn SecretSource>, ConfigError>> + Send + 'a>>
        {
            self.build_calls.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Err(ConfigError::Load("should never be called".into())) })
        }
    }

    let build_calls = Arc::new(AtomicUsize::new(0));
    let mem = InMemorySecretSource::from([("DB_PASS", "mem-v1")]);
    assert!(
        !format!("{mem:?}").contains("mem-v1"),
        "InMemorySecretSource Debug must redact secret values"
    );

    let yaml = r#"
db:
  pass: "${infisical:DB_PASS}"
"#;
    let app = AppBuilder::new()
        .override_config(R2eConfig::from_yaml_str(yaml).unwrap())
        // Test pins the override BEFORE the app wires its real provider (first-wins).
        .override_secret_source("infisical", mem.clone())
        .with_secret_provider(FailingProvider {
            build_calls: build_calls.clone(),
        })
        .load_config::<()>()
        .try_build_state()
        .await
        .expect("override_secret_source must suppress real provider without duplicate error");

    assert_eq!(build_calls.load(Ordering::SeqCst), 0);
    let live: LiveConfigRegistry = bean(app.state());
    let pass: LiveConfig<SecretString> = live.live_config("db.pass");
    assert_eq!(pass.get().unwrap().expose_secret(), "mem-v1");

    // Mutate in-memory store and refresh on demand.
    mem.set("DB_PASS", "mem-v2");
    assert_eq!(pass.refresh().await.unwrap().expose_secret(), "mem-v2");

    // DisabledSecretSource fails with NotFound so `:default` works cleanly.
    let disabled_app = AppBuilder::new()
        .override_config(
            R2eConfig::from_yaml_str("a: \"${infisical:K:dev-fallback}\"\n").unwrap(),
        )
        .override_secret_source("infisical", DisabledSecretSource)
        .with_secret_provider(FailingProvider {
            build_calls: build_calls.clone(),
        })
        .load_config::<()>()
        .try_build_state()
        .await
        .unwrap();
    let dcfg: R2eConfig = bean(disabled_app.state());
    assert_eq!(dcfg.get::<String>("a").unwrap(), "dev-fallback");
    assert_eq!(build_calls.load(Ordering::SeqCst), 0);
}

#[r2e_core::test]
async fn dynamic_runtime_secret_lookup_and_provider_health_statuses() {
    let _env = crate::support::env_lock();
    crate::support::set_env("TEST_DYN_LOOKUP_ENV", "env-dyn-val");

    let mem = InMemorySecretSource::from([
        ("BOOT_KEY", "boot-val"),
        ("TENANT_42_DB_PASS", "tenant-42-secret"),
    ]);

    let app = AppBuilder::new()
        .override_config(R2eConfig::from_yaml_str("app:\n  boot: \"${infisical:BOOT_KEY}\"\n").unwrap())
        .with_secret_source("infisical", mem)
        .load_config::<()>()
        .try_build_state()
        .await
        .unwrap();

    let live: LiveConfigRegistry = bean(app.state());

    // Runtime dynamic lookup for secrets never declared in application.yaml.
    assert!(live.secret_source("infisical").is_some());
    assert!(live.secret_source("nonexistent").is_none());
    let t42 = live
        .resolve_secret("infisical", "TENANT_42_DB_PASS")
        .await
        .unwrap();
    assert_eq!(t42.expose_secret(), "tenant-42-secret");
    let via_ref = live
        .resolve_secret_ref("infisical:TENANT_42_DB_PASS")
        .await
        .unwrap();
    assert_eq!(via_ref.expose_secret(), "tenant-42-secret");
    let via_env = live
        .resolve_secret_ref("env:TEST_DYN_LOOKUP_ENV")
        .await
        .unwrap();
    assert_eq!(via_env.expose_secret(), "env-dyn-val");
    crate::support::remove_env("TEST_DYN_LOOKUP_ENV");

    // Introspection & health status.
    let statuses = live.secret_provider_statuses();
    assert_eq!(statuses.len(), 1);
    assert_eq!(statuses[0].prefix, "infisical");
    assert_eq!(statuses[0].referenced_count, 1);
    assert_eq!(statuses[0].stale_keys, 0);
    assert!(statuses[0].last_sync_at.is_some());
    assert!(statuses[0].is_healthy());
    assert!(!live.has_stale_secrets());

    let sink = SecretUpdateSink::new("infisical", live.clone());
    sink.set_all_errors("vault unreachable");
    let statuses_err = live.secret_provider_statuses();
    assert!(!statuses_err[0].is_healthy());
    assert_eq!(statuses_err[0].stale_keys, 1);
    assert_eq!(statuses_err[0].last_error.as_deref(), Some("vault unreachable"));
    assert!(live.has_stale_secrets());

    sink.mark_healthy();
    assert!(live.secret_provider_statuses()[0].is_healthy());
    assert!(!live.has_stale_secrets());
}

#[r2e_core::test]
async fn env_var_expansion_cannot_inject_external_secret_references() {
    let _env = crate::support::env_lock();
    crate::support::set_env("TEST_INJECTED_USER", "${infisical:ADMIN_SECRET}");

    let source = MockSecretSource::new(&[
        ("ADMIN_SECRET", "top-secret-admin-key"),
        ("DB_PASS", "db-pass-123"),
    ]);

    let yaml = r#"
db:
  dsn: "postgres://${TEST_INJECTED_USER}:${infisical:DB_PASS}@db.internal/app"
"#;
    let app = AppBuilder::new()
        .override_config(R2eConfig::from_yaml_str(yaml).unwrap())
        .with_secret_source("infisical", ArcSource(source))
        .load_config::<()>()
        .try_build_state()
        .await
        .unwrap();

    crate::support::remove_env("TEST_INJECTED_USER");

    let cfg: R2eConfig = bean(app.state());
    let dsn = cfg.get::<String>("db.dsn").unwrap();
    assert_eq!(
        dsn,
        "postgres://${infisical:ADMIN_SECRET}:db-pass-123@db.internal/app"
    );
    assert!(!dsn.contains("top-secret-admin-key"));
}

#[r2e_core::test]
async fn file_taint_is_preserved_when_combined_with_external_default_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let file_path = dir.path().join("api_token.txt");
    std::fs::write(&file_path, "SUPER_FILE_SECRET_777\n").unwrap();

    let yaml = format!(
        r#"
app:
  combo: "${{file:{}}}:${{infisical:MISSING_KEY:fallback-suffix}}"
"#,
        file_path.display()
    );
    let source = MockSecretSource::new(&[]); // MISSING_KEY absent -> falls back to default

    let app = AppBuilder::new()
        .override_config(R2eConfig::from_yaml_str(&yaml).unwrap())
        .with_secret_source("infisical", ArcSource(source))
        .load_config::<()>()
        .try_build_state()
        .await
        .unwrap();

    let cfg: R2eConfig = bean(app.state());
    assert_eq!(
        cfg.get::<String>("app.combo").unwrap(),
        "SUPER_FILE_SECRET_777:fallback-suffix"
    );
    assert!(cfg.is_secret("app.combo"));
    assert!(!format!("{cfg:?}").contains("SUPER_FILE_SECRET_777"));
}

#[r2e_core::test]
async fn single_flight_refresh_is_cancellation_safe() {
    let yaml = r#"
db:
  password: "${infisical:DB_PASS}"
"#;
    let source =
        MockSecretSource::with_refresh_delay(&[("DB_PASS", "v1")], Duration::from_millis(60));
    let app = AppBuilder::new()
        .override_config(R2eConfig::from_yaml_str(yaml).unwrap())
        .with_secret_source("infisical", ArcSource(source.clone()))
        .load_config::<()>()
        .try_build_state()
        .await
        .unwrap();

    let live: LiveConfigRegistry = bean(app.state());
    let pass: LiveConfig<SecretString> = live.live_config("db.password");
    source.set("DB_PASS", "v2-survives-cancel");

    let p1 = pass.clone();
    let p2 = pass.clone();

    // Leader caller times out after 10ms; second coalesced caller must still get the result.
    let leader = r2e_core::rt::spawn(async move {
        r2e_core::rt::timeout(Duration::from_millis(10), p1.refresh()).await
    });
    r2e_core::rt::sleep(Duration::from_millis(3)).await;
    let waiter = r2e_core::rt::spawn(async move { p2.refresh().await });

    assert!(leader.await.unwrap().is_err(), "leader should time out");
    let fresh = waiter
        .await
        .unwrap()
        .expect("coalesced waiter must still succeed after leader cancellation");
    assert_eq!(fresh.expose_secret(), "v2-survives-cancel");
    assert_eq!(source.refresh_calls.load(Ordering::SeqCst), 1);
}

#[r2e_core::test]
async fn refresh_prefix_uses_refresh_batch_once_and_marks_deleted_secrets_stale() {
    let yaml = r#"
app:
  k1: "${infisical:K1}"
  k2: "${infisical:K2}"
"#;
    let source = MockSecretSource::new(&[("K1", "k1-v1"), ("K2", "k2-v1")]);
    let app = AppBuilder::new()
        .override_config(R2eConfig::from_yaml_str(yaml).unwrap())
        .with_secret_source("infisical", ArcSource(source.clone()))
        .load_config::<()>()
        .try_build_state()
        .await
        .unwrap();

    let live: LiveConfigRegistry = bean(app.state());
    let k1: LiveConfig<SecretString> = live.live_config("app.k1");
    let k2: LiveConfig<SecretString> = live.live_config("app.k2");

    source.set("K1", "k1-v2");
    source.remove("K2");

    let changed = live.refresh_prefix("infisical").await.unwrap();
    assert_eq!(changed, 1);
    assert_eq!(source.refresh_batch_calls.load(Ordering::SeqCst), 1);
    assert_eq!(source.refresh_calls.load(Ordering::SeqCst), 0);

    assert_eq!(k1.get().unwrap().expose_secret(), "k1-v2");
    assert!(!k1.snapshot().is_stale());

    // Deleted secret keeps its previous value and is marked stale.
    assert_eq!(k2.get().unwrap().expose_secret(), "k2-v1");
    assert!(k2.snapshot().is_stale());
}

#[r2e_core::test]
async fn serde_deserialize_char_on_secret_does_not_leak_value() {
    let raw_secret = "ULTRA_SECRET_CHAR_LEAK_999";
    let source = MockSecretSource::new(&[("C", raw_secret)]);
    let app = AppBuilder::new()
        .override_config(R2eConfig::from_yaml_str("app:\n  c: \"${infisical:C}\"\n").unwrap())
        .with_secret_source("infisical", ArcSource(source))
        .load_config::<()>()
        .try_build_state()
        .await
        .unwrap();

    let cfg: R2eConfig = bean(app.state());
    #[derive(serde::Deserialize, Clone, Debug)]
    #[allow(dead_code)]
    struct CharCfg {
        c: char,
    }
    let err = <SerdeConfig<CharCfg> as ConfigProperties>::from_config(&cfg, Some("app"))
        .unwrap_err();
    assert!(
        !err.to_string().contains(raw_secret),
        "secret leaked in deserialize_char error: {err}"
    );
}

#[r2e_core::test]
async fn unreferenced_provider_without_yaml_section_is_skipped_cleanly() {
    let source = MockSecretSource::new(&[]);
    let yaml = r#"
app:
  pass: "${vault:PASS}"
"#;
    // All `${vault:...}` keys are pinned by `override_config_value`, and there is
    // no `vault:` section in YAML -> YamlConfiguredVaultProvider::build() is skipped.
    let app = AppBuilder::new()
        .override_config(R2eConfig::from_yaml_str(yaml).unwrap())
        .override_config_value("app.pass", "test-override-pass")
        .with_secret_provider(YamlConfiguredVaultProvider {
            expected_url: "https://never-used".into(),
            expected_token: "never-used".into(),
            source,
        })
        .load_config::<()>()
        .try_build_state()
        .await
        .expect("unreferenced provider without YAML section should be skipped cleanly");

    let cfg: R2eConfig = bean(app.state());
    assert_eq!(cfg.get::<String>("app.pass").unwrap(), "test-override-pass");
}
