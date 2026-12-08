# Transport Adapters — Adding a Wire Format to R2E

Status: **REFERENCE** — recorded 2026-07-09, verified against the code
2026-07-23; MCP added as the third wire adapter 2026-08-27. Read this before
wiring a new entry point (a wire protocol, a message-driven dispatcher,
anything that invokes endpoint methods from outside). Nothing here is pending
work: every mechanism described is implemented.

## The architecture in one paragraph

R2E is ports-and-adapters shaped. The **middle layer is transport-neutral
and already built**: the bean graph (`BeanContext`, `ContextConstruct`),
the decorator machinery (`DecoratorSpec`, `Interceptor<R>`,
`build_decorator`), and the compile-time dep checking (`EndpointDeps` +
`AllSatisfied`). A transport adapter supplies only what is genuinely
wire-specific: request extraction, error mapping to the wire's failure
type, routing syntax, and the serve loop. HTTP (`#[routes]`), gRPC
(`#[grpc_routes]`), MCP (`#[routes]` MCP members, `r2e-mcp`), and scheduled tasks
(`#[scheduled]`, timer-driven) are the existing adapters — use them as
references.

## What a new transport must provide

1. **A parsing + codegen macro** (in `r2e-macros`): a parser for the
   transport's own attributes plus an emitter. Members go through the shared
   member model — `parsing/member.rs`: `parse_member(method, &MemberRules)`
   returns a `MemberDef { name, fn_item, decorators, identity_param, doc,
   deprecated }` that the transport's member type embeds (`RouteMethod`,
   `SseMethod`, `WsMethod`, `McpTool`, `GrpcMethod` all do). `MemberRules`
   carries the per-transport differences (plugin registry, disallowed
   attributes, member markers, legacy identity, duplicate-identity message:
   `MemberRules::http()` / `grpc()` / `mcp(marker)`); impl-level attributes go
   through `validate_impl_attrs` / `parse_decorators`, and
   `reject_self_in_route_signature` lives there too. The struct keeps using
   `#[controller]` unchanged — that macro owns `#[inject]`/`#[config]` fields
   and emits `ContextConstruct`.

2. **A wrapper struct holding the shared core** — never construct the core
   yourself: take it from the builder's per-type core store,
   `AppBuilder::endpoint_core_or_insert::<C>(make)` (`#[doc(hidden)]`,
   `r2e-core/src/builder/typed.rs`), so a type registered more than once
   (two prefixed module mounts) has ONE core — the one its first
   `register_controller` ran `#[post_construct]` on and filled the
   `#[consumer]`/`#[scheduled]`/`#[async_exec]` slots of (#1215).
   MCP: the trait carries `construct(state, ctx)` (the `make`, emitting
   `ContextConstruct::from_context(ctx)`) and `routes(state, core: Arc<Self>,
   ctx)` receives the stored core. gRPC does not use the
   store yet (open follow-up in `plans/transport-layering.md` §4). Hold the
   core in an `Arc`, clone the `Arc` per call. Never re-resolve beans per request. A
   member that runs on the struct's request scope binds the façade through
   `codegen/identity_path.rs`: `bind_facade(names, core, arrival)` emits
   `let __data = …; let __facade = __r2e_meta_<Name>::bind_request(core,
   __data); let __ctrl = &__facade;`, where the `Arrival` is `ExtractHere`
   (HTTP: `RequestData::extract` from the handler's parts) or `FromDeposit`
   (MCP: the data the endpoint layer deposited in the call parts, or
   `unscoped_request_data` for a service without request scope). The guard
   identity is `identity_path::guard_identity(meta_mod, GuardIdentity::…)`
   (`Param` / `Anonymous` / `Facade`). HTTP `#[anonymous]` routes run on the
   core (`bind_core`); MCP members always run on the façade.

3. **Prebuilt decorator sets** — one storage layout for every
   member-per-method adapter: `codegen::decorators::MemberDecoSets::build(
   controller, adapter, ctrl_guards, ctrl_intercepts, members)` emits one
   shared controller set (kind `"{adapter}CtrlDeco"`, built once per
   service) plus one `DecoSet` per member (kind `"{adapter}Deco"`, field
   `__deco_<fn>`) through `generate_named_deco_items` — gRPC uses
   `"Grpc"`, MCP `"Mcp"` (HTTP routes keep `"Deco"`, scheduled `"Sched"`).
   Every site is validated with `spec_type_of` before anything is emitted
   (one `compile_error!` per bad site, controller sites included on a
   service without members), and the constructors are associated functions
   of the service type (`<Ctrl>::__r2e_mcpdeco_<Ctrl>_<fn>`), so a decorator
   expression may name `Self` — HTTP sets are still free functions.
   The wrapper declares `field_decls()`, registration initializes
   `field_inits()` from the `BeanContext`, and the invoke code reads
   `ctrl_guards(base)` / `member_guards(i, base)` / `intercepts(i, base)`
   (controller sites first) — plain field borrows, no per-call `Arc` clone
   or allocation. Wrap method bodies with `wrap_with_interceptor_refs`.

4. **The `EndpointDeps` carrier** — `codegen/registration.rs`:
   `DepsFold::endpoint(name, site_exprs)` folds every decorator site's spec
   deps onto `ContextConstruct::Deps`, `append(list)` adds transport extras
   (HTTP: `ManagedDeps` of `#[managed]` params via `controller_deps_fold`;
   gRPC: none since #1213 — identity is a witness bound, below), and `carrier_impl(name)` emits
   `impl r2e_core::EndpointDeps for <Name> { type Deps = <fold> }`. This is
   what makes missing beans a compile error. A state-generic transport trait
   assembles its witness with `registration::Witness`: `push_identity(fn,
   declared_ty)` per `#[inject(identity)]` parameter, then `generics()` /
   `tuple()` (`(__R2eMd, __R2eMp<Fn>, …)`) and the marker/identity
   predicates — `Controller<S, W>`, `McpService<S, W>` and (since #1213)
   `GrpcService<S, W>` all use it.
   One type = one port = one `EndpointDeps` impl (#1215): `#[routes]`
   (`attrs/routes_attr.rs`) infers the port from the members — HTTP routes
   go to the HTTP parser/codegen, MCP members to the MCP one — and MCP
   members next to HTTP routes are a compile error on the first MCP marker.
   A new transport gets its own adapter type, never a second carrier on an
   existing one. gRPC stays a separate macro (`#[grpc_routes]` rejects MCP
   markers).

5. **A registration extension trait with the compile check** — mirror
   `AppBuilderGrpcExt` (`r2e-grpc/src/lib.rs`): inference witnesses on the
   trait, endpoint type on the method:

   ```rust
   pub trait AppBuilderXyzExt<T, DepIdx>: Sized
   where T: Clone + Send + Sync + 'static {
       fn register_xyz_service<S>(self) -> Self
       where
           S: XyzService + EndpointDeps,
           S::Deps: AllSatisfied<T, DepIdx>;
   }
   ```

   Call sites stay `.register_xyz_service::<MyService>()` — never name the
   witnesses. Do NOT ship an unchecked registration path. (MCP adds a
   third witness, `AppBuilderMcpExt<T, W, DepIdx>` with
   `S: McpService<T, W>`: the identity-extractor witness of point 6.)

6. **Wire-specific pieces, kept wire-specific** (do not abstract these —
   deliberate decision):
   - identity extraction — wire-specific only where the wire has no HTTP
     request head. gRPC builds one per call (#1213: `r2e_grpc::__macro_support::into_head`
     — `POST`, `uri` = the method path recorded by the `CaptureMethodPath`
     routing layer, headers = the metadata moved zero-copy, extensions moved +
     `ConnectInfo`) and so reuses the HTTP contract too: `GrpcService<S, W>`
     is state-generic, struct request data and identity parameters extract
     through `RequestData<S>` / `FromRequestPartsVia<S, M>` against the
     state, and the validator bean is checked through the witness. MCP rides HTTP, so it reuses the
     **HTTP contract** (#1175): `McpService<T, W>` is state-generic like
     `Controller<T, W>`, `#[routes]` emits one
     `FromRequestPartsVia<S, M>` bound per member with an
     `#[inject(identity)]` parameter and folds the markers into the witness
     `W`, which `AppBuilderMcpExt<T, W, DepIdx>` infers at
     `.register_mcp_service::<Svc>()` (missing bean = compile error there).
     `McpService::routes(state, core, ctx)` hands the state to every member's
     extractor, run on an owned copy of the transport request's parts. The
     `mcp.auth` principal is just another extractor (`McpPrincipal`, marker
     `ViaMcpAuth`, `r2e-mcp/src/auth/extract.rs`) — no MCP-only identity
     path. Struct-level request scope (#1210) reuses the `#[controller]`
     items unchanged (`__R2eRequestData_<Name>::extract`, `bind_request`,
     façade, `guard_identity`): the MCP codegen only moves the call point —
     `McpRoutes::request_scope` is a `RequestScope` closure the `McpServer`
     plugin collects into one `McpIdentityLayer` on `/mcp` (runs every
     service's extraction once per HTTP request, deposits the data in the
     request extensions, derives an `McpCaller` {sub, roles} through the
     `CallerProbe` autoref ladder — `RoleBasedIdentity` > `Identity` > none);
     each member binds its façade from the deposit (`r2e-mcp/src/identity.rs`,
     `r2e-macros/src/mcp_codegen/service_impl.rs`). The witness `W` starts
     with the request-data marker, so a plain service is `McpService<S, ((),)>`,
   - the `GuardContext` builder and the `Rejection` → wire-error projection
     (HTTP: the route envelope; gRPC: `GuardContext::from_parts` over the
     call head + `rejection_to_status`; MCP: `member_guard_context` +
     `From<Rejection> for McpError`) — the guard trait itself is shared,
   - error mapping and the serve loop / plugin (registry filled at
     registration, drained ONCE at serve time — see `GrpcServiceRegistry`:
     the `GrpcServer` plugin's `on_serve` hook drains it and spawns tonic on
     the separate port, or an `add_layer` router transform mounts the
     accumulated routes behind `MultiplexService` for the single-port mode —
     `r2e-grpc/src/server.rs`).

7. **Tests** — a trybuild compile-fail for a missing bean at the
   registration call site (model: `grpc_intercept_missing_dep.rs`, which
   typechecks against real generated code — `r2e-compile-tests` compiles
   `proto/ping.proto` via `r2e-grpc-build` in its build.rs and exposes it
   as `r2e_compile_tests::proto`) and a runtime test proving interceptor
   sets are graph-built once (model:
   `examples/example-grpc/tests/grpc_intercept.rs`).

## Invariants (do not break)

- Interceptors (`Interceptor<R>`) are transport-neutral — `Logged`, `Timed`
  and user interceptors must work on every transport unchanged.
- Decorators are built at registration, never per request/call.
- One controller core per type per builder: every transport registration
  goes through `endpoint_core_or_insert` (MCP and HTTP today; gRPC pending).
- Every registration path compile-checks `EndpointDeps` via `AllSatisfied`
  (or `ModuleDepsSatisfied` for module scope).
- Guards: the rule of three was met by MCP (third wire transport,
  2026-08-27) and resolved the OTHER way — **new adapters with HTTP request
  context reuse `Guard<I>`/`GuardContext` directly** instead of minting a
  per-transport guard trait. MCP builds a `GuardContext` from the transport
  request's `http::request::Parts`; guards return a typed `Rejection`, which
  each wire projects by **kind** (`From<Rejection> for McpError`,
  `r2e_grpc::rejection_to_status` — a free fn, orphan rule) — so `#[guard]`,
  `#[roles]`-style specs, `RateLimitGuard` and every user
  `#[derive(DecoratorBean)]` guard work on MCP members and gRPC methods with
  zero new impls. gRPC joined in #1072 P3 and, since #1213, builds its
  context with `GuardContext::from_parts` over the per-call head (`method`
  `POST`, `uri` the method path, `path_params` empty); the former `GrpcGuard` /
  `GrpcRolesGuard` / `GrpcGuardContext` are gone. A per-transport guard trait
  is no longer an option to reach for — build a `GuardContext` instead.

## Decisions log

- **2026-11-22 (#1444, #1445, #1446) — three additions to the MCP port, none
  a new mechanism.** (1) *Extension methods*: `#[method(name = "…")]` is one
  more member family of the same `#[routes]` MCP impl
  (`McpRoutes.methods`, `MethodRoute`), dispatched from rmcp's
  `CustomRequest` hook (and from the `skills/*` requests rmcp models itself)
  through the same `prepare()` → guards → invoke path as a tool; it has no
  list, hence no group and no schema. `McpServer::with_extension` only
  writes `capabilities.extensions`; the catalog refuses at boot a core
  method name, a duplicate, and a `skills/*`/`tasks/*` method whose
  extension is not advertised (the endpoint answers `-32601` to those until
  it is).
  Rejected: a raw "fallback JSON-RPC handler" closure on the builder (no
  guards, no identity, a second dispatch path). (2) *Loopback extensions*:
  `McpLoopback::session(id).extension(T)` inserts typed values into the
  synthesized `Parts` — the existing carrier — instead of adding a loopback
  "context" argument; this confirms the #1076 rejection of a
  transport-neutral call context. A smuggled `McpPrincipal` is dropped so
  `.identity(..)` stays the only way in. A logical session id distinct from
  the transport id (#1483) is the same carrier again:
  `McpLoopback::session_auto()` draws the transport id (rmcp's HTTP session
  id generator — same namespace, same unguessability, claimed atomically,
  one draw per connect: no redraw loop, a taken id is `SessionInUse`)
  and the caller's id travels as an extension; rejected: a first-class
  `ToolCall::logical_session_id()` (a second id concept on every call type
  for one transport, when `extension::<T>()` already types it). Arbitrary headers on a loopback
  session are refused by design: extensions are the single carrier (typed,
  not forgeable from the network); a header-reading scope stays HTTP-only. (3) *Dynamic groups + view filter*:
  `Dynamic*::group/opt_in_group` reuse `McpGroup`; group state for names the
  catalog does not know lives in `SessionView.dynamic` (per session, also
  for registry members — the registry stays one shared view, gated at
  request time). `McpViewFilter` is a sync, per-request predicate applied in
  ONE place (`session::access::Access`, which every list and lookup of the
  handler goes through), so "hidden = unknown" cannot drift between list
  and call. Rejected: an async filter (I/O on the list hot path; resolve
  upstream and read it from `McpView`), per-session registry copies
  (O(sessions × members) per change), and letting a filter *reveal* members
  (it only narrows, after groups and scopes).

- **2026-11-05 (#1076) — loopback = a second inbound transport on the MCP
  port, not a feature of its own.** `r2e-mcp` feature `loopback` (facade
  `mcp-loopback`; rmcp `client` role, no new crate) adds `McpLoopback`, a
  bean the plugin provides (5th `Provided` element under the feature) and
  mounts in `after_routes` next to the HTTP service. `connect(id, identity)`
  resolves the identity ONCE into synthesized `http::request::Parts`
  (`POST {mcp.path}`, `Mcp-Session-Id`, `Authorization: Bearer …` for a
  bearer whether or not `mcp.auth` is on, the principal deposited in the
  extensions) through the same helpers the HTTP
  layers use (`check_required_scopes`/`deposit_principal`, `run_scopes`),
  claims the id in `McpSessions`, then serves `R2eMcpHandler` over two
  in-memory channels (`SinkStreamTransport`), cloning the parts into every
  message's extensions so `prepare()`/`caller_in()` run byte-for-byte the
  HTTP path. Identities: `Anonymous`, `Bearer` (plugin validator), trusted
  `Principal` (`McpPrincipal::trusted`). Rejected: a transport-neutral "call
  context" (a second identity mechanism next to `Parts`), and a loopback
  that bypasses guards/scopes (the point is parity). The bean holds the
  wiring weakly — the HTTP service factory owns it — because the request
  scopes capture the state and the bean lives in it (a strong reference
  would be a state ↔ router cycle). Liveness ≠ ownership: `McpSessions`
  and `SessionBindings` hold `Weak<SessionState>`, but an `McpSession`
  handle is a strong one, so a *closed* flag on `SessionState` (set by
  `LoopbackSession::close`/`Drop`, by the server task's exit on every path,
  and by the `Pending` guard when a connect is cancelled or fails its
  handshake after claiming the id) is what frees an id — never the
  allocation going away. Follow-ups: an `r2e-test` in-process MCP client
  over this bean; HTTP session idle timeout / `with_session_manager`
  (#692).

- **2026-11-03 (#1215, transport-layering level 3a) — one type = one
  port.** `#[routes]` accepts MCP members (`#[tool]`/`#[resource]`/
  `#[prompt]`/`#[completion]`) and infers the port from them: HTTP routes →
  `Controller`, MCP members → `McpService` (including `#[routes(group,
  opt_in)]`); an empty impl reads as HTTP. MCP members next to HTTP routes
  are a compile error naming `docs/features/25-mcp.md` § One port per type:
  each inbound port is its own adapter over shared beans (hexagonal), with
  its port's native types and its own decorators. `#[mcp_routes]` is
  removed outright (rename to `#[routes]`; no deprecated alias — the macro
  surface is kept minimal because agents generate most apps), so an MCP
  service with no member is not expressible. Kept from the level-3a work: the builder's per-type core store
  (`AppBuilder::endpoint_core_or_insert`, `EndpointCores`) — a type
  registered several times (two prefixed module mounts) keeps ONE core whose
  lifecycle is wired by its first controller registration only, and the
  store is reset at `build_state()`/`with_state()` with the pre-state
  controller registrations it would describe; and the MCP codegen contract
  `McpService::construct(state, ctx)` + `routes(state, core: Arc<Self>,
  ctx)`. The HTTP-only expansion is byte-stable; the MCP-only expansion
  changes by exactly that contract (a `construct` fn, the `__core` parameter
  and `core: __core`).

- **2026-11-03 (#1213, transport-layering level 2) — reverses §6 bullet 1
  for gRPC.** "Identity extraction stays wire-specific" was right for a wire
  with no request head; gRPC *has* one (HTTP/2 `:path` + headers), so the
  generated tonic method now turns each call into `http::request::Parts`
  and every extractor — identity, `#[inject(request)]` fields, custom
  `FromRequestPartsVia` types — rides the HTTP contract. `GrpcIdentity` /
  `JwtIdentitySpec` / `guard_context` were removed (compile-time migration:
  a deprecated `GrpcIdentity` stub over an unsatisfiable sealed supertrait
  fails any impl with an E0277 naming `docs/migration/grpc-identity.md`).
  The bullet still holds for a future wire with no HTTP head.

