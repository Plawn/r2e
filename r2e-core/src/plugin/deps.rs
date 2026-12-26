use crate::beans::BeanContext;
use crate::type_list::{TCons, TNil};

/// Maps a concrete tuple of dependency types to a type-level list and
/// resolves them out of a [`BeanContext`].
///
/// Used as [`Plugin::Deps`](crate::Plugin::Deps): each element is resolved from
/// the bean graph before [`Plugin::build`](crate::Plugin::build) runs, and
/// verified against the final provision list at `build_state()`.
pub trait PluginDeps: Send {
    /// The type-level list representation of these dependencies.
    type AsList;

    /// The runtime `(TypeId, type name)` pairs of these dependencies.
    ///
    /// Used as the plugin build node's edges in the bean graph's topological
    /// sort — the plugin's [`build`](crate::Plugin::build) runs only
    /// after every dependency is constructed. Generated from the tuple shape,
    /// so it can never drift from [`resolve_from_context`](Self::resolve_from_context).
    fn dependencies() -> Vec<(std::any::TypeId, &'static str)>;

    /// Resolve all dependency values from the (partially or fully)
    /// materialized [`BeanContext`].
    ///
    /// # Panics
    ///
    /// Panics if a required bean is absent from the context. This should never
    /// happen: `Deps` is appended to the builder's requirement list and
    /// verified against the final provision list at `build_state()`.
    fn resolve_from_context(ctx: &BeanContext) -> Self;
}

// Arity 0
impl PluginDeps for () {
    type AsList = TNil;

    fn dependencies() -> Vec<(std::any::TypeId, &'static str)> {
        Vec::new()
    }

    fn resolve_from_context(_ctx: &BeanContext) -> Self {}
}

macro_rules! impl_plugin_deps {
    ($($T:ident),+) => {
        impl<$($T),+> PluginDeps for ($($T,)+)
        where
            $($T: Clone + Send + Sync + 'static),+
        {
            type AsList = impl_plugin_deps!(@list $($T),+);

            fn dependencies() -> Vec<(std::any::TypeId, &'static str)> {
                vec![$(
                    (std::any::TypeId::of::<$T>(), std::any::type_name::<$T>()),
                )+]
            }

            fn resolve_from_context(ctx: &BeanContext) -> Self {
                ($(
                    ctx.try_get::<$T>().unwrap_or_else(|| {
                        panic!(
                            "PluginDeps: bean `{}` not found in the resolved bean context (this is a bug — \
                             plugin `Deps` is appended to the builder's requirement list and should have been \
                             verified against the final provision list at `build_state()`)",
                            std::any::type_name::<$T>()
                        )
                    }),
                )+)
            }
        }
    };
    (@list $head:ident) => { TCons<$head, TNil> };
    (@list $head:ident, $($rest:ident),+) => { TCons<$head, impl_plugin_deps!(@list $($rest),+)> };
}

impl_plugin_deps!(A);
impl_plugin_deps!(A, B);
impl_plugin_deps!(A, B, C);
impl_plugin_deps!(A, B, C, D);
impl_plugin_deps!(A, B, C, D, E);
impl_plugin_deps!(A, B, C, D, E, F);
impl_plugin_deps!(A, B, C, D, E, F, G);
impl_plugin_deps!(A, B, C, D, E, F, G, H);
