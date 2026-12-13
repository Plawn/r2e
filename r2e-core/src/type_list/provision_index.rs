//! Compile-time membership checks for the provision list and materialized state.

use super::{Contains, HCons, HNil, Here, TCons, TNil, There};
use std::marker::PhantomData;

/// Groups the provision list and the materialized HList into eight-slot
/// blocks for dependency checks. The index exists only at the type level.
/// A custom list with its own [`Contains`] impls can use `type Index = Self`.
pub trait ProvisionIndex {
    /// Type against which the builder checks each registered dependency.
    type Index;
}

// These types occur only in inferred proofs. A block can match any of its
// eight slots directly, or continue the search in the next block.
pub struct Block<Slots, Tail>(PhantomData<fn() -> (Slots, Tail)>);
pub struct Slot<const N: usize>;
pub struct Next<I>(PhantomData<fn() -> I>);

#[diagnostic::do_not_recommend]
impl<Slots, Tail, Bean, I> Contains<Bean, Next<I>> for Block<Slots, Tail> where
    Tail: Contains<Bean, I>
{
}

// Resolve the eight candidates on the tuple alone. Matching each slot on
// Block directly makes rustc carry the entire remaining index eight times.
trait HasSlot<Bean, const N: usize> {}

#[diagnostic::do_not_recommend]
impl<Slots, Tail, Bean, const N: usize> Contains<Bean, Slot<N>> for Block<Slots, Tail> where
    Slots: HasSlot<Bean, N>
{
}

macro_rules! block_slots {
    ($(($bean:ident, $index:literal)),+) => {
        $(impl<A, B, C, D, E, F, G, H> HasSlot<$bean, $index>
            for (A, B, C, D, E, F, G, H) {})+
        state_slots!(Here, I, I; $($index),+);
    };
}

// A separate block preserves the public Here/There witnesses of the
// materialized state. Sharing Block would give each bean two valid witnesses.
pub struct StateBlock<Slots, Tail>(PhantomData<fn() -> (Slots, Tail)>);

// Each slot adds one There to the witness. After eight steps we check
// the rest of the index in a single trait obligation.
macro_rules! state_slots {
    ($witness:ty, $skip:ty, $i:ident; $n:literal $(, $rest:literal)*) => {
        #[diagnostic::do_not_recommend]
        impl<Slots, Tail, Bean> Contains<Bean, $witness> for StateBlock<Slots, Tail>
        where
            Slots: HasSlot<Bean, $n>,
        {}

        state_slots!(There<$witness>, There<$skip>, $i; $($rest),*);
    };
    ($_witness:ty, $skip:ty, $i:ident;) => {
        #[diagnostic::do_not_recommend]
        impl<Slots, Tail, Bean, $i> Contains<Bean, $skip> for StateBlock<Slots, Tail>
        where
            Tail: Contains<Bean, $i>,
        {}
    };
}

block_slots!(
    (A, 0),
    (B, 1),
    (C, 2),
    (D, 3),
    (E, 4),
    (F, 5),
    (G, 6),
    (H, 7)
);

macro_rules! list {
    ($cons:ident; $head:ident => $tail:ty) => { $cons<$head, $tail> };
    ($cons:ident; $head:ident, $($rest:ident),+ => $tail:ty) => {
        $cons<$head, list!($cons; $($rest),+ => $tail)>
    };
}

// Zero to seven remaining slots already implement Contains. Matching
// exact lengths keeps these impls disjoint from the recursive case.
macro_rules! short_list {
    ($cons:ident, $nil:ident; $($slot:ident),+) => {
        impl<$($slot),+> ProvisionIndex for list!($cons; $($slot),+ => $nil) {
            type Index = Self;
        }
    };
}

macro_rules! index_list {
    ($cons:ident, $nil:ident, $block:ident) => {
        impl ProvisionIndex for $nil {
            type Index = Self;
        }

        short_list!($cons, $nil; A);
        short_list!($cons, $nil; A, B);
        short_list!($cons, $nil; A, B, C);
        short_list!($cons, $nil; A, B, C, D);
        short_list!($cons, $nil; A, B, C, D, E);
        short_list!($cons, $nil; A, B, C, D, E, F);
        short_list!($cons, $nil; A, B, C, D, E, F, G);

        impl<A, B, C, D, E, F, G, H, Tail: ProvisionIndex> ProvisionIndex
            for list!($cons; A, B, C, D, E, F, G, H => Tail)
        {
            type Index = $block<(A, B, C, D, E, F, G, H), Tail::Index>;
        }
    };
}

index_list!(TCons, TNil, Block);
index_list!(HCons, HNil, StateBlock);
