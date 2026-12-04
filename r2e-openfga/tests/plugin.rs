//! Tests for the `OpenFga` plugin: boot-time config validation (offline)
//! and the store/model lifecycle (against a real OpenFGA server via
//! `DevOpenFga` — requires Docker, `#[ignore]`d by default):
//!
//! ```bash
//! cargo test -p r2e-openfga --test plugin -- --ignored
//! ```

mod fake_fga;

use std::sync::atomic::{AtomicU32, Ordering};

use fake_fga::FakeFga;

use r2e_core::{AppBuilder, BeanAccess, R2eConfig};
use r2e_devservices::DevOpenFga;
use r2e_openfga::{FgaClient, OpenFga, OpenFgaHandle, OpenFgaRegistry};

r2e_openfga::model!(
    pub mod authz = inline "
model
  schema 1.1

type user

type document
  relations
    define viewer: [user]
    define editor: [user]
"
);

// A structurally different model (extra relation) for mismatch tests.
r2e_openfga::model!(
    pub mod authz_v2 = inline "
model
  schema 1.1

type user

type document
  relations
    define viewer: [user]
    define editor: [user]
    define owner: [user]
"
);

fn yaml(endpoint: &str, store: &str, extra: &str) -> R2eConfig {
    R2eConfig::from_yaml_str(&format!(
        "openfga:\n  endpoint: \"{endpoint}\"\n  store: \"{store}\"\n{extra}"
    ))
    .unwrap()
}

/// Unique store name per test invocation, so tests sharing the
/// workspace-session OpenFGA container never collide.
fn unique_store(tag: &str) -> String {
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    format!(
        "r2e-plugin-{tag}-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

// ── Boot-time config validation (offline) ──────────────────────────────

#[r2e_core::test]
#[should_panic(expected = "openfga.endpoint")]
async fn boot_fails_without_endpoint() {
    let config = R2eConfig::from_yaml_str("openfga:\n  store: \"x\"\n").unwrap();
    let _ = AppBuilder::new()
        .override_config(config)
        .load_config::<()>()
        .plugin(OpenFga::model(authz::MODEL))
        .build_state()
        .await;
}

#[r2e_core::test]
#[should_panic(expected = "openfga.store")]
async fn boot_fails_without_store() {
    let config =
        R2eConfig::from_yaml_str("openfga:\n  endpoint: \"http://localhost:1\"\n").unwrap();
    let _ = AppBuilder::new()
        .override_config(config)
        .load_config::<()>()
        .plugin(OpenFga::model(authz::MODEL))
        .build_state()
        .await;
}

#[r2e_core::test]
#[should_panic(expected = "verify mode")]
async fn boot_fails_on_model_id_in_apply_mode() {
    let config = R2eConfig::from_yaml_str(
        "openfga:\n  endpoint: \"http://localhost:1\"\n  store: \"x\"\n  model_id: \"m\"\n",
    )
    .unwrap();
    let _ = AppBuilder::new()
        .override_config(config)
        .load_config::<()>()
        .plugin(OpenFga::model(authz::MODEL))
        .build_state()
        .await;
}

/// `.plugin()` before `load_config()` is fine: `build` runs inside
/// `build_state()`, after the graph made `R2eConfig` available.
#[r2e_core::test]
async fn plugin_before_load_config_still_reads_config() {
    let config = R2eConfig::from_yaml_str("openfga:\n  enabled: false\n").unwrap();
    let app = AppBuilder::new()
        .override_config(config)
        .plugin(OpenFga::model(authz::MODEL))
        .load_config::<()>()
        .build_state()
        .await;
    let handle = app.state().get::<OpenFgaHandle>();
    assert!(handle.try_backend().is_none(), "enabled: false was honored");
}

/// `enabled: false` is a complete off-switch: no connection, no config
/// validation (no endpoint/store needed), and checks fail closed.
#[r2e_core::test]
async fn disabled_plugin_boots_offline_and_fails_closed() {
    let config = R2eConfig::from_yaml_str("openfga:\n  enabled: false\n").unwrap();
    let app = AppBuilder::new()
        .override_config(config)
        .load_config::<()>()
        .plugin(OpenFga::model(authz::MODEL))
        .build_state()
        .await;
    let state = app.state();

    let handle = state.get::<OpenFgaHandle>();
    assert!(handle.try_backend().is_none());

    let registry = state.get::<OpenFgaRegistry>();
    let err = registry
        .check("user:alice", "viewer", "document:readme")
        .await
        .expect_err("disabled plugin must fail closed");
    assert!(matches!(err, r2e_openfga::OpenFgaError::Disabled));
}

// ── Boot lifecycle (Docker) ────────────────────────────────────────────

async fn boot(config: R2eConfig) -> (OpenFgaHandle, OpenFgaRegistry, FgaClient) {
    let app = AppBuilder::new()
        .override_config(config)
        .load_config::<()>()
        .plugin(OpenFga::model(authz::MODEL))
        .build_state()
        .await;
    let state = app.state();
    (
        state.get::<OpenFgaHandle>(),
        state.get::<OpenFgaRegistry>(),
        state.get::<FgaClient>(),
    )
}

#[r2e_core::test]
#[ignore = "requires Docker"]
async fn boot_creates_store_and_applies_model() {
    let fga = DevOpenFga::shared().await;
    let store = unique_store("create");
    let (handle, registry, _) = boot(yaml(fga.grpc_endpoint(), &store, "")).await;

    // Store + model exist and are pinned on the handle.
    assert!(!handle.store_id().is_empty());
    assert!(!handle.model_id().is_empty());

    // The registry is live (a check against the fresh store runs and denies).
    let allowed = registry
        .check("user:alice", "viewer", "document:readme")
        .await
        .unwrap();
    assert!(!allowed);
}

#[r2e_core::test]
#[ignore = "requires Docker"]
async fn second_boot_reuses_identical_model() {
    let fga = DevOpenFga::shared().await;
    let store = unique_store("reuse");
    let (h1, _, _) = boot(yaml(fga.grpc_endpoint(), &store, "")).await;
    let (h2, _, _) = boot(yaml(fga.grpc_endpoint(), &store, "")).await;

    // Same store found by name, identical model NOT re-applied (append-only
    // hygiene): the pinned version is the same.
    assert_eq!(h1.store_id(), h2.store_id());
    assert_eq!(h1.model_id(), h2.model_id());
}

#[r2e_core::test]
#[ignore = "requires Docker"]
async fn changed_model_appends_new_version() {
    let fga = DevOpenFga::shared().await;
    let store = unique_store("append");
    let (h1, _, _) = boot(yaml(fga.grpc_endpoint(), &store, "")).await;

    let app = AppBuilder::new()
        .override_config(yaml(fga.grpc_endpoint(), &store, ""))
        .load_config::<()>()
        .plugin(OpenFga::model(authz_v2::MODEL))
        .build_state()
        .await;
    let h2 = app.state().get::<OpenFgaHandle>();

    assert_eq!(h1.store_id(), h2.store_id());
    assert_ne!(
        h1.model_id(),
        h2.model_id(),
        "changed model appends a new version"
    );
}

#[r2e_core::test]
#[ignore = "requires Docker"]
async fn verify_mode_accepts_matching_model_and_pins_it() {
    let fga = DevOpenFga::shared().await;
    let store = unique_store("verify-ok");
    let (h1, _, _) = boot(yaml(fga.grpc_endpoint(), &store, "")).await;

    let (h2, _, _) = boot(yaml(fga.grpc_endpoint(), &store, "  apply_model: false\n")).await;
    assert_eq!(h1.model_id(), h2.model_id());
}

#[r2e_core::test]
#[ignore = "requires Docker"]
#[should_panic(expected = "does not match")]
async fn verify_mode_rejects_mismatched_model() {
    let fga = DevOpenFga::shared().await;
    let store = unique_store("verify-bad");
    // Seed the store with the v1 model…
    let (_h, _, _) = boot(yaml(fga.grpc_endpoint(), &store, "")).await;

    // …then verify-boot with a different compiled-in model: startup must fail.
    let _ = AppBuilder::new()
        .override_config(yaml(fga.grpc_endpoint(), &store, "  apply_model: false\n"))
        .load_config::<()>()
        .plugin(OpenFga::model(authz_v2::MODEL))
        .build_state()
        .await;
}

#[r2e_core::test]
#[ignore = "requires Docker"]
#[should_panic(expected = "never creates stores")]
async fn verify_mode_rejects_missing_store() {
    let fga = DevOpenFga::shared().await;
    let store = unique_store("verify-nostore");
    let _ = boot(yaml(fga.grpc_endpoint(), &store, "  apply_model: false\n")).await;
}

/// End-to-end through the provided beans: typed grant via `FgaClient`, cached
/// check via `OpenFgaRegistry` — all against the plugin-managed store, with
/// the pinned model id on every request.
#[r2e_core::test]
#[ignore = "requires Docker"]
async fn typed_grant_and_check_through_plugin_beans() {
    let fga = DevOpenFga::shared().await;
    let store = unique_store("grant");
    let (_, registry, client) = boot(yaml(fga.grpc_endpoint(), &store, "")).await;

    let alice = authz::user::id("alice");
    let doc = authz::document::id("readme");

    assert!(!client
        .check(&alice, authz::document::viewer, &doc)
        .await
        .unwrap());
    client
        .grant(&alice, authz::document::viewer, &doc)
        .await
        .unwrap();
    assert!(client
        .check(&alice, authz::document::viewer, &doc)
        .await
        .unwrap());
    assert!(registry
        .check("user:alice", "viewer", "document:readme")
        .await
        .unwrap());
}

// ── Boot lifecycle (in-process fake server) ────────────────────────────

fn compiled() -> r2e_openfga::model_convert::CompiledModel {
    r2e_openfga::model_convert::compile_model(authz::MODEL).expect("test model compiles")
}

async fn boot_raw(yaml: &str) -> (OpenFgaHandle, OpenFgaRegistry) {
    let app = AppBuilder::new()
        .override_config(R2eConfig::from_yaml_str(yaml).unwrap())
        .load_config::<()>()
        .plugin(OpenFga::model(authz::MODEL))
        .build_state()
        .await;
    let state = app.state();
    (state.get::<OpenFgaHandle>(), state.get::<OpenFgaRegistry>())
}

#[r2e_core::test]
#[should_panic(expected = "requires `openfga.endpoint`")]
async fn boot_fails_on_empty_endpoint() {
    boot_raw("openfga:\n  endpoint: \"\"\n  store: \"x\"\n").await;
}

#[r2e_core::test]
#[should_panic(expected = "requires `openfga.store`")]
async fn boot_fails_on_empty_store_name() {
    boot_raw("openfga:\n  endpoint: \"http://127.0.0.1:1\"\n  store: \"\"\n").await;
}

#[r2e_core::test]
async fn fake_apply_creates_missing_store_and_writes_model() {
    let fake = FakeFga::default();
    // Unrelated stores, one per `ListStores` page: none may match.
    fake.add_store("01A", "other-a");
    fake.add_store("01B", "other-b");
    let endpoint = fake.start().await;

    let (handle, _) = boot_raw(&format!(
        "openfga:\n  endpoint: \"{endpoint}\"\n  store: \"app\"\n"
    ))
    .await;

    let st = fake.state.lock().unwrap();
    assert_eq!(st.created, vec!["app".to_owned()]);
    assert_eq!(st.written_models, 1);
    let created_id = st.stores.iter().find(|s| s.name == "app").unwrap().id.clone();
    let model_id = st.models[&created_id][0].id.clone();
    drop(st);

    assert!(handle.try_backend().is_some());
    assert_eq!(handle.store_id(), created_id);
    assert_eq!(handle.model_id(), model_id);
    assert_eq!(handle.backend().store_id(), created_id);
    assert_eq!(handle.backend().model_id(), Some(model_id.as_str()));
}

#[r2e_core::test]
async fn fake_apply_reuses_existing_store_and_identical_model() {
    let fake = FakeFga::default();
    fake.add_store("01OTHER", "other");
    // On the second `ListStores` page.
    fake.add_store("01APP", "app");
    fake.add_model("01APP", "01M1", &compiled());
    let endpoint = fake.start().await;

    let (handle, _) = boot_raw(&format!(
        "openfga:\n  endpoint: \"{endpoint}\"\n  store: \"app\"\n"
    ))
    .await;

    let st = fake.state.lock().unwrap();
    assert!(st.created.is_empty(), "existing store reused: {:?}", st.created);
    assert_eq!(st.written_models, 0, "identical latest model reused");
    drop(st);
    assert_eq!(handle.store_id(), "01APP");
    assert_eq!(handle.model_id(), "01M1");
}

#[r2e_core::test]
async fn fake_apply_picks_the_oldest_of_same_named_stores() {
    let fake = FakeFga::default();
    fake.add_store("01Z", "app");
    fake.add_store("01B", "app");
    let endpoint = fake.start().await;

    let (handle, _) = boot_raw(&format!(
        "openfga:\n  endpoint: \"{endpoint}\"\n  store: \"app\"\n"
    ))
    .await;
    assert_eq!(handle.store_id(), "01B");
    assert!(fake.state.lock().unwrap().created.is_empty());
}

#[r2e_core::test]
#[should_panic(expected = "stores are named `app`")]
async fn fake_verify_refuses_same_named_stores() {
    let fake = FakeFga::default();
    fake.add_store("01Z", "app");
    fake.add_store("01B", "app");
    let endpoint = fake.start().await;
    boot_raw(&format!(
        "openfga:\n  endpoint: \"{endpoint}\"\n  store: \"app\"\n  apply_model: false\n"
    ))
    .await;
}

#[r2e_core::test]
#[should_panic(expected = "does not exist and verify mode")]
async fn fake_verify_never_creates_a_missing_store() {
    let fake = FakeFga::default();
    let endpoint = fake.start().await;
    boot_raw(&format!(
        "openfga:\n  endpoint: \"{endpoint}\"\n  store: \"app\"\n  apply_model: false\n"
    ))
    .await;
}

#[r2e_core::test]
async fn fake_verify_pins_the_matching_latest_model() {
    let fake = FakeFga::default();
    fake.add_store("01APP", "app");
    fake.add_model("01APP", "01M1", &compiled());
    let endpoint = fake.start().await;

    let (handle, _) = boot_raw(&format!(
        "openfga:\n  endpoint: \"{endpoint}\"\n  store: \"app\"\n  apply_model: false\n"
    ))
    .await;
    assert_eq!(handle.model_id(), "01M1");
    assert_eq!(fake.state.lock().unwrap().written_models, 0);
}

#[r2e_core::test]
#[should_panic(expected = "does not match store")]
async fn fake_verify_rejects_a_mismatched_latest_model() {
    let fake = FakeFga::default();
    fake.add_store("01APP", "app");
    let v2 = r2e_openfga::model_convert::compile_model(authz_v2::MODEL).unwrap();
    fake.add_model("01APP", "01M2", &v2);
    let endpoint = fake.start().await;
    boot_raw(&format!(
        "openfga:\n  endpoint: \"{endpoint}\"\n  store: \"app\"\n  apply_model: false\n"
    ))
    .await;
}

#[r2e_core::test]
async fn fake_store_id_wins_over_store_name() {
    let fake = FakeFga::default();
    fake.add_store("01APP", "app");
    let endpoint = fake.start().await;

    let (handle, _) = boot_raw(&format!(
        "openfga:\n  endpoint: \"{endpoint}\"\n  store_id: \"01APP\"\n  store: \"elsewhere\"\n"
    ))
    .await;
    assert_eq!(handle.store_id(), "01APP");
    assert!(fake.state.lock().unwrap().created.is_empty());
}

#[r2e_core::test]
async fn fake_empty_store_id_falls_back_to_store_name() {
    let fake = FakeFga::default();
    fake.add_store("01APP", "app");
    let endpoint = fake.start().await;

    let (handle, _) = boot_raw(&format!(
        "openfga:\n  endpoint: \"{endpoint}\"\n  store_id: \"\"\n  store: \"app\"\n"
    ))
    .await;
    assert_eq!(handle.store_id(), "01APP");
}

#[r2e_core::test]
async fn fake_check_sends_store_pinned_model_and_tuple() {
    let fake = FakeFga::default();
    fake.add_store("01APP", "app");
    fake.add_model("01APP", "01M1", &compiled());
    let endpoint = fake.start().await;

    let (_, registry) = boot_raw(&format!(
        "openfga:\n  endpoint: \"{endpoint}\"\n  store: \"app\"\n  cache_enabled: false\n"
    ))
    .await;
    assert!(registry.check("user:alice", "viewer", "document:1").await.unwrap());

    let st = fake.state.lock().unwrap();
    assert_eq!(st.checks.len(), 1);
    let req = &st.checks[0];
    assert_eq!(req.store_id, "01APP");
    assert_eq!(req.authorization_model_id, "01M1");
    let key = req.tuple_key.as_ref().expect("tuple key sent");
    assert_eq!(
        (key.user.as_str(), key.relation.as_str(), key.object.as_str()),
        ("user:alice", "viewer", "document:1")
    );
}
