# Re-measure of 15 untreated crates: lot plan

Run: `mutants.yml` on master, run 46878474115 (2026-12-02). Crates: openfga,
events, tracing, tenant, oidc, grpc, security, prometheus, data-sqlx, static,
utils, executor, scheduler, cache, openapi.

Total: **394 missed + 21 timeouts**. No test has been written yet. This page
is for choosing the order.

Classification in this plan comes from reading the mutant list only. Each lot
report re-checks it against the code.

- **K**: likely killable by a direct test.
- **E**: likely equivalent, log-only or unobservable.
- **T**: timeout. The test hangs instead of failing, so it needs a bounded
  test, or the mutant is an infinite loop by construction.

## Summary

| Lot | Crate(s) | Missed | Timeouts | Expected | Size |
|---|---|---|---|---|---|
| S1 | oidc | 47 | 0 | mostly K, security-critical | M |
| S2 | security | 10 | 1 | K | S |
| Q1 | cache, openapi, static, utils | 25 | 0 | K except utils log-only | S |
| Q2 | executor, scheduler | 14 | 4 | K + T | S |
| G1 | grpc | 37 | 0 | K | M |
| P1 | prometheus | 25 | 0 | K | S/M |
| D1 | data-sqlx | 19 | 0 | K (retry loop), some E | S/M |
| R1 | tracing | 37 | 0 | K (boot-log buffer) | M |
| F1 | openfga | 73 | 0 | K, needs a fake backend for plugin.rs | L |
| N1 | tenant | 47 | 10 | K + several T | L |
| V1 | events | 60 | 6 | K + T | L |

## Lots

### S1: r2e-oidc (47)

The embedded issuer. PKCE and code-store mutants are security bugs if
they're real gaps.

- `authorization.rs` (16):
  - `verify_s256` ×4, `valid_code_challenge` ×2 and `valid_code_verifier` ×2:
    PKCE validation. Expected K.
  - `AuthorizationCodeStore::issue/take` ×4 and `LoginFormStore::issue/consume`
    ×4: single use and TTL. Expected K.
- `config.rs` (5): `validate_base_path` ×4 and `OidcServerConfig::validate`.
  Expected K.
- `handlers.rs` (4): `handle_authorization_code_grant` ×3 and
  `extract_basic_client_credentials`. Expected K.
- `client.rs` (4): `ClientRegistry::all_scopes` ×3 and
  `try_add_public_client`. Expected K.
- `error.rs` (4): `public_description` and `www_authenticate`. Expected K.
- `token.rs` (3): `has_scope` ×2 and one impl. Expected K.
- `keys.rs` (3): `kid` ×2 and `from_private_key`. Expected K or E.
- `lib.rs` (6): builder accessors and `try_build`. Mostly K.
- `store.rs` (2): `verify_password` and `try_add_user`. Expected K.

### S2: r2e-security (10 + 1 T)

- `keycloak.rs` ×7: `ClientRoleExtractor::client_id`, and
  `RoleExtractor::includes_realm` / `client_ids`. Expected K.
- `jwt.rs:43`: `Value::subject` returning `Some("xyzzy")`. Expected K.
- `jwt.rs:235`: the `InvalidSubject` arm. Expected K, if jsonwebtoken can
  produce that kind with our validation settings. Otherwise E.
- `error.rs:115`: the `MISSING_KID` arm of `kind`. Expected K.
- T `jwks.rs:508`: `build_jwks_client` → `Ok(Default::default())`. The client
  loses its timeouts, so a test against a mute JWKS server hangs. It needs a
  bounded test, or it's E with a bound noted.

### Q1: quick crates (25)

- **cache (6)**: the `get` / `evict_expired` expiry boundaries in `TtlCache`,
  and `InMemoryStore::get`. Expected K.
- **openapi (1)**: `builder.rs:24`, the `Array` arm of `sanitize_schema`.
  Expected K.
- **static (8)**:
  - `bytes_to_hex` ×2 (ETag): K.
  - `parse_byte_range` `||`→`&&`: K.
  - `base_path` `>` ×3: K.
  - `into_routes` → Default: K.
  - The `rest.is_empty() || rest.starts_with('/')` guard in `build`: K (the
    prefix collision `/app` vs `/apples`).
- **utils (10)**:
  - `log_at_level` / `log_args_at_level` → `()`: K with a log capture,
    otherwise E.
  - `Logged::info` / `Timed::info` → Default: K if Default isn't `info`.
  - The `Timed` threshold guard ×3: K with a log capture.
  - `Cache::full_key` ×3: K.

### Q2: executor + scheduler (14 + 4 T)

- **executor (8 + 1 T)**:
  - The `RunningGuard::drop` counter (`==`/`&&`): K.
  - `report_scheduled_panic`: E, log-only.
  - `max_concurrent` / `is_shut_down` / `shutdown_timeout` accessors: K.
  - Plugin build `!`: K.
  - T `shutdown`: needs a bounded test.
- **scheduler (6 + 3 T)**:
  - `instant_to_datetime` `>=`: E or K.
  - `upsert` `==`: K.
  - `format_schedule`: K.
  - The `is_panic` guard on manual runs: K.
  - `log_if_err`: E.
  - T `compute_next`, `wait_until`, `next_command`: the driver loop spins.
    Probably E by construction (an infinite loop), unless a bounded test makes
    them fail.

### G1: r2e-grpc (37)

- `status.rs` (8): `rejection_to_status`, the HTTP→gRPC code mapping. Expected
  K with a pure table test.
- `multiplex.rs` (12): `GrpcContentType::classify` and impls ×6 (K), and
  `web::default_cors` ×5 (K, assert the headers).
- `registry.rs` (6): `ServedServices::current/drain` and `snapshot`. Expected
  K.
- `server.rs` (4): `GrpcMarker::served_routes`. Expected K.
- `service.rs` (4): `file_descriptor_set` ×3 (reflection) and
  `validate_config`. Expected K.
- `lib.rs` (2) and `identity.rs` (1). Expected K.
- Check downstream first with `--test-package r2e-grpc,example-grpc`. Some of
  these may already be caught there, as with r2e-test.

### P1: r2e-prometheus (25)

- `lib.rs` (10): builder methods → Default, `register`, `inner` and
  `unset_empty_exclusions`. Expected K.
- `facade.rs` (6): `MetricsFacade*` builders and `describe`. Expected K, and
  `describe` may be E.
- `handler.rs` (4): `metrics_handler` body and content-type. Expected K.
- `metrics.rs` (3): `status_label`. Expected K.
- `worker.rs` (2). Expected K.

### D1: r2e-data-sqlx (19)

- `pool.rs` (14): the retry loop (`attempt < MAX_POOL_ATTEMPTS`, `+=`,
  `last_error`, `record_error`). Expected K with a pool that fails N times.
  Some retry-count mutants may be E if the count isn't observable.
- `health.rs` (3): `named` and `affects_readiness`. Expected K.
- `tx.rs` (1): `abort`. Expected K.
- `datasource.rs` (1): the `!` in build. Expected K.
- Uses SQLite in-memory where possible, so no container is needed.

### R1: r2e-tracing (37)

- `boot.rs` (35):
  - The `Render` `record_*` visitors (field types: i64/u64/bool/f64/error/
    debug) and `is_reserved` / `close_reserved`: K by asserting the rendered
    boot-log line.
  - The `Forwarder` `Subscriber` methods (`enabled`, `register_callsite`,
    `max_level_hint`, `new_span`…), `BootLogs` drop and
    `flush_boot_logs_to`: K or E. Some forwarding methods only matter for
    span-aware layers.
- `noise.rs` (2). Expected K.
- r2e-tracing owns the global subscriber, so the tests must use local
  dispatchers (`with_default`), never `install`.

### F1: r2e-openfga (73)

This lot needs splitting:

- **F1a, pure (36)**:
  - `typed.rs` ×10 (impls, `PartialEq`): K.
  - `config.rs` ×8 (defaults, `validate`): K.
  - `cache.rs` ×9 (`DecisionCache` eviction / invalidation): K.
  - `model_convert.rs` ×6 (normalize/diff conditions): K.
  - `registry.rs` ×2: K.
  - `error.rs` ×1: K.
- **F1b, plugin / backend (37)**:
  - `plugin.rs` ×27: `resolve_store`, `resolve_model`, `stores_by_name`,
    `latest_model`, `verify`, `validate_config` and `OpenFgaHandle`
    accessors.
  - `backend.rs` ×8.
  - `guard.rs` ×2.
  - These need a fake `OpenFgaBackend` or gRPC stub. Store/model resolution
    takes branches (by name, by id, latest) that are hard to cover through
    DevOpenFga. Cost: build the fake first.

### N1: r2e-tenant (47 + 10 T)

This is the hardest concurrent code in the workspace. Use the W14 audit
methodology (`docs/claude/methodology-adversarial-fix-loop.md`).

- **N1a, pure (20)**:
  - `config.rs` ×8 (`is_enabled`, `max_negative`, `negative_ttl`,
    defaults): K.
  - `error.rs` ×5 (`is_bug`, `tenant`, `source`): K.
  - `metrics.rs` ×3 (`SweepReport::is_empty`): K.
  - `source.rs` ×2 (`short_name`): K.
  - `test_seams` ×2: E (test seams).
- **N1b, map (27 + 10 T)**:
  - eviction ×11 (`enforce_max_active`, `lru_victims`, `ready_count`,
    `sweep`, `trim_to_max_active`).
  - negative cache ×9 (`bound_negative`, `purge_negative`, `negative_hit`).
  - resolve ×4.
  - epoch, drain, dispose: 1 each.
  - Timeouts (10): `evict` → true, `take_slot` → None, the `Pending` drop,
    `spawn_committed_dispose`, the `drain` comparisons ×3,
    `enforce_max_active` `>=`, and `trim_to_max_active` → 1. These are drain
    and dispose paths where a mutant makes a wait never end. They need
    tests bounded by `timeout`, or classify them as T-by-construction.

### V1: r2e-events (60 + 6 T)

- **V1a, backend state (≈40)**:
  - `state.rs` ×19: `register_handler`, `configure_handler`,
    `dispatch_from_poller_tracked`, topic-ensured flags,
    `next_handler_id`, `cancel_all_pollers`, `check_shutdown` and
    `invoke_with_retry`.
  - `watermark.rs` ×10: `on_nack` ×6, `on_ack` and `on_receive`.
    `on_nack` decides the committed offset, so a gap there is a delivery
    bug. Priority within the lot.
  - `topic.rs` ×5, `pending.rs` ×3, `metadata_codec.rs` ×2, `mod.rs` ×2.
  - These are reachable without a broker through `BackendState` directly.
    No Kafka/Pulsar container is needed.
- **V1b, local bus + lib (≈20)**:
  - `lib.rs` ×9: `compose_event_id`, `process_id`, `EmitReceipt::confirm`,
    `Event::topic` and `with_metadata`.
  - `local.rs` ×5: `dispatch`, `active_handlers`, `concurrency_limit` and
    `shutdown`.
  - `reconnect.rs` ×5.
- **Timeouts (6)**: `PendingRequests::complete` / `complete_reply` → `()`,
  the `reconnect_loop` exit condition, and the `InFlightGuard` drop (the
  shutdown wait never ends). They need bounded tests.

## Proposed order

1. **S1 oidc + S2 security**: security first; PKCE and the code store are
   the most important.
2. **Q1 + Q2**: small crates, about 40 mutants, each a short PR.
3. **G1 grpc** (after the downstream check), **P1 prometheus**, **D1
   data-sqlx**.
4. **R1 tracing**.
5. **V1a events**, `watermark` first: delivery semantics.
6. **F1a then F1b openfga**: F1b only once the fake backend is in.
7. **N1a then N1b tenant**: N1b last, with the adversarial loop.

One branch and one PR per lot, with a report per lot in
`docs/mutants/remeasure-2026-12-03/<lot>.md`. CI checks each lot through the
`mutants:<crate>` label.
