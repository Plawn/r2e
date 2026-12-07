//! Plugin serve-path e2e (W4, Tasker #1365): each plugin's serve-time promise,
//! verified through the REAL path — `build_state()` → `prepare()` →
//! `run_with_listener()` on a bound socket, requests over the wire — and, for
//! plugins with a `<prefix>.enabled` gate, verified *absent* when disabled.
//!
//! The model is `examples/example-grpc/tests/grpc_serve.rs`: a plugin whose
//! promise is only kept in-process (`Router::oneshot`, `TestApp`) can still be
//! silently unwired at serve time.
//!
//! Process-global state: the Prometheus registry is a process-wide `OnceLock`,
//! shared by every `prometheus` test here (each asserts on its own route
//! label). "A disabled plugin never initializes it" needs a fresh process and
//! lives in the `serve_prometheus_disabled` target; the observability layer
//! contributes to the one-shot global subscriber and lives in
//! `serve_observability` / `serve_observability_disabled`.

#[path = "../support/mod.rs"]
mod support;

mod health;
mod oidc;
mod openapi;
mod prometheus;
mod scheduler;
mod static_files;
