//! Feature modules — closed subgraphs with compile-time encapsulation.
//!
//! A [`FeatureModule`] bundles **providers (beans/producers) + controllers +
//! non-HTTP endpoints (gRPC services) + imports/exports + the plugins it
//! brings** into one unit registered with a single call:
//! [`AppBuilder::register_module::<M>()`](crate::AppBuilder::register_module).
//!
//! Unlike Spring/NestJS modules, encapsulation is enforced **at compile
//! time** at the `register_module` call site:
//!
//! - a module's providers and controllers may depend only on the module's own
//!   provided types plus its declared [`Imports`](FeatureModule::Imports);
//! - only [`Exports`](FeatureModule::Exports) become visible to the app-global
//!   provision list `P` (and therefore to the application state and to other
//!   modules); non-exported providers stay private;
//! - exporting a type the module does not provide is rejected.
//!
//! Everything is derived from the declaration — a module has no `register`
//! body, so an impl cannot misdeclare its dependencies. The `#[module]`
//! attribute macro generates the impl from a provider/controller listing.
//!
//! # Runtime model
//!
//! All providers (private ones included) are registered into the single
//! global [`BeanRegistry`] and constructed by the one topological sort at
//! `build_state()`. Encapsulation controls compile-time **visibility**, not
//! runtime keying: two modules must not each register a *private* provider of
//! the **same concrete type** — the graph is keyed by `TypeId`, so this is a
//! loud [`DuplicateBean`](crate::beans::BeanError::DuplicateBean) error at
//! startup. Use newtypes for same-shaped private beans.
//!
//! Module controllers are registered by `build_state()` right after the state
//! is materialized (their dependency check already happened module-locally at
//! `register_module`), constructing their cores from the retained
//! [`BeanContext`](crate::beans::BeanContext) — where private beans exist.
//!
//! # Modules and other transports
//!
//! A module's [`Endpoints`](FeatureModule::Endpoints) carry the same story for
//! non-HTTP transports: `#[module(grpc_services(GreeterService))]` makes the
//! gRPC service part of the vertical slice, dependency-checked against
//! [`ModuleScope`] at `register_module` and registered by `build_state()` from
//! the same retained bean context — so it may inject the module's **private**
//! providers. r2e-core stays transport-agnostic: it only names the
//! [`ModuleEndpointSet`] / [`ModuleEndpoints`] pair, implemented by the
//! transport crate (`r2e_grpc::ModuleGrpcServices`).
//!
//! # Modules and plugins
//!
//! A module may **require** a plugin ([`RequiredPlugins`](FeatureModule::RequiredPlugins)
//! — "the app must install it before me") or **bring** it
//! ([`Plugins`](FeatureModule::Plugins) — "registering me installs it"). A
//! plugin has exactly **one owner**: the app or one module. Installing the same
//! plugin twice (app + module, or two modules) is a
//! [`DuplicatePlugin`](crate::beans::BeanError::DuplicatePlugin) boot error
//! naming both owners; the fix is `requires_plugins` in every module but the
//! owner.
//!
//! Unlike providers, a brought plugin's beans are **not** module-private: the
//! plugin is installed on the app builder exactly as `.plugin(..)` would (its
//! provisions join the app-global `P`, its `Deps` join `R`, its controllers
//! join the deferred-controller list, its effects apply at the
//! `register_module` position in install order). They therefore need no
//! `exports(..)` entry — and must not appear in one, since `Exports` is
//! checked against the module's own providers.

use crate::beans::{BeanRegistry, Registrable};

mod controllers;
mod endpoints;
mod plugins;

pub use controllers::{
    join_path_prefix, ControllerDepsList, ModuleAggregate, ModuleControllers, ModuleGroup,
    ModuleList,
};
pub use endpoints::{ModuleEndpointSet, ModuleEndpoints};
pub use plugins::{
    ModEntry, ModulePluginList, ModulePlugins, PluginControllerList, PluginCtrls, PushPluginCtrls,
    RequiredPluginInstalled, RequiredPluginsInstalled,
};

use crate::type_list::{Here, TAppend, TCons, TNil, There};

/// A feature module: a closed subgraph of providers + controllers with
/// declared imports and exports.
///
/// Purely declarative — registration, dependency lists, and the
/// encapsulation checks are all derived from the four associated types by
/// [`AppBuilder::register_module`](crate::AppBuilder::register_module).
/// Implement it by hand or generate it with `#[module]`:
///
/// ```ignore
/// struct UserModule;
///
/// impl FeatureModule for UserModule {
///     type Providers = TCons<UserRepo, TCons<UserService, TNil>>;
///     type Controllers = (UserController,);
///     type Exports = TCons<UserService, TNil>;   // UserRepo stays private
///     type Imports = TCons<DbPool, TNil>;        // supplied by the app
///     type RequiredPlugins = ();                 // no plugin required
///     type Plugins = ();                         // no plugin brought
///     type Endpoints = ();                       // no gRPC service
///     fn plugins() {}
/// }
///
/// AppBuilder::new()
///     .provide(db_pool)
///     .register_module::<UserModule>()
///     .build_state()
///     .await
/// ```
pub trait FeatureModule {
    /// HTTP mount point for this module's controllers, e.g. `Some("/api/v1")`.
    ///
    /// Every controller in [`Controllers`](Self::Controllers) is nested under
    /// it, so `#[controller(path = "/users")]` inside a module with
    /// `prefix = "/api/v1"` serves `/api/v1/users`. The prefix is applied to
    /// the collected [`RouteInfo`](crate::di::meta::RouteInfo) too, so OpenAPI
    /// publishes the mounted path.
    ///
    /// Non-HTTP endpoints ([`Endpoints`](Self::Endpoints) — gRPC services) are
    /// **not** path-mounted and ignore this.
    ///
    /// `#[module(prefix = "/api/v1")]` generates it; the default is `None`
    /// (mount at the app root), so hand-written impls need not mention it.
    const PATH_PREFIX: Option<&'static str> = None;

    /// Type-level list ([`TCons`]/[`TNil`]) of the module's provider types.
    ///
    /// Each element must implement [`Registrable`] (emitted by `#[bean]`,
    /// `#[derive(Bean)]`, and `#[producer]`). For producers, the element is
    /// the producer struct; the *provided* type is its `Output`.
    type Providers;

    /// Tuple of controller types registered by this module (or `()`).
    ///
    /// Controllers may inject any of the module's provided types (exported or
    /// private) and any import; their routes/consumers/scheduled tasks are
    /// wired automatically when `build_state()` runs.
    type Controllers;

    /// Type-level list of **bean types** (⊆ the providers' provided types)
    /// made visible outside the module.
    ///
    /// Only these join the app-global provision list `P` — i.e. the
    /// application state and other modules' imports. Everything else the
    /// module provides stays private.
    ///
    /// Note the asymmetry for **request-scoped extraction**: `#[inject]`
    /// fields resolve from the retained bean context, so a *private*
    /// provider can back them — but bean-backed request extractors (e.g. an
    /// identity type whose `FromRequestPartsVia` impl has a `HasBean` bound)
    /// resolve from the application **state** `P`. A bean backing such an
    /// extractor must therefore be exported (or imported/provided at app
    /// level); a private one fails the `HasBean` bound at `build_state()`.
    type Exports;

    /// Type-level list of bean types the module requires from outside
    /// (satisfied by the app's `.provide`/`.register` or by another module's
    /// exports).
    ///
    /// Appended to the global requirement list `R` and checked against the
    /// final provision list at `build_state()`.
    type Imports;

    /// **Tuple** of plugin types this module requires (or `()` for
    /// none) — e.g. `(Scheduler,)`.
    ///
    /// Unlike [`Imports`](Self::Imports), which names individual bean types,
    /// this names whole plugins. At `register_module` the compiler verifies
    /// that **every provided bean** of each listed plugin is already in the
    /// app-global provision list `P` — i.e. the plugin was `.plugin(..)`-ed
    /// *before* this module. A missing plugin is a compile error that names the
    /// plugin and points at `.plugin(..)`, rather than surfacing as an opaque
    /// missing-bean error on one of the plugin's internal handle types.
    ///
    /// Set to `()` when the module needs no plugin. `#[module(requires_plugins(
    /// Scheduler))]` generates this.
    ///
    /// See also [`Plugins`](Self::Plugins) — *bringing* a plugin instead of
    /// requiring one.
    type RequiredPlugins;

    /// **Tuple** of plugin types this module **brings** (installs itself), or
    /// `()` for none — e.g. `(Scheduler,)`.
    ///
    /// The instances come from [`plugins()`](Self::plugins). At
    /// `register_module` each is installed exactly as `.plugin(..)` would
    /// install it, **before** the module's own providers are registered: its
    /// provisions join the app-global provision list `P`, its `Deps` join the
    /// requirement list `R`, its `Controllers` join the deferred-controller
    /// list, and its effects apply at this module's position in plugin install
    /// order.
    ///
    /// A plugin has exactly **one owner**. A module that merely *needs* a
    /// plugin someone else installs declares it in
    /// [`RequiredPlugins`](Self::RequiredPlugins) instead; installing the same
    /// plugin twice is a
    /// [`DuplicatePlugin`](crate::beans::BeanError::DuplicatePlugin) boot error
    /// naming both owners.
    ///
    /// The brought plugins' provided beans are in the module's local resolution
    /// scope ([`ModuleScope`]), so the module's providers and controllers may
    /// depend on them without declaring an import. They are **not** module-
    /// private (they are app-global, like any plugin bean), so they must not be
    /// listed in [`Exports`](Self::Exports).
    ///
    /// `#[module(plugins(Scheduler = Scheduler, Executor = Executor::builder()
    /// .max_concurrent(8).build()))]` generates this and `plugins()`.
    type Plugins: ModulePluginList;

    /// The module's **non-HTTP endpoint set** — the transport endpoints it
    /// owns, exactly as [`Controllers`](Self::Controllers) are the HTTP ones —
    /// or `()` for none.
    ///
    /// r2e-core stays transport-agnostic: it knows only the aggregated
    /// dependency list (checked against [`ModuleScope`] at `register_module`,
    /// like a controller's) and the value-level registration fold
    /// ([`ModuleEndpoints`]), both run by `build_state()` from the retained
    /// [`BeanContext`](crate::beans::BeanContext) — so a module endpoint may
    /// inject the module's **private** providers, just like a module
    /// controller.
    ///
    /// The concrete set type lives in the transport crate:
    /// `#[module(grpc_services(GreeterService))]` generates
    /// `type Endpoints = r2e_grpc::ModuleGrpcServices<(GreeterService,)>;`
    /// and adds `GrpcServer` to [`RequiredPlugins`](Self::RequiredPlugins), so
    /// a module whose transport plugin is missing is a compile error naming
    /// that plugin. That check is a *provision* check (see
    /// [`RequiredPluginInstalled`]) — it is exact for gRPC only because
    /// `GrpcServer`'s provision marker cannot be constructed outside r2e-grpc.
    /// A hand-written `FeatureModule` impl that skips `RequiredPlugins`
    /// altogether is caught at boot with
    /// [`BeanError::MissingTransportPlugin`](crate::beans::BeanError::MissingTransportPlugin),
    /// naming the plugin and the module.
    type Endpoints: ModuleEndpointSet;

    /// The configured plugin **instances** matching [`Plugins`](Self::Plugins),
    /// in the same order. `fn plugins() {}` for `type Plugins = ()`.
    fn plugins() -> Self::Plugins;
}


pub trait BeanList {
    /// `TCons` list of each provider's [`Registrable::Provided`].
    type Provided;
    /// Concatenation of every provider's [`Registrable::Deps`].
    type Deps;
    /// Register every provider into the registry, preserving list order.
    fn register_into(registry: &mut BeanRegistry);
}

impl BeanList for TNil {
    type Provided = TNil;
    type Deps = TNil;
    fn register_into(_registry: &mut BeanRegistry) {}
}

impl<H: Registrable, T: BeanList> BeanList for TCons<H, T>
where
    H::Deps: TAppend<T::Deps>,
{
    type Provided = TCons<H::Provided, T::Provided>;
    type Deps = <H::Deps as TAppend<T::Deps>>::Output;
    fn register_into(registry: &mut BeanRegistry) {
        H::register_into(registry);
        T::register_into(registry);
    }
}

/// The provisions of the plugins a module [brings](FeatureModule::Plugins).
pub type ModulePluginProvisions<M> =
    <<M as FeatureModule>::Plugins as ModulePluginList>::Provisions;

/// Everything a module makes available on its own: its providers' outputs plus
/// the beans of the plugins it brings.
pub type ModuleProvided<M> = <<<M as FeatureModule>::Providers as BeanList>::Provided as TAppend<
    ModulePluginProvisions<M>,
>>::Output;

/// The module's local resolution scope: everything its providers provide, the
/// beans of the plugins it brings, plus its imports. Provider and controller
/// dependencies must resolve here.
pub type ModuleScope<M> = <ModuleProvided<M> as TAppend<<M as FeatureModule>::Imports>>::Output;

// ── Encapsulation checks ────────────────────────────────────────────────────
//
// Structurally these mirror `Contains`/`AllSatisfied` (type_list.rs), but as
// dedicated traits: the compile errors a user sees on an encapsulation
// violation are the innermost unsatisfied bound, and the `Contains`
// diagnostic ("add `.provide(value)` on the AppBuilder") would point at the
// wrong fix — module violations are fixed by editing the module declaration.

/// Compile-time witness that dependency `H` is inside a module's scope
/// (`Self` — the provided ∪ imported list), located at `Idx`.
#[diagnostic::on_unimplemented(
    message = "`{H}` is not in this feature module's scope",
    label = "the module neither provides nor imports `{H}`",
    note = "a module's providers and controllers may depend only on the module's own provided types plus its declared `Imports`",
    note = "add a provider for `{H}` to the module's `Providers`, or declare it in the module's `Imports`"
)]
pub trait InModuleScope<H, Idx> {}

impl<H, T> InModuleScope<H, Here> for TCons<H, T> {}
impl<H, X, T, I> InModuleScope<H, There<I>> for TCons<X, T> where T: InModuleScope<H, I> {}

/// Compile-time verification that every dependency in `Self` (a provider or
/// controller dependency list) is inside the module scope `Scope`.
///
/// `Indices` is an opaque witness tuple inferred by the compiler.
#[diagnostic::on_unimplemented(
    message = "one or more dependencies are outside this feature module's scope",
    note = "each provider/controller dependency must be provided by the module itself or declared in its `Imports`"
)]
pub trait ModuleDepsSatisfied<Scope, Indices> {}

impl<S> ModuleDepsSatisfied<S, ()> for TNil {}
impl<H, T, S, IH, IT> ModuleDepsSatisfied<S, (IH, IT)> for TCons<H, T>
where
    S: InModuleScope<H, IH>,
    T: ModuleDepsSatisfied<S, IT>,
{
}

/// Compile-time witness that exported type `H` is among a module's provided
/// types (`Self`), located at `Idx`.
#[diagnostic::on_unimplemented(
    message = "`{H}` is exported but not provided by this feature module",
    label = "no provider in the module's `Providers` outputs `{H}`",
    note = "`Exports` must be a subset of the providers' provided types — add a provider for `{H}` or remove it from the module's `Exports`",
    note = "beans of a plugin the module brings via `plugins(..)` are already app-global: drop them from `Exports`"
)]
pub trait ProvidedByModule<H, Idx> {}

impl<H, T> ProvidedByModule<H, Here> for TCons<H, T> {}
impl<H, X, T, I> ProvidedByModule<H, There<I>> for TCons<X, T> where T: ProvidedByModule<H, I> {}

/// Compile-time verification that every type in `Self` (a module's export
/// list) is among the module's provided types `Provided`.
///
/// `Indices` is an opaque witness tuple inferred by the compiler.
#[diagnostic::on_unimplemented(
    message = "one or more exported types are not provided by this feature module",
    note = "`Exports` must be a subset of the providers' provided types"
)]
pub trait ExportsProvided<Provided, Indices> {}

impl<P> ExportsProvided<P, ()> for TNil {}
impl<H, T, P, IH, IT> ExportsProvided<P, (IH, IT)> for TCons<H, T>
where
    P: ProvidedByModule<H, IH>,
    T: ExportsProvided<P, IT>,
{
}

