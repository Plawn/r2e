# Changelog — r2e-mcp

All notable changes to `r2e-mcp` are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); the version is this
crate's own (pre-1.0: a breaking change bumps the minor, anything else the
patch).

Write entries under `[Unreleased]` in the PR that makes the change. A release
PR (`scripts/bump-version.sh`) turns that section into `[X.Y.Z] - date`, and
`.github/workflows/release.yml` publishes the crate, tags `r2e-mcp-vX.Y.Z` and
uses the section as the GitHub release notes.

Up to 0.6.0 the whole workspace was released in lockstep; that history lives
in the root [`CHANGELOG.md`](../CHANGELOG.md).

## [Unreleased]

## [0.17.0] - 2026-12-27

### Changed

- Built against `r2e-core` 0.14.0 — its breaking changes surface through this crate's re-exports (see [`r2e-core/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-core-v0.14.0/r2e-core/CHANGELOG.md)).
- Built against `r2e-macros` 0.16.0 — its breaking changes surface through this crate's re-exports (see [`r2e-macros/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-macros-v0.16.0/r2e-macros/CHANGELOG.md)).
- Built against `r2e-security` 0.15.0 — its breaking changes surface through this crate's re-exports (see [`r2e-security/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-security-v0.15.0/r2e-security/CHANGELOG.md)).
- Built against `r2e-test` 0.15.0 — its breaking changes surface through this crate's re-exports (see [`r2e-test/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-test-v0.15.0/r2e-test/CHANGELOG.md)).

## [0.16.0] - 2026-12-16

### Breaking

- `McpAuthConfig` gains the public field `jwks_min_refresh_interval_secs`
  (#1487). Migration: a struct literal listing every field adds
  `..Default::default()` (or the field, `None`); configuration files are
  unaffected.

### Added

- An MCP member declared `-> Result<X, E>` accepts a `#[derive(ApiError)]`
  type (any `IntoHttpResponse`) as `E`, mapped by its HTTP status (#1645;
  table in `docs/features/25-mcp.md`). Errors that were `Into<McpError>` keep
  their mapping. `http_error_to_mcp` does the same by hand. Needs the
  matching `r2e-macros` and `r2e-core`.

- `r2e_mcp::rmcp_noise() -> Vec<Suppress>`: the `tracing` layers `McpServer`
  contributes (one rule per known-benign rmcp ERROR event), as a public
  function (#1493). An application that installs its own subscriber —
  before the builder, or under `tracing.enabled: false` — never received
  them, so the two rmcp drain ERRORs surfaced in its logs; it now adds
  `.with(r2e_mcp::rmcp_noise())` to its own stack. `McpServer::setup`
  contributes the same function's result.

- `McpAuthorizer`, a bean the `McpServer` plugin provides (#1486): the `/mcp`
  request check, for a REST API served next to the endpoint.
  `authorize(&HeaderMap).await -> Result<McpPrincipal, Response>` runs what
  the `/mcp` auth layer runs (`mcp.allowed-origins`, bearer/Basic read, the
  `McpTokenValidator` bean, `enforce-azp` + per-client `allowed-scopes`,
  `required-scopes`) and on refusal returns the `/mcp` response itself
  (status, `WWW-Authenticate` challenges, OAuth body). The `/mcp` layer now
  calls the same value, so the two cannot drift. Without `mcp.auth` the bean
  is disabled and fails closed (503); `is_enabled()` tells. Exported from the
  crate root and the MCP prelude; the plugin's `Provided` tuple gains the
  element (consumers never name it).

- `mcp.auth.jwks-min-refresh-interval-secs` (`McpAuthConfig::jwks_min_refresh_interval_secs`):
  the minimum delay between two JWKS re-reads of the JWT validator, passed
  through to `SecurityConfig::jwks_min_refresh_interval_secs` (#1487).
  Default unchanged (10 s). Set it to 0 or 1 in tests that rotate signing
  keys, so a token signed by a brand-new key is not refused with 401 for
  10 s after the last read.

- `McpViewFilter::listed_all(&self, members: &[McpMember<'_>], view:
  &McpView<'_>) -> Vec<bool>` (#1485): the list decision taken **once per
  list request** over the whole list, for a filter that ranks (the top N by
  usage) or resolves its caller once per list instead of once per member.
  `members` is one family per call — everything `tools/list`,
  `resources/list`, `resources/templates/list` or `prompts/list` would
  otherwise carry, after groups, `visible`, shadowing and
  `mcp.auth.filter-members`, in list order; the result is one `bool` per
  member. A provided method: the default asks `listed` about each member, so
  existing filters compile and behave unchanged. Under `mcp.page-size` it
  receives the whole list on every page request, and a decision that changes
  between two pages invalidates the cursor (`-32602`). Lookups by name are
  not concerned (`visible` only).

- `McpLoopback::session_auto()` (feature `loopback`, #1483): open a loopback
  session without imposing its id. Same builder as `session(id)`
  (`.identity(..)`, `.extension(..)`, `.connect()`); the id is drawn at
  connect by the generator HTTP session ids come from (a random v4 UUID),
  claimed like a chosen id — never shared with a live session, HTTP or
  loopback; one draw per connect, a taken id is `SessionInUse` — and read
  back from `LoopbackSession::id()`. For in-process
  sessions whose meaningful id (a chat thread, a service key) must be carried
  by several live sessions at once, e.g. a tool calling back into the thread
  that carries it: the logical id travels as a typed `.extension(..)`
  (`ToolCall::extension::<T>()`) instead of fabricated unique ids.
  `connect(id, ..)` and `session(id)` are unchanged, `SessionInUse` on a held
  id included.

### Changed

- The `mcp.auth.allowed-algorithms` default (RS256, ES256, PS256) now comes
  from `r2e_security::DEFAULT_ALLOWED_ALGORITHMS` instead of a list of its own
  (#1538). Same algorithms, no behaviour change.

### Fixed

- With a session store, a request on a session id sent right after its
  restore and `DELETE` on the same instance answers `404` like any ended
  session, not `500` (#1656). Nothing to change.

- `mcp.auth.scope-claim` accepts a dotted path (`a.b` reads
  `{"a": {"b": "…"}}`), resolved like `roles-claim` (#1647). A claim literally
  named with the dots still wins. `scope-claim: roles` now reads the `roles`
  claim (it read nothing).

- `mcp.auth.roles-claim` (`ScopePolicy::roles_claim`) accepts a dotted path
  (#1484). `roles-claim: realm_access.roles` — the natural Keycloak spelling —
  used to look up a top-level claim literally named `realm_access.roles` and
  silently read no role. The value is now resolved as: a top-level claim
  literally named so (dots included) when the token carries one, then the
  typed claims (`roles`, `scope`, `realm_access.roles`,
  `resource_access.<id>.roles` — `roles-claim: roles`, the Entra recipe, read
  nothing either), then the path walked through nested custom claims
  (`app.authz.groups`). An absent claim still reads as no role.

### Changed

- Built against `r2e-core` 0.13.0 — its breaking changes surface through this crate's re-exports (see [`r2e-core/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-core-v0.13.0/r2e-core/CHANGELOG.md)).
- Built against `r2e-security` 0.14.0 — its breaking changes surface through this crate's re-exports (see [`r2e-security/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-security-v0.14.0/r2e-security/CHANGELOG.md)).
- Built against `r2e-test` 0.14.0 — its breaking changes surface through this crate's re-exports (see [`r2e-test/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-test-v0.14.0/r2e-test/CHANGELOG.md)).

## [0.15.1] - 2026-11-29

### Changed

- Crate README refreshed in the documentation audit (#171). No code change.

## [0.15.0] - 2026-11-24

### Breaking

- `IntoResourceResult::into_resource_result` and `ResourceFuture` yield a
  `ReadResourceResult` instead of `Vec<ResourceContents>` (#1474). Resource
  methods and `DynamicResource` handlers are unaffected. A hand-written
  `IntoResourceResult` impl, or a hand-built `ResourceRoute::invoke` closure,
  wraps its contents: `Ok(ReadResourceResult::new(contents))`. Needs the
  `r2e-macros` release that ships with this one.
- `McpError` gains the variant `Rpc(ErrorData)` (#1468). An exhaustive
  `match` on `McpError` adds an arm for it; constructing and returning
  errors is unaffected.

### Added

- A resource sets the cache fields of the `resources/read` result (#1474),
  at three levels: declared — `#[resource(ttl = "30s", cache_scope =
  "private")]`, `DynamicResource::ttl(Duration)` / `.cache_scope(..)`;
  computed per read — `ResourceRead<T>` wraps any resource return and adds
  `ttl(Duration)` (`ttlMs`) and `cache_scope(CacheScope)`, overriding the
  declaration field by field; or the whole `ReadResourceResult`, returned
  from a `#[resource]` or a `DynamicResource` handler and sent as written.
  `ReadResourceResult` and `CacheScope` are re-exported; `ResourceRead` is in
  the prelude.
- `WithMeta<T>` (in the prelude): wraps the return of a `#[tool]`,
  `#[resource]` or `#[prompt]` (or of a dynamic member's handler) and sets
  `_meta` on its result; the wrapped value keeps its own conversion (#1474).
- `McpTestClient::read_resource_raw(uri)`: the `resources/read` result as
  received (`ttl_ms`, `cache_scope`, `meta`) (#1474).
- `McpError::Rpc(ErrorData)`, `McpError::rpc(code, message, data)` and
  `From<ErrorData> for McpError` (#1468): a handler returns a finished
  JSON-RPC error and the client receives its code, message and `data` as
  written — tools (as a JSON-RPC error, not an `isError` result), resources,
  prompts, `#[method]` members and completion providers, catalog and dynamic
  members, every transport. `ErrorData` is re-exported at the crate root.
  The named variants keep their mapping.
- `McpViewFilter::listed` (#1467), default `true`: asked on lists only, about
  members `visible` accepted, it leaves a member out of the lists while it
  still answers by name. A filter that does not override it is unchanged —
  hidden at list and at lookup. Covers the three families, catalog,
  session-private and registry members, `mcp.stateless` and the loopback.

### Changed

- Built against `r2e-core` 0.12.0 — its breaking changes surface through this crate's re-exports (see [`r2e-core/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-core-v0.12.0/r2e-core/CHANGELOG.md)).
- Built against `r2e-test` 0.13.0 — its breaking changes surface through this crate's re-exports (see [`r2e-test/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-test-v0.13.0/r2e-test/CHANGELOG.md)).
- Built against `r2e-security` 0.13.0 — its breaking changes surface through this crate's re-exports (see [`r2e-security/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-security-v0.13.0/r2e-security/CHANGELOG.md)).

## [0.14.0] - 2026-11-22

### Breaking

- `McpRoutes` gains the public field `methods: Vec<MethodRoute>` (#1444).
  Generated code is unaffected; a hand-built `McpRoutes { .. }` literal adds
  `methods: Vec::new()`.

### Added

- Extension JSON-RPC methods (#1444): `#[method(name = "…")]` members of a
  `#[routes]` MCP impl serve methods MCP itself does not define
  (`skills/list`, a vendor method) with the guards, roles, scopes
  (`scopes` / `any_scopes`) and identity of a tool. Parameters: `Params<T>`
  (`T: Deserialize`), `MethodCall`, `CancelToken`, `McpSession`, `Progress`;
  returns `serde_json::Value`, `Json<T>`, `()` or `Result<_, E:
  Into<McpError>>` (`IntoMethodResult`). Served over stateful HTTP,
  `mcp.stateless` and loopback; an undeclared method stays `-32601`.
- `McpServer::with_extension(id, settings)` advertises a protocol extension
  under `capabilities.extensions` in `initialize` and `server/discover`
  (#1444). `skills/*` and `tasks/*` are only routed once their extension is
  advertised; startup refuses a `#[method]` so named without it, a core MCP
  method name, a duplicate method name and non-object settings.
- Test client: `McpTestClient::call_method` / `call_method_raw` (#1444).
- Loopback request extensions (#1445): `McpLoopback::session(id)` returns a
  `LoopbackConnect` builder — `.identity(..)`, `.extension(value)`,
  `.connect()`. Extensions ride the request parts of every message of the
  session and read as over HTTP (`ToolCall::extension`,
  `SessionInit::extension`, `#[inject(request)]`, guards, tenant resolvers).
  `connect(id, identity)` is unchanged.
- Groups on dynamic members (#1446): `.group(name)` / `.opt_in_group(name)`
  on `DynamicTool`, `DynamicResource` and `DynamicPrompt`, session-private or
  in `McpRegistry`; the group is switched per session with
  `enable_group` / `disable_group` / `SessionToolset`, registry members
  included. A name declared with two different `opt_in` values is the new
  `McpMemberError::GroupMismatch` (the enum is `#[non_exhaustive]`).
- Per-request view filter (#1446): `McpServer::view_filter::<T>()` with
  `T: McpViewFilter` decides on every list and lookup which members exist
  for the caller (`McpMember`, `McpView`); a hidden member answers like an
  unknown one. Works under `mcp.stateless`.
- `McpSession::notify_list_changed()` re-announces the three lists to one
  session (#1446).

### Changed

- `McpSession::groups()` also lists the groups only dynamic members declare,
  after the catalog's (#1446).
- `McpSession::apply(SessionToolset)` adds members before switching groups,
  so one batch can add a member and enable its group (#1446).
- `enable_group` / `disable_group` accept a group declared only by a dynamic
  member; a name no member declares is still `UnknownGroup` (#1446).

### Changed

- Built against `r2e-core` 0.11.0 — its breaking changes surface through this crate's re-exports (see [`r2e-core/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-core-v0.11.0/r2e-core/CHANGELOG.md)).
- Built against `r2e-security` 0.12.0 — its breaking changes surface through this crate's re-exports (see [`r2e-security/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-security-v0.12.0/r2e-security/CHANGELOG.md)).
- Built against `r2e-test` 0.12.0 — its breaking changes surface through this crate's re-exports (see [`r2e-test/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-test-v0.12.0/r2e-test/CHANGELOG.md)).

## [0.13.0] - 2026-11-17

### Breaking

- `McpClient::elicit` takes a key before the message:
  `client.elicit::<T>("confirm", "Really?")`. The key names the question
  within the call, which is what lets a sessionless client answer it on a
  retry (see *Added*). Migration: add a constant, distinct key at each
  `elicit` site (`format!("item-{id}")` inside a loop). `elicit_url` is
  unchanged — its `elicitation_id` is the key.
- `ElicitError` has a new variant, `InputRequired`; exhaustive matches need an
  arm (propagate it).
- `McpAuthConfig` gains the public fields `public_clients` and `enforce_azp`
  (#1424). Migration: a struct literal listing every field adds
  `..Default::default()` (or the two fields, `None`); configuration files are
  unaffected.

### Added

- Multi-round-trip requests (MRTR, SEP-2322): elicitation for sessionless
  2026-07-28 clients, on tools, prompts and resource reads. An unanswered
  `elicit` answers the call with `input_required` (questions by key + a sealed
  `requestState`); the client retries with `inputResponses` and the member
  runs again from the top. Nothing is stored server-side; the state is signed,
  expires after `mcp.elicitation-timeout-secs` and is bound to the caller, the
  member and its arguments. Opt-in: `mcp.request-state-key` (≥ 32 bytes, boot
  error otherwise) or `McpServer::with_request_state_key`; without a key these
  clients keep getting `ElicitError::NoChannel`. `mcp.mrtr-max-rounds`
  (default 10) caps the rounds of one call. Session-based clients keep the
  live path.

- `r2e_mcp::testing::McpTestClient` (#1245, feature `testing`): an MCP client
  for `r2e_test::TestApp`. `use r2e_mcp::testing::McpTestExt;` then
  `app.mcp().await` opens a real session on the mounted endpoint over the
  loopback transport — no JSON-RPC envelope, no SSE parsing. Identity mirrors
  HTTP: anonymous by default, `.as_user(sub, roles)` (+ `.with_scopes`) mints
  a bearer from the app's `TestJwt`, bound to the endpoint's resource URI, and
  sends it through the real token validator; `.bearer(token)` and
  `.as_principal(..)` cover the edge cases, `.try_connect()` returns the
  refusal. Helpers: `list_tools` / `tool_names`, `call_tool::<Out>` (decodes
  `structuredContent`, else the first text block), `call_tool_text`,
  `call_tool_raw`, `list_resources`, `list_resource_templates`,
  `read_resource(_text)`, `list_prompts`, `get_prompt`; failures come back as
  `McpTestError` (`Rpc` / `Tool` / `Decode` / `Transport`). Server
  notifications are recorded: `notifications()`, `wait_for(..)`,
  `wait_for_within(..)` over `McpNotification` (list changes, resource
  updates, progress).
- `mcp.auth.public-clients` (#1424): several pre-registered public clients,
  one per client family. The DCR shim answers with the `client_id` of the
  first entry whose `redirect-uri-allowlist` covers every requested redirect
  URI (and that entry's scope); URIs split across entries, or covered by
  none, are a `400 invalid_redirect_uri` — as is a `redirect_uris` entry that
  is not a string. `public-client-id` is unchanged and
  exclusive with it (boot error when both are set). `audience: client-id`
  accepts every declared id. Config type: `McpPublicClientConfig`.
- `mcp.auth.enforce-azp` (#1424, default `false`): a bearer token whose `azp`
  (`client_id` when the token has no `azp`) is not a declared client is
  refused (401, `cause=claims`). Per-client `allowed-scopes`: a token's
  effective scopes are capped to the list before `required-scopes`,
  `#[tool(scopes)]` and `filter-members`. Both apply to HTTP and loopback
  bearers; neither is available with `token-validation: userinfo` (boot
  error). A present but malformed `azp` (not a non-empty string) is refused
  rather than falling back to `client_id`. `allowed-scopes` caps scopes, not
  roles: combining it with a `roles-claim` that is the scope claim is a boot
  error.
- `McpPrincipal::client_id()`: the client a token was issued to.
- Logs: the DCR shim line carries the chosen `client_id` (and
  `split_across_clients` on a refusal); the `MCP request` DEBUG line carries
  `azp` — also when a validated token is then refused (client policy,
  `required-scopes`).
- `LoopbackSession<H = ()>`: a loopback session is generic over its rmcp
  `ClientHandler` (source-compatible — `McpLoopback::connect` still returns
  `LoopbackSession`).

### Changed

- `rmcp` 3.8 → 3.9.
- Feature `testing` now implies `loopback`.

## [0.12.0] - 2026-11-10

### Added

- `McpServer::preset(McpConfig)` (#1291): a library's defaults for the `mcp.*`
  section, below the application file, itself below the builder setters. The
  plugin resolves the three tiers through `r2e_core::config::Layered`
  (`mcp.auth`, a section with required keys, is taken whole from the highest
  tier that sets it — as before); observable precedence of the existing
  setters is unchanged.

### Changed

- `mcp.allowed-origins` and `mcp.cors.allowed-origins` use the origin grammar
  and matcher shared with the `Cors` plugin
  (`r2e_http::layers::{validate_origin, origin_allowed, allow_origins}`,
  #1288). Every entry is validated at boot: a malformed origin (path, query,
  missing scheme, empty host, non-numeric port) is a `PluginBuildError`
  naming the key instead of an entry that silently never matches. Valid
  configurations behave as before; `scheme://host:` (empty port) no longer
  matches `scheme://host:*`.

### Fixed

- A struct-level identity rejected with a 401 that already carries a `Bearer`
  challenge (`AuthenticatedUser` since #1173) gets `resource_metadata="…"`
  merged into that challenge (RFC 9728 §5.1) instead of being left without
  the PRM URL; the `mcp.auth` Bearer / Basic challenges are only appended
  when the rejection carries none of that scheme. The values are parsed as
  RFC 9110 challenge lists first (several challenges in one value, quoted
  commas, case-insensitive scheme and parameter names, whitespace around
  `=`), so a `Bearer …, Basic …` value is completed on the Bearer and the
  Basic is not duplicated.

### Added

- Feature `loopback` (#1076): an in-process transport on the MCP endpoint.
  The plugin provides the `McpLoopback` bean; `connect(session_id,
  LoopbackIdentity)` opens a real session (same handler, catalog,
  `McpSessions`, guards, roles, scopes, `McpSessionInit`) and returns a
  `LoopbackSession` (derefs to rmcp's `RunningService<RoleClient, ()>`).
  Identities: `Anonymous`, `Bearer` (validated by the plugin's
  `McpTokenValidator`, `required-scopes` applied) and a trusted `Principal`;
  struct-level request scopes run on the synthesized request. Errors are
  `LoopbackError`. Compiles rmcp's `client` role — no new crate — and is off
  by default. `McpServer::Provided` gains a 5th element (`McpLoopback`) under
  the feature only.
- `McpPrincipal::trusted(user, scopes)`: a principal the process vouches for
  (no token; `token_hash` is `0`).
- `r2e_mcp::CallToolRequestParams` re-export (feature `loopback`) for
  loopback callers.
- `mcp.session.idle-timeout-secs` / `McpServer::with_session_idle_timeout`
  (#1244): the Streamable HTTP session idle timeout (rmcp's
  `SessionConfig::keep_alive`, previously hard-wired to 300 s; `0` = never),
  so a tool call that stays silent longer than 5 minutes is no longer cut
  mid-flight. New `McpSessionConfig` section type. Loopback sessions are
  unaffected. Docs: `docs/features/25-mcp.md` § Configuration.
- `McpSessionStore` (#1244): pluggable persistence of Streamable HTTP
  sessions, so an `Mcp-Session-Id` survives a restart, an idle eviction or a
  hop to another instance behind a load balancer. `load`/`store`/`delete`
  over opaque bytes with a TTL (`McpSessionStoreError`,
  `McpSessionStoreFuture`); set with `McpServer::with_session_store` or an
  `Arc<dyn McpSessionStore>` bean; `InMemoryMcpSessionStore` for dev/tests.
  The handshake and the owning subject are written at `initialize` and
  re-armed at half-life of `mcp.session.store-ttl-secs`
  (`McpServer::with_session_store_ttl`, default 1800; `0` and `stateless` +
  store are boot errors). A restored session runs `McpSessionInit` again
  with `SessionInit::is_restored()`; only the subject that opened it can
  restore or delete it (rmcp's `404` otherwise, no oracle). Loopback
  sessions are never written. Docs: `docs/features/25-mcp.md` § "Session
  persistence".

### Changed

- Built against `r2e-core` 0.10.0 — its breaking changes surface through this crate's re-exports (see [`r2e-core/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-core-v0.10.0/r2e-core/CHANGELOG.md)).
- Built against `r2e-security` 0.11.0 — its breaking changes surface through this crate's re-exports (see [`r2e-security/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-security-v0.11.0/r2e-security/CHANGELOG.md)).
- Built against `r2e-test` 0.11.0 — its breaking changes surface through this crate's re-exports (see [`r2e-test/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-test-v0.11.0/r2e-test/CHANGELOG.md)).

## [0.11.0] - 2026-11-04

### Breaking

- MCP services are declared with `#[routes]` (#1215, via `r2e-macros`):
  an impl whose members are `#[tool]`/`#[resource]`/`#[prompt]`/
  `#[completion]` is an `McpService`. One type exposes one port: MCP members
  next to HTTP routes are a compile error — serve HTTP and MCP from two types
  over the same beans. **`#[mcp_routes]` is removed** (no alias).
  Migration: rename `#[mcp_routes(...)]` to `#[routes(...)]` — same
  arguments, same members, same generated code; an MCP service with no
  member is no longer expressible (an impl with no member reads as HTTP).
  Docs: `docs/features/25-mcp.md` § One port per type, `llm/mcp-server.md`.
  - `McpService` trait: new required `fn construct(state: &T, ctx:
    &BeanContext) -> Self`, and `routes` takes the core —
    `fn routes(state: &T, core: Arc<Self>, ctx: &Arc<BeanContext>) ->
    McpRoutes`; the builder takes the core from its per-type core store
    (constructed through `construct` on first use). `#[routes]` generates
    both; a hand-written impl moves its `from_context` call into `construct`
    and uses the `core` argument.
  - `AppBuilderMcpExt::register_mcp_service` / `try_register_mcp_service`
    now also require `S: Send + Sync` (the stored core is shared).

- MCP members now run on the request façade, exactly like HTTP handlers
  (#1210). In a member body `Self` names the façade:
  name an associated item of the service through the service type
  (`MyTools::HELPER()`, not `Self::HELPER()`), and a member whose signature
  exposes `Self` (`-> Self`, `Option<Self>`, …) is a compile error naming the
  rule. Members that only use `self.<field>` and `self.<method>()` are
  unaffected.
- The `McpService<S, W>` witness `W` starts with the request-data marker: a
  service without identity is `McpService<S, ((),)>`, no longer
  `McpService<S, ()>`. `.register_mcp_service::<Svc>()` infers it; only
  hand-written bounds (`S: McpService<State, ()>`) need to become generic
  over `W` (`S: McpService<State, W>, W`).

### Added

- **Struct-level identity: one caller for the whole endpoint** (#1210).
  `#[inject(identity)]` and `#[inject(request)]` *fields* on an MCP
  service follow the `#[controller]` contract (same
  attributes, same extractors, `#[request_helper]`, `self.<field>` in every
  member) and are extracted **once per HTTP request** in a layer on `/mcp`,
  before rmcp parses the body: the endpoint fails closed as a whole —
  `initialize` included, no session opened — with the extractor's own HTTP
  rejection; `Option<T>` admits anonymous requests with `None`. Every
  registered service's scope runs on every request; `OPTIONS` is skipped.
  - `#[roles]`/`#[all_roles]` on a member check the struct identity
    (`RoleBasedIdentity`); the member lists are filtered for it, as under
    `mcp.auth` (`mcp.auth.filter-members` keeps its meaning when `mcp.auth`
    is on).
  - A session is bound to the struct identity's subject (`Identity`): another
    subject presenting it gets `404 Not Found`, as with the `mcp.auth`
    principal — never both bindings on one request.
  - Under `mcp.auth` the field may be `McpPrincipal` (the deposited
    principal, validated once). An app identity's bare `401` gets the
    `mcp.auth` `WWW-Authenticate` challenge appended.
  - Request-scoped field types must be `Clone` (each member binds its façade
    from the deposited data); the check lands at
    `.register_mcp_service::<Svc>()`.
  - Internals, `#[doc(hidden)]` under `__macro_support`: `RequestScope`,
    `deposit_request_data`/`request_data`, `CallerProbe` and `McpCaller`.
  - Docs: `docs/features/25-mcp.md` § Identity → *Struct-level identity*,
    `llm/mcp-server.md`.

### Fixed

- More `mcp.*` keys fail fast at boot instead of misbehaving at request time
  (#1204). The error names the key and the offending value; the config types
  are unchanged.
  - `mcp.auth.scopes-supported` / `mcp.auth.required-scopes`: an empty entry,
    or a character outside the RFC 6749 §3.3 scope-token grammar (space, `"`,
    `\`, control or non-ASCII), is rejected. An entry like `"openid profile"`
    used to reach clients as-is and make IdPs answer `invalid_scope`.
  - `mcp.auth.jwks-url`, `authorization-endpoint`, `token-endpoint`,
    `userinfo-endpoint`, `introspection-endpoint`: must be an absolute URL
    with a host, and `https` unless `mcp.auth.allow-insecure: true`. An
    empty `jwks-url` (what `${MCP_JWKS_URL:}` resolves to) still means
    "resolve from discovery"; an empty explicit endpoint is a boot error.
  - `mcp.allowed-hosts` (and `McpServer::with_allowed_hosts`): an empty list,
    an empty entry, or an entry with leading/trailing whitespace is rejected.
    rmcp reads an empty list as "Host check off", so `[]` (or a `${VAR}` that
    resolved to nothing) used to turn off the DNS-rebinding protection
    without saying so; a padded entry never matches a `Host` header and
    would 403 every request.

### Added

- Auth observability (#1206): an OAuth flow that fails can be diagnosed from
  the server logs. No line carries a token.
  - Every refused credential logs one WARN `MCP request rejected` with its
    `cause` (`malformed_header`, `malformed_token`, `missing_kid`,
    `unknown_kid`, `algorithm_refused`, `invalid_signature`,
    `token_expired`, `claims`, `insufficient_scope`, `jwks_unavailable`, …)
    and the validator's `detail`. A request without credentials, the normal
    first leg of every OAuth flow, is DEBUG. The wire `error_description`
    stays coarse.
  - One DEBUG `MCP request` line per request: JSON-RPC method, HTTP status,
    auth outcome. The method is taken from the bytes rmcp itself reads (the
    body is tapped, never buffered ahead of it; bounded to the known MCP
    methods), so a request refused on its headers or credentials costs no
    body read. It complements `HttpTrace`'s summary and runs inside its span.
  - One line per DCR shim call: INFO on success, WARN on a refusal or dropped
    redirect URIs. The line is bounded whatever the unauthenticated caller
    sends: `client_name` is clipped, dropped URIs appear as a count plus a
    short clipped sample.
  - A validator that never got initialised (`after_build` did not run) is one
    WARN `MCP request rejected` with cause `validator_not_initialised`, not a
    bare ERROR beside it.
  - The DCR shim's registration response echoes the advertised scopes as
    `scope`.
  - Boot WARNs when the DCR shim is on and the protected-resource metadata
    advertises no scope, naming `mcp.auth.scopes-supported`: clients then
    pick a scope of their own and the IdP answers `invalid_scope`.

### Changed

- The `register_mcp_service` configuration-error panic renders through
  `r2e_core::config::ConfigErrorReport` (#1214); the message is
  byte-identical.

- Built against `r2e-security` 0.10.0 — its breaking changes surface through this crate's re-exports (see [`r2e-security/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-security-v0.10.0/r2e-security/CHANGELOG.md)).

## [0.10.0] - 2026-10-31

### Breaking

- `McpServer` mounts `/mcp` and the `mcp.auth` well-known routes in the
  **Routes** stage (`after_routes` + `register_routes`) instead of wrapping
  the finished router (Finalize). Every app Graph layer installed with
  `add_layer` now wraps the endpoint: `HttpTrace` and metrics see MCP
  requests, and app-wide auth / rate-limit layers now gate `/mcp` and the
  well-known routes (exempt them there if they must stay reachable with
  `mcp.auth` alone). An app CORS layer now answers MCP preflights before the
  MCP one: it must allow the request headers `authorization, content-type,
  mcp-protocol-version, mcp-session-id, last-event-id` and expose
  `mcp-session-id, www-authenticate` (#1175).
- `McpService` is state-generic: `McpService<T: Clone + Send + Sync +
  'static, W = ()>` with `fn routes(state: &T, ctx: &Arc<BeanContext>) ->
  McpRoutes` (was `routes(ctx)`). Hand-written impls take the state
  argument; `#[mcp_routes]` impls are regenerated (#1175).
- `AppBuilderMcpExt<T, DepIdx>` → `AppBuilderMcpExt<T, W, DepIdx>` (bound
  `S: McpService<T, W>`). Call sites are unchanged
  (`.register_mcp_service::<Svc>()`); only code naming the trait's generics
  is affected (#1175).
- `#[inject(identity)]` on `#[tool]`/`#[resource]`/`#[prompt]`/`#[completion]`
  members is extracted through `FromRequestPartsVia` against the app state —
  the HTTP route contract — instead of being read from the request
  extensions. Under `mcp.auth` an `AuthenticatedUser` identity no longer
  reads the validated principal (it uses its HTTP extractor and needs the
  `Arc<JwtClaimsValidator>` bean, a compile error at `register_mcp_service`
  without it): declare `McpPrincipal` and read `principal.user`. Migration:
  [`docs/migration/mcp-identity.md`](../docs/migration/mcp-identity.md)
  (#1175).

### Added

- `mcp.max-protocol-version` / `McpServer::max_protocol_version(ProtocolVersion)`:
  cap the MCP revisions the server speaks. `server/discover` lists only the
  revisions up to the cap, `initialize` negotiates within it and a sessionless
  request whose `_meta` names a newer revision fails with `-32022` and the
  supported list. Unknown values fail at boot naming the known revisions.
  `ProtocolVersion` is re-exported at the crate root (#1183).
- `McpPrincipal` and `Option<McpPrincipal>` extract as `#[inject(identity)]`
  under the new `ViaMcpAuth` marker (re-exported at the crate root); a
  required principal missing from the request is a JSON-RPC `unauthorized`
  error naming `mcp.auth` (#1175).
- `McpPrincipal` implements `Identity` and `RoleBasedIdentity` (delegating to
  `principal.user`), so `#[roles]` and custom guards work on it (#1175).
- `McpPrincipal` is in `r2e_mcp::prelude` (and the facade prelude) (#1175).
- MCP members accept any identity an HTTP route accepts: app
  `FromRequestParts` types (including ones reading extensions an app layer
  inserted) and bean-backed extractors, checked at
  `register_mcp_service` (#1175).

### Changed

- Minimum `rmcp` is 3.8 (was 3.1): `initialize` negotiation is delegated to
  rmcp's `negotiate_initialize`, and `2026-07-28` (sessionless,
  `server/discover`) is served by default (#1183).
- The rmcp noise rules are contributed as `Suppress` tracing layers through
  `PluginSetupContext::tracing_layer` instead of the removed process-global
  `r2e_core::suppress_error` (see `docs/migration/tracing-single-path.md`).

### Fixed

- A stateless client disconnecting first (a `subscriptions/listen` SSE stream
  closed after the client's idle period) no longer logs
  `failed to send pending response during drain` at ERROR under R2E's tracing
  subscriber: rmcp ≤ 3.8 reports the closed oneshot channel of the per-request
  service at that level. `McpServer::setup` contributes a
  `Suppress::error` layer per `RMCP_NOISE` entry
  (`PluginSetupContext::tracing_layer`), installed with the subscriber by
  `build_state()`.
  Nothing leaks. A canary test pins the upstream behaviour so the rule is
  removed with the rmcp fix (#1185).

### Changed

- Built against `r2e-core` 0.9.0 — its breaking changes surface through this crate's re-exports (see [`r2e-core/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-core-v0.9.0/r2e-core/CHANGELOG.md)).
- Built against `r2e-security` 0.9.0 — its breaking changes surface through this crate's re-exports (see [`r2e-security/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-security-v0.9.0/r2e-security/CHANGELOG.md)).
- Built against `r2e-test` 0.9.0 — its breaking changes surface through this crate's re-exports (see [`r2e-test/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-test-v0.9.0/r2e-test/CHANGELOG.md)).

## [0.9.0] - 2026-10-25

### Changed

- Built against the `Routes` newtype of `r2e-core` / `r2e-http` (breaking
  there: `docs/migration/routes-newtype.md`); this crate's own API is
  unchanged.

- The MCP endpoint's CORS layer is built from `r2e_core::http::layers::cors`;
  this crate no longer depends on `tower-http` directly. No behaviour change.

- Built against `r2e-core` 0.8.0 — its breaking changes surface through this crate's re-exports (see [`r2e-core/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-core-v0.8.0/r2e-core/CHANGELOG.md)).
- Built against `r2e-test` 0.8.0 — its breaking changes surface through this crate's re-exports (see [`r2e-test/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-test-v0.8.0/r2e-test/CHANGELOG.md)).
- Built against `r2e-security` 0.8.0 — its breaking changes surface through this crate's re-exports (see [`r2e-security/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-security-v0.8.0/r2e-security/CHANGELOG.md)).

## [0.8.0] - 2026-10-12

### Changed

- Built against `r2e-core` 0.7.0 — its breaking changes surface through this crate's re-exports (see [`r2e-core/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-core-v0.7.0/r2e-core/CHANGELOG.md)).
- Built against `r2e-security` 0.7.0 — its breaking changes surface through this crate's re-exports (see [`r2e-security/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-security-v0.7.0/r2e-security/CHANGELOG.md)).
- Built against `r2e-test` 0.7.0 — its breaking changes surface through this crate's re-exports (see [`r2e-test/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-test-v0.7.0/r2e-test/CHANGELOG.md)).

## [0.7.0] - 2026-10-11

### Breaking

The endpoint gains a dynamic member registry (task #1073); the developer
migration is [`docs/migration/mcp-registry.md`](../docs/migration/mcp-registry.md).

- **Breaking: the MCP endpoint is mounted even with no `#[mcp_routes]`
  service** (`McpRegistry` can add every member after boot). An app that
  relied on the endpoint being absent must set `mcp.enabled: false`.
- **Breaking: `tools`, `resources` and `prompts` capabilities are always
  advertised** with `listChanged: true` (plus `completions`), stateless or
  not, whether or not the catalog holds a member of that family.
- **Breaking: `McpServer::Provided` grows to
  `(McpTokenValidator, McpResourceUpdates, McpSessions, McpRegistry)`.**
  Only code destructuring the plugin's provisions is affected.
- **Breaking: `McpSessionError` is renamed `McpMemberError`** (the error is
  shared by sessions and the registry); the old name stays as a type alias.
- **Breaking: `ToolRoute` / `ResourceRoute` / `PromptRoute` gain a public
  `meta` field** — struct literals building a route by hand add `meta: None`.
- The 401 reason for a request with no `Authorization` header reads
  `missing credentials` (was `missing bearer token`), now that HTTP Basic is a
  second scheme.

### Added

- **`McpRegistry`**: a plugin-provided bean to add, upsert or remove tools,
  resources and prompts every session — and every sessionless caller — serves
  after boot; `edit(|e| …)` applies a batch atomically and emits one
  `list_changed` per touched family to every live session and
  `subscriptions/listen` stream, with no per-session rebuild (the handler
  merges the session view and the registry view at request time). Precedence
  catalog > session-private > registry: a catalog key is never overridable
  (add fails; a pre-mount clash panics at boot); a session-private member
  shadows a registry namesake for that session only. Works before the mount,
  under `mcp.stateless` and with `mcp.enabled: false`.
- **`_meta` on MCP members**: `#[tool(meta = meta!({ … }))]` (also
  `#[resource]`, `#[prompt]`) and `DynamicTool/Resource/Prompt::meta(..)` pass
  a free-form `_meta` object through verbatim in the list entries (MCP Apps
  bind a tool to its `ui://` widget with `_meta.ui.resourceUri`); the `meta!`
  macro and `MetaObject` are re-exported from the prelude.
- **HTTP Basic auth** (`mcp.auth.basic.{username,password,realm,roles,scopes}`):
  stands alone (no issuer ⇒ no PRM/discovery/shim, `WWW-Authenticate: Basic`
  challenge) or composes with OAuth 2.1 (the `Authorization` scheme selects
  the path). The principal is built once at boot; compares are constant-time.
- **Transport session id on calls**: `ToolCall::session_id()` (also
  `ResourceCall`, `PromptCall`, `McpSession::id()`, `SessionInit::session_id()`)
  exposes the `Mcp-Session-Id` as a `SessionId`; `McpSessions::get(&id)` finds
  the live session back.
