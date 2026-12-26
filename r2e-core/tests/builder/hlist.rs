//! Tests for the HList state path of the builder: `build_state()` /
//! `try_build_state()` materializing the provision list `P` into a value-level
//! HList, the retained `BeanContext`, and `register_override`.

use r2e_core::beans::{Bean, BeanContext, BeanRegistry, Registrable};
use r2e_core::type_list::BeanAccess;
use r2e_core::{AppBuilder, TNil};
use std::any::TypeId;

#[derive(Clone, Debug, PartialEq)]
struct Dep(u32);

#[derive(Clone, Debug, PartialEq)]
struct Greeter {
    salutation: String,
}

impl Bean for Greeter {
    type Error = ::std::convert::Infallible;
    type Deps = TNil;
    fn dependencies() -> Vec<(TypeId, &'static str)> {
        vec![]
    }
    fn build(_ctx: &BeanContext) -> ::std::result::Result<Self, Self::Error> {
        ::std::result::Result::Ok({
            Greeter {
                salutation: "hello".into(),
            }
        })
    }
}

impl Registrable for Greeter {
    type Provided = Self;
    type Deps = TNil;
    fn register_into(registry: &mut BeanRegistry) {
        registry.register::<Self>();
    }
}

/// Same provided type as [`Greeter`]'s default, used as an override.
#[derive(Clone)]
#[allow(dead_code)]
struct LoudGreeter;

impl Bean for LoudGreeter {
    type Error = ::std::convert::Infallible;
    type Deps = TNil;
    fn dependencies() -> Vec<(TypeId, &'static str)> {
        vec![]
    }
    fn build(_ctx: &BeanContext) -> ::std::result::Result<Self, Self::Error> {
        ::std::result::Result::Ok(LoudGreeter)
    }
}

#[r2e_core::test]
async fn build_state_materializes_hlist_from_provisions() {
    let app = AppBuilder::new()
        .provide(Dep(42))
        .register::<Greeter>()
        .build_state()
        .await;

    let state = app.state();
    assert_eq!(state.get::<Dep>(), Dep(42));
    assert_eq!(state.get::<Greeter>().salutation, "hello");
}

#[r2e_core::test]
async fn build_state_retains_bean_context() {
    let app = AppBuilder::new().provide(Dep(7)).build_state().await;
    // NB: `.as_ref()` so the inherent `BeanContext::get` wins over the
    // blanket `BeanAccess::get` (which would otherwise bind at the `Arc`).
    let ctx = app.bean_context();
    assert_eq!(ctx.as_ref().get::<Dep>(), Dep(7));
}

#[r2e_core::test]
async fn try_build_state_reports_duplicate_registration() {
    let err = AppBuilder::new()
        .register::<Greeter>()
        .register::<Greeter>()
        .try_build_state()
        .await
        .map(|_| ())
        .unwrap_err();
    assert!(
        err.to_string().contains("Greeter"),
        "unexpected error: {err}"
    );
}

#[r2e_core::test]
async fn register_override_replaces_default_without_growing_the_state() {
    // A default registration puts Greeter in the provision list once; the
    // override replaces the construction recipe without adding a second slot,
    // so `state.get::<Greeter>()` stays unambiguous.
    struct OverrideGreeter;
    impl r2e_core::beans::Producer for OverrideGreeter {
        type Output = Greeter;
        type Deps = TNil;
        fn dependencies() -> Vec<(TypeId, &'static str)> {
            vec![]
        }
        type Error = ::std::convert::Infallible;
        async fn produce(_ctx: &BeanContext) -> Result<Greeter, Self::Error> {
            Ok(Greeter {
                salutation: "LOUD HELLO".into(),
            })
        }
    }
    impl Registrable for OverrideGreeter {
        type Provided = Greeter;
        type Deps = TNil;
        fn register_into(registry: &mut BeanRegistry) {
            registry.register_producer::<Self>();
        }
    }

    let app = AppBuilder::new()
        .with_default_bean::<Greeter>()
        .register_override::<OverrideGreeter>()
        .build_state()
        .await;

    assert_eq!(app.state().get::<Greeter>().salutation, "LOUD HELLO");
}

#[r2e_core::test]
async fn build_state_empty_builder_yields_only_the_builtin_slots() {
    let app = AppBuilder::new().build_state().await;
    // `build_state` installs the list behind one `Arc` (`BeanState`), so the
    // per-request state clone the HTTP backend performs is a single refcount
    // bump — see `docs/claude/hot-path-clone-audit.md`.
    //
    // "Empty" is `BuiltinProvisions`, not `HNil`: `AppBuilder::new()` seeds
    // the graph with the one bean only the builder can mint, the injectable
    // `ShutdownToken`. Pinning the exact shape here is deliberate — anything
    // added to `BuiltinProvisions` lands in EVERY app's state HList and must
    // be a conscious decision.
    type Builtin = r2e_core::HCons<r2e_core::rt::ShutdownToken, r2e_core::HNil>;
    let _: &r2e_core::BeanState<Builtin> = app.state();
    let _: &Builtin = app.state(); // via `Deref`
}

#[r2e_core::test]
async fn build_state_after_raw_load_config_provides_unit_slot() {
    // `load_config::<()>()` pushes `()` onto the provision list; the unit
    // bean must be registered too or materializing the HList panics with
    // "Bean of type `()` not found in context".
    let app = AppBuilder::new().load_config::<()>().build_state().await;
    let _: () = app.state().get::<()>();
    assert!(app
        .bean_context()
        .try_get::<r2e_core::R2eConfig>()
        .is_some());
}

// ── Pre-state builder registration methods ──────────────────────────────────

use r2e_core::beans::{AsyncBean, PostConstruct, PreDestroy, Producer};
use r2e_core::config::{ConfigValue, R2eConfig};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[derive(Clone)]
struct Hooked {
    flag: Arc<AtomicBool>,
}

impl PostConstruct for Hooked {
    fn post_construct(&self) -> r2e_core::runtime::lifecycle::LifecycleFuture<'_> {
        Box::pin(async move {
            self.flag.store(true, Ordering::SeqCst);
            Ok(())
        })
    }
}

#[r2e_core::test]
async fn provide_with_post_construct_runs_hook_during_build_state() {
    let flag = Arc::new(AtomicBool::new(false));
    let app = AppBuilder::new()
        .provide_with_post_construct(Hooked { flag: flag.clone() })
        .build_state()
        .await;

    assert!(flag.load(Ordering::SeqCst), "post-construct hook must fire");
    let _: Hooked = app.state().get();
}

#[derive(Clone)]
struct Disposed {
    flag: Arc<AtomicBool>,
}

impl PreDestroy for Disposed {
    fn pre_destroy(&self) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>> {
        Box::pin(async move {
            self.flag.store(true, Ordering::SeqCst);
        })
    }
}

#[r2e_core::test]
async fn provide_with_pre_destroy_defers_hook_to_shutdown() {
    let flag = Arc::new(AtomicBool::new(false));
    let app = AppBuilder::new()
        .provide_with_pre_destroy(Disposed { flag: flag.clone() })
        .build_state()
        .await;

    let _: Disposed = app.state().get();
    // The disposal hook belongs to the shutdown phase — it must not run at
    // build time. (Hook execution order is covered by the registry tests.)
    assert!(!flag.load(Ordering::SeqCst));
}

#[derive(Clone, Debug, PartialEq)]
struct AsyncGreeter {
    salutation: String,
}

impl AsyncBean for AsyncGreeter {
    type Error = ::std::convert::Infallible;
    type Deps = TNil;
    fn dependencies() -> Vec<(TypeId, &'static str)> {
        vec![]
    }
    async fn build(_ctx: &BeanContext) -> ::std::result::Result<Self, Self::Error> {
        ::std::result::Result::Ok({
            tokio::task::yield_now().await;
            AsyncGreeter {
                salutation: "async hello".into(),
            }
        })
    }
}

#[r2e_core::test]
async fn with_default_async_bean_builds() {
    let app = AppBuilder::new()
        .with_default_async_bean::<AsyncGreeter>()
        .build_state()
        .await;
    assert_eq!(app.state().get::<AsyncGreeter>().salutation, "async hello");
}

struct GreeterProducer;

impl Producer for GreeterProducer {
    type Error = ::std::convert::Infallible;
    type Output = Greeter;
    type Deps = TNil;
    fn dependencies() -> Vec<(TypeId, &'static str)> {
        vec![]
    }
    async fn produce(_ctx: &BeanContext) -> ::std::result::Result<Self::Output, Self::Error> {
        ::std::result::Result::Ok({
            Greeter {
                salutation: "produced".into(),
            }
        })
    }
}

#[r2e_core::test]
async fn with_default_producer_builds() {
    let app = AppBuilder::new()
        .with_default_producer::<GreeterProducer>()
        .build_state()
        .await;
    assert_eq!(app.state().get::<Greeter>().salutation, "produced");
}

#[derive(Clone, Debug, PartialEq)]
struct FactoryMade(String);

#[r2e_core::test]
async fn with_bean_factory_reads_config() {
    let mut config = R2eConfig::empty();
    config.set("app.name", ConfigValue::String("factory-app".into()));

    let app = AppBuilder::new()
        .override_config(config)
        .load_config::<()>()
        .with_bean_factory(|config: &R2eConfig| {
            FactoryMade(config.get::<String>("app.name").unwrap())
        })
        .build_state()
        .await;

    assert_eq!(app.state().get::<FactoryMade>().0, "factory-app");
}

#[r2e_core::test]
async fn indexed_graph_checks_every_slot_including_forward_dependencies() {
    #[r2e_macros::producer]
    fn total(a: u8, b: u16, c: u32, d: i8, e: i16, f: i32, g: i64, h: u64, enabled: bool) -> i128 {
        assert!(enabled);
        i128::from(a)
            + i128::from(b)
            + i128::from(c)
            + i128::from(d)
            + i128::from(e)
            + i128::from(f)
            + i128::from(g)
            + i128::from(h)
    }

    // Exercise every slot after a Next step. The first provision (u8)
    // is in the short tail with ShutdownToken and the producer output.
    #[derive(Clone)]
    struct Padding<const N: usize>;

    let app = AppBuilder::new()
        .provide(1u8)
        .register::<Total>()
        .provide(2u16)
        .provide(3u32)
        .provide(4i8)
        .provide(5i16)
        .provide(6i32)
        .provide(7i64)
        .provide(8u64)
        .provide(true)
        .provide(Padding::<0>)
        .provide(Padding::<1>)
        .provide(Padding::<2>)
        .provide(Padding::<3>)
        .provide(Padding::<4>)
        .provide(Padding::<5>)
        .provide(Padding::<6>)
        .provide(Padding::<7>)
        .try_build_state()
        .await
        .unwrap();
    assert_eq!(app.state().get::<i128>(), 36);
}

/// The generic-helper bounds the migration guide prescribes: registration
/// needs no bound on `R`, a plugin pushes its group through `PushRequired`,
/// and the finishing helper checks the groups with `AllGroupsSatisfied`.
#[r2e_core::test]
async fn requirement_groups_compose_through_generic_helpers() {
    use r2e_core::builder::{NoState, Registered, WithPluginInstalled};
    use r2e_core::di::module::PushPluginCtrls;
    use r2e_core::plugin::PluginInstall;
    use r2e_core::type_list::{
        AllGroupsSatisfied, BeanState, ProvisionIndex, PushRequired, TAppend,
    };
    use r2e_core::BuildHList;

    #[r2e_macros::producer]
    fn sum(a: u8, b: u16) -> u32 {
        u32::from(a) + u32::from(b)
    }

    fn with_sum<P, R, Mods>(
        b: AppBuilder<NoState, P, R, Mods>,
    ) -> Registered<<Sum as Registrable>::Provided, <Sum as Registrable>::Deps, P, R, Mods> {
        b.register::<Sum>()
    }

    fn with_plugin<Pl, P, R, Mods>(
        b: AppBuilder<NoState, P, R, Mods>,
        plugin: Pl,
    ) -> WithPluginInstalled<Pl, P, R, Mods>
    where
        Pl: PluginInstall,
        P: TAppend<Pl::Provisions>,
        Pl::Required: PushRequired<R>,
        Pl::Controllers: PushPluginCtrls<Pl, Mods>,
    {
        b.plugin(plugin)
    }

    async fn finish<P, R, W>(
        b: AppBuilder<NoState, P, R>,
    ) -> AppBuilder<BeanState<<P as BuildHList>::Output>>
    where
        P: BuildHList + ProvisionIndex,
        R: AllGroupsSatisfied<P::Index, W>,
    {
        b.try_build_state().await.unwrap()
    }

    // `Sum`'s two dependencies are one group, satisfied by later provisions;
    // `Health` requires nothing, so it leaves the requirement list as it is.
    let builder = with_plugin(with_sum(AppBuilder::new()), r2e_core::builtins::Health)
        .provide(1u8)
        .provide(2u16);
    let app = finish(builder).await;
    assert_eq!(app.state().get::<u32>(), 3);
}

/// Over 150 provisions (crossing a full 128-slot `SuperBlock`, a trailing
/// 16-slot `Block`, and a short tail) build cleanly and verify dependencies
/// across every tier of the two-level `ProvisionIndex`.
#[r2e_core::test]
async fn superblock_graph_builds_above_150_beans() {
    use r2e_core::type_list::BeanLookup;
    #[derive(Clone, Debug, PartialEq, Eq)]
    struct SlotBean<const N: usize>(usize);

    #[derive(Clone)]
    struct CheckTiers(usize);

    #[r2e_macros::bean]
    impl CheckTiers {
        fn new(
            early: SlotBean<0>,
            mid_super: SlotBean<64>,
            super_edge: SlotBean<127>,
            next_block: SlotBean<128>,
            tail_bean: SlotBean<155>,
        ) -> Self {
            Self(early.0 + mid_super.0 + super_edge.0 + next_block.0 + tail_bean.0)
        }
    }

    macro_rules! provide_16 {
        ($b:expr, $base:expr) => {
            $b.provide(SlotBean::<{ $base + 0 }>($base + 0))
                .provide(SlotBean::<{ $base + 1 }>($base + 1))
                .provide(SlotBean::<{ $base + 2 }>($base + 2))
                .provide(SlotBean::<{ $base + 3 }>($base + 3))
                .provide(SlotBean::<{ $base + 4 }>($base + 4))
                .provide(SlotBean::<{ $base + 5 }>($base + 5))
                .provide(SlotBean::<{ $base + 6 }>($base + 6))
                .provide(SlotBean::<{ $base + 7 }>($base + 7))
                .provide(SlotBean::<{ $base + 8 }>($base + 8))
                .provide(SlotBean::<{ $base + 9 }>($base + 9))
                .provide(SlotBean::<{ $base + 10 }>($base + 10))
                .provide(SlotBean::<{ $base + 11 }>($base + 11))
                .provide(SlotBean::<{ $base + 12 }>($base + 12))
                .provide(SlotBean::<{ $base + 13 }>($base + 13))
                .provide(SlotBean::<{ $base + 14 }>($base + 14))
                .provide(SlotBean::<{ $base + 15 }>($base + 15))
        };
    }

    let b = AppBuilder::new().register::<CheckTiers>();
    let b = provide_16!(b, 0);
    let b = provide_16!(b, 16);
    let b = provide_16!(b, 32);
    let b = provide_16!(b, 48);
    let b = provide_16!(b, 64);
    let b = provide_16!(b, 80);
    let b = provide_16!(b, 96);
    let b = provide_16!(b, 112);
    let b = provide_16!(b, 128);
    let b = b
        .provide(SlotBean::<144>(144))
        .provide(SlotBean::<145>(145))
        .provide(SlotBean::<146>(146))
        .provide(SlotBean::<147>(147))
        .provide(SlotBean::<148>(148))
        .provide(SlotBean::<149>(149))
        .provide(SlotBean::<150>(150))
        .provide(SlotBean::<151>(151))
        .provide(SlotBean::<152>(152))
        .provide(SlotBean::<153>(153))
        .provide(SlotBean::<154>(154))
        .provide(SlotBean::<155>(155));

    let app = b.try_build_state().await.unwrap();
    assert_eq!(app.state().bean::<CheckTiers>().unwrap().0, 0 + 64 + 127 + 128 + 155);
    // Compile-time `HasBean` access (`state.get::<T>()`) also works at >150 beans
    // under the default `recursion_limit = 128` thanks to `HBlock` chunking.
    assert_eq!(app.state().get::<SlotBean<0>>(), SlotBean::<0>(0));
    assert_eq!(app.state().get::<SlotBean<127>>(), SlotBean::<127>(127));
    assert_eq!(app.state().get::<SlotBean<155>>(), SlotBean::<155>(155));
    assert_eq!(app.state().get::<CheckTiers>().0, 0 + 64 + 127 + 128 + 155);
}
