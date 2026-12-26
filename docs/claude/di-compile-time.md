# Reducing DI graph check time

Keep the existing `.register::<T>() … .build_state().await` chain. The cost
target is downstream `cargo check` with dependencies already compiled.

## Method

1. **Push each registration's requirements as one group.** In
   `builder/mod.rs`, `Registered` computes `TCons<Deps, R>`: `R` is a list of
   requirement groups (a bean's `Deps`, a plugin's `Required`, a module's
   `Imports`), never a flat list of beans. A registration costs one cons cell
   whatever its number of dependencies, and no `TAppend` projection. A plugin
   pushes its group through `PushRequired`, which leaves `R` untouched when
   the group is empty — `.when(cond, |b| b.plugin(Health))` needs the builder
   type to stay the same. Keep registering the runtime factory in the original
   call order.
2. **Index the final provisions in two tiers at the type level.** In
   `type_list/provision_index.rs`, `ProvisionIndex` maps 16 adjacent
   `TCons` cells to one 16-slot `Block` (with 0–15 trailing cells kept as
   their original list) and groups eight `Block`s into a 128-slot
   `SuperBlock`. Slot lookup (`HasSlot` on the 16-tuple, `HasSuperSlot` on the
   8-tuple of 16-tuples) runs on tuples alone so rustc never carries the
   remaining index tail across candidate checks. Each occurrence still has its
   own witness, including duplicates.
3. **Check the completed graph.** Both `build_state` and `try_build_state`
   require `R: AllGroupsSatisfied<P::Index, W>`, which checks each group with
   `AllSatisfied` (unrolled in 16-group strides). This permits forward
   references. Materialize the original `P` with `BuildHList` (also unrolled
   in 16-cell strides, without requiring `HCons: Clone` since `BeanState<L>`
   wraps `Arc<L>`). Runtime sort, overrides, hooks, and controller access
   continue to use the existing paths.
4. **Check controller and service dependencies on the materialized state.**
   `BeanState<L>` uses `L::Index` for `Contains`. For each 16-cell run of
   `HCons`, a `StateBlock` reuses the 16-tuple's `HasSlot` checks. It consumes
   16 `There` steps in one obligation when searching the next block.
   The witnesses remain the same `Here` and `There<I>` used by `HasBean`.
   Runtime access still reads the original HList (with `BeanLookup` unrolled
   in 16-cell strides). See the
   [generic bounds and custom list migration](../migration/di-provision-index.md#controller-and-service-dependencies).

## Reproduce and verify

Run `python3 scripts/bench-di-check.py` on the pinned toolchain. It generates
graphs of 100 and 250 beans where each bean depends on the 1, 5 or 10 beans
registered before it (`--deps`), warms dependencies, disables incremental
compilation, and times three checks per case. To compare a base checkout with
the same workload, run the same script with `--repo /path/to/base`. This
measures the whole consumer crate, including the bean macros. The reported
43 s came from a separate application.

Medians on Apple Silicon with nightly-2026-08-27 (`a8efab7a` is the flat list
before this work; "index only" is the eight-slot index with a flat `R`):

| beans × deps | edges | `a8efab7a` | index only | index + groups |
|---|---|---|---|---|
| 100 × 1 | 99 | 1.38 s | 0.43 s | 0.42 s |
| 100 × 5 | 485 | 16.49 s | 0.56 s | 0.48 s |
| 100 × 10 | 945 | rustc SIGBUS | 0.90 s | 0.55 s |
| 100 × 15 | 1 380 | rustc SIGBUS | 1.32 s | 0.63 s |
| 250 × 1 | 249 | 15.79 s | 1.30 s | 1.22 s |
| 250 × 10 | 2 445 | rustc SIGBUS | rustc SIGBUS | 1.90 s |
| 300 × 5 | 1 485 | rustc SIGBUS | 2.95 s | 2.36 s |
| 500 × 10 | 4 945 | rustc SIGBUS | rustc SIGBUS | 7.54 s |

A crate that only defines 100 beans (no builder chain) checks in about 0.3 s,
so at that size the graph check is within 0.3 s of the floor.

The follow-up moved slot selection from `Contains` to `HasSlot`.
Both runs used eight-slot blocks on Apple Silicon with the same nightly.
Each time is the median of three checks with dependencies already built.

| beans × deps | `7c1abd35` | With `HasSlot` |
|---|---:|---:|
| 100 × 10 | 0.55 s | 0.53 s |
| 250 × 10 | 1.69 s | 1.52 s |
| 500 × 5 | 5.39 s | 3.93 s |

## CT-5: Two-tier 16×8 `ProvisionIndex` + 16-stride unrolling (2026-12-26)

Medians of two checks on Linux (`scripts/bench-di-check.py --runs 2`,
dependencies already compiled):

| beans × deps | edges | 8-slot flat | 2-tier 16×8 + 16-stride | Delta |
|---|---:|---:|---:|---:|
| 100 × 5 | 485 | 0.60 s | **0.53 s** | -12% |
| 100 × 10 | 945 | 0.71 s | **0.64 s** | -10% |
| 250 × 5 | 1 235 | 1.90 s | **1.34 s** | -29% |
| 250 × 10 | 2 445 | 2.39 s | **1.79 s** | -25% |
| 500 × 5 | 2 485 | 6.84 s | **3.73 s** | **-45%** |
| 500 × 10 | 4 945 | 8.63 s | **5.18 s** | **-40%** |

## What is left

- The cost of checking **distinct required types** still grows superlinearly.
- With 16-stride unrolling of `BuildHList`, `AllGroupsSatisfied`, and
  `BeanLookup` (and dropping the redundant `Clone` bound on
  `BuildHList::Output`), trait recursion depth is now $N/16$ (and $N/128$ for
  `SuperBlock` lookup). Auto-trait checking (`Send`/`Sync`) on the nested
  `HCons` state still walks one cell per bean, so apps with >~125 beans still
  need `#![recursion_limit = "256"]` (or `"512"` above ~250 beans).

Run `cargo test -p r2e-core --test builder --test di` and
`cargo test -p r2e-compile-tests --test compile_tests -- compile_fail`.
Check an early and a late provider, every slot in a full block, the short
tail, a genuinely missing bean, and ordinary state access after construction.
Generic downstream helpers are covered by the
[migration guide](../migration/di-provision-index.md).
