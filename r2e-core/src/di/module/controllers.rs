use crate::builder::{AppBuilder, NoState};
use crate::controller::{Controller, EndpointDeps};
use crate::type_list::{TAppend, TCons, TNil};

use super::{
    BeanList, ExportsProvided, FeatureModule, ModEntry, ModuleDepsSatisfied, ModuleEndpointSet,
    ModuleEndpoints, ModulePluginProvisions, ModulePlugins, ModuleProvided, ModuleScope,
    PluginControllerList, PluginCtrls, RequiredPluginsInstalled,
};

pub trait ControllerDepsList {
    /// Concatenation of every controller's `EndpointDeps::Deps`.
    type Deps;
}

impl ControllerDepsList for () {
    type Deps = TNil;
}

macro_rules! impl_controller_deps_list {
    ($C0:ident) => {
        impl<$C0: EndpointDeps> ControllerDepsList for ($C0,)
        where
            $C0::Deps: TAppend<TNil>,
        {
            type Deps = <$C0::Deps as TAppend<TNil>>::Output;
        }
    };
    ($C0:ident, $($Cs:ident),+) => {
        impl<$C0: EndpointDeps, $($Cs: EndpointDeps),+> ControllerDepsList
            for ($C0, $($Cs),+)
        where
            ($($Cs,)+): ControllerDepsList,
            $C0::Deps: TAppend<<($($Cs,)+) as ControllerDepsList>::Deps>,
        {
            type Deps =
                <$C0::Deps as TAppend<<($($Cs,)+) as ControllerDepsList>::Deps>>::Output;
        }
        impl_controller_deps_list!($($Cs),+);
    };
}

impl_controller_deps_list!(C0, C1, C2, C3, C4, C5, C6, C7, C8, C9, C10, C11, C12, C13, C14, C15);

/// Registers a module's controller tuple into a typed builder, **without**
/// the global dependency check.
///
/// Module controllers are dependency-checked module-locally at
/// `register_module` (against provided ∪ imports), so the global
/// `AllSatisfied` bound would wrongly reject controllers injecting private
/// module beans — their cores construct from the retained bean context, where
/// those beans exist. `W` collects one extraction-marker witness per element;
/// it is always inferred. Implemented for `()` and tuples of arity 1..=16.
pub trait ModuleControllers<T: Clone + Send + Sync + 'static, W> {
    /// Register every controller in the tuple, in tuple order.
    ///
    /// Fallible: a controller declaring config keys/sections that do not
    /// validate yields [`BeanError::ControllerConfig`](crate::beans::BeanError::ControllerConfig)
    /// rather than a panic, so `try_build_state()` — which runs this fold —
    /// really is non-panicking.
    /// `prefix` is the declaring module's
    /// [`PATH_PREFIX`](FeatureModule::PATH_PREFIX): every controller is nested
    /// under it (routes **and** collected `RouteInfo`).
    fn register_all(
        builder: AppBuilder<T>,
        prefix: Option<&'static str>,
    ) -> Result<AppBuilder<T>, crate::beans::BeanError>;
}

/// Mount a controller path under a module prefix, the way `Routes::nest`
/// composes them.
///
/// `("/api/v1", "/users")` → `/api/v1/users`; a bare `"/"` child keeps the
/// prefix itself (`/api/v1`) rather than producing a trailing slash. Only
/// [`RouteInfo`](crate::di::meta::RouteInfo) paths go through this — the
/// router does its own nesting.
#[doc(hidden)]
pub fn join_path_prefix(prefix: &str, path: &str) -> String {
    let prefix = prefix.trim_end_matches('/');
    match path {
        "" | "/" => {
            if prefix.is_empty() {
                "/".to_string()
            } else {
                prefix.to_string()
            }
        }
        p if p.starts_with('/') => format!("{prefix}{p}"),
        p => format!("{prefix}/{p}"),
    }
}

/// Register one deferred controller, mapping its config-validation failure to
/// the boot error channel. Shared by the module and plugin folds; the only
/// difference is that module controllers skip the global dependency check
/// (see [`ModuleControllers`]).
pub(super) fn register_deferred<T, C, W>(
    builder: AppBuilder<T>,
    prefix: Option<&'static str>,
) -> Result<AppBuilder<T>, crate::beans::BeanError>
where
    T: Clone + Send + Sync + 'static,
    C: Controller<T, W>,
{
    builder
        .try_register_controller_unchecked_at::<C, W>(prefix)
        .map_err(|source| crate::beans::BeanError::ControllerConfig {
            controller: std::any::type_name::<C>(),
            source,
        })
}

impl<T: Clone + Send + Sync + 'static> ModuleControllers<T, ()> for () {
    fn register_all(
        builder: AppBuilder<T>,
        _prefix: Option<&'static str>,
    ) -> Result<AppBuilder<T>, crate::beans::BeanError> {
        Ok(builder)
    }
}

macro_rules! impl_module_controllers {
    ($C0:ident $W0:ident) => {
        impl<T, $C0, $W0> ModuleControllers<T, ($W0,)> for ($C0,)
        where
            T: Clone + Send + Sync + 'static,
            $C0: Controller<T, $W0>,
        {
            fn register_all(
                builder: AppBuilder<T>,
                prefix: Option<&'static str>,
            ) -> Result<AppBuilder<T>, crate::beans::BeanError> {
                register_deferred::<T, $C0, $W0>(builder, prefix)
            }
        }
    };
    ($C0:ident $W0:ident, $($Cs:ident $Ws:ident),+) => {
        impl<T, $C0, $W0, $($Cs, $Ws),+> ModuleControllers<T, ($W0, $($Ws),+)>
            for ($C0, $($Cs),+)
        where
            T: Clone + Send + Sync + 'static,
            $C0: Controller<T, $W0>,
            $($Cs: Controller<T, $Ws>,)+
        {
            fn register_all(
                builder: AppBuilder<T>,
                prefix: Option<&'static str>,
            ) -> Result<AppBuilder<T>, crate::beans::BeanError> {
                let builder = register_deferred::<T, $C0, $W0>(builder, prefix)?;
                $(let builder = register_deferred::<T, $Cs, $Ws>(builder, prefix)?;)+
                Ok(builder)
            }
        }
        impl_module_controllers!($($Cs $Ws),+);
    };
}

impl_module_controllers!(
    C0 W0, C1 W1, C2 W2, C3 W3, C4 W4, C5 W5, C6 W6, C7 W7, C8 W8, C9 W9,
    C10 W10, C11 W11, C12 W12, C13 W13, C14 W14, C15 W15
);

/// Fold over the builder's pending-module list (`Mods`), registering each
/// module's controllers into the freshly built typed builder.
///
/// `build_state()` applies this right after materializing the state; user
/// code never names it. `W` nests one witness pair per module.
///
/// Hidden: the trait is `pub` only because the builder's bounds name it. Its
/// witness shape is an implementation detail inferred end to end, and
/// reshaping it (#1213 nested the endpoint witness beside the controller
/// one) is not a breaking change of r2e-core.
#[doc(hidden)]
pub trait ModuleList<T: Clone + Send + Sync + 'static, W> {
    /// Register every pending module's controllers, in registration order.
    ///
    /// Fallible for the same reason [`ModuleControllers::register_all`] is:
    /// `try_build_state()` must not panic on a deferred controller's config.
    fn register_controllers(
        builder: AppBuilder<T>,
    ) -> Result<AppBuilder<T>, crate::beans::BeanError>;
}

impl<T: Clone + Send + Sync + 'static> ModuleList<T, ()> for TNil {
    fn register_controllers(
        builder: AppBuilder<T>,
    ) -> Result<AppBuilder<T>, crate::beans::BeanError> {
        Ok(builder)
    }
}

impl<T, M, Rest, WC, WE, WR> ModuleList<T, ((WC, WE), WR)> for TCons<ModEntry<M>, Rest>
where
    T: Clone + Send + Sync + 'static,
    M: FeatureModule,
    M::Controllers: ModuleControllers<T, WC>,
    M::Endpoints: ModuleEndpoints<T, WE>,
    Rest: ModuleList<T, WR>,
{
    fn register_controllers(
        builder: AppBuilder<T>,
    ) -> Result<AppBuilder<T>, crate::beans::BeanError> {
        // `Mods` grows head-first (the most recently registered module is the
        // head), so recurse into the tail first to preserve registration order.
        let builder = Rest::register_controllers(builder)?;
        let builder =
            <M::Controllers as ModuleControllers<T, WC>>::register_all(builder, M::PATH_PREFIX)?;
        // Non-HTTP endpoints (gRPC services) register after the controllers of
        // the same module, from the same retained bean context.
        <M::Endpoints as ModuleEndpoints<T, WE>>::register_all(builder, std::any::type_name::<M>())
    }
}

impl<T, Pl, Rest, WC, WR> ModuleList<T, (WC, WR)> for TCons<PluginCtrls<Pl>, Rest>
where
    T: Clone + Send + Sync + 'static,
    Pl: crate::plugin::PluginInstall,
    Pl::Controllers: PluginControllerList<Pl, T, WC>,
    Rest: ModuleList<T, WR>,
{
    fn register_controllers(
        builder: AppBuilder<T>,
    ) -> Result<AppBuilder<T>, crate::beans::BeanError> {
        <Pl::Controllers as PluginControllerList<Pl, T, WC>>::register_all(
            Rest::register_controllers(builder)?,
        )
    }
}

// ── Module aggregates ───────────────────────────────────────────────────────

/// A named composition of feature modules — "the application's modules" as one
/// registrable unit.
///
/// The blueprint an app and its tests share is usually the *list of modules*;
/// `AppBuilder<P>` being unnameable mid-chain is what pushes test harnesses
/// into duplicating it in a macro. An aggregate makes the list a **type**, so
/// production and tests both write one call:
///
/// ```ignore
/// #[module(modules(UserModule, BillingModule, AdminModule))]
/// pub struct AppModules;
///
/// // production and tests alike
/// b.register_modules::<AppModules>()
/// ```
///
/// Registration is a plain fold: every member is registered exactly as
/// `.register_module::<M>()` at that position would register it, in declaration
/// order. There is nothing new to learn about visibility — each member's
/// `Exports` join the app-global `P` (so the aggregate "re-exports" them
/// automatically, and a member importing another member's export resolves
/// against `P` like any cross-module import), each member's `Imports` join `R`,
/// each member's brought plugins are installed at its position, and each
/// member's `RequiredPlugins` are checked against the provision list as it
/// stands when that member's turn comes. An aggregate therefore composes only
/// with itself: it declares no providers, controllers, or plugins of its own.
///
/// Implemented by `#[module(modules(..))]` and, for a quick inline list, for
/// tuples of arity 1..=16 — `b.register_modules::<(UserModule, BillingModule)>()`.
pub trait ModuleAggregate {
    /// Type-level list ([`TCons`]/[`TNil`]) of member module types, in
    /// registration order.
    type Modules;
}

/// Fold `register_module` over a type-level list of [`FeatureModule`]s.
///
/// The output `P`/`R`/`Mods` are those of the last member: each step threads
/// the previous step's lists into the next, so the result is identical to
/// writing the `.register_module::<..>()` chain by hand.
///
/// `Idx` is an opaque per-member witness list (the encapsulation-check indices
/// `register_module` infers), always inferred at the call site — exactly the
/// [`ControllerTuple`](crate::type_list::ControllerTuple) pattern.
pub trait ModuleGroup<P, R, Mods, Idx> {
    /// The provision list after every member is registered.
    type OutP;
    /// The requirement list after every member is registered.
    type OutR;
    /// The pending-module list after every member is registered.
    type OutMods;

    /// Register every member, in list order.
    fn register_all(
        builder: AppBuilder<NoState, P, R, Mods>,
    ) -> AppBuilder<NoState, Self::OutP, Self::OutR, Self::OutMods>;
}

impl<P, R, Mods> ModuleGroup<P, R, Mods, TNil> for TNil {
    type OutP = P;
    type OutR = R;
    type OutMods = Mods;

    fn register_all(
        builder: AppBuilder<NoState, P, R, Mods>,
    ) -> AppBuilder<NoState, P, R, Mods> {
        builder
    }
}

impl<M, Rest, P, R, Mods, DepIdx, ExpIdx, CtrlIdx, EndpIdx, PlugIdx, RestIdx>
    ModuleGroup<P, R, Mods, TCons<(DepIdx, ExpIdx, CtrlIdx, EndpIdx, PlugIdx), RestIdx>>
    for TCons<M, Rest>
where
    M: FeatureModule,
    M::Plugins: ModulePlugins<P, R, Mods>,
    M::Providers: BeanList,
    <M::Providers as BeanList>::Provided: TAppend<ModulePluginProvisions<M>>,
    ModuleProvided<M>: TAppend<M::Imports>,
    M::Controllers: crate::di::module::ControllerDepsList,
    <M::Providers as BeanList>::Deps: ModuleDepsSatisfied<ModuleScope<M>, DepIdx>,
    M::Exports: ExportsProvided<<M::Providers as BeanList>::Provided, ExpIdx>,
    <M::Controllers as crate::di::module::ControllerDepsList>::Deps:
        ModuleDepsSatisfied<ModuleScope<M>, CtrlIdx>,
    <M::Endpoints as ModuleEndpointSet>::Deps: ModuleDepsSatisfied<ModuleScope<M>, EndpIdx>,
    M::RequiredPlugins: RequiredPluginsInstalled<crate::builder::ModulePluginsP<M, P, R, Mods>, PlugIdx>,
    M::Exports: TAppend<crate::builder::ModulePluginsP<M, P, R, Mods>>,
    Rest: ModuleGroup<
        crate::builder::ModuleRegisteredP<M, P, R, Mods>,
        crate::builder::ModuleRegisteredR<M, P, R, Mods>,
        crate::builder::ModuleRegisteredMods<M, P, R, Mods>,
        RestIdx,
    >,
{
    type OutP = <Rest as ModuleGroup<
        crate::builder::ModuleRegisteredP<M, P, R, Mods>,
        crate::builder::ModuleRegisteredR<M, P, R, Mods>,
        crate::builder::ModuleRegisteredMods<M, P, R, Mods>,
        RestIdx,
    >>::OutP;
    type OutR = <Rest as ModuleGroup<
        crate::builder::ModuleRegisteredP<M, P, R, Mods>,
        crate::builder::ModuleRegisteredR<M, P, R, Mods>,
        crate::builder::ModuleRegisteredMods<M, P, R, Mods>,
        RestIdx,
    >>::OutR;
    type OutMods = <Rest as ModuleGroup<
        crate::builder::ModuleRegisteredP<M, P, R, Mods>,
        crate::builder::ModuleRegisteredR<M, P, R, Mods>,
        crate::builder::ModuleRegisteredMods<M, P, R, Mods>,
        RestIdx,
    >>::OutMods;

    fn register_all(
        builder: AppBuilder<NoState, P, R, Mods>,
    ) -> AppBuilder<NoState, Self::OutP, Self::OutR, Self::OutMods> {
        Rest::register_all(builder.register_module_impl::<M, DepIdx, ExpIdx, CtrlIdx, EndpIdx, PlugIdx>())
    }
}

macro_rules! impl_module_aggregate_tuple {
    ($($M:ident),+) => {
        impl<$($M),+> ModuleAggregate for ($($M,)+) {
            type Modules = impl_module_aggregate_tuple!(@list $($M),+);
        }
    };
    (@list $M:ident) => { TCons<$M, TNil> };
    (@list $M:ident, $($Rest:ident),+) => {
        TCons<$M, impl_module_aggregate_tuple!(@list $($Rest),+)>
    };
}

impl_module_aggregate_tuple!(M0);
impl_module_aggregate_tuple!(M0, M1);
impl_module_aggregate_tuple!(M0, M1, M2);
impl_module_aggregate_tuple!(M0, M1, M2, M3);
impl_module_aggregate_tuple!(M0, M1, M2, M3, M4);
impl_module_aggregate_tuple!(M0, M1, M2, M3, M4, M5);
impl_module_aggregate_tuple!(M0, M1, M2, M3, M4, M5, M6);
impl_module_aggregate_tuple!(M0, M1, M2, M3, M4, M5, M6, M7);
impl_module_aggregate_tuple!(M0, M1, M2, M3, M4, M5, M6, M7, M8);
impl_module_aggregate_tuple!(M0, M1, M2, M3, M4, M5, M6, M7, M8, M9);
impl_module_aggregate_tuple!(M0, M1, M2, M3, M4, M5, M6, M7, M8, M9, M10);
impl_module_aggregate_tuple!(M0, M1, M2, M3, M4, M5, M6, M7, M8, M9, M10, M11);
impl_module_aggregate_tuple!(M0, M1, M2, M3, M4, M5, M6, M7, M8, M9, M10, M11, M12);
impl_module_aggregate_tuple!(M0, M1, M2, M3, M4, M5, M6, M7, M8, M9, M10, M11, M12, M13);
impl_module_aggregate_tuple!(M0, M1, M2, M3, M4, M5, M6, M7, M8, M9, M10, M11, M12, M13, M14);
impl_module_aggregate_tuple!(M0, M1, M2, M3, M4, M5, M6, M7, M8, M9, M10, M11, M12, M13, M14, M15);

