# r2e-mcp — lot M1: auth subsystem

Scope: the OAuth 2.1 resource-server side of r2e-mcp. That covers
`auth/{basic,clients,discovery,error,extract,opaque,setup,shim,validator}.rs`,
plus the `auth` outcome the struct-identity service (`identity.rs`) stamps on
the request line. These paths decide who gets through and what is logged
when they don't. The survivors showed that several branches were never
asserted. Examples: the redirect-URI port wildcard, `allowed-scopes`
narrowing, the half-configured introspection client, the JWKS kid causes and
the IdP-outage 503.

Run: `cargo mutants -p r2e-mcp` (all features, as `.cargo/mutants.toml`) on
the 54 mutants of this scope that the 2026-12-01 baseline reported as missed.

| | Missed |
|---|---|
| Before | 54 |
| After | 3 |

All remaining mutants are classified below. None is a test gap, and no
production bug was found.

## Tests added

All in `r2e-mcp/tests/auth/` (target `auth`).

| Mutant(s) | Test |
|---|---|
| `identity.rs:365` `&&`→`\|\|`, delete `!` | `observability::a_service_identity_logs_auth_identity_only_for_a_resolved_caller` |
| `basic.rs:56` `\|\|`→`&&` (realm validation) | `basic::a_control_character_in_the_realm_is_a_boot_error` |
| `basic.rs:63/64/65` claim fields, `:65` delete `!` | `basic::the_basic_principal_carries_the_configured_claims` |
| `clients.rs:267` delete `!` (enforce-azp warning) | `observability::allowed_scopes_without_enforce_azp_warns_at_boot` |
| `clients.rs:307` delete `!` (allowed-scopes narrowing) | `clients::allowed_scopes_strip_a_grant_with_no_allowed_scope` |
| `discovery.rs:26` `*`→`+`, `:317` `>`→`==`/`>=`, `:322` `>`→`==`/`>=` | `discovery::a_metadata_document_of_exactly_the_bound_is_accepted`, `discovery::a_metadata_document_over_the_bound_is_refused` |
| `discovery.rs:229` delete `!` (fresh cache) | `discovery::fresh_primed_metadata_is_served_without_a_round_trip` |
| `error.rs:148` control-char guard | `layer::challenge_values_escape_quotes_and_drop_control_characters` |
| `error.rs:250/251` escape / quote guards | `endpoint::challenges_are_parsed_per_rfc_9110_before_completion` (2 new cases) |
| `extract.rs:80/84/88` `Identity` accessors (×7) | `identity::principal_identity_accessors_delegate_to_the_user` |
| `opaque.rs:127` `&&`→`\|\|` | `backends::re_inserting_a_cached_token_evicts_nothing_else` (a plain failure since d0f27ce9; it used to deadlock on failure, see below) |
| `opaque.rs:182/183` dead-slot prune | `backends::a_cancelled_flight_does_not_block_coalescing_at_the_cap` |
| `opaque.rs:194` flight-table hard bound | `backends::a_full_flight_table_validates_new_tokens_uncoalesced` |
| `opaque.rs:398` `<`→`<=` (exp inclusive) | `backends::introspection_accepts_a_token_expiring_this_second` |
| `setup.rs:319` `\|\|`→`&&` (confidential client) | `config::introspection_with_a_client_id_but_no_secret_is_a_boot_error` |
| `setup.rs:409` `!=`→`==` (audience-skip warning) | `observability::skipping_the_audience_warns_unless_userinfo_validates` |
| `setup.rs:650` delete `!` (registration path collision) | `shim::registration_may_take_the_authorize_path_when_no_redirect_shim_is_mounted` |
| `setup.rs:729` `==`→`!=` (dev CORS origins) | `config::default_cors_origins_add_localhost_only_under_dev` |
| `shim.rs:60` `clip`, `:68` `log_sample` (×5) | `observability::dcr_rejection_sample_is_the_first_three_uris_clipped` |
| `shim.rs:122` `>`→`>=`, `&&`→`\|\|` (port wildcard) | `shim::port_wildcard_requires_a_numeric_port_then_a_path` |
| `shim.rs:238` `&&`→`\|\|` (no-client-covers description) | `clients::a_redirect_no_client_covers_is_refused` (asserts the description) |
| `shim.rs:346/358/370` `==`→`!=` (metadata mirror) | `shim::mirror_appends_what_the_idp_lacks_next_to_what_it_has`, `shim::mirror_never_duplicates_what_the_idp_already_advertises` |
| `validator.rs:325/326/331` kid cause arms, `:343` outage guard | `observability::jwks_key_resolution_failures_log_their_cause` |

## Remaining (3)

### Equivalent (2)

- `opaque.rs:129` `entry.expires_at > now` → `>=`. This differs only when an
  entry expires on the exact `Instant` of the insert, which can't be produced
  or observed.
- `setup.rs:449` `&&`→`||` in `needs_opaque_client`. The only effect is that
  an OAuth HTTP client gets built when a pinned validator or a JWT backend
  with `discovery: off` never uses it. Building it cannot fail for the
  configuration it already accepted.

### Unreachable (1)

- `validator.rs:327` deleting the `MissingAuthHeader | InvalidAuthScheme`
  arm of `jwt_cause`. The validator receives a bare token string, and only
  r2e-security's header extractor produces these two kinds. The MCP layer
  parses the header itself and logs `malformed_header` before it calls the
  validator (`observability::each_rejection_logs_its_cause`). The arm only
  keeps the match total over a `#[non_exhaustive]` enum.

## Follow-up: flaky `re_inserting_a_cached_token_evicts_nothing_else` (2026-12-02)

The first version of this test went red once in CI on #191 (run
46763131756). Commit d0f27ce9 rewrote it. Two problems were understood and
fixed. One CI signature is still unexplained.

**Understood and fixed:**

- **Order-dependent setup.** The old test ran `join!(c, e, d, d)` and assumed
  the cache saw the inserts in the order the endpoint answered. `join!` can
  process e's response before c's. The first tok-d insert then evicts tok-e,
  and the final check fails with one extra request. This reproduced locally
  in about 5 % of runs. The new test caches tok-c and tok-e sequentially. It
  fills the flight table with tok-f and tok-g, which are polled exactly once
  and held. A per-connection `concurrent_endpoint` serves them so they block
  nothing.
- **Deadlock on failure.** `assert_eq!(log.lock().unwrap().len(), .., "{:?}",
  log.lock().unwrap())` keeps the operand's guard alive through the message,
  so a failure hung instead of panicking. That is why cargo-mutants reported
  the mutant as a timeout.
- **Trap: `rt::timeout(Duration::ZERO, fut)` is not "poll once".** The timer
  only fires on the next ~1 ms tick, which is long enough for a localhost
  validation to complete. Use `std::future::poll_fn` to poll exactly once.

**Unexplained: the CI failure itself.** CI failed on the precondition, not
on the final check. The endpoint logged only three requests (tok-c, tok-e,
tok-d), all four validations returned `Ok`, so the second tok-d was answered
without reaching the IdP. Reading `TokenCache::singleflight` does not show
how. Flight registration is synchronous on the first poll, and `join!` polls
c, e, d1, d2 in that order on its first pass (tokio 1.52.3 `Rotator` starts at
0). With c and e in flight, both tok-d should hit the hard bound and validate
alone. The only mechanism seen to produce this signature is c/e completing
before the d's are first polled (the `timeout(ZERO)` trap above), and the old
test did not use it.

**If it comes back:** the new test asserts the same precondition
(`requests_for(tok-d) == 2`, with the request log in the message), so the
signature would show up there. Check whether a flight can be freed or missed
before the hard bound is evaluated: log `flights.len()` and the
`strong_count` of each slot in `singleflight` at the moment a tok-d registers.
Loop the test on the CI runner, not locally: the sandbox proxy makes local
reqwest-to-localhost runs hang intermittently.

**Second occurrence (2026-12-03, run 46958720187).** CI failed
`a_full_flight_table_validates_new_tokens_uncoalesced`: `join!(a1, b1, b2,
a2)` at cap 1. The endpoint logged tok-a, tok-b, tok-a, and all four
validations returned `Ok`. tok-b coalesced and tok-a went out twice: the
mirror image of the expected log.

Both CI signatures match the result of flights registering in rotated order,
starting from the second future. For `(a1, b1, b2, a2)`: b registers, the
other b coalesces, and both a's hit the hard bound. For yesterday's
`(c, e, d1, d2)` at cap 2: e and d register, the other d coalesces, and c
validates alone, giving tok-c, tok-e, tok-d.

The code shows no way to get there:
- tokio 1.52.3 `join!` has no coop-budget check of its own, and `MaybeDone`
  has none either.
- `Rotator` starts at 0.
- Nothing awaits before registration in
  `validate` → `singleflight`.

It does not reproduce on macOS: 300 isolated runs passed, and so did 1200 in
a single process under CPU load.

Decision: tests that need a given flight to register first stop asserting
the order. `a_full_flight_table_validates_new_tokens_uncoalesced` now asserts
the shape: sorted counts `[1, 2]` and 3 requests in total. The hard-bound
mutant (opaque.rs:194) still gives `[1, 1]` and is killed (checked by hand).
The pre-existing `a_full_flight_table_keeps_the_live_flights` depends on the
same order but has never failed. Leave it as is, unless it goes red.

**Third occurrence (2026-12-04, runs 47352843999 and 47354291394).**
`re_inserting_a_cached_token_evicts_nothing_else` failed twice in a row on
CI, on the "polled once" precondition: the single poll of tok-f or tok-g came
back `Ready`. The test assumed that a validation polled once stays in flight,
but `concurrent_endpoint` answered it, so the flight could complete inside
that one poll. It does not reproduce on macOS (200 isolated runs).

Fix: the test now uses `holding_endpoint`. The endpoint logs requests for
tok-f and tok-g, never answers them and keeps the connection open, so both
flights stay registered no matter how the scheduler interleaves the tasks.
The precondition message now prints both poll outcomes. If an `Err` ever
shows up there, that points to a failure before the request is sent.

**Root cause (2026-12-04, run 47397459447).** Right after that fix,
`a_full_flight_table_validates_new_tokens_uncoalesced` failed with `[1, 1]`:
the endpoint logged one request for tok-a and one for tok-b. That shape
means tok-a's flight completed, was cached and freed its slot before tok-b
was first polled. All the CI signatures so far share one cause: under the
multi-thread test runtime, a validation against an endpoint that answers
immediately can finish inside its first poll. The "rotated order" and the
"second tok-d never reached the endpoint" signatures are consistent with
that cause.

Fix: the two flight-table tests that need tok-a to stay in flight
(`a_full_flight_table_validates_new_tokens_uncoalesced` and
`a_full_flight_table_keeps_the_live_flights`) now use `delayed_endpoint`,
which answers after 50 ms. The hard-bound mutant (opaque.rs:194) still
yields `[1, 1]`, so it is still killed.

**Fourth occurrence (2026-12-06, run 47670790278).** On PR #200,
`re_inserting_a_cached_token_evicts_nothing_else` logged a single tok-d
request: the "second tok-d never reached the endpoint" signature, from the
same cause. The holding endpoint answered tok-d at once, so the first tok-d
completed and cached tok-d inside the first pass of `join!`, and the second
one hit the cache. Fix: `holding_endpoint` now takes a delay too, and this
test uses the same 50 ms as the flight-table tests.
