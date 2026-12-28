//! Application builder: two-phase assembly of an R2E app.
//!
//! - [`nostate`]: the pre-state phase (`AppBuilder<NoState>`) — bean/producer
//!   registration, config loading, plugin installation, `build_state`.
//! - [`typed`]: the typed phase (`AppBuilder<T>`) — controllers, plugins,
//!   layers, hooks, `build()` / `prepare()` / `serve()`.
//! - [`prepared`]: [`PreparedApp`] + the serving lifecycle (`run()`).
//! - [`task_registry`]: [`TaskRegistryHandle`] shared by scheduler/gRPC/plugins.
//! - [`ws_sessions`]: [`WsSessions`] — the tracked lane upgraded WebSocket
//!   sessions run on, so they participate in `shutdown_grace_period`.

mod app;
mod bootable;
mod lifecycle;
mod nostate;
mod prepared;
mod registration;
mod running;
mod serve_context;
mod shutdown;
mod task_registry;
mod typed;
#[cfg(feature = "ws")]
mod ws_sessions;

pub use app::{boot_error_report, exit_on_boot_error, launch, App};
pub use bootable::BootableApp;
pub use prepared::{PreparedApp, PER_WORKER_REQUIRES_SHARDING_MSG};
pub use registration::{
    ControllerTuple, RegisterController, RegisterControllers, RegisterModule, RegisterModules,
    SpawnService,
};
pub use running::RunningApp;
pub use serve_context::{BoundListener, HandoverIncoming, ServeContext, ServeHook};
pub use task_registry::{ScheduledTaskMarker, TaskRegistryHandle};
#[cfg(feature = "ws")]
pub use ws_sessions::WsSessions;

#[cfg(feature = "dev-reload")]
use shutdown::ShutdownRoot;
#[cfg(feature = "ws")]
use shutdown::disarm_ws_sessions;
use shutdown::{
    abort_started_work, drain_tracked_handles, plugin_data_or_default, post_drain_root,
    shutdown_root, PluginShutdownCell, PostDrainServices, ServiceHandles,
};

use crate::beans::{AsyncBean, Bean, BeanRegistry, Producer, Registrable};
use crate::beans::BuildHList;
use crate::controller::Controller;
use crate::di::meta::MetaRegistry;
use crate::di::module::{
    BeanList, ControllerDepsList, ExportsProvided, FeatureModule, ModEntry, ModuleAggregate,
    ModuleDepsSatisfied, ModuleEndpointSet, ModuleGroup, ModuleList, ModulePluginProvisions,
    ModulePlugins, ModuleProvided, ModuleScope, PushPluginCtrls, RequiredPluginsInstalled,
};
use crate::plugin::{DeferredAction, DeferredContext, PluginInstall, RoutesEffect};
use crate::rt::CancelToken;
use crate::runtime::lifecycle::{DrainHook, ShutdownHook, StartupHook, StopHandle};
use crate::runtime::service::{ServiceComponent, StopPhase};
use crate::type_list::{AllGroupsSatisfied, AllSatisfied, BeanState, ProvisionIndex, PushRequired, TAppend, TCons, TNil};
use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::marker::PhantomData;
use std::sync::Arc;
use std::time::Duration;
use tracing::info;

/// Builder returned by the NoState registration methods
/// ([`register`](AppBuilder::register), [`with_default_bean`](AppBuilder::with_default_bean), …):
/// `Provided` is pushed onto the provision list `P` and `Deps` is pushed, as
/// one group, onto the requirement list `R`.
///
/// `R` is a list of **requirement groups** — one type list per registration
/// (a bean's `Deps`, a plugin's `Required`, a module's `Imports`) — never a
/// flat list of beans: pushing a group is one cons cell, whatever the number
/// of dependencies, and `build_state()` checks it group by group
/// ([`AllGroupsSatisfied`](crate::type_list::AllGroupsSatisfied)).
pub type Registered<Provided, Deps, P, R, Mods> =
    AppBuilder<NoState, TCons<Provided, P>, TCons<Deps, R>, Mods>;

/// Builder returned by [`load_config`](AppBuilder::load_config): pushes the
/// typed config `C`, runtime [`LiveConfigRegistry`](crate::config::LiveConfigRegistry),
/// the raw [`R2eConfig`](crate::config::R2eConfig), and `C`'s nested section
/// types (`C::Children`) onto the provision list.
pub type WithLoadedConfig<C, P, R, Mods> = AppBuilder<
    NoState,
    TCons<
        C,
        TCons<
            crate::config::LiveConfigRegistry,
            TCons<
                crate::config::R2eConfig,
                <<C as crate::beans::LoadableConfig>::Children as TAppend<P>>::Output,
            >,
        >,
    >,
    R,
    Mods,
>;

/// Builder returned by [`plugin`](AppBuilder::plugin): the plugin's
/// `Provisions` join `P`, its `Required` (`Deps`) joins `R` as one group, and — when it
/// ships any — its `Controllers` are queued on `Mods` so `build_state()`
/// registers them. Nothing is checked at the call site; `Required` is verified
/// against the final provision list at `build_state()`.
pub type WithPluginInstalled<Pl, P, R, Mods> = AppBuilder<
    NoState,
    <P as TAppend<<Pl as PluginInstall>::Provisions>>::Output,
    <<Pl as PluginInstall>::Required as PushRequired<R>>::Output,
    <<Pl as PluginInstall>::Controllers as PushPluginCtrls<Pl, Mods>>::Output,
>;

/// Provision list after installing the plugins a module
/// [brings](FeatureModule::Plugins) — the `P` every later step of
/// `register_module` builds on.
pub type ModulePluginsP<M, P, R, Mods> =
    <<M as FeatureModule>::Plugins as ModulePlugins<P, R, Mods>>::OutP;

/// Requirement list after installing a module's brought plugins.
pub type ModulePluginsR<M, P, R, Mods> =
    <<M as FeatureModule>::Plugins as ModulePlugins<P, R, Mods>>::OutR;

/// Deferred-controller list after installing a module's brought plugins.
pub type ModulePluginsMods<M, P, R, Mods> =
    <<M as FeatureModule>::Plugins as ModulePlugins<P, R, Mods>>::OutMods;

/// Builder returned by
/// [`register_module`](registration::RegisterModule::register_module): the
/// plugins the module [brings](FeatureModule::Plugins) are installed first
/// (growing `P`/`R`/`Mods` exactly as `.plugin(..)` would), then the module's
/// `Exports` join the provision list `P`, its `Imports` join the requirement
/// list `R`, and the module is queued on `Mods` so `build_state()` registers
/// its controllers.
pub type ModuleRegistered<M, P, R, Mods> = AppBuilder<
    NoState,
    ModuleRegisteredP<M, P, R, Mods>,
    ModuleRegisteredR<M, P, R, Mods>,
    ModuleRegisteredMods<M, P, R, Mods>,
>;

/// The provision list [`ModuleRegistered`] carries — its brought plugins'
/// provisions plus the module's `Exports`. Split out of the builder alias so
/// the [`ModuleGroup`] fold can thread it through the next member.
pub type ModuleRegisteredP<M, P, R, Mods> =
    <<M as FeatureModule>::Exports as TAppend<ModulePluginsP<M, P, R, Mods>>>::Output;

/// The requirement list [`ModuleRegistered`] carries.
pub type ModuleRegisteredR<M, P, R, Mods> =
    TCons<<M as FeatureModule>::Imports, ModulePluginsR<M, P, R, Mods>>;

/// The pending-module list [`ModuleRegistered`] carries.
pub type ModuleRegisteredMods<M, P, R, Mods> = TCons<ModEntry<M>, ModulePluginsMods<M, P, R, Mods>>;

type ConsumerReg<T> =
    Box<dyn FnOnce(T) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> + Send>;

/// A queued controller-core `#[post_construct]` future, awaited at startup
/// before consumer registrations. State-free (the future already captures the
/// core `Arc`), so — unlike [`ConsumerReg`] — it carries no `T`.
type PostConstructReg = std::pin::Pin<
    Box<
        dyn std::future::Future<Output = Result<(), Box<dyn std::error::Error + Send + Sync>>>
            + Send,
    >,
>;

/// A queued `#[on_start]` hook with its declared `order`, collected from beans
/// (via [`BeanRegistry::register_on_start`](crate::beans::BeanRegistry::register_on_start))
/// and from controller cores (via [`Controller::on_start`](crate::Controller::on_start)).
/// Sorted by `order` (ascending, ties in registration order) and awaited in
/// sequence at startup, before the builder's [`StartupHook`] closures.
type OnStartReg = (i32, crate::beans::OnStartHook);

type LayerFn = Box<dyn FnOnce(crate::http::Routes) -> crate::http::Routes + Send>;

/// A meta consumer that drains typed metadata from the registry and returns
/// a router fragment to be merged into the application.
type MetaConsumer<T> = Box<dyn FnOnce(&MetaRegistry) -> crate::http::Routes<T> + Send>;

/// The provision list every [`AppBuilder::new`] starts from.
///
/// R2E provides exactly one bean before the app declares anything: the
/// [`ShutdownToken`](crate::rt::ShutdownToken). It is a **normal** bean — it
/// grows the compile-time provision list `P` like a hand-written
/// `.provide(...)`, it lands in the state HList, and a `#[module]` must list it
/// in `imports(...)` to inject it (there are no ambient beans). The only thing
/// special about it is that the builder writes the `.provide` for you, because
/// only the builder can mint a token on the app's shutdown lineage.
///
/// `WsSessions` is deliberately **not** here: generated `#[ws]` code reads it
/// from the bean context at registration, never from the state, so putting it
/// on `P` would only widen every app's state for nobody's benefit.
pub type BuiltinProvisions = TCons<crate::rt::ShutdownToken, TNil>;

/// Resolve the active profile: forced (`with_profile`) > `R2E_PROFILE` env >
/// `r2e.profile` config > `"default"`.
fn resolve_profile(forced: Option<&str>, config: &crate::config::R2eConfig) -> String {
    crate::config::resolve_profile(forced, Some(config))
}

/// The [`LiveConfigRegistry`](crate::config::LiveConfigRegistry) this
/// `load_config` cycle must hand to the bean graph.
///
/// Outside the Subsecond hot-patch loop — production, tests, anything that
/// never calls `dev::mark_hot_reload_loop()` — this is a plain
/// `LiveConfigRegistry::from_config`, one fresh registry per `load_config`.
///
/// **Inside** the loop the registry has a single identity for the whole
/// process: `#[live_config]` handles bind one slot of one registry forever, so
/// the surviving instance is re-seeded from the freshly loaded config rather
/// than replaced (see [`LiveConfigRegistry::reseed`] for the diff rules).
fn live_config_registry_for_cycle(
    config: &crate::config::R2eConfig,
    pinned_keys: std::collections::HashSet<String>,
    secret_graph: crate::config::templates::SecretGraphData,
    refresh_cooldown: Duration,
) -> crate::config::LiveConfigRegistry {
    #[cfg(feature = "dev-reload")]
    if crate::runtime::dev::hot_reload_loop_active() {
        let registry = crate::runtime::dev::carried_live_config_registry().unwrap_or_default();
        registry.reseed_with_secrets(config, pinned_keys, secret_graph, refresh_cooldown);
        crate::runtime::dev::carry_live_config_registry(&registry);
        return registry;
    }
    crate::config::LiveConfigRegistry::from_config_with_secrets(
        config,
        pinned_keys,
        secret_graph,
        refresh_cooldown,
    )
}

/// Deferred typed-config validation & registration closure stashed by
/// `load_config::<C>()` and executed in Phase 2 (`try_build_state().await`)
/// once async secret providers and `ConfigProvider::load` have completed.
type ConfigFinalizer = Box<
    dyn FnOnce(
            &crate::config::R2eConfig,
            &mut BeanRegistry,
        ) -> Result<(), crate::beans::BeanError>
        + Send,
>;

/// Phase-1 config snapshot held between `load_config::<C>()` (sync) and
/// `try_build_state().await` (async Phase 2).
struct PendingConfigLoad {
    raw: crate::config::RawLoadedConfig,
    finalizer: ConfigFinalizer,
}

/// Marker type: application state has not been set yet.
///
/// `AppBuilder<NoState>` is the initial phase returned by [`AppBuilder::new()`].
/// Call [`.with_state()`](AppBuilder::with_state) or [`.build_state()`](AppBuilder::build_state)
/// to transition to `AppBuilder<T>`.
#[derive(Clone)]
pub struct NoState;

/// Shared configuration that is independent of the application state type.
struct BuilderConfig {
    config: Option<crate::config::R2eConfig>,
    /// HTTP layers with their band; `build()` applies them sorted by band
    /// (stable, so install order holds within a band). See `LayerSlot`.
    custom_layers: Vec<(crate::plugin::LayerSlot, LayerFn)>,
    /// Transport-level router transforms, applied OUTERMOST — after
    /// `custom_layers` and both catch-panic slots. The wrapped service sees
    /// every request before any HTTP middleware; the inner HTTP router keeps
    /// its full middleware stack. Used by transport multiplexers (e.g. gRPC
    /// content-type routing) so non-HTTP traffic never crosses HTTP-shaped
    /// layers.
    router_wraps: Vec<LayerFn>,
    bean_registry: BeanRegistry,
    /// Deferred actions to be executed after state resolution.
    deferred_actions: Vec<DeferredAction>,
    /// Plugin data storage (type-erased, keyed by TypeId).
    plugin_data: HashMap<TypeId, Box<dyn Any + Send + Sync>>,
    /// Routes-stage plugin effects: queued by the Graph-stage deferred action
    /// and drained in `build()`, once every controller has registered.
    routes_effects: Vec<RoutesEffect>,
    /// Who installed the application's router fallback, once a registered
    /// route fragment carried one. A router has a single fallback: the second
    /// claim is a boot error naming both (see `claim_fallback`).
    fallback_origin: Option<FallbackOrigin>,
    /// Whether to install the pre-routing trailing-slash normalization rewrite.
    normalize_path: bool,
    /// Application callback invoked once per caught panic, set via
    /// [`AppBuilder::on_panic`]. A set-late shared slot: the two HTTP
    /// catch-panic install slots resolve it at `build()`, the executor pool
    /// (which the registry hands the same slot) reads it at panic time — so
    /// `on_panic` may be called before or after `build_state()`.
    panic_hook: crate::runtime::panic::PanicHookSlot,
    /// Whether the DevReload plugin has been applied (prevents double-install).
    dev_reload_applied: bool,
    /// Maximum time allowed for the tracked-handle join phase, applied to each
    /// handle on its own. `None` means wait indefinitely (default).
    shutdown_grace_period: Option<Duration>,
    /// Explicit HTTP-drain budget set on the builder, as a two-level option:
    /// the outer `None` means "not set — resolve from `server.drain-timeout`
    /// or the 30s default"; `Some(Some(d))` is
    /// [`AppBuilder::drain_timeout`]; `Some(None)` is the deliberate
    /// [`AppBuilder::drain_timeout_unbounded`] opt-out. Resolved once in
    /// `build_inner` via
    /// [`resolve_drain_timeout`](crate::runtime::drain::resolve_drain_timeout).
    drain_timeout: Option<Option<Duration>>,
    /// Active profile name, resolved from the forced profile
    /// ([`AppBuilder::with_profile`]), `R2E_PROFILE` env var, `r2e.profile`
    /// config key, or `"default"`.
    active_profile: String,
    /// Profile forced via [`AppBuilder::with_profile`]; wins over env/config
    /// detection. Set by test harnesses (no process-global env mutation).
    forced_profile: Option<String>,
    /// Base config file set via [`AppBuilder::with_config_file`]; used by
    /// `load_config` instead of the default `application.yaml`.
    config_file: Option<std::path::PathBuf>,
    /// Config keys stashed via [`AppBuilder::override_config_value`] before
    /// config is loaded; applied on top of whatever `load_config` produces
    /// (always drained *after* the base config, so they win).
    config_overrides: Vec<(String, crate::config::ConfigValue)>,
    /// Pre-loaded config stashed via [`AppBuilder::override_config`]; consumed
    /// by `load_config` in place of the disk read. Test harnesses and the
    /// dev-reload loop set it. Left `Some` at `build_state` (never consumed by
    /// a `load_config` call) is a panic — the config would be silently ignored.
    preloaded_config: Option<crate::config::R2eConfig>,
    /// External config providers applied during Phase 2 (`try_build_state`).
    config_providers: Vec<Arc<dyn crate::config::ConfigProvider>>,
    /// External secret providers applied during Phase 2 (`try_build_state`).
    secret_providers: Vec<Box<dyn crate::config::SecretProvider>>,
    /// Secret provider prefixes pinned via `override_secret_source` /
    /// `override_secret_provider` (first-wins test overrides; later
    /// `with_secret_*` registrations for these prefixes are silently ignored).
    pinned_secret_prefixes: std::collections::HashSet<String>,
    /// Optional minimum cooldown between on-demand refreshes of the same secret ref.
    secret_refresh_cooldown: Duration,
    /// Raw Phase-1 config load awaiting Phase-2 async finalization in `try_build_state`.
    pending_config: Option<PendingConfigLoad>,
    /// The live-config registry created by `load_config` (the very same
    /// `Arc`-shared instance handed to the bean registry and to provider watch
    /// tasks). Retained so a *late*
    /// [`AppBuilder::override_config_value`](AppBuilder::override_config_value)
    /// can patch and pin the live slot too, not just `R2eConfig`.
    live_config: Option<crate::config::LiveConfigRegistry>,
    /// Stop handle wired via [`AppBuilder::with_stop_handle`]; `prepare()`
    /// creates one lazily when absent.
    stop_handle: Option<StopHandle>,
    /// Pre-destroy disposers, drained from the resolved [`BeanContext`] at
    /// `build_state()` and folded into the async shutdown phase by
    /// [`AppBuilder::from_pre`].
    bean_disposers: Vec<crate::plugin::AsyncShutdownHook>,
    /// Per-worker service factories registered via
    /// [`AppBuilder::per_worker_service`]; run once inside every sharded
    /// worker before it serves (see [`crate::runtime::worker`]).
    per_worker_services: Vec<crate::runtime::worker::PerWorkerServiceFactory>,
    /// First boot failure recorded by a builder step that cannot return a
    /// `Result` — today only `load_config()`, a type-state transition in the
    /// middle of the chain. `try_build_state()` surfaces it before any bean is
    /// constructed, so a bad config file reaches `app_main!`'s exit-1 contract
    /// and `TestApp::try_boot` instead of panicking.
    deferred_boot_error: Option<crate::beans::BeanError>,
    /// `tracing` layers contributed with [`AppBuilder::tracing_layer`] and
    /// [`PluginSetupContext::tracing_layer`](crate::plugin::PluginSetupContext::tracing_layer);
    /// handed to the subscriber `build_state()` installs.
    tracing_layers: Vec<r2e_tracing::BoxedLayer>,
    /// Who contributed each entry of `tracing_layers`, index for index: a
    /// plugin's short name, or `app` for [`AppBuilder::tracing_layer`]. Only
    /// read to name the contributors when the layers have to be dropped.
    tracing_layer_sources: Vec<&'static str>,
    /// The per-type endpoint core store: one runtime core per endpoint type
    /// per builder, shared by every transport registration of that type.
    endpoint_cores: EndpointCores,
}

/// One runtime core per endpoint type per builder (#1215).
///
/// A type registered more than once — a controller mounted by two prefixed
/// modules — must not get two cores: the first registration constructs it,
/// the others take the same `Arc`, and only the first controller
/// registration fills its decorator slot and queues its lifecycle hooks. A
/// builder field (not a bean): dev-reload rebuilds the builder, hence the
/// store, on every cycle.
#[derive(Default)]
struct EndpointCores {
    /// The cores, keyed by the endpoint type's `TypeId`.
    cores: HashMap<TypeId, Arc<dyn Any + Send + Sync>>,
    /// Types registered with `register_controller` (directly or through a
    /// feature module).
    controllers: std::collections::HashSet<TypeId>,
}

impl BuilderConfig {
    /// Record a boot failure raised by an infallible-by-signature builder
    /// step. The **first** failure wins: later steps run against a degraded
    /// (empty) config and their follow-on errors would only bury the cause.
    fn record_boot_error(&mut self, err: crate::beans::BeanError) {
        if self.deferred_boot_error.is_none() {
            self.deferred_boot_error = Some(err);
        }
    }
}

/// Builder for assembling a R2E application.
///
/// Collects state, controller routes, and Tower layers, then produces an
/// `r2e::http::Routes` (or starts serving directly) with everything wired together.
///
/// # Two-phase builder
///
/// The builder starts in the `NoState` phase (`AppBuilder<NoState>`), where
/// you can call [`provide()`](Self::provide), [`register()`](Self::register),
/// and state-independent configuration methods. Transition to a typed phase
/// via:
///
/// - [`.with_state(state)`](AppBuilder::<NoState>::with_state) — provide a pre-built state directly.
/// - [`.build_state()`](AppBuilder::<NoState>::build_state) — resolve the bean graph and build state.
///
/// Plugins install with [`.plugin(p)`](AppBuilder::plugin) in the builder
/// phase, *before* the transition: their `build` runs as a graph node inside
/// `build_state()`. Once in the typed phase (`AppBuilder<T>`), you register
/// controllers, add hooks, and call `.build()` or `.serve()`.
pub struct AppBuilder<
    T: Clone + Send + Sync + 'static = NoState,
    P = BuiltinProvisions,
    R = TNil,
    Mods = TNil,
> {
    shared: BuilderConfig,
    state: T,
    /// The resolved bean graph, retained through the typed phase so controller
    /// cores (and background services) can be constructed by type via
    /// `ctx.get::<T>()`. An empty placeholder before `build_state()` and on the
    /// `with_state` path.
    bean_context: Arc<crate::beans::BeanContext>,
    routes: Vec<crate::http::Routes<T>>,
    startup_hooks: Vec<StartupHook<T>>,
    shutdown_hooks: Vec<ShutdownHook<T>>,
    drain_hooks: Vec<DrainHook<T>>,
    meta_registry: MetaRegistry,
    meta_consumers: Vec<MetaConsumer<T>>,
    consumer_registrations: Vec<ConsumerReg<T>>,
    /// Controller-core `#[post_construct]` futures, awaited at startup before
    /// `consumer_registrations`.
    post_construct_registrations: Vec<PostConstructReg>,
    /// `#[on_start]` hooks from beans and controller cores, awaited at startup
    /// (sorted by declared order) after the consumer registrations and before
    /// the plugin serve hooks and the builder's `on_start` closures.
    on_start_hooks: Vec<OnStartReg>,
    /// Serve hooks from plugins (called when server starts).
    /// Tasks already capture their state, so only the token is needed.
    serve_hooks: Vec<ServeHook>,
    /// Shutdown hooks from plugins (sync).
    plugin_shutdown_hooks: Vec<Box<dyn FnOnce() + Send>>,
    /// Shutdown hooks from plugins (async, awaited during shutdown).
    plugin_async_shutdown_hooks: Vec<crate::plugin::AsyncShutdownHook>,
    /// Plugin hooks awaited **after** the HTTP drain, the tracked-handle join
    /// and the after-drain services, right before `on_stop`
    /// ([`DeferredContext::on_shutdown_after_drain_async`]).
    plugin_post_drain_async_hooks: Vec<crate::plugin::AsyncShutdownHook>,
    /// Controller-core `#[pre_destroy]` disposal hooks, pushed in registration
    /// order as controllers register and folded into the ordered async-shutdown
    /// list at `build_inner` (reversed there so later-registered controllers
    /// dispose first), after the plugin async hooks and before the bean disposers.
    controller_disposers: Vec<crate::plugin::AsyncShutdownHook>,
    _provided: PhantomData<P>,
    _required: PhantomData<R>,
    /// Pending feature modules whose controllers `build_state()` registers.
    _modules: PhantomData<Mods>,
}

// ── Removed post-state plugin API (migration diagnostics) ───────────────────

mod post_state_removed {
    /// Sealed: outside this module nothing can name — let alone implement —
    /// this trait, which is the point.
    pub trait Sealed {}
}

/// Marker for the **removed** post-state plugin API.
///
/// Nothing implements it (its supertrait is sealed and unimplemented), so the
/// only thing it can do is turn a leftover
/// [`AppBuilder::with`](AppBuilder::with) call into a compile error that names
/// the migration. See `docs/migration/plugin-api.md`.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "`AppBuilder::with` was removed: install `{Self}` with `.plugin(..)` BEFORE `build_state()` (see docs/migration/plugin-api.md)",
    label = "the post-state plugin API is gone",
    note = "there is only one plugin kind now: implement `r2e::Plugin` for `{Self}` (an async `build(self, deps, config, ctx)`) and install it with `.plugin({Self})` before `build_state()`",
    note = "post-state effects moved onto `PluginBuildContext`: `add_layer` (Graph), `after_routes` (Routes), `wrap_router` (Finalize, the replacement for `should_be_last()`)"
)]
pub trait PostStatePluginRemoved: post_state_removed::Sealed {}

// ── Conditional assembly (any phase) ────────────────────────────────────────

impl<T: Clone + Send + Sync + 'static, P, R, Mods> AppBuilder<T, P, R, Mods> {
    /// **Removed.** The post-state plugin API (`.with(plugin)` after
    /// `build_state()`) no longer exists; there is one plugin kind, installed
    /// with [`.plugin(..)`](AppBuilder::plugin) *before* `build_state()`.
    ///
    /// This shim exists only so the leftover call fails at **compile time**
    /// with a message that names the migration instead of a bare "no method
    /// `with`". Its bound, [`PostStatePluginRemoved`], is implemented by
    /// nothing. See `docs/migration/plugin-api.md`.
    #[doc(hidden)]
    #[deprecated(
        note = "`AppBuilder::with` was removed with the post-state plugin API: implement `Plugin` and install it with `.plugin(..)` BEFORE `build_state()` — see docs/migration/plugin-api.md"
    )]
    pub fn with<Pl: PostStatePluginRemoved>(self, _plugin: Pl) -> Self {
        self
    }
    /// Returns a reference to the loaded [`R2eConfig`](crate::config::R2eConfig),
    /// if any — available after `load_config` / `override_config`.
    ///
    /// This is the **non-DI** read of the config (tests, `main`, a value needed
    /// before the graph exists). It is *not* how a plugin gets its settings: a
    /// plugin whose behaviour depends on config declares `type Config` (a
    /// `ConfigProperties` struct) + `CONFIG_PREFIX` and merges builder field >
    /// file > default inside `build`, where the section is handed to it
    /// already loaded — so `.plugin()` and `load_config()` can be called in
    /// any order. Never cut the builder chain to read this and construct a
    /// plugin from it; `Cors::new()` (`cors.*`), `HttpTrace::new()`
    /// (`trace.*`) and `OpenApiPlugin::default()` (`openapi.*`) show the
    /// pattern. See `docs/claude/plugins.md` § Typed Config.
    pub fn r2e_config(&self) -> Option<&crate::config::R2eConfig> {
        self.shared.config.as_ref()
    }

    /// Conditionally apply a builder transformation.
    ///
    /// `f` must return the **same** builder type, so it may call `Self -> Self`
    /// methods (custom layers, plugins, config toggles) but **not** type-changing
    /// methods like `register`: a runtime flag cannot change the compile-time
    /// provision list `P`. For conditional *bean* presence, use a
    /// `#[producer] -> Option<T>` — the slot is always in `P` and the producer
    /// decides `Some`/`None` internally.
    ///
    /// ```ignore
    /// AppBuilder::new()
    ///     .when(cfg!(debug_assertions), |b| b.with_layer_fn(no_store))
    /// ```
    pub fn when(self, cond: bool, f: impl FnOnce(Self) -> Self) -> Self {
        if cond {
            f(self)
        } else {
            self
        }
    }

    /// Register the application callback invoked once per **caught panic** —
    /// on every catching surface: HTTP handlers, `#[scheduled]` ticks, and
    /// executor pool jobs (`#[async_exec]`, `executor.submit*`).
    ///
    /// R2E already contains each of those panics (JSON 500 / failed job / next
    /// tick still scheduled) and logs one structured `error` event per panic.
    /// This hook is the counting seam on top of that: R2E deliberately
    /// increments no metric of its own, because every service owns its
    /// registry and its metric prefix.
    ///
    /// ```ignore
    /// let panics = counter.clone();
    /// AppBuilder::new().on_panic(move |report| {
    ///     panics.with_label_values(&[report.label()]).inc();
    /// })
    /// ```
    ///
    /// [`PanicReport::origin`](crate::PanicReport::origin) says which surface
    /// panicked; [`PanicReport::label`](crate::PanicReport::label) is the
    /// bounded label for all of them (route template, task name, job name).
    ///
    /// The hook runs on the panicking task while the panic is being contained
    /// — for HTTP with the request span current. Keep it short and
    /// non-blocking. It cannot break the containment: a panic inside the hook
    /// is caught, logged once, and the surface behaves as if the hook did not
    /// exist. Calling `on_panic` twice replaces the previous hook.
    ///
    /// See [`PanicReport`](crate::PanicReport) for what it is told, and
    /// [`crate::runtime::panic`] for where the HTTP layer sits.
    pub fn on_panic<F>(self, hook: F) -> Self
    where
        F: Fn(&crate::runtime::panic::PanicReport<'_>) + Send + Sync + 'static,
    {
        self.shared.panic_hook.set(Arc::new(hook));
        self
    }

    /// Wire a user-created [`StopHandle`] into the server lifecycle.
    ///
    /// Calling [`StopHandle::stop`] on (a clone of) the handle triggers the
    /// same graceful shutdown as an OS signal.
    ///
    /// Usually unnecessary: a `StopHandle` bean (`.provide(stop.clone())`,
    /// e.g. for an admin endpoint) is picked up automatically at
    /// [`prepare()`](AppBuilder::prepare), and without one
    /// [`PreparedApp::stop_handle`] hands back a fresh wired handle. Use this
    /// only to wire a handle that is neither a bean nor taken from the
    /// prepared app (it takes precedence over a bean).
    pub fn with_stop_handle(mut self, handle: StopHandle) -> Self {
        self.shared.stop_handle = Some(handle);
        self
    }

    /// Register a **per-worker service**: a shard-local, `!Send`-capable
    /// service constructed once inside every sharded HTTP worker
    /// (`server.workers`), after the worker runtime exists and before it
    /// accepts its first connection.
    ///
    /// `factory` is shared by all workers (`Send + Sync`) and invoked once per
    /// worker with that worker's [`WorkerContext`](crate::runtime::worker::WorkerContext)
    /// — worker id, worker count, shutdown token, and `spawn_local`. The future
    /// it returns and the [`WorkerService`](crate::runtime::worker::WorkerService)
    /// it resolves to run on, and never leave, the worker thread: `Rc`,
    /// `RefCell`, per-shard sockets (UDP `SO_REUSEPORT`, a QUIC endpoint) are
    /// all valid. Return `()` when there is nothing to clean up.
    ///
    /// Startup is all-or-nothing across workers (a failing factory fails
    /// `run()` with the worker id, after unwinding services already started);
    /// at graceful shutdown each worker drains HTTP, then awaits
    /// `WorkerService::shutdown` in reverse start order. Full guarantees in
    /// [`crate::runtime::worker`].
    ///
    /// Requires sharded serving: `run()` errors when a per-worker service is
    /// registered but `server.workers` is not set. Control-plane services
    /// (`spawn_service`, `#[scheduled]`, `#[consumer]`) are unaffected and
    /// remain the default for non-shard-local work.
    ///
    /// ```ignore
    /// AppBuilder::new()
    ///     .per_worker_service(|worker| async move {
    ///         let sock = bind_reuseport_udp("0.0.0.0:4433")?; // std::net::UdpSocket
    ///         let sock = r2e::rt::UdpSocket::from_std(sock)?;  // adopted on this worker
    ///         Ok(ShardEcho::start(worker, sock))
    ///     })
    /// ```
    pub fn per_worker_service<F, Fut, S>(mut self, factory: F) -> Self
    where
        F: Fn(crate::runtime::worker::WorkerContext) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<S, crate::runtime::worker::BoxError>> + 'static,
        S: crate::runtime::worker::WorkerService,
    {
        self.shared
            .per_worker_services
            .push(crate::runtime::worker::PerWorkerServiceFactory::new(
                factory,
            ));
        self
    }

    /// Apply a Tower layer to the entire application (in [`LayerSlot::App`]).
    pub fn with_layer<L>(self, layer: L) -> Self
    where
        L: crate::http::routing::RouteLayer,
    {
        self.with_layer_in(crate::plugin::LayerSlot::App, layer)
    }

    /// [`with_layer`](Self::with_layer) in a given band — see
    /// [`LayerSlot`](crate::plugin::LayerSlot).
    pub fn with_layer_in<L>(mut self, slot: crate::plugin::LayerSlot, layer: L) -> Self
    where
        L: crate::http::routing::RouteLayer,
    {
        self.shared
            .custom_layers
            .push((slot, Box::new(move |routes| routes.layer(layer))));
        self
    }

    /// Apply a custom transformation to the assembled routes (in [`LayerSlot::App`]).
    ///
    /// The closure runs before the bean graph is resolved, so it can only use
    /// what it captures. Two things that look like a job for it are not:
    ///
    /// - a middleware that needs a **bean** (settings, a pool) — write a
    ///   [`Plugin`](crate::plugin::Plugin) that lists the bean in `Deps` and
    ///   installs the layer with
    ///   [`add_layer_in`](crate::plugin::PluginBuildContext::add_layer_in);
    /// - a group of routes behind a gate (an admin console, an embedded
    ///   frontend under a prefix) — make them a controller and put a
    ///   `#[guard(..)]` on its `#[routes]` impl.
    pub fn with_layer_fn<F>(self, f: F) -> Self
    where
        F: FnOnce(crate::http::Routes) -> crate::http::Routes + Send + 'static,
    {
        self.with_layer_fn_in(crate::plugin::LayerSlot::App, f)
    }

    /// [`with_layer_fn`](Self::with_layer_fn) in a given band — see
    /// [`LayerSlot`](crate::plugin::LayerSlot).
    pub fn with_layer_fn_in<F>(mut self, slot: crate::plugin::LayerSlot, f: F) -> Self
    where
        F: FnOnce(crate::http::Routes) -> crate::http::Routes + Send + 'static,
    {
        self.shared.custom_layers.push((slot, Box::new(f)));
        self
    }

    /// Semantic alias for [`with_layer_fn`](Self::with_layer_fn) when using
    /// `tower::ServiceBuilder`.
    pub fn with_service_builder<F>(self, f: F) -> Self
    where
        F: FnOnce(crate::http::Routes) -> crate::http::Routes + Send + 'static,
    {
        self.with_layer_fn(f)
    }

    /// Bound the **tracked-handle join** phase of shutdown, per handle.
    pub fn shutdown_grace_period(mut self, duration: Duration) -> Self {
        self.shared.shutdown_grace_period = Some(duration);
        self
    }

    /// Bound the **HTTP drain**: how long in-flight requests may keep running
    /// after the listener has stopped accepting.
    pub fn drain_timeout(mut self, duration: Duration) -> Self {
        self.shared.drain_timeout = Some(Some(duration));
        self
    }

    /// Opt out of the HTTP-drain bound entirely: wait for every in-flight
    /// request, however long it takes.
    pub fn drain_timeout_unbounded(mut self) -> Self {
        self.shared.drain_timeout = Some(None);
        self
    }
}

impl Default for AppBuilder<NoState, BuiltinProvisions, TNil, TNil> {
    fn default() -> Self {
        Self::new()
    }
}

/// The registration that installed the application's router fallback.
#[derive(Debug, Clone)]
pub(crate) struct FallbackOrigin {
    /// What registered it, for diagnostics: a controller type or a call site.
    label: String,
    /// A hand-written router (`merge_router` / `register_routes`), as opposed
    /// to a controller `#[fallback]`: its responses are whatever the router
    /// answers, outside the application's error envelope.
    raw: bool,
}

impl FallbackOrigin {
    pub(crate) fn controller(type_name: &str) -> Self {
        Self {
            label: format!("the `#[fallback]` route of controller `{type_name}`"),
            raw: false,
        }
    }

    pub(crate) fn raw_router(at: &std::panic::Location<'_>) -> Self {
        Self {
            label: format!("the router registered at {at}"),
            raw: true,
        }
    }

    pub(crate) fn plugin() -> Self {
        Self {
            label: "a router registered by a plugin".to_string(),
            raw: true,
        }
    }

    pub(crate) fn label(&self) -> &str {
        &self.label
    }

    pub(crate) fn is_raw(&self) -> bool {
        self.raw
    }
}

impl BuilderConfig {
    /// Record that `routes` — about to be merged into the application — is
    /// what answers unmatched requests, when it carries a fallback.
    ///
    /// # Panics
    ///
    /// When another fragment already claimed the fallback. The backend would
    /// panic on the merge anyway, at build time and without saying which two
    /// registrations collide; this names both, at the registration.
    pub(crate) fn claim_fallback<S>(
        &mut self,
        routes: &crate::http::Routes<S>,
        origin: impl FnOnce() -> FallbackOrigin,
    ) {
        if !routes.has_custom_fallback() {
            return;
        }
        let origin = origin();
        if let Some(first) = &self.fallback_origin {
            panic!("{}", two_fallbacks_message(first.label(), origin.label()));
        }
        self.fallback_origin = Some(origin);
    }
}

/// The boot error for a second router fallback.
pub(crate) fn two_fallbacks_message(first: &str, second: &str) -> String {
    format!(
        "two router fallbacks: {first} and {second} both answer unmatched requests, and an \
         application has a single fallback. Keep one of them; to scope a hand-written \
         router's fallback to a path prefix, mount it with `Routes::new().nest(\"/prefix\", \
         router)` before registering it. See docs/features/20-proxy-catch-all.md."
    )
}
