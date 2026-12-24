# Dev-reload × config semantics

**Status:** **CLOSED — Phases 1, 2 and 3+4 all shipped** (2026-07-29).
B1, B2, B3 and B5 are fixed, B6 is requalified, and **B4 is half-fixed**
(2026-08-13: failed watches are now supervised and restarted; the dev-cycle
re-spawn is deliberately deferred with a written design — see "B4 — watch
supervision" below). Sections Q1–Q7 keep the
original Phase-0 analysis with the shipped behavior called out inline, so the
reasoning that motivated each fix stays readable.

This document answers Q1–Q7 of the Phase 0 brief: what *exactly* happens to
`R2eConfig`, `LiveConfigRegistry`, typed config beans, late overrides and
config providers when `build_state()` runs a second time inside the Subsecond
hot-patch loop. Every claim carries `file:line` evidence; the behaviors that
can be reproduced in-process are locked by tests in
`r2e-core/tests/dev_reload/config.rs` (the ones still named
`characterize_*` describe behavior that was *not* changed).

Companion docs: `docs/claude/configuration.md` (config surface),
`docs/claude/beans-di.md` (bean graph), `docs/features/19-sharded-serving.md`
and `docs/features/22-serve-lifecycle.md` (serve/lifecycle).

---

## The model: a config value is either copied or subscribed

Everything below follows from one rule. A config key reaches application code
through exactly one of two modes, and its freshness story is decided by which:

- **Copied** — `#[config("key")]`, `#[config_section(prefix = …)]`,
  `ConfigProperties`, `config.get::<T>(…)`. The value is read once at
  construction and stored by value. Freshness comes from **rebuilding** the
  holder, so these keys are **fingerprinted**: editing one changes the declaring
  bean's per-bean fingerprint and the dev-reload partial rebuild reconstructs it
  (and its dependents). A `#[config_section]` entry declares a dotted **prefix**
  rather than an exact key, and is fingerprinted over the whole subtree under it
  (Phase 3).
- **Subscribed** — `#[live_config("key")]` → `LiveConfig<T>`. The handle binds
  a registry slot at construction and reads through it. Freshness comes from
  **pushing** a new value into the slot, so these keys are deliberately **not
  fingerprinted**: a rebuild would produce an identical handle and change
  nothing. Pushes come from `override_config_value`, `ConfigProvider::watch`,
  and (under dev-reload) the per-cycle re-seed described in Q5.

`ConfigKeyKind::{Required, Optional, Section, Live}` in `config_keys()` is that
rule made machine-readable: `is_required()` drives startup presence validation,
`is_fingerprinted()` (false only for `Live`) drives rebuild invalidation, and
`is_prefix()` (true only for `Section`) switches the hash from
`config_fingerprint(&[key])` to `prefix_fingerprint(prefix)`.
`Optional` is copied-and-absent-is-fine, which is why `required == false`
could not be used as the live discriminator; `Section` is
copied-and-self-validating, for the same reason (`from_config` is its
validator — the field set lives in the typed struct, not in the attribute).

---

## 0. The three cycle shapes

`AppBuilder::try_build_state` (`r2e-core/src/builder/nostate.rs:819-908`) has
three outcomes when `dev::hot_reload_loop_active()`:

| Shape | When | What is reused |
|---|---|---|
| **Cold** | first cycle, or after `invalidate_state_cache()` | nothing |
| **Full-reuse** | graph fingerprint unchanged **and** `!requires_resolution_on_cache_hit()` **and** `Cached<P>` downcasts (`nostate.rs:832-849`) | the whole `(state, ctx)` tuple from the last caching cycle |
| **Partial rebuild** | otherwise (`nostate.rs:855-900`) | beans whose per-bean fingerprint is unchanged; **all provided values except the config-derived ones** |

Because the graph fingerprint is seeded with the **entire** config
(`compute_fingerprint` in `r2e-core/src/beans/reuse.rs`), *any* config edit — declared by a bean or not — forces
the partial-rebuild shape. Full-reuse therefore only ever happens with a
byte-identical config. This single fact answers most of Q2.

"Config-derived" is the Phase-1 generalization of the old `R2eConfig`-only
exemption: `BeanRegistry` tracks a `config_derived: HashSet<TypeId>` seeded
with `R2eConfig` and `LiveConfigRegistry`, and `load_config` re-provides
everything it derives from the config inside `registry.config_derived_scope(…)`
so typed `ConfigProperties` beans join the set automatically. Members are never
pinned — `load_config` recomputes them from the fresh config on every cycle, so
re-providing them is both safe and cheap.

---

## Q1 — `provided_reuse_clones` semantics

**Which provided beans get pinned?** All of them except the **config-derived**
ones, and except any TypeId in `forced_rebuild`.

```rust
// r2e-core/src/beans/resolve.rs (Phase 1)
for (tid, value) in self.provided.iter_mut() {
    if self.config_derived.contains(tid) || forced_rebuild.contains(tid) { continue; }
    if let Some(clone_fn) = self.provided_reuse_clones.get(tid) {
        if let Some(old) = clone_fn(&plan.old_ctx) { *value = old; pinned_provided.insert(*tid); }
    }
}
```

Phase 0 read `if *tid == TypeId::of::<R2eConfig>()` here — a hard-coded single
type. Phase 1 replaced it with membership in `self.config_derived`, populated
declaratively by `config_derived_scope` rather than by a type list, so any
future value `load_config` computes from the config is exempt for free.

`forced_rebuild` (`beans/resolve.rs`) is seeded from `deco_fills` targets, from
the volatile set, and from **one hard-coded provided value** —
`rt::ShutdownToken` — then grown along `self.beans`/`self.lazy_beans` dependency
edges. Everything the propagation loop adds is a registered bean TypeId; the
shutdown token is the single provided TypeId ever in the set, and it is there on
purpose (see below). For every other provided value the exemption clause is
dead, and the only escape is being config-derived.

**Why the shutdown token is never pinned.** `rt::ShutdownToken` is provided by
`AppBuilder::new()` as a child of that builder's shutdown root (W17/F4). Every
hot patch builds a fresh builder, hence a fresh root — and the cycle being
replaced has already had its own root cancelled by the dropped `run()` future's
guard. Pinning the value would therefore hand cycle N a token that reads
`is_cancelled() == true` from its first request on: every `#[sse]` stream would
close immediately and every task selecting on it would exit at once. Seeding the
TypeId into `forced_rebuild` does both halves of the fix in one line — it skips
the pinning loop, and the propagation below rebuilds every bean that captured a
clone of the dead token. The token is deliberately **not** in `config_derived`:
it has nothing to do with the config, and that set is scoped by
`config_derived_scope` around `load_config`.

A clone fn is registered by `provide()`/`pin_provide()`
(`r2e-core/src/beans/registry_provide.rs`), so every `.provide()`d value, the `R2eConfig`, the
`LiveConfigRegistry` and every typed `ConfigProperties` struct participate.

**Which instance ends up in the rebuilt context when `load_config` re-provides
a new `R2eConfig` and a `LiveConfigRegistry`?**

- `R2eConfig` → the **new** one (config-derived; the per-patch YAML re-read is
  deliberate).
- `LiveConfigRegistry` → **the same one as last cycle**, but for a different
  reason than in Phase 0. It is no longer pinned by `resolve_reusing`; it is
  config-derived and therefore skipped by the loop. Instead `load_config`
  itself hands back the *carried* instance (Q5) and re-seeds it. Identity is
  now stable **by construction**, not by accident of pinning.
- Typed `ConfigProperties` beans → the **new** ones, rebuilt from the fresh
  config by `load_config` (this is B2's fix).

**Does the answer differ between full-reuse and partial rebuild?** No — the
observable outcome is identical. Full reuse requires a live shutdown root.
It returns the cached `(state, ctx, root)` and reattaches that root to the
builder. A stopped root forces partial resolution even on a fingerprint hit,
so the shutdown token and its dependents refresh. The state holds the registry from
the cycle that produced that cache — which is the same carried instance
`load_config` just re-seeded. The two paths differ only in *how* the instance
is retained, never in *which* instance wins.

Locked by
`live_config_registry_keeps_one_identity_and_reseeds_across_cycles`.

---

## Q2 — config freshness after a partial rebuild

**Do rebuilt beans read the new config?** Yes. `resolve_reusing` pins provided
values *before* constructing anything, and `R2eConfig` is the fresh instance,
so every rebuilt factory's `ctx.get::<R2eConfig>()` and every `#[config]`
field resolution sees the edit. Already covered by
`dev_reload/cycles.rs` (`state2.get::<ConfDep>().val == "b"`).

**Do controllers?** Yes, on both paths.

- Controller cores are **not** cached: `register_controllers` runs on every
  cycle in both branches (`nostate.rs:843` and `nostate.rs:902`), and
  `ContextConstruct::from_context` re-reads `#[config]` fields from the
  `R2eConfig` in the context each time.
- On the **partial-rebuild** path that context holds the fresh config.
- On the **full-reuse** path the context is cycle-1's, so the config object is
  cycle-1's — but that path is only reachable when the whole-config
  fingerprint is unchanged, i.e. the content is identical. No staleness.

**Is there any path where a controller or bean reads stale config?** Phase 0
found three. Two are fixed; one is intended behavior and stays.

1. ~~**Typed config beans.**~~ **FIXED (B2).** `impl LoadableConfig for
   T: ConfigProperties` still constructs the struct inside `load_config` and
   hands it over with `registry.provide(typed)`, but that now happens inside
   `registry.config_derived_scope(…)`, so the struct's TypeId joins
   `config_derived` and the pinning loop skips it. Every cycle re-provides a
   struct built from the fresh config. A bean injecting the entire typed
   settings object also inherits the whole config fingerprint because the
   provided object declares no individual keys. This reaches transitive
   consumers and can rebuild them on unrelated edits. Key-scoped fields and
   live handles keep their own rules.
   Locked by `typed_config_bean_tracks_edits_across_cycles` and
   `config_edits_reach_transitive_consumers_of_typed_settings`.
2. ~~**Every `#[live_config]` value.**~~ **FIXED (B1).** The registry now has
   one stable identity per process (Q5) and `load_config` re-seeds it on every
   cycle: it swaps the boot snapshot and pushes changed boot values into
   already-materialized slots. A YAML edit to a live key reaches every handle
   without rebuilding anything.
   Locked by `live_key_edit_pushes_without_rebuilding_copied_key_edit_rebuilds`.
3. **Undeclared keys in hand-written beans.** A bean that reads
   `config.get("x")` without listing `"x"` in `config_keys()` keeps its
   per-bean fingerprint stable and is reused with the old value. This is
   documented, intended, and is precisely why the whole-config seed exists
   (it keeps the `R2eConfig` *instance* fresh even so). Not a new finding, and
   not a bug: declaring the key (or using `#[config]`/`#[live_config]`) is the
   fix.

Phase 0 also noted that a `#[live_config]` bean rebuilt on a live-key edge for
nothing (the key was in `config_keys()` and therefore fingerprinted). Phase 2
removed that: `Live` keys are excluded from the per-bean fingerprint, so a
live-key edit reuses every bean and freshness arrives purely by push.

---

## Q3 — what exactly is in the graph fingerprint

`BeanRegistry::compute_fingerprint` (`r2e-core/src/beans/reuse.rs`):

1. **Seed** = `R2eConfig::full_fingerprint()` of the config sitting in
   `self.provided` at fingerprint time.
   `full_fingerprint` (`config/mod.rs:450-460`) hashes **every key and value**
   of the resolved map, order-independent (keys sorted).
2. Then each bean's fingerprint, in topological order, is folded in
   in the same function. Per bean (`compute_reg_fingerprint`, same file):
   `build_version` (constructor token hash) + `is_lazy` +
   `config_fingerprint(declared keys)` + transitive dep fingerprints.
   Since Phase 2, "declared keys" means the **copied** ones only:
   `config_keys()` entries are filtered by `ConfigKeyKind::is_fingerprinted()`,
   which excludes `Live`. A bean whose only config keys are live has a
   fingerprint that never moves on a config edit (the filtered list is empty
   and `config_fingerprint` is skipped entirely, so it does not even fold in
   an empty-hash constant). Since Phase 3 the surviving entries are split by
   `is_prefix()`: exact keys go through `config_fingerprint(&keys)` as before,
   and each `Section` prefix folds in its own `R2eConfig::prefix_fingerprint`
   (prefix + every key under it + values, keys sorted, same hasher shape as
   `full_fingerprint`). Prefixes are sorted and deduped first, so the digest
   does not depend on field declaration order.

The config that gets fingerprinted is the **fully cooked** one, because
`load_config` provides it only after: preloaded/`override_config` or file +
profile overlay → all `ConfigProvider::load` calls → `${...}` placeholder
resolution → `apply_current_env_overlay()` → the `config_overrides` drain
(`nostate.rs:344-395`). So provider-loaded values, env overlay values and
pre-`load_config` overrides are all inside the seed. A **late**
`override_config_value` also lands there: it re-`provide()`s the patched
config (`nostate.rs:565-568`) before `try_build_state` fingerprints it.

Not fingerprinted: the profile *name* (only its effect on values), the
`pinned_keys` set, anything the `LiveConfigRegistry` receives at runtime (the
registry is a provided value, hashed by nothing), and — per bean — its `Live`
config keys.

Note the asymmetry, and that it is deliberate: a live-key edit **still**
changes the whole-config **seed**, so the graph fingerprint still moves and the
partial-rebuild shape still runs. Phase 2 only makes that pass reuse every
bean. Weakening the seed to exclude live keys would reintroduce the stale
`R2eConfig` instance the seed exists to prevent — do not go there.

---

## Q4 — watch-task lifecycle across a hot patch

Per patch, `launch!` re-runs `App::build` and `serve_auto`
(`r2e/src/lib.rs:171-205`), so:

- `load_config` re-runs → each provider's `load` re-runs → **the carried**
  `LiveConfigRegistry` (Phase 0: a new one) and a **new**
  `DeferredAction("ConfigProviderWatch")` capturing it (`nostate.rs:400-430`).
- `AppBuilder::from_pre` runs **all** deferred actions on **every** cycle
  (`builder/typed.rs:104`), so the new action does register a new `on_serve`
  hook against the new registry.
- But `PreparedApp::run_inner` computes
  `let skip_lifecycle = crate::runtime::dev::is_lifecycle_initialized();`
  (`builder/prepared.rs:219`) and only drains `self.serve_hooks` inside
  `if !skip_lifecycle` (`prepared.rs:240,268`), marking the flag at
  `prepared.rs:284`. From cycle 2 on, serve hooks never fire.

**Net:** exactly one watch task exists for the whole dev session — cycle 1's,
holding a `ConfigUpdateSink` over cycle 1's registry. **Still true after
Phase 1** (this is B4, out of scope), but now harmless by construction rather
than by luck: cycle 1's registry *is* the carried registry, so the one live
watcher writes to the instance every cycle reads.

**Where does a provider runtime update land after one cycle?** In the carried
registry — the only one there is. Provider pushes remain visible to beans and
controllers across patches, and the Phase-1 re-seed is careful not to trample
them: it only pushes keys whose **boot** value actually changed between
cycles, so a runtime push for an untouched key survives arbitrarily many
reload cycles. Locked by
`runtime_push_survives_an_unrelated_cycle_but_a_real_edit_wins`.

**"Orphan registry" bug — confirmed or refuted?** *Refuted for the provider
path* even in Phase 0. The remaining conclusion is (a) `watch` is **not**
restarted per cycle, so a provider whose `watch` future ends (or whose
subscription is tied to cycle-1 resources) is never revived — B4, still open.
Conclusion (b) from Phase 0 — the orphaned `BuilderConfig.live_config` on
cycles ≥ 2 losing a late `override_config_value` — is **fixed** (B3): with one
stable instance there is nothing to orphan.

Locked by
`characterize_provider_watch_runs_once_but_its_registry_is_the_live_one`
(asserts `load` count 2, `watch` count 1, and that the watch's value is still
readable through cycle 2's state).

---

## Q5 — `LiveConfigRegistry` identity across cycles

**Phase 0 (before):** one instance was constructed per cycle at
`nostate.rs:389` and all but the first were immediately garbage — the pinning
loop replaced the fresh one with cycle 1's. Identity was stable *by accident*,
and the survivor carried a boot snapshot frozen at cycle 1 (B1), while several
holders (`BuilderConfig.live_config`, the per-cycle deferred watch action)
pointed at the doomed instance (B3).

**Phase 1 (now):** `load_config` calls
`live_config_registry_for_cycle(&config, pinned_keys)`
(`r2e-core/src/builder/mod.rs`):

- **Under an active hot-reload loop** — get-or-create from the
  `live_config_registry` slot of `DevCycleState` in `crate::runtime::dev`
  (`static CYCLE_STATE: OnceLock<Mutex<DevCycleState>>`, alongside `state`,
  `ctx`, fingerprints, and `staged`). If one is carried, **re-seed** it
  and return it; otherwise build a fresh one, carry it, and return it.
  `invalidate_state_cache()` drops it, so the documented cold-rebuild escape
  hatch stays cold for live config too.
- **Otherwise** (production, tests without the gate) — build a fresh registry
  per `load_config` and carry nothing. Byte-identical to Phase 0 behavior.
  Locked by `without_the_hot_reload_gate_each_load_config_builds_its_own_registry`.

The re-seed (`LiveConfigRegistry::reseed`, `config/runtime.rs`, gated
`#[cfg(feature = "dev-reload")]`) is deliberately **diff-based**:

1. Swap the `BootSnapshot` (`{ config, at }` behind an `RwLock`), keeping the
   old one.
2. Replace the pinned set wholesale with the new cycle's (env-overlay keys +
   drained overrides) — replace, never accumulate, or a key overridden once
   would stay unwritable forever.
3. For each materialized key that stays unpinned, compare the two boot
   values. An unrelated edit preserves a provider update. A changed or
   removed boot value replaces the current slot.
4. For keys pinned in either cycle, compare the effective slot value with
   the new boot value. This accounts for a late override or a new pin that
   has the same value as the previous boot config.
5. Keep the prior boot snapshot, pins, provider diagnostic flag and slot
   values until the dev loop commits. A rollback restores them, including
   the seeds for slots first accessed in the rejected cycle. Restoration
   advances the version to invalidate typed caches. Newer runtime writes
   to unpinned keys survive. Live readers can see a staged value before a
   rollback, and subscribers can receive both updates.

Holders of a registry handle, after Phase 1 — all the same instance:

| Holder | Created | Points at |
|---|---|---|
| `bean_registry.provided[TypeId::of::<LiveConfigRegistry>()]` | `load_config`, inside `config_derived_scope` | **the carried instance** (never pinned — it is already the right one) |
| `BuilderConfig.live_config` | `load_config` | **the carried instance** → a late `override_config_value` reaches live readers (B3 fixed) |
| `DeferredAction`/`on_serve` closure → `ConfigUpdateSink` | `load_config` | the carried instance; only cycle 1's hook ever runs (B4) |
| `BeanContext` entry / HList state slot | `resolve`/`resolve_reusing` + `BuildHList` | **the carried instance** |
| `LiveConfig<T>` handles in beans/producers/controller cores | `field_resolver.rs` → `ctx.get::<LiveConfigRegistry>()` | **the carried instance** (a handle binds one slot of one registry permanently — which is exactly why identity must be stable) |
| Handles inside *reused* beans (e.g. a `DbPool` subscription) | cycle 1 | **the carried instance** |

Text diagram of a two-cycle session (partial rebuild):

```
CYCLE 1                                   CYCLE 2 (hot patch)
────────────────────────────────────      ──────────────────────────────────────
load_config                               load_config
  R2eConfig  C1 ──provide──┐                R2eConfig  C2 ──provide──┐
                           │                                         │
  dev carrier: (empty)     │                dev carrier: L ──────────┤
    └─ create L ───────────┤                  └─ reseed(C2, pinned2) │
    └─ carry L             │                     · swap boot C1→C2   │
                           │                     · repin             │
  BuilderConfig.live_config│                     · push slots whose  │
        └──────────────► L │                       boot value moved  │
  DeferredAction(watch)──► L│                                        │
                           │                BuilderConfig.live_config│
resolve()                  │                      └──────────────► L │
  ctx { C1, L, beans… }  ◄─┘                                         │
                                          resolve_reusing(plan)      │
state1 = HList { C1, L, … }                 pin: every provided that │
                                              is NOT config-derived  │
  watch task ──sink──► L  (alive)             ctx { C2, L, beans… } ◄┘
                                                        ▲
                                            state2 = HList { C2, L, … }
                                            controller cores rebuilt from ctx:
                                              #[config]      → C2  (fresh copy)
                                              #[live_config] → L   (same slots,
                                                                    freshly seeded)
```

So: **one registry per process-session, created once**, its boot snapshot
tracking the current cycle's config, and every holder — old or new — pointing
at it.

---

## Q6 — is `ContextConstruct::config_keys()` consumed at runtime?

**No** — still true after Phase 3, and now **by decision** rather than by
oversight: Phase 3 requalified it as introspection-only and its rustdoc says so
(B6, closed). Declared with a default impl in `r2e-core/src/controller.rs`,
emitted by `r2e-macros/src/codegen/controller_codegen.rs`, and read by exactly one place
in the workspace: the assertion in `r2e-core/tests/controller/live_config.rs`.
Phase 2 gave it the same `ConfigKeyKind` shape as `Bean::config_keys`
(consistency for whatever ends up consuming it) and dropped the false
"fingerprint" claim from its doc comment; Phase 3 replaced that with an explicit
statement of what it does *not* drive, and why. There is no call site in
`r2e-core/src/beans/`, `nostate.rs`, `dev.rs`, the OpenAPI crate, or the CLI. (The many
`config_keys()` hits in `beans/traits.rs` are `Bean::config_keys` /
`Producer::config_keys`, a different trait method, consumed by
`FingerprintReg`.)

**What would have to consume it?** Only a controller-aware fingerprint: today
`compute_fingerprint` walks `self.beans`/`self.lazy_beans` only, and
controller cores are not registrations, so their declared keys cannot reach a
fingerprint without also making cores participate in the graph.

**Is that even needed, given Q2?** No. Controller cores are rebuilt
unconditionally every cycle from the context, and the only context in which a
core can be built with a stale `R2eConfig` is the full-reuse path — which
requires an unchanged whole-config fingerprint. So there is nothing left to
invalidate. The method is pure introspection surface, and that is now its
documented contract — not a gap waiting to be closed.

---

## Q7 — the `crate::runtime::dev` carrier

Shape (`r2e-core/src/runtime/dev.rs`): process-global `static`s, each a
`OnceLock<Mutex<…>>` or an `AtomicBool`, all gated behind
`hot_reload_loop_active()` so ordinary processes never engage them:

| Static | Line | Type |
|---|---|---|
| `HOT_RELOAD_LOOP` | 47 | `AtomicBool` (opt-in, set by `launch!`) |
| `LISTENER_STORE` | 36 | `OnceLock<Mutex<HashMap<String, TcpListener>>>` |
| `QUIC_ENDPOINT_STORE` | 117 | keyed by address string |
| `STATE_CACHE` | 152 | `OnceLock<Mutex<Option<Box<dyn Any + Send + Sync>>>>` |
| `LIFECYCLE_INITIALIZED` | 155 | `AtomicBool` |
| `CTX_CACHE` | 188 | `OnceLock<Mutex<Option<Arc<BeanContext>>>>` |
| `GRAPH_FINGERPRINT` / `PER_BEAN_FINGERPRINTS` | 256 / 284 | single slot / map |
| `BOOT_TIME` | 295 | `OnceLock<u64>` |

`invalidate_state_cache()` (`dev.rs:228`) resets the cache group.

**Task #984 added `STAGED_CYCLE`** — `OnceLock<Mutex<Option<StagedCycle>>>` —
turning the cache write into a two-phase commit. `try_build_state()` no longer
writes `STATE_CACHE` / `CTX_CACHE` / `GRAPH_FINGERPRINT` /
`PER_BEAN_FINGERPRINTS` directly; it `stage_cycle(..)`s them, and `launch!`
either `commit_dev_cycle()`s (the whole `App::build` returned `Ok`) or
`rollback_dev_cycle()`s (it returned `Err` — the staged tuple is taken out of
the mutex and dropped outside the lock, so the beans of the failed cycle drop
immediately). A failed cycle therefore leaves the **previous** successful
cycle's caches in place: the next patch never reuses a half-assembled graph and
never inherits a `LIFECYCLE_INITIALIZED` it did not earn. `serve_auto` failing
*after* a successful build keeps the commit — that graph is valid, only serving
failed. `invalidate_state_cache()` rolls back any staged cycle first.
`has_staged_dev_cycle()` (`#[doc(hidden)]`) is the test probe.

**Phase 1 added `LIVE_CONFIG_REGISTRY`** to that list —
`OnceLock<Mutex<Option<LiveConfigRegistry>>>` with
`carried_live_config_registry()` / `carry_live_config_registry()` accessors
(both check `hot_reload_loop_active()` internally, so a non-dev process never
touches the mutex), cleared by `invalidate_state_cache()`. It also added
`unmark_hot_reload_loop()` — `#[doc(hidden)]`, dev-reload only, **tests only**
— which is what makes the production path (no gate ⇒ fresh registry per
`load_config`) assertable in-process; callers must hold the serial lock.

The constraints identified in Phase 0, all respected:

- **Single slot, not keyed.** Like `STATE_CACHE`/`CTX_CACHE`, it is one
  registry per *process*, not per app. Two apps built in one process share it.
  Acceptable only because the whole group is gated behind
  `hot_reload_loop_active()`, which `launch!` sets for exactly one app.
- **Parallel tests.** Anything added here must stay behind the same gate, or
  `cargo test` (which runs test fns on many threads in one process) would
  cross-contaminate. `tests/dev_reload/serial.rs` is the lock; **`HOT_RELOAD_LOOP`
  is process-global and one-way**, so once *any* test in the binary marks it,
  *every* other test there that calls `load_config()` starts reusing and
  re-seeding the carried registry. A lock alone was not enough (task #995): the
  flag stays armed after the marking test releases it, and the first app served
  afterwards sets `LIFECYCLE_INITIALIZED`, so every later `run()` in that
  process skips its consumers, serve hooks and startup hooks. The dev-reload
  tests therefore own a whole test binary — `r2e-core/tests/dev_reload/` — and
  the lock only has to serialize *them*; the `runtime` target's `load_config()`
  callers need nothing.
- **Reset story.** `invalidate_state_cache()` clears the registry, so the
  documented "escape hatch forces a cold rebuild" stays cold for live config.
- **`dev.rs` is not feature-gated as a module**, but every consumer is; the new
  accessors are `#[cfg(feature = "dev-reload")]` in line with `STATE_CACHE`'s
  neighbours.

---

## Q8 — `spawn_service` under `r2e dev`, and once-per-process startup

Added by W17/F3 (sprint 3). Consumer apps hand-roll a
`static BOOTED: AtomicBool` around recovery work and around every
`spawn_service` call, because the contract below was nowhere written down.
Here it is.

### What actually happens to a service on a hot patch

`AppBuilder::register_service` — the one funnel behind `spawn_service`,
`SpawnService`, `#[producer(start)]` and bean-declared services — does two
things (`builder/typed.rs`):

1. mints a `CancelToken` that is a **child of the app shutdown root**, and
2. registers the actual spawn as a builder `on_start` closure.

A hot patch drops the previous cycle's `run()` future. That drop fires
the start method's cancel-on-any-exit guard on the shutdown root, which
cancels every service's child token. So:

- **The old cycle's services stop.** Not because a shutdown hook ran — none
  does on that path — but because the token is a child of the root the drop
  guard cancels. This is deliberate and load-bearing; do not "simplify" the
  token to a fresh one.
- **They are not restarted.** The new cycle's `start_lifecycle` sees
  `LifecycleMode::Serving` + `is_lifecycle_initialized()` and takes
  `skip_lifecycle`, which skips the builder `on_start` closures — spawning
  included. From cycle 2 on, a `spawn_service` service exists only as a
  registration.
- **Nobody joins the stopped tasks.** The cancelled tasks of cycle N−1 are
  awaited by no one (they were tracked in the `ServiceHandles` the dropped
  future owned). They are best-effort detached; a service that ignores its
  token keeps running until the process exits.

Net effect for a dev session: **background services run cycle 1's code for the
whole session.** Editing a worker's body and saving does not restart it. That
is a known W15 gap, not a new one; the fix (re-spawning services per cycle) is
still deferred. Until then, restart the process when iterating on a service
body — a cold change (`Cargo.toml`, `build.rs`, `env.rs`) does it for you.

### `on_start_once` / `#[on_start(once)]`

Both forms are guarded by `ONCE_START_CONSUMED` in `crate::runtime::dev` — its
own process-global flag, read through `once_start_consumed()`:

```rust
hot_reload_loop_active() && ONCE_START_CONSUMED.load(Acquire)
```

- **Outside the hot-patch loop it is always `false`.** Production boots once,
  so `once` and plain `on_start` are the same thing there; and a test binary
  that boots a dozen applications runs every one of their once-hooks. "Once
  per process" is scoped to the loop, which is the only place a process boots
  the same application twice.
- The flag is set **after** the startup hook phase completed
  (`prepared.rs::start_lifecycle`, and `try_build_with_consumers` for the
  router-only entry point), so a cycle that aborted mid-startup consumed
  nothing and the next cycle retries.
- `invalidate_state_cache()` clears it, along with the rest of the cache
  group: "force a cold rebuild" means the once-hooks are due again.
- **A patch that changes the once-closure does not re-run it.** The guard is a
  flag, not a fingerprint of the code. Restart the process to iterate on a
  once-hook body.
- `once` composes with `order`: the hook keeps its place in the global
  ordering whether or not it ends up running (the guard is inside the hook
  body, not at push time).

**Why a separate flag rather than reading `LIFECYCLE_INITIALIZED`.** Today the
lifecycle skip *already* makes every builder `on_start` closure run at most
once per serving dev session, so on the serving path `on_start_once` is
currently indistinguishable from `on_start`. That is an artifact of a skip
that a future cycle-aware startup may narrow or drop (see the known gaps
above); "run this exactly once per process" is a contract the user wrote down.
Keeping the two flags separate means fixing the former cannot silently start
re-running the latter. The difference is already observable on the in-process
path (`start_in_process`, which never skips) — which is exactly how
`dev_reload/once_start.rs` tests it.

---

## Confirmed bugs and quirks

| # | Sev | Behavior (as characterized in Phase 0) | Status |
|---|---|---|---|
| **B1** | high | `#[live_config]` values are frozen at cycle-1 boot for the whole dev session: the registry (and its boot snapshot) is pinned, so YAML edits to live keys never reach a slot. | **FIXED (Phase 1)** — the registry is carried in `crate::runtime::dev` with one stable identity and `load_config` re-seeds it per cycle (swap boot snapshot, push changed values into materialized slots). Test `live_config_registry_keeps_one_identity_and_reseeds_across_cycles`. |
| **B2** | high | Typed `ConfigProperties` / `#[config(section)]` beans are pinned from cycle 1 — a section edit is invisible under `r2e dev` even though the raw `R2eConfig` refreshes. | **FIXED (Phase 1)** — the pinning exemption generalized from "is `R2eConfig`" to "is in `config_derived`", and `LoadableConfig` provides typed sections inside `config_derived_scope`. Test `typed_config_bean_tracks_edits_across_cycles`. |
| **B3** | medium | On cycles ≥ 2, a **late** `override_config_value` patches and pins the registry that is about to be discarded — silently lost for `#[live_config]` readers (it still reaches `R2eConfig`). | **FIXED (Phase 1)**, for free — `BuilderConfig.live_config` now references the stable instance, so there is no discarded registry to patch. Test `late_override_config_value_reaches_live_readers_and_stays_pinned`. |
| **B4** | medium | `ConfigProvider::watch` is started exactly once per process; later cycles register a hook that is never drained, and a watch that terminates is never restarted. Its updates *do* stay visible, so this is a restart/robustness gap, not a data-loss one. | **HALF-FIXED (2026-08-13).** The *terminates and is never restarted* half is fixed everywhere, dev or prod: watch tasks run under `supervise_config_watch`, which restarts a **failed** watch with capped exponential backoff, treats `Ok(())` as a deliberate end, and cancels the **in-flight** watch future on shutdown (not just the retry sleep). The *one task per process under `r2e dev`* half is deferred by design — see "B4 — watch supervision" below. Still characterized by `characterize_provider_watch_runs_once_but_its_registry_is_the_live_one`. |
| **B5** | low | Editing a live key rebuilds every bean declaring it (its `config_keys()` fingerprint changes) for no benefit. | **FIXED (Phase 2)** — `config_keys()` entries carry a `ConfigKeyKind`; `Live` keys are excluded from the per-bean fingerprint, so a live-key edit reuses every bean. Test `live_key_edit_pushes_without_rebuilding_copied_key_edit_rebuilds`. |
| **B6** | low | `ContextConstruct::config_keys()` has no runtime consumer. | **CLOSED / REQUALIFIED (Phase 3)** — kept as declared introspection, not deleted. Its rustdoc now states outright that it takes no part in dev-reload invalidation *and why* (cores are rebuilt from a fresh context every cycle; the whole-config fingerprint guards the only reuse path), and that presence validation runs through `Controller::validate_config`. Do not re-open this as "wire it into the fingerprint" — see Q6. |

Non-bugs worth recording, so a later phase does not "fix" them:

- Exempting config-derived provided values from pinning is deliberate and
  load-bearing. Do **not** narrow it back to `R2eConfig`, and do not widen it
  to "all provided values" (that would defeat reuse entirely).
- The whole-config fingerprint seed is what keeps the full-reuse fast path
  from serving a stale config object, and is why controllers never read stale
  `#[config]` values (`config/mod.rs:443-449`). It stays whole-config even for
  live keys — see Q3.
- For keys that stay unpinned, the re-seed pushes only changed boot values. Making it push
  unconditionally would revert every runtime `ConfigProvider`/`set` push on
  each hot patch.
- `Optional` (`Option<T>` `#[config]`) is a **copied** kind and stays
  fingerprinted. It is not "live-ish" just because it is not required.

---

## What is not testable in-process

- A **real** Subsecond hot patch (new `build_version` token hashes). All tests
  here simulate a cycle by calling `build_state()` twice with an edited config,
  which is the same trigger the existing `dev_reload/cycles.rs` uses and exercises the
  identical code paths — but it cannot cover "the constructor source changed".
- `launch!`'s re-invocation of `App::build` itself (macro + dioxus-devtools);
  only its consequences (`load_config` re-running, deferred actions re-running)
  are reachable, and those are asserted through the provider `load`/`watch`
  counters.
- Cross-process/`r2e dev` file-watching behavior.

---

## What shipped

### Phase 1 — stable registry identity across cycles

Implemented as designed, with both Phase-0 adjustments honored (value-aware
re-seed; changed-boot-values-only so runtime pushes survive). Fixes B1 and B3,
and folds in B2.

| File | Change |
|---|---|
| `r2e-core/src/runtime/dev.rs` | `LIVE_CONFIG_REGISTRY` carrier + `carried_/carry_live_config_registry()`; cleared by `invalidate_state_cache()`; `unmark_hot_reload_loop()` (tests only) |
| `r2e-core/src/builder/mod.rs` | `live_config_registry_for_cycle(config, pinned_keys)` — the get-or-create/re-seed decision, with a non-dev-reload arm that always builds fresh |
| `r2e-core/src/builder/nostate.rs` | `load_config` uses it and provides config-derived values inside `config_derived_scope` |
| `r2e-core/src/config/runtime.rs` | `BootSnapshot` behind an `RwLock`; `reseed()` (dev-reload gated), publishing through `LiveSlot::publish` |
| `r2e-core/src/beans/` (`registry.rs`, `registry_provide.rs`, `resolve.rs`) | `config_derived: HashSet<TypeId>` + `config_derived_scope()`; pinning loop keyed on membership instead of `TypeId::of::<R2eConfig>()` |
| `r2e-core/src/config/mod.rs` | `LoadableConfig for T: ConfigProperties` provides the typed struct inside `config_derived_scope` |

`ConfigValue` has no `PartialEq` (it holds an `f64`), so the re-seed's
equality test hashes the old and new optional values with its manual `Hash` impl.

### Phase 2 — live keys leave the per-bean fingerprint

Fixes B5. The discriminator Phase 0 said was missing is
`ConfigKeyKind::{Required, Optional, Live}` (`r2e-core/src/config/mod.rs`),
carried as the third element of each `config_keys()` entry — `(key, type,
kind)` — rather than as a 4th tuple field or a parallel accessor, so there is
exactly one list to keep consistent.

- `is_required()` → startup presence validation (`Required` only; `Optional`
  and `Live` are never presence-checked).
- `is_fingerprinted()` → per-bean fingerprint inclusion (everything but
  `Live`).

Updated in lockstep: `Bean::config_keys`, `AsyncBean::config_keys`,
`Producer::config_keys`, `ContextConstruct::config_keys`, both validation
filters and `compute_reg_fingerprint` in `beans/reuse.rs`, and the macro emitters —
which now share three helpers in `r2e-macros/src/model/field_resolver.rs`
(`config_keys_ret_ty`, `copied_config_key_entry`, `live_config_key_entry`)
instead of four hand-rolled `quote!`s, so the kind decision is single-sourced
across `bean_derive.rs`, `producer_attr.rs`, `bean_attr.rs` and
`controller_codegen.rs`.

Phase 0's warning holds and is worth repeating in any changelog entry: a
live-key edit still changes the **graph** fingerprint (whole-config seed) and
still runs the partial-rebuild pass. What changed is that the pass now reuses
every bean. "A live-key edit changes nothing" would be wrong; "a live-key edit
rebuilds nothing" is right.

### Known gaps left behind

- ~~**`#[config_section]` fields emit no `config_keys()` entry.**~~ **FIXED
  (Phase 3)** — see below.
- ~~`bg_service_derive.rs` and `decorator_bean_derive.rs` emit no
  `config_keys()` at all.~~ **FIXED (2026-08-13)** — both derives now emit the
  three `field_resolver` entries. The open question ("where does the
  declaration land for hosts that are not `Bean`s") was answered *the host
  that owns the site aggregates*:
  - `DecoratorSpec::config_keys()` (new, defaulted empty) is folded by the
    host owning the `#[guard]`/`#[intercept]` site — `#[routes]` controllers
    into `Controller::validate_config`, `#[bean]` impls into
    `Bean::config_keys()` (so those also reach the dev-reload fingerprint),
    `#[grpc_routes]` services into the new `GrpcService::validate_config`
    (called by `register_grpc_service`).
  - `ServiceComponent::config_keys()` (new, defaulted empty) is validated by
    the registration path: `spawn_service` for the explicit form,
    `BeanRegistry::resolve_reusing` for `#[producer(start)]` outputs (their
    source is drained before resolve, so the keys are recorded at
    `register_service_source` time).
  - The shared bridge for hosts that are not registrations is
    `config::validate_declared_keys(source, declared, config)` — it filters on
    `kind.is_required()` and reuses `validate_keys`, so `Optional` / `Section`
    / `Live` keep exactly the semantics they have for beans.
  Background-service keys are **not** fingerprinted (services are started, not
  reused) — the declaration buys them aggregated validation; decorator keys
  folded into a host `Bean::config_keys()` are fingerprinted like the host's
  own.

- ~~**`#[config_section]` on a decorator or a background service still failed
  late.**~~ **FIXED (2026-08-13, audit follow-up)** — `validate_declared_keys`
  filters on `is_required()`, and a `Section` entry is deliberately not
  required (see below), so declaring the prefix bought those two hosts
  *nothing*: the section still blew up when the decorator/service was
  constructed. The kind could not carry the check (`ConfigKeyKind` derives
  `Hash` and feeds fingerprints; a fn pointer's address is not stable across
  hot patches), so the validator is declared **beside** the keys:

  | Item | Role |
  |---|---|
  | `config::SectionValidator` | `{ prefix, validate: fn(&R2eConfig, Option<&str>) -> Vec<MissingKeyError> }`, built by `SectionValidator::of::<C: ConfigProperties>(prefix)` — the fn slot is `validate_section::<C>`, the same walk the controller `__r2e_meta::validate_config` runs |
  | `config::validate_declared_sections(&[SectionValidator], &R2eConfig)` | the peer of `validate_declared_keys` |
  | `DecoratorSpec::config_sections()` / `ServiceComponent::config_sections()` | new, defaulted empty; emitted by `decorator_bean_derive` / `bg_service_derive` from the same `field_resolver` helper (`section_validator_entry`) |

  Run by `decorator_config_errors` (so every `#[guard]`/`#[intercept]` host —
  `#[routes]` and `#[grpc_routes]` — reports them), by
  `try_spawn_service_impl`, and by `BeanRegistry::validate_all_config` for
  `#[producer(start)]` outputs. A decorator/service section is now walked in
  full at startup: missing nested keys by full key path, type mismatches,
  garde rules.

  **Residual gap:** an `#[intercept]` site on a `#[bean]`'s
  `#[scheduled]`/`#[consumer]` method folds only the spec's `config_keys()`
  into the host `Bean::config_keys()` (that fold exists for the *fingerprint*,
  which is key-based). The spec's sections are validated when the decorator
  slot is filled during `resolve()` — the same phase in which a bean's own
  `#[config_section]` field is validated, still inside `build_state()`, but
  not part of the aggregated report.

---

### Phase 3 + 4 — requalification, the section gap, and the typo guard

**B6 — `ContextConstruct::config_keys()`: requalified, not deleted.** Q2 and Q6
together say there is nothing to invalidate: controller cores are rebuilt from
the context on every cycle in both branches, and the only branch that hands them
a stale config is unreachable with a changed config. Wiring controller keys into
the fingerprint would add graph machinery (cores are not registrations) for zero
behavioral gain, so that option is **dropped for good**. The method stays as the
machine-readable record of a controller's config surface — the natural input for
`r2e routes` / `r2e doctor`-style tooling, and the mirror of `Bean::config_keys`
that "the controller core IS a bean" implies. `r2e-core/src/controller.rs` now
says so explicitly, including the *why*, under a "This list drives nothing at
runtime" heading.

**The `#[config_section]` fingerprint gap: fixed.** A section covers a dotted
prefix, not an exact key, and its field set lives in the typed
`ConfigProperties` struct rather than in the attribute — so nothing in the macro
can enumerate the keys to hash. Phase 3 adds a prefix-aware kind instead:

| File | Change |
|---|---|
| `r2e-core/src/config/mod.rs` | `ConfigKeyKind::Section` (key = prefix) + `is_prefix()`; `R2eConfig::prefix_fingerprint(prefix)` — prefix, then every key equal to it or under `"{prefix}."` with its value, keys sorted, same hasher shape as `full_fingerprint` |
| `r2e-core/src/beans/reuse.rs` | `compute_reg_fingerprint` splits the fingerprinted entries into exact keys (unchanged `config_fingerprint`) and prefixes (sorted + deduped, each folded in via `prefix_fingerprint`) |
| `r2e-macros/src/model/field_resolver.rs` | `section_config_key_entry(krate, prefix, ty)` — the single source of the `Section` entry |
| `r2e-macros/{bean_derive,bean_attr,producer_attr,controller_codegen}.rs` | emit it wherever `#[config_section]` is accepted |

`is_required()` stays **false** for `Section` on purpose: a section validates
itself at construction (`ConfigProperties::from_config` errors and the generated
init panics naming the prefix), so a key-level presence check would be both
redundant and unable to name what it should check. Hosts whose construction is
*late* (decorator beans, background services) do not get to rely on that, so
they declare a `SectionValidator` alongside — see "`#[config_section]` on a
decorator or a background service" above.

Because `prefix_fingerprint` hashes key *names* as well as values, adding or
removing a key inside the section moves the digest too — not just editing one.

Tests: `dev_reload/config.rs::section_key_edit_rebuilds_the_declaring_bean`
(two simulated cycles: a key inside the section rebuilds the holder, a key
outside it does not) and `di/fingerprint.rs`
(`config_section_declares_its_prefix_as_a_section_key`,
`per_bean_fingerprint_tracks_every_key_under_the_section_prefix`,
`prefix_fingerprint_covers_the_subtree_only`).

**Boot-time WARN for dead live keys.** Live keys are never presence-validated
(deliberate: absence at boot is legal), which means a typo'd
`#[live_config("db.ulr")]` fails silently forever. `LiveConfigRegistry::
live_config()` now warns when the key is *dead*:
`LiveConfigRegistry::is_dead_key(key)` — no registered `ConfigProvider` **and**
no value in the slot (neither boot-seeded nor pushed at runtime). The provider
flag is an `AtomicBool` on the registry inner, set by `load_config` when
`config_providers` is non-empty and only ever moving `false → true`; a
hand-built `LiveConfigRegistry::new()` / `Default` therefore warns, which is the
correct default (nobody registered a writer, so nobody will). It stays a
warning, never an error: filling a key in later with `set` is legitimate, and a
hard failure would break every test that builds a registry over an empty config.

`is_dead_key` is `#[doc(hidden)] pub` so the precondition is assertable from the
integration tests (the workspace has no tracing-capture harness, and the
predicate *is* the whole logic). Tests: `config/live_config.rs` —
`a_key_with_a_boot_value_is_not_dead`,
`a_key_absent_at_boot_without_providers_is_dead`,
`a_key_written_at_runtime_is_not_dead`,
`a_registered_config_provider_silences_the_diagnostic` (the last one drives the
`load_config` wiring through `AppBuilder`).

---

### B4 — watch supervision (shipped) and the dev-cycle re-spawn (deferred)

B4 was one label over two independent problems. Splitting them is what made it
tractable.

**Problem 1 — a watch that ends is never restarted. FIXED, everywhere.**
This was never dev-only: in production too, `on_serve` runs once, so a provider
whose `watch` future returned `Err` (dropped connection, expired lease) stopped
feeding the registry for the rest of the process' life, silently. `load_config`
now spawns `config::supervise_config_watch(provider, ctx, sink)`
(`config/runtime.rs`) instead of the bare future:

- `Err(_)` → WARN + retry `watch`, capped exponential backoff (1s → 30s
  doubling; an attempt that ran ≥ 60s is treated as healthy and resets the
  delay).
- `Ok(())` → stop. This is now a documented part of the `ConfigProvider::watch`
  contract: the default impl and one-shot push providers return `Ok(())` and
  must not be looped; a long-lived watcher returns `Ok(())` only after
  `ConfigWatchContext::shutdown_token` fires.
- The shutdown token is raced at **every** point of the cycle: checked before
  an attempt, raced against the in-flight `watch` future itself (a `biased`
  `tokio::select!`, so a token already cancelled on entry returns without ever
  touching the provider), and raced against the retry sleep. Neither a
  permanently failing provider nor one whose `watch` never resolves (wedged
  connection, a `watch` that ignores its own shutdown token) can hold up a
  graceful drain.

Tests (`config/provider.rs`): `failed_watch_is_restarted_until_it_succeeds`,
`watch_returning_ok_is_not_restarted`, `cancelled_shutdown_stops_the_retry_loop`,
`cancelled_shutdown_aborts_an_in_flight_watch` (a provider parked on
`std::future::pending()`), `watch_is_not_started_when_shutdown_already_fired`
— through `supervise_config_watch_with_backoff` (`#[doc(hidden)] pub`, millisecond
bounds) so the suite does not sleep for seconds.

**Problem 2 — under `r2e dev`, only cycle 1's watcher ever runs. DEFERRED, by
design, not by fatigue.** From cycle 2 on, `PreparedApp::run_inner` skips serve
hooks entirely (`skip_lifecycle`), so each cycle registers a hook nobody drains
and the cycle-1 task keeps running with the cycle-1 *provider instance*.

Why that is not worth fixing today:

- **It is not a correctness gap.** Since Phase 1 the registry has one stable
  identity, so cycle 1's sink writes into the instance every later cycle reads,
  and the re-seed's changed-only rule preserves runtime pushes. Nothing is lost
  or stale; the surviving symptom is narrow — a provider whose *code or
  construction arguments* were edited mid-session keeps watching with the old
  ones.
- **Subsecond does not help anyway.** A hot patch swaps function bodies at call
  boundaries; a watcher parked inside a long-lived future keeps executing the
  old body regardless. Re-spawning would be the *only* way to pick up the edit —
  and would also, on every unrelated hot patch, tear down a healthy long-lived
  subscription (Vault lease, Consul blocking query) and re-establish it.
- **The machinery is disproportionate.** A correct re-spawn needs: the serve
  shutdown token captured into a `crate::runtime::dev` static on the first serve (it does
  not exist at `load_config` time), a per-cycle child token swapped and cancelled
  on each cycle, watchers spawned outside `serve_ctx.track()` (so they are
  no longer part of the drain accounting), and dedup so a cycle that did not
  change its provider set does not churn. That is new lifecycle state in the
  hot path, testable only by simulating a serve across cycles — the existing
  `dev_reload/config.rs` cycles never serve.

**If it is ever taken:** the shape above is the design — `dev::config_watch`
holding `{ root: OnceLock<CancellationToken>, cycle: Mutex<Option<CancellationToken>> }`,
`load_config` spawning through the child token when a root token is already
present (i.e. cycle ≥ 2) instead of registering an `on_serve` hook, cancelling
the previous child first. Gate it on `hot_reload_loop_active()` so nothing
changes outside the loop, and add a `provider set fingerprint` so unchanged
providers keep their task. Do not attempt it without a test that drives a real
serve across two cycles.
