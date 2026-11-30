# r2e-core mutation lot 6 — sharded runtime (2026-11-30)

Scope: `src/runtime/{harness,ingress,mailbox,sharded,worker,worker_set}.rs`
and the sharded branch of `PreparedApp::run_inner` (`src/builder/prepared.rs`)
— the 70 mutants still missed by the 2026-11-25 run.

| | before | after |
|---|---|---|
| caught | 0 | 51 |
| unviable | 2 | 2 |
| missed | 68 | 17 |

Of the 17 still reported missed, 7 are killed by the new sharded tests once
`dev-reload` is off (see below), 2 are equivalent and 8 are platform-only.

## Tests added

`tests/runtime/worker_runtime.rs`:

- `WorkerSet` / `WorkerSlot`: each slot reports its own index; `cpu` round
  trips through `set_cpu` (`Some(3)`, `Some(0)`, `None`); every
  `WorkerState` round trips through a slot (`from_u8` arms); `wait_until`
  blocks until its predicate holds; `wait_all_exited` counts `Failed` workers
  as gone.
- Identities: `WorkerRole::as_str` labels; `WorkerContext::cpu` and
  `WorkerInfo::cpu` carry the pinned CPU; `WorkerInfo::uninstall` forgets the
  thread identity; `WorkerContext::adopt_tcp_listener` panics off its worker
  thread (`assert_on_worker`); `AffinityError::Io` exposes its source.
- `Mailboxes`: `worker_set()` is the set it reports into; a mailbox knows its
  worker and hands out queued messages (`try_recv`); a closed mailbox refuses
  new messages; `broadcast` / `broadcast_with` count the workers they
  reached (3, then 2 after a close); without a sized set every target is
  "not attached" (`missing`).
- `WorkerHarness`: `workers()` and `shutdown_token()`; `shutdown()` and
  `Drop` cancel and join the workers; a current_thread caller stays free to
  run control-plane work while the harness shuts down.
- `WorkerHealth`: 503 listing every worker that is not serving
  (`unstarted`, `failed (no socket)`), 200 once all serve, custom and
  default (`"workers"`) indicator names.
- `parse_workers` accepts `MAX_WORKERS` itself.
- `mod sharded` (unix, **not under `dev-reload`**):
  - `sharded_workers_all_exit_and_a_current_thread_control_plane_is_warned`
    — every slot ends `Exited` (`ExitGuard::drop`), and a current_thread
    control plane logs the "non-multi-thread runtime" warning.
  - `a_busy_worker_reports_draining_while_its_request_is_in_flight` — the
    worker holding a slow request leaves `Serving` and reaches `Draining`
    while the request is still in flight.

## Remaining

### Unreachable under the all-features mutation config

`.cargo/mutants.toml` sets `all_features = true`, which turns on
`dev-reload`; under `dev-reload`, `run()` ignores `server.workers` (warning
"SO_REUSEPORT sharding is ignored") and serves one listener. The sharded
branch of `run_inner` and `serve_sharded` therefore never run in a mutants
build, and the sharded tests are compiled out there.

Checked by hand instead: each mutant applied in turn, `cargo test -p r2e-core
--features ws,openapi,multipart,test-util,quic --test runtime`.

| mutant | result | killed by |
|---|---|---|
| `prepared.rs:951` delete `!` | caught | `sharded_workers_all_exit_…` (warning) |
| `prepared.rs:1007` `+=` → `*=` | caught | `ws_shutdown::sharded::sharded_slow_session_…` |
| `prepared.rs:1013` `>` → `==` | caught | `ws_shutdown::sharded::sharded_slow_session_…` |
| `prepared.rs:1013` `>` → `<` | caught | `ws_shutdown::sharded::sharded_slow_session_…` |
| `sharded.rs:173` `ExitGuard::drop` → `()` | caught | `sharded_workers_all_exit_…` |
| `sharded.rs:175` `!=` → `==` | caught | `sharded_workers_all_exit_…` |
| `sharded.rs:381` `==` → `!=` | caught | `a_busy_worker_reports_draining_…` |
| `prepared.rs:1008` `==` → `!=` | missed | equivalent, below |
| `prepared.rs:1013` `>` → `>=` | missed | equivalent, below |

Making these count in CI would need a second mutants pass without
`dev-reload` (or `dev-reload` no longer disabling sharding); not done here.

### Equivalent

- `prepared.rs:1008` `==` → `!=` in `run_inner`. The count is an early exit:
  every worker drops its `drained` sender after reporting and
  `serve_sharded` drops its own copy, so the loop also ends on `None`. With
  `!=` and N ≥ 2 workers the loop breaks after the first report, and the
  tracked-handle join runs while the other workers are still draining —
  their runtimes, and the sockets they own, are alive either way.
- `prepared.rs:1013` `>` → `>=`. With `parked_workers == 0` no worker ever
  served; the unconditional `drain_tracked_handles` below performs the same
  join.

### Platform-only (not reachable on macOS)

- `ingress.rs:98` `reuseport_supported` → `true`: already `true` on every
  platform the suite runs on.
- `ingress.rs:155` / `:159` `reuseport_tcp` / `reuseport_udp`: the non-unix
  stubs.
- `ingress.rs:223` (×2), `:247`, `:264` (×2): the Linux-only cBPF
  `SO_ATTACH_REUSEPORT_CBPF` program. Killable only by a Linux CI mutants
  shard.

### Out of scope

- `builtins/cors.rs:129` (delete field `fixed` in `Cors::custom`) was swept
  into this run by the target filter; it belongs to the misc lot.
