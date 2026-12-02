# r2e-mcp — lot M6: misc

Scope: the survivors that fit no other lot. They cover:

- the error projections (`error.rs`);
- the loopback transport's errors and rejection bodies (`loopback.rs`);
- the plugin builders and defaults (`plugin.rs`);
- the per-request log line (`request_log.rs`);
- URL elicitation (`elicitation.rs`);
- the discovery body bound (`auth/discovery.rs`);
- the opaque-token flight table (`auth/opaque.rs`);
- the test client (`testing/client.rs`);
- the `McpService` default (`service.rs`).

Run: `cargo mutants -p r2e-mcp` with all features, as set in `.cargo/mutants.toml`. It covered the 37 mutants of this scope that the 2026-12-01 baseline reported as missed.

| | Missed |
|---|---|
| Before | 37 |
| After | 10 |

All 10 remaining mutants are equivalent or only change a log line. None of them points to a test gap, and no production bug was found.

One mutant, `plugin.rs:215` (`with_sse_keep_alive_secs` → `Default::default()`), ends in a timeout rather than a failure. cargo-mutants counts a timeout as caught.

The exact `--re` filters also matched `basic.rs:63/64/65`. Lot M1 (PR #191) kills those three.

## Tests added

| Mutant(s) | Test |
|---|---|
| `error.rs:227/228/229/242` match arms on the rejection kind | `rejection::the_kind_wins_over_a_remapped_status`. A rejection whose status an envelope remapped still projects by kind. For example, Unauthenticated with status 403 still gives Unauthorized. |
| `error.rs:259–263` `from_status` arms | `rejection::an_opaque_status_maps_like_an_http_error`. It covers an `Opaque` rejection and an `HttpError::Custom` for 401, 403, 404, 400/422 and 5xx, and checks that 418 becomes a tool error. |
| `error.rs:168` `msg` → `""` / `"xyzzy"` | `rejection::named_http_errors_keep_their_message` |
| `loopback.rs:61` `*`→`+` (`REJECTION_BODY_LIMIT`) | `loopback::a_long_rejection_body_is_kept_whole`: a 4000-byte rejection reason reaches `LoopbackError::Rejected` intact. |
| `loopback.rs:129/130/131` `Error::source` | `loopback::auth_and_handshake_failures_expose_their_cause` |
| `plugin.rs:39` `*`→`+` (default store TTL) | `persistence::an_unset_store_ttl_defaults_to_thirty_minutes`. The `Recording` store now records the TTL of each `store` call. |
| `plugin.rs:215/267` builders → `Default::default()` | `plugin::transport_builders_keep_the_earlier_settings` |
| `plugin.rs:640` `>`→`>=` | `mrtr::zero_max_rounds_uses_the_default`: `mrtr-max-rounds: 0` falls back to the default number of rounds. |
| `request_log.rs:72` `batch` arm | `observability::a_batch_body_logs_as_a_batch` (auth target) |
| `request_log.rs:187` `+`→`*`, `>`→`>=`, `>`→`==` | `observability::a_chunked_body_at_the_limit_is_logged`. A body sent in two frames, exactly at `max-request-body-bytes`, is logged with its method. |
| `elicitation.rs:252` `Decline` arm | `elicitation::a_declined_url_elicitation_is_a_decline` |
| `auth/discovery.rs:322` `+`→`*` | `discovery::a_chunked_document_under_the_limit_is_read_whole`. The metadata document is about 8 KiB, sent with chunked transfer encoding in two chunks. |
| `auth/opaque.rs:183` `>`→`<` (flight pruning) | `backends::a_full_flight_table_keeps_the_live_flights`. The table is capped at 1 and three calls run concurrently: A, then B, then A again. The second A joins the live flight, so the IdP sees 2 calls, not 3. |
| `testing/client.rs:498` `list_resource_templates` → `Ok(vec![])` | `test_client::resource_templates_are_listed` |

## Remaining (10)

### Equivalent (9)

- `loopback.rs:189` `McpLoopback::unmounted` → `Default::default()`: the function body is `Self::default()`.
- `loopback.rs:346`, notification arm deleted in `connect_with`: no notification handler reads the request parts this arm forwards.
- `loopback.rs:456` `CloseOnDrop::drop` → `()`: the handler's own `Drop` (`handler.rs:246`) already tears down the session.
- `testing/client.rs:418` `McpTestClient::close` → `()`: dropping the client drops the session, which runs the same teardown. A session id is reusable immediately even without `close`.
- `service.rs:91` default `validate_config` → `vec![]`: the default body is `Vec::new()`.
- `request_log.rs:205` `is_end_stream` → `true` / `false` and `request_log.rs:209` `size_hint` → default: rmcp's `expect_json` polls frames until `None` and reads neither method.
- `request_log.rs:147`, `complete` no longer initialized from `is_end_stream`:
  - An empty body is still polled to `None`, which sets `complete`, whenever rmcp reads it.
  - Only an empty body rejected on its headers would log differently: `invalid` with the original code, `-` with the mutant. `-` is the documented answer for an unread body, so a test would only pin a quirk.

### Log-only (1)

- `plugin.rs:677` `!` deleted: controls whether the allowed-hosts warning is emitted at boot.
