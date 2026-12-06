# Lot F1 — r2e-openfga (re-measure 2026-12-03)

Baseline (master, run 46878474115): **73 missed**, 0 timeouts.
After this lot (local `cargo mutants -p r2e-openfga --in-place`): **4 missed**, all
equivalent — 287 mutants, 181 caught, 102 unviable.

## What the tests add

| Area | Test file | Kills |
|---|---|---|
| `DecisionCache` `invalidate` / `invalidate_user` / `is_empty`, no sweep before the 60 s interval (TTL 0) | `tests/cache.rs` | cache.rs:114, 132–134, 169, 177 |
| `OpenFgaConfig` serde defaults, `validate`, `Status::deadline_exceeded` → `Timeout` | `tests/config.rs` (new) | config.rs defaults + 119, error.rs:64 |
| `FgaObject` / `FgaUserset` `eq` / `ne` / `Hash`, `FgaWildcard` `eq` | `tests/typed.rs` | typed.rs:83, 89, 198, 204, 238 |
| Difference operands are canonicalized; condition changes are named in `diff_summary` | `tests/model_convert.rs` | model_convert.rs:298, 313, 412, 415 |
| `OpenFgaRegistry::invalidate_user` / `clear_cache` re-read the backend | `tests/registry.rs` | registry.rs:135, 142 |
| `from_path(PathParam::<_>::new(..))` | `tests/guard.rs` | guard.rs:37 |
| Plugin boot against an **in-process fake OpenFGA gRPC server** (`tests/fake_fga/`): create vs reuse store (paginated `ListStores`), oldest of same-named stores vs verify refusal, verify never creates, identical latest model reused, verify pins/rejects, `store_id` wins / empty `store_id` falls back to the name, empty endpoint/store rejected, `Check` wire request (store, pinned model, tuple) | `tests/plugin.rs` | plugin.rs (27), backend.rs (8) |

The Docker-backed lifecycle tests stay `#[ignore]`d. The fake server
(`tonic` `server` + `router` features, dev-only) makes the boot logic testable
in CI and in mutants runs without a container.

## Remaining (equivalent)

| Mutant | Why it survives |
|---|---|
| cache.rs:74 `>` → `>=` in `get` | Differs only when `expires_at == Instant::now()` to the nanosecond, so it can't be observed. |
| cache.rs:151 `>` → `>=` in `evict_expired` | Same equality boundary. |
| cache.rs:174 `maybe_evict` → `()` | The periodic sweep fires only after 60 s of wall-clock time (std `Instant`). Capacity pressure still forces `evict_expired`, so only memory timing changes. Testing it would need a 60 s sleep. |
| typed.rs:232 `FgaWildcard::clone` → `Default::default()` | `FgaWildcard<T>` is a zero-sized `PhantomData`, so every value is identical. |
