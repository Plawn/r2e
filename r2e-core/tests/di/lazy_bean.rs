//! `#[bean(lazy)]`: construction deferred to the first `get`.

use std::any::{type_name, TypeId};
use std::sync::atomic::Ordering;
use std::sync::Arc;

use r2e_core::beans::{AsyncBean, Bean, BeanContext, BeanError, BeanRegistry, Producer};
use r2e_core::config::ConfigKeyKind;
use r2e_core::type_list::TNil;

// ── Lazy beans (`#[bean(lazy)]` runtime path) ───────────────────────────────

use std::sync::atomic::AtomicUsize;

#[derive(Clone)]
pub struct Probe {
    pub calls: Arc<AtomicUsize>,
}

#[derive(Clone)]
pub struct LazyCounter {
    pub n: u32,
}

impl Bean for LazyCounter {
    type Error = ::std::convert::Infallible;
    type Deps = TNil;
    const LAZY: bool = true;
    fn dependencies() -> Vec<(TypeId, &'static str)> {
        vec![(TypeId::of::<Probe>(), type_name::<Probe>())]
    }
    fn build(ctx: &BeanContext) -> ::std::result::Result<Self, Self::Error> {
        ::std::result::Result::Ok({
            let probe = ctx.get::<Probe>();
            probe.calls.fetch_add(1, Ordering::SeqCst);
            LazyCounter { n: 5 }
        })
    }
}

#[r2e_core::test]
async fn lazy_bean_constructed_on_first_get_only() {
    let calls = Arc::new(AtomicUsize::new(0));
    let mut reg = BeanRegistry::new();
    reg.provide(Probe {
        calls: calls.clone(),
    });
    reg.register::<LazyCounter>();
    let ctx = reg.resolve().await.unwrap();
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "lazy bean must not build during resolve"
    );

    // Lazy first-touch uses `block_in_place`, which needs a worker thread.
    let ctx = r2e_core::rt::spawn(async move {
        assert_eq!(ctx.get::<LazyCounter>().n, 5);
        assert_eq!(ctx.get::<LazyCounter>().n, 5);
        ctx
    })
    .await
    .unwrap();
    drop(ctx);
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "factory must run exactly once"
    );
}

#[derive(Clone)]
struct LazyOuter {
    inner_n: u32,
}

impl Bean for LazyOuter {
    type Error = ::std::convert::Infallible;
    type Deps = TNil;
    const LAZY: bool = true;
    fn dependencies() -> Vec<(TypeId, &'static str)> {
        vec![(TypeId::of::<LazyCounter>(), type_name::<LazyCounter>())]
    }
    fn build(ctx: &BeanContext) -> ::std::result::Result<Self, Self::Error> {
        ::std::result::Result::Ok({
            LazyOuter {
                inner_n: ctx.get::<LazyCounter>().n,
            }
        })
    }
}

#[r2e_core::test]
async fn lazy_to_lazy_dependency_resolves_on_first_get() {
    let calls = Arc::new(AtomicUsize::new(0));
    let mut reg = BeanRegistry::new();
    reg.provide(Probe {
        calls: calls.clone(),
    });
    reg.register::<LazyCounter>();
    reg.register::<LazyOuter>();
    let ctx = reg.resolve().await.unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    let outer = r2e_core::rt::spawn(async move { ctx.get::<LazyOuter>() })
        .await
        .unwrap();
    assert_eq!(outer.inner_n, 5);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[derive(Clone)]
struct LazyAsyncThing {
    n: u32,
}

impl AsyncBean for LazyAsyncThing {
    type Error = ::std::convert::Infallible;
    type Deps = TNil;
    const LAZY: bool = true;
    fn dependencies() -> Vec<(TypeId, &'static str)> {
        vec![]
    }
    async fn build(_ctx: &BeanContext) -> ::std::result::Result<Self, Self::Error> {
        ::std::result::Result::Ok({
            tokio::task::yield_now().await;
            LazyAsyncThing { n: 9 }
        })
    }
}

#[r2e_core::test]
async fn lazy_async_bean_resolves_on_first_get() {
    let mut reg = BeanRegistry::new();
    reg.register_async::<LazyAsyncThing>();
    let ctx = reg.resolve().await.unwrap();

    let thing = r2e_core::rt::spawn(async move { ctx.get::<LazyAsyncThing>() })
        .await
        .unwrap();
    assert_eq!(thing.n, 9);
}

#[r2e_core::test]
async fn lazy_bean_missing_dependency_errors_at_resolve() {
    let mut reg = BeanRegistry::new();
    // Probe is neither provided nor registered.
    reg.register::<LazyCounter>();
    let err = reg.resolve().await.unwrap_err();
    match &err {
        BeanError::MissingDependency { bean, dependency } => {
            assert!(bean.contains("LazyCounter"), "bean: {bean}");
            assert!(dependency.contains("Probe"), "dependency: {dependency}");
        }
        other => panic!("expected MissingDependency, got {other:?}"),
    }
}

#[r2e_core::test]
async fn lazy_bean_registered_twice_is_duplicate() {
    let mut reg = BeanRegistry::new();
    reg.provide(Probe {
        calls: Arc::new(AtomicUsize::new(0)),
    });
    reg.register::<LazyCounter>();
    reg.register::<LazyCounter>();
    let err = reg.resolve().await.unwrap_err();
    assert!(matches!(err, BeanError::DuplicateBean { .. }));
}

#[r2e_core::test]
async fn lazy_bean_conflicting_with_provided_is_duplicate() {
    let mut reg = BeanRegistry::new();
    reg.provide(Probe {
        calls: Arc::new(AtomicUsize::new(0)),
    });
    reg.provide(LazyCounter { n: 1 });
    reg.register::<LazyCounter>();
    let err = reg.resolve().await.unwrap_err();
    assert!(matches!(err, BeanError::DuplicateBean { .. }));
}

struct EagerCounterProducer;

impl Producer for EagerCounterProducer {
    type Error = ::std::convert::Infallible;
    type Output = LazyCounter;
    type Deps = TNil;
    fn dependencies() -> Vec<(TypeId, &'static str)> {
        vec![]
    }
    async fn produce(_ctx: &BeanContext) -> ::std::result::Result<Self::Output, Self::Error> {
        ::std::result::Result::Ok(LazyCounter { n: 1 })
    }
}

#[r2e_core::test]
async fn lazy_bean_conflicting_with_eager_registration_is_duplicate() {
    let mut reg = BeanRegistry::new();
    reg.provide(Probe {
        calls: Arc::new(AtomicUsize::new(0)),
    });
    reg.register_producer::<EagerCounterProducer>();
    reg.register::<LazyCounter>();
    let err = reg.resolve().await.unwrap_err();
    assert!(matches!(err, BeanError::DuplicateBean { .. }));
}

#[r2e_core::test]
async fn lazy_default_superseded_by_later_registration() {
    let calls = Arc::new(AtomicUsize::new(0));
    let mut reg = BeanRegistry::new();
    reg.provide(Probe {
        calls: calls.clone(),
    });
    reg.register_default::<LazyCounter>();
    // A later registration of the same type silently replaces the default
    // instead of tripping the duplicate check.
    reg.register::<LazyCounter>();
    let ctx = reg.resolve().await.unwrap();

    let n = r2e_core::rt::spawn(async move { ctx.get::<LazyCounter>().n })
        .await
        .unwrap();
    assert_eq!(n, 5);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[derive(Clone)]
struct LazyCfgRequired;

impl Bean for LazyCfgRequired {
    type Error = ::std::convert::Infallible;
    type Deps = TNil;
    const LAZY: bool = true;
    fn dependencies() -> Vec<(TypeId, &'static str)> {
        vec![]
    }
    fn config_keys() -> Vec<(&'static str, &'static str, ConfigKeyKind)> {
        vec![("lazy.greeting", "String", ConfigKeyKind::Required)]
    }
    fn build(_ctx: &BeanContext) -> ::std::result::Result<Self, Self::Error> {
        ::std::result::Result::Ok(LazyCfgRequired)
    }
}

#[derive(Clone)]
pub struct LazyCfgOptional;

impl Bean for LazyCfgOptional {
    type Error = ::std::convert::Infallible;
    type Deps = TNil;
    const LAZY: bool = true;
    fn dependencies() -> Vec<(TypeId, &'static str)> {
        vec![]
    }
    fn config_keys() -> Vec<(&'static str, &'static str, ConfigKeyKind)> {
        vec![("lazy.greeting", "String", ConfigKeyKind::Optional)]
    }
    fn build(_ctx: &BeanContext) -> ::std::result::Result<Self, Self::Error> {
        ::std::result::Result::Ok(LazyCfgOptional)
    }
}

#[r2e_core::test]
async fn lazy_bean_required_config_key_missing_fails_at_resolve() {
    let mut reg = BeanRegistry::new();
    reg.provide(r2e_core::config::R2eConfig::empty());
    reg.register::<LazyCfgRequired>();
    let err = reg.resolve().await.unwrap_err();
    assert!(
        matches!(err, BeanError::MissingConfigKeys(_)),
        "got {err:?}"
    );
}

#[r2e_core::test]
async fn lazy_bean_required_config_key_present_resolves() {
    let mut config = r2e_core::config::R2eConfig::empty();
    config.set(
        "lazy.greeting",
        r2e_core::config::ConfigValue::String("hi".into()),
    );
    let mut reg = BeanRegistry::new();
    reg.provide(config);
    reg.register::<LazyCfgRequired>();
    assert!(reg.resolve().await.is_ok());
}

#[r2e_core::test]
async fn lazy_bean_optional_config_key_absent_is_fine() {
    let mut reg = BeanRegistry::new();
    reg.provide(r2e_core::config::R2eConfig::empty());
    reg.register::<LazyCfgOptional>();
    assert!(reg.resolve().await.is_ok());
}

#[r2e_core::test]
async fn unused_lazy_slots_release_the_graph_on_drop() {
    let calls = Arc::new(AtomicUsize::new(0));
    let weak = Arc::downgrade(&calls);
    let mut reg = BeanRegistry::new();
    reg.provide(Probe { calls });
    reg.register::<LazyCounter>();
    reg.register::<LazyOuter>();
    let ctx = reg.resolve().await.unwrap();
    let snapshot = ctx.clone();
    drop(ctx);
    assert_eq!(snapshot.get::<Probe>().calls.load(Ordering::SeqCst), 0);
    drop(snapshot);
    assert!(weak.upgrade().is_none(), "unused slots retained the graph");
}

#[derive(Clone)]
struct DeferredSource(Arc<AtomicUsize>);

#[r2e_core::prelude::bean(lazy)]
impl DeferredSource {
    async fn new(probe: Probe) -> Self {
        probe.calls.fetch_add(1, Ordering::SeqCst);
        Self(probe.calls)
    }
}

#[derive(Clone)]
struct DeferredMiddle(DeferredSource);

#[r2e_core::prelude::bean(lazy)]
impl DeferredMiddle {
    fn new(source: DeferredSource) -> Self {
        Self(source)
    }
}

#[derive(Clone)]
struct EagerReader(DeferredMiddle);

#[r2e_core::prelude::bean]
impl EagerReader {
    fn new(middle: DeferredMiddle) -> Self {
        Self(middle)
    }
}

#[r2e_core::test(flavor = "current_thread")]
async fn eager_reader_resolves_transitive_lazy_dependencies_once() {
    use r2e_core::type_list::BeanAccess;
    let calls = Arc::new(AtomicUsize::new(0));
    let app = r2e_core::AppBuilder::new()
        .register::<EagerReader>()
        .register::<DeferredSource>()
        .register::<DeferredMiddle>()
        .provide(Probe {
            calls: calls.clone(),
        })
        .try_build_state()
        .await
        .unwrap();
    let EagerReader(DeferredMiddle(DeferredSource(captured))) = app.state().get::<EagerReader>();
    assert!(Arc::ptr_eq(&calls, &captured));
    assert!(Arc::ptr_eq(
        &calls,
        &app.bean_context().as_ref().get::<DeferredSource>().0
    ));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[derive(Clone)]
struct Unavailable;

#[r2e_core::prelude::bean(lazy)]
impl Unavailable {
    async fn new() -> Result<Self, std::io::Error> {
        Err(std::io::Error::other("source unavailable"))
    }
}

#[derive(Clone)]
struct NeedsSource;

#[r2e_core::prelude::bean]
impl NeedsSource {
    fn new(_source: Unavailable) -> Self {
        Self
    }
}

#[r2e_core::test]
async fn eager_dependency_reports_the_lazy_constructor_error_at_boot() {
    let mut reg = BeanRegistry::new();
    reg.register::<NeedsSource>();
    reg.register_async::<Unavailable>();
    let error = reg.resolve().await.unwrap_err();
    let BeanError::BeanBuild { bean, source, .. } = error else {
        panic!("unexpected failure: {error}");
    };
    assert_eq!(bean, type_name::<Unavailable>());
    assert_eq!(source.to_string(), "source unavailable");
}
