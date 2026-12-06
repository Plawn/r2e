# Lot G1 — r2e-grpc

Baseline: run 46878474115 (2026-12-02).

| Crate | Before | After |
|---|---|---|
| r2e-grpc | 37 missed | 1 equivalent |

No production bug found.

Checked locally: every r2e-grpc mutant with
`--test-package r2e-grpc,example-grpc`. Result: 1 missed, 70 caught,
82 unviable.

CI verification uses the label `mutants:r2e-grpc`. The workflow now runs
r2e-grpc's mutants against example-grpc's tests too, with
`--test-package r2e-grpc,example-grpc`. r2e-grpc has no protos, so the
registration seam is only exercised there.

## Caught by example-grpc (17)

These need a generated tonic service. They were already caught by
example-grpc's tests: `grpc_test_client`, `grpc_reflection` and the config
check at registration. Before this lot the CI label never ran those tests.

- `lib.rs:246` `register_service_unchecked` → `Ok(())`, `:248` delete `!`
- `registry.rs:123` `snapshot` → `None`
- `registry.rs:199` `drain` → `None`
- `registry.rs:210` `current` (×4)
- `server.rs:341` `served_routes` (×4)

## Killed by new tests (19)

| Mutant(s) | Test |
|---|---|
| `status.rs:36–44`, 8 deleted match arms | `guard::the_kind_wins_over_a_non_default_status` |
| `multiplex.rs:231` guard `starts_with(b"-web")` → `true` | `multiplex::classify_leaves_everything_else_to_http` (`application/grpc-foo`) |
| `multiplex.rs:297/301` `RejectedBody` hints; `:348/356` `MultiplexBody` hints | `multiplex::every_arm_body_forwards_its_size_and_end_of_stream_hints` |
| `multiplex.rs:376` `default_cors` → `Default`; `:385` `*` → `+`, `/` (×4) | `multiplex::the_default_grpc_web_cors_policy` (feature `web`) |
| `identity.rs:153` `extract_claims` → `Ok(Default)` | `identity::the_identity_extractor_validates_the_bearer_token` |
| `service.rs:80` `file_descriptor_set` → `Some(…)` (×3) | example-grpc `grpc_test_client::a_service_without_a_descriptor_contributes_none_to_reflection` |

Why the earlier tests missed them:

- **`status.rs`**: a deleted arm falls back to `code_from_status(rejection.status)`.
  With the kind's default status, that gives the same code. The new test uses
  `Rejection::with_status` with a status whose fallback code differs.
- **`service.rs:80`**: the empty-set mutant only differs in the reflection
  warning ("no file descriptor set was registered"). The test captures it with
  an in-test `tracing::Subscriber`, set around the boot on a `current_thread`
  runtime.

## Remaining (1)

### Equivalent (1)

- `service.rs:104` `GrpcService::validate_config` → `vec![]`. The default body
  already returns `Vec::new()`. `#[grpc_routes]` always overrides it.
