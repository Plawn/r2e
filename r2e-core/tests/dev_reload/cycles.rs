//! Dev-reload partial rebuild: when the graph fingerprint changes between
//! two `build_state()` cycles in one process (the hot-patch situation),
//! only the changed beans — and their transitive dependents — are
//! reconstructed; every other instance carries over with its in-memory
//! state, and provided values are pinned from the previous cycle.
//!
//! The fingerprint change is driven through a config value (a real
//! production trigger under `r2e dev`), so no actual code patching is
//! needed: the whole flow runs in-process against the dev-reload statics.
//!
//! Everything lives in ONE test function: the dev-reload caches are
//! process-global, so parallel test functions would clobber each other.
use crate::serial::CommitCycle;
use r2e_core::beans::{Bean, BeanContext, BeanRegistry, PostConstruct, PreDestroy, Registrable};
use r2e_core::config::{ConfigKeyKind, ConfigValue, R2eConfig};
use r2e_core::decorators::decorator::{BeanDecoFill, SharedDecoSlot};
use r2e_core::type_list::BeanAccess;
use r2e_core::{AppBuilder, TCons, TNil};
use std::any::TypeId;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

static STABLE_BUILDS: AtomicU32 = AtomicU32::new(0);
static STABLE_PCS: AtomicU32 = AtomicU32::new(0);
static CONF_BUILDS: AtomicU32 = AtomicU32::new(0);
static CONF_PCS: AtomicU32 = AtomicU32::new(0);
static USES_STABLE_BUILDS: AtomicU32 = AtomicU32::new(0);
static USES_CONF_BUILDS: AtomicU32 = AtomicU32::new(0);
static DECORATED_BUILDS: AtomicU32 = AtomicU32::new(0);
static USES_DECORATED_BUILDS: AtomicU32 = AtomicU32::new(0);
static DISPOSES: AtomicU32 = AtomicU32::new(0);

/// Config-independent bean carrying mutable in-memory state (the counter):
/// the state must survive a partial rebuild triggered by *another* bean.
#[derive(Clone)]
struct Stable {
    counter: Arc<AtomicU32>,
}

impl Bean for Stable {
    type Error = ::std::convert::Infallible;
    type Deps = TNil;
    fn dependencies() -> Vec<(TypeId, &'static str)> {
        vec![]
    }
    fn build(_ctx: &BeanContext) -> ::std::result::Result<Self, Self::Error> {
        ::std::result::Result::Ok({
            STABLE_BUILDS.fetch_add(1, Ordering::SeqCst);
            Self {
                counter: Arc::new(AtomicU32::new(0)),
            }
        })
    }
    fn after_register(registry: &mut BeanRegistry) {
        registry.register_post_construct::<Self>();
    }
}

impl PostConstruct for Stable {
    fn post_construct(&self) -> r2e_core::runtime::lifecycle::LifecycleFuture<'_> {
        Box::pin(async move {
            STABLE_PCS.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
    }
}

impl Registrable for Stable {
    type Provided = Self;
    type Deps = TNil;
    fn register_into(registry: &mut BeanRegistry) {
        registry.register::<Self>();
    }
}

/// Bean whose fingerprint tracks the `dev.flip` config value: editing the
/// value between cycles is the stand-in for editing its constructor code.
#[derive(Clone)]
struct ConfDep {
    val: String,
}

impl Bean for ConfDep {
    type Error = ::std::convert::Infallible;
    type Deps = TNil;
    fn dependencies() -> Vec<(TypeId, &'static str)> {
        vec![]
    }
    fn config_keys() -> Vec<(&'static str, &'static str, ConfigKeyKind)> {
        vec![("dev.flip", "String", ConfigKeyKind::Required)]
    }
    fn build(ctx: &BeanContext) -> ::std::result::Result<Self, Self::Error> {
        ::std::result::Result::Ok({
            CONF_BUILDS.fetch_add(1, Ordering::SeqCst);
            let config: R2eConfig = ctx.get();
            Self {
                val: config.get::<String>("dev.flip").unwrap(),
            }
        })
    }
    fn after_register(registry: &mut BeanRegistry) {
        registry.register_post_construct::<Self>();
    }
}

impl PostConstruct for ConfDep {
    fn post_construct(&self) -> r2e_core::runtime::lifecycle::LifecycleFuture<'_> {
        Box::pin(async move {
            CONF_PCS.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
    }
}

impl Registrable for ConfDep {
    type Provided = Self;
    type Deps = TNil;
    fn register_into(registry: &mut BeanRegistry) {
        registry.register::<Self>();
    }
}

/// Depends on the config-independent bean → must be reused alongside it.
#[derive(Clone)]
struct UsesStable {
    #[allow(dead_code)]
    inner: Stable,
}

impl Bean for UsesStable {
    type Error = ::std::convert::Infallible;
    type Deps = TCons<Stable, TNil>;
    fn dependencies() -> Vec<(TypeId, &'static str)> {
        vec![(TypeId::of::<Stable>(), "Stable")]
    }
    fn build(ctx: &BeanContext) -> ::std::result::Result<Self, Self::Error> {
        ::std::result::Result::Ok({
            USES_STABLE_BUILDS.fetch_add(1, Ordering::SeqCst);
            Self { inner: ctx.get() }
        })
    }
}

impl Registrable for UsesStable {
    type Provided = Self;
    type Deps = TCons<Stable, TNil>;
    fn register_into(registry: &mut BeanRegistry) {
        registry.register::<Self>();
    }
}

/// Depends on the config-tracking bean → its fingerprint changes by
/// propagation, so it must rebuild and observe the fresh dependency.
#[derive(Clone)]
struct UsesConf {
    inner: ConfDep,
}

impl Bean for UsesConf {
    type Error = ::std::convert::Infallible;
    type Deps = TCons<ConfDep, TNil>;
    fn dependencies() -> Vec<(TypeId, &'static str)> {
        vec![(TypeId::of::<ConfDep>(), "ConfDep")]
    }
    fn build(ctx: &BeanContext) -> ::std::result::Result<Self, Self::Error> {
        ::std::result::Result::Ok({
            USES_CONF_BUILDS.fetch_add(1, Ordering::SeqCst);
            Self { inner: ctx.get() }
        })
    }
}

impl Registrable for UsesConf {
    type Provided = Self;
    type Deps = TCons<ConfDep, TNil>;
    fn register_into(registry: &mut BeanRegistry) {
        registry.register::<Self>();
    }
}

/// A decorator-fill target must rebuild every cycle because its shared slot is
/// backed by a OnceLock. Its dependents must rebuild with it, or they retain a
/// clone of the old target while the context exposes the new one.
#[derive(Clone)]
struct Decorated {
    identity: Arc<()>,
    slot: SharedDecoSlot,
}

impl Bean for Decorated {
    type Error = ::std::convert::Infallible;
    type Deps = TNil;
    fn dependencies() -> Vec<(TypeId, &'static str)> {
        vec![]
    }
    fn build(_ctx: &BeanContext) -> ::std::result::Result<Self, Self::Error> {
        ::std::result::Result::Ok({
            DECORATED_BUILDS.fetch_add(1, Ordering::SeqCst);
            Self {
                identity: Arc::new(()),
                slot: SharedDecoSlot::new(),
            }
        })
    }
    fn after_register(registry: &mut BeanRegistry) {
        registry.register_deco_fill::<Self>();
    }
}

impl BeanDecoFill for Decorated {
    fn __r2e_fill_decos(&self, _ctx: &BeanContext) {
        self.slot.fill(());
    }
}

impl Registrable for Decorated {
    type Provided = Self;
    type Deps = TNil;
    fn register_into(registry: &mut BeanRegistry) {
        registry.register::<Self>();
    }
}

#[derive(Clone)]
struct UsesDecorated {
    inner: Decorated,
}

impl Bean for UsesDecorated {
    type Error = ::std::convert::Infallible;
    type Deps = TCons<Decorated, TNil>;
    fn dependencies() -> Vec<(TypeId, &'static str)> {
        vec![(TypeId::of::<Decorated>(), "Decorated")]
    }
    fn build(ctx: &BeanContext) -> ::std::result::Result<Self, Self::Error> {
        ::std::result::Result::Ok({
            USES_DECORATED_BUILDS.fetch_add(1, Ordering::SeqCst);
            Self { inner: ctx.get() }
        })
    }
}

impl Registrable for UsesDecorated {
    type Provided = Self;
    type Deps = TCons<Decorated, TNil>;
    fn register_into(registry: &mut BeanRegistry) {
        registry.register::<Self>();
    }
}

/// Provided value (the `.provide()` path — e.g. an `Env`-built pool or a
/// shared store): a partial rebuild must pin the previous cycle's instance
/// so reused and rebuilt beans keep sharing it.
#[derive(Clone, Default)]
struct Store(Arc<Mutex<Vec<String>>>);

impl Store {
    fn contents(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
}

fn flip_config(value: &str, unrelated: &str) -> R2eConfig {
    let mut config = R2eConfig::empty();
    config.set("dev.flip", ConfigValue::String(value.into()));
    config.set("dev.unrelated", ConfigValue::String(unrelated.into()));
    config
}

macro_rules! cycle {
    ($flip:expr, $unrelated:expr, $store:expr) => {
        AppBuilder::new()
            .override_config(flip_config($flip, $unrelated))
            .load_config::<()>()
            .provide($store)
            .register::<Stable>()
            .register::<ConfDep>()
            .register::<UsesStable>()
            .register::<UsesConf>()
            .register::<Decorated>()
            .register::<UsesDecorated>()
            .build_state()
            .await
            .commit_cycle()
    };
}

#[derive(Clone)]
struct Disposable;

impl Bean for Disposable {
    type Error = ::std::convert::Infallible;
    type Deps = TNil;
    fn dependencies() -> Vec<(TypeId, &'static str)> {
        vec![]
    }
    fn build(_ctx: &BeanContext) -> ::std::result::Result<Self, Self::Error> {
        ::std::result::Result::Ok(Self)
    }
    fn after_register(registry: &mut BeanRegistry) {
        registry.register_pre_destroy::<Self>();
    }
}

impl PreDestroy for Disposable {
    fn pre_destroy(&self) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>> {
        Box::pin(async {
            DISPOSES.fetch_add(1, Ordering::SeqCst);
        })
    }
}

impl Registrable for Disposable {
    type Provided = Self;
    type Deps = TNil;
    fn register_into(registry: &mut BeanRegistry) {
        registry.register::<Self>();
    }
}

#[r2e_core::test]
async fn partial_rebuild_reuses_unchanged_beans_across_cycles() {
    // The dev-reload caches are process-global: hold them exclusively and
    // start cold, so a sibling test's cycles cannot leak into cycle 1.
    let _serial = crate::serial::dev_serial();
    r2e_core::invalidate_state_cache();
    // The caches only engage inside the hot-patch loop (`r2e::launch!` marks
    // it); this test drives the loop's build cycles by hand, so opt in.
    r2e_core::runtime::dev::mark_hot_reload_loop();

    // ── Cycle 1: cold start — everything builds once ────────────────────
    let app1 = cycle!("a", "x", Store::default());
    let state1 = app1.state().clone();

    assert_eq!(STABLE_BUILDS.load(Ordering::SeqCst), 1);
    assert_eq!(CONF_BUILDS.load(Ordering::SeqCst), 1);
    assert_eq!(USES_STABLE_BUILDS.load(Ordering::SeqCst), 1);
    assert_eq!(USES_CONF_BUILDS.load(Ordering::SeqCst), 1);
    assert_eq!(STABLE_PCS.load(Ordering::SeqCst), 1);
    assert_eq!(CONF_PCS.load(Ordering::SeqCst), 1);
    assert_eq!(DECORATED_BUILDS.load(Ordering::SeqCst), 1);
    assert_eq!(USES_DECORATED_BUILDS.load(Ordering::SeqCst), 1);
    assert_eq!(state1.get::<ConfDep>().val, "a");

    // Mutate in-memory state that must survive the next (partial) rebuild.
    state1.get::<Stable>().counter.store(7, Ordering::SeqCst);
    state1
        .get::<Store>()
        .0
        .lock()
        .unwrap()
        .push("persisted".into());

    // ── Cycle 2: `dev.flip` edited → only ConfDep's cone rebuilds ───────
    let app2 = cycle!("b", "x", Store::default());
    let state2 = app2.state().clone();

    assert_eq!(STABLE_BUILDS.load(Ordering::SeqCst), 1, "Stable reused");
    assert_eq!(
        USES_STABLE_BUILDS.load(Ordering::SeqCst),
        1,
        "dependent of an unchanged bean reused"
    );
    assert_eq!(CONF_BUILDS.load(Ordering::SeqCst), 2, "ConfDep rebuilt");
    assert_eq!(
        USES_CONF_BUILDS.load(Ordering::SeqCst),
        2,
        "dependent of a changed bean rebuilt by fingerprint propagation"
    );
    assert_eq!(
        STABLE_PCS.load(Ordering::SeqCst),
        1,
        "post_construct must not re-run on a reused instance"
    );
    assert_eq!(
        CONF_PCS.load(Ordering::SeqCst),
        2,
        "post_construct re-runs on a rebuilt instance"
    );

    // Same instance, state intact — not merely "a bean of the same type".
    assert_eq!(state2.get::<Stable>().counter.load(Ordering::SeqCst), 7);
    // The rebuilt cone observed the fresh config.
    assert_eq!(state2.get::<ConfDep>().val, "b");
    assert_eq!(state2.get::<UsesConf>().inner.val, "b");
    assert_eq!(DECORATED_BUILDS.load(Ordering::SeqCst), 2);
    assert_eq!(USES_DECORATED_BUILDS.load(Ordering::SeqCst), 2);
    assert!(Arc::ptr_eq(
        &state2.get::<Decorated>().identity,
        &state2.get::<UsesDecorated>().inner.identity,
    ));
    // The provided value was pinned from cycle 1; the fresh (empty) Store
    // handed to cycle 2 was discarded.
    assert_eq!(state2.get::<Store>().contents(), vec!["persisted"]);

    // ── Cycle 3: only an undeclared config key changed ───────────────────
    // The graph-level fingerprint must refresh R2eConfig without rebuilding
    // ordinary beans. Decorator targets and their dependents still rebuild.
    let app3 = cycle!("b", "y", Store::default());
    let state3 = app3.state().clone();

    assert_eq!(STABLE_BUILDS.load(Ordering::SeqCst), 1);
    assert_eq!(CONF_BUILDS.load(Ordering::SeqCst), 2);
    assert_eq!(USES_CONF_BUILDS.load(Ordering::SeqCst), 2);
    assert_eq!(CONF_PCS.load(Ordering::SeqCst), 2);
    assert_eq!(state3.get::<Stable>().counter.load(Ordering::SeqCst), 7);
    assert_eq!(state3.get::<Store>().contents(), vec!["persisted"]);
    assert_eq!(
        state3
            .get::<R2eConfig>()
            .get::<String>("dev.unrelated")
            .unwrap(),
        "y"
    );
    assert_eq!(DECORATED_BUILDS.load(Ordering::SeqCst), 3);
    assert_eq!(USES_DECORATED_BUILDS.load(Ordering::SeqCst), 3);
    assert!(Arc::ptr_eq(
        &state3.get::<Decorated>().identity,
        &state3.get::<UsesDecorated>().inner.identity,
    ));

    // ── Cycle 4: same fingerprint ───────────────────────────────────────
    // Ordinary factories remain skipped, but decorator targets cannot take
    // the monolithic full-cache fast path because their slots need refilling.
    let app4 = cycle!("b", "y", Store::default());
    let state4 = app4.state().clone();

    assert_eq!(STABLE_BUILDS.load(Ordering::SeqCst), 1);
    assert_eq!(CONF_BUILDS.load(Ordering::SeqCst), 2);
    assert_eq!(USES_CONF_BUILDS.load(Ordering::SeqCst), 2);
    assert_eq!(DECORATED_BUILDS.load(Ordering::SeqCst), 4);
    assert_eq!(USES_DECORATED_BUILDS.load(Ordering::SeqCst), 4);
    assert!(Arc::ptr_eq(
        &state4.get::<Decorated>().identity,
        &state4.get::<UsesDecorated>().inner.identity,
    ));

    // ── Explicit invalidation: the escape hatch forces a cold rebuild ───
    r2e_core::invalidate_state_cache();
    let app5 = cycle!("b", "y", Store::default());
    let state5 = app5.state().clone();

    assert_eq!(STABLE_BUILDS.load(Ordering::SeqCst), 2);
    assert_eq!(CONF_BUILDS.load(Ordering::SeqCst), 3);
    assert_eq!(STABLE_PCS.load(Ordering::SeqCst), 2);
    assert_eq!(
        state5.get::<Stable>().counter.load(Ordering::SeqCst),
        0,
        "invalidation drops carried state"
    );
    assert!(state5.get::<Store>().contents().is_empty());

    // ── Pre-destroy survives a same-fingerprint hot patch ───────────────
    // The first server future is dropped the same way Subsecond drops it on a
    // patch. The active replacement must rematerialize the disposer and keep
    // shutdown hooks even though startup lifecycle is already initialized.
    r2e_core::invalidate_state_cache();
    DISPOSES.store(0, Ordering::SeqCst);

    let first = AppBuilder::new()
        .register::<Disposable>()
        .build_state()
        .await
        .commit_cycle()
        .prepare("127.0.0.1:0");
    let first_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let first_server = r2e_core::rt::spawn(async move {
        first
            .run_with_listener(first_listener)
            .await
            .map_err(|e| e.to_string())
    });
    tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    first_server.abort();
    let _ = first_server.await;

    let second = AppBuilder::new()
        .register::<Disposable>()
        .build_state()
        .await
        .commit_cycle()
        .prepare("127.0.0.1:0");
    let stop = second.stop_handle();
    let second_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let second_server = r2e_core::rt::spawn(async move {
        second
            .run_with_listener(second_listener)
            .await
            .map_err(|e| e.to_string())
    });
    stop.stop();
    let result = tokio::time::timeout(std::time::Duration::from_secs(5), second_server)
        .await
        .expect("replacement server did not stop")
        .expect("replacement server task panicked");
    assert!(result.is_ok(), "replacement server failed: {result:?}");
    assert_eq!(DISPOSES.load(Ordering::SeqCst), 1);
}

// ── Plugin beans across cycles ───────────────────────────────────────────────

static PLUGIN_BUILDS: AtomicU32 = AtomicU32::new(0);
static USES_PLUGIN_BUILDS: AtomicU32 = AtomicU32::new(0);

/// A plugin provision. `identity` makes "the same instance" observable —
/// a rebuilt plugin hands out a NEW `Arc`.
#[derive(Clone)]
struct PluginBean {
    identity: Arc<()>,
}

struct CountingPlugin;

impl r2e_core::Plugin for CountingPlugin {
    type Provided = (PluginBean,);
    type Deps = ();
    type Config = ();
    type Controllers = ();

    async fn build(
        self,
        _deps: (),
        _config: Option<()>,
        _ctx: &mut r2e_core::plugin::PluginBuildContext,
    ) -> Result<(PluginBean,), r2e_core::plugin::PluginBuildError> {
        PLUGIN_BUILDS.fetch_add(1, Ordering::SeqCst);
        Ok((PluginBean {
            identity: Arc::new(()),
        },))
    }
}

/// An ordinary bean depending on a plugin provision — the split-brain victim.
#[derive(Clone)]
struct UsesPlugin {
    inner: PluginBean,
}

impl Bean for UsesPlugin {
    type Error = ::std::convert::Infallible;
    type Deps = TCons<PluginBean, TNil>;
    fn dependencies() -> Vec<(TypeId, &'static str)> {
        vec![(TypeId::of::<PluginBean>(), "PluginBean")]
    }
    fn build(ctx: &BeanContext) -> ::std::result::Result<Self, Self::Error> {
        ::std::result::Result::Ok({
            USES_PLUGIN_BUILDS.fetch_add(1, Ordering::SeqCst);
            Self { inner: ctx.get() }
        })
    }
}

impl Registrable for UsesPlugin {
    type Provided = Self;
    type Deps = TCons<PluginBean, TNil>;
    fn register_into(registry: &mut BeanRegistry) {
        registry.register::<Self>();
    }
}

#[r2e_core::test]
async fn a_rebuilt_plugin_bean_drags_its_dependents_with_it() {
    // Plugin nodes are `volatile`: their factory re-runs on EVERY cycle,
    // fingerprint or not (a patched plugin body must take effect, and the
    // effects have to be re-registered on the fresh router). A dependent that
    // is reused therefore keeps a clone of the previous cycle's provision while
    // the context exposes a brand new one — split-brain. In production shapes
    // that is a service holding a `Tenanted<T>` whose `GraphHandle` points at
    // the graph that was just dropped: every tenant lookup fails `NoSource`.
    let _serial = crate::serial::dev_serial();
    r2e_core::invalidate_state_cache();
    r2e_core::runtime::dev::mark_hot_reload_loop();
    PLUGIN_BUILDS.store(0, Ordering::SeqCst);
    USES_PLUGIN_BUILDS.store(0, Ordering::SeqCst);

    let app1 = AppBuilder::new()
        .plugin(CountingPlugin)
        .register::<UsesPlugin>()
        .build_state()
        .await
        .commit_cycle();
    let state1 = app1.state().clone();
    assert_eq!(PLUGIN_BUILDS.load(Ordering::SeqCst), 1);
    assert_eq!(USES_PLUGIN_BUILDS.load(Ordering::SeqCst), 1);
    assert!(Arc::ptr_eq(
        &state1.get::<PluginBean>().identity,
        &state1.get::<UsesPlugin>().inner.identity,
    ));

    // Cycle 2: identical fingerprint — the plugin still re-runs.
    let app2 = AppBuilder::new()
        .plugin(CountingPlugin)
        .register::<UsesPlugin>()
        .build_state()
        .await
        .commit_cycle();
    let state2 = app2.state().clone();

    assert_eq!(
        PLUGIN_BUILDS.load(Ordering::SeqCst),
        2,
        "a volatile plugin node re-runs every cycle"
    );
    assert!(
        !Arc::ptr_eq(
            &state1.get::<PluginBean>().identity,
            &state2.get::<PluginBean>().identity,
        ),
        "cycle 2 exposes a fresh provision"
    );
    assert_eq!(
        USES_PLUGIN_BUILDS.load(Ordering::SeqCst),
        2,
        "the dependent must rebuild with the plugin bean it captured"
    );
    assert!(
        Arc::ptr_eq(
            &state2.get::<PluginBean>().identity,
            &state2.get::<UsesPlugin>().inner.identity,
        ),
        "the dependent is holding the PREVIOUS cycle's plugin bean while the \
         graph exposes a new one"
    );
}

// ── The cached state is literally the same `Arc` (task #992) ─────────────────

static CACHE_CLONES: AtomicU32 = AtomicU32::new(0);

/// A bean that counts its own `Clone` calls and carries an identity `Arc`.
///
/// Both are needed: the clone counter proves no bean was pulled out of the
/// context and copied into a fresh HList, and `identity` proves the instance
/// itself carried over (not merely "a bean of the same type").
struct CloneCounted {
    identity: Arc<()>,
}

impl Clone for CloneCounted {
    fn clone(&self) -> Self {
        CACHE_CLONES.fetch_add(1, Ordering::SeqCst);
        Self {
            identity: Arc::clone(&self.identity),
        }
    }
}

impl Bean for CloneCounted {
    type Error = ::std::convert::Infallible;
    type Deps = TNil;
    fn dependencies() -> Vec<(TypeId, &'static str)> {
        vec![]
    }
    fn build(_ctx: &BeanContext) -> ::std::result::Result<Self, Self::Error> {
        ::std::result::Result::Ok(Self {
            identity: Arc::new(()),
        })
    }
}

impl Registrable for CloneCounted {
    type Provided = Self;
    type Deps = TNil;
    fn register_into(registry: &mut BeanRegistry) {
        registry.register::<Self>();
    }
}

/// A full cache hit must hand back the **same** `BeanState` — the same `Arc`,
/// not a rebuilt list of the same beans.
///
/// The monolithic fast path (`get_cached_state`) returns the stored state
/// verbatim, so the router of cycle 2 shares the router state of cycle 1 by
/// pointer. Re-running `build_hlist` there instead would allocate a new `Arc`
/// and clone every bean out of the context — cheap-looking, but it is a
/// per-patch copy of the whole graph and it breaks pointer identity for anyone
/// holding the previous state.
///
/// Since #992 that identity is observable directly: `BeanState::list()` borrows
/// the `Arc`'s contents, so two clones of one `Arc` yield the same address.
#[r2e_core::test]
async fn a_full_cache_hit_reuses_the_same_state_arc() {
    // Process-global dev-reload caches: hold them exclusively, start cold.
    let _serial = crate::serial::dev_serial();
    r2e_core::invalidate_state_cache();
    r2e_core::runtime::dev::mark_hot_reload_loop();
    CACHE_CLONES.store(0, Ordering::SeqCst);

    // Cycle 1: cold. Nothing about its cost is asserted — it is the baseline.
    let app1 = AppBuilder::new()
        .register::<CloneCounted>()
        .build_state()
        .await
        .commit_cycle();
    let state1 = app1.state().clone();
    let after_cold = CACHE_CLONES.load(Ordering::SeqCst);

    // Cycle 2: same graph, same provision list → full cache hit. No bean
    // registration, decorator fill or disposer forces a re-resolution here,
    // which is what makes the monolithic path eligible.
    let app2 = AppBuilder::new()
        .register::<CloneCounted>()
        .build_state()
        .await
        .commit_cycle();
    let state2 = app2.state().clone();

    assert_eq!(
        CACHE_CLONES.load(Ordering::SeqCst),
        after_cold,
        "a full cache hit rebuilt the state: it cloned beans out of the context \
         instead of handing back the cached `BeanState` as-is"
    );
    assert!(
        std::ptr::eq(state1.list(), state2.list()),
        "a full cache hit produced a different `Arc`: the cached state must be \
         reused by pointer, not rebuilt into a fresh list of the same beans"
    );

    // Reading the beans clones them, so this comes after the counter check.
    assert!(
        Arc::ptr_eq(
            &state1.get::<CloneCounted>().identity,
            &state2.get::<CloneCounted>().identity,
        ),
        "the reused state must hold the very same bean instance"
    );
}

#[derive(Clone, r2e_macros::Bean)]
struct CycleSignal {
    #[inject]
    shutdown: r2e_core::rt::ShutdownToken,
}

#[r2e_core::test]
async fn unchanged_graph_after_shutdown_has_a_live_signal_for_the_new_cycle() {
    let _serial = crate::serial::dev_serial();
    r2e_core::invalidate_state_cache();
    r2e_core::runtime::dev::mark_hot_reload_loop();
    for cycle in 1..=3 {
        let app = AppBuilder::new()
            .register::<CycleSignal>()
            .build_state()
            .await
            .commit_cycle();
        let signal = app.state().get::<CycleSignal>().shutdown;
        assert!(
            !signal.is_cancelled(),
            "cycle {cycle} inherited a stopped signal"
        );
        if cycle == 1 {
            // The next build reuses an unstarted graph and must guard its root.
            continue;
        }
        let running = app.prepare("127.0.0.1:0").start_in_process().await.unwrap();
        running.shutdown().await;
        assert!(signal.is_cancelled(), "cycle {cycle} missed shutdown");
    }
}

#[test]
fn eager_and_lazy_registration_modes_have_distinct_fingerprints() {
    let eager_fp = BeanRegistry::__fingerprint_for_mode(TypeId::of::<u32>(), "u32", false);
    let lazy_fp = BeanRegistry::__fingerprint_for_mode(TypeId::of::<u32>(), "u32", true);
    assert_ne!(eager_fp, lazy_fp);
}
