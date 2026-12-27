# Changelog — r2e-macros

All notable changes to `r2e-macros` are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); the version is this
crate's own (pre-1.0: a breaking change bumps the minor, anything else the
patch).

Write entries under `[Unreleased]` in the PR that makes the change. A release
PR (`scripts/bump-version.sh`) turns that section into `[X.Y.Z] - date`, and
`.github/workflows/release.yml` publishes the crate, tags `r2e-macros-vX.Y.Z` and
uses the section as the GitHub release notes.

Up to 0.6.0 the whole workspace was released in lockstep; that history lives
in the root [`CHANGELOG.md`](../CHANGELOG.md).

## [Unreleased]

## [0.16.0] - 2026-12-27

### Breaking

- Rejected the removed legacy `#[identity]` parameter attribute on `#[grpc_routes]`
  and MCP `#[routes]` members, aligning them with HTTP routes and `#[controller]`
  structs (use `#[inject(identity)]`).

### Changed

- Feature-gated `#[routes]` OpenAPI route-metadata / `register_meta` codegen
  behind the new `openapi` feature (in `default`, and forwarded by
  `r2e-core/openapi`, `r2e-openapi`, and `r2e/openapi`). Applications building
  without the `openapi` feature no longer expand `RouteInfo`, `ErrorSchema`,
  or `RequestBodySchema`/`ResponseBodySchema` probe boilerplate on every route.

### Fixed

- MCP `#[routes]` codegen now emits the compile-time `DecoratorSpec::REQUIRES_IDENTITY`
  assertion for `#[guard(...)]` sites, matching HTTP and gRPC.
- `#[grpc_routes]` now rejects `#[status]` and `#[returns]` instead of silently
  stripping them (`GRPC_DISALLOWED_ATTRS` shares `NON_HTTP_DISALLOWED_ATTRS` with MCP).
- `#[async_exec]` now rejects conflicting `#[pre_destroy]` and `#[on_start]` markers.
- `#[derive(Params)]` now maps `u128`/`i128` to OpenAPI `"integer"` via the shared
  `type_to_openapi_str` helper instead of `"string"`.
- Updated stale `#[controller(state = ...)]` documentation in `r2e-macros/src/lib.rs`.

## [0.15.0] - 2026-12-16

### Breaking

- The `#[routes]` expansion calls shared HTTP metadata helpers in
  `r2e_core::di::meta::codegen`. Use the matching `r2e-core` release.
  Controller syntax and route metadata are unchanged.

- A `#[ws]` route judges the WebSocket handshake first (#1526). A request
  that is not an upgrade (method, `Connection`, `Upgrade`,
  `Sec-WebSocket-Key`, `Sec-WebSocket-Version`) is now refused with the
  handshake's `400` (`405` for the method) before pre-auth guards, identity
  and guards run, where it used to get whatever the pipeline answered first
  (typically a `401` from the identity extractor). Clients that probed a
  `#[ws]` route with a plain GET see a different status and body. A
  well-formed handshake on a connection with no upgrade state (an in-process
  `TestApp` request) still runs the pipeline and is refused with `426`
  afterwards, so guard and identity refusals stay testable in-process.
- Codegen contract with `r2e-core`: the generated `#[ws]` entry function
  calls `r2e_core::web::ws::__judge_handshake`; this release needs the
  `r2e-core` release that ships with it. The macro syntax is unchanged.

### Added

- MCP members declared `-> Result<X, E>` accept an `E` that is only
  `IntoHttpResponse` (a `#[derive(ApiError)]` enum) (#1645). The generated
  code needs the `r2e-mcp` release that ships with it.

- A `#[ws]` size limit provider sees the upgrade request (#1505).
  `max_message_size = "method"` / `max_frame_size = "method"` named a
  `&self -> usize` method called without the request, so the bound could not
  depend on the path or on who connects. The method may now take, after
  `&self`, any of the route's own parameters by shared reference
  (`fn room_limit(&self, Path(room): &Path<String>) -> usize`): each `&T` is
  matched, by type, to the parameter of type `T` of the `#[ws]` method that
  names it — a `Path`, a `Query`, a param-level `#[inject(identity)]` — all
  extracted by the time the limit is read. It may also be a
  `#[request_helper]`, which reads the struct-level identity from `self`.
  A parameter that is not a `&T`, that matches no route parameter (or
  several), or that asks for the socket is a compile error on the provider.
  `&self`-only providers and expression limits are unchanged; no change to
  the codegen contract with `r2e-core`.

- `#[sse]` accepts `-> Result<S, E>` (#1508): a method can refuse before the
  stream opens. `Err(e)` is answered as `e`'s own response, the way a verb
  route renders its error (`E: IntoResponse` — `HttpError`, a
  `#[derive(ApiError)]` enum, any `IntoHttpResponse` type bridged with
  `impl_into_response!`); `Ok(stream)` is wrapped in the shutdown terminator
  and the declared keep-alive exactly like a bare stream return, which is
  unchanged. `E` also selects the route's error envelope as on `#[get]`: with
  an envelope `E`, the rejections raised before the method (extractors,
  identity, guards) project through it and `RouteInfo::error_schema` carries
  it, where an `#[sse]` route used to render and document through the
  application projection only. The `Result` is recognised from the signature
  (`Result`, `std::result::Result`, `core::result::Result`, two type
  arguments); an alias is still taken for a stream type. No change to the
  codegen contract: the generated code names only items `r2e-core` already
  exports (`IntoResponse`, `ProjectionProbe`, `web::sse::until_shutdown`).
- `#[grpc_routes]` accepts `-> Result<X, E>` with any error `E` that
  implements `r2e_grpc::IntoStatus` (`Status`, `HttpError`, `Rejection`) or
  `IntoHttpResponse` (a `#[derive(ApiError)]` enum): the tonic method is
  emitted as `Result<X, tonic::Status>` and the error is projected (#1218).
  `E = tonic::Status` is unchanged (identity); any other return spelling
  (`tonic::Result<X>`, an alias) is kept verbatim. The generated code names
  `r2e_grpc::__macro_support::StatusProbe`, so it needs the `r2e-grpc`
  release that ships with it.

### Fixed

- `#[routes]` no longer risks `unused_imports` on the user's impl block
  (#1506): every autoref/inherent probe import the generated code emits
  (extractor rejection `ToRejectionTyped`/`ToRejectionOpaque`, error
  projection, validation, OpenAPI param/body/response probes) carries
  `#[allow(unused_imports)]` — each probe imports two traits and resolves
  through one. `r2e-edition2024-tests/tests/import_hygiene.rs` compiles a
  `Path`/`Query`/`Json` controller under `#![deny(warnings)]`. The `#[layer]`
  docs now show the `-> impl RouteLayer + use<>` a layer-building helper needs
  under edition 2024.
- Crate paths in generated code are chosen from `[dependencies]` before
  `[dev-dependencies]` (#1491). A crate with `r2e-core` in `[dependencies]` and
  the facade `r2e` only in `[dev-dependencies]` expanded to `::r2e::…` in its
  lib ("cannot find `r2e`"); it now expands to `::r2e_core::…`. Among normal
  dependencies a directly declared sub-crate now wins over the facade's
  re-export, so a featureless facade next to a direct `r2e-mcp` /
  `r2e-security` gets `::r2e_mcp` / `::r2e_security` instead of a
  feature-gated-out `::r2e::r2e_mcp`. With no normal candidate the historical
  order (facade first) applies unchanged. Rule and remaining trap: the module
  docs of `util/crate_path.rs`; canary: `r2e-crate-path-tests`.
- `#[ws]` routes no longer run the identity extractor, pre-auth guards or
  guards for a request that can never open a socket (#1526): an identity
  extractor with a side effect — a single-use ticket consumed on read — is no
  longer burned by a non-upgrade GET.


## [0.14.0] - 2026-11-29

### Breaking

- Codegen contract with `r2e-core` (#1500): a route method with an
  `#[inject(identity)]` parameter now calls
  `r2e_core::web::extract::IdentityReuse`. The macro syntax is unchanged; this
  release needs the `r2e-core` release that ships with it.

### Changed

- Crate README and crate-level rustdoc refreshed in the documentation audit (#171). No code change.

### Fixed

- An `#[inject(identity)]` parameter on a controller that also has a
  struct-level identity of the same type no longer runs the extractor a second
  time (#1500): the parameter is a clone of the value already extracted. The
  identity type must be `Clone` for the reuse; a parameter of another type, or
  a non-`Clone` one, extracts as before. Applies to HTTP, SSE and WebSocket
  routes.

## [0.13.0] - 2026-11-24

### Breaking

- Codegen contract with `r2e-mcp` (#1474): a `#[resource]` method's generated
  dispatch returns `r2e_mcp::ReadResourceResult` instead of
  `Vec<ResourceContents>`. The macro syntax is unchanged; this release needs
  the `r2e-mcp` release that ships with it.

### Added

- `#[resource(ttl = "30s", cache_scope = "private")]` (#1474): the `ttlMs`
  and `cacheScope` of the read result, applied where the method's return sets
  none. `ttl` is a duration string (`"500ms"`, `"1m30s"`) or whole seconds
  (`ttl = 30`); `cache_scope` is `"public"` or `"private"`; both are checked
  at compile time. A resource using either needs the `r2e-mcp` release that
  ships with this one.
- `#[ws("/path", max_message_size = .., max_frame_size = ..)]` (#1469): each
  limit is a `usize` expression or a string naming a plain sync
  `&self -> usize` method of the same impl block, called at each upgrade.
  Combines with `protocols`. A route using either argument needs the
  `r2e-core` release that ships with this one (`web::ws::__limit_upgrade`).

## [0.12.0] - 2026-11-22

### Breaking

- `#[derive(Params)]` / `#[routes]` codegen contract (#1441; needs `r2e-core`
  0.11.0, released alongside): parameter metadata is built with
  `ParamInfo::new(..).with_schema(..)` and probes each parameter type through
  `r2e_core::web::params::__ParamSchemaProbe`. The macro syntax is unchanged,
  but the expansion does not compile against an older `r2e-core`.

### Changed

- A parameter's OpenAPI schema comes from its type instead of the type's name
  (#1441): a `#[derive(Params)]` field (path, query, header) or a `Path<T>`
  element whose type implements `schemars::JsonSchema` publishes that schema
  inline — `enum: [...]` for an enum, `minimum` / `maximum` / `default` for a
  bounded newtype; `Option<T>` publishes `T`. Primitives get more precise as
  a result (`u32` → `integer`, `format: uint32`, `minimum: 0`). A type without
  `JsonSchema` gains no trait bound and keeps the name-based type.

### Added

- `#[ws("/path", protocols = [..])]` (#1447): the WebSocket subprotocols a
  route speaks, most preferred first (`&'static str` expressions). The upgrade
  response echoes the first one the client offered. An empty list or any other
  `#[ws]` argument is a compile error.
- `#[method(name = "…", scopes = …, any_scopes = …)]` members in a `#[routes]`
  MCP impl: extension JSON-RPC methods (#1444; needs `r2e-mcp` with
  `McpRoutes.methods`). Compile errors for a missing `name`, an unknown
  argument, a duplicate name in the impl, an `McpClient` parameter and a
  `#[method]` next to HTTP routes.
- `resources(A, B)` on `#[r2e::test]` and `#[r2e::test_suite]`: starts each
  `r2e_test::TestResource` before the boot and wires its config into the app.
  Requires `app = ...`.

## [0.11.1] - 2026-11-17

### Fixed

- `#[routes]`: `RouteInfo.response_status` is the status the route answers
  (#1272). It defaulted to 201 for `POST` and 204 for `DELETE`, though the
  generated handler forwards the return value untouched and a plain body
  answers 200 on every verb; the 204 also made `r2e-openapi` drop the response
  body of a `DELETE` returning `Json<T>`. The default is now 200 for every
  verb. **Generated specs change**: a `POST` / `DELETE` documented at 201 / 204
  by default is now documented at 200 — a handler that really answers
  201 / 204 (`(StatusCode::CREATED, ..)`, `StatusCode::NO_CONTENT`) declares it
  with `#[status(N)]`.
- `#[routes]`: path parameters are the placeholders of the route's full path
  template (#1272). They were named after the handler's binding pattern, so
  `Path((ws, user)): Path<(WorkspaceId, UserId)>` published one parameter
  called `"(ws, user)"`, a renamed binding documented a parameter the URL does
  not have, and a placeholder of the controller prefix was missing. Each
  placeholder now yields one `ParamInfo`, typed positionally by the `Path<T>`
  / `Path<(A, B)>` extractor whose arity matches the template (`string`
  otherwise); a `#[derive(Params)]` `#[param(path)]` field of the same name
  wins. Applies to `#[sse]` / `#[ws]` routes too.

## [0.11.0] - 2026-11-10

### Breaking

- `#[derive(ConfigProperties)]` codegen contract (#1291; needs
  `r2e-core` 0.10.0, released alongside — its consumers break with it): a struct derive
  now emits `const LAYERABLE` and `fn overlay` into the `ConfigProperties`
  impl. The macro syntax is unchanged, but the generated impl does not compile
  against an `r2e-core` whose trait lacks those items — never a patch bump.
  `overlay` merges field by field (`Option<T>` → `self.f.or(under.f)`,
  required `#[config(section)]` → recursive, optional section → recursive when
  its type is layerable and replaced whole otherwise, any other field →
  `self.f`); `LAYERABLE` is `true` when every non-skipped field is an `Option`
  or a required section whose type is layerable. Enum derives keep the trait
  defaults.

### Added

- `#[scheduled(schedule = "method")]` (#1181): the cadence comes from a plain
  **sync** `&self -> ScheduleConfig` method on the same impl block, called once
  at registration — read it from a `#[config("…")] cadence: ScheduleConfig`
  field, an injected bean, or compute it. Works on `#[routes]` controllers and
  `#[bean]` impls. Mutually exclusive with `every`/`cron`/`initial_delay` (the
  method owns the whole `ScheduleConfig`); an unknown name, an `async fn`, a
  method with parameters, or a non-`ScheduleConfig` return is a targeted
  compile error anchored on the attribute.

## [0.10.0] - 2026-11-04

### Breaking

- `#[routes]` accepts MCP members and infers the port (#1215,
  transport-layering level 3a): an impl with HTTP routes is a
  `Controller<S, W>`, an impl with `#[tool]`/`#[resource]`/`#[prompt]`/
  `#[completion]` members an `McpService<S, W>`, including
  `#[routes(group = "…", opt_in)]`. HTTP-only expansions are unchanged;
  MCP-only expansions change by exactly a new `construct` fn, an `__core:
  Arc<Self>` parameter on `routes` and `core: __core` instead of
  constructing the core locally (see the codegen-contract bullet below).
  New compile errors: an MCP marker next to HTTP routes in one impl (one type
  exposes one port; the error names `docs/features/25-mcp.md` § One port per
  type — move the MCP members to their own `#[controller]` type over the same
  beans); `group`/`opt_in` on an impl without an MCP member. An MCP marker in
  `#[grpc_routes]` stays an error.
  - **`#[mcp_routes]` is removed** (no alias). Migration: rename
    `#[mcp_routes(...)]` to `#[routes(...)]` — same arguments (`group`,
    `opt_in`), same members, same generated code; drop any `use
    r2e_macros::mcp_routes` import (the prelude re-export is gone). An impl
    with no member reads as HTTP, so an MCP service with no member is no
    longer expressible: give it a member or delete it.
  - Changed messages: errors that named `#[mcp_routes]` now name `#[routes]`
    (unknown completion provider, generic impl, `opt_in` without `group`),
    and `#[middleware]`/`#[layer]` on an MCP-only impl reads "not supported on
    a #[routes] impl block with no HTTP route".
  - MCP codegen contract (needs `r2e-mcp` and `r2e-core` from the same
    release): the generated `McpService` impl emits `fn construct(state,
    ctx)` (the `ContextConstruct::from_context` call, used by the builder's
    core store) and `routes(state, core: Arc<Self>, ctx)` wraps the core it is
    handed instead of constructing one.

- `#[grpc_routes]` codegen contract (#1213, cut with `--no-propagate`): the
  generated wrapper is `__R2eGrpc<Name><S, W>` holding the state, each call
  builds an HTTP head (`r2e_grpc::into_head`), extracts the struct request
  scope and any identity parameter through the HTTP extractor contract, and
  the controller implements `GrpcService<S, W>`; the identity parameter no
  longer goes through `GrpcIdentity`. Methods run on the request façade, so
  `Self` in a method signature is rejected (as on `#[routes]`). Needs
  `r2e-grpc` from the same release.

### Breaking

- MCP members run on the generated request façade, like HTTP handlers
  (#1210): `Self` in a member body names the façade (name
  associated items through the service type), and `Self` in a member
  signature is rejected with an error naming the rule.

### Added

- `#[grpc_routes]` accepts struct-level `#[inject(identity)]` /
  `#[inject(request)]` fields (#1213; the old "identity is per method" refusal
  is gone), `#[request_helper]` fns (sync or `async`) on the façade, and
  associated types of the service trait (server-streaming `type XStream = …;`;
  `Self::XStream` in a method is rewritten structurally — as a type, as the
  declared path in expression form (`Declared::<..>::new(..)`, also in
  struct literals, patterns, turbofish arguments and macro arguments; a
  macro body that is not an expression list gets a token-level rewrite), or
  as the qualified `<Declared>::..` in expression position when the declared
  type is not a plain path; items nested in the method body — a local
  `impl`/`trait` with its own `Self` — are left alone), with the whole head
  extracted before a stream opens. A guard requiring an identity is accepted
  when either the struct or the method provides one.
- A `#[routes]` MCP service accepts struct-level `#[inject(identity)]` /
  `#[inject(request)]` fields (#1210), reusing the `#[controller]` items
  (request-data extractor, `bind_request`, façade, `guard_identity`) and
  emitting `McpRoutes::request_scope` when the service has any. The witness
  `W` of the generated `McpService<S, W>` impl starts with the request-data
  marker (`((),)` for a plain service).
- `#[controller]` meta module gains `HAS_REQUEST_SCOPE`, `request_identity`
  and `unscoped_request_data`, and the request-data type implements `Clone`
  through the hidden `CloneVia<__M>` bound (so a non-`Clone` request-scoped
  field still compiles on an HTTP controller and only fails where a clone is
  needed).

### Changed

- `#[routes]` post-auth guard contexts are built with
  `GuardContext::from_parts` (#1213), then given the peer address
  snapshotted when the request was split: an `#[inject(request)]` extractor
  that removes or replaces `ConnectInfo` does not change what the guards see
  (the pre-auth guards read the same snapshot).
- Internal: the HTTP, MCP and gRPC codegen is consolidated (#1212) — one member model (`parse_member`/`MemberRules`), one
  decorator storage layout for MCP and gRPC (`MemberDecoSets`), one
  façade-binding emitter (`identity_path`) and one registration emitter
  (`registration`: `EndpointDeps` fold + witness). Witness shapes and
  generated behaviour are unchanged, with three deliberate drifts on MCP
  services: impl-level guards are now built before impl-level
  interceptors (the gRPC order — construction only, the execution order
  is untouched); when one member carries two errors (e.g. an unknown
  attribute and an `#[inject(identity)]` parameter beside a struct-level
  identity) the identity error is reported first; the hidden MCP decorator
  storage is one `__R2eMcpDeco_<Service>_<member>` set per member plus one
  `__R2eMcpCtrlDeco_<Service>_ctrl` set (gRPC: `__R2eGrpcDeco_…` /
  `__R2eGrpcCtrlDeco_…`) instead of one flat product struct.
- MCP and `#[grpc_routes]` decorator expressions can name `Self`
  (`#[guard(AllowAll = Self::make_guard())]`): the prebuilt sets are
  constructed by associated functions of the service type. A non-inferable
  spec is reported at every site, including an impl-level `#[guard]` /
  `#[intercept]` (#1212).

## [0.9.0] - 2026-10-31

### Breaking

- `#[r2e::main]`, `#[r2e::test]` and `#[r2e::test_suite]` no longer call
  `init_tracing_from_config()`, and their `tracing = …` argument is removed:
  writing it is a compile error naming the migration page. The subscriber is
  installed by `build_state()` from the `tracing:` section
  (`tracing.enabled: false` to install nothing). This is a change of the
  macro **syntax**, so it propagates as usual. Migration:
  `docs/migration/tracing-single-path.md`.
- `#[mcp_routes]` codegen targets the state-generic `McpService<S, W>` of
  `r2e-mcp` (`routes(state, ctx)`): it emits one `FromRequestPartsVia<S, M>`
  bound per member with an `#[inject(identity)]` parameter, folds the
  markers into the witness `W`, and runs the extractor on the call's request
  parts, mapping its `Rejection` into `McpError`. The macro syntax is
  unchanged, but this bump **propagates** (unlike a pure `r2e-core` codegen
  change): `#[mcp_routes]` reaches apps through the `r2e-core` prelude, so a
  patch re-pin of `r2e-core` would hand the new expansion to an app still on
  `r2e-mcp` 0.9 after a plain `cargo update` and break its build (#1092's
  shape). Migration: `docs/migration/mcp-identity.md` (#1175).

### Changed

- `#[r2e::test_suite]` installs the subscriber with `init_tracing_from_config()`
  (the `tracing:` section of `application.yaml`, built-in defaults when there
  is none) instead of `init_tracing()`, like `#[r2e::test]` and the entry
  points. Identical for a project without a `tracing:` section.

## [0.8.0] - 2026-10-25

### Breaking

- Generated code builds `Routes` / `MethodRoutes` and attaches
  `#[middleware]` through `MethodRoutes::middleware_fn[_with_state]`; a
  `#[middleware(f, state)]` function now receives `Arc<Self>` as its first
  argument instead of `State<Arc<Self>>`. Handler registration closures take
  `(state, Request)` explicitly — no backend routing type is named in the
  expansion. Migration: `docs/migration/routes-newtype.md`.

## [0.7.1] - 2026-10-24

### Added

- Controller-level `#[middleware]` / `#[layer]` (#1074): placed on the
  `#[routes]` impl block (below `#[routes]`), they wrap every route, `#[sse]`
  and `#[ws]` method of the controller, outside the method-level layers.
  `#[fallback]` routes are skipped (`Router::fallback` takes no per-route
  layers); an impl block with no other route is a dead-configuration compile
  error. `#[grpc_routes]` / `#[mcp_routes]` still reject both attributes.
- `#[middleware(fn, state)]` (method and impl level) emits
  `from_fn_with_state` with the controller core, so `fn` takes
  `State<Arc<Self>>`.
- `#[layer(|this: &Self| expr)]` (method and impl level) builds the layer from
  the controller core, once at route registration.

### Fixed

- Stacking two error-passthrough layers on one route (e.g. two
  `DefaultBodyLimit`s) no longer fails with E0284: every generated `.layer`
  call pins its error type to `Infallible`, which `Router::route` already
  required.
- A `#[derive(Params)]` struct as the last handler argument is no longer taken
  for an unmapped request body (#1170): `#[routes]` gates
  `request_body_unmapped` on an autoref probe for `ParamsMetadata`, so GET and
  POST routes ending in a Params struct stop logging the boot-time
  `MissingRequestBody` OpenAPI warning. A real body extractor without
  `RequestBodySchema` is still flagged.

## [0.7.0] - 2026-10-15

### Breaking

- The generated code targets `r2e-core` ≥ 0.7.1 and `r2e-mcp` ≥ 0.7.0 (#1092):
  `#[routes]` passes on the `Rejection` that `__maybe_validate` returns unboxed
  since r2e-core 0.7.0 (#1086) instead of dereferencing a `Box`, and
  `#[mcp_routes]` fills the `meta` field of `ToolRoute` / `ResourceRoute` /
  `PromptRoute` (r2e-mcp 0.7.0). Both changes were in the repository when those
  crates shipped, but `r2e-macros` 0.6.0 on crates.io predates them, so `r2e`
  0.7.0 / 0.8.0 taken from the registry failed on every `#[routes]` handler
  with validation (`E0614: type \`Rejection\` cannot be dereferenced`) and
  every `#[mcp_routes]` impl (missing field `meta`). The direct consumers
  re-pin this version in the same release: `r2e-core` 0.7.1, `r2e-executor`
  0.7.1, `r2e-openapi` 0.7.1, `r2e` 0.8.1.

### Added

- `#[tool(meta = …)]`, `#[resource(meta = …)]`, `#[prompt(meta = …)]`: an
  expression `Into<MetaObject>` (typically `meta!({ … })`) advertised as the
  member's `_meta` (r2e-mcp 0.7.0, task #1073).

### Changed

- `#[bean]` emits `#[allow(clippy::new_without_default)]` on a zero-argument
  constructor: the bean graph calls it, so users no longer need a `Default`
  impl (or a hand-written `allow`) to keep clippy quiet.
