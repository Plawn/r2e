//! Compile-time type-level list for tracking provided bean types.
//!
//! This module implements a type-level linked list that enables the compiler to
//! verify at compile time that all required types have been provided to the
//! [`AppBuilder`](crate::AppBuilder) before calling `build_state()`.
//!
//! # How It Works
//!
//! The type-level list is built using two types:
//! - [`TNil`]: Represents an empty list
//! - [`TCons<H, T>`]: A "cons cell" where `H` is the head type and `T` is the tail
//!
//! When you call `.provide(value)` or `.register::<T>()` on the builder, the
//! provision type parameter grows:
//!
//! ```text
//! AppBuilder<NoState, TNil>                    // Initial: empty list
//!     .provide(pool)                           // → AppBuilder<NoState, TCons<Pool, TNil>>
//!     .register::<UserService>()              // → AppBuilder<NoState, TCons<UserService, TCons<Pool, TNil>>>
//! ```
//!
//! # Compile-Time Verification
//!
//! At `build_state()`, [`AllGroupsSatisfied`] checks the requirement groups
//! in `R` against the provisions in `P`. [`ProvisionIndex`] groups `P` into
//! two-tier blocks (16-slot blocks grouped into 128-slot superblocks). At
//! `register_controller()`, the controller's dependencies are checked against
//! the materialized [`BeanState`] using 16-slot blocks.
//! In both cases [`AllSatisfied`] resolves one [`Contains`] bound per dependency.
//!
//! If a required type is missing, the compiler produces a clear error message
//! thanks to `#[diagnostic::on_unimplemented]`.
//!
//! `build_state()` then materializes `P` into a value-level [`HCons`] chain
//! (via [`BuildHList`]) — the application state, with no hand-written struct.
//!
//! # Example
//!
//! ```ignore
//! // This compiles:
//! AppBuilder::new()
//!     .provide(pool)
//!     .register::<UserService>()   // UserService depends on Pool — satisfied
//!     .build_state()
//!     .await
//!
//! // This fails at compile time with a helpful error:
//! AppBuilder::new()
//!     .register::<UserService>()   // ✗ Pool never provided
//!     .build_state()
//!     .await
//! // Error: type `Pool` was not provided to the AppBuilder
//! //        missing `.provide(value)` or `.register::<Pool>()`
//! ```
//!
//! # Index Witnesses
//!
//! The `Idx` parameter in [`Contains<H, Idx>`] is an "index witness" that tells
//! the compiler where in the list the type was found:
//! - [`Here`]: The type is at the head of the list
//! - [`There<I>`]: The type is somewhere in the tail (recursively)
//!
//! This mechanism avoids overlapping trait implementations and allows the compiler
//! to resolve each `Contains` bound independently.

mod provision_index;
pub use provision_index::ProvisionIndex;

use std::marker::PhantomData;

/// Empty type-level list.
///
/// Represents a provision list with no types. This is the initial state of
/// `AppBuilder::new()`.
pub struct TNil;

/// Cons cell: `H` is a provided type, `T` is the rest of the list.
///
/// Each call to `.provide::<T>()` or `.register::<T>()` wraps the current
/// list in a new `TCons`:
///
/// ```text
/// TCons<UserService, TCons<Pool, TNil>>
///   │                  │
///   │                  └─ Pool was provided first
///   └─ UserService was provided second
/// ```
///
/// Uses `PhantomData<fn() -> (H, T)>` to avoid imposing `Send`/`Sync`
/// constraints on phantom type parameters.
pub struct TCons<H, T>(PhantomData<fn() -> (H, T)>);

/// Index witness: the element was found at the head of the list.
///
/// Used in `Contains<H, Here>` to indicate that type `H` is the first
/// element of the type-level list.
pub struct Here;

/// Index witness: the element was found somewhere in the tail.
///
/// Used in `Contains<H, There<I>>` to indicate that type `H` is not at
/// the head, but somewhere deeper in the list at index `I`.
pub struct There<T>(PhantomData<fn() -> T>);

/// Compile-time witness that type `H` is present in the type-level list `Self`,
/// located at position `Idx`.
///
/// The `Idx` parameter is an index witness (`Here` or `There<...>`) that guides
/// the compiler's trait resolution and avoids overlapping impls. It is always
/// inferred automatically — users never need to specify it.
///
/// # Trait Implementations
///
/// ```text
/// // Base case: H is at the head
/// impl<H, T> Contains<H, Here> for TCons<H, T> {}
///
/// // Recursive case: H is in the tail
/// impl<H, X, T, I> Contains<H, There<I>> for TCons<X, T>
/// where T: Contains<H, I> {}
/// ```
#[diagnostic::on_unimplemented(
    message = "type `{H}` was not provided to the AppBuilder",
    label = "missing `.provide::<{H}>()` or `.register::<{H}>()`",
    note = "every dependency must be provided or registered as a bean before calling `build_state()`"
)]
pub trait Contains<H, Idx> {}

// Base case: H is the head of the list.
impl<H, T> Contains<H, Here> for TCons<H, T> {}

// Recursive case: H is somewhere in the tail.
impl<H, X, T, I> Contains<H, There<I>> for TCons<X, T> where T: Contains<H, I> {}

// ── Value-level HList (the application state) ────────────────────────────

/// Empty value-level list. The state of an app with no provisions.
///
/// Value-level counterpart of [`TNil`].
#[derive(Clone, Copy, Debug, Default)]
pub struct HNil;

/// Value-level cons cell: `head` is a resolved bean instance, `tail` is the
/// rest of the state.
///
/// Value-level counterpart of [`TCons`]. The application state produced by
/// [`AppBuilder::build_state`](crate::AppBuilder::build_state) is an `HCons`
/// chain whose shape mirrors the builder's provision list `P`, assembled via
/// [`BuildHList`]. Beans are accessed by type through [`HasBean`] /
/// [`BeanAccess::get`], which monomorphize to a fixed-offset field access.
#[derive(Clone, Copy, Debug)]
pub struct HCons<H, T> {
    /// The resolved bean instance at this slot.
    pub head: H,
    /// The rest of the state.
    pub tail: T,
}

/// Value-level 16-slot block of resolved bean instances plus the remainder of
/// the state.
///
/// [`BuildHList`](crate::beans::BuildHList) chunks provision lists of 16 or
/// more beans into `HBlock` cells so the type nesting depth of
/// [`BeanState<L>`] scales as `N / 16` instead of `N`. This keeps auto-trait
/// (`Send`/`Sync`), [`HasBean`], [`Contains`], and [`BeanLookup`] resolution
/// well below rustc's default recursion limit even for graphs with hundreds of
/// beans, while [`HasBean`] still monomorphizes to a direct tuple-field access.
#[derive(Clone, Copy, Debug)]
pub struct HBlock<Slots, Tail> {
    /// The 16 resolved bean instances in this block.
    pub slots: Slots,
    /// The rest of the state (`HBlock`, short `HCons`, or `HNil`).
    pub tail: Tail,
}

/// Compile-time indexed access to a bean of type `T` stored in a value-level
/// HList state.
///
/// `Idx` is an index witness ([`Here`] / [`There`]) that guides trait
/// resolution, exactly like [`Contains`] — it is always inferred, never
/// written by users. Prefer calling [`BeanAccess::get`], which hides the
/// witness entirely: `state.get::<T>()`.
///
/// Resolution monomorphizes to a direct field access (`.tail.tail.head`) —
/// struct-speed, no `TypeId` lookup, hash, or downcast.
#[diagnostic::on_unimplemented(
    message = "bean `{T}` is not present in the application state",
    label = "`{T}` was never provided or registered on the AppBuilder",
    note = "add `.provide(value)` or `.register::<{T}>()` before `build_state()` so the bean is part of the provision list"
)]
pub trait HasBean<T, Idx> {
    /// Clone the bean of type `T` out of the state.
    fn get_bean(&self) -> T;
}

// Base case: T is the head of the list.
impl<H: Clone, Tail> HasBean<H, Here> for HCons<H, Tail> {
    #[inline(always)]
    fn get_bean(&self) -> H {
        self.head.clone()
    }
}

// Recursive case: T is somewhere in the tail.
impl<H, Tail, T, I> HasBean<T, There<I>> for HCons<H, Tail>
where
    Tail: HasBean<T, I>,
{
    #[inline(always)]
    fn get_bean(&self) -> T {
        self.tail.get_bean()
    }
}

// Resolve a bean slot on the 16-tuple alone so rustc never carries the remaining
// `HBlock` tail across the 16 candidate checks.
trait HasBeanSlot<T, const N: usize> {
    fn get_slot(&self) -> T;
}

macro_rules! hblock_bean_slots {
    ($(($bean:ident, $idx:tt)),+) => {
        $(
            impl<T0, T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11, T12, T13, T14, T15>
                HasBeanSlot<$bean, $idx>
                for (T0, T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11, T12, T13, T14, T15)
            where
                $bean: Clone,
            {
                #[inline(always)]
                fn get_slot(&self) -> $bean {
                    self.$idx.clone()
                }
            }
        )+
    };
}

hblock_bean_slots!(
    (T0, 0),
    (T1, 1),
    (T2, 2),
    (T3, 3),
    (T4, 4),
    (T5, 5),
    (T6, 6),
    (T7, 7),
    (T8, 8),
    (T9, 9),
    (T10, 10),
    (T11, 11),
    (T12, 12),
    (T13, 13),
    (T14, 14),
    (T15, 15)
);

#[diagnostic::do_not_recommend]
impl<Slots, Tail, T, const N: usize> HasBean<T, provision_index::Slot<N>> for HBlock<Slots, Tail>
where
    Slots: HasBeanSlot<T, N>,
{
    #[inline(always)]
    fn get_bean(&self) -> T {
        self.slots.get_slot()
    }
}

#[diagnostic::do_not_recommend]
impl<Slots, Tail, T, I> HasBean<T, provision_index::Next<I>> for HBlock<Slots, Tail>
where
    Tail: HasBean<T, I>,
{
    #[inline(always)]
    fn get_bean(&self) -> T {
        self.tail.get_bean()
    }
}

/// Witness-free façade over [`HasBean`]: `state.get::<T>()`.
///
/// The index witness lives on the trait (`Idx`) while the bean type lives on
/// the method (`T`), so call sites name only the bean type — the compiler
/// infers `Idx` from the `Self: HasBean<T, Idx>` bound:
///
/// ```ignore
/// let service = state.get::<UserService>();
/// ```
pub trait BeanAccess<Idx> {
    /// Clone the bean of type `T` out of the state.
    fn get<T>(&self) -> T
    where
        Self: HasBean<T, Idx>;
}

impl<S, Idx> BeanAccess<Idx> for S {
    #[inline(always)]
    fn get<T>(&self) -> T
    where
        Self: HasBean<T, Idx>,
    {
        self.get_bean()
    }
}

// `Contains` also holds for the value-level HList, so requirement lists
// (`TCons` chains) can be checked against the materialized state type with the
// same `AllSatisfied` machinery used against the provision list `P`.
impl<H, T> Contains<H, Here> for HCons<H, T> {}
impl<H, X, T, I> Contains<H, There<I>> for HCons<X, T> where T: Contains<H, I> {}

// ── The router state: the HList behind one Arc ───────────────────────────

/// The application state installed on the router: the resolved bean
/// [`HCons`] chain `L` held behind a single [`Arc`](std::sync::Arc).
///
/// # Why the wrapper exists
///
/// The HTTP backend clones the router state on **every** request, whether or
/// not the handler declares `State<S>` — the router hands each handler its
/// own `state.clone()`. Installing the bare
/// `HCons` chain therefore cost the sum of every bean's `Clone` — O(N) in the
/// size of the bean graph. Beans are `Arc`-shaped by convention, so that was
/// usually N refcount bumps rather than N deep copies, but nothing *enforced*
/// it and N grows with the app.
///
/// `BeanState` makes that cost **O(1) in the number of beans**: each state
/// clone is one `Arc` refcount bump whatever the graph's width, and no bean's
/// own `Clone` runs on the request path at all. (The backend performs *two*
/// such clones per request, measured — the guarantee is that the count no
/// longer depends on N, not that it is exactly one. Task #992,
/// `docs/claude/hot-path-clone-audit.md`.)
///
/// # Access costs are unchanged
///
/// Every access trait is forwarded to the inner list, so how a bean is found
/// is exactly what it was — the wrapper only puts one pointer dereference in
/// front of it:
///
/// - [`HasBean<T, Idx>`] — delegated, index witnesses preserved, so
///   `state.get::<T>()` still monomorphizes to `(*arc).tail.tail.head.clone()`:
///   one dereference, then the same constant field offset as before. No
///   `TypeId` lookup, no hashing, no downcast.
/// - [`Contains<H, Idx>`] — checked against `L::Index` for `L: ProvisionIndex`.
///   Controller and service dependency checks retain the HList witnesses.
/// - [`BeanLookup`] — delegated, for the witness-free `state.bean::<T>()`.
///   That one is **not** a fixed offset and never was: it is a runtime walk
///   down the list comparing `TypeId`s, O(N) constant integer compares. This
///   wrapper leaves that cost exactly as it found it. Prefer
///   [`BeanAccess::get`] wherever an index witness can be threaded.
/// - [`Deref`](std::ops::Deref)`<Target = L>` — for the rare code that wants
///   the list itself.
///
/// [`BeanAccess::get`] comes along for free: it is a blanket impl over any
/// `Self: HasBean<T, Idx>`.
///
/// Built once by
/// [`AppBuilder::build_state`](crate::AppBuilder::build_state); tests that
/// hand-assemble a state wrap their list with [`BeanState::new`].
pub struct BeanState<L>(std::sync::Arc<L>);

impl<L> BeanState<L> {
    /// Wrap a materialized HList as the router state.
    #[inline]
    pub fn new(list: L) -> Self {
        BeanState(std::sync::Arc::new(list))
    }

    /// Borrow the underlying HList.
    #[inline(always)]
    pub fn list(&self) -> &L {
        &self.0
    }
}

impl<L> Clone for BeanState<L> {
    /// One refcount bump, whatever the graph's width — this is the whole point
    /// of the wrapper, and it is what the HTTP backend runs per request (twice,
    /// as it happens; the guarantee is O(1) in the number of beans, not "once").
    #[inline(always)]
    fn clone(&self) -> Self {
        BeanState(std::sync::Arc::clone(&self.0))
    }
}

impl<L> std::ops::Deref for BeanState<L> {
    type Target = L;

    #[inline(always)]
    fn deref(&self) -> &L {
        &self.0
    }
}

impl<L: std::fmt::Debug> std::fmt::Debug for BeanState<L> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("BeanState").field(&*self.0).finish()
    }
}

impl<L, T, Idx> HasBean<T, Idx> for BeanState<L>
where
    L: HasBean<T, Idx>,
{
    #[inline(always)]
    fn get_bean(&self) -> T {
        self.0.get_bean()
    }
}

impl<L, H, Idx> Contains<H, Idx> for BeanState<L>
where
    L: ProvisionIndex,
    L::Index: Contains<H, Idx>,
{
}

/// Dynamic (`TypeId`-based) bean access over a value-level HList state.
///
/// The witness-free complement of [`HasBean`], for generic code that **cannot
/// carry an index witness**: trait impls where the witness would be an
/// unconstrained impl parameter (E0207) and the concrete implementor type is
/// not nameable by generated code — `ManagedResource` providers like
/// `HasPool`. (Guards and interceptors no longer read the state: they are
/// built once from the `BeanContext` via `DecoratorSpec` and hold their beans
/// as fields.)
///
/// Resolution monomorphizes to a chain of constant `TypeId` comparisons (no
/// hashing, no heap), so a lookup costs at most one integer compare per state
/// slot. Prefer [`HasBean`] / [`BeanAccess::get`] wherever a witness can be
/// threaded — it compiles to a direct field access and turns a missing bean
/// into a compile error, whereas `BeanLookup` reports absence at runtime via
/// `None`.
pub trait BeanLookup {
    /// Borrow the bean with the given `TypeId`, if present.
    fn lookup_bean(&self, tid: std::any::TypeId) -> Option<&(dyn std::any::Any + Send + Sync)>;

    /// Borrow the bean of type `T`, if present.
    fn bean_ref<T: Send + Sync + 'static>(&self) -> Option<&T> {
        self.lookup_bean(std::any::TypeId::of::<T>())?
            .downcast_ref()
    }

    /// Clone the bean of type `T` out of the state, if present.
    fn bean<T: Clone + Send + Sync + 'static>(&self) -> Option<T> {
        self.bean_ref::<T>().cloned()
    }
}

macro_rules! hlist_ty {
    ($head:ident => $tail:ty) => { HCons<$head, $tail> };
    ($head:ident, $($rest:ident),+ => $tail:ty) => {
        HCons<$head, hlist_ty!($($rest),+ => $tail)>
    };
}

macro_rules! tlist_ty {
    ($head:ident => $tail:ty) => { TCons<$head, $tail> };
    ($head:ident, $($rest:ident),+ => $tail:ty) => {
        TCons<$head, tlist_ty!($($rest),+ => $tail)>
    };
}

macro_rules! lookup_fields {
    ($self:expr, $tid:expr; $head:ident) => {
        if std::any::TypeId::of::<$head>() == $tid {
            Some(&$self.head)
        } else {
            None
        }
    };
    ($self:expr, $tid:expr; $head:ident, $($rest:ident),+) => {
        if std::any::TypeId::of::<$head>() == $tid {
            Some(&$self.head)
        } else {
            lookup_fields!($self.tail, $tid; $($rest),+)
        }
    };
    (@with_tail $self:expr, $tid:expr; $head:ident) => {
        if std::any::TypeId::of::<$head>() == $tid {
            Some(&$self.head)
        } else {
            $self.tail.lookup_bean($tid)
        }
    };
    (@with_tail $self:expr, $tid:expr; $head:ident, $($rest:ident),+) => {
        if std::any::TypeId::of::<$head>() == $tid {
            Some(&$self.head)
        } else {
            lookup_fields!(@with_tail $self.tail, $tid; $($rest),+)
        }
    };
}

macro_rules! short_bean_lookup {
    ($($T:ident),+) => {
        impl<$($T: Send + Sync + 'static),+> BeanLookup for hlist_ty!($($T),+ => HNil) {
            #[inline(always)]
            fn lookup_bean(
                &self,
                tid: std::any::TypeId,
            ) -> Option<&(dyn std::any::Any + Send + Sync)> {
                lookup_fields!(self, tid; $($T),+)
            }
        }
    };
}

impl BeanLookup for HNil {
    #[inline(always)]
    fn lookup_bean(&self, _tid: std::any::TypeId) -> Option<&(dyn std::any::Any + Send + Sync)> {
        None
    }
}

short_bean_lookup!(T0);
short_bean_lookup!(T0, T1);
short_bean_lookup!(T0, T1, T2);
short_bean_lookup!(T0, T1, T2, T3);
short_bean_lookup!(T0, T1, T2, T3, T4);
short_bean_lookup!(T0, T1, T2, T3, T4, T5);
short_bean_lookup!(T0, T1, T2, T3, T4, T5, T6);
short_bean_lookup!(T0, T1, T2, T3, T4, T5, T6, T7);
short_bean_lookup!(T0, T1, T2, T3, T4, T5, T6, T7, T8);
short_bean_lookup!(T0, T1, T2, T3, T4, T5, T6, T7, T8, T9);
short_bean_lookup!(T0, T1, T2, T3, T4, T5, T6, T7, T8, T9, T10);
short_bean_lookup!(T0, T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11);
short_bean_lookup!(T0, T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11, T12);
short_bean_lookup!(T0, T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11, T12, T13);
short_bean_lookup!(T0, T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11, T12, T13, T14);

impl<
        T0: Send + Sync + 'static,
        T1: Send + Sync + 'static,
        T2: Send + Sync + 'static,
        T3: Send + Sync + 'static,
        T4: Send + Sync + 'static,
        T5: Send + Sync + 'static,
        T6: Send + Sync + 'static,
        T7: Send + Sync + 'static,
        T8: Send + Sync + 'static,
        T9: Send + Sync + 'static,
        T10: Send + Sync + 'static,
        T11: Send + Sync + 'static,
        T12: Send + Sync + 'static,
        T13: Send + Sync + 'static,
        T14: Send + Sync + 'static,
        T15: Send + Sync + 'static,
        Tail: BeanLookup,
    > BeanLookup
    for hlist_ty!(T0, T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11, T12, T13, T14, T15 => Tail)
{
    #[inline(always)]
    fn lookup_bean(&self, tid: std::any::TypeId) -> Option<&(dyn std::any::Any + Send + Sync)> {
        lookup_fields!(@with_tail self, tid; T0, T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11, T12, T13, T14, T15)
    }
}

impl<
        T0: Send + Sync + 'static,
        T1: Send + Sync + 'static,
        T2: Send + Sync + 'static,
        T3: Send + Sync + 'static,
        T4: Send + Sync + 'static,
        T5: Send + Sync + 'static,
        T6: Send + Sync + 'static,
        T7: Send + Sync + 'static,
        T8: Send + Sync + 'static,
        T9: Send + Sync + 'static,
        T10: Send + Sync + 'static,
        T11: Send + Sync + 'static,
        T12: Send + Sync + 'static,
        T13: Send + Sync + 'static,
        T14: Send + Sync + 'static,
        T15: Send + Sync + 'static,
        Tail: BeanLookup,
    > BeanLookup
    for HBlock<(T0, T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11, T12, T13, T14, T15), Tail>
{
    #[inline(always)]
    fn lookup_bean(&self, tid: std::any::TypeId) -> Option<&(dyn std::any::Any + Send + Sync)> {
        if std::any::TypeId::of::<T0>() == tid {
            Some(&self.slots.0)
        } else if std::any::TypeId::of::<T1>() == tid {
            Some(&self.slots.1)
        } else if std::any::TypeId::of::<T2>() == tid {
            Some(&self.slots.2)
        } else if std::any::TypeId::of::<T3>() == tid {
            Some(&self.slots.3)
        } else if std::any::TypeId::of::<T4>() == tid {
            Some(&self.slots.4)
        } else if std::any::TypeId::of::<T5>() == tid {
            Some(&self.slots.5)
        } else if std::any::TypeId::of::<T6>() == tid {
            Some(&self.slots.6)
        } else if std::any::TypeId::of::<T7>() == tid {
            Some(&self.slots.7)
        } else if std::any::TypeId::of::<T8>() == tid {
            Some(&self.slots.8)
        } else if std::any::TypeId::of::<T9>() == tid {
            Some(&self.slots.9)
        } else if std::any::TypeId::of::<T10>() == tid {
            Some(&self.slots.10)
        } else if std::any::TypeId::of::<T11>() == tid {
            Some(&self.slots.11)
        } else if std::any::TypeId::of::<T12>() == tid {
            Some(&self.slots.12)
        } else if std::any::TypeId::of::<T13>() == tid {
            Some(&self.slots.13)
        } else if std::any::TypeId::of::<T14>() == tid {
            Some(&self.slots.14)
        } else if std::any::TypeId::of::<T15>() == tid {
            Some(&self.slots.15)
        } else {
            self.tail.lookup_bean(tid)
        }
    }
}

impl<L: BeanLookup> BeanLookup for BeanState<L> {
    #[inline(always)]
    fn lookup_bean(&self, tid: std::any::TypeId) -> Option<&(dyn std::any::Any + Send + Sync)> {
        self.0.lookup_bean(tid)
    }
}


// ── Type-level list concatenation ────────────────────────────────────────

/// Concatenate two type-level lists.
///
/// `TNil ++ Other = Other`, `TCons<H, T> ++ Other = TCons<H, T ++ Other>`.
///
/// Used internally by `AppBuilder` to accumulate bean dependency requirements
/// from multiple bean registrations.
pub trait TAppend<Other> {
    /// The resulting concatenated list.
    type Output;
}

impl<Other> TAppend<Other> for TNil {
    type Output = Other;
}

impl<H, T, Other> TAppend<Other> for TCons<H, T>
where
    T: TAppend<Other>,
{
    type Output = TCons<H, T::Output>;
}

// ── Compile-time requirement verification ────────────────────────────────

/// Compile-time verification that every type in `Self` (the requirements list)
/// is present in the provision list `P`.
///
/// This trait is checked on [`AppBuilder::build_state()`] to ensure that all
/// bean dependencies are satisfied by the current provisions. If a bean
/// declares a dependency that was never `.provide()`-d or registered via
/// `.register()`, the compiler will emit an error at the call site.
///
/// `Indices` is an opaque witness tuple inferred by the compiler.
#[diagnostic::on_unimplemented(
    message = "one or more bean dependencies are missing from the AppBuilder",
    note = "a registered bean has a dependency that was not provided — add `.provide(value)` or `.register::<Type>()` for the missing type"
)]
pub trait AllSatisfied<P, Indices> {}

// Base case: an empty requirements list is always satisfied.
impl<P> AllSatisfied<P, ()> for TNil {}

// Recursive case: the head must be in P, and the tail must also be satisfied.
impl<H, T, P, IH, IT> AllSatisfied<P, (IH, IT)> for TCons<H, T>
where
    P: Contains<H, IH>,
    T: AllSatisfied<P, IT>,
{
}

/// Pushes a plugin's requirement group (`Self`) onto the builder's
/// requirement list `R`.
///
/// An empty group leaves `R` untouched, so installing a plugin that requires
/// nothing (and provides nothing) keeps the builder's type — which is what lets
/// `.when(cond, |b| b.plugin(Health))` type-check. A non-empty group becomes
/// one cons cell, whatever its length.
pub trait PushRequired<R> {
    /// `R` with this group pushed.
    type Output;
}

impl<R> PushRequired<R> for TNil {
    type Output = R;
}

impl<H, T, R> PushRequired<R> for TCons<H, T> {
    type Output = TCons<TCons<H, T>, R>;
}

/// Compile-time verification that every **requirement group** in `Self` is
/// satisfied by the provision index `P`.
///
/// The builder's requirement list is a list of groups — one type list per
/// registration (a bean's `Deps`, a plugin's `Required`, a module's
/// `Imports`). Each group is checked on its own with [`AllSatisfied`], so the
/// trait-solver depth grows with the number of registrations plus the widest
/// group, never with the total number of dependency edges.
///
/// `Indices` is an opaque witness tuple inferred by the compiler.
#[diagnostic::on_unimplemented(
    message = "one or more bean dependencies are missing from the AppBuilder",
    note = "a registered bean has a dependency that was not provided — add `.provide(value)` or `.register::<Type>()` for the missing type"
)]
pub trait AllGroupsSatisfied<P, Indices> {}

macro_rules! short_all_groups {
    ($(($G:ident, $I:ident)),+) => {
        impl<$($G, $I,)+ P> AllGroupsSatisfied<P, ($($I,)+)> for tlist_ty!($($G),+ => TNil)
        where
            $($G: AllSatisfied<P, $I>,)+
        {}
    };
}

impl<P> AllGroupsSatisfied<P, ()> for TNil {}

short_all_groups!((G0, I0));
short_all_groups!((G0, I0), (G1, I1));
short_all_groups!((G0, I0), (G1, I1), (G2, I2));
short_all_groups!((G0, I0), (G1, I1), (G2, I2), (G3, I3));
short_all_groups!((G0, I0), (G1, I1), (G2, I2), (G3, I3), (G4, I4));
short_all_groups!((G0, I0), (G1, I1), (G2, I2), (G3, I3), (G4, I4), (G5, I5));
short_all_groups!((G0, I0), (G1, I1), (G2, I2), (G3, I3), (G4, I4), (G5, I5), (G6, I6));
short_all_groups!((G0, I0), (G1, I1), (G2, I2), (G3, I3), (G4, I4), (G5, I5), (G6, I6), (G7, I7));
short_all_groups!((G0, I0), (G1, I1), (G2, I2), (G3, I3), (G4, I4), (G5, I5), (G6, I6), (G7, I7), (G8, I8));
short_all_groups!((G0, I0), (G1, I1), (G2, I2), (G3, I3), (G4, I4), (G5, I5), (G6, I6), (G7, I7), (G8, I8), (G9, I9));
short_all_groups!((G0, I0), (G1, I1), (G2, I2), (G3, I3), (G4, I4), (G5, I5), (G6, I6), (G7, I7), (G8, I8), (G9, I9), (G10, I10));
short_all_groups!((G0, I0), (G1, I1), (G2, I2), (G3, I3), (G4, I4), (G5, I5), (G6, I6), (G7, I7), (G8, I8), (G9, I9), (G10, I10), (G11, I11));
short_all_groups!((G0, I0), (G1, I1), (G2, I2), (G3, I3), (G4, I4), (G5, I5), (G6, I6), (G7, I7), (G8, I8), (G9, I9), (G10, I10), (G11, I11), (G12, I12));
short_all_groups!((G0, I0), (G1, I1), (G2, I2), (G3, I3), (G4, I4), (G5, I5), (G6, I6), (G7, I7), (G8, I8), (G9, I9), (G10, I10), (G11, I11), (G12, I12), (G13, I13));
short_all_groups!((G0, I0), (G1, I1), (G2, I2), (G3, I3), (G4, I4), (G5, I5), (G6, I6), (G7, I7), (G8, I8), (G9, I9), (G10, I10), (G11, I11), (G12, I12), (G13, I13), (G14, I14));

impl<
        G0, G1, G2, G3, G4, G5, G6, G7, G8, G9, G10, G11, G12, G13, G14, G15,
        I0, I1, I2, I3, I4, I5, I6, I7, I8, I9, I10, I11, I12, I13, I14, I15,
        Tail, P, IT,
    > AllGroupsSatisfied<P, ((I0, I1, I2, I3, I4, I5, I6, I7, I8, I9, I10, I11, I12, I13, I14, I15), IT)>
    for tlist_ty!(G0, G1, G2, G3, G4, G5, G6, G7, G8, G9, G10, G11, G12, G13, G14, G15 => Tail)
where
    G0: AllSatisfied<P, I0>,
    G1: AllSatisfied<P, I1>,
    G2: AllSatisfied<P, I2>,
    G3: AllSatisfied<P, I3>,
    G4: AllSatisfied<P, I4>,
    G5: AllSatisfied<P, I5>,
    G6: AllSatisfied<P, I6>,
    G7: AllSatisfied<P, I7>,
    G8: AllSatisfied<P, I8>,
    G9: AllSatisfied<P, I9>,
    G10: AllSatisfied<P, I10>,
    G11: AllSatisfied<P, I11>,
    G12: AllSatisfied<P, I12>,
    G13: AllSatisfied<P, I13>,
    G14: AllSatisfied<P, I14>,
    G15: AllSatisfied<P, I15>,
    Tail: AllGroupsSatisfied<P, IT>,
{
}

// ── Plugin dependency resolution ─────────────────────────────────────────

/// Maps a concrete tuple type to a type-level list and resolves values from
/// the materialized bean graph.
///
/// This trait bridges compile-time plugin dependency declarations (`type Deps`)
/// with the type-level provision tracking (`TCons`/`TNil`) and runtime value
/// resolution from [`BeanContext`](crate::beans::BeanContext).
///
/// # Arity Implementations
///
/// Implementations are provided for tuples of arity 0 through 8:
///
/// | Tuple | Type-level list |
/// |---|---|
/// | `()` | `TNil` |
/// | `(A,)` | `TCons<A, TNil>` |
/// | `(A, B)` | `TCons<A, TCons<B, TNil>>` |
/// | ... | ... |
///
/// # Example
///
/// ```ignore
/// impl Plugin for MyPlugin {
///     type Provided = (MyThing,);
///     type Deps = (DbPool, CancelToken);
///     type Config = ();
///     type Controllers = ();
///
///     async fn build(
///         self,
///         (pool, token): (DbPool, CancelToken),
///         _config: Option<()>,
///         _ctx: &mut PluginBuildContext,
///     ) -> Result<(MyThing,), PluginBuildError> {
///         Ok((MyThing::new(pool, token),))
///     }
/// }
/// ```
// ── Plugin provision mapping ─────────────────────────────────────────────

/// Maps a concrete tuple of provided bean types to a type-level list and
/// exposes its elements for per-type projection into the bean graph.
///
/// This is the mirror image of [`PluginDeps`]: where `PluginDeps` *reads*
/// dependency values out of the graph, `PluginProvisions` describes the beans
/// a [`Plugin`](crate::Plugin) produces. The plugin's
/// [`build`](crate::Plugin::build) runs as one graph node yielding the
/// whole tuple; each element is then projected out as its own bean via
/// [`element_ids`](Self::element_ids) + [`clone_element`](Self::clone_element).
/// It also bridges the plugin's [`Provided`](crate::Plugin::Provided)
/// tuple to the type-level provision list (`TCons`/`TNil`) tracked on the
/// builder.
///
/// # Arity Implementations
///
/// Implementations are provided for tuples of arity 0 through 8:
///
/// | Tuple | Type-level list |
/// |---|---|
/// | `()` | `TNil` |
/// | `(A,)` | `TCons<A, TNil>` |
/// | `(A, B)` | `TCons<A, TCons<B, TNil>>` |
/// | ... | ... |
///
/// A plugin that provides a **single** bean writes `type Provided = (MyThing,)`
/// and returns `(handle,)`. A plugin that provides **nothing** (only deferred
/// actions) writes `type Provided = ()`.
///
/// There is deliberately **no** scalar (non-tuple) impl — it would collide with
/// the tuple blanket impls. Single-provision plugins use the one-tuple `(T,)`.
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a valid plugin `Provided` type",
    label = "the `Provided` type must be a tuple of provided beans",
    note = "write `type Provided = (MyBean,)` for a single bean, `(A, B)` for several, or `()` for none — a bare `type Provided = MyBean` is not supported"
)]
pub trait PluginProvisions: Clone + Send + Sync + 'static {
    /// The type-level list representation of these provided beans.
    type AsList;

    /// The runtime `(TypeId, type name)` pairs of the tuple's elements, in
    /// tuple order.
    ///
    /// Each pair becomes one **projection node** in the bean graph: a bean
    /// registered under the element's `TypeId` whose factory clones the
    /// element out of the plugin's build output. Also used by the blanket
    /// [`PluginInstall`](crate::plugin::PluginInstall) impl to detect
    /// when every provided type is pinned by a test override (the whole
    /// plugin build is then skipped).
    fn element_ids() -> Vec<(std::any::TypeId, &'static str)>;

    /// Clone the element at `idx` (tuple order, matching
    /// [`element_ids`](Self::element_ids)) into a type-erased box holding the
    /// element's concrete type.
    ///
    /// # Panics
    ///
    /// Panics if `idx` is out of range — callers iterate `element_ids()`, so
    /// this never happens.
    fn clone_element(&self, idx: usize) -> Box<dyn std::any::Any + Send + Sync>;
}

// Arity 0 — a plugin that provides no beans (only effects).
impl PluginProvisions for () {
    type AsList = TNil;

    fn element_ids() -> Vec<(std::any::TypeId, &'static str)> {
        Vec::new()
    }

    fn clone_element(&self, idx: usize) -> Box<dyn std::any::Any + Send + Sync> {
        panic!("PluginProvisions::clone_element({idx}) on an empty `Provided` tuple")
    }
}

macro_rules! impl_plugin_provisions {
    ($(($T:ident, $idx:tt)),+) => {
        impl<$($T),+> PluginProvisions for ($($T,)+)
        where
            $($T: Clone + Send + Sync + 'static),+
        {
            type AsList = impl_plugin_provisions!(@list $($T),+);

            fn element_ids() -> Vec<(std::any::TypeId, &'static str)> {
                vec![$(
                    (std::any::TypeId::of::<$T>(), std::any::type_name::<$T>()),
                )+]
            }

            fn clone_element(&self, idx: usize) -> Box<dyn std::any::Any + Send + Sync> {
                match idx {
                    $( $idx => Box::new(self.$idx.clone()), )+
                    _ => panic!(
                        "PluginProvisions::clone_element({idx}) out of range for `{}`",
                        std::any::type_name::<Self>()
                    ),
                }
            }
        }
    };
    (@list $head:ident) => { TCons<$head, TNil> };
    (@list $head:ident, $($rest:ident),+) => { TCons<$head, impl_plugin_provisions!(@list $($rest),+)> };
}

impl_plugin_provisions!((A, 0));
impl_plugin_provisions!((A, 0), (B, 1));
impl_plugin_provisions!((A, 0), (B, 1), (C, 2));
impl_plugin_provisions!((A, 0), (B, 1), (C, 2), (D, 3));
impl_plugin_provisions!((A, 0), (B, 1), (C, 2), (D, 3), (E, 4));
impl_plugin_provisions!((A, 0), (B, 1), (C, 2), (D, 3), (E, 4), (F, 5));
impl_plugin_provisions!((A, 0), (B, 1), (C, 2), (D, 3), (E, 4), (F, 5), (G, 6));
impl_plugin_provisions!(
    (A, 0),
    (B, 1),
    (C, 2),
    (D, 3),
    (E, 4),
    (F, 5),
    (G, 6),
    (H, 7)
);
