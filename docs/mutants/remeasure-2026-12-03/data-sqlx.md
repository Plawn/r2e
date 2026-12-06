# Lot D1 — r2e-data-sqlx

Baseline (re-measure run 46878474115): **19 missed**. After this lot: **1 missed, equivalent**.
Local run on the branch: 162 mutants, 31 caught, 129 unviable, 1 missed, 0 timeouts.

## Production change (no behaviour change)

`DbPool::begin` and `DbPool::acquire_with_retry` each had their own copy of the
"retry on `PoolClosed` up to `MAX_POOL_ATTEMPTS`" loop. Both now go through one
`#[doc(hidden)] pub async fn retry_on_pool_closed(op)`. The loop's bound is then
testable by counting calls, without racing a live pool rotation.

## Killed

| Mutant(s) | Test |
|---|---|
| `retry_on_pool_closed`: `attempt < MAX` → `==` / `>` / `<=` / `false`, `+=` → `-=` / `*=`, guard → `true` / `false` | `pool::sqlite::pool_closed_is_retried_at_most_three_times` (0 closures → 1 call, 2 → 3 calls, always closed → `PoolClosed` after 3 calls, `WorkerCrashed` → 1 call, no retry) |
| `DbPool::last_error` → `None`, `record_error` → `()` | `pool::sqlite::a_failed_rotation_is_recorded_as_the_last_error` (rotation to an unreachable read-only URL: error recorded, generation stays 0) |
| `DataSourceHealth::named` (name dropped), `affects_readiness` → `true` / `false` | `health::sqlite::a_down_pool_fails_readiness_under_its_custom_name`, `a_liveness_only_check_stays_out_of_readiness_when_down` (pool closed after boot) |
| `datasource.enabled = false` warning: `!` removed | `datasource::sqlite::enabled_false_is_ignored_with_a_warning` (in-test `tracing::Subscriber` that records warnings) |

## Remaining

| Mutant | Class | Why |
|---|---|---|
| `tx.rs:160` `SqlxTx::abort` → `()` | equivalent | Core calls `abort` only from the managed guard's `Drop` (`r2e-core/src/web/managed.rs`). The resource is dropped right after, and dropping an uncommitted `sqlx::Transaction` rolls it back anyway. No observable difference. |
