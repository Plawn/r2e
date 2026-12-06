# Lot N1 — r2e-tenant (re-measure 2026-12-03)

Baseline (master remeasure, shards 0+1): **47 missed**, 10 timeouts.
After this lot (local `cargo mutants -p r2e-tenant --in-place`, 71 min): **13 missed**,
all classified below — 343 mutants, 186 caught, 117 unviable, 27 timeouts.

The 27 timeouts are spin loops or waits that never end under the mutant, so the
mutation is detected (`id.rs` validation loops, drain/dispose hand-offs, the
background trim). Bounded drains (`rt::timeout`) now fail fast where they used
to hang, but cargo still waits for the other unbounded tests in the binary.

## What the tests add

| Area | Test file | Kills |
|---|---|---|
| `TenancyConfig` built-in defaults (900 s idle, 10 s create, 5 s negative, 1024), empty section → defaults, set values pass through, zero negative TTL | `tests/tenant/config.rs` (new module) | config.rs:37, 124, 198, 204 |
| `TenantError::tenant`, `is_bug`, `source`, `into_http_response` default status | `tests/tenant/error.rs` | error.rs:72, 82, 154, 155, 175 |
| A dependency cycle through a generic type (`Looped<Marker>`) only shortens the head path | `tests/tenant/cascade.rs` | source.rs:232 |
| `sweep` report: exact `lru_evicted` / `negative_purged`, `is_empty`, background trim terminates (`num_alive_tasks` back to 0) | `tests/tenant/map.rs` | eviction.rs:28, 76, 79, 104, 147, 152; metrics.rs:77; negative.rs:71 |
| A cache hit refreshes the idle clock | `tests/tenant/map.rs` | eviction.rs:69, epoch.rs:64 |
| The negative cache is capped exactly, and the entry that triggered the bound is kept | `tests/tenant/map.rs` | negative.rs:49:55, 58 |
| `max_negative = 0` remembers nothing; a zero negative TTL is never a hit and purges at once | `tests/tenant/map.rs` | resolve.rs:411, negative.rs:21, 81 |
| The sweeper drains the map when its shutdown token is cancelled | `tests/tenant/map.rs` | eviction.rs:191 |
| A trim that could not be spawned (no runtime) releases its flag | `tests/tenant/map.rs` | eviction.rs:144 |
| Bounded drains: quiet map, empty map, and an in-flight creation that settles mid-drain | `tests/tenant/map.rs` | drain.rs:109, 133:69; dispose.rs:252 (now T → caught) |

All new async tests use `#[r2e_core::test]`; the deterministic ones pin
`flavor = "current_thread"` so the trim spawned by a completion cannot run
before `sweep` (a zero-delay `ScriptedSource` never yields).

## Remaining (classified)

| Mutant | Why it survives |
|---|---|
| dispose.rs:41 delete `!` in `spawn_committed_dispose` | The condition only guards a `debug!` log; behaviour is identical. |
| eviction.rs:147 `>` → `<` in `enforce_max_active` | The inner loop runs one pass instead of looping; the outer loop re-reads `ready_count` and goes round again, so the cap is restored the same way. |
| eviction.rs:56 `ready_count` → `0` / `1` | Read only by the post-round re-check. `max_active >= 1` is enforced at construction, so both mutants mean "under the cap"; they differ from the original only in the documented hand-off race (a creation completes while the trim flag is up). Not reproducible deterministically. |
| negative.rs:49 `budget > 0` → `>= 0`; negative.rs:50 `-=` → `+=` / `/=` | `budget` is a guard against concurrent inserts; single-threaded, every pass removes one entry, or breaks when only the protected entry remains, so the loop always ends on `len > max_negative`. |
| drain.rs:133 `&&` → `\|\|` | Breaks without waiting when the map was quiet at the start of a pass but a creation started during it. Only reachable by a creation racing the pass. |
| resolve.rs:204 delete `!` | Clears a negative entry written by a *racing* attempt for the same tenant; with no race there is no entry to clear. |
| resolve.rs:245 / resolve.rs:513 `&&` → `\|\|` | `ptr_eq && !is_ready` protects a concurrent retry's replacement slot and a value that landed in the same cell. On the uncontended path the slot is ours and not ready, so both forms remove it. |
| test_seams.rs:152, 201 `&&` → `\|\|` | `#[doc(hidden)]` test seams that force the races above; not production code. |
