//! Compile-time membership checks for the provision list and materialized state.
//!
//! # Layout
//!
//! - **Provision list (`TCons`/`TNil`)**: indexed in two tiers — 16-slot
//!   [`Block`]s grouped into 8-block [`SuperBlock`]s (128 beans per superblock).
//!   Slot lookup runs on tuples alone ([`HasSlot`] / [`HasSuperSlot`]) so rustc
//!   never carries the remaining index tail across candidate checks.
//! - **Materialized state (`HCons`/`HNil`)**: indexed in 16-slot [`StateBlock`]s
//!   that preserve the public [`Here`]/[`There`] witnesses shared with
//!   [`HasBean`](super::HasBean).

use super::{Contains, HBlock, HCons, HNil, Here, TCons, TNil, There};
use std::marker::PhantomData;

/// Groups the provision list and the materialized HList into wide/hierarchical
/// blocks for dependency checks. The index exists only at the type level.
/// A custom list with its own [`Contains`] impls can use `type Index = Self`.
pub trait ProvisionIndex {
    /// Type against which the builder checks each registered dependency.
    type Index;
}

// ── Leaf 16-slot block & 128-slot superblock (provision list) ────────────

// These types occur only in inferred proofs. A block can match any of its
// 16 slots directly, or continue the search in the next block.
pub struct Block<Slots, Tail>(PhantomData<fn() -> (Slots, Tail)>);
pub struct Slot<const N: usize>;
pub struct Next<I>(PhantomData<fn() -> I>);

/// Second-tier superblock grouping eight 16-slot tuples (128 provisions).
pub struct SuperBlock<Blocks, Tail>(PhantomData<fn() -> (Blocks, Tail)>);
pub struct SuperSlot<const B: usize, const S: usize>;
pub struct NextSuper<I>(PhantomData<fn() -> I>);

#[diagnostic::do_not_recommend]
impl<Slots, Tail, Bean, I> Contains<Bean, Next<I>> for Block<Slots, Tail> where
    Tail: Contains<Bean, I>
{
}

// Resolve the 16 candidates on the tuple alone. Matching each slot on
// Block directly makes rustc carry the entire remaining index 16 times.
trait HasSlot<Bean, const N: usize> {}

#[diagnostic::do_not_recommend]
impl<Slots, Tail, Bean, const N: usize> Contains<Bean, Slot<N>> for Block<Slots, Tail> where
    Slots: HasSlot<Bean, N>
{
}

// Resolve the 8 sub-blocks of a SuperBlock on the 8-tuple of 16-tuples alone,
// never carrying the SuperBlock's tail across the 128 slot checks.
trait HasSuperSlot<Bean, const B: usize, const S: usize> {}

#[diagnostic::do_not_recommend]
impl<Blocks, Tail, Bean, const B: usize, const S: usize> Contains<Bean, SuperSlot<B, S>>
    for SuperBlock<Blocks, Tail>
where
    Blocks: HasSuperSlot<Bean, B, S>,
{
}

#[diagnostic::do_not_recommend]
impl<Blocks, Tail, Bean, I> Contains<Bean, NextSuper<I>> for SuperBlock<Blocks, Tail> where
    Tail: Contains<Bean, I>
{
}

macro_rules! super_slots {
    ($(($blk:ident, $bidx:literal)),+) => {
        $(
            #[diagnostic::do_not_recommend]
            impl<B0, B1, B2, B3, B4, B5, B6, B7, Bean, const S: usize>
                HasSuperSlot<Bean, $bidx, S> for (B0, B1, B2, B3, B4, B5, B6, B7)
            where
                $blk: HasSlot<Bean, S>,
            {}
        )+
    };
}

super_slots!(
    (B0, 0),
    (B1, 1),
    (B2, 2),
    (B3, 3),
    (B4, 4),
    (B5, 5),
    (B6, 6),
    (B7, 7)
);

// ── Materialized state 16-slot block (preserves Here/There witnesses) ────

// A separate block preserves the public Here/There witnesses of the
// materialized state. Sharing Block would give each bean two valid witnesses.
pub struct StateBlock<Slots, Tail>(PhantomData<fn() -> (Slots, Tail)>);

// Each slot adds one There to the witness. After 16 steps we check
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

macro_rules! block_slots {
    ($(($bean:ident, $index:literal)),+) => {
        $(impl<T0, T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11, T12, T13, T14, T15>
            HasSlot<$bean, $index>
            for (T0, T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11, T12, T13, T14, T15) {})+
        state_slots!(Here, I, I; $($index),+);
    };
}

block_slots!(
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

// ── List indexing macros ─────────────────────────────────────────────────

macro_rules! list {
    ($cons:ident; $head:ident => $tail:ty) => { $cons<$head, $tail> };
    ($cons:ident; $head:ident, $($rest:ident),+ => $tail:ty) => {
        $cons<$head, list!($cons; $($rest),+ => $tail)>
    };
}

// ── Pass 1: chunk TCons into 16-slot Blocks with a uniform ShortTail<T> ──

#[doc(hidden)]
pub struct ShortTail<T>(PhantomData<fn() -> T>);

#[doc(hidden)]
pub trait ChunkList {
    type Chunked;
}

impl ChunkList for TNil {
    type Chunked = ShortTail<TNil>;
}

macro_rules! short_chunk {
    ($($slot:ident),+) => {
        impl<$($slot),+> ChunkList for list!(TCons; $($slot),+ => TNil) {
            type Chunked = ShortTail<Self>;
        }
    };
}

short_chunk!(T0);
short_chunk!(T0, T1);
short_chunk!(T0, T1, T2);
short_chunk!(T0, T1, T2, T3);
short_chunk!(T0, T1, T2, T3, T4);
short_chunk!(T0, T1, T2, T3, T4, T5);
short_chunk!(T0, T1, T2, T3, T4, T5, T6);
short_chunk!(T0, T1, T2, T3, T4, T5, T6, T7);
short_chunk!(T0, T1, T2, T3, T4, T5, T6, T7, T8);
short_chunk!(T0, T1, T2, T3, T4, T5, T6, T7, T8, T9);
short_chunk!(T0, T1, T2, T3, T4, T5, T6, T7, T8, T9, T10);
short_chunk!(T0, T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11);
short_chunk!(T0, T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11, T12);
short_chunk!(T0, T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11, T12, T13);
short_chunk!(T0, T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11, T12, T13, T14);

impl<T0, T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11, T12, T13, T14, T15, Tail: ChunkList>
    ChunkList
    for list!(TCons; T0, T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11, T12, T13, T14, T15 => Tail)
{
    type Chunked = Block<
        (T0, T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11, T12, T13, T14, T15),
        Tail::Chunked,
    >;
}

// ── Pass 2: group 8 Blocks into 128-slot SuperBlocks ─────────────────────

#[doc(hidden)]
pub trait SuperList {
    type Grouped;
}

impl<T> SuperList for ShortTail<T> {
    type Grouped = T;
}

macro_rules! block_chain {
    ($head:ident => $tail:ty) => { Block<$head, $tail> };
    ($head:ident, $($rest:ident),+ => $tail:ty) => {
        Block<$head, block_chain!($($rest),+ => $tail)>
    };
}

macro_rules! short_super {
    ($($blk:ident),+) => {
        impl<$($blk,)+ T> SuperList for block_chain!($($blk),+ => ShortTail<T>) {
            type Grouped = block_chain!($($blk),+ => T);
        }
    };
}

short_super!(B0);
short_super!(B0, B1);
short_super!(B0, B1, B2);
short_super!(B0, B1, B2, B3);
short_super!(B0, B1, B2, B3, B4);
short_super!(B0, B1, B2, B3, B4, B5);
short_super!(B0, B1, B2, B3, B4, B5, B6);

impl<B0, B1, B2, B3, B4, B5, B6, B7, Tail: SuperList> SuperList
    for block_chain!(B0, B1, B2, B3, B4, B5, B6, B7 => Tail)
{
    type Grouped = SuperBlock<(B0, B1, B2, B3, B4, B5, B6, B7), Tail::Grouped>;
}

// ── ProvisionIndex for TCons (two-tier 16×8) ─────────────────────────────

impl ProvisionIndex for TNil {
    type Index = TNil;
}

macro_rules! short_provision_list {
    ($cons:ident, $nil:ident; $($slot:ident),+) => {
        impl<$($slot),+> ProvisionIndex for list!($cons; $($slot),+ => $nil) {
            type Index = Self;
        }
    };
}

short_provision_list!(TCons, TNil; T0);
short_provision_list!(TCons, TNil; T0, T1);
short_provision_list!(TCons, TNil; T0, T1, T2);
short_provision_list!(TCons, TNil; T0, T1, T2, T3);
short_provision_list!(TCons, TNil; T0, T1, T2, T3, T4);
short_provision_list!(TCons, TNil; T0, T1, T2, T3, T4, T5);
short_provision_list!(TCons, TNil; T0, T1, T2, T3, T4, T5, T6);
short_provision_list!(TCons, TNil; T0, T1, T2, T3, T4, T5, T6, T7);
short_provision_list!(TCons, TNil; T0, T1, T2, T3, T4, T5, T6, T7, T8);
short_provision_list!(TCons, TNil; T0, T1, T2, T3, T4, T5, T6, T7, T8, T9);
short_provision_list!(TCons, TNil; T0, T1, T2, T3, T4, T5, T6, T7, T8, T9, T10);
short_provision_list!(TCons, TNil; T0, T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11);
short_provision_list!(TCons, TNil; T0, T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11, T12);
short_provision_list!(TCons, TNil; T0, T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11, T12, T13);
short_provision_list!(TCons, TNil; T0, T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11, T12, T13, T14);

impl<T0, T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11, T12, T13, T14, T15, Tail> ProvisionIndex
    for list!(TCons; T0, T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11, T12, T13, T14, T15 => Tail)
where
    Tail: ChunkList,
    Block<
        (T0, T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11, T12, T13, T14, T15),
        Tail::Chunked,
    >: SuperList,
{
    type Index = <Block<
        (T0, T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11, T12, T13, T14, T15),
        Tail::Chunked,
    > as SuperList>::Grouped;
}

// ── ProvisionIndex for HCons (16-slot StateBlock) ────────────────────────

impl ProvisionIndex for HNil {
    type Index = HNil;
}

short_provision_list!(HCons, HNil; T0);
short_provision_list!(HCons, HNil; T0, T1);
short_provision_list!(HCons, HNil; T0, T1, T2);
short_provision_list!(HCons, HNil; T0, T1, T2, T3);
short_provision_list!(HCons, HNil; T0, T1, T2, T3, T4);
short_provision_list!(HCons, HNil; T0, T1, T2, T3, T4, T5);
short_provision_list!(HCons, HNil; T0, T1, T2, T3, T4, T5, T6);
short_provision_list!(HCons, HNil; T0, T1, T2, T3, T4, T5, T6, T7);
short_provision_list!(HCons, HNil; T0, T1, T2, T3, T4, T5, T6, T7, T8);
short_provision_list!(HCons, HNil; T0, T1, T2, T3, T4, T5, T6, T7, T8, T9);
short_provision_list!(HCons, HNil; T0, T1, T2, T3, T4, T5, T6, T7, T8, T9, T10);
short_provision_list!(HCons, HNil; T0, T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11);
short_provision_list!(HCons, HNil; T0, T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11, T12);
short_provision_list!(HCons, HNil; T0, T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11, T12, T13);
short_provision_list!(HCons, HNil; T0, T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11, T12, T13, T14);

impl<T0, T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11, T12, T13, T14, T15, Tail: ProvisionIndex>
    ProvisionIndex
    for list!(HCons; T0, T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11, T12, T13, T14, T15 => Tail)
{
    type Index = StateBlock<
        (T0, T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11, T12, T13, T14, T15),
        Tail::Index,
    >;
}

// ── Chunked value-level state (`HBlock`) ─────────────────────────────────
//
// `HBlock` is already chunked into 16-slot tuples, so `Contains` resolves
// directly on `HBlock` with the same `Slot<N>` / `Next<I>` witnesses that
// `HasBean` uses on `HBlock`. `ProvisionIndex` preserves the `HBlock` spine
// and indexes any tail (e.g. a trailing `HCons` chain).

#[diagnostic::do_not_recommend]
impl<Slots, Tail, Bean, const N: usize> Contains<Bean, Slot<N>> for HBlock<Slots, Tail>
where
    Slots: HasSlot<Bean, N>,
{
}

#[diagnostic::do_not_recommend]
impl<Slots, Tail, Bean, I> Contains<Bean, Next<I>> for HBlock<Slots, Tail>
where
    Tail: Contains<Bean, I>,
{
}

impl<Slots, Tail: ProvisionIndex> ProvisionIndex for HBlock<Slots, Tail> {
    type Index = HBlock<Slots, Tail::Index>;
}
