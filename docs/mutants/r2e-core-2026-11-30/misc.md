# r2e-core — lot 7b: miscellaneous survivors

Scope: the r2e-core mutants left after lots 1–6 that are not OpenAPI schema
contracts (those are lot 7a: `web/body_schema.rs`, `error/schema.rs`, the
`web/params.rs` schema probes and `di/meta.rs` `param_schema_of`).

Run: `cargo mutants -p r2e-core` (all features, as `.cargo/mutants.toml`) on
the 57 mutants of this scope the 2026-11-30 baseline reported as missed.

| | Missed |
|---|---|
| Before | 57 |
| After | 30 |

All 30 remaining are classified below; none is a test gap.

## Tests added

| Mutant(s) | Test |
|---|---|
| `decorators/claims.rs:38` `Audience::iter` (×3), `:48` `contains` (true / false / `!=`) | `tests/decorators/audience.rs` |
| `di/lazy.rs:59` `ResolutionGuard::drop` → `()`, `:61` `==`→`!=` | `di::lazy_cell::a_finished_lazy_resolution_is_not_a_cycle_for_the_next_one` — two cold resolutions of one lazy type on one thread; a guard that leaves its entry on the stack makes the second a "cycle" |
| `di/module.rs:746` guard `p.starts_with('/')` → true | `di::module_prefix::join_path_prefix_inserts_exactly_one_slash` |
| `di/meta.rs:29` `MetaRegistry::push` → `()` | `controller::route_meta::meta_registry_push_appends_to_the_type_slot` |
| `plugin/install.rs:495` `&&`→`\|\|` (`!ids.is_empty() && all_pinned`) | `plugin::provisions::empty_provided_still_runs_build_when_skippable` — `Provided = ()` with `SKIP_BUILD_WHEN_ALL_PINNED = true` |
| `runtime/layers.rs:181` `GraphBody::is_end_stream` → false | `plugin::late::the_keep_alive_layer_preserves_end_of_stream` |
| `runtime/panic.rs:148` `route_label` → `""` / `"xyzzy"` | `http::panic::the_report_route_label_is_the_matched_template` |
| `runtime/dev.rs:601` `boot_time` → 0 / 1 | `http::plugins::dev_reload_ping` now asserts unix millis, stable across pings |
| `builtins/cors.rs:129` delete field `fixed` in `Cors::custom` | `http::plugins::cors_custom_installs_the_given_layer` |
| `runtime/tracing_config.rs:116` `with_enabled`, `:182` `effective_format` | `runtime::tracing_config::with_enabled_and_with_format_set_their_knob` |
| `runtime/worker_local.rs:248` `type_name` (×2), `:288` `WorkerLocalGuard::drop` | `runtime::worker_scopes::worker_local_guard_drop_releases_the_instance` |
| `type_list.rs:398` `BeanLookup for Arc<S>::bean` → None | `builder::type_list::arc_state_delegates_bean_lookup` |
| `web/params.rs:42` `From<ParamError> for Response` | `http::params::param_error_converts_into_its_400_projection` |
| `web/request_head.rs:69` `query_string` (×3) | `http::extract::request_head_exposes_the_path_and_the_query_string` |

## Remaining (30)

### Equivalent (16)

- `controller.rs` 57, 162, 206, 241 and `runtime/service.rs` 82, 95 — default
  trait methods whose body already is `Vec::new()`; `vec![]` is the same value.
- `runtime/service.rs:148` `stop_phase` → `Default::default()` — the default
  body returns `StopPhase::Early`, which is `#[default]`.
- `builtins/mod.rs:126` `Health::builder` → `Default::default()` —
  `impl Default for HealthBuilder` calls `HealthBuilder::new()`.
- `builtins/health.rs` 316, 371 `<`→`<=` on the cache TTL — differs only when
  the elapsed time equals the TTL to the nanosecond.
- `config/tree.rs:83` `>`→`==` / `>=` in `below` — the preceding `==` check
  returns first and `consumed` only grows, so the branches coincide.
- `error/rejection.rs` 597, 598, 708 — deleting a `FormRejection` /
  `RawFormRejection` arm falls through to `from_status`, which maps the same
  status (415 → UnsupportedMediaType, 422 → InvalidBody) to the same kind.
- `runtime/dev.rs:550` `invalidate_graph_fingerprint` → `()` — only called by
  `invalidate_state_cache`, which also empties the state and context caches;
  with both gone the stale fingerprint can neither hit the reuse path nor seed a
  partial rebuild (`reuse_plan` needs the cached context).

### Log-only (11)

- `runtime/service.rs` 238, 255 — the "service disabled" log lines.
- `runtime/dev.rs:206` `parse_port` (×3) — only feeds the WARN about binding
  the Dioxus devserver port.
- `runtime/tracing.rs` 50 (×2), 114 (×2), 123 (×2) — the `source=`,
  `(RUST_LOG)` and `ansi=auto:…` parts of the one-time install summary line.
  The subscriber is a one-shot process global: killing these needs a test
  binary per variant (or child processes re-running one with different env and
  a tty), which costs more than a summary line is worth. The `source=config`
  happy path is already pinned by `tests/tracing_install`.

### Unreachable (3)

- `error/rejection.rs` 615, 616 — the multipart 415 / 413 arms: axum 0.8.9's
  `MultipartRejection` only produces `InvalidBoundary` (400). Kept as a guard
  for a future axum.
- `runtime/tracing.rs:230` `ensure_tracing_installed` — removed entry point
  bound by the unimplementable `TracingEntryPointRemoved`; no call compiles.
