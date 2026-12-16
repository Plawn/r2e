# R2E core review

The first priority is agreement between what the macros accept, what the
builder constructs and what a request actually sees. Review these contracts
across crate boundaries. A green build of each crate alone cannot establish
that agreement.

## Scope

At `afe7f716`, Cargo lists 56 workspace packages, including 35 publishable
crates. The table counts other publishable workspace crates that depend on
each foundation, following normal dependencies only. Excluding optional edges
gives the same counts. Each consumer counts once per row.

| Crate | Direct | Direct or transitive | Responsibility |
|---|---:|---:|---|
| `r2e-rt` | 2 | 25 | Async runtime, tasks, timers and cancellation |
| `r2e-http` | 1 | 24 | Routing, server, body, response and JSON contracts |
| `r2e-macros` | 3 | 24 | Compile-time checks and generated code that calls the runtime |
| `r2e-tracing` | 1 | 24 | Process-wide subscriber and boot diagnostics |
| `r2e-core` | 23 | 23 | Assembly, request handling and lifecycle |

`r2e-core` depends directly on the other four. Within that group,
`r2e-http` depends on `r2e-rt`. The macros have no normal dependency on the
other four, so test their generated code in consumer crates. Use the `r2e`
facade for the public contract and `r2e-test` for lifecycle parity. Use
security, events, executor and data plugins as consumers where a contract
needs a real integration. Audit their internal implementations separately.

## Review order

Paths in the middle column are relative to `r2e-core/src` unless a crate
is named. Test paths refer to `r2e-core/tests` unless otherwise indicated.
The cases below are review targets. Existing tests are starting points.

| Order | Code to follow | Contract and next check |
|---|---|---|
| 1. Dependency graph | `type_list/provision_index.rs`, `beans/{graph,resolve}.rs`, `di/module.rs`, `builder/nostate.rs`, `r2e-macros` | A required dependency accepted by the compiler must resolve to the intended bean. Exercise the same graph with shuffled registration, a pinned override and a missing module import. Pair `r2e-compile-tests/cases/{beans,modules}` with `di/{graph,module,pinned}.rs` and `builder/state_wiring.rs`. |
| 2. Startup and shutdown | `builder/{prepared,running}.rs`, `runtime/drain.rs`, `r2e-rt` | Fail before bind, during hooks and after tracked work starts. Verify cancellation, join order and the original error. Compare `builder/shutdown_token.rs`, `runtime/{shutdown_budget,post_drain_services}.rs` and real listener tests. |
| 3. Request isolation | `r2e-macros/src/codegen/{handlers,controller_impl}.rs`, `web/extract.rs`, `decorators/` | Share one controller core across concurrent requests with different identities. Assert each guard and handler sees only its own identity and a rejected request never enters the handler. Start with `controller/{anonymous,identity_reuse}.rs` and `decorators/e2e.rs`. |
| 4. Resource and error handling | `web/managed.rs`, `error/projection.rs`, `r2e-http` | Interrupt acquisition, handler execution and finalization separately. Record the order and count of aborts and finalizations, including partial acquisition. Verify the resulting status, headers and body where a response exists. Start with `http/{managed,projection}.rs` and `controller/facade.rs`. |
| 5. Plugin composition | `plugin/`, `beans/plugin_nodes.rs`, `runtime/layers.rs` | Install plugins in different orders, disable one and register a controller late. Verify stage ordering, middleware coverage and cleanup independently in `plugin/{stages,enabled,lifecycle}.rs` and `http/layer_slots.rs`. |
| 6. Configuration and diagnostics | `config/`, `runtime/{dev,tracing}.rs`, `r2e-tracing` | Exercise invalid values, pinned values and failed reloads. Check that the retained graph sees consistent values and that boot errors remain visible without exposing secrets. Use `config/{live_config,secrets}.rs`, `dev_reload/rollback.rs` and isolated `tracing_*` targets. |

For each finding, record the observable failure, demonstrate it before the
fix, then rerun the same test and its neighboring success case. Use explicit
signals to coordinate concurrent tests. Keep `perf_budget` and both boundary
checks green. For generated code, include a real facade consumer and a
compile-fail case where invalid usage should be rejected.

## First finding, 2026-12-13

All three start methods could return before `start_lifecycle` armed the
shutdown guard. A bean holding the injected `ShutdownToken` could therefore
keep waiting after startup failed. The three regression tests in
[`builder/shutdown_token.rs`](../r2e-core/tests/builder/shutdown_token.rs)
failed on the cancellation assertion before the fix and passed afterward.
They cover an invalid listener address and rejected per-worker services on
both explicit-listener and in-process starts.

[`PreparedApp`](../r2e-core/src/builder/prepared.rs) now guards the app root
before validation and listener setup. A successful in-process start moves the
guard into `RunningApp`. An early failure still skips graceful shutdown hooks.
This check covers a start future that has begun executing. It makes no claim
about dropping an unstarted builder or a future that has never been polled.

A controller `#[post_construct]` error used to skip synchronous plugin
cancellation. It now signals those hooks once, just as `#[on_start]` does.
The test in `runtime/running_app.rs` checks both phases, preserves the original
failure and confirms that async disposers and user stop hooks stay skipped.

## Results across the six areas

| Area | Observed behavior and coverage |
|---|---|
| Dependency injection | An eager constructor could panic on a registered lazy dependency. The registry now sorts the required chain with the eager graph and reports fallible construction through `BeanBuild`. Deferred factories take a snapshot at first use, breaking the reference cycle that kept unused graphs alive. `di/lazy_bean.rs` checks shared identity, construction count and release via `Weak`. `di/module.rs` checks reversed imports, a pinned private bean, HList visibility and two real routes. |
| Lifecycle | In addition to the startup failures above, an identical dev build could reuse a cancelled token or guard a different root. `dev_reload/cycles.rs` exercises both an unstarted cache hit and a fresh start after shutdown. |
| Controllers and guards | `controller/identity_reuse.rs` suspends one call inside the handler, then sends a missing identity, a forbidden identity and a second valid identity through the same router. The 401 and 403 paths read no body and never enter the handler. Both accepted calls retain their own field and parameter identity. |
| Resources and errors | `http/managed.rs` cancels a generated route during each acquisition, inside the handler and during each finalizer. It checks the complete cleanup sequence. Two failing finalizers still abort in reverse order and preserve the first status, retry header and body. |
| Plugins and middleware | `plugin/stages.rs` checks graph, routes and finalization order, wrapper entry on a late controller and cleanup in install order. Disabling a plugin removes its middleware and retains its cleanup hook. |
| Configuration and diagnostics | Concurrent writers used to reuse versions, and a delayed error report could overwrite a newer value. Slot updates now run under the watch write lock. Tests also cover changes to typed settings, live pins, rejected builds, and removal of surrounding values from placeholder errors. The isolated tracing targets cover boot capture, subscriber installation and disabled or foreign subscribers. |

## WebSocket shutdown under load

One of 200 rounds of `crossing_peer_close_and_writer_close_streaming` lost
the closing handshake. An isolated build of `afe7f716` also lost a reply in
`split_peer_close_is_answered_while_the_writer_streams`. A send can pass the
cancellation check, wait for the socket lock, then replace the write waker
that the read half just registered for its pending close reply. The writer
now rechecks the close claim while holding the socket lock before every sink
poll. Handshake budgets and test expectations are unchanged.

In a temporary copy, delaying a pending flush by 450 microseconds before
lock acquisition exposed the race. Removing the locked check lost two of
30 replies. Restoring it with the same delay lost none. The uninstrumented
HTTP suite with `dev-reload,ws` then passed three consecutive runs of 361
tests. Other possible thread schedules remain untested.

## Limits

- Cancellation reaches cooperative tasks. The framework cannot join detached
  tasks it never tracked. A managed acquisition that has yet to return a
  resource remains responsible for cleaning up its own partial work.
- Dev tests drive the same cache, commit and rollback functions as the reload
  loop. They do not load a patched binary. A live subscriber can observe a
  staged value followed by its restoration. The checkpoint copies materialized
  slots during dev assembly. Injecting a whole typed settings object also
  causes its consumers to rebuild on unrelated config edits.
- The verification scope excludes a full workspace run, external database
  transactions and exhaustive transport or feature combinations.

## Repeat the checks

Use the repository's pinned compiler and provide `protoc` for the compile
fixtures. The diagnostic snapshots depend on whether rustc can show the
standard library source. The passing run used the compiler without `rust-src`.

```sh
cargo test --locked -p r2e-core -p r2e-rt -p r2e-http -p r2e-macros -p r2e-tracing
cargo test --locked -p r2e-core --features dev-reload,ws
cargo test --locked -p r2e-test --test lifecycle --test boot
cargo test --locked -p r2e-featureless-tests
cargo test --locked -p r2e-compile-tests --test compile_tests -- --test-threads=1
scripts/check-dep-boundary.sh
scripts/check-source-boundary.sh
```
