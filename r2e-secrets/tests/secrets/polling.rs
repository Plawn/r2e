use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use r2e_core::config::{
    ConfigError, LiveConfig, LiveConfigRegistry, R2eConfig, SecretSource, SecretString,
    SecretUpdateSink, SecretWatchContext,
};
use r2e_core::rt::CancelToken;
use r2e_core::AppBuilder;
use r2e_secrets::{PollingConfig, PollingSecretEngine, SecretCache, SecretFetcher};

struct MockFetcher {
    secrets: RwLock<HashMap<String, SecretString>>,
    fail: RwLock<Option<String>>,
    one_calls: AtomicUsize,
    batch_calls: AtomicUsize,
}

impl MockFetcher {
    fn new(entries: &[(&str, &str)]) -> Arc<Self> {
        let map = entries
            .iter()
            .map(|(k, v)| ((*k).to_string(), SecretString::new(*v)))
            .collect();
        Arc::new(Self {
            secrets: RwLock::new(map),
            fail: RwLock::new(None),
            one_calls: AtomicUsize::new(0),
            batch_calls: AtomicUsize::new(0),
        })
    }

    fn set(&self, k: &str, v: &str) {
        self.secrets
            .write()
            .unwrap()
            .insert(k.to_string(), SecretString::new(v));
    }

    fn remove(&self, k: &str) {
        self.secrets.write().unwrap().remove(k);
    }

    fn set_fail(&self, err: Option<&str>) {
        *self.fail.write().unwrap() = err.map(str::to_string);
    }
}

struct ArcFetcher(Arc<MockFetcher>);

impl SecretFetcher for ArcFetcher {
    fn fetch_one<'a>(
        &'a self,
        reference: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<SecretString, ConfigError>> + Send + 'a>> {
        Box::pin(async move {
            self.0.one_calls.fetch_add(1, Ordering::SeqCst);
            if let Some(err) = self.0.fail.read().unwrap().clone() {
                return Err(ConfigError::Load(err));
            }
            self.0
                .secrets
                .read()
                .unwrap()
                .get(reference)
                .cloned()
                .ok_or_else(|| ConfigError::NotFound(reference.to_string()))
        })
    }

    fn fetch_batch<'a>(
        &'a self,
        references: &'a [&'a str],
    ) -> Pin<Box<dyn Future<Output = Result<HashMap<String, SecretString>, ConfigError>> + Send + 'a>>
    {
        let owned: Vec<String> = references.iter().map(|r| (*r).to_string()).collect();
        Box::pin(async move {
            self.0.batch_calls.fetch_add(1, Ordering::SeqCst);
            if let Some(err) = self.0.fail.read().unwrap().clone() {
                return Err(ConfigError::Load(err));
            }
            let guard = self.0.secrets.read().unwrap();
            let mut out = HashMap::new();
            for name in owned {
                if let Some(v) = guard.get(&name) {
                    out.insert(name, v.clone());
                }
            }
            Ok(out)
        })
    }
}

#[r2e_core::test]
async fn secret_cache_respects_ttl_invalidation_and_redacts_debug() {
    let cache = SecretCache::new(Some(Duration::from_millis(30)));
    cache.insert("API_KEY", SecretString::new("top-secret-42"));

    assert_eq!(
        cache.get("API_KEY").unwrap().expose_secret(),
        "top-secret-42"
    );
    let dbg = format!("{cache:?}");
    assert!(!dbg.contains("top-secret-42"));
    assert!(!dbg.contains("API_KEY"));

    r2e_core::rt::sleep(Duration::from_millis(45)).await;
    assert!(cache.get("API_KEY").is_none());

    cache.insert("K1", SecretString::new("v1"));
    cache.invalidate("K1");
    assert!(cache.get("K1").is_none());
}

#[r2e_core::test]
async fn polling_engine_caches_refreshes_rotates_and_tracks_staleness() {
    let fetcher = MockFetcher::new(&[("PASS", "v1"), ("HOST", "db1")]);
    let engine = Arc::new(PollingSecretEngine::new(
        ArcFetcher(fetcher.clone()),
        PollingConfig::default()
            .with_poll_interval(Some(Duration::from_millis(25)))
            .with_jitter_ratio(0.0),
    ));

    // Adapter to hand the same Arc<PollingSecretEngine> into AppBuilder.
    struct SharedEngine(Arc<PollingSecretEngine<ArcFetcher>>);
    impl SecretSource for SharedEngine {
        fn resolve<'a>(
            &'a self,
            r: &'a str,
        ) -> Pin<Box<dyn Future<Output = Result<SecretString, ConfigError>> + Send + 'a>> {
            self.0.resolve(r)
        }
        fn resolve_batch<'a>(
            &'a self,
            refs: &'a [&'a str],
        ) -> Pin<
            Box<dyn Future<Output = Result<HashMap<String, SecretString>, ConfigError>> + Send + 'a>,
        > {
            self.0.resolve_batch(refs)
        }
        fn refresh<'a>(
            &'a self,
            r: &'a str,
        ) -> Pin<Box<dyn Future<Output = Result<SecretString, ConfigError>> + Send + 'a>> {
            self.0.refresh(r)
        }
    }

    let yaml = r#"
db:
  url: "postgres://u:${vault:PASS}@${vault:HOST}/app"
"#;
    let app = AppBuilder::new()
        .override_config(R2eConfig::from_yaml_str(yaml).unwrap())
        .with_secret_source("vault", SharedEngine(engine.clone()))
        .load_config::<()>()
        .try_build_state()
        .await
        .unwrap();

    assert_eq!(fetcher.batch_calls.load(Ordering::SeqCst), 1);

    let live: LiveConfigRegistry = r2e_core::BeanAccess::get(app.state());
    let url: LiveConfig<SecretString> = live.live_config("db.url");
    assert_eq!(url.get().unwrap().expose_secret(), "postgres://u:v1@db1/app");

    // On-demand refresh bypasses cache and fetches latest value.
    fetcher.set("PASS", "v2-ondemand");
    assert_eq!(
        url.refresh().await.unwrap().expose_secret(),
        "postgres://u:v2-ondemand@db1/app"
    );
    assert_eq!(fetcher.one_calls.load(Ordering::SeqCst), 2); // PASS + HOST

    // Start polling watch directly and verify outage -> stale -> recovery -> rotation.
    let token = CancelToken::new();
    let watch_ctx = SecretWatchContext::new(
        "test",
        "vault",
        vec!["HOST".into(), "PASS".into()],
        token.clone(),
    );
    let task = r2e_core::rt::spawn(
        engine
            .clone()
            .watch(watch_ctx, SecretUpdateSink::new("vault", live.clone())),
    );

    // Trigger outage.
    fetcher.set_fail(Some("upstream down"));
    r2e_core::rt::sleep(Duration::from_millis(60)).await;
    assert!(url.snapshot().is_stale());
    assert_eq!(
        url.get().unwrap().expose_secret(),
        "postgres://u:v2-ondemand@db1/app"
    );

    // Recover and rotate both PASS and HOST atomically.
    fetcher.set_fail(None);
    fetcher.set("PASS", "v3-polled");
    fetcher.set("HOST", "db3");
    for _ in 0..30 {
        if !url.snapshot().is_stale() {
            break;
        }
        r2e_core::rt::sleep(Duration::from_millis(20)).await;
    }

    assert!(!url.snapshot().is_stale());
    assert_eq!(
        url.get().unwrap().expose_secret(),
        "postgres://u:v3-polled@db3/app"
    );

    token.cancel();
    r2e_core::rt::timeout(Duration::from_secs(1), task)
        .await
        .expect("watch must stop on shutdown token")
        .unwrap()
        .unwrap();
}

#[r2e_core::test]
async fn polling_engine_marks_deleted_secret_stale_and_refresh_prefix_uses_batch() {
    let fetcher = MockFetcher::new(&[("PASS", "p1"), ("HOST", "h1")]);
    let engine = Arc::new(PollingSecretEngine::new(
        ArcFetcher(fetcher.clone()),
        PollingConfig::default()
            .with_poll_interval(Some(Duration::from_millis(25)))
            .with_jitter_ratio(0.0),
    ));

    struct SharedEngine(Arc<PollingSecretEngine<ArcFetcher>>);
    impl SecretSource for SharedEngine {
        fn resolve<'a>(
            &'a self,
            r: &'a str,
        ) -> Pin<Box<dyn Future<Output = Result<SecretString, ConfigError>> + Send + 'a>> {
            self.0.resolve(r)
        }
        fn resolve_batch<'a>(
            &'a self,
            refs: &'a [&'a str],
        ) -> Pin<
            Box<dyn Future<Output = Result<HashMap<String, SecretString>, ConfigError>> + Send + 'a>,
        > {
            self.0.resolve_batch(refs)
        }
        fn refresh<'a>(
            &'a self,
            r: &'a str,
        ) -> Pin<Box<dyn Future<Output = Result<SecretString, ConfigError>> + Send + 'a>> {
            self.0.refresh(r)
        }
        fn refresh_batch<'a>(
            &'a self,
            refs: &'a [&'a str],
        ) -> Pin<
            Box<dyn Future<Output = Result<HashMap<String, SecretString>, ConfigError>> + Send + 'a>,
        > {
            self.0.refresh_batch(refs)
        }
    }

    let yaml = r#"
db:
  pass: "${vault:PASS}"
  host: "${vault:HOST}"
"#;
    let app = AppBuilder::new()
        .override_config(R2eConfig::from_yaml_str(yaml).unwrap())
        .with_secret_source("vault", SharedEngine(engine.clone()))
        .load_config::<()>()
        .try_build_state()
        .await
        .unwrap();

    let live: LiveConfigRegistry = r2e_core::BeanAccess::get(app.state());
    let pass: LiveConfig<SecretString> = live.live_config("db.pass");
    let host: LiveConfig<SecretString> = live.live_config("db.host");
    assert_eq!(fetcher.batch_calls.load(Ordering::SeqCst), 1);

    // `refresh_prefix` invokes `refresh_batch` -> 1 batch call, 0 single calls.
    fetcher.set("PASS", "p2");
    assert_eq!(live.refresh_prefix("vault").await.unwrap(), 1);
    assert_eq!(fetcher.batch_calls.load(Ordering::SeqCst), 2);
    assert_eq!(fetcher.one_calls.load(Ordering::SeqCst), 0);
    assert_eq!(pass.get().unwrap().expose_secret(), "p2");

    // Watch detects deleted secret and marks ONLY its key stale while keeping last value.
    let token = CancelToken::new();
    let watch_ctx = SecretWatchContext::new(
        "test",
        "vault",
        vec!["HOST".into(), "PASS".into()],
        token.clone(),
    );
    let task = r2e_core::rt::spawn(
        engine
            .clone()
            .watch(watch_ctx, SecretUpdateSink::new("vault", live.clone())),
    );

    fetcher.remove("PASS");
    for _ in 0..20 {
        if pass.snapshot().is_stale() {
            break;
        }
        r2e_core::rt::sleep(Duration::from_millis(15)).await;
    }

    assert!(pass.snapshot().is_stale());
    assert_eq!(pass.get().unwrap().expose_secret(), "p2");
    assert!(!host.snapshot().is_stale());
    assert_eq!(host.get().unwrap().expose_secret(), "h1");

    token.cancel();
    r2e_core::rt::timeout(Duration::from_secs(1), task)
        .await
        .expect("watch must stop")
        .unwrap()
        .unwrap();
}
