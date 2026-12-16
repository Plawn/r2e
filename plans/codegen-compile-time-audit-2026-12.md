# Downstream compile times, 2026-12-13

The first change landed in [provision_index.rs](../r2e-core/src/type_list/provision_index.rs).
It keeps the eight-slot index from #167 and moves slot selection onto
the tuple alone. The [DI reference](../docs/claude/di-compile-time.md)
records the measurements on the integrated code. Sections 1–3 describe
the original experiments in temporary copies of `7c1abd35`.

## Combined results, 2026-12-14

These are median downstream `cargo check` times using the method below.
The baseline `c3926c95` already includes the bean graph optimization.
P1 shares HTTP metadata helpers. P2 also indexes controller dependencies.

| Consumer | Baseline | P1 | P1 + P2 | Total reduction |
|---|---:|---:|---:|---:|
| 100 controllers × 1 GET | 1.426 s | 1.050 s | 1.014 s | 29% |
| 1 controller × 100 GETs | 0.824 s | 0.628 s | 0.619 s | 25% |
| 20 controllers × 5 GETs with path and JSON | 1.054 s | 0.883 s | 0.858 s | 19% |
| 250 provisions, 50 controllers, no injection | 1.148 s | 0.964 s | 0.975 s | 15% |
| Same, one shared bean | 1.165 s | 0.974 s | 0.967 s | 17% |
| Same, 50 distinct beans | 1.559 s | 1.350 s | 1.078 s | 31% |

P2 saves another 20% over P1 when controllers inject every fifth bean.
With no injection or one shared bean the difference is within run-to-run
variation. The combined figures come from recompiling each scenario.

On the workspace example, three runs of `cargo check --locked -p example-app --lib`
per variant gave medians of **1.190 s → 1.088 s → 1.201 s** (baseline,
P1 + P2, baseline restored). This is about 9% faster with warm dependencies.

## What was measured

- Apple Silicon, `nightly-2026-08-27` (`bff8e12ff`), dev profile, offline,
  `CARGO_INCREMENTAL=0`, no rustc wrapper. Each temporary 2024-edition
  library used the default features of the local `r2e` facade and started
  with the workspace lockfile.
- Unless specified, figures are median wall times over three forced
  recompilations of the consumer with dependencies warm. Only a source
  comment changed between runs. `cargo build` produced a library. Final
  binary linking, release builds and incremental editing are outside the
  measurement. The last few hundredths of a second are weak evidence.
- The initial cold `cargo check --timings` took 14.55 s. The `aws-lc-sys`
  build script ran for 9.23 s, overlapping the 3.32 s `r2e-macros` build.
  The gains below apply to downstream recompilation. Cold build times
  include substantial parallel work in dependencies.

## 1. Reduce the cost of proving bean membership

Use the graph from [bench-di-check.py](../scripts/bench-di-check.py).
Each bean takes up to the specified number of previous beans. The 250 × 10
and 500 × 5 cases have nearly the same number of edges, 2,445 and 2,485.

| Consumer | Current check | Tuple lookup, same eight slots | Reduction |
|---|---:|---:|---:|
| 100 × 10 | 0.539 s | 0.527 s | 2% |
| 250 × 10 | 1.693 s | 1.499 s | 11% |
| 500 × 5 | 5.366 s | 3.953 s | 26% |

At 250 × 10, definitions alone took 0.515 s. Adding all registrations
raised that to 0.898 s. At 500 × 5 the chain without `build_state()`
took 1.563 s. The final call added 3.80 s. A separate rustc run with
`-Ztime-passes` measured 0.121 s in macro expansion and 4.605 s in
`type_check_crate` for the full 500 × 5 case. Tuple lookup brought the
latter down to 3.098 s. These compiler phases are taken from individual
runs and are separate from Cargo wall times.

To isolate the trait bounds, pass the registered builder to a generic
function taking `AppBuilder<NoState, P, R, Mods>` with an empty body.
At 500 × 5, rustc took 1.34 s with just `P: ProvisionIndex`, 1.40 s with
just `P: BuildHList`, and 4.07 s with `P: ProvisionIndex` plus
`R: AllGroupsSatisfied<P::Index, W>`. This points to membership checking
as the first target. The timings are independent experiments.

### Implemented change

Previously each of the eight slot implementations matched a whole
`Block<(A, …, H), Tail>`. Now rustc chooses between a local match and
`Next<I>` on the block, and resolves the local match on the fixed-size
tuple. The eight candidates no longer carry the rest of the graph. The
prototype kept `Slot<N>`, `Next<I>`, the short tail, the public bounds,
the HList and runtime code unchanged.

```diff
+trait HasSlot<Bean, const N: usize> {}
+
+#[diagnostic::do_not_recommend]
+impl<Slots, Tail, Bean, const N: usize> Contains<Bean, Slot<N>> for Block<Slots, Tail>
+where
+    Slots: HasSlot<Bean, N>,
+{
+}
+
 macro_rules! block_slots {
     ($(($bean:ident, $index:literal)),+) => {
-        $(#[diagnostic::do_not_recommend]
-        impl<A, B, C, D, E, F, G, H, Tail> Contains<$bean, Slot<$index>>
-            for Block<(A, B, C, D, E, F, G, H), Tail> {})+
+        $(impl<A, B, C, D, E, F, G, H> HasSlot<$bean, $index>
+            for (A, B, C, D, E, F, G, H) {})+
     };
 }
```

### Block width and compatibility

The [previous width experiment](../docs/claude/di-compile-time.md) used
the original lookup. After factoring out `HasSlot`, widening the tuple
to 16 brought 250 × 10 to **1.445 s** and 500 × 5 to **3.426 s** (36%
below baseline). A single 32-slot run at 500 × 5 took 3.369 s. There is
little evidence for going beyond 16. In a separate back-to-back profile
at 500 × 5, RSS after MIR borrow checking was 1,618 MB on the original,
1,655 MB at eight slots and 1,616 MB at sixteen slots. These samples
do not establish a memory saving.

Start with eight slots to keep the existing index shape. A separate
width change would alter `ProvisionIndex::Index` and inferred witness
types. Check compatibility for generic consumers first. The updated
[`indexed_graph_checks_every_slot_including_forward_dependencies`](../r2e-core/tests/builder/hlist.rs)
test now crosses two eight-slot blocks. Before widening, extend it to
cover all sixteen slots and grow [the compile-fail case](../r2e-compile-tests/cases/beans/fail/indexed_graph_missing_bean.rs)
so its missing-dependency check still traverses a full block.

In isolated consumer checks, the baseline and both variants accepted a
provided dependency and a 35-bean graph with reversed first and last
registrations. All rejected missing dependencies and ambiguous lookups
with duplicate providers in the same or different blocks. The eight-slot
prototype passed all 13 tests selected by `--test builder hlist::`.
Some error codes changed (E0282 vs E0283 on a duplicate). The integrated
change passed all 238 builder and DI tests. All 255 compile-fail cases
passed on the pinned compiler without the optional `rust-src` component.

### Reproduction

Run each command from the pinned checkout before and after the change.

```sh
python3 scripts/bench-di-check.py 100 250 --deps 10
python3 scripts/bench-di-check.py 500 --deps 5
cargo test -p r2e-core --test builder --test di
cargo test -p r2e-compile-tests --test compile_tests -- compile_fail
```

## 2. Share the HTTP metadata implementation

[controller_impl.rs](../r2e-macros/src/codegen/controller_impl.rs) used to emit
`__r2e_route_params` once per controller, local probe types and trait
implementations for individual signatures, and a loop to collect and
deduplicate rejection kinds per route. This work appears even in a
consumer with the facade's default features. Other users of `MetaRegistry`
can read it independently of the OpenAPI plugin.

The prototype moved the path helper, the response, body, validation and
parameter probe definitions, and the rejection collection loop to
[di/meta.rs](../r2e-core/src/di/meta.rs). Probe calls remained at the
concrete type sites for method resolution. It kept the HTTP handlers
and the registration chain unchanged.

| Consumer | Check before → after | Dev build before → after |
|---|---:|---:|
| 100 controllers × 1 GET | 1.398 → 1.067 s | 2.641 → 2.139 s |
| 1 controller × 100 GETs | 0.808 → 0.673 s | 1.542 → 1.361 s |
| 20 controllers × 5 GETs with path and JSON | 1.042 → 0.900 s | 1.891 → 1.705 s |

Each controller has a unique prefix, no fields and unique route paths.
Plain methods are async and return `&'static str`. The last case adds
`/{id}`, takes `Path(id): Path<u64>` and returns `Json(id)`. A public
async boot function builds the state and registers every controller.
Moving the path helper alone took the 100-controller check to 1.172 s
and the single-controller check to 0.810 s.

For a workspace cross-check, `cargo check --locked -p example-app --lib`
with the app's own feature set took **1.203 s → 1.118 s → 1.196 s**
(baseline, shared metadata, baseline restored). The observed improvement
was about 7%. The example combines other work with HTTP code generation.

**P1 implementation.** [Shared helpers](../r2e-core/src/di/meta/codegen.rs)
handle HTTP, SSE and WebSocket metadata. Generated code still resolves
probes at each concrete type and computes the prefixed path once. The
new calls change the macro/core contract. Coordinate the breaking macro
release and direct consumer pins per the repository policy.

## 3. Index controller dependency checks separately

[RegisterController](../r2e-core/src/builder/registration.rs) checks
`C::Deps: AllSatisfied<T, DepIdx>`. In [type_list.rs](../r2e-core/src/type_list.rs)
`BeanState<L>` originally forwarded `Contains` to the ordinary recursive HList.
The benchmark provides 250 different unit structs and registers 50
controllers with a single GET each. The experiment indexed the HList
in blocks of eight for `BeanState` membership only.

| Injection per controller | Current check | Indexed check |
|---|---:|---:|
| None | 1.145 s | 1.136 s |
| Same first-provided type | 1.150 s | 1.135 s |
| Distinct types, every fifth provision | 1.527 s | 1.219 s |

**P2 implementation.** `StateBlock` preserves explicit `Here` / `There`
witnesses while checking eight slots per step. `HasBean`, `state.get()`,
extractor witnesses and runtime layout are unchanged. Generic helpers
that relied on forwarding from `L: Contains<T, I>` and custom lists need
the [updated bounds](../docs/migration/di-provision-index.md#controller-and-service-dependencies).

## Lower priority

Returning the invocation future directly from
[`registration_closure`](../r2e-macros/src/codegen/handlers.rs) when it
captures no decorator references and has no extra arguments took the
single-controller check from 0.830 to 0.787 s and build from 1.576 to
1.493 s in a separate series. The observed benefit was small and the
decorated path still needs its owning future. The three experiments
above were independent. Their gains cannot be added.
