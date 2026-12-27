# Changelog — r2e-grpc

All notable changes to `r2e-grpc` are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); the version is this
crate's own (pre-1.0: a breaking change bumps the minor, anything else the
patch).

Write entries under `[Unreleased]` in the PR that makes the change. A release
PR (`scripts/bump-version.sh`) turns that section into `[X.Y.Z] - date`, and
`.github/workflows/release.yml` publishes the crate, tags `r2e-grpc-vX.Y.Z` and
uses the section as the GitHub release notes.

Up to 0.6.0 the whole workspace was released in lockstep; that history lives
in the root [`CHANGELOG.md`](../CHANGELOG.md).

## [Unreleased]

## [0.15.0] - 2026-12-27

### Breaking

- `GrpcServer::with_grpc_web_cors` (`web` feature) now takes
  `tower_http::cors::CorsLayer` from `tower-http` `0.6` instead of `0.7` to
  deduplicate `tower-http` across the workspace alongside `r2e-http` and
  `reqwest 0.13`.

### Fixed

- The `Bearer` scheme in `authorization` metadata is matched case-insensitively, and the
  status of a refused token no longer includes the validator's error text (#242).

### Changed

- Built against `r2e-core` 0.14.0 — its breaking changes surface through this crate's re-exports (see [`r2e-core/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-core-v0.14.0/r2e-core/CHANGELOG.md)).
- Built against `r2e-macros` 0.16.0 — its breaking changes surface through this crate's re-exports (see [`r2e-macros/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-macros-v0.16.0/r2e-macros/CHANGELOG.md)).

## [0.14.0] - 2026-12-16

### Added

- A plugin can add a raw tonic service to the application's gRPC server
  (#1661). `GrpcMarker` — the `GrpcServer` provision a plugin lists in `Deps`
  — gains `add_service(name, descriptor, |routes| ..) ->
  Result<(), DuplicateService>` (same registry and duplicate rule as
  `register_grpc_service`; callable from `build` or an `after_routes` effect,
  on both transports, in either install order; a path prefix is a nested
  tonic router) and `transport() -> &GrpcTransport`, so a plugin can refuse a
  transport it does not support. `GrpcTransport` now derives `PartialEq`/`Eq`.
  The marker stays sealed. r2e guards and identity do not apply to a service
  added this way.
- A domain error projects onto `tonic::Status` (#1218). `IntoStatus` (for
  `Status`, `Rejection`, `HttpError`), `http_error_to_status` (any
  `IntoHttpResponse` error, e.g. a `#[derive(ApiError)]` enum) and
  `response_to_status` (a rendered HTTP error response) all go through
  `rejection_to_status`, so the code follows the one kind table and the
  message is what the HTTP body shows — never an error `source`.
  `From<HttpError> for tonic::Status` is not expressible (orphan rule); a
  `#[grpc_routes]` method may instead return `Result<Response<T>, E>` for any
  such `E` and the generated tonic method projects it (needs the matching
  `r2e-macros`).

### Changed

- `response_to_status` reads the body with `r2e_core::Rejection::from_rendered`
  (#1645); same result, needs the matching `r2e-core`.

### Changed

- Built against `r2e-core` 0.13.0 — its breaking changes surface through this crate's re-exports (see [`r2e-core/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-core-v0.13.0/r2e-core/CHANGELOG.md)).

## [0.13.1] - 2026-11-29

### Changed

- Crate README refreshed in the documentation audit (#171). No code change.

## [0.13.0] - 2026-11-24

### Changed

- Built against `r2e-core` 0.12.0 — its breaking changes surface through this crate's re-exports (see [`r2e-core/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-core-v0.12.0/r2e-core/CHANGELOG.md)).

## [0.12.0] - 2026-11-22

### Changed

- The `GrpcServer` plugin's marker bean keeps the services it serves reachable
  after the transport took them, which is what `r2e-test`'s `app.grpc()`
  (feature `grpc`) builds its in-process channel on. No public API change.

### Changed

- Built against `r2e-core` 0.11.0 — its breaking changes surface through this crate's re-exports (see [`r2e-core/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-core-v0.11.0/r2e-core/CHANGELOG.md)).

## [0.11.0] - 2026-11-10

### Fixed

- `bearer_token` and `extract_jwt_claims_from_metadata` rejections carry
  `www-authenticate` metadata (#1173): `Bearer` when the metadata is missing
  or not a Bearer scheme, `Bearer error="invalid_token", …` when the
  validator refuses the token — the same challenge `AuthenticatedUser` puts
  on a `#[grpc_routes]` identity failure.

### Changed

- Built against `r2e-core` 0.10.0 — its breaking changes surface through this crate's re-exports (see [`r2e-core/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-core-v0.10.0/r2e-core/CHANGELOG.md)).

## [0.10.0] - 2026-11-04

### Breaking

- gRPC identity rides the HTTP extractor contract (#1213). `GrpcIdentity` is
  removed: an `#[inject(identity)]` type is extracted through
  `FromRequestPartsVia<S, M>` (or `FromRequestParts`) against the app state,
  and its validator is a bean. The trait left behind is an empty
  `#[deprecated]` stub over an unsatisfiable sealed supertrait, so an old
  `impl GrpcIdentity for …` fails to build with an E0277 naming
  `docs/migration/grpc-identity.md` — even under `#[allow(deprecated)]`.
- `GrpcService<S, W>` is generic over the application state `S` and an
  inference-only witness `W` (like `McpService<S, W>`); `add_to_routes` takes
  `(routes, state: &S, ctx)`. A missing extractor bean (the
  `Arc<JwtClaimsValidator>` behind `AuthenticatedUser`) is a compile error at
  `register_grpc_service`. `AppBuilderGrpcExt` gains the witness parameter;
  `ModuleGrpcServices` implements `ModuleEndpoints<T, (W0, ..)>`.
- `guard_context(&tonic::Request, ..)` is removed: guards see a
  `GuardContext::from_parts` built over the per-call head.
- Missing credentials on an `AuthenticatedUser` identity answer
  `Unauthenticated` with the HTTP extractor's message (`"Unauthorized"`,
  previously `"Missing authorization metadata"`); a validator failure keeps
  `"Unauthorized"` but no longer carries `www-authenticate: Bearer` metadata
  (the HTTP extractor rejects with `HttpError` — known follow-up).

### Added

- `head` module: `into_head` / `from_head` turn a `tonic::Request` into an
  `http::request::Parts` head (POST, `/<service>/<method>` uri, metadata moved
  into the headers without copying, extensions moved — caller-owned entries
  kept —, `ConnectInfo` from the peer address unless one is already there) and
  back; no `MetadataMap` is deposited (an extractor wanting the tonic view
  builds `MetadataMap::from_headers(parts.headers.clone())`, paying the clone
  only where used); `CaptureMethodPath` is the routing layer that records the real
  method path (`MethodPath`). `#[grpc_routes]` services are wrapped in it.
- Struct-level `#[inject(identity)]` / `#[inject(request)]` fields and server
  streaming rpcs on `#[grpc_routes]` services (see `r2e-macros`).

### Changed

- The `register_grpc_service` configuration-error panic renders through
  `r2e_core::config::ConfigErrorReport` (#1214); the message is
  byte-identical.

## [0.9.0] - 2026-10-31

### Changed

- Built against `r2e-core` 0.9.0 — its breaking changes surface through this crate's re-exports (see [`r2e-core/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-core-v0.9.0/r2e-core/CHANGELOG.md)).

## [0.8.0] - 2026-10-25

### Changed

- Built against the `Routes` newtype of `r2e-core` / `r2e-http` (breaking
  there: `docs/migration/routes-newtype.md`); this crate's own API is
  unchanged.

- Built against `r2e-core` 0.8.0 — its breaking changes surface through this crate's re-exports (see [`r2e-core/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-core-v0.8.0/r2e-core/CHANGELOG.md)).

## [0.7.0] - 2026-10-12

### Changed

- Built against `r2e-core` 0.7.0 — its breaking changes surface through this crate's re-exports (see [`r2e-core/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-core-v0.7.0/r2e-core/CHANGELOG.md)).

