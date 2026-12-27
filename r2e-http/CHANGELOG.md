# Changelog — r2e-http

All notable changes to `r2e-http` are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); the version is this
crate's own (pre-1.0: a breaking change bumps the minor, anything else the
patch).

Write entries under `[Unreleased]` in the PR that makes the change. A release
PR (`scripts/bump-version.sh`) turns that section into `[X.Y.Z] - date`, and
`.github/workflows/release.yml` publishes the crate, tags `r2e-http-vX.Y.Z` and
uses the section as the GitHub release notes.

Up to 0.6.0 the whole workspace was released in lockstep; that history lives
in the root [`CHANGELOG.md`](../CHANGELOG.md).

## [Unreleased]

## [0.9.0] - 2026-12-27

### Breaking

- Re-exported `tower_http` modules (`r2e_http::layers::{cors, normalize_path,
  set_header, timeout}`) now come from `tower-http` `0.6` instead of `0.7` to
  align with `reqwest 0.13` and eliminate compiling two major versions of
  `tower-http` in the workspace. Applications importing these types through
  `r2e::http::layers::*` require no source changes; crates passing a direct
  `tower-http` `0.7` type into `r2e` must align their direct `tower-http`
  dependency to `0.6`.

### Added

- HTTP/1 and HTTP/2 tuning on `ServeOptions`: `http1_keep_alive`,
  `http1_header_read_timeout`, `http1_pipeline_flush`, `http2_adaptive_window`,
  `http2_max_concurrent_streams`, `http2_keep_alive_interval`,
  `http2_keep_alive_timeout` (#239).

## [0.8.0] - 2026-12-16

### Breaking

- `Option<Json<T>>` rejects a `Content-Type` that is present and not JSON with
  `415 Unsupported Media Type` (#1509), the rejection `Json<T>` answers
  (`JsonRejection::MissingContentType`) and what axum's own `Option<Json<T>>`
  does. It used to yield `None` for any request without a JSON content type,
  so a `POST` with `Content-Type: text/plain` succeeded with its body silently
  ignored. Unchanged: no `Content-Type` header at all is still `None` (bytes
  sent without the header are not read), and a JSON content type with an empty
  or malformed body is still a `400`. No signature changes — this is a
  client-visible behaviour change. A route that relied on the old behaviour
  (accept any content type, read JSON only when announced) takes
  `headers: HeaderMap, body: Bytes` and calls `Json::<T>::from_bytes(&body)`
  itself when the header says JSON.

### Added

- `JsonError::path()`: the path to the value a `Data` error is about
  (`items[1].qty`, `owner.email`), set by `Json::from_bytes` and therefore by
  the `Json<T>` extractor (#1507). `None` for other kinds, for an error on the
  document root, and for errors from the bare `json::from_slice` /
  `json::from_str`.

- `ws::message_too_big(&Error) -> Option<MessageTooBig>` reads, from a
  WebSocket receive error, the size the peer sent and the bound it broke
  (#1529). `r2e-core` hands them to the reason hook of the `1009` close
  frame (`WsStream::set_too_big_reason`).

### Changed

- The 422 of a well-formed JSON body of the wrong type names the faulty value
  (#1507): `JsonRejection::body_text()` — hence the `message` of the
  `Rejection` every envelope renders — reads `Failed to deserialize the JSON
  body into the target type: items[1].qty: invalid type: string "two",
  expected u64 at line 1 column 58`, the wording `axum::Json` uses. Status,
  variant and `RejectionKind` are unchanged, and nothing is added to the
  rejection's `details`. The path is computed on the failure only, by a second
  pass over the buffered bytes with `serde_path_to_error` (a new direct
  dependency that axum already brings into every build); a body that
  deserializes still costs one pass of the compiled-in codec. The second pass
  uses `serde_json` under `json-sonic` too — the text after the path remains
  the compiled-in codec's.

## [0.7.2] - 2026-11-29

### Added

- `ws::is_message_too_big(&Error)`: whether a WebSocket receive error is a
  message or frame over the session's size limits. Classified by type, so
  callers do not match on the error text.

## [0.7.1] - 2026-11-10

### Added

- `layers::validate_origin`, `layers::origin_allowed` and
  `layers::allow_origins` (#1288): one origin grammar (`*`, `scheme://host`,
  `scheme://host:port`, `scheme://host:*`) and matcher shared by the `Cors`
  plugin and r2e-mcp's `mcp.allowed-origins` / `mcp.cors.allowed-origins`.

## [0.7.0] - 2026-10-25

### Breaking

- `Routes<S>` and `MethodRoutes<S>` (module `routing`, flattened at the crate
  root) replace the re-exported `axum::Router` / `MethodRouter`. They are
  newtypes with the same builder vocabulary and R2E-owned bounds (`Handler<S>`
  = `FnOnce(S, Request) -> Fut`, `RouteLayer`, `LeafService`); function
  middleware attaches through `middleware_fn` / `middleware_fn_with_state`
  instead of `middleware::from_fn[_with_state]`, which are no longer
  re-exported. `routing::Route` is R2E's own `tower::Service` newtype;
  `has_custom_fallback` became `Routes::has_custom_fallback(&self)`. axum's
  `serve` / `ListenerExt` are no longer re-exported (use `server::serve`).
  `axum_compat` gains `into_router` / `from_router` / `into_method_router` /
  `from_method_router`. Migration: `docs/migration/routes-newtype.md`
  (`plans/axum-containment-roadmap.md`, phase C).

### Added

- `r2e_http::layers` — the tower-http layers R2E uses, re-exported with their
  identity intact (`cors`, `timeout`, `set_header`, `normalize_path`), plus
  `default_cors()` (permissive) and `normalize_path_router()` (the pre-routing
  trailing-slash wrap), both moved here from `r2e-core`. tower-http is now a
  dependency of this crate; `tower` became unconditional (was `quic`-only).
  `plans/axum-containment-roadmap.md`, phase B.
- `r2e_http::server::{serve, ServeOptions}` — the one serve path. It takes the
  runtime facade's `TcpListener`, a `Router`, a shutdown future and the options,
  always installs `ConnectInfo<SocketAddr>`, applies `TCP_NODELAY` per accepted
  connection when asked, and returns the graceful-shutdown future. Every serve
  path in the workspace (single listener, sharded workers, `TestServer`) now
  goes through it, so the backend's serve API is named in this module only
  (`plans/axum-containment-roadmap.md`, phase A).

### Changed

- `r2e-rt` and `tracing` are now unconditional dependencies (they were only
  pulled in by the `quic` feature): `server::serve` needs the facade's listener
  type and logs a failed `TCP_NODELAY`.

## [0.6.1] - 2026-10-15

### Changed

- No functional change: clippy's let-chain rewrites (`207f9d6b`) landed after
  0.6.0 was published, so the crates.io source no longer matched the tag.
  Re-released so the registry carries what the repository ships (#1092).
