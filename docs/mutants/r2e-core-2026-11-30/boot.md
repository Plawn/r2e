# r2e-core mutation lot 5b — boot (2026-11-30)

Scope: `src/builder/{app,bootable,mod,nostate,task_registry}.rs` and the two
boot-time mutants of `src/builder/typed.rs` — the 29 mutants still missed by
the 2026-11-25 run. Stacked on lot 5 (#185): 9 of the 29 were already killed
by its `running_app` tests.

| | before | after lot 5 | after |
|---|---|---|---|
| caught | 0 | 9 | 26 |
| missed | 29 | 20 | 3 |

## Tests added

- `tests/runtime/boot.rs`
  - `TaskRegistryHandle`: per-owner `take_of`, the anonymous `add_boxed`
    lane reached only by `take_all`, both drain, clones share the store.
  - `boot_error_report`: one `caused by:` line per cause, a cause the wrapper
    already spelled out is skipped, a bare error is one line.
  - `exit_on_boot_error`: re-runs the test binary as a child that feeds it an
    error, and checks exit status 1 + the report on stderr.
  - `launch` / `launch_with` return the `App::setup` error.
  - `BootableApp::into_routes` carries the app routes; `r2e_config()` is
    `Some` once config is loaded.
  - A plugin's serve hook receives, through `ServeContext::task_registry`,
    the registry the plugin stored (served app, stopped through its handle).
  - A controller without `#[scheduled]` tasks logs no "no scheduler
    installed" warning.
- `tests/runtime/running_app.rs`
  - Dropping an app with two live tracked tasks reports `aborted_tasks=2`
    (`ServiceHandles::push` prunes finished handles only).
  - Dropping an app with a live after-drain service warns with
    `aborted_tasks=1`.

## Remaining

### Log-only, dev-reload path

- `nostate.rs:1214` `!=` → `==` and `:1223` `!=` → `==` in `try_build_state`.
  Both only decide whether a dev-reload cycle *logs* "graph fingerprint
  changed" / "bean changed — rebuilding"; the reuse plan is computed
  independently below. Killing them needs two hot-patch cycles under a
  capturing subscriber — left to the misc lot with `runtime/dev.rs`.

### Equivalent

- `typed.rs:802` `>` → `>=` in `try_register_controller_unchecked_at`. When
  the controller registered no route, `len() == meta_before` and the prefix
  loop runs over the empty `routes[meta_before..]`, so the result is the same.
