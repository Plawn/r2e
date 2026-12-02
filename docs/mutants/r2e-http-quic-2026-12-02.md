# r2e-http — QUIC/HTTP3 surviving mutants, lot H2 (2026-12-02)

The 12 survivors of the 2026-12-01 re-measure that live in `quic.rs` (the
other 30 are lot H1, `r2e-http-2026-12-02.md`). Run with
`--test-package r2e-http,r2e-core --timeout 600`, all features.

| | Missed |
|---|---|
| 2026-12-01 re-measure | 12 |
| This PR | 0 |

## Tests added (all in `tests/quic.rs`)

| Mutant | Test |
|---|---|
| `quic.rs:35` `QuicError::source` → `None` | `quic_errors_expose_their_source` |
| `quic.rs:154` `*` → `+` (×2) in `DEFAULT_MAX_BODY_SIZE` | `the_body_limit_is_two_mebibytes` |
| `quic.rs:178` `serve_h3` → `Ok(())` | `serve_h3_reports_an_address_in_use` |
| `quic.rs:286` `>` → `>=` (Content-Length pre-check) | `a_content_length_at_the_limit_is_accepted` |
| `quic.rs:319` `+=` → `*=` (running body total) | `a_streamed_body_over_the_limit_is_rejected` |
| `quic.rs:320` `>` → `==` | `a_streamed_body_over_the_limit_is_rejected` (1 MB chunks, never exactly the limit) |
| `quic.rs:320` `>` → `>=` | `a_streamed_body_at_the_limit_is_accepted` |
| `quic.rs:393` `apply_alt_svc` → `Default::default()` | `alt_svc_is_added_to_every_response` |
| `quic.rs:452` `QuicEndpoint::close` → `()` | `closing_the_endpoint_stops_accepting_and_drains` (`accept()` yields `None`) |
| `quic.rs:457` `QuicEndpoint::wait_idle` → `()` | same (no open connection left after `wait_idle`) |
| `quic.rs:505` `QuicConnection::close` → `()` | `closing_a_connection_reaches_the_peer` (code and reason seen by the client) |

The streamed-body tests send no `content-length`, so only the running total
in `handle_h3_request` can reject them; the existing
`serve_h3_payload_too_large` covers the pre-check path only.

r2e-http now has no surviving mutant outside the compiled-out
`json.rs:68` (lot H1).
