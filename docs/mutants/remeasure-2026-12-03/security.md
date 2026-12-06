# r2e-security — lot S2

Baseline: run 46878474115 (2026-12-02), 10 missed + 1 timeout.

| | Missed | Timeouts |
|---|---|---|
| Before | 10 | 1 |
| After | 1 | 0 |

The one left is unreachable. No production bug was found.

Checked locally (the 11 baseline mutants plus the other keycloak mutants: 24 caught, 1 missed). CI verification: label `mutants:r2e-security`.

## Tests added

| Mutant(s) | Test |
|---|---|
| `keycloak.rs:95` `client_id` ×2, `:180` `includes_realm` ×2, `:185` `client_ids` ×3 | `keycloak::extractor_accessors_report_their_configuration` |
| `jwt.rs:43` `Value::subject` → `Some("xyzzy")` | `jwt::untyped_claims_with_an_empty_sub_are_refused` |
| `error.rs:115` the `MISSING_KID` arm of `kind` | `jwks::a_token_without_a_kid_is_refused_as_missing_kid` (JWKS-backed validator, token with no `kid`) |
| T `jwks.rs:508` `build_jwks_client` → `Ok(Default::default())` | `jwks::strict_client_rejects_http_targets`, now bounded at 5 s and asserting a scheme refusal (`is_builder`) |

Why the jwks.rs:508 mutant timed out: the existing test sent an HTTP request to
a listener that never answers. The strict client refuses that request before
connecting. A default client connects, and since it has no timeout it waits
forever. The test now bounds the request and asserts the error kind, so the
mutant fails in 5 s instead of hanging.

## Remaining (1)

### Unreachable (1)

- `jwt.rs:235`: deleting the `ErrorKind::InvalidSubject` arm of the
  claim-validation error mapping. jsonwebtoken only returns `InvalidSubject`
  when `Validation::sub` is set to an expected value, and
  `JwtClaimsValidator` never sets it: it only requires `sub` to be present
  (`set_required_spec_claims`). The empty-`sub` check comes afterwards
  through `JwtClaimSet::subject`. Without the arm, the error would fall to
  the catch-all `InvalidToken(e.to_string())`. That changes only the message,
  and only on a path that can't happen.
