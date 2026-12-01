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
| `opaque.rs:127` `&&`→`\|\|` | `backends::re_inserting_a_cached_token_evicts_nothing_else` (detected as a timeout under cargo-mutants' 120 s bound, not a plain failure) |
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
