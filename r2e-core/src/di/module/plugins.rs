use crate::builder::{AppBuilder, NoState};
use crate::controller::Controller;
use crate::plugin::PluginInstall;
use crate::type_list::{PushRequired, TAppend, TCons, TNil};

use super::controllers::register_deferred;

// ── Module-brought plugins ─────────────────────────────────────────────────

/// Type-level fold over a module's [`Plugins`](FeatureModule::Plugins) tuple:
/// the concatenation of every plugin's
/// [`Provisions`](crate::plugin::PluginInstall::Provisions).
///
/// Independent of the builder's `P`/`R`/`Mods` (unlike [`ModulePlugins`]), so
/// it can be used in the module-scope and export checks. Implemented for `()`
/// and tuples of arity 1..=8.
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a valid `Plugins` tuple for a feature module",
    label = "not a tuple of plugins",
    note = "`FeatureModule::Plugins` must be `()` or a tuple of at most 8 plugin types, e.g. `(Scheduler,)`",
    note = "`#[module(plugins(Scheduler = Scheduler))]` generates it"
)]
pub trait ModulePluginList {
    /// Concatenation of every listed plugin's provision list.
    type Provisions;
}

impl ModulePluginList for () {
    type Provisions = TNil;
}

macro_rules! impl_module_plugin_list {
    ($P0:ident) => {
        impl<$P0> ModulePluginList for ($P0,)
        where
            $P0: PluginInstall,
            <$P0 as PluginInstall>::Provisions: TAppend<TNil>,
        {
            type Provisions = <<$P0 as PluginInstall>::Provisions as TAppend<TNil>>::Output;
        }
    };
    ($P0:ident, $($Ps:ident),+) => {
        impl<$P0, $($Ps),+> ModulePluginList for ($P0, $($Ps),+)
        where
            $P0: PluginInstall,
            ($($Ps,)+): ModulePluginList,
            <$P0 as PluginInstall>::Provisions:
                TAppend<<($($Ps,)+) as ModulePluginList>::Provisions>,
        {
            type Provisions = <<$P0 as PluginInstall>::Provisions as TAppend<
                <($($Ps,)+) as ModulePluginList>::Provisions,
            >>::Output;
        }
        impl_module_plugin_list!($($Ps),+);
    };
}

impl_module_plugin_list!(P0, P1, P2, P3, P4, P5, P6, P7);

/// Value-level fold that installs a module's
/// [`Plugins`](FeatureModule::Plugins) tuple onto the builder, one
/// [`AppBuilder::plugin`] call per element, in tuple order.
///
/// Parameterised by the builder's current `P`/`R`/`Mods` so the output types
/// are *exactly* the sequential fold `.plugin(a).plugin(b)…` produces — no
/// associativity reasoning the compiler cannot do. Implemented for `()` and
/// tuples of arity 1..=8.
#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot be installed as a feature module's `Plugins`",
    label = "not an installable tuple of plugins",
    note = "every type in `FeatureModule::Plugins` must implement `r2e::Plugin` (tuple arity at most 8)"
)]
pub trait ModulePlugins<P, R, Mods> {
    /// The provision list after installing every plugin in the tuple.
    type OutP;
    /// The requirement list after installing every plugin in the tuple.
    type OutR;
    /// The deferred-controller list after installing every plugin in the tuple.
    type OutMods;

    /// Install every plugin in the tuple, in tuple order.
    fn install_all(
        self,
        app: AppBuilder<NoState, P, R, Mods>,
    ) -> AppBuilder<NoState, Self::OutP, Self::OutR, Self::OutMods>;
}

impl<P, R, Mods> ModulePlugins<P, R, Mods> for () {
    type OutP = P;
    type OutR = R;
    type OutMods = Mods;

    fn install_all(self, app: AppBuilder<NoState, P, R, Mods>) -> AppBuilder<NoState, P, R, Mods> {
        app
    }
}

macro_rules! impl_module_plugins {
    ($P0:ident $p0:ident) => {
        impl<P, R, Mods, $P0> ModulePlugins<P, R, Mods> for ($P0,)
        where
            $P0: PluginInstall,
            P: TAppend<<$P0 as PluginInstall>::Provisions>,
            <$P0 as PluginInstall>::Required: PushRequired<R>,
            <$P0 as PluginInstall>::Controllers: PushPluginCtrls<$P0, Mods>,
        {
            type OutP = <P as TAppend<<$P0 as PluginInstall>::Provisions>>::Output;
            type OutR = <<$P0 as PluginInstall>::Required as PushRequired<R>>::Output;
            type OutMods =
                <<$P0 as PluginInstall>::Controllers as PushPluginCtrls<$P0, Mods>>::Output;

            fn install_all(
                self,
                app: AppBuilder<NoState, P, R, Mods>,
            ) -> AppBuilder<NoState, Self::OutP, Self::OutR, Self::OutMods> {
                app.plugin(self.0)
            }
        }
    };
    ($P0:ident $p0:ident, $($Ps:ident $ps:ident),+) => {
        impl<P, R, Mods, $P0, $($Ps),+> ModulePlugins<P, R, Mods> for ($P0, $($Ps),+)
        where
            $P0: PluginInstall,
            P: TAppend<<$P0 as PluginInstall>::Provisions>,
            <$P0 as PluginInstall>::Required: PushRequired<R>,
            <$P0 as PluginInstall>::Controllers: PushPluginCtrls<$P0, Mods>,
            ($($Ps,)+): ModulePlugins<
                <P as TAppend<<$P0 as PluginInstall>::Provisions>>::Output,
                <<$P0 as PluginInstall>::Required as PushRequired<R>>::Output,
                <<$P0 as PluginInstall>::Controllers as PushPluginCtrls<$P0, Mods>>::Output,
            >,
        {
            type OutP = <($($Ps,)+) as ModulePlugins<
                <P as TAppend<<$P0 as PluginInstall>::Provisions>>::Output,
                <<$P0 as PluginInstall>::Required as PushRequired<R>>::Output,
                <<$P0 as PluginInstall>::Controllers as PushPluginCtrls<$P0, Mods>>::Output,
            >>::OutP;
            type OutR = <($($Ps,)+) as ModulePlugins<
                <P as TAppend<<$P0 as PluginInstall>::Provisions>>::Output,
                <<$P0 as PluginInstall>::Required as PushRequired<R>>::Output,
                <<$P0 as PluginInstall>::Controllers as PushPluginCtrls<$P0, Mods>>::Output,
            >>::OutR;
            type OutMods = <($($Ps,)+) as ModulePlugins<
                <P as TAppend<<$P0 as PluginInstall>::Provisions>>::Output,
                <<$P0 as PluginInstall>::Required as PushRequired<R>>::Output,
                <<$P0 as PluginInstall>::Controllers as PushPluginCtrls<$P0, Mods>>::Output,
            >>::OutMods;

            fn install_all(
                self,
                app: AppBuilder<NoState, P, R, Mods>,
            ) -> AppBuilder<NoState, Self::OutP, Self::OutR, Self::OutMods> {
                let ($p0, $($ps,)+) = self;
                <($($Ps,)+) as ModulePlugins<_, _, _>>::install_all(
                    ($($ps,)+),
                    app.plugin($p0),
                )
            }
        }
        impl_module_plugins!($($Ps $ps),+);
    };
}

impl_module_plugins!(P0 p0, P1 p1, P2 p2, P3 p3, P4 p4, P5 p5, P6 p6, P7 p7);

/// Fold over a type-level list of [`Registrable`] provider types.
///
/// Derives, from [`FeatureModule::Providers`]:
/// - [`Provided`](Self::Provided): the list of provided bean types (for
///   beans, the type itself; for producers, the output type);
/// - [`Deps`](Self::Deps): the concatenation of every provider's declared
///   dependency list — the module's internal requirements, checked against
///   the module scope (provided ∪ imports) at `register_module`;
/// - [`register_into`](Self::register_into): registers every provider into
///   the global registry, in declaration order.

// ── Required-plugin checks ──────────────────────────────────────────────────
//
// A module may name whole plugins in `RequiredPlugins`. At `register_module`
// we verify that every provided bean of each such plugin is already in the
// provision list `P` — i.e. the plugin was installed before the module. The
// diagnostic names the *plugin* (and points at `.plugin(..)`), which is far
// clearer than the opaque missing-bean error a module controller would
// otherwise get on one of the plugin's internal handle types.

/// Compile-time witness that required plugin `Plug` is installed — every bean
/// in its [`PluginInstall::Provisions`](crate::plugin::PluginInstall::Provisions)
/// is present in the provision list `Self` (the app-global `P`).
///
/// The check is on the *provisions*, not on the plugin's identity: hand-writing
/// `.provide(..)` for every type a plugin provides satisfies it without the
/// plugin ever running. That is only reachable when a plugin's provision types
/// are constructible by the caller — a plugin whose provision is an
/// unconstructible marker (as `GrpcServer`'s `GrpcMarker` is, so that
/// `grpc_services(..)` really cannot compile without the plugin) is exact.
/// Transports that also need runtime wiring keep a boot-time backstop:
/// [`BeanError::MissingTransportPlugin`](crate::beans::BeanError::MissingTransportPlugin).
#[diagnostic::on_unimplemented(
    message = "this feature module requires the `{Plug}` plugin, which is not installed before it",
    label = "`{Plug}` must be installed before this module",
    note = "install it with `.plugin({Plug})` *before* `.register_module::<_>()` — a module's `RequiredPlugins` must already be in the provision list `P`"
)]
pub trait RequiredPluginInstalled<Plug, Idx> {}

// `do_not_recommend`: without it, a missing plugin surfaces as the inner
// `AllSatisfied`/`Contains` "type `X` was not provided" error on one of the
// plugin's internal handle types — the where-clause diagnostic wins. Suppressing
// this impl from recommendation makes the compiler report the unsatisfied
// `RequiredPluginInstalled` bound directly, so the plugin-naming message above
// fires.
#[diagnostic::do_not_recommend]
impl<P, Plug, Idx> RequiredPluginInstalled<Plug, Idx> for P
where
    Plug: crate::plugin::PluginInstall,
    Plug::Provisions: crate::type_list::AllSatisfied<P, Idx>,
{
}

/// Compile-time verification that every plugin in `Self` (a module's
/// `RequiredPlugins` tuple) is installed in the provision list `P`.
///
/// `Indices` is an opaque witness tuple inferred by the compiler.
#[diagnostic::on_unimplemented(
    message = "one or more of this feature module's required plugins are not installed",
    note = "each type in the module's `RequiredPlugins` must be `.plugin(..)`-ed before `.register_module`"
)]
pub trait RequiredPluginsInstalled<P, Indices> {}

impl<P> RequiredPluginsInstalled<P, ()> for () {}

macro_rules! impl_required_plugins_installed {
    ($($Plug:ident $Idx:ident),+) => {
        impl<P, $($Plug, $Idx),+> RequiredPluginsInstalled<P, ($($Idx,)+)> for ($($Plug,)+)
        where
            $(P: RequiredPluginInstalled<$Plug, $Idx>,)+
        {
        }
    };
}

impl_required_plugins_installed!(P0 I0);
impl_required_plugins_installed!(P0 I0, P1 I1);
impl_required_plugins_installed!(P0 I0, P1 I1, P2 I2);
impl_required_plugins_installed!(P0 I0, P1 I1, P2 I2, P3 I3);
impl_required_plugins_installed!(P0 I0, P1 I1, P2 I2, P3 I3, P4 I4);
impl_required_plugins_installed!(P0 I0, P1 I1, P2 I2, P3 I3, P4 I4, P5 I5);
impl_required_plugins_installed!(P0 I0, P1 I1, P2 I2, P3 I3, P4 I4, P5 I5, P6 I6);
impl_required_plugins_installed!(P0 I0, P1 I1, P2 I2, P3 I3, P4 I4, P5 I5, P6 I6, P7 I7);

/// Aggregate the state-independent dependency lists
/// ([`EndpointDeps::Deps`]) of a controller tuple.
///
/// This is what lets `register_module` check controller dependencies in the
/// NoState phase, before the state type exists: `EndpointDeps::Deps` is the
/// full list the state-generic `Controller::Deps` resolves to — core
/// `#[inject]` deps plus every guard/interceptor site's `DecoratorSpec::Deps`
/// — so the module-scope check covers decorators too.
/// Implemented for `()` and tuples of arity 1..=16.

// ── Deferred-controller entries ─────────────────────────────────────────────
//
// The builder's `Mods` list carries every controller set whose registration is
// deferred to `build_state()`. Two kinds live there — feature modules and
// plugin controllers — and each needs its own `ModuleList` impl. Rust has no
// negative reasoning, so `TCons<M, _> where M: FeatureModule` and
// `TCons<PluginCtrls<Pl>, _>` would be judged overlapping; both kinds are
// therefore wrapped in a distinct marker so the two impls are structurally
// disjoint.

/// `Mods` entry for a feature module registered with `register_module::<M>()`.
/// Marker only — never constructed.
pub struct ModEntry<M>(std::marker::PhantomData<fn() -> M>);

/// `Mods` entry for the controllers a plugin ships
/// ([`Plugin::Controllers`](crate::plugin::Plugin::Controllers)). Marker only —
/// never constructed. Pushed by [`PushPluginCtrls`] and only when the plugin
/// actually declares controllers, so `.plugin(..)` on a controller-free plugin
/// leaves `Mods` at `TNil` (which is what `with_state` requires).
pub struct PluginCtrls<Pl>(std::marker::PhantomData<fn() -> Pl>);

/// Type-level "push `Pl`'s controllers onto `Mods`, if it has any".
///
/// Implemented on the plugin's `Controllers` **tuple type**: `()` yields
/// `Mods` unchanged, any non-empty tuple yields `TCons<PluginCtrls<Pl>, Mods>`.
/// This keeps `Mods = TNil` — and therefore `with_state` — available for the
/// overwhelming majority of plugins, which ship no controllers.
pub trait PushPluginCtrls<Pl: ?Sized, Mods> {
    /// The resulting pending-controller list.
    type Output;
}

impl<Pl: ?Sized, Mods> PushPluginCtrls<Pl, Mods> for () {
    type Output = Mods;
}

macro_rules! impl_push_plugin_ctrls {
    ($($C:ident),+) => {
        impl<Pl, Mods, $($C),+> PushPluginCtrls<Pl, Mods> for ($($C,)+) {
            type Output = TCons<PluginCtrls<Pl>, Mods>;
        }
    };
}

impl_push_plugin_ctrls!(C0);
impl_push_plugin_ctrls!(C0, C1);
impl_push_plugin_ctrls!(C0, C1, C2);
impl_push_plugin_ctrls!(C0, C1, C2, C3);
impl_push_plugin_ctrls!(C0, C1, C2, C3, C4);
impl_push_plugin_ctrls!(C0, C1, C2, C3, C4, C5);
impl_push_plugin_ctrls!(C0, C1, C2, C3, C4, C5, C6);
impl_push_plugin_ctrls!(C0, C1, C2, C3, C4, C5, C6, C7);
impl_push_plugin_ctrls!(C0, C1, C2, C3, C4, C5, C6, C7, C8);
impl_push_plugin_ctrls!(C0, C1, C2, C3, C4, C5, C6, C7, C8, C9);
impl_push_plugin_ctrls!(C0, C1, C2, C3, C4, C5, C6, C7, C8, C9, C10);
impl_push_plugin_ctrls!(C0, C1, C2, C3, C4, C5, C6, C7, C8, C9, C10, C11);
impl_push_plugin_ctrls!(C0, C1, C2, C3, C4, C5, C6, C7, C8, C9, C10, C11, C12);
impl_push_plugin_ctrls!(C0, C1, C2, C3, C4, C5, C6, C7, C8, C9, C10, C11, C12, C13);
impl_push_plugin_ctrls!(C0, C1, C2, C3, C4, C5, C6, C7, C8, C9, C10, C11, C12, C13, C14);
impl_push_plugin_ctrls!(C0, C1, C2, C3, C4, C5, C6, C7, C8, C9, C10, C11, C12, C13, C14, C15);

/// Registers a plugin's controller tuple into the typed builder, **with** the
/// global dependency check.
///
/// Unlike feature-module controllers (checked module-locally at
/// `register_module`, so they may inject *private* module beans), a plugin's
/// controllers may only inject beans that are in the application's provision
/// list — the plugin's own [`Provided`](crate::plugin::Plugin::Provided) tuple
/// included, since it joined `P` at `.plugin(..)`. The check therefore runs
/// here, at `build_state()`, against the **final** state HList: order-
/// independent, exactly like [`Plugin::Deps`](crate::plugin::Plugin::Deps).
///
/// `W` collects one `(extraction-marker, dependency-indices)` witness pair per
/// element; it is always inferred. Implemented for `()` and tuples of arity
/// 1..=16.
#[diagnostic::on_unimplemented(
    message = "the `{Pl}` plugin's controllers cannot be registered",
    label = "installed here",
    note = "every type in `{Pl}::Controllers` must be a `#[controller]` type whose `#[inject]` dependencies are all in the application's provision list",
    note = "`.provide(..)` / `.register::<_>()` the missing bean, or add it to `{Pl}::Provided`"
)]
pub trait PluginControllerList<Pl, T: Clone + Send + Sync + 'static, W> {
    /// Register every controller in the tuple, in tuple order.
    ///
    /// Fallible: see [`ModuleControllers::register_all`].
    fn register_all(builder: AppBuilder<T>) -> Result<AppBuilder<T>, crate::beans::BeanError>;
}

impl<Pl, T: Clone + Send + Sync + 'static> PluginControllerList<Pl, T, ()> for () {
    fn register_all(builder: AppBuilder<T>) -> Result<AppBuilder<T>, crate::beans::BeanError> {
        Ok(builder)
    }
}

macro_rules! impl_plugin_controllers {
    ($C0:ident $W0:ident $D0:ident) => {
        // `do_not_recommend`: a missing bean otherwise surfaces as the inner
        // `AllSatisfied`/`Contains` error on the controller's dependency, with
        // no hint that a *plugin* pulled that controller in. Suppressing this
        // impl from recommendation makes the compiler report the unsatisfied
        // `PluginControllerList` bound, whose message names the plugin.
        #[diagnostic::do_not_recommend]
        impl<Pl, T, $C0, $W0, $D0> PluginControllerList<Pl, T, (($W0, $D0),)> for ($C0,)
        where
            T: Clone + Send + Sync + 'static,
            $C0: Controller<T, $W0>,
            $C0::Deps: crate::type_list::AllSatisfied<T, $D0>,
        {
            fn register_all(
                builder: AppBuilder<T>,
            ) -> Result<AppBuilder<T>, crate::beans::BeanError> {
                register_deferred::<T, $C0, $W0>(builder, None)
            }
        }
    };
    ($C0:ident $W0:ident $D0:ident, $($Cs:ident $Ws:ident $Ds:ident),+) => {
        #[diagnostic::do_not_recommend]
        impl<Pl, T, $C0, $W0, $D0, $($Cs, $Ws, $Ds),+>
            PluginControllerList<Pl, T, (($W0, $D0), $(($Ws, $Ds)),+)> for ($C0, $($Cs),+)
        where
            T: Clone + Send + Sync + 'static,
            $C0: Controller<T, $W0>,
            $C0::Deps: crate::type_list::AllSatisfied<T, $D0>,
            $($Cs: Controller<T, $Ws>,)+
            $($Cs::Deps: crate::type_list::AllSatisfied<T, $Ds>,)+
        {
            fn register_all(
                builder: AppBuilder<T>,
            ) -> Result<AppBuilder<T>, crate::beans::BeanError> {
                let builder = register_deferred::<T, $C0, $W0>(builder, None)?;
                $(let builder = register_deferred::<T, $Cs, $Ws>(builder, None)?;)+
                Ok(builder)
            }
        }
        impl_plugin_controllers!($($Cs $Ws $Ds),+);
    };
}

impl_plugin_controllers!(
    C0 W0 D0, C1 W1 D1, C2 W2 D2, C3 W3 D3, C4 W4 D4, C5 W5 D5, C6 W6 D6,
    C7 W7 D7, C8 W8 D8, C9 W9 D9, C10 W10 D10, C11 W11 D11, C12 W12 D12,
    C13 W13 D13, C14 W14 D14, C15 W15 D15
);
