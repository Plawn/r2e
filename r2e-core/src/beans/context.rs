#[allow(unused_imports)] // referenced by intra-doc links
use super::BeanRegistry;
use std::any::{type_name, Any, TypeId};
use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

// ── BeanContext ─────────────────────────────────────────────────────────────

/// Read-only container holding all resolved bean instances.
///
/// Produced by [`BeanRegistry::resolve`]. Each entry is keyed by [`TypeId`].
///
/// Internally uses a two-layer design: a shared `Arc` base (which lazy bean
/// factories can cheaply snapshot) plus an overlay for newly added entries.
/// This avoids `Arc::try_unwrap` failures when lazy factories hold snapshots.
pub struct BeanContext {
    /// Shared base entries. May be referenced by lazy bean factories.
    pub(super) base: Arc<HashMap<TypeId, Box<dyn Any + Send + Sync>>>,
    /// Overlay: entries added after the base was created. Checked first by `get()`.
    pub(super) overlay: HashMap<TypeId, Box<dyn Any + Send + Sync>>,
    /// Lazy bean slots: initialized on first `get::<T>()`.
    /// Shared via `Arc` so clones (used by lazy factory snapshots) see
    /// already-resolved values from the same `OnceLock` instances.
    lazy_slots: Arc<HashMap<TypeId, Arc<dyn super::lazy::LazyResolve>>>,
    /// Pre-destroy disposal hooks, built during [`resolve`](BeanRegistry::resolve)
    /// from the fully resolved graph. Drained by the builder into the async
    /// shutdown phase. Not carried across [`Clone`] (lazy factory snapshots must
    /// not re-run disposal). Behind a `Mutex` so `BeanContext` stays `Sync`
    /// despite the `FnOnce` hooks (which are `Send` but not `Sync`).
    pub(super) disposers: std::sync::Mutex<Vec<super::AsyncShutdownHook>>,
}

impl Clone for BeanContext {
    fn clone(&self) -> Self {
        Self {
            base: Arc::clone(&self.base),
            // Lazy snapshots don't need the overlay — they only depend on
            // beans that were already constructed (i.e., in the base).
            // But to keep Clone simple, we share the base and start a
            // fresh overlay. This is only used by lazy factories.
            overlay: HashMap::new(),
            // Share the same lazy slots so all clones see resolved values.
            lazy_slots: Arc::clone(&self.lazy_slots),
            // Disposal hooks are owned by the primary context only.
            disposers: std::sync::Mutex::new(Vec::new()),
        }
    }
}

impl fmt::Debug for BeanContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let lazy_count = self.lazy_slots.len();
        f.debug_struct("BeanContext")
            .field("base_count", &self.base.len())
            .field("overlay_count", &self.overlay.len())
            .field("lazy_count", &lazy_count)
            .finish()
    }
}

impl BeanContext {
    /// Create an empty context (no beans).
    ///
    /// Used as the placeholder before graph resolution and for the
    /// [`with_state`](crate::AppBuilder::with_state) path, which bypasses the
    /// bean graph entirely.
    pub fn empty() -> Self {
        Self::new(HashMap::new())
    }

    /// Create a new BeanContext wrapping the given entries as the shared base.
    pub(super) fn new(entries: HashMap<TypeId, Box<dyn Any + Send + Sync>>) -> Self {
        Self {
            base: Arc::new(entries),
            overlay: HashMap::new(),
            lazy_slots: Arc::new(HashMap::new()),
            disposers: std::sync::Mutex::new(Vec::new()),
        }
    }

    /// Drain the pre-destroy disposal hooks built during resolution.
    ///
    /// Called once by the builder to move the disposers into the async
    /// shutdown phase. Returns an empty vec on any context that never carried
    /// disposers (e.g. a lazy-factory snapshot clone or the `with_state` path).
    #[doc(hidden)]
    pub fn take_disposers(&mut self) -> Vec<super::AsyncShutdownHook> {
        std::mem::take(&mut *self.disposers.lock().expect("disposers lock poisoned"))
    }

    /// Attach lazy bean slots to this context.
    pub(super) fn with_lazy_slots(
        mut self,
        slots: Arc<HashMap<TypeId, Arc<dyn super::lazy::LazyResolve>>>,
    ) -> Self {
        self.lazy_slots = slots;
        self
    }

    /// Insert a new entry, creating a new context that shares the same base.
    ///
    /// If the base `Arc` has no other references, the new entry is merged
    /// into the base directly (zero overhead). Otherwise the entry goes
    /// into the overlay (which is checked first by `get()`).
    pub(super) fn with_new_entry(
        mut self,
        type_id: TypeId,
        value: Box<dyn Any + Send + Sync>,
    ) -> Self {
        // Fast path: if we're the sole owner of the base, merge everything
        // into a single HashMap for the next iteration.
        if let Some(base) = Arc::get_mut(&mut self.base) {
            // Drain overlay into base first
            for (k, v) in self.overlay.drain() {
                base.insert(k, v);
            }
            base.insert(type_id, value);
        } else {
            // A lazy factory holds a snapshot of the base. New entries
            // go into the overlay.
            self.overlay.insert(type_id, value);
        }
        self
    }

    /// Retrieve a bean by type, cloning it out of the context.
    ///
    /// Checks the overlay first, then the shared base. If the bean is not
    /// found eagerly, checks the lazy slots and constructs it on first access.
    ///
    /// # Panics
    ///
    /// Panics if the requested type was not registered or provided.
    pub fn get<T: Clone + 'static>(&self) -> T {
        self.try_get::<T>()
            .unwrap_or_else(|| panic!("Bean of type `{}` not found in context", type_name::<T>()))
    }

    /// Try to retrieve an **eagerly constructed** bean by type, without
    /// touching the lazy slots. Used by the dev-reload partial rebuild to
    /// clone unchanged instances out of the previous cycle's context —
    /// a lazy bean must never be force-resolved just to be carried over
    /// (its slot `Arc` is reused instead).
    pub(super) fn try_get_eager<T: Clone + 'static>(&self) -> Option<T> {
        let tid = TypeId::of::<T>();
        self.overlay
            .get(&tid)
            .or_else(|| self.base.get(&tid))
            .and_then(|v| v.downcast_ref::<T>())
            .cloned()
    }

    /// Look up a lazy slot by `TypeId`. Used by the dev-reload partial
    /// rebuild to carry an unchanged lazy bean's slot (and any
    /// already-resolved value inside it) into the next cycle's context.
    pub(super) fn lazy_slot(&self, tid: TypeId) -> Option<Arc<dyn super::lazy::LazyResolve>> {
        self.lazy_slots.get(&tid).cloned()
    }

    /// Try to retrieve a bean by type, returning `None` if absent.
    pub fn try_get<T: Clone + 'static>(&self) -> Option<T> {
        let tid = TypeId::of::<T>();
        // Fast path: eagerly-constructed bean (overlay → base)
        if let Some(val) = self
            .overlay
            .get(&tid)
            .or_else(|| self.base.get(&tid))
            .and_then(|v| v.downcast_ref::<T>())
        {
            return Some(val.clone());
        }
        // Lazy path: construct on first access
        let resolved = self.lazy_slots.get(&tid)?.resolve(self);
        resolved.downcast_ref::<T>().cloned()
    }
}

impl crate::type_list::BeanLookup for BeanContext {
    fn lookup_bean(&self, tid: TypeId) -> Option<&(dyn Any + Send + Sync)> {
        self.overlay
            .get(&tid)
            .or_else(|| self.base.get(&tid))
            .map(Box::as_ref)
    }
}

// ── Type-list → HList materialization ────────────────────────────────────

/// Materialize a type-level provision list (`TCons<A, TCons<B, TNil>>`) into a
/// value-level [`HCons`](crate::type_list::HCons) list by pulling each bean out
/// of the resolved [`BeanContext`].
///
/// Implemented in 16-cell strides so large bean graphs stay well under the
/// trait recursion limit. Called once at the end of `AppBuilder::build_state()`.
pub trait BuildHList {
    /// The materialized value-level HList type.
    type Output: Send + Sync + 'static;

    /// Pull every slot from the context, preserving list order.
    ///
    /// # Panics
    ///
    /// Panics if a slot's type is absent from the context. This should never
    /// happen: every type in the provision list `P` was registered or provided
    /// on the builder, and graph resolution fails earlier (with a proper
    /// error) if a bean could not be constructed.
    fn build_hlist(ctx: &BeanContext) -> Self::Output;

    /// [`build_hlist`](Self::build_hlist), wrapped in the
    /// [`BeanState`](crate::type_list::BeanState) the router is actually given
    /// — so the per-request state clone is one refcount bump instead of one
    /// per bean.
    fn build_bean_state(ctx: &BeanContext) -> crate::type_list::BeanState<Self::Output> {
        crate::type_list::BeanState::new(Self::build_hlist(ctx))
    }
}

macro_rules! ctx_hlist_ty {
    ($head:ident => $tail:ty) => { crate::type_list::HCons<$head, $tail> };
    ($head:ident, $($rest:ident),+ => $tail:ty) => {
        crate::type_list::HCons<$head, ctx_hlist_ty!($($rest),+ => $tail)>
    };
}

macro_rules! ctx_tlist_ty {
    ($head:ident => $tail:ty) => { crate::type_list::TCons<$head, $tail> };
    ($head:ident, $($rest:ident),+ => $tail:ty) => {
        crate::type_list::TCons<$head, ctx_tlist_ty!($($rest),+ => $tail)>
    };
}

macro_rules! ctx_build_hlist_val {
    ($ctx:expr; $head:ident => $tail:expr) => {
        crate::type_list::HCons {
            head: $ctx.get::<$head>(),
            tail: $tail,
        }
    };
    ($ctx:expr; $head:ident, $($rest:ident),+ => $tail:expr) => {
        crate::type_list::HCons {
            head: $ctx.get::<$head>(),
            tail: ctx_build_hlist_val!($ctx; $($rest),+ => $tail),
        }
    };
}

macro_rules! short_build_hlist {
    ($($T:ident),+) => {
        impl<$($T: Clone + Send + Sync + 'static),+> BuildHList
            for ctx_tlist_ty!($($T),+ => crate::type_list::TNil)
        {
            type Output = ctx_hlist_ty!($($T),+ => crate::type_list::HNil);

            fn build_hlist(ctx: &BeanContext) -> Self::Output {
                ctx_build_hlist_val!(ctx; $($T),+ => crate::type_list::HNil)
            }
        }
    };
}

impl BuildHList for crate::type_list::TNil {
    type Output = crate::type_list::HNil;

    fn build_hlist(_ctx: &BeanContext) -> crate::type_list::HNil {
        crate::type_list::HNil
    }
}

short_build_hlist!(T0);
short_build_hlist!(T0, T1);
short_build_hlist!(T0, T1, T2);
short_build_hlist!(T0, T1, T2, T3);
short_build_hlist!(T0, T1, T2, T3, T4);
short_build_hlist!(T0, T1, T2, T3, T4, T5);
short_build_hlist!(T0, T1, T2, T3, T4, T5, T6);
short_build_hlist!(T0, T1, T2, T3, T4, T5, T6, T7);
short_build_hlist!(T0, T1, T2, T3, T4, T5, T6, T7, T8);
short_build_hlist!(T0, T1, T2, T3, T4, T5, T6, T7, T8, T9);
short_build_hlist!(T0, T1, T2, T3, T4, T5, T6, T7, T8, T9, T10);
short_build_hlist!(T0, T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11);
short_build_hlist!(T0, T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11, T12);
short_build_hlist!(T0, T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11, T12, T13);
short_build_hlist!(T0, T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11, T12, T13, T14);

impl<
        T0: Clone + Send + Sync + 'static,
        T1: Clone + Send + Sync + 'static,
        T2: Clone + Send + Sync + 'static,
        T3: Clone + Send + Sync + 'static,
        T4: Clone + Send + Sync + 'static,
        T5: Clone + Send + Sync + 'static,
        T6: Clone + Send + Sync + 'static,
        T7: Clone + Send + Sync + 'static,
        T8: Clone + Send + Sync + 'static,
        T9: Clone + Send + Sync + 'static,
        T10: Clone + Send + Sync + 'static,
        T11: Clone + Send + Sync + 'static,
        T12: Clone + Send + Sync + 'static,
        T13: Clone + Send + Sync + 'static,
        T14: Clone + Send + Sync + 'static,
        T15: Clone + Send + Sync + 'static,
        Tail: BuildHList,
    > BuildHList
    for ctx_tlist_ty!(T0, T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11, T12, T13, T14, T15 => Tail)
{
    type Output = crate::type_list::HBlock<
        (
            T0, T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11, T12, T13, T14, T15,
        ),
        Tail::Output,
    >;

    fn build_hlist(ctx: &BeanContext) -> Self::Output {
        crate::type_list::HBlock {
            slots: (
                ctx.get::<T0>(),
                ctx.get::<T1>(),
                ctx.get::<T2>(),
                ctx.get::<T3>(),
                ctx.get::<T4>(),
                ctx.get::<T5>(),
                ctx.get::<T6>(),
                ctx.get::<T7>(),
                ctx.get::<T8>(),
                ctx.get::<T9>(),
                ctx.get::<T10>(),
                ctx.get::<T11>(),
                ctx.get::<T12>(),
                ctx.get::<T13>(),
                ctx.get::<T14>(),
                ctx.get::<T15>(),
            ),
            tail: Tail::build_hlist(ctx),
        }
    }
}
