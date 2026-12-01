# r2e-core mutation lot 5 — app lifecycle / shutdown (2026-11-30)

Scope: `src/builder/prepared.rs`, `src/builder/running.rs`,
`AppBuilder::serve` / `serve_auto` (`src/builder/typed.rs`) and the
`on_shutdown_after_drain_async` registrations (`src/plugin/contexts.rs`,
`src/plugin/deferred.rs`) — the 61 mutants still missed by the 2026-11-25 run.

| | before | after |
|---|---|---|
| caught | 0 | 48 |
| timeout (detected) | 0 | 1 |
| missed | 61 | 12 |

Most of these were covered only by `r2e-test` suites, which a `-p r2e-core`
mutation run never executes.

## Tests added

`tests/runtime/running_app.rs`:

- `PreparedApp`: `addr()`, `routes()` / `routes_mut()` (a route added through
  `routes_mut` is dispatched through `routes`), `worker_set()` returns the
  provided `WorkerSet`.
- `RunningApp`: `routes()`, `drain_timeout()` / `shutdown_grace_period()`,
  `stop_handle()` is the app's own, `shutdown_token()` is cancelled by
  `shutdown()`, `track_named` runs the task, `serve_tracked` serves a request.
- `has_shutdown_work`: false for a bare app, true for each kind of work alone
  (`on_drain`, `on_stop`, plugin sync / async / after-drain hook, a live
  tracked task). The plugin after-drain hook also actually runs.
- `Drop` without `shutdown()`: silent for a bare app, warns for each pending
  hook kind alone, warns with `aborted_tasks=1` for one live tracked task.
- Shutdown path: a panicking tracked task logs "background task panicked", a
  panicking after-drain service logs "Stopping after-drain services" + "after-drain
  service panicked" (never "join error"); no after-drain line without such
  services.
- `serve` / `serve_auto` return the bind error of an unbindable address
  (`serve_auto` reads it from `server.host` / `server.port`).

## Remaining

### Deferred to lot 6 (sharded runtime)

- `prepared.rs:951` delete `!` (current-thread control-plane warning)
- `prepared.rs:1007` `+=` → `*=`, `:1008` `==` → `!=`, `:1013` `>` → `==` / `<` / `>=`
  (parked-worker counting on the sharded shutdown path)

### Killed by lot 4 (#184, not merged yet)

- `prepared.rs:1212` replace `disarm_ws_sessions` with `()` — killed by the
  `is_armed()` assertions #184 adds to `tests/runtime/ws_shutdown.rs`.

### Equivalent

- `drain_tracked_handles` (`:1252` guard `is_panic()` → `true`, `:1255` guard
  `is_cancelled()` → `true` / `false`) and `stop_post_drain_services` (`:1309`,
  `:1312`, same three). The join only fails by panic or cancellation, and these
  handles are never aborted before being joined: the "join error" and
  "cancelled" branches are unreachable, so swapping them changes nothing
  observable.

### Timeout (detected)

- `running.rs:133` `shutdown_token` → `Default::default()`: the
  `track_named` test waits on the returned token, which nothing cancels, and
  hangs until the 120 s floor.
