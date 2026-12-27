# Changelog — r2e

All notable changes to `r2e` are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); the version is this
crate's own (pre-1.0: a breaking change bumps the minor, anything else the
patch).

Write entries under `[Unreleased]` in the PR that makes the change. A release
PR (`scripts/bump-version.sh`) turns that section into `[X.Y.Z] - date`, and
`.github/workflows/release.yml` publishes the crate, tags `r2e-vX.Y.Z` and
uses the section as the GitHub release notes.

Up to 0.6.0 the whole workspace was released in lockstep; that history lives
in the root [`CHANGELOG.md`](../CHANGELOG.md).

## [Unreleased]

## [0.17.0] - 2026-12-27

### Breaking

- Removed `security` from `r2e`'s `default` features (`default = ["yaml", "validation",
  "events", "utils"]`; CT-3). Services using JWT/JWKS authentication must enable
  `features = ["security"]` (or `"full"`). Applications without JWT no longer compile
  `jsonwebtoken`, `aws-lc-rs`, or `reqwest` by default.
- Added `yaml` and `validation` features (both enabled by default and included in
  `full`), forwarded to `r2e-core/yaml` and `r2e-core/validation`. Crates depending on
  `r2e` with `default-features = false` drop both `garde` and `serde_yaml` (`unsafe-libyaml`).
- Inherited from `r2e-core`: `ConfigValue` is now `#[non_exhaustive]` with a new
  `ConfigValue::Secret(SecretString)` variant, and `ConfigProvider::load` is now
  `async` (symmetric with `watch`).

### Added

- New optional `secrets` feature (with `secrets-http` and `secrets-infisical`,
  included in `full`) re-exporting the `r2e-secrets` crate (`r2e::r2e_secrets`,
  `r2e::secrets`, and `r2e::prelude::*`): generic `SecretFetcher` / `SecretCache` /
  `PollingSecretEngine`, reusable HTTP `TokenManager` / `HttpJsonSecretProvider`,
  and `InfisicalSecretProvider` (API v3 + Universal Auth / static token).
- Re-exported `SecretString`, `SecretProvider`, `SecretSource`, `SecretRef`,
  `SecretProviderContext`, `SecretWatchContext`, and `SecretUpdateSink` from
  `r2e-core`.

### Changed

- Built against `r2e-core` 0.14.0 — its breaking changes surface through this crate's re-exports (see [`r2e-core/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-core-v0.14.0/r2e-core/CHANGELOG.md)).
- Built against `r2e-macros` 0.16.0 — its breaking changes surface through this crate's re-exports (see [`r2e-macros/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-macros-v0.16.0/r2e-macros/CHANGELOG.md)).
- Built against `r2e-security` 0.15.0 — its breaking changes surface through this crate's re-exports (see [`r2e-security/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-security-v0.15.0/r2e-security/CHANGELOG.md)).
- Built against `r2e-grpc` 0.15.0 — its breaking changes surface through this crate's re-exports (see [`r2e-grpc/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-grpc-v0.15.0/r2e-grpc/CHANGELOG.md)).
- Built against `r2e-data-diesel` 0.14.0 — its breaking changes surface through this crate's re-exports (see [`r2e-data-diesel/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-data-diesel-v0.14.0/r2e-data/backends/diesel/CHANGELOG.md)).
- Built against `r2e-data-sqlx` 0.14.0 — its breaking changes surface through this crate's re-exports (see [`r2e-data-sqlx/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-data-sqlx-v0.14.0/r2e-data/backends/sqlx/CHANGELOG.md)).
- Built against `r2e-events` 0.14.0 — its breaking changes surface through this crate's re-exports (see [`r2e-events/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-events-v0.14.0/r2e-events/CHANGELOG.md)).
- Built against `r2e-events-iggy` 0.14.0 — its breaking changes surface through this crate's re-exports (see [`r2e-events-iggy/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-events-iggy-v0.14.0/r2e-events/backends/iggy/CHANGELOG.md)).
- Built against `r2e-events-kafka` 0.14.0 — its breaking changes surface through this crate's re-exports (see [`r2e-events-kafka/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-events-kafka-v0.14.0/r2e-events/backends/kafka/CHANGELOG.md)).
- Built against `r2e-events-pulsar` 0.14.0 — its breaking changes surface through this crate's re-exports (see [`r2e-events-pulsar/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-events-pulsar-v0.14.0/r2e-events/backends/pulsar/CHANGELOG.md)).
- Built against `r2e-events-rabbitmq` 0.14.0 — its breaking changes surface through this crate's re-exports (see [`r2e-events-rabbitmq/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-events-rabbitmq-v0.14.0/r2e-events/backends/rabbitmq/CHANGELOG.md)).
- Built against `r2e-executor` 0.14.0 — its breaking changes surface through this crate's re-exports (see [`r2e-executor/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-executor-v0.14.0/r2e-executor/CHANGELOG.md)).
- Built against `r2e-mcp` 0.17.0 — its breaking changes surface through this crate's re-exports (see [`r2e-mcp/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-mcp-v0.17.0/r2e-mcp/CHANGELOG.md)).
- Built against `r2e-observability` 0.14.0 — its breaking changes surface through this crate's re-exports (see [`r2e-observability/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-observability-v0.14.0/r2e-observability/CHANGELOG.md)).
- Built against `r2e-oidc` 0.15.0 — its breaking changes surface through this crate's re-exports (see [`r2e-oidc/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-oidc-v0.15.0/r2e-oidc/CHANGELOG.md)).
- Built against `r2e-openapi` 0.14.0 — its breaking changes surface through this crate's re-exports (see [`r2e-openapi/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-openapi-v0.14.0/r2e-openapi/CHANGELOG.md)).
- Built against `r2e-openfga` 0.14.0 — its breaking changes surface through this crate's re-exports (see [`r2e-openfga/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-openfga-v0.14.0/r2e-openfga/CHANGELOG.md)).
- Built against `r2e-prometheus` 0.14.0 — its breaking changes surface through this crate's re-exports (see [`r2e-prometheus/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-prometheus-v0.14.0/r2e-prometheus/CHANGELOG.md)).
- Built against `r2e-rate-limit` 0.14.0 — its breaking changes surface through this crate's re-exports (see [`r2e-rate-limit/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-rate-limit-v0.14.0/r2e-rate-limit/CHANGELOG.md)).
- Built against `r2e-scheduler` 0.14.0 — its breaking changes surface through this crate's re-exports (see [`r2e-scheduler/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-scheduler-v0.14.0/r2e-scheduler/CHANGELOG.md)).
- Built against `r2e-secrets` 0.2.0 — its breaking changes surface through this crate's re-exports (see [`r2e-secrets/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-secrets-v0.2.0/r2e-secrets/CHANGELOG.md)).
- Built against `r2e-static` 0.14.0 — its breaking changes surface through this crate's re-exports (see [`r2e-static/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-static-v0.14.0/r2e-static/CHANGELOG.md)).
- Built against `r2e-tenant` 0.14.0 — its breaking changes surface through this crate's re-exports (see [`r2e-tenant/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-tenant-v0.14.0/r2e-tenant/CHANGELOG.md)).
- Built against `r2e-utils` 0.14.0 — its breaking changes surface through this crate's re-exports (see [`r2e-utils/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-utils-v0.14.0/r2e-utils/CHANGELOG.md)).

## [0.16.0] - 2026-12-16

### Changed

- docs.rs pages now show the R2E logo and favicon.

### Changed

- Built against `r2e-macros` 0.15.0 — its breaking changes surface through this crate's re-exports (see [`r2e-macros/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-macros-v0.15.0/r2e-macros/CHANGELOG.md)).
- Built against `r2e-core` 0.13.0 — its breaking changes surface through this crate's re-exports (see [`r2e-core/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-core-v0.13.0/r2e-core/CHANGELOG.md)).
- Built against `r2e-executor` 0.13.0 — its breaking changes surface through this crate's re-exports (see [`r2e-executor/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-executor-v0.13.0/r2e-executor/CHANGELOG.md)).
- Built against `r2e-data-diesel` 0.13.0 — its breaking changes surface through this crate's re-exports (see [`r2e-data-diesel/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-data-diesel-v0.13.0/r2e-data/backends/diesel/CHANGELOG.md)).
- Built against `r2e-data-sqlx` 0.13.0 — its breaking changes surface through this crate's re-exports (see [`r2e-data-sqlx/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-data-sqlx-v0.13.0/r2e-data/backends/sqlx/CHANGELOG.md)).
- Built against `r2e-events` 0.13.0 — its breaking changes surface through this crate's re-exports (see [`r2e-events/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-events-v0.13.0/r2e-events/CHANGELOG.md)).
- Built against `r2e-events-iggy` 0.13.0 — its breaking changes surface through this crate's re-exports (see [`r2e-events-iggy/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-events-iggy-v0.13.0/r2e-events/backends/iggy/CHANGELOG.md)).
- Built against `r2e-events-kafka` 0.13.0 — its breaking changes surface through this crate's re-exports (see [`r2e-events-kafka/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-events-kafka-v0.13.0/r2e-events/backends/kafka/CHANGELOG.md)).
- Built against `r2e-events-pulsar` 0.13.0 — its breaking changes surface through this crate's re-exports (see [`r2e-events-pulsar/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-events-pulsar-v0.13.0/r2e-events/backends/pulsar/CHANGELOG.md)).
- Built against `r2e-events-rabbitmq` 0.13.0 — its breaking changes surface through this crate's re-exports (see [`r2e-events-rabbitmq/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-events-rabbitmq-v0.13.0/r2e-events/backends/rabbitmq/CHANGELOG.md)).
- Built against `r2e-grpc` 0.14.0 — its breaking changes surface through this crate's re-exports (see [`r2e-grpc/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-grpc-v0.14.0/r2e-grpc/CHANGELOG.md)).
- Built against `r2e-mcp` 0.16.0 — its breaking changes surface through this crate's re-exports (see [`r2e-mcp/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-mcp-v0.16.0/r2e-mcp/CHANGELOG.md)).
- Built against `r2e-observability` 0.13.0 — its breaking changes surface through this crate's re-exports (see [`r2e-observability/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-observability-v0.13.0/r2e-observability/CHANGELOG.md)).
- Built against `r2e-oidc` 0.14.0 — its breaking changes surface through this crate's re-exports (see [`r2e-oidc/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-oidc-v0.14.0/r2e-oidc/CHANGELOG.md)).
- Built against `r2e-openapi` 0.13.0 — its breaking changes surface through this crate's re-exports (see [`r2e-openapi/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-openapi-v0.13.0/r2e-openapi/CHANGELOG.md)).
- Built against `r2e-openfga` 0.13.0 — its breaking changes surface through this crate's re-exports (see [`r2e-openfga/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-openfga-v0.13.0/r2e-openfga/CHANGELOG.md)).
- Built against `r2e-prometheus` 0.13.0 — its breaking changes surface through this crate's re-exports (see [`r2e-prometheus/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-prometheus-v0.13.0/r2e-prometheus/CHANGELOG.md)).
- Built against `r2e-rate-limit` 0.13.0 — its breaking changes surface through this crate's re-exports (see [`r2e-rate-limit/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-rate-limit-v0.13.0/r2e-rate-limit/CHANGELOG.md)).
- Built against `r2e-scheduler` 0.13.0 — its breaking changes surface through this crate's re-exports (see [`r2e-scheduler/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-scheduler-v0.13.0/r2e-scheduler/CHANGELOG.md)).
- Built against `r2e-security` 0.14.0 — its breaking changes surface through this crate's re-exports (see [`r2e-security/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-security-v0.14.0/r2e-security/CHANGELOG.md)).
- Built against `r2e-static` 0.13.0 — its breaking changes surface through this crate's re-exports (see [`r2e-static/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-static-v0.13.0/r2e-static/CHANGELOG.md)).
- Built against `r2e-tenant` 0.13.0 — its breaking changes surface through this crate's re-exports (see [`r2e-tenant/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-tenant-v0.13.0/r2e-tenant/CHANGELOG.md)).
- Built against `r2e-utils` 0.13.0 — its breaking changes surface through this crate's re-exports (see [`r2e-utils/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-utils-v0.13.0/r2e-utils/CHANGELOG.md)).

## [0.15.1] - 2026-11-29

### Changed

- Crate README refreshed in the documentation audit (#171). No code change.

## [0.15.0] - 2026-11-24

### Breaking

- MCP (`mcp`): `IntoResourceResult::into_resource_result` and `ResourceFuture`
  yield a `ReadResourceResult` instead of `Vec<ResourceContents>` (#1474).
  Resource methods are unaffected; a hand-written impl wraps its contents in
  `ReadResourceResult::new(..)`.
- Re-exported `r2e-core` 0.12.0 — DI requirement groups: the builder's
  requirement list holds one group per registration (`TCons<Deps, R>`),
  checked at `build_state()` with `AllGroupsSatisfied` against a
  `ProvisionIndex`. Fluent chains are unaffected; a generic helper that spells
  out the bounds drops `R: TAppend<..>` (use `Pl::Required: PushRequired<R>`
  for `.plugin()`, the `Registered` / `WithPluginInstalled` result aliases)
  and bounds `build_state` with `P: BuildHList + ProvisionIndex`,
  `R: AllGroupsSatisfied<P::Index, W>`. Migration guide:
  [`docs/migration/di-provision-index.md`](../docs/migration/di-provision-index.md).

### Added

- MCP (`mcp`): a resource sets `ttlMs` and `cacheScope` on the
  `resources/read` result — declared (`#[resource(ttl = "30s", cache_scope =
  "private")]`), computed per read (`ResourceRead::new(body).ttl(..)
  .cache_scope(..)`, in the prelude) or as a whole `ReadResourceResult`; and
  `WithMeta::new(value, meta!({..}))` (in the prelude) sets `_meta` on a
  tool, resource or prompt result (#1474).
- WebSockets (`ws`): `#[ws("/path", max_message_size = .., max_frame_size =
  ..)]` bounds what a session reads, from a `usize` expression or a
  `&self -> usize` method (a config-driven bound); an oversized message closes
  the connection without being buffered in full (#1469).

### Changed

- Built against `r2e-core` 0.12.0 — its breaking changes surface through this crate's re-exports (see [`r2e-core/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-core-v0.12.0/r2e-core/CHANGELOG.md)).
- Built against `r2e-macros` 0.13.0 — its breaking changes surface through this crate's re-exports (see [`r2e-macros/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-macros-v0.13.0/r2e-macros/CHANGELOG.md)).
- Built against `r2e-mcp` 0.15.0 — its breaking changes surface through this crate's re-exports (see [`r2e-mcp/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-mcp-v0.15.0/r2e-mcp/CHANGELOG.md)).
- Built against `r2e-data-diesel` 0.12.0 — its breaking changes surface through this crate's re-exports (see [`r2e-data-diesel/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-data-diesel-v0.12.0/r2e-data/backends/diesel/CHANGELOG.md)).
- Built against `r2e-data-sqlx` 0.12.0 — its breaking changes surface through this crate's re-exports (see [`r2e-data-sqlx/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-data-sqlx-v0.12.0/r2e-data/backends/sqlx/CHANGELOG.md)).
- Built against `r2e-events` 0.12.0 — its breaking changes surface through this crate's re-exports (see [`r2e-events/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-events-v0.12.0/r2e-events/CHANGELOG.md)).
- Built against `r2e-events-iggy` 0.12.0 — its breaking changes surface through this crate's re-exports (see [`r2e-events-iggy/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-events-iggy-v0.12.0/r2e-events/backends/iggy/CHANGELOG.md)).
- Built against `r2e-events-kafka` 0.12.0 — its breaking changes surface through this crate's re-exports (see [`r2e-events-kafka/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-events-kafka-v0.12.0/r2e-events/backends/kafka/CHANGELOG.md)).
- Built against `r2e-events-pulsar` 0.12.0 — its breaking changes surface through this crate's re-exports (see [`r2e-events-pulsar/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-events-pulsar-v0.12.0/r2e-events/backends/pulsar/CHANGELOG.md)).
- Built against `r2e-events-rabbitmq` 0.12.0 — its breaking changes surface through this crate's re-exports (see [`r2e-events-rabbitmq/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-events-rabbitmq-v0.12.0/r2e-events/backends/rabbitmq/CHANGELOG.md)).
- Built against `r2e-executor` 0.12.0 — its breaking changes surface through this crate's re-exports (see [`r2e-executor/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-executor-v0.12.0/r2e-executor/CHANGELOG.md)).
- Built against `r2e-grpc` 0.13.0 — its breaking changes surface through this crate's re-exports (see [`r2e-grpc/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-grpc-v0.13.0/r2e-grpc/CHANGELOG.md)).
- Built against `r2e-observability` 0.12.0 — its breaking changes surface through this crate's re-exports (see [`r2e-observability/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-observability-v0.12.0/r2e-observability/CHANGELOG.md)).
- Built against `r2e-oidc` 0.13.0 — its breaking changes surface through this crate's re-exports (see [`r2e-oidc/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-oidc-v0.13.0/r2e-oidc/CHANGELOG.md)).
- Built against `r2e-openapi` 0.12.0 — its breaking changes surface through this crate's re-exports (see [`r2e-openapi/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-openapi-v0.12.0/r2e-openapi/CHANGELOG.md)).
- Built against `r2e-openfga` 0.12.0 — its breaking changes surface through this crate's re-exports (see [`r2e-openfga/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-openfga-v0.12.0/r2e-openfga/CHANGELOG.md)).
- Built against `r2e-prometheus` 0.12.0 — its breaking changes surface through this crate's re-exports (see [`r2e-prometheus/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-prometheus-v0.12.0/r2e-prometheus/CHANGELOG.md)).
- Built against `r2e-rate-limit` 0.12.0 — its breaking changes surface through this crate's re-exports (see [`r2e-rate-limit/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-rate-limit-v0.12.0/r2e-rate-limit/CHANGELOG.md)).
- Built against `r2e-scheduler` 0.12.0 — its breaking changes surface through this crate's re-exports (see [`r2e-scheduler/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-scheduler-v0.12.0/r2e-scheduler/CHANGELOG.md)).
- Built against `r2e-security` 0.13.0 — its breaking changes surface through this crate's re-exports (see [`r2e-security/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-security-v0.13.0/r2e-security/CHANGELOG.md)).
- Built against `r2e-static` 0.12.0 — its breaking changes surface through this crate's re-exports (see [`r2e-static/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-static-v0.12.0/r2e-static/CHANGELOG.md)).
- Built against `r2e-tenant` 0.12.0 — its breaking changes surface through this crate's re-exports (see [`r2e-tenant/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-tenant-v0.12.0/r2e-tenant/CHANGELOG.md)).
- Built against `r2e-utils` 0.12.0 — its breaking changes surface through this crate's re-exports (see [`r2e-utils/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-utils-v0.12.0/r2e-utils/CHANGELOG.md)).

## [0.14.0] - 2026-11-22

### Added

- WebSockets (`ws`): `#[ws("/path", protocols = [..])]` negotiates a
  subprotocol, read with `WsStream::protocol()`;
  `web::ws::requested_protocols` reads the client's offer from a guard, before
  the upgrade (#1447).
- MCP (`mcp`): extension JSON-RPC methods (`#[method]`,
  `McpServer::with_extension`), groups on dynamic members and a per-request
  `McpViewFilter`; `mcp-loopback`: typed request extensions on loopback
  sessions (#1444, #1445, #1446) — see the `r2e-mcp` changelog. The prelude
  gains `method`, `MethodCall`, `McpMember`, `McpView`, `McpViewFilter`.

- Feature `scheduler-testing` (`scheduler` + `r2e-scheduler/testing`):
  `app.scheduler().run("job").await` fires a `#[scheduled]` job from a test.
  Dev-graph only — enable it from `[dev-dependencies]`.
- `#[r2e::test(app = MyApp, resources(Db))]` / `#[r2e::test_suite(...)]` — see
  `r2e-macros`' and `r2e-test`'s changelogs.

### Changed

- Built against `r2e-core` 0.11.0 — its breaking changes surface through this crate's re-exports (see [`r2e-core/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-core-v0.11.0/r2e-core/CHANGELOG.md)).
- Built against `r2e-macros` 0.12.0 — its breaking changes surface through this crate's re-exports (see [`r2e-macros/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-macros-v0.12.0/r2e-macros/CHANGELOG.md)).
- Built against `r2e-data-diesel` 0.11.0 — its breaking changes surface through this crate's re-exports (see [`r2e-data-diesel/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-data-diesel-v0.11.0/r2e-data/backends/diesel/CHANGELOG.md)).
- Built against `r2e-data-sqlx` 0.11.0 — its breaking changes surface through this crate's re-exports (see [`r2e-data-sqlx/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-data-sqlx-v0.11.0/r2e-data/backends/sqlx/CHANGELOG.md)).
- Built against `r2e-events` 0.11.0 — its breaking changes surface through this crate's re-exports (see [`r2e-events/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-events-v0.11.0/r2e-events/CHANGELOG.md)).
- Built against `r2e-events-iggy` 0.11.0 — its breaking changes surface through this crate's re-exports (see [`r2e-events-iggy/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-events-iggy-v0.11.0/r2e-events/backends/iggy/CHANGELOG.md)).
- Built against `r2e-events-kafka` 0.11.0 — its breaking changes surface through this crate's re-exports (see [`r2e-events-kafka/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-events-kafka-v0.11.0/r2e-events/backends/kafka/CHANGELOG.md)).
- Built against `r2e-events-pulsar` 0.11.0 — its breaking changes surface through this crate's re-exports (see [`r2e-events-pulsar/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-events-pulsar-v0.11.0/r2e-events/backends/pulsar/CHANGELOG.md)).
- Built against `r2e-events-rabbitmq` 0.11.0 — its breaking changes surface through this crate's re-exports (see [`r2e-events-rabbitmq/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-events-rabbitmq-v0.11.0/r2e-events/backends/rabbitmq/CHANGELOG.md)).
- Built against `r2e-executor` 0.11.0 — its breaking changes surface through this crate's re-exports (see [`r2e-executor/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-executor-v0.11.0/r2e-executor/CHANGELOG.md)).
- Built against `r2e-grpc` 0.12.0 — its breaking changes surface through this crate's re-exports (see [`r2e-grpc/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-grpc-v0.12.0/r2e-grpc/CHANGELOG.md)).
- Built against `r2e-mcp` 0.14.0 — its breaking changes surface through this crate's re-exports (see [`r2e-mcp/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-mcp-v0.14.0/r2e-mcp/CHANGELOG.md)).
- Built against `r2e-observability` 0.11.0 — its breaking changes surface through this crate's re-exports (see [`r2e-observability/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-observability-v0.11.0/r2e-observability/CHANGELOG.md)).
- Built against `r2e-oidc` 0.12.0 — its breaking changes surface through this crate's re-exports (see [`r2e-oidc/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-oidc-v0.12.0/r2e-oidc/CHANGELOG.md)).
- Built against `r2e-openapi` 0.11.0 — its breaking changes surface through this crate's re-exports (see [`r2e-openapi/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-openapi-v0.11.0/r2e-openapi/CHANGELOG.md)).
- Built against `r2e-openfga` 0.11.0 — its breaking changes surface through this crate's re-exports (see [`r2e-openfga/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-openfga-v0.11.0/r2e-openfga/CHANGELOG.md)).
- Built against `r2e-prometheus` 0.11.0 — its breaking changes surface through this crate's re-exports (see [`r2e-prometheus/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-prometheus-v0.11.0/r2e-prometheus/CHANGELOG.md)).
- Built against `r2e-rate-limit` 0.11.0 — its breaking changes surface through this crate's re-exports (see [`r2e-rate-limit/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-rate-limit-v0.11.0/r2e-rate-limit/CHANGELOG.md)).
- Built against `r2e-scheduler` 0.11.0 — its breaking changes surface through this crate's re-exports (see [`r2e-scheduler/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-scheduler-v0.11.0/r2e-scheduler/CHANGELOG.md)).
- Built against `r2e-security` 0.12.0 — its breaking changes surface through this crate's re-exports (see [`r2e-security/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-security-v0.12.0/r2e-security/CHANGELOG.md)).
- Built against `r2e-static` 0.11.0 — its breaking changes surface through this crate's re-exports (see [`r2e-static/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-static-v0.11.0/r2e-static/CHANGELOG.md)).
- Built against `r2e-tenant` 0.11.0 — its breaking changes surface through this crate's re-exports (see [`r2e-tenant/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-tenant-v0.11.0/r2e-tenant/CHANGELOG.md)).
- Built against `r2e-utils` 0.11.0 — its breaking changes surface through this crate's re-exports (see [`r2e-utils/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-utils-v0.11.0/r2e-utils/CHANGELOG.md)).

## [0.13.0] - 2026-11-17

### Breaking

- `mcp`: `McpClient::elicit` takes a key before the message
  (`client.elicit::<T>("confirm", "Really?")`) and `ElicitError` gains
  `InputRequired` — see `r2e-mcp`'s changelog. Elicitation now reaches
  sessionless 2026-07-28 clients once `mcp.request-state-key` is set.

### Changed

- Built against `r2e-mcp` 0.13.0 — its breaking changes surface through this crate's re-exports (see [`r2e-mcp/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-mcp-v0.13.0/r2e-mcp/CHANGELOG.md)).

## [0.12.0] - 2026-11-10

### Breaking

- Re-exported `r2e-core` 0.10.0 — layer bands (#1299): an HTTP layer's
  position is decided by its `LayerSlot` (`Trace`, `Metrics`, `Cors`, `Auth`,
  `App`, outer to inner), no longer by the `.plugin(..)` order. Nothing stops
  compiling but stacks change: `with_layer` / `with_layer_fn` are now the
  innermost band, so a hand-built CORS layer must move to
  `with_layer_in(LayerSlot::Cors, ..)`. Migration guide:
  [`docs/migration/layer-slots.md`](../docs/migration/layer-slots.md).
- Re-exported `r2e-security` 0.11.0 (#1173): `extract_jwt_claims*` /
  `extract_jwt_identity` return `Rejection`, identity extractors declare
  `type Rejection = Rejection` (see `r2e-security/CHANGELOG.md`).

### Added

- `Cors::new()` reads the `cors.*` section and `OpenApiPlugin::default()` the
  `openapi.*` section (#1288, see `r2e-core` / `r2e-openapi` changelogs);
  `r2e::http::layers::{validate_origin, origin_allowed, allow_origins}` share
  the origin grammar with r2e-mcp.
- `Layered<C>` + derived `ConfigProperties::overlay` (#1291): one builder >
  file > preset precedence type for config-driven plugins; `preset(..)` on
  `Cors`, `McpServer`, `Prometheus` and `MetricsFacade`.
- `with_request` / `with_request_state` (#1290): the traced request's span and
  `MakeRequestSpan` state from anywhere under the request.
- `#[scheduled(schedule = "method")]` (#1181): the cadence comes from a sync
  `&self -> ScheduleConfig` method of the bean or controller.
- Feature `mcp-loopback` (= `mcp` + `r2e-mcp/loopback`, #1076): in-process
  MCP sessions on the mounted endpoint through the `McpLoopback` bean
  (`docs/features/25-mcp.md` § Transports, `llm/mcp-server.md`).

### Fixed

- `AuthenticatedUser` 401s carry `WWW-Authenticate` again (RFC 6750 §3),
  through error-envelope projection, gRPC metadata and MCP (#1173).

### Changed

- Built against `r2e-core` 0.10.0 — its breaking changes surface through this crate's re-exports (see [`r2e-core/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-core-v0.10.0/r2e-core/CHANGELOG.md)).
- Built against `r2e-macros` 0.11.0 — its breaking changes surface through this crate's re-exports (see [`r2e-macros/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-macros-v0.11.0/r2e-macros/CHANGELOG.md)).
- Built against `r2e-security` 0.11.0 — its breaking changes surface through this crate's re-exports (see [`r2e-security/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-security-v0.11.0/r2e-security/CHANGELOG.md)).
- Built against `r2e-data-diesel` 0.10.0 — its breaking changes surface through this crate's re-exports (see [`r2e-data-diesel/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-data-diesel-v0.10.0/r2e-data/backends/diesel/CHANGELOG.md)).
- Built against `r2e-data-sqlx` 0.10.0 — its breaking changes surface through this crate's re-exports (see [`r2e-data-sqlx/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-data-sqlx-v0.10.0/r2e-data/backends/sqlx/CHANGELOG.md)).
- Built against `r2e-events` 0.10.0 — its breaking changes surface through this crate's re-exports (see [`r2e-events/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-events-v0.10.0/r2e-events/CHANGELOG.md)).
- Built against `r2e-events-iggy` 0.10.0 — its breaking changes surface through this crate's re-exports (see [`r2e-events-iggy/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-events-iggy-v0.10.0/r2e-events/backends/iggy/CHANGELOG.md)).
- Built against `r2e-events-kafka` 0.10.0 — its breaking changes surface through this crate's re-exports (see [`r2e-events-kafka/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-events-kafka-v0.10.0/r2e-events/backends/kafka/CHANGELOG.md)).
- Built against `r2e-events-pulsar` 0.10.0 — its breaking changes surface through this crate's re-exports (see [`r2e-events-pulsar/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-events-pulsar-v0.10.0/r2e-events/backends/pulsar/CHANGELOG.md)).
- Built against `r2e-events-rabbitmq` 0.10.0 — its breaking changes surface through this crate's re-exports (see [`r2e-events-rabbitmq/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-events-rabbitmq-v0.10.0/r2e-events/backends/rabbitmq/CHANGELOG.md)).
- Built against `r2e-executor` 0.10.0 — its breaking changes surface through this crate's re-exports (see [`r2e-executor/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-executor-v0.10.0/r2e-executor/CHANGELOG.md)).
- Built against `r2e-grpc` 0.11.0 — its breaking changes surface through this crate's re-exports (see [`r2e-grpc/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-grpc-v0.11.0/r2e-grpc/CHANGELOG.md)).
- Built against `r2e-mcp` 0.12.0 — its breaking changes surface through this crate's re-exports (see [`r2e-mcp/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-mcp-v0.12.0/r2e-mcp/CHANGELOG.md)).
- Built against `r2e-observability` 0.10.0 — its breaking changes surface through this crate's re-exports (see [`r2e-observability/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-observability-v0.10.0/r2e-observability/CHANGELOG.md)).
- Built against `r2e-oidc` 0.11.0 — its breaking changes surface through this crate's re-exports (see [`r2e-oidc/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-oidc-v0.11.0/r2e-oidc/CHANGELOG.md)).
- Built against `r2e-openapi` 0.10.0 — its breaking changes surface through this crate's re-exports (see [`r2e-openapi/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-openapi-v0.10.0/r2e-openapi/CHANGELOG.md)).
- Built against `r2e-openfga` 0.10.0 — its breaking changes surface through this crate's re-exports (see [`r2e-openfga/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-openfga-v0.10.0/r2e-openfga/CHANGELOG.md)).
- Built against `r2e-prometheus` 0.10.0 — its breaking changes surface through this crate's re-exports (see [`r2e-prometheus/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-prometheus-v0.10.0/r2e-prometheus/CHANGELOG.md)).
- Built against `r2e-rate-limit` 0.10.0 — its breaking changes surface through this crate's re-exports (see [`r2e-rate-limit/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-rate-limit-v0.10.0/r2e-rate-limit/CHANGELOG.md)).
- Built against `r2e-scheduler` 0.10.0 — its breaking changes surface through this crate's re-exports (see [`r2e-scheduler/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-scheduler-v0.10.0/r2e-scheduler/CHANGELOG.md)).
- Built against `r2e-static` 0.10.0 — its breaking changes surface through this crate's re-exports (see [`r2e-static/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-static-v0.10.0/r2e-static/CHANGELOG.md)).
- Built against `r2e-tenant` 0.10.0 — its breaking changes surface through this crate's re-exports (see [`r2e-tenant/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-tenant-v0.10.0/r2e-tenant/CHANGELOG.md)).
- Built against `r2e-utils` 0.10.0 — its breaking changes surface through this crate's re-exports (see [`r2e-utils/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-utils-v0.10.0/r2e-utils/CHANGELOG.md)).

## [0.11.0] - 2026-11-04

### Breaking

- `#[routes]` serves MCP members (#1215, via `r2e-macros` / `r2e-mcp`): an
  impl whose methods carry `#[tool]` / `#[resource]` / `#[prompt]` /
  `#[completion]` is an `McpService`. One type exposes one port — an MCP
  member next to an HTTP route in the same impl is a compile error; write one
  adapter type per port over the shared beans. `#[mcp_routes]` is removed
  (no alias): rename it to `#[routes]`, same arguments and members. See
  `docs/features/25-mcp.md` § One port per type.

- gRPC identity (#1213, via `r2e-grpc` / `r2e-security` / `r2e-macros`):
  `GrpcIdentity` and `JwtIdentitySpec` are removed, gRPC `#[inject(identity)]`
  uses the HTTP extractor contract, `GrpcService` is `GrpcService<S, W>`, and
  `#[grpc_routes]` services accept struct-level `#[inject(identity)]` /
  `#[inject(request)]` fields. Migration: `docs/migration/grpc-identity.md`.

### Changed

- Built against `r2e-grpc` 0.10.0 — its breaking changes surface through this crate's re-exports (see [`r2e-grpc/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-grpc-v0.10.0/r2e-grpc/CHANGELOG.md)).
- Built against `r2e-security` 0.10.0 — its breaking changes surface through this crate's re-exports (see [`r2e-security/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-security-v0.10.0/r2e-security/CHANGELOG.md)).
- Built against `r2e-macros` 0.10.0 — its breaking changes surface through this crate's re-exports (see [`r2e-macros/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-macros-v0.10.0/r2e-macros/CHANGELOG.md)).
- Built against `r2e-mcp` 0.11.0 — its breaking changes surface through this crate's re-exports (see [`r2e-mcp/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-mcp-v0.11.0/r2e-mcp/CHANGELOG.md)).

## [0.10.0] - 2026-10-31

### Breaking

- One tracing path: the subscriber is installed by `build_state()` from the
  `tracing:` section plus the layers contributed with `.tracing_layer(..)`
  (r2e-core). `app_main!(App, tracing = …)` and `launch!(App, tracing = …)`
  are compile errors naming the migration page; `launch!` captures the boot
  logs before `App::setup` (under `dev-reload`, once, outside the patch
  loop). The `r2e-macros` `tracing = …` argument removal and every `r2e-core`
  tracing removal reach apps through this facade. Migration:
  `docs/migration/tracing-single-path.md`.

### Changed

- Built against `r2e-core` 0.9.0 — its breaking changes surface through this crate's re-exports (see [`r2e-core/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-core-v0.9.0/r2e-core/CHANGELOG.md)).
- Built against `r2e-macros` 0.9.0 — its breaking changes surface through this crate's re-exports (see [`r2e-macros/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-macros-v0.9.0/r2e-macros/CHANGELOG.md)).
- Built against `r2e-data-diesel` 0.9.0 — its breaking changes surface through this crate's re-exports (see [`r2e-data-diesel/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-data-diesel-v0.9.0/r2e-data/backends/diesel/CHANGELOG.md)).
- Built against `r2e-data-sqlx` 0.9.0 — its breaking changes surface through this crate's re-exports (see [`r2e-data-sqlx/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-data-sqlx-v0.9.0/r2e-data/backends/sqlx/CHANGELOG.md)).
- Built against `r2e-events` 0.9.0 — its breaking changes surface through this crate's re-exports (see [`r2e-events/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-events-v0.9.0/r2e-events/CHANGELOG.md)).
- Built against `r2e-events-iggy` 0.9.0 — its breaking changes surface through this crate's re-exports (see [`r2e-events-iggy/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-events-iggy-v0.9.0/r2e-events/backends/iggy/CHANGELOG.md)).
- Built against `r2e-events-kafka` 0.9.0 — its breaking changes surface through this crate's re-exports (see [`r2e-events-kafka/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-events-kafka-v0.9.0/r2e-events/backends/kafka/CHANGELOG.md)).
- Built against `r2e-events-pulsar` 0.9.0 — its breaking changes surface through this crate's re-exports (see [`r2e-events-pulsar/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-events-pulsar-v0.9.0/r2e-events/backends/pulsar/CHANGELOG.md)).
- Built against `r2e-events-rabbitmq` 0.9.0 — its breaking changes surface through this crate's re-exports (see [`r2e-events-rabbitmq/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-events-rabbitmq-v0.9.0/r2e-events/backends/rabbitmq/CHANGELOG.md)).
- Built against `r2e-executor` 0.9.0 — its breaking changes surface through this crate's re-exports (see [`r2e-executor/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-executor-v0.9.0/r2e-executor/CHANGELOG.md)).
- Built against `r2e-grpc` 0.9.0 — its breaking changes surface through this crate's re-exports (see [`r2e-grpc/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-grpc-v0.9.0/r2e-grpc/CHANGELOG.md)).
- Built against `r2e-mcp` 0.10.0 — its breaking changes surface through this crate's re-exports (see [`r2e-mcp/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-mcp-v0.10.0/r2e-mcp/CHANGELOG.md)).
- Built against `r2e-observability` 0.9.0 — its breaking changes surface through this crate's re-exports (see [`r2e-observability/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-observability-v0.9.0/r2e-observability/CHANGELOG.md)).
- Built against `r2e-oidc` 0.9.0 — its breaking changes surface through this crate's re-exports (see [`r2e-oidc/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-oidc-v0.9.0/r2e-oidc/CHANGELOG.md)).
- Built against `r2e-openapi` 0.9.0 — its breaking changes surface through this crate's re-exports (see [`r2e-openapi/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-openapi-v0.9.0/r2e-openapi/CHANGELOG.md)).
- Built against `r2e-openfga` 0.9.0 — its breaking changes surface through this crate's re-exports (see [`r2e-openfga/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-openfga-v0.9.0/r2e-openfga/CHANGELOG.md)).
- Built against `r2e-prometheus` 0.9.0 — its breaking changes surface through this crate's re-exports (see [`r2e-prometheus/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-prometheus-v0.9.0/r2e-prometheus/CHANGELOG.md)).
- Built against `r2e-rate-limit` 0.9.0 — its breaking changes surface through this crate's re-exports (see [`r2e-rate-limit/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-rate-limit-v0.9.0/r2e-rate-limit/CHANGELOG.md)).
- Built against `r2e-scheduler` 0.9.0 — its breaking changes surface through this crate's re-exports (see [`r2e-scheduler/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-scheduler-v0.9.0/r2e-scheduler/CHANGELOG.md)).
- Built against `r2e-security` 0.9.0 — its breaking changes surface through this crate's re-exports (see [`r2e-security/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-security-v0.9.0/r2e-security/CHANGELOG.md)).
- Built against `r2e-static` 0.9.0 — its breaking changes surface through this crate's re-exports (see [`r2e-static/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-static-v0.9.0/r2e-static/CHANGELOG.md)).
- Built against `r2e-tenant` 0.9.0 — its breaking changes surface through this crate's re-exports (see [`r2e-tenant/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-tenant-v0.9.0/r2e-tenant/CHANGELOG.md)).
- Built against `r2e-utils` 0.9.0 — its breaking changes surface through this crate's re-exports (see [`r2e-utils/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-utils-v0.9.0/r2e-utils/CHANGELOG.md)).

## [0.9.0] - 2026-10-25

### Changed

- Built against the `Routes` newtype of `r2e-core` / `r2e-http` (breaking
  there: `docs/migration/routes-newtype.md`); this crate's own API is
  unchanged.

- Built against `r2e-core` 0.8.0 — its breaking changes surface through this crate's re-exports (see [`r2e-core/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-core-v0.8.0/r2e-core/CHANGELOG.md)).
- Built against `r2e-macros` 0.8.0 — its breaking changes surface through this crate's re-exports (see [`r2e-macros/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-macros-v0.8.0/r2e-macros/CHANGELOG.md)).
- Built against `r2e-static` 0.8.0 — its breaking changes surface through this crate's re-exports (see [`r2e-static/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-static-v0.8.0/r2e-static/CHANGELOG.md)).
- Built against `r2e-data-diesel` 0.8.0 — its breaking changes surface through this crate's re-exports (see [`r2e-data-diesel/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-data-diesel-v0.8.0/r2e-data/backends/diesel/CHANGELOG.md)).
- Built against `r2e-data-sqlx` 0.8.0 — its breaking changes surface through this crate's re-exports (see [`r2e-data-sqlx/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-data-sqlx-v0.8.0/r2e-data/backends/sqlx/CHANGELOG.md)).
- Built against `r2e-events` 0.8.0 — its breaking changes surface through this crate's re-exports (see [`r2e-events/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-events-v0.8.0/r2e-events/CHANGELOG.md)).
- Built against `r2e-events-iggy` 0.8.0 — its breaking changes surface through this crate's re-exports (see [`r2e-events-iggy/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-events-iggy-v0.8.0/r2e-events/backends/iggy/CHANGELOG.md)).
- Built against `r2e-events-kafka` 0.8.0 — its breaking changes surface through this crate's re-exports (see [`r2e-events-kafka/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-events-kafka-v0.8.0/r2e-events/backends/kafka/CHANGELOG.md)).
- Built against `r2e-events-pulsar` 0.8.0 — its breaking changes surface through this crate's re-exports (see [`r2e-events-pulsar/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-events-pulsar-v0.8.0/r2e-events/backends/pulsar/CHANGELOG.md)).
- Built against `r2e-events-rabbitmq` 0.8.0 — its breaking changes surface through this crate's re-exports (see [`r2e-events-rabbitmq/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-events-rabbitmq-v0.8.0/r2e-events/backends/rabbitmq/CHANGELOG.md)).
- Built against `r2e-executor` 0.8.0 — its breaking changes surface through this crate's re-exports (see [`r2e-executor/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-executor-v0.8.0/r2e-executor/CHANGELOG.md)).
- Built against `r2e-grpc` 0.8.0 — its breaking changes surface through this crate's re-exports (see [`r2e-grpc/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-grpc-v0.8.0/r2e-grpc/CHANGELOG.md)).
- Built against `r2e-mcp` 0.9.0 — its breaking changes surface through this crate's re-exports (see [`r2e-mcp/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-mcp-v0.9.0/r2e-mcp/CHANGELOG.md)).
- Built against `r2e-observability` 0.8.0 — its breaking changes surface through this crate's re-exports (see [`r2e-observability/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-observability-v0.8.0/r2e-observability/CHANGELOG.md)).
- Built against `r2e-oidc` 0.8.0 — its breaking changes surface through this crate's re-exports (see [`r2e-oidc/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-oidc-v0.8.0/r2e-oidc/CHANGELOG.md)).
- Built against `r2e-openapi` 0.8.0 — its breaking changes surface through this crate's re-exports (see [`r2e-openapi/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-openapi-v0.8.0/r2e-openapi/CHANGELOG.md)).
- Built against `r2e-openfga` 0.8.0 — its breaking changes surface through this crate's re-exports (see [`r2e-openfga/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-openfga-v0.8.0/r2e-openfga/CHANGELOG.md)).
- Built against `r2e-prometheus` 0.8.0 — its breaking changes surface through this crate's re-exports (see [`r2e-prometheus/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-prometheus-v0.8.0/r2e-prometheus/CHANGELOG.md)).
- Built against `r2e-rate-limit` 0.8.0 — its breaking changes surface through this crate's re-exports (see [`r2e-rate-limit/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-rate-limit-v0.8.0/r2e-rate-limit/CHANGELOG.md)).
- Built against `r2e-scheduler` 0.8.0 — its breaking changes surface through this crate's re-exports (see [`r2e-scheduler/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-scheduler-v0.8.0/r2e-scheduler/CHANGELOG.md)).
- Built against `r2e-security` 0.8.0 — its breaking changes surface through this crate's re-exports (see [`r2e-security/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-security-v0.8.0/r2e-security/CHANGELOG.md)).
- Built against `r2e-tenant` 0.8.0 — its breaking changes surface through this crate's re-exports (see [`r2e-tenant/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-tenant-v0.8.0/r2e-tenant/CHANGELOG.md)).
- Built against `r2e-utils` 0.8.0 — its breaking changes surface through this crate's re-exports (see [`r2e-utils/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-utils-v0.8.0/r2e-utils/CHANGELOG.md)).

## [0.8.1] - 2026-10-15

### Fixed

- Depends on `r2e-core` 0.7.1 and `r2e-macros` 0.7.0: `r2e` 0.8.0 taken from
  crates.io without a `[patch]` failed to compile every `#[routes]` handler
  with validation and every `#[mcp_routes]` impl, because the published
  `r2e-macros` 0.6.0 predates the codegen those crates expect. The facade's
  own `r2e::r2e_macros` re-export now resolves to the same macro version as
  the prelude. No API change (#1092).

## [0.8.0] - 2026-10-12

### Changed

- Built against `r2e-core` 0.7.0 — its breaking changes surface through this crate's re-exports (see [`r2e-core/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-core-v0.7.0/r2e-core/CHANGELOG.md)).
- Built against `r2e-data-diesel` 0.7.0 — its breaking changes surface through this crate's re-exports (see [`r2e-data-diesel/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-data-diesel-v0.7.0/r2e-data/backends/diesel/CHANGELOG.md)).
- Built against `r2e-data-sqlx` 0.7.0 — its breaking changes surface through this crate's re-exports (see [`r2e-data-sqlx/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-data-sqlx-v0.7.0/r2e-data/backends/sqlx/CHANGELOG.md)).
- Built against `r2e-events` 0.7.0 — its breaking changes surface through this crate's re-exports (see [`r2e-events/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-events-v0.7.0/r2e-events/CHANGELOG.md)).
- Built against `r2e-events-iggy` 0.7.0 — its breaking changes surface through this crate's re-exports (see [`r2e-events-iggy/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-events-iggy-v0.7.0/r2e-events/backends/iggy/CHANGELOG.md)).
- Built against `r2e-events-kafka` 0.7.0 — its breaking changes surface through this crate's re-exports (see [`r2e-events-kafka/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-events-kafka-v0.7.0/r2e-events/backends/kafka/CHANGELOG.md)).
- Built against `r2e-events-pulsar` 0.7.0 — its breaking changes surface through this crate's re-exports (see [`r2e-events-pulsar/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-events-pulsar-v0.7.0/r2e-events/backends/pulsar/CHANGELOG.md)).
- Built against `r2e-events-rabbitmq` 0.7.0 — its breaking changes surface through this crate's re-exports (see [`r2e-events-rabbitmq/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-events-rabbitmq-v0.7.0/r2e-events/backends/rabbitmq/CHANGELOG.md)).
- Built against `r2e-executor` 0.7.0 — its breaking changes surface through this crate's re-exports (see [`r2e-executor/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-executor-v0.7.0/r2e-executor/CHANGELOG.md)).
- Built against `r2e-grpc` 0.7.0 — its breaking changes surface through this crate's re-exports (see [`r2e-grpc/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-grpc-v0.7.0/r2e-grpc/CHANGELOG.md)).
- Built against `r2e-mcp` 0.8.0 — its breaking changes surface through this crate's re-exports (see [`r2e-mcp/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-mcp-v0.8.0/r2e-mcp/CHANGELOG.md)).
- Built against `r2e-observability` 0.7.0 — its breaking changes surface through this crate's re-exports (see [`r2e-observability/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-observability-v0.7.0/r2e-observability/CHANGELOG.md)).
- Built against `r2e-oidc` 0.7.0 — its breaking changes surface through this crate's re-exports (see [`r2e-oidc/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-oidc-v0.7.0/r2e-oidc/CHANGELOG.md)).
- Built against `r2e-openapi` 0.7.0 — its breaking changes surface through this crate's re-exports (see [`r2e-openapi/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-openapi-v0.7.0/r2e-openapi/CHANGELOG.md)).
- Built against `r2e-openfga` 0.7.0 — its breaking changes surface through this crate's re-exports (see [`r2e-openfga/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-openfga-v0.7.0/r2e-openfga/CHANGELOG.md)).
- Built against `r2e-prometheus` 0.7.0 — its breaking changes surface through this crate's re-exports (see [`r2e-prometheus/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-prometheus-v0.7.0/r2e-prometheus/CHANGELOG.md)).
- Built against `r2e-rate-limit` 0.7.0 — its breaking changes surface through this crate's re-exports (see [`r2e-rate-limit/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-rate-limit-v0.7.0/r2e-rate-limit/CHANGELOG.md)).
- Built against `r2e-scheduler` 0.7.0 — its breaking changes surface through this crate's re-exports (see [`r2e-scheduler/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-scheduler-v0.7.0/r2e-scheduler/CHANGELOG.md)).
- Built against `r2e-security` 0.7.0 — its breaking changes surface through this crate's re-exports (see [`r2e-security/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-security-v0.7.0/r2e-security/CHANGELOG.md)).
- Built against `r2e-static` 0.7.0 — its breaking changes surface through this crate's re-exports (see [`r2e-static/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-static-v0.7.0/r2e-static/CHANGELOG.md)).
- Built against `r2e-tenant` 0.7.0 — its breaking changes surface through this crate's re-exports (see [`r2e-tenant/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-tenant-v0.7.0/r2e-tenant/CHANGELOG.md)).
- Built against `r2e-utils` 0.7.0 — its breaking changes surface through this crate's re-exports (see [`r2e-utils/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-utils-v0.7.0/r2e-utils/CHANGELOG.md)).

## [0.7.0] - 2026-10-11

### Breaking

- `r2e::mcp` (feature `mcp`) re-exports `r2e-mcp` 0.7: the MCP endpoint is
  always mounted and every family always advertised, `McpServer::Provided` is
  a 4-tuple, `McpSessionError` → `McpMemberError` (alias kept), the route
  structs gain `meta`. Migration: [`docs/migration/mcp-registry.md`](../docs/migration/mcp-registry.md);
  details in [`r2e-mcp/CHANGELOG.md`](../r2e-mcp/CHANGELOG.md).

### Added

- `r2e::prelude` (feature `mcp`) re-exports `McpRegistry`, the `meta!` macro
  and `MetaObject`.

### Changed

- Built against `r2e-mcp` 0.7.0 — its breaking changes surface through this crate's re-exports (see [`r2e-mcp/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-mcp-v0.7.0/r2e-mcp/CHANGELOG.md)).

