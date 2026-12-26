//! Tests for the value-level HList state machinery: `HasBean` indexed access,
//! the witness-free `BeanAccess::get` façade, `BuildHList` materialization from
//! a resolved `BeanContext`, `Contains`/`AllSatisfied` over `HCons`, and the
//! `BeanState` wrapper that holds the whole list behind one `Arc`.

use r2e_core::type_list::{
    AllSatisfied, BeanAccess, BeanLookup, BeanState, HCons, HNil, HasBean, TCons, TNil,
};
use r2e_core::BuildHList;
use r2e_core::BeanRegistry;

#[derive(Clone, Debug, PartialEq)]
struct Alpha(u32);

#[derive(Clone, Debug, PartialEq)]
struct Beta(String);

#[derive(Clone, Debug, PartialEq)]
struct Gamma(bool);

fn sample_state() -> HCons<Alpha, HCons<Beta, HCons<Gamma, HNil>>> {
    HCons {
        head: Alpha(1),
        tail: HCons {
            head: Beta("two".into()),
            tail: HCons {
                head: Gamma(true),
                tail: HNil,
            },
        },
    }
}

#[test]
fn has_bean_resolves_every_slot() {
    let state = sample_state();
    let a: Alpha = state.get();
    let b: Beta = state.get();
    let c: Gamma = state.get();
    assert_eq!(a, Alpha(1));
    assert_eq!(b, Beta("two".into()));
    assert_eq!(c, Gamma(true));
}

#[test]
fn bean_access_turbofish_names_only_the_bean_type() {
    let state = sample_state();
    // No witness parameter at the call site.
    assert_eq!(state.get::<Beta>(), Beta("two".into()));
}

#[test]
fn has_bean_works_through_a_generic_fn_with_witness_param() {
    fn pull<S, I>(state: &S) -> Gamma
    where
        S: HasBean<Gamma, I>,
    {
        state.get_bean()
    }
    assert_eq!(pull(&sample_state()), Gamma(true));
}

#[test]
fn hlist_state_is_clone() {
    let state = sample_state();
    let cloned = state.clone();
    assert_eq!(cloned.get::<Alpha>(), state.get::<Alpha>());
}

#[tokio::test]
async fn build_hlist_materializes_from_context_in_list_order() {
    let mut reg = BeanRegistry::new();
    reg.provide(Alpha(7));
    reg.provide(Beta("hello".into()));
    reg.provide(Gamma(false));
    let ctx = reg.resolve().await.unwrap();

    // Shape mirrors a provision list built by three `.provide()` calls
    // (newest first): TCons<Gamma, TCons<Beta, TCons<Alpha, TNil>>>.
    type P = TCons<Gamma, TCons<Beta, TCons<Alpha, TNil>>>;
    let state: <P as BuildHList>::Output = <P as BuildHList>::build_hlist(&ctx);

    assert_eq!(state.get::<Alpha>(), Alpha(7));
    assert_eq!(state.get::<Beta>(), Beta("hello".into()));
    assert_eq!(state.get::<Gamma>(), Gamma(false));
    // Order is preserved: head is the newest provision.
    assert_eq!(state.head, Gamma(false));
}

#[tokio::test]
async fn build_hlist_empty_list() {
    let reg = BeanRegistry::new();
    let ctx = reg.resolve().await.unwrap();
    let HNil = <TNil as BuildHList>::build_hlist(&ctx);
}

#[test]
fn all_satisfied_holds_against_value_hlist_state_type() {
    // Requirement lists (TCons chains) can be checked against the materialized
    // state type with the same machinery used against the provision list.
    fn assert_satisfied<Reqs, S, W>()
    where
        Reqs: AllSatisfied<S, W>,
    {
    }
    type State = HCons<Alpha, HCons<Beta, HCons<Gamma, HNil>>>;
    assert_satisfied::<TCons<Gamma, TCons<Alpha, TNil>>, State, _>();
    assert_satisfied::<TNil, State, _>();
}

// ── `BeanState`: the HList behind one Arc (task #992) ───────────────────────

/// A bean that records every `Clone` of itself, so a test can see refcount
/// traffic an allocation counter would miss (task #992).
/// `N` only makes the types distinct: an HList slot is addressed by type.
#[derive(Debug)]
struct Counted<const N: usize>(std::sync::Arc<std::sync::atomic::AtomicUsize>);

impl<const N: usize> Clone for Counted<N> {
    fn clone(&self) -> Self {
        self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Counted(std::sync::Arc::clone(&self.0))
    }
}

#[test]
fn bean_state_delegates_has_bean_to_the_inner_list() {
    let state = BeanState::new(sample_state());

    // Same witness-free façade, same fixed-offset access — through the Arc.
    assert_eq!(state.get::<Alpha>(), Alpha(1));
    assert_eq!(state.get::<Beta>(), Beta("two".into()));
    assert_eq!(state.get::<Gamma>(), Gamma(true));
}

#[test]
fn bean_state_delegates_has_bean_through_a_generic_witness_fn() {
    fn pull<S, I>(state: &S) -> Gamma
    where
        S: HasBean<Gamma, I>,
    {
        state.get_bean()
    }
    // The index witness still resolves: the wrapper forwards `HasBean<T, Idx>`
    // with `Idx` unchanged, so generated extractors keep their witnesses.
    assert_eq!(pull(&BeanState::new(sample_state())), Gamma(true));
}

#[test]
fn bean_state_clone_does_not_clone_any_bean() {
    // This is the whole point of the wrapper: the HTTP backend clones the
    // router state on every request, and that must not touch the beans.
    let counter = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let state = BeanState::new(HCons {
        head: Counted::<0>(std::sync::Arc::clone(&counter)),
        tail: HCons {
            head: Counted::<1>(std::sync::Arc::clone(&counter)),
            tail: HNil,
        },
    });
    counter.store(0, std::sync::atomic::Ordering::Relaxed);

    for _ in 0..100 {
        let _clone = state.clone();
    }

    assert_eq!(
        counter.load(std::sync::atomic::Ordering::Relaxed),
        0,
        "cloning the router state must be one Arc bump, not one clone per bean"
    );

    // Reading a bean out still clones that one bean, as it always did.
    let _: Counted<1> = state.get();
    assert_eq!(counter.load(std::sync::atomic::Ordering::Relaxed), 1);
}

#[test]
fn bean_state_derefs_to_the_inner_list() {
    let state = BeanState::new(sample_state());
    assert_eq!(state.list().head, Alpha(1));
    assert_eq!(state.head, Alpha(1)); // via Deref
}

#[test]
fn bean_state_delegates_bean_lookup() {
    let state = BeanState::new(sample_state());
    assert_eq!(state.bean::<Beta>(), Some(Beta("two".into())));
    assert_eq!(state.bean_ref::<Gamma>(), Some(&Gamma(true)));
    // Absent types still report `None` rather than failing to compile.
    assert_eq!(state.bean::<u8>(), None);
}

#[test]
fn all_satisfied_holds_against_the_wrapped_state_type() {
    // Controller `Deps`, gRPC/MCP service registration and module checks are
    // all `AllSatisfied<StateType, _>` bounds against the wrapped state.
    fn assert_satisfied<Reqs, S, W>()
    where
        Reqs: AllSatisfied<S, W>,
    {
    }
    type State = BeanState<HCons<Alpha, HCons<Beta, HCons<Gamma, HNil>>>>;
    assert_satisfied::<TCons<Gamma, TCons<Alpha, TNil>>, State, _>();
    assert_satisfied::<TNil, State, _>();
}

#[test]
fn indexed_state_preserves_the_exact_hlist_witness_for_every_position() {
    use r2e_core::type_list::Contains;

    // The dependency proof and the field access must infer the SAME
    // Here/There witness, including after skipping a whole block.
    fn check<S, T, I>()
    where
        S: Contains<T, I> + HasBean<T, I>,
    {
    }

    type Sixteen<T> = HCons<
        u8,
        HCons<
            u16,
            HCons<
                u32,
                HCons<
                    u64,
                    HCons<
                        u128,
                        HCons<
                            usize,
                            HCons<
                                i8,
                                HCons<
                                    i16,
                                    HCons<
                                        i32,
                                        HCons<
                                            i64,
                                            HCons<
                                                i128,
                                                HCons<
                                                    isize,
                                                    HCons<
                                                        f32,
                                                        HCons<
                                                            f64,
                                                            HCons<bool, HCons<char, T>>,
                                                        >,
                                                    >,
                                                >,
                                            >,
                                        >,
                                    >,
                                >,
                            >,
                        >,
                    >,
                >,
            >,
        >,
    >;
    type State = BeanState<Sixteen<HCons<Alpha, HNil>>>;
    check::<State, u8, _>();
    check::<State, u16, _>();
    check::<State, u32, _>();
    check::<State, u64, _>();
    check::<State, u128, _>();
    check::<State, usize, _>();
    check::<State, i8, _>();
    check::<State, i16, _>();
    check::<State, i32, _>();
    check::<State, i64, _>();
    check::<State, i128, _>();
    check::<State, isize, _>();
    check::<State, f32, _>();
    check::<State, f64, _>();
    check::<State, bool, _>();
    check::<State, char, _>();
    check::<State, Alpha, _>();
}

#[test]
fn custom_state_can_use_its_own_membership_proof() {
    use r2e_core::type_list::{Contains, ProvisionIndex};

    struct Custom;
    struct Position;
    impl Contains<Alpha, Position> for Custom {}
    impl ProvisionIndex for Custom {
        type Index = Self;
    }

    fn check<L, I>()
    where
        BeanState<L>: Contains<Alpha, I>,
    {
    }
    check::<Custom, Position>();
}

#[tokio::test]
async fn build_bean_state_wraps_the_materialized_list() {
    let mut reg = BeanRegistry::new();
    reg.provide(Alpha(7));
    reg.provide(Beta("hello".into()));
    reg.provide(Gamma(false));
    let ctx = reg.resolve().await.unwrap();

    type P = TCons<Gamma, TCons<Beta, TCons<Alpha, TNil>>>;
    let state: BeanState<<P as BuildHList>::Output> = <P as BuildHList>::build_bean_state(&ctx);

    assert_eq!(state.get::<Alpha>(), Alpha(7));
    assert_eq!(state.head, Gamma(false));
}

#[test]
fn arc_state_delegates_bean_lookup() {
    // gRPC interceptors get `Arc<state>`: the same lookups must see through it.
    let state = std::sync::Arc::new(BeanState::new(sample_state()));
    assert_eq!(state.bean::<Beta>(), Some(Beta("two".into())));
    assert!(state.lookup_bean(std::any::TypeId::of::<Alpha>()).is_some());
    assert_eq!(state.bean::<u8>(), None);
}

#[test]
fn hblock_preserves_unified_witness_for_contains_and_has_bean() {
    use r2e_core::type_list::{Contains, HBlock};

    fn check<S, T, I>()
    where
        S: Contains<T, I> + HasBean<T, I>,
    {
    }

    type Block = HBlock<
        (
            u8, u16, u32, u64, u128, usize, i8, i16, i32, i64, i128, isize, f32, f64, bool, char,
        ),
        HCons<Alpha, HNil>,
    >;
    type State = BeanState<Block>;

    check::<State, u8, _>();
    check::<State, i32, _>();
    check::<State, char, _>();
    check::<State, Alpha, _>();

    let state = BeanState::new(HBlock {
        slots: (
            1u8, 2u16, 3u32, 4u64, 5u128, 6usize, -1i8, -2i16, -3i32, -4i64, -5i128, -6isize,
            1.5f32, 2.5f64, true, 'z',
        ),
        tail: HCons {
            head: Alpha(99),
            tail: HNil,
        },
    });
    assert_eq!(state.get::<u8>(), 1);
    assert_eq!(state.get::<i32>(), -3);
    assert_eq!(state.get::<char>(), 'z');
    assert_eq!(state.get::<Alpha>(), Alpha(99));
    assert_eq!(state.bean::<f64>(), Some(2.5f64));
    assert_eq!(state.bean::<Alpha>(), Some(Alpha(99)));
    assert_eq!(state.bean::<Beta>(), None);
}
