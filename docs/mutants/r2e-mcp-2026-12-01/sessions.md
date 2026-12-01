# r2e-mcp — lot M2: sessions

Scope: the session subsystem of r2e-mcp. That covers
`session/{access,handle,id,init,persist,sessions,state,store}.rs`, the
`session_id` accessors of the member calls (`route.rs`), the per-session
catalog diff (`catalog/view.rs`) and the loopback session handle
(`loopback.rs`). The end-to-end suites drive sessions through the transport,
but several small contracts were never asserted. Examples: the in-memory
store's expiry bookkeeping, the `SessionInit` accessors a `session_init` hook
reads, duplicate detection for session-private prompts and resources, and the
layout-version guard on a persisted record.

Run: `cargo mutants -p r2e-mcp` (all features, as `.cargo/mutants.toml`) on
the 39 mutants of this scope that the 2026-12-01 baseline reported as missed.

| | Missed |
|---|---|
| Before | 39 |
| After | 7 |

All remaining mutants are classified below. None is a test gap, and no
production bug was found.

The exact `--re` filters also matched 4 mutants outside this lot:
`request_log.rs:147` and `basic.rs:63/64/65`. The `basic.rs` ones are
killed by lot M1 (PR #191). `request_log.rs:147` belongs to lot M6.

## Tests added

All in `r2e-mcp/tests/server/` (target `server`).

| Mutant(s) | Test |
|---|---|
| `store.rs:88/93/98/104/113` (×10, expiry bookkeeping) | `session_contracts::in_memory_store_counts_only_unexpired_records` |
| `id.rs:69` `PartialEq<&str>` → `true` | `session_contracts::session_id_compares_with_a_str_slice` |
| `route.rs:331/488/846` `session_id` → `None` | `session_contracts::resource_prompt_and_completion_calls_carry_the_session_id` |
| `init.rs:135` `parts`, `init.rs:142` `is_persistent` (×2) | `session_contracts::session_init_sees_a_persistent_session_and_its_request_head`, `session_contracts::stateless_session_init_runs_per_request_and_is_not_persistent` |
| `handle.rs:146` (×2), `sessions.rs:153`, `state.rs:433/443/461` (×4) | `session_contracts::session_handle_rejects_duplicates_and_removes_prompts_by_name` |
| `init.rs:91/97/109/115` (×6, principal accessors) | `loopback::session_init_reads_the_connect_principal` |
| `persist.rs:61` record-version guard | `persistence::record_of_another_layout_version_is_not_restored` |
| `catalog/view.rs:201` `\|\|`→`&&` (template-only diff) | `global::a_new_resource_template_alone_notifies_resources_list_changed` |

## Remaining (7)

### Equivalent (3)

- `access.rs:370` `own_gated` → `true` and `access.rs:374` `global_gated` →
  `true`. These flags only select the fast path. When `own_gated` is false
  (no view filter), every own member is listed and advertised anyway. When
  `global_gated` is false (registry not grouped), every group is on anyway.
  Forcing `true` takes the slow path and produces the same answer.
- `loopback.rs:597` `LoopbackSession::close` → `()`. `Drop` already closes
  the session state, cancels the token and aborts the server task, so the id
  is freed at once either way. The only lost behaviour is waiting for the
  server task to finish, which no caller can observe.

### Unreachable defensive guards (4)

- `persist.rs:137` `||`→`&&` in `SessionPersistence::touch` (`closed ||
  tombstoned`). `touch` runs only on a request to a live session
  (`handler.rs:330`) or on the initialize of a restored session
  (`handler.rs:587`). A closed session receives no request. After a DELETE,
  the session is both closed and tombstoned, and the spawned write re-checks
  the tombstone.
- `persist.rs:223` `||`→`&&` in `TransportStore::store` (`closed ||
  !initialized`), and `state.rs:97` `is_initialized` → `true`. A failed
  handshake leaves the session closed, so the `is_closed` arm already
  short-circuits. `failed_handshake_is_not_persisted` passes either way.
- `state.rs:119` `peer_info` → `Some(default)`. It is read only after
  `set_peer_info` ran, or when `persisted_since` is `Some`. `handler.rs:320`
  documents the `None` case as a restore replay arriving before the peer info
  exists, and that path never reaches the read.
