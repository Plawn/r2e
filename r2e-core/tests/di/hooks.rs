//! Registry-side hook queues filled by generated `after_register` code —
//! scheduled sources, event subscribers, background services, decorator
//! fills — plus the decorator slots those fills write into.
//!
//! Generated code is the only real caller, so each contract (one hook per
//! type, drained once, the fill visible through every clone) is pinned here
//! with hand-written impls of the hook traits.

use std::any::{Any, TypeId};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use r2e_core::beans::{BeanContext, BeanRegistry};
use r2e_core::decorators::decorator::{BeanDecoFill, DecoSlot, Decorate, SharedDecoSlot};
use r2e_core::di::scheduled_source::ScheduledSource;
use r2e_core::plugin::{Plugin, PluginBuildContext, PluginBuildError};
use r2e_core::rt::CancelToken;
use r2e_core::runtime::panic::PanicHookSlot;
use r2e_core::runtime::service::ServiceComponent;
use r2e_core::type_list::{BeanAccess, TNil};
use r2e_core::{AppBuilder, BeanError, EventSubscriber};

// ── Scheduled sources / event subscribers / services ────────────────────

#[derive(Clone)]
struct Ticker;

impl ScheduledSource for Ticker {
    fn scheduled_tasks_boxed(&self, _ctx: &BeanContext) -> Vec<Box<dyn Any + Send>> {
        vec![Box::new("tick")]
    }
}

#[derive(Clone)]
struct OtherTicker;

impl ScheduledSource for OtherTicker {
    fn scheduled_tasks_boxed(&self, _ctx: &BeanContext) -> Vec<Box<dyn Any + Send>> {
        Vec::new()
    }
}

#[test]
fn scheduled_sources_are_queued_once_per_type_and_drained() {
    let mut reg = BeanRegistry::new();
    reg.register_scheduled_source::<Ticker>();
    reg.register_scheduled_source::<Ticker>();
    reg.register_scheduled_source::<OtherTicker>();

    let names: Vec<&str> = reg.take_scheduled_sources().into_iter().map(|(n, _)| n).collect();
    assert_eq!(names.len(), 2, "one hook per bean type: {names:?}");
    assert!(names[0].ends_with("Ticker") && !names[0].ends_with("OtherTicker"));
    assert!(names[1].ends_with("OtherTicker"));
    assert!(reg.take_scheduled_sources().is_empty(), "drained by the first take");
}

#[r2e_core::test]
async fn a_scheduled_hook_reads_the_bean_from_the_resolved_graph() {
    let mut reg = BeanRegistry::new();
    reg.provide(Ticker);
    reg.register_scheduled_source::<Ticker>();
    let mut hooks = reg.take_scheduled_sources();
    let ctx = reg.resolve().await.unwrap();

    let (_, hook) = hooks.pop().unwrap();
    let tasks = hook(&ctx);
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0].downcast_ref::<&str>(), Some(&"tick"));
}

#[derive(Clone)]
struct Listener(Arc<AtomicUsize>);

impl EventSubscriber for Listener {
    fn subscribe(self) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        Box::pin(async move {
            self.0.fetch_add(1, Ordering::SeqCst);
        })
    }
}

#[derive(Clone)]
struct OtherListener;

impl EventSubscriber for OtherListener {
    fn subscribe(self) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        Box::pin(async {})
    }
}

#[r2e_core::test]
async fn event_subscribers_are_queued_once_per_type_and_drained() {
    let subscribed = Arc::new(AtomicUsize::new(0));
    let mut reg = BeanRegistry::new();
    reg.provide(Listener(subscribed.clone()));
    reg.register_event_subscriber::<Listener>();
    reg.register_event_subscriber::<Listener>();
    reg.register_event_subscriber::<OtherListener>();

    let hooks = reg.take_event_subscribers();
    assert!(reg.take_event_subscribers().is_empty(), "drained by the first take");
    let names: Vec<&str> = hooks.iter().map(|(n, _)| *n).collect();
    assert_eq!(names.len(), 2, "one hook per bean type: {names:?}");
    assert!(names[0].ends_with("Listener") && !names[0].ends_with("OtherListener"));
    assert!(names[1].ends_with("OtherListener"));

    let ctx = reg.resolve().await.unwrap();
    let (_, hook) = hooks.into_iter().next().unwrap();
    hook(&ctx).await;
    assert_eq!(subscribed.load(Ordering::SeqCst), 1);
}

struct Worker;

impl ServiceComponent for Worker {
    type Deps = TNil;

    fn from_context(_ctx: &BeanContext) -> Self {
        Worker
    }

    #[allow(clippy::manual_async_fn)]
    fn start(self, _shutdown: CancelToken) -> impl Future<Output = ()> + Send {
        async {}
    }
}

struct OtherWorker;

impl ServiceComponent for OtherWorker {
    type Deps = TNil;

    fn from_context(_ctx: &BeanContext) -> Self {
        OtherWorker
    }

    #[allow(clippy::manual_async_fn)]
    fn start(self, _shutdown: CancelToken) -> impl Future<Output = ()> + Send {
        async {}
    }
}

#[test]
fn service_sources_are_queued_once_per_type() {
    let mut reg = BeanRegistry::new();
    reg.register_service_source::<Worker>();
    reg.register_service_source::<Worker>();
    reg.register_service_source::<OtherWorker>();

    let names: Vec<&str> = reg.take_service_sources().into_iter().map(|(n, ..)| n).collect();
    assert_eq!(names.len(), 2, "one hook per service type: {names:?}");
    assert!(names[0].ends_with("Worker") && !names[0].ends_with("OtherWorker"));
    assert!(names[1].ends_with("OtherWorker"));
}

// ── Pinning ─────────────────────────────────────────────────────────────

#[test]
fn is_pinned_reports_only_pinned_types() {
    let mut reg = BeanRegistry::new();
    assert!(!reg.is_pinned(&TypeId::of::<Ticker>()));
    reg.provide(OtherTicker);
    assert!(!reg.is_pinned(&TypeId::of::<OtherTicker>()), "a plain provide is not a pin");
    reg.pin_provide(Ticker);
    assert!(reg.is_pinned(&TypeId::of::<Ticker>()));
    assert!(!reg.is_pinned(&TypeId::of::<OtherTicker>()));
}

// ── Decorator fills and slots ───────────────────────────────────────────

/// A bean whose "decorator set" is the number of fills it has seen, so the
/// test can tell a fill ran, ran once, and is visible through clones.
#[derive(Clone)]
struct Decorated {
    slot: SharedDecoSlot,
    fills: Arc<AtomicUsize>,
}

impl BeanDecoFill for Decorated {
    fn __r2e_fill_decos(&self, _ctx: &BeanContext) {
        let n = self.fills.fetch_add(1, Ordering::SeqCst) + 1;
        self.slot.fill(format!("fill #{n}"));
    }
}

#[r2e_core::test]
async fn deco_fill_runs_once_per_type_and_every_clone_sees_it() {
    let fills = Arc::new(AtomicUsize::new(0));
    let original = Decorated {
        slot: SharedDecoSlot::new(),
        fills: fills.clone(),
    };
    let mut reg = BeanRegistry::new();
    reg.provide(original.clone());
    reg.register_deco_fill::<Decorated>();
    reg.register_deco_fill::<Decorated>();
    let ctx = reg.resolve().await.unwrap();

    assert_eq!(fills.load(Ordering::SeqCst), 1, "one fill per bean type");
    let from_graph: Decorated = ctx.get();
    assert_eq!(from_graph.slot.get::<String>().map(String::as_str), Some("fill #1"));
    assert_eq!(
        original.slot.get::<String>().map(String::as_str),
        Some("fill #1"),
        "a clone taken before the fill shares it"
    );
    assert_eq!(original.slot.get::<u32>(), None, "wrong type reads as empty");
}

#[r2e_core::test]
async fn decorate_fills_a_hand_built_instance() {
    let ctx = BeanRegistry::new().resolve().await.unwrap();
    let bean = Decorated {
        slot: SharedDecoSlot::new(),
        fills: Arc::new(AtomicUsize::new(0)),
    };
    assert_eq!(bean.slot.get::<String>(), None);
    bean.decorate(&ctx);
    assert_eq!(bean.slot.get::<String>().map(String::as_str), Some("fill #1"));
}

#[test]
fn shared_deco_slot_first_fill_wins_across_clones() {
    let slot = SharedDecoSlot::new();
    let clone = slot.clone();
    clone.fill(1u32);
    slot.fill(2u32);
    assert_eq!(slot.get::<u32>(), Some(&1));
    assert_eq!(clone.get::<u32>(), Some(&1));
}

#[test]
fn deco_slot_fills_once_and_clones_empty() {
    let slot = DecoSlot::new();
    assert_eq!(slot.get::<u32>(), None);
    slot.fill(7u32);
    slot.fill(8u32);
    assert_eq!(slot.get::<u32>(), Some(&7), "first fill wins");
    assert_eq!(slot.get::<String>(), None, "wrong type reads as empty");
    assert_eq!(slot.clone().get::<u32>(), None, "a cloned core is unregistered");
}

// ── Panic hook slot reaches plugins ─────────────────────────────────────

#[derive(Clone)]
struct CapturedSlot(PanicHookSlot);

struct SlotCapturingPlugin;

impl Plugin for SlotCapturingPlugin {
    type Provided = (CapturedSlot,);
    type Deps = ();
    type Config = ();
    type Controllers = ();

    async fn build(
        self,
        _deps: (),
        _config: Option<()>,
        ctx: &mut PluginBuildContext,
    ) -> Result<(CapturedSlot,), PluginBuildError> {
        Ok((CapturedSlot(ctx.panic_hook_slot()),))
    }
}

#[r2e_core::test]
async fn plugins_see_the_apps_panic_hook() {
    let seen = Arc::new(Mutex::new(0usize));
    let state = AppBuilder::new()
        .on_panic(move |_report| *seen.lock().unwrap() += 1)
        .plugin(SlotCapturingPlugin)
        .build_state()
        .await;
    let slot = state.state().get::<CapturedSlot>();
    assert!(
        slot.0.get().is_some(),
        "the plugin build context must carry the app's panic-hook slot"
    );
}

// ── BeanError::source ───────────────────────────────────────────────────

#[test]
fn wrapping_bean_errors_expose_their_source() {
    use std::error::Error as _;

    let boxed = || -> Box<dyn std::error::Error + Send + Sync> { "inner".into() };
    let validation = || r2e_core::config::ConfigValidationError { errors: Vec::new() };
    let wrapping = [
        BeanError::PluginBuild {
            plugin: "p",
            source: boxed(),
        },
        BeanError::ConfigLoad {
            context: "Failed to load config",
            source: boxed(),
        },
        BeanError::ControllerConfig {
            controller: "C",
            source: validation(),
        },
        BeanError::EndpointConfig {
            endpoint: "E",
            source: validation(),
        },
    ];
    for err in &wrapping {
        assert!(err.source().is_some(), "{err:?} must expose its source");
    }
    let leaf = BeanError::DuplicateBean {
        type_name: "T".into(),
    };
    assert!(leaf.source().is_none());
}
