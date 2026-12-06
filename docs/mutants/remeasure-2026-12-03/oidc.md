# r2e-oidc — lot S1

Scope: the embedded OAuth/JWT issuer. Baseline: run 46878474115
(2026-12-02), 47 missed, 0 timeouts.

| | Missed |
|---|---|
| Before | 47 |
| After (expected) | 4 |

The 4 left are equivalent. No production bug was found. Several
security-relevant branches were never asserted, though. The tests did not
cover a PKCE verifier of the wrong length or alphabet, a code redeemed by
another client or with another registered redirect, or a token signed with
the issuer key but with an empty `sub`.

CI verification: label `mutants:r2e-oidc`.

## Tests added

| Mutant(s) | Test |
|---|---|
| `authorization.rs:119/120` `valid_code_challenge` | `integration::authorize_rejects_a_malformed_code_challenge` |
| `authorization.rs:126/127` `valid_code_verifier`, `:133/138` `verify_s256`, `:142` `\|`→`&`/`^`, `handlers.rs:132` | `integration::pkce_rejects_a_wrong_or_malformed_verifier` (42-char verifier, `+` in the verifier, wrong verifier, and a challenge whose first two bytes differ by the same XOR mask) |
| `authorization.rs:39` `>`→`<`/`==` (code-store prune) | `integration::an_earlier_code_survives_issuing_a_later_one` |
| `authorization.rs:80` `>`→`<`/`==` (login-form prune) | `integration::an_earlier_login_form_survives_a_later_one` |
| `handlers.rs:128/129` code binding | `integration::an_authorization_code_is_bound_to_its_client_and_redirect` |
| `handlers.rs:665`, `error.rs:85`, `error.rs:103` | `integration::client_credentials_invalid_secret` (Basic challenge, `error_description`, empty id / empty secret) |
| `client.rs:263` `all_scopes` ×3 | `integration::authorization_code_pkce_is_discoverable_one_time_and_bound` (asserts `scopes_supported`) |
| `client.rs:87` | `config::redirect_uris_with_a_fragment_or_another_scheme_are_rejected` |
| `error.rs:107`, `token.rs:164/166` `has_scope` | `userinfo::userinfo_requires_the_openid_scope` |
| `token.rs:122` `subject` → `Some("xyzzy")` | `userinfo::a_token_without_a_subject_is_invalid` (signed with the fixture key; the mutant passes validation and fails later as "user not found", so the description tells them apart) |
| `config.rs:84` | `config::try_build_rejects_an_issuer_with_a_query_or_fragment` |
| `config.rs:152` ×3, `:158` | `config::base_path_slash_rules` |
| `lib.rs:126` | `config::try_build_rejects_zero_authorization_code_ttl` |
| `lib.rs:177` | `config::try_build_rejects_zero_credential_verifications` |
| `lib.rs:148` | `config::try_build_rejects_a_malformed_signing_key`, `jwks::a_configured_signing_key_survives_a_rebuild` |
| `lib.rs:138`, `lib.rs:218/221` delete `!` | `jwks::an_explicit_key_id_is_published` |
| `keys.rs:62` delete `!`, `keys.rs:87` `kid` ×2 | `jwks::key_pair_kid_is_the_explicit_one_unless_empty` |
| `store.rs:159` | `config::re_adding_a_user_with_a_new_subject_retires_the_old_one` |
| `store.rs:206` | `config::verify_password_needs_both_the_user_and_the_password` |

Support: `tests/fixtures/signing-key.pem`, a throwaway RSA-2048 PKCS#8 key
that is only used by tests. `jsonwebtoken` becomes a dev-dependency so a
test can sign a token with a malformed claim set.

## Remaining (4)

### Equivalent (4)

- `authorization.rs:39` and `:80`: `>` → `>=` in the `retain` prune of
  `AuthorizationCodeStore::issue` and `LoginFormStore::issue`.
- `authorization.rs:52` and `:93`: `>` → `>=` in `take` and `consume`.

All four differ only when an entry expires at exactly the `Instant` it is
compared to. Tests can neither produce nor observe that.
