# Guards & Interceptors

Guards and interceptors are **graph-resolved decorators** (Phase 6): the
`#[guard(...)]` / `#[pre_guard(...)]` / `#[intercept(...)]` expression is
evaluated **once at controller registration**, its bean deps are declared at
the type level and checked at `register_controller()` (a missing bean is a
compile error naming the type, same UX as `#[inject]`), and the built values
are captured by the handler closure — one `Arc` per route. Per-request cost:
one `Arc` clone + monomorphized calls. There is **no state access at request
time** (no `BeanLookup`, no per-request construction).

## The DecoratorSpec contract (`r2e-core/src/decorators/decorator.rs`)

The attribute expression's **leading type path** names the spec, and the
expression must evaluate to it:

| Attribute expression | Spec type |
|---|---|
| `#[guard(MyGuard)]` | `MyGuard` |
| `#[guard(MyGuard("key"))]` | `MyGuard` (single-segment uppercase call = tuple-struct ctor) |
| `#[roles("admin")]` → `RolesGuard { .. }` | `RolesGuard` |
| `#[guard(RateLimit::per_user(5, 60))]` | `RateLimit` |
| `#[intercept(Cache::ttl(30).group("x"))]` | `Cache` (builder chains return `Self`) |
| `#[intercept(DbAudit::spec("api"))]` | `DbAudit` (`#[derive(DecoratorBean)]` constructor) |
| `#[guard(MyGuard = make_guard())]` | `MyGuard` (escape hatch for free fns/vars) |

`#[routes]` emits `build_decorator::<_, Spec>(expr, ctx)` per site inside
`Controller::routes(state, core, ctx)`, and folds `<Spec as
DecoratorSpec>::Deps` into `Controller::Deps`. `build_decorator`
(`r2e-core/src/decorators/decorator.rs`) bounds the expression's own spec type to the
named one with `Product`/`Deps` equality — for hand-written specs the two
coincide; `#[derive(DecoratorBean)]` splits them (see below) and the bounds
keep the dep fold exact.

```rust
pub trait DecoratorSpec: Sized {
    type Product: Send + Sync + 'static;  // the guard/interceptor built
    type Deps;                            // TCons list of beans build() pulls
    const REQUIRES_IDENTITY: bool = false; // declares a compile-time identity contract
    fn build(self, ctx: &BeanContext) -> Self::Product;
}
```

### `REQUIRES_IDENTITY` — compile-time identity contract

A guard spec that can only ever succeed with an authenticated identity present
(its product reads `ctx.identity` and rejects `None`) sets
`const REQUIRES_IDENTITY: bool = true`. `#[routes]` then emits a **spanned
const-assert per guard site** rejecting any placement where the guard's
identity is *statically always `None`* — turning an otherwise-unavoidable
runtime 401 into a build error. The default is `false`; custom guards are
unaffected (additive). `FgaCheck` (r2e-openfga) sets it, since it checks
`user:{identity.sub()}`.

The macro combines the type-level `REQUIRES_IDENTITY` const with the route's
identity source (see `handlers.rs` `guard_identity_expr`) and the
`#[controller]`-side `HAS_STRUCT_IDENTITY` const:

| Guard placement | Identity source | Identity-requiring guard |
|---|---|---|
| Controller with a **required** struct identity | `Some(&user)` | ✅ allowed |
| Controller with an `Option<..>` struct identity | may be `Some` | ✅ allowed (runtime 401 backstop) |
| Route with a param-level identity (required or `Option<..>`) | may be `Some` | ✅ allowed |
| Controller with **no** identity (`NoIdentity`) | always `None` | ❌ **compile error** |
| `#[anonymous]` route, no identity param | always `None` (Case C) | ❌ **compile error** |
| `#[anonymous]` route **with** an `Option<..>` identity param | may be `Some` (Case A) | ✅ allowed (adaptive route) |

Non-inferable guard expressions (escape-hatch forms where `spec_type_of` can't
determine the spec) are skipped by the identity assert — their spec-type error
already fails the build, so a second diagnostic would only cascade (same
degrade-to-avoid-cascade stance as the rest of the decorator codegen).

`#[roles]`/`#[all_roles]` do **not** use this mechanism: their `RolesGuard`/
`AllRolesGuard` `Guard` impls are bounded on `RoleBasedIdentity`, which
`NoIdentity` does not implement, so a role guard on an identity-less controller
is already a compile error at the `Guard::check` call (independent of
`REQUIRES_IDENTITY`, which stays `false` for them).

Three ways to satisfy it:

- **Self-contained** (no bean deps — the expression already is the finished
  decorator): one line, `impl SelfBuilt for MyGuard {}` (blanket impl gives
  `Product = Self, Deps = TNil`). The blanket coexists with downstream
  config-type impls (negative coherence; a type must not be both).
- **Bean-reading — `#[derive(DecoratorBean)]`** (the normal route): one
  struct, fields split by attribute; the derive generates the spec plumbing:

```rust
#[derive(DecoratorBean)]
pub struct DbAudit {
    #[inject] pool: PgPool,          // from the bean graph (compile-checked)
    #[config("audit.channel")] channel: String, // from R2eConfig
    tag: &'static str,               // plain = config, set at the site
}

impl<R: Send> Interceptor<R> for DbAudit { /* uses self.pool */ }

// at the site — plain fields in declaration order:
#[intercept(DbAudit::spec("api"))]
```

  Generated: a hidden companion spec `__R2eSpec_DbAudit` (plain fields)
  returned by `DbAudit::spec(...)`, its real `DecoratorSpec` impl, and an
  identity `DecoratorSpec` impl on `DbAudit` itself carrying the same `Deps`
  (what the controller fold reads, and what makes the
  `#[guard(DbAudit = prebuilt)]` escape hatch work). Not supported: enums,
  tuple structs, generics.
- **Bean-reading — manual spec** (low-level; what the derive expands to):
  the expression evaluates to a pure config value whose impl names the
  product and pulls beans in `build`:

```rust
pub struct DbAudit;                       // spec (named by the attribute)
pub struct DbAuditReady { pool: PgPool }  // product (holds the bean)

impl DecoratorSpec for DbAudit {
    type Product = DbAuditReady;
    type Deps = TCons<PgPool, TNil>;
    fn build(self, ctx: &BeanContext) -> DbAuditReady {
        DbAuditReady { pool: ctx.get() }
    }
}
```

## Guards

Handler-level guards run before the handler body and can short-circuit with
a typed denial. The `Guard<I: Identity>` trait
(`r2e-core/src/decorators/guards.rs`) defines async
`check(&self, ctx) -> Result<(), Rejection>` — **no state parameter**; a
guard's beans are fields, injected at build time. The `Rejection` is rendered
by the route's error envelope (return-type `Result<T, E>` or the app-level
`error_projection::<E>()`, see `docs/claude/error-handling.md`), never by the
guard itself. Guards run **before** the handler's own parameters are extracted
(path/query/header, then body): a denied request never reads its body.

`GuardContext<'a, I: Identity>` provides:
- `method_name`, `controller_name` — handler identification. `controller_name`
  is module-qualified (`concat!(module_path!(), "::", "Name")`) on every
  transport — HTTP, gRPC and MCP — since rate-limit buckets key on it.
- `headers` — request headers (`&HeaderMap`)
- `uri` — request URI (`&Uri`) with convenience methods `path()` and `query_string()`
- `path_params` — typed path parameters (`path_param()`, `parse_path_param()`)
- `peer_addr` — transport peer address (`Option<SocketAddr>`), from
  `ConnectInfo<SocketAddr>`; `None` under `TestApp`'s in-process dispatch
- `identity` — optional identity reference (`Option<&'a I>`)
- Convenience accessors: `identity_sub()`, `identity_email()`, `identity_claims() -> Option<&StandardClaims>` (typed; custom claims via `.get("name")` on `extra`)
- Client-IP accessors: `forwarded_for() -> Option<&str>` (leftmost
  `X-Forwarded-For` entry, **raw/unvalidated** — never key on it),
  `forwarded_ip() -> Option<IpAddr>` (that entry parsed; `None` when malformed),
  `peer_ip() -> Option<IpAddr>` (peer address, port stripped),
  `client_ip() -> Option<ClientIp>` (parsed XFF first, else peer).
  `ClientIp` is `Forwarded(IpAddr) | Peer(IpAddr)` — it records the provenance
  so a guard can weigh trust; `ip()`/`Display` give the canonical address.
  `parse_forwarded_ip(&str) -> Option<IpAddr>` (exported from `r2e_core`) is the
  shared parser: trims, takes the leftmost entry, accepts bare addresses,
  `host:port`, and `[v6]`/`[v6]:port`; **anything else is treated as absent**, so
  junk can neither mint a bucket nor suppress the peer fallback

`PreAuthGuardContext` carries the same fields minus the identity (including
`peer_addr` and the client-IP accessors).

The `Identity` trait (`r2e-core::Identity`) decouples guards from the
concrete `AuthenticatedUser` type: `sub()` (required), `email()` /
`claims()` (optional). Role access lives on `RoleBasedIdentity` in
`r2e-security`. `NoIdentity` is the sentinel when no identity is available.

### Built-in guards

- `RolesGuard` / `AllRolesGuard` — role checks, 403 on failure. Applied via
  `#[roles("admin")]` / `#[all_roles(...)]` (desugared to a `RolesGuard`
  struct-literal guard site). Self-built.
- `RateLimitGuard` — token-bucket rate limiting, 429. The spec is the
  `RateLimit` config value; the guard holds the `RateLimitRegistry` bean:
  ```rust
  use r2e::r2e_rate_limit::{PreRateLimit, RateLimit};

  #[pre_guard(PreRateLimit::global(5, 60))]   // 5 req / 60 sec, shared bucket (pre-auth)
  #[pre_guard(PreRateLimit::per_ip(5, 60))]   // 5 req / 60 sec, per IP (pre-auth)
  #[guard(RateLimit::per_user(5, 60))]        // 5 req / 60 sec, per user (post-auth)
  ```
  The app must `.provide(RateLimitRegistry::default())` — checked at compile
  time for app-level controllers.
  Bucket keys are `<module::path::ControllerName>:<handler>:{global|ip:<ip>|user:<sub>}`
  (the controller name is `concat!(module_path!(), "::", "Name")`, emitted by
  `handlers::qualified_controller_name`), so neither homonymous handlers nor
  same-named controllers in different modules share a bucket. `per_ip` resolves
  **parsed** XFF → peer address → `unknown` (warn-once); `.peer_ip_only()` keys on
  the un-forgeable peer address. `RateLimit`/`ConfiguredRateLimit` set
  `REQUIRES_IDENTITY = true` (compile error where no identity can exist; 401 at
  runtime for an `Option<..>` identity that is `None` — never a shared
  `anonymous` bucket). A zero `window_secs` panics at the construction site.
  `ConfiguredPreRateLimit` / `ConfiguredRateLimit` are the config-resolved
  variants (`<prefix>.max`, `.window-secs`, `.enabled`, `.trust-forwarded-for`) —
  **separate spec types**, since their `Deps` adds `R2eConfig`. They read config
  with `get_opt` (**not** `get_or`): the default applies only when the key is
  **absent**; present-but-invalid, or `window-secs: 0`, panics from `build`, i.e.
  aborts startup. Full guide: `docs/book/src/security/rate-limiting.md`.
- `FgaGuard` (r2e-openfga) — the spec is the `FgaCheck` builder value; the
  guard holds the `OpenFgaRegistry` bean. `FgaCheck` sets
  `REQUIRES_IDENTITY = true`, so applying it where the identity is statically
  always `None` (an identity-less controller, or an `#[anonymous]` route
  without an optional identity param) is a **compile error** — see the matrix
  above. With a checked-in `.fga` model, start the builder with
  `FgaCheck::has(authz::document::viewer)` (typed, generated by
  `r2e_openfga::model!` — relation + object type compile-checked against the
  model); `FgaCheck::relation("viewer").on("document")` is the unchecked
  escape hatch for dynamic models.

### Pre-authentication guards

For checks that don't need identity (IP rate limiting, allowlisting):
`PreAuthGuard` (no generics, `check(&self, ctx) -> Result<(), Rejection>`).
Pre-auth guards are the **first step of the generated entry fn**, before
identity / `#[inject(request)]` extraction — not a middleware layer. Context:
`PreAuthGuardContext` (no identity). They are prebuilt like everything else
(`__R2ePreDeco_*` set, passed to the entry fn by `Controller::routes`). SSE and
WS endpoints support `#[pre_guard]` too.

### Custom guards

- Post-auth: implement `Guard<I: Identity>` (async via RPITIT), apply with
  `#[guard(MyGuard)]`.
- Pre-auth: implement `PreAuthGuard`, apply with `#[pre_guard(MyPreGuard)]`.
- No bean deps → add `impl SelfBuilt for MyGuard {}`. Tuple-struct config
  works directly: `#[guard(RequireApiKey("x-api-key"))]`.
- Bean deps → `#[derive(DecoratorBean)]` with `#[inject]` fields, applied
  with `#[guard(MyGuard::spec(...))]`; hand-write `DecoratorSpec` on a
  config type only when the derive doesn't fit (see the contract above).
  Never look beans up at request time.

## Interceptors

Cross-cutting concerns (logging, timing, caching) implement `Interceptor<R>`
with an `around` pattern (`r2e-core/src/decorators/interceptors.rs`). All calls are
monomorphized (no `dyn`). `InterceptorContext` is a `Copy` struct
`{ method_name, controller_name }` — no state field. Here `controller_name` is
the bare type name (a log/metric label, not a key) on every transport;
only guard contexts carry the qualified name.

### Built-in interceptors (in `r2e-utils`)

- `Logged` — logs entry/exit at a configurable `LogLevel`. Self-built.
- `Timed` — measures execution time, optional threshold. Self-built.
- `Counted` / `MetricTimed` — named counter / duration metric via `tracing`. Self-built.
- `Cache` — caches `Cacheable` responses. **Spec**: the product holds the
  `Arc<dyn CacheStore>` bean — the app must provide one
  (`.provide(InMemoryStore::shared())`); a missing store is a compile error.
  There is no global store anymore (`cache_backend()` was deleted).
- `CacheInvalidate` — clears a named cache group after the method. Same
  store bean.

## Execution order (outermost → innermost)

Everything below runs inside one generated entry fn per route
(`move |State(state), req: Request|`), which splits the request head first and
reads the body only at the parameter step. Each failure is projected **once**
through the route's error envelope (`Rejection` → `E`).

Entry (before identity extraction):
0. Controller-level `#[pre_guard]`s, then method-level `#[pre_guard]`s
   (`PreRateLimit::global/per_ip(...)`, custom pre-auth guards)
0b. Request data: identity + `#[inject(request)]` fields (`RequestData<S>`),
   then the identity parameter when the route takes one

Handler level (after identity, before parameters and controller body):
1. Controller-level guards, then method-level guards — within each level,
   declaration order: `#[roles]`/`#[all_roles]` desugar to guard sites that
   run first, then `#[guard(...)]` sites top-to-bottom
2. Validation (garde)

Method body level (trait-based, via `Interceptor::around`):
3. Controller-level interceptors (declaration order)
4. Method-level interceptors (declaration order)

Instance lifetime: every site is built at registration and lives for the app's
lifetime — a stateful interceptor keeps its state across requests.
**Controller-level (impl-level) interceptors are built once per controller per
dispatch surface**: all HTTP routes share one instance, and all
`#[scheduled]`/`#[consumer]` methods share another (see next paragraph — NOT
one instance across both surfaces). Method-level (route-level) `#[intercept]`
stays **per route**.

Sharing is per **dispatch surface**: the HTTP-route surface and the off-request
transverse surface (`#[scheduled]`/`#[consumer]`) each build one shared
instance. The route surface's instance is built once in `Controller::routes`
(captured by every route handler as an `Arc` clone of a hidden
`__R2eCtrlDeco_<Name>` set); the transverse surface's instance is built once at
`fill_decos` and stored in the core's decorator-slot container (`__ctrl` field),
read by every scheduled/consumer dispatch wrapper. A controller that uses the
same stateful impl-level interceptor across both surfaces therefore sees one
instance per surface (two total) — routes share with routes, transverse methods
share with transverse. `#[bean]` impl-level interceptors are unchanged (still
one per intercepted `#[scheduled]`/`#[consumer]` method).

**MCP services follow the same rule** (#1215). A `#[routes]` impl exposes one
port (MCP members next to HTTP routes are a compile error), so an MCP service's
impl-level `#[guard]`/`#[roles]`/`#[all_roles]`/`#[intercept]` are built once
per `McpService::routes` call (inside the `__R2eMcp<Name>` wrapper), and an HTTP
controller's once per `Controller::routes` call — one per `register_controller`,
e.g. per prefixed module mount. The **core** itself is not duplicated: every
registration takes it from the builder's per-type core store
(`endpoint_core_or_insert`). A stateful guard or interceptor (rate-limit
bucket, counter) therefore gets one instance per mount — keep shared state in a
bean the spec injects. `#[pre_guard]`/`#[middleware]`/`#[layer]` are HTTP-only
and rejected on an MCP impl.

5. Original method body

**Design invariant:** Interceptors always see the handler's **raw return
type** (`Json<T>`, `Result<Json<T>, E>`, etc.), never `Response`. The
`IntoHttpResponse::into_http_response()` conversion happens *after* the outermost
interceptor. Guards short-circuit *before* interceptors.

## Controller-level guard family (impl-block `#[guard]`/`#[pre_guard]`/`#[roles]`/`#[all_roles]`)

The full decorator family is accepted on the `#[routes]` impl block (below the
macro), not just `#[intercept]`. Semantics (locked in task #906):

- **Cumulative, never replacing.** Controller checks run before method checks
  at both stages (controller pre-guards → method pre-guards; controller
  guards/roles → method guards/roles). A controller rejection short-circuits
  before any method-level check runs.
- **One shared instance, one bucket.** Controller-level guards/pre-guards live
  in the same shared `__R2eCtrlDeco_<Name>` set as controller interceptors:
  built once in `Controller::routes`, shared by every route. Their contexts
  report `method_name: "*"` — a stateful spec (rate limit) gets a single
  bucket for the whole controller, unlike the per-route bucket at method
  level.
- **`#[anonymous]` opts out of the post-auth half only** (Option Y): anonymous
  routes skip controller `#[guard]`/`#[roles]`/`#[all_roles]` but keep
  controller `#[pre_guard]`s and interceptors. Metadata follows suit:
  controller roles/guards fold into `RouteInfo.roles`/`rejection_kinds`
  (`Forbidden` / `RateLimited`) for non-anonymous endpoints only; controller
  pre-guards fold into every endpoint's kinds.
- **`REQUIRES_IDENTITY` asserts** for controller guards use the OR over
  applicable endpoints: the placement is rejected only when it is statically
  always-`None` (no struct identity AND no non-anonymous route with an
  identity param).
- **No silent drops.** Any other route-family attribute on the impl block
  (`#[anonymous]`, `#[status]`, …) is a targeted compile error; a
  controller guard whose impl block has no eligible (non-anonymous) route is
  rejected as dead configuration, and so is an impl-level `#[middleware]`/
  `#[layer]` whose impl block has no route/`#[sse]`/`#[ws]` method other than
  a `#[fallback]`; a decorator placed ABOVE `#[routes]`/
  `#[bean]`/`#[grpc_routes]` errors via `deny_decorator_above_impl` in
  `r2e-macros/src/lib.rs` (attribute macros expand top-down, so the
  transformer would never see it). `#[grpc_routes]` impl blocks accept
  `#[guard]`/`#[roles]`/`#[intercept]`; `#[layer]`/`#[middleware]` are
  rejected (`cases/grpc/fail/grpc_impl_layer_not_supported.rs`).

Tests: `r2e-core/tests/decorators/controller_level.rs` (runtime semantics) +
`r2e-compile-tests/cases/decorators/{pass,fail}/controller_level_*` and
`cases/grpc/{pass/grpc_guards.rs,fail/grpc_impl_layer_not_supported.rs}` (compile surface).

## Cache interceptor type constraints

`Cache` requires `R: Cacheable`. Built-in `Cacheable` impls:
- `Json<T>` where `T: Serialize + DeserializeOwned + Send`
- `Result<T, E>` where `T: Cacheable, E: Send` (only caches `Ok` values)
- Types deriving `#[derive(Cacheable)]`

Other built-in interceptors only require `R: Send` and work with any return type.

```rust
#[intercept(Counted::new("user_list_total"))]           // count invocations
#[intercept(MetricTimed::new("user_list_duration"))]    // record duration as named metric
async fn list(&self) -> Json<Vec<User>> { /* ... */ }
```

## Combining interceptors with guards/roles

`#[intercept(Cache)]` + `#[roles]` (or any `#[guard]`) works correctly —
guards run first, then interceptors see the raw type:
```rust
#[get("/admin/users")]
#[roles("admin")]
#[intercept(Cache::ttl(30).group("admin_users"))]
async fn admin_list(&self) -> Json<Vec<User>> { /* ... */ }
```

**Known limitations:**
- `#[managed]` + `#[intercept(Cache)]` does NOT work — the managed resource
  lifecycle wraps `into_response` inside the interceptor closure, so `Cache`
  sees `Response` instead of the raw type. Workaround: read the store bean
  (`#[inject] store: Arc<dyn CacheStore>`) and cache manually in the body.
- **Scheduled and gRPC method interceptors are graph-built too** (since
  DI backlog item 5). Scheduled sets are built once inside
  `scheduled_tasks_boxed(state, core, ctx)` and stored in the core's hidden
  `DecoSlot` field (added by `#[controller]` to every core); gRPC sites are
  prebuilt into the hidden `__R2eGrpc<Name>` wrapper at `add_to_routes`
  (named `into_router` before DI backlog item 12).
  Bean-reading specs work in both places. Scheduled spec deps are folded
  into `EndpointDeps` and compile-checked like route decorator deps; gRPC
  deps (core AND `#[intercept]` specs) are compile-checked too since
  DI backlog item 10 — `#[grpc_routes]` emits the same `EndpointDeps`
  carrier and `register_grpc_service` bounds it with `AllSatisfied`, so a
  missing bean is a compile error at the registration call site.
- **Scheduled methods intercept DIRECT calls too** (user decision): the
  chain runs in the method's dispatch wrapper (slot lookup), so
  `self.tick().await` from another method goes through the interceptors —
  unlike routes, whose interceptors live in the handler. A **sync**
  `#[scheduled]` method with `#[intercept]` sites gets its wrapper
  **promoted to `async fn`** (DI backlog item 11): the source `fn` body
  stays sync (hidden inner fn), but callers must `.await` the generated
  method — the promotion is flagged in the generated rustdoc. One edge: a
  core that never went through registration (hand-built `from_context` in a
  test) has an empty slot → direct calls run undecorated.
- **Bean-level decorators** (W10 phase 2): `#[intercept]` also works on
  `#[scheduled]`/`#[consumer]` methods inside a `#[bean]` impl, plus an
  impl-level `#[intercept]` on the `#[bean]` impl that wraps every such method
  (running before method-level ones). Impl-level scope is exactly the
  `#[scheduled]`/`#[consumer]` methods: it does **not** wrap `#[async_exec]`
  methods in the same impl (their pool-submission wrapper runs no interceptor
  chain), and a *method-level* `#[intercept]` directly on an `#[async_exec]`
  method is a hard error. Built once at registration from the
  resolved graph (same `DecoratorSpec::build` path), and each intercept spec's
  `Deps` is folded into the bean's `Registrable::Deps` (missing bean = compile
  error at `.register::<T>()`; the runtime `dependencies()` vec stays
  constructor-only). Consumer interception covers both fan-out subscribers and
  request-reply responders (`Interceptor::around` is generic over the return
  type `R`, so the responder reply flows through unchanged).

  **`SharedDecoSlot` vs `DecoSlot`.** Controllers store their prebuilt
  scheduled sets in a `DecoSlot` on the core; the core lives behind one `Arc`,
  so `DecoSlot::clone` returning an **empty** slot is harmless. Beans are
  cloned by **value** everywhere (`ctx.get::<T>()`, constructor injection into
  dependents) — and those clones are handed out *during* graph resolution,
  before the slot is filled — so beans use `SharedDecoSlot`, whose `Clone`
  **shares** the inner `Arc<OnceLock<…>>`. A single fill (once, during
  `build_state()`, before `#[post_construct]`) is therefore observed by every
  clone. `#[bean]` on the **struct** injects the hidden `SharedDecoSlot` field
  and an `impl HasDecoSlot`; the generated wrappers reach it only via
  `HasDecoSlot` (an `on_unimplemented` diagnostic names the fix if the struct
  attribute is missing). Sync scheduled sources are promoted to `async fn`,
  same as controllers; direct in-code calls self-intercept; pinning the bean
  (`override_bean`) skips the fill → undecorated (two explicit opt-ins re-enable
  it: `Decorate::decorate(ctx)` for hand-built instances, and
  `.override_bean_decorated(instance)` on the builder — decoration only, the
  pin's dropped tasks/`#[post_construct]` stay skipped). See
  `docs/claude/beans-di.md` for the full DX (literal rewrite,
  outside-the-impl limitation).

- **Controller `#[consumer]` interception** (W10 phase 3): the bean-level
  `#[intercept]` support is now the **shared** path for controllers too — a
  controller's `#[consumer]` methods (in the `#[routes]` impl) accept
  method-level `#[intercept(...)]`, plus an impl-level `#[intercept(...)]` on the
  `#[routes]` block that wraps every `#[scheduled]`+`#[consumer]` method
  (impl-level outermost, then method-level — same order as bean and
  controller-level interceptors). Both fan-out subscribers and request-reply
  responders are covered (`Interceptor::around` is generic over `R`, so the
  reply flows through). Direct in-code calls on a registered core self-intercept
  too (the dispatch wrapper reads the core's `DecoSlot`, filled once by
  `Controller::fill_decos` at `register_controller`) — like scheduled methods; a
  hand-built `from_context` core that never went through registration has an
  empty slot and runs undecorated. Each spec's `Deps` is folded into the
  controller's registration deps, so a missing decorator bean is a compile error
  at `.register_controller`. `#[routes]` emits this through the same
  `codegen/transverse.rs` machinery as `#[bean]` ("the controller core IS a
  bean"); the only per-host differences are the impl target (`Arc<Core>` vs a
  bean value) and the slot type (`DecoSlot` clones-empty vs the bean's
  clone-sharing `SharedDecoSlot`). New controller compile errors (previously
  silently ignored): `#[scheduled]` + `#[consumer]` on one method; `#[intercept]`
  on a plain (non-route/`#[scheduled]`/`#[consumer]`) method.

- **Module controllers' decorator deps ARE compile-checked** (since the
  post-Phase-6 `EndpointDeps` carrier, formerly `ControllerDeps`): they
  register through the unchecked backend, but the module-scope check folds
  the full `EndpointDeps::Deps` list (core ++ decorator deps), so a guard or
  interceptor reading a bean outside `Provides ∪ Imports` is a compile
  error at `register_module` — declare the bean in the module's `imports`.

## Configurable syntax

```rust
#[pre_guard(PreRateLimit::global(5, 60))]    // global rate limit (pre-auth)
#[pre_guard(PreRateLimit::per_ip(5, 60))]    // per-IP rate limit (pre-auth)
#[guard(RateLimit::per_user(5, 60))]         // per-user rate limit (post-auth, requires identity)
#[guard(MyCustomGuard)]                      // custom post-auth guard (SelfBuilt or spec)
#[guard(RequireApiKey("x-api-key"))]         // SelfBuilt tuple-struct guard with config
#[guard(MyBeanGuard::spec(5))]               // #[derive(DecoratorBean)] guard (plain fields as args)
#[guard(MyGuard = make_guard())]             // escape hatch: explicit spec type
#[pre_guard(MyPreAuthGuard)]                 // custom pre-auth guard (runs before JWT)
#[intercept(MyInterceptor)]                  // user-defined decorator
#[intercept(Logged::info())]                 // built-in interceptor with config
#[intercept(Cache::ttl(30).group("users"))]  // cache with named group (needs the store bean)
#[intercept(CacheInvalidate::group("users"))] // invalidate cache group
#[intercept(Counted::new("metric_name"))]    // count invocations
#[intercept(MetricTimed::new("metric_name"))] // record duration as named metric
#[middleware(my_middleware_fn)]               // function middleware (method or impl)
#[middleware(my_fn, state)]                   // middleware_fn_with_state(core): fn takes Arc<Self> first
#[layer(TimeoutLayer::new(Duration::from_secs(5)))] // arbitrary Tower Layer (method or impl)
#[layer(|this: &Self| DefaultBodyLimit::max(this.limit))] // layer built from the core, once
#[status(200)]                               // override OpenAPI status code
#[returns(MyType)]                           // explicit OpenAPI response type
#[raw]                                       // marker for raw Axum extractors (no-op)
```

Guard expressions can reference typed path-parameter descriptors — the
per-method `path` module is scoped to the decorator constructor:
```rust
#[guard(ProjectGuard::viewer(path::id))]
async fn show(&self, Path(id): Path<ProjectId>) { ... }
```

## Tower Middleware & Layers

### `#[middleware]` — Tower middleware functions

Applies a middleware function to a specific route via
`MethodRoutes::middleware_fn`. Signature: `async fn(Request, Next) -> Response`.

```rust
#[get("/data")]
#[middleware(require_api_key)]
async fn protected_data(&self) -> Json<Vec<Item>> { /* ... */ }
```

Generated code calls `.middleware_fn(name)` on the route's `MethodRoutes`.
`#[middleware(name, state)]` emits `.middleware_fn_with_state(core.clone(), name)`
instead: the function takes `Arc<Ctrl>` as its first argument — the controller core (`#[inject]` beans and `#[config]`
values resolved, no request-scoped fields).

### `#[layer]` — Arbitrary Tower layers

Accepts any expression evaluating to a Tower `Layer` (e.g. the `tower-http`
layers re-exported under `r2e::http::layers`). Can be combined with `#[middleware]` on the same route. The closure
form `#[layer(|this: &Self| expr)]` (exactly one argument, not async) is
called with the controller core **once**, at route registration — never per
request. A helper method the closure calls to build the layer must return
`impl RouteLayer + use<>` (edition 2024 would otherwise capture `&self`); the
automatic `use<..>` rewrite (`codegen/precise_capture.rs`) covers handlers
only. Pinned by `r2e-edition2024-tests/tests/precise_capture.rs` (#1506).

### Controller level (#1074)

Both attributes are accepted on the `#[routes]` impl block (below `#[routes]`)
and apply to every route, `#[sse]` and `#[ws]` method. A `#[fallback]` route
is skipped — `Routes::fallback` takes no per-route layers. Impl-level layer
values are evaluated once per controller in the router body
(`let __r2e_ctrl_layer_i = ..;`) and cloned onto each route; only per-route
`MethodRoutes::layer` is used, never `Routes::layer`/`route_layer`.
`#[grpc_routes]` still rejects both attributes; MCP members reject them at method and impl level. Impl-level layers apply per HTTP mount: each `register_controller` (e.g. two prefixed modules) evaluates them in its own router body.

### Ordering

The last `.layer()` applied is the **outermost**. Per route the macro applies,
in this order: method `#[middleware]`s, method `#[layer]`s, controller
`#[middleware]`s, controller `#[layer]`s — each in declaration order. So:

- controller layers wrap method layers;
- within a level, a later-declared attribute wraps an earlier one (it runs
  first on the request), and `#[layer]`s wrap `#[middleware]`s;
- all of them run outside the generated handler, i.e. before pre-guards,
  identity extraction, guards and interceptors.

(Earlier revisions of this page said "outermost-first in declaration order";
that was never the behaviour — the runtime order above is pinned by
`r2e-core/tests/controller/layers.rs`.)

`MethodRoutes::layer` takes a `RouteLayer` (error type pinned to `Infallible`):
two stacked error-passthrough layers (e.g. two `DefaultBodyLimit`s) would
otherwise leave the error type ambiguous (E0284). `Routes::route` already
required `Infallible`, so no working code changes.

A body limit (`DefaultBodyLimit`) is enforced by the body extractor inside the
handler, so an oversized body still answers 413 `PayloadTooLarge` through the
route's error envelope; the route metadata already lists `PayloadTooLarge` for
body-reading routes, the layer adds nothing there.

Common layers: `TimeoutLayer`, `SetResponseHeaderLayer`, `CorsLayer`,
`CompressionLayer`, `ConcurrencyLimitLayer`.

## Route Annotation Attributes

### `#[status(CODE)]` — Override HTTP status code for OpenAPI

Declares the success status code in the generated OpenAPI spec (not the
actual HTTP response). The default is 200 for every verb — what a handler
returning a plain body answers; a handler that answers 201/204/… itself
declares it here.

### `#[returns(Type)]` — Explicit response type for OpenAPI

Declares the response body type when the return type cannot be probed
(`impl IntoResponse`). `Type` is probed for `ResponseBodySchema` first, then
as `Json<Type>` (`Type: JsonSchema`). A concrete custom type needs no
`#[returns]` — implement `ResponseBodySchema` on it. Combines with `#[status]`.

### `#[raw]` — Mark raw Axum extractors

Documentation-only marker with no effect on code generation; signals a raw
Axum extractor parameter alongside `#[inject(identity)]` / `#[managed]`
params.
