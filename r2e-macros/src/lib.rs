//! Procedural macros for R2E.
//!
//! Applications never depend on this crate directly: every macro is
//! re-exported by the `r2e` facade (and its prelude), and the generated code
//! targets `r2e-core`'s runtime contracts.
//!
//! # Macro families
//!
//! - **Controllers:** [`macro@controller`] on the struct (injection scopes
//!   `#[inject]`, `#[inject(identity)]`, `#[inject(request)]`, `#[config(..)]`)
//!   and [`macro@routes`] on the impl block, which generates the handlers.
//!   Route methods: [`macro@get`], [`macro@post`], [`macro@put`],
//!   [`macro@delete`], [`macro@patch`], [`macro@any`], [`macro@fallback`],
//!   [`macro@sse`], [`macro@ws`]; decorators [`macro@roles`],
//!   [`macro@anonymous`], [`macro@guard`], [`macro@pre_guard`],
//!   [`macro@intercept`], [`macro@middleware`], [`macro@layer`].
//! - **Beans and modules:** [`macro@bean`], [`macro@producer`],
//!   [`macro@module`], `#[derive(Bean)]`, `#[derive(ProvideBundle)]`,
//!   `#[derive(DecoratorBean)]`; lifecycle hooks [`macro@post_construct`],
//!   [`macro@on_start`], [`macro@pre_destroy`].
//! - **Background work:** [`macro@consumer`], [`macro@scheduled`],
//!   [`macro@async_exec`], `#[derive(BackgroundService)]`.
//! - **Configuration and errors:** `#[derive(ConfigProperties)]`,
//!   `#[derive(FromConfigValue)]`, `#[derive(ApiError)]`, `#[derive(Params)]`,
//!   `#[derive(FromMultipart)]`.
//! - **Other transports:** [`macro@grpc_routes`]; MCP members [`macro@tool`],
//!   [`macro@resource`], [`macro@prompt`] inside a `#[routes]` impl.
//! - **Entry points and tests:** [`macro@main`], [`macro@test`],
//!   [`macro@test_suite`].
//!
//! ```rust,ignore
//! use r2e::prelude::*;
//!
//! #[controller(path = "/users")]
//! pub struct UserController {
//!     #[inject] user_service: UserService,
//!     #[inject(identity)] user: AuthenticatedUser,
//! }
//!
//! #[routes]
//! impl UserController {
//!     #[get("/")]
//!     async fn list(&self) -> Json<Vec<User>> {
//!         Json(self.user_service.list().await)
//!     }
//! }
//! ```
//!
//! The crate README holds a one-table-per-family macro reference; the
//! controller internals are described in
//! [`docs/claude/core-concepts.md`](https://github.com/plawn/r2e/blob/master/docs/claude/core-concepts.md).

// Shared internal parsing/codegen helpers may only be reached when optional
// transport features (`grpc`, `mcp`, `multipart`, `scheduler`) are enabled.
// Keep `dead_code` active under the default full feature set so genuinely
// unused helpers are still flagged during development.
#![cfg_attr(
    not(all(
        feature = "scheduler",
        feature = "grpc",
        feature = "mcp",
        feature = "multipart"
    )),
    allow(dead_code)
)]

extern crate proc_macro;
use proc_macro::TokenStream;

pub(crate) mod attrs;
pub(crate) mod codegen;
pub(crate) mod derives;
pub(crate) mod extract;
#[cfg(feature = "grpc")]
pub(crate) mod grpc_codegen;
#[cfg(feature = "mcp")]
pub(crate) mod mcp_codegen;
pub(crate) mod model;
pub(crate) mod parsing;
pub(crate) mod util;

use attrs::{
    bean_attr, controller_attr, main_attr, module_attr, producer_attr, routes_attr, test_suite_attr,
};
#[cfg(feature = "multipart")]
use derives::from_multipart;
#[cfg(feature = "mcp")]
use derives::object_params_derive;
use derives::{
    api_error_derive, bean_derive, bg_service_derive, cacheable_derive, config_derive,
    decorator_bean_derive, from_config_value_derive, params_derive, provide_bundle_derive,
};
#[cfg(feature = "grpc")]
use parsing::grpc_routes_parsing;

/// Safety net for the controller-level decorator family (`#[guard]`,
/// `#[pre_guard]`, `#[roles]`, `#[all_roles]`, `#[intercept]`): these
/// attributes are consumed by the transforming macro (`#[routes]` / `#[bean]` /
/// `#[grpc_routes]`) and are no-ops on their own.
///
/// Attribute macros expand outside-in, so one placed ABOVE the transforming
/// macro expands first, receives the still-unexpanded `impl` block as input,
/// and the transformer below never sees it — a silent no-op. That is the only
/// shape where one of these no-op macros actually expands with an `impl` block
/// as input (below the transformer they are stripped before expansion), so
/// detect it and reject it instead of dropping the decorator.
///
/// The original tokens are re-emitted alongside the error so the impl's items
/// still exist — the transformer below still runs and the real diagnostic is
/// not buried under "method not found" cascades.
fn deny_decorator_above_impl(name: &str, input: TokenStream) -> TokenStream {
    let Ok(item) = syn::parse::<syn::ItemImpl>(input.clone()) else {
        return input;
    };
    let has_transformer = item.attrs.iter().any(|a| {
        a.path().segments.last().is_some_and(|s| {
            s.ident == "routes"
                || s.ident == "bean"
                || s.ident == "grpc_routes"
        })
    });
    let msg = if has_transformer {
        format!(
            "#[{name}] is placed above the transforming macro — attribute macros expand \
             top-down, so the macro below never sees it and the decorator would be silently \
             dropped. Move #[{name}] BELOW #[routes]/#[bean]/#[grpc_routes]."
        )
    } else {
        format!(
            "#[{name}] on an impl block does nothing on its own — it is consumed by \
             #[routes] (or #[bean]). Add the consuming macro above the impl block, with \
             #[{name}] below it."
        )
    };
    let err: TokenStream = syn::Error::new(proc_macro2::Span::call_site(), msg)
        .to_compile_error()
        .into();
    let mut out = err;
    out.extend(input);
    out
}

/// Attribute macro for declaring a R2E controller struct.
///
/// # Struct-level attribute
///
/// `#[controller(...)]` configures the controller:
///
/// | Parameter | Required | Description |
/// |-----------|----------|-------------|
/// | `path`    | no       | Route prefix applied to every route in this controller |
/// | `tag`     | no       | OpenAPI tag name (defaults to the struct name) |
///
/// # Field attributes
///
/// | Attribute | Scope | Description |
/// |-----------|-------|-------------|
/// | `#[inject]` | App-scoped | Cloned from the bean graph by type. Type must impl `Clone + Send + Sync`. |
/// | `#[inject(identity)]` | Request-scoped | Extracted via `FromRequestPartsVia` (e.g. `AuthenticatedUser`). Type must impl `Identity`. |
/// | `#[inject(request)]` | Request-scoped | Any other request-scoped extractor. |
/// | `#[config("key")]` | App-scoped | Resolved from `R2eConfig` at registration. |
///
/// # Handler parameter attributes
///
/// | Attribute | Description |
/// |-----------|-------------|
/// | `#[inject(identity)]` | Marks a handler parameter as the identity source for guards. Enables mixed controllers (public + protected endpoints). |
///
/// # Example
///
/// ```ignore
/// use r2e::prelude::*;
///
/// // Struct-level identity (all endpoints require auth)
/// #[controller(path = "/users")]
/// pub struct UserController {
///     #[inject]  user_service: UserService,
///     #[inject]  pool: sqlx::SqlitePool,
///     #[inject(identity)] user: AuthenticatedUser,
///     #[config("app.greeting")] greeting: String,
/// }
///
/// // Mixed controller (param-level identity)
/// #[controller(path = "/api")]
/// pub struct MixedController {
///     #[inject] user_service: UserService,
///     // No identity on struct → ContextConstruct is generated
/// }
///
/// #[routes]
/// impl MixedController {
///     #[get("/public")]
///     async fn public_data(&self) -> Json<Vec<Data>> { ... }
///
///     #[get("/me")]
///     async fn me(
///         &self,
///         #[inject(identity)] user: AuthenticatedUser,
///     ) -> Json<AuthenticatedUser> {
///         Json(user)
///     }
/// }
/// ```
///
/// # What is generated
///
/// The struct is rewritten into a **physical core** holding only app/config
/// fields — every request-scoped field (`#[inject(identity)]` and
/// `#[inject(request)]`) is removed and lives on a generated façade instead.
///
/// - A hidden metadata module (`__r2e_meta_<Name>`) — state type alias, path
///   prefix, identity type alias, the `guard_identity` accessor (reads the
///   façade) and `bind_request` (binds the façade).
/// - A request-data extractor (`__R2eRequestData_<Name>`) implementing R2E's
///   `RequestData<State>` — extracts the request-scoped values into a
///   `Rejection` on failure (zero-sized and infallible when there are none).
/// - The request façade (`__R2eRequest_<Name>`) — owns `Arc<Name>` plus the
///   request-scoped values, with `Deref<Target = Name>`. Route methods run on
///   it; app/config fields and core helpers are reached through `Deref`.
/// - `impl ContextConstruct<State> for Name` — **always** (the core has no
///   request-scoped fields), so the core is built once per registration and
///   reused by every request, consumer, and scheduled task.
#[proc_macro_attribute]
pub fn controller(args: TokenStream, input: TokenStream) -> TokenStream {
    controller_attr::expand(args, input)
}

/// Attribute macro on an `impl` block — generates the members a type serves:
/// Axum handlers and route wiring for HTTP members, or MCP tools/resources/
/// prompts for MCP members. One type exposes one port: an MCP member next to
/// an HTTP route in the same impl is a compile error (see
/// `docs/features/25-mcp.md` § One port per type).
///
/// Must be placed on an `impl` block whose `Self` type uses [`macro@controller`].
///
/// # Method attributes
///
/// Inside the impl block you can annotate methods with:
///
/// - **HTTP routes**: [`get`], [`post`], [`put`], [`delete`], [`patch`]
/// - **MCP members**: [`tool`], [`resource`], [`prompt`], [`completion`]
/// - **Authorization**: [`roles`]
/// - **Interceptors**: [`intercept`]
/// - **Events**: [`consumer`]
/// - **Scheduling**: [`scheduled`]
/// - **Guards**: [`guard`], [`pre_guard`]
/// - **Rate limiting**: Use `#[guard(RateLimit::per_user(...))]` or `#[pre_guard(RateLimit::global(...))]`
/// - **Middleware**: [`middleware`]
///
/// A method is either an HTTP member or an MCP member, never both.
///
/// # Block-level decorators
///
/// Place `#[intercept(...)]` on the `impl` block itself to apply an
/// interceptor to **every** route method:
///
/// ```ignore
/// #[routes]
/// #[intercept(Logged::info())]
/// impl UserController {
///     #[get("/")]
///     async fn list(&self) -> Json<Vec<User>> { ... }
///
///     #[post("/")]
///     async fn create(&self, Json(body): Json<CreateUser>) -> Json<User> { ... }
/// }
/// ```
///
/// `#[intercept]`, `#[guard]`, `#[roles]` and `#[all_roles]` on the impl
/// apply to every member of the impl; each registration builds its own
/// decorator instance (one per `register_controller` call — e.g. per
/// prefixed module mount; a stateful guard keeps one state per registration)
/// over the ONE core all registrations of the type share. `#[pre_guard]`,
/// `#[middleware]` and `#[layer]` are HTTP-only: they need at least one HTTP
/// route and are rejected on an MCP impl.
///
/// # MCP members — one port per type
///
/// `#[tool]`, `#[resource]`, `#[prompt]` and `#[completion]` mark
/// `async fn(&self, ...)` methods as MCP members. An impl with MCP members is
/// an `McpService` (register it with `register_mcp_service::<T>()`); an MCP
/// member next to an HTTP route is a compile error — one type exposes one
/// port, so serve HTTP and MCP from two `#[controller]` types over the same
/// beans (`docs/features/25-mcp.md` § One port per type). Tool parameters (any order,
/// each at most once):
/// - `Params(p): Params<T>` — the deserialized tool arguments (`T:
///   Deserialize + JsonSchema + ObjectParams`, drives the input schema)
/// - `#[inject(identity)] user: I` (or `Option<I>`) — the authenticated
///   caller, read from the transport request extensions
/// - `call: ToolCall` — raw call metadata (arguments, HTTP parts, request id)
/// - `cancel: CancelToken` — cancelled on client abort / shutdown
/// - `session: McpSession` — the caller's session: enable/disable groups,
///   add/remove session-private members
///
/// Groups (per-session visibility): `#[routes(group = "git")]` puts every
/// MCP member in a group, `#[tool(group = "…")]` / `#[resource(group = "…")]`
/// / `#[prompt(group = "…")]` overrides it per member, and `opt_in` (which
/// requires a `group`) hides the group until a session enables it. `group`
/// and `opt_in` need at least one MCP member.
///
/// ```ignore
/// #[controller]
/// pub struct MathTools {
///     #[inject] calc: CalcService,
/// }
///
/// #[routes]
/// impl MathTools {
///     /// Add two numbers.
///     #[tool(name = "add", read_only)]
///     async fn add(&self, Params(p): Params<AddIn>) -> Json<AddOut> {
///         Json(self.calc.add(p.a, p.b))
///     }
/// }
/// ```
///
/// # What is generated
///
/// - The original `impl` block, split by scope: request-scoped members
///   (routes or MCP members) on the request façade, the rest on the core.
/// - HTTP impl: free-standing Axum handler functions
///   (`__r2e_<Name>_<method>`) and `impl Controller<State> for Name` — route
///   registration, metadata, consumer registration, and scheduled task
///   definitions.
/// - MCP impl: `impl McpService<State> for Name`.
/// - One `EndpointDeps` impl folding every member's decorator dependencies.
#[proc_macro_attribute]
pub fn routes(args: TokenStream, input: TokenStream) -> TokenStream {
    routes_attr::expand(args.into(), input).into()
}

// ---------------------------------------------------------------------------
// No-op attributes — consumed by #[routes] from the token stream.
// Declared here for IDE support (rust-analyzer), cargo doc, and to prevent
// "cannot find attribute" errors when used outside #[routes].
// ---------------------------------------------------------------------------

/// Register a **GET** route handler.
///
/// The path argument supports static segments and parameters (Axum syntax):
///
/// ```ignore
/// #[get("/users")]             // static path
/// #[get("/users/{id}")]        // path parameter
/// #[get("/users/{id}/posts")]  // nested
/// ```
///
/// When the controller has `#[controller(path = "/api")]`, the paths are
/// nested: `/api/users`, `/api/users/{id}`, etc.
///
/// # Return type aliases
///
/// ```ignore
/// use r2e_core::prelude::*;
///
/// // With type alias (recommended)
/// #[get("/users")]
/// async fn list(&self) -> JsonResult<Vec<User>> {
///     Ok(Json(self.service.list().await))
/// }
///
/// // Direct type (equivalent)
/// #[get("/users/{id}")]
/// async fn get(&self, Path(id): Path<u64>) -> Result<Json<User>, HttpError> { ... }
///
/// // Any response type
/// #[get("/health")]
/// async fn health(&self) -> ApiResult<StatusCode> {
///     Ok(StatusCode::OK)
/// }
/// ```
///
/// This attribute is consumed by [`routes`] — it is a no-op on its own.
#[proc_macro_attribute]
pub fn get(_args: TokenStream, input: TokenStream) -> TokenStream {
    input
}

/// Register a **POST** route handler.
///
/// ```ignore
/// #[post("/users")]
/// async fn create(&self, Json(body): Json<CreateUser>) -> JsonResult<User> {
///     // body is automatically validated if CreateUser derives garde::Validate
///     Ok(Json(self.service.create(body).await?))
/// }
/// ```
///
/// This attribute is consumed by [`routes`] — it is a no-op on its own.
#[proc_macro_attribute]
pub fn post(_args: TokenStream, input: TokenStream) -> TokenStream {
    input
}

/// Register a **PUT** route handler.
///
/// ```ignore
/// #[put("/users/{id}")]
/// async fn update(&self, Path(id): Path<u64>, body: Json<UpdateUser>) -> JsonResult<User> {
///     Ok(Json(self.service.update(id, body.0).await?))
/// }
/// ```
///
/// This attribute is consumed by [`routes`] — it is a no-op on its own.
#[proc_macro_attribute]
pub fn put(_args: TokenStream, input: TokenStream) -> TokenStream {
    input
}

/// Register a **DELETE** route handler.
///
/// ```ignore
/// // With type alias
/// #[delete("/users/{id}")]
/// async fn delete(&self, Path(id): Path<u64>) -> StatusResult {
///     self.service.delete(id).await?;
///     Ok(StatusCode::NO_CONTENT)
/// }
///
/// // Direct type (equivalent)
/// #[delete("/users/{id}")]
/// async fn delete(&self, Path(id): Path<u64>) -> StatusCode { ... }
/// ```
///
/// This attribute is consumed by [`routes`] — it is a no-op on its own.
#[proc_macro_attribute]
pub fn delete(_args: TokenStream, input: TokenStream) -> TokenStream {
    input
}

/// Register a **PATCH** route handler.
///
/// ```ignore
/// #[patch("/users/{id}")]
/// async fn patch(&self, Path(id): Path<u64>, body: Json<PatchUser>) -> JsonResult<User> {
///     Ok(Json(self.service.patch(id, body.0).await?))
/// }
/// ```
///
/// This attribute is consumed by [`routes`] — it is a no-op on its own.
#[proc_macro_attribute]
pub fn patch(_args: TokenStream, input: TokenStream) -> TokenStream {
    input
}

/// Register a route handler matching **every HTTP method** (`r2e::http::routing::any`).
///
/// Combine with a `{*wildcard}` path segment for proxy-shaped endpoints, and
/// take the raw [`Request`] as the **last** parameter to access the method,
/// headers, and streaming body:
///
/// ```ignore
/// #[any("/proxy/{*path}")]
/// async fn proxy(&self, req: Request) -> Response {
///     // route on req.method() / req.uri(), stream the body
/// }
/// ```
///
/// `#[any]` routes are excluded from the OpenAPI spec (they have no single
/// method or response shape to document). Guards, interceptors, and DI work
/// exactly as on verb routes.
///
/// This attribute is consumed by [`routes`] — it is a no-op on its own.
#[proc_macro_attribute]
pub fn any(_args: TokenStream, input: TokenStream) -> TokenStream {
    input
}

/// Register a **controller-scoped catch-all**: handles every request no other
/// route matched, for any HTTP method (`r2e::http::Routes::fallback`).
///
/// ```ignore
/// #[fallback]
/// async fn dispatch(&self, req: Request) -> Response {
///     // registry-protocol dispatch, proxying, custom 404s...
/// }
/// ```
///
/// Rules:
/// - takes **no path argument** — it matches whatever is left over;
/// - at most **one** `#[fallback]` per controller;
/// - only allowed on controllers **without a path prefix** (the fallback is
///   app-wide; a prefixed fallback would be misleading);
/// - if two registered controllers both declare one, the router build panics
///   (axum allows a single fallback per app);
/// - excluded from the OpenAPI spec.
///
/// Declared routes always win: the fallback only sees unmatched requests.
/// Guards, interceptors, and DI work exactly as on verb routes.
///
/// This attribute is consumed by [`routes`] — it is a no-op on its own.
#[proc_macro_attribute]
pub fn fallback(_args: TokenStream, input: TokenStream) -> TokenStream {
    input
}

/// Restrict a route to users that have **at least one** of the specified roles.
///
/// Requires an identity source: either an `#[inject(identity)]` field on the
/// controller struct, or an `#[inject(identity)]` parameter on the handler.
/// Returns **403 Forbidden** if the user lacks every listed role.
///
/// ```ignore
/// #[get("/admin/users")]
/// #[roles("admin")]
/// async fn admin_list(&self) -> Json<Vec<User>> { ... }
///
/// #[get("/manager/reports")]
/// #[roles("admin", "manager")]   // OR — any one role suffices
/// async fn reports(&self) -> Json<Vec<Report>> { ... }
/// ```
///
/// Also allowed on the `#[routes]` impl block (below it), where it applies to
/// every non-`#[anonymous]` route.
///
/// This attribute is consumed by [`routes`] — it is a no-op on its own.
#[proc_macro_attribute]
pub fn roles(_args: TokenStream, input: TokenStream) -> TokenStream {
    deny_decorator_above_impl("roles", input)
}

/// Opt a route out of the controller's struct-level identity (@PermitAll).
///
/// On a controller with an `#[inject(identity)]` field, **every** route
/// requires authentication by default (fail-closed). Mark the public
/// exceptions with `#[anonymous]`:
///
/// ```ignore
/// #[controller(path = "/posts")]
/// pub struct PostController {
///     #[inject] posts: PostService,
///     #[inject(identity)] user: AuthenticatedUser,
/// }
///
/// #[routes]
/// impl PostController {
///     #[get("/")]
///     #[anonymous]               // public: no JWT extraction at all
///     async fn list(&self) -> Json<Vec<Post>> { ... }
///
///     #[post("/")]               // authenticated by default
///     async fn create(&self, body: Json<NewPost>) -> Json<Post> {
///         let owner = self.user.sub();
///         ...
///     }
/// }
/// ```
///
/// Anonymous routes run on the controller **core** (like `#[consumer]` /
/// `#[scheduled]` methods): identity extraction is skipped entirely — no JWT
/// validation cost — and reading the identity field (or any request-scoped
/// field) in the route body is a compile error. Handler parameters and
/// `#[inject]`/`#[config]` fields work as usual.
///
/// Not combinable with `#[roles]`/`#[all_roles]` or a **required**
/// `#[inject(identity)]` parameter (those require an identity). An `Option<T>`
/// identity parameter is allowed — it makes a public route adaptive
/// (personalized when a valid credential is present). The controller must
/// declare a **required** struct-level identity: with no identity the routes
/// are already public, and an `Option<T>` identity never rejects — in both
/// cases the marker is rejected at compile time.
///
/// This attribute is consumed by [`routes`] — it is a no-op on its own.
#[proc_macro_attribute]
pub fn anonymous(_args: TokenStream, input: TokenStream) -> TokenStream {
    input
}

/// Emit a helper method on the per-request **façade** instead of the core.
///
/// `#[routes]` splits methods by execution scope: routes/SSE/WS run on the
/// generated request façade (which holds the `#[inject(identity)]` /
/// `#[inject(request)]` fields), while ordinary helpers stay on the core — built
/// once at startup, with the request-scoped fields physically stripped. A plain
/// helper therefore cannot read `self.user`; the core has no such field.
///
/// Mark a helper with `#[request_helper]` to move it onto the façade, alongside
/// the route methods, so it can read the identity and `#[inject(request)]`
/// fields directly and reach `#[inject]`/`#[config]` fields and core helpers
/// through `Deref`:
///
/// ```ignore
/// #[routes]
/// impl OrderController {
///     #[request_helper]
///     fn tenant_id(&self) -> String {
///         self.user.claim("tenant")     // reads the request-scoped identity
///     }
///
///     #[get("/")]
///     async fn list(&self) -> Json<Vec<Order>> {
///         let t = self.tenant_id();     // route and helper share the façade
///         Json(self.orders.for_tenant(&t).await)
///     }
/// }
/// ```
///
/// The method may be `async` and take ordinary parameters.
///
/// **Scope (intended):** a request helper is callable **only** from
/// request-scoped methods (routes/SSE/WS). Off-request methods — `#[consumer]`,
/// `#[scheduled]`, `#[async_exec]`, `#[anonymous]` routes, plain helpers, and
/// lifecycle hooks — run on the core, where the helper does not exist, so
/// calling it there is a "method not found" compile error. Keep shared logic
/// that both scopes need on the core (a plain helper) and pass the identity in
/// as a parameter.
///
/// Rejected combinations (compile error): `#[request_helper]` with any route
/// verb, `#[sse]`, `#[ws]`, `#[consumer]`, `#[scheduled]`, `#[async_exec]`,
/// `#[post_construct]`, `#[pre_destroy]`, `#[anonymous]`, or `#[intercept]`
/// (a plain helper has no dispatch wrapper to run the chain). `Self` in the
/// signature is rejected — like route methods, the helper runs on the façade
/// where `Self` no longer names the controller.
///
/// This attribute is consumed by [`routes`] — it is a no-op on its own.
#[proc_macro_attribute]
pub fn request_helper(_args: TokenStream, input: TokenStream) -> TokenStream {
    input
}

/// Restrict a route to users that have **all** of the specified roles (AND semantics).
///
/// Requires an identity source: either an `#[inject(identity)]` field on the
/// controller struct, or an `#[inject(identity)]` parameter on the handler.
/// Returns **403 Forbidden** if the user is missing any of the listed roles.
///
/// ```ignore
/// #[get("/admin/settings")]
/// #[all_roles("admin", "superadmin")]   // AND — user must have BOTH roles
/// async fn admin_settings(&self) -> Json<Settings> { ... }
/// ```
///
/// For OR semantics (require **at least one** role), use [`roles`] instead.
///
/// Also allowed on the `#[routes]` impl block (below it), where it applies to
/// every non-`#[anonymous]` route.
///
/// This attribute is consumed by [`routes`] — it is a no-op on its own.
#[proc_macro_attribute]
pub fn all_roles(_args: TokenStream, input: TokenStream) -> TokenStream {
    deny_decorator_above_impl("all_roles", input)
}

/// Apply an interceptor (cross-cutting concern) to a method or an entire
/// `impl` block.
///
/// Interceptors implement [`r2e_core::Interceptor<R>`] and wrap the
/// method body with an `around` pattern (logging, timing, caching, etc.).
///
/// **Built-in interceptors** (from `r2e_utils::interceptors`):
///
/// ```ignore
/// #[intercept(Logged::info())]            // log entering / exiting
/// #[intercept(Logged::debug())]           // custom level
/// #[intercept(Timed::info())]             // measure execution time
/// #[intercept(Timed::threshold(100))]     // only log if > 100 ms
/// #[intercept(Cache::ttl(30))]            // cache JSON response 30 s
/// #[intercept(Cache::ttl(60).group("users"))]  // named cache group
/// #[intercept(CacheInvalidate::group("users"))] // clear cache after exec
/// ```
///
/// **User-defined interceptors** — any unit struct / constant implementing
/// `Interceptor<R>`:
///
/// ```ignore
/// #[intercept(AuditLog)]
/// ```
///
/// When placed on the `impl` block, the interceptor applies to **every**
/// route method in that block.
///
/// This attribute is consumed by [`routes`] — it is a no-op on its own.
#[proc_macro_attribute]
pub fn intercept(_args: TokenStream, input: TokenStream) -> TokenStream {
    deny_decorator_above_impl("intercept", input)
}

/// Apply a custom guard to a route method.
///
/// Guards run **before** the handler body and can short-circuit with an
/// error response. The type must implement [`r2e_core::Guard`].
///
/// ```ignore
/// #[guard(MyCustomGuard)]
/// #[get("/protected")]
/// async fn protected(&self) -> Json<Data> { ... }
/// ```
///
/// Also allowed on the `#[routes]` impl block (below it), where it applies to
/// every non-`#[anonymous]` route — controller guards run **before** method
/// guards, sharing one guard instance across the whole controller
/// (`method_name` is `"*"` in its `GuardContext`).
///
/// This attribute is consumed by [`routes`] — it is a no-op on its own.
#[proc_macro_attribute]
pub fn guard(_args: TokenStream, input: TokenStream) -> TokenStream {
    deny_decorator_above_impl("guard", input)
}

/// Apply a custom pre-authentication guard to a route method.
///
/// Pre-auth guards run as middleware **before** JWT extraction/validation.
/// The type must implement [`r2e_core::PreAuthGuard`].
///
/// Use this for authorization checks that don't need identity (e.g.,
/// IP-based allowlisting, custom rate limiting).
///
/// ```ignore
/// #[pre_guard(MyIpAllowlistGuard)]
/// #[get("/api/data")]
/// async fn data(&self) -> Json<Data> { ... }
/// ```
///
/// Also allowed on the `#[routes]` impl block (below it), where it applies to
/// **every** route — including `#[anonymous]` ones (pre-auth checks don't
/// depend on identity). Controller pre-guards run before method pre-guards,
/// sharing one instance across the controller (`method_name` is `"*"`).
///
/// This attribute is consumed by [`routes`] — it is a no-op on its own.
#[proc_macro_attribute]
pub fn pre_guard(_args: TokenStream, input: TokenStream) -> TokenStream {
    deny_decorator_above_impl("pre_guard", input)
}

/// Mark a method as an **event consumer** — called when an event is emitted
/// on the specified event bus.
///
/// The controller must have an `#[inject]` field for the bus. Request-scoped
/// fields are unavailable because consumers run outside HTTP context.
/// The bus field type must implement the [`EventBus`](r2e_events::EventBus) trait.
///
/// ```ignore
/// #[controller(state = Services)]
/// pub struct UserEventConsumer {
///     #[inject] event_bus: LocalEventBus,
/// }
///
/// #[routes]
/// impl UserEventConsumer {
///     #[consumer(bus = "event_bus")]
///     async fn on_user_created(&self, event: Arc<UserCreatedEvent>) {
///         tracing::info!(user_id = event.user_id, "user created");
///     }
/// }
/// ```
///
/// This attribute is consumed by [`routes`] — it is a no-op on its own.
#[proc_macro_attribute]
pub fn consumer(_args: TokenStream, input: TokenStream) -> TokenStream {
    input
}

/// Mark a method as a **scheduled background task**.
///
/// Request-scoped fields are unavailable because scheduled tasks run outside
/// HTTP context. Register the controller via
/// `.register_controller::<MyJobs>()` and install the scheduler runtime
/// with `.plugin(Scheduler)` (from `r2e-scheduler`).
///
/// `every` accepts an integer (seconds) or a duration string with suffixes
/// `ms`, `s`, `m`, `h`, `d` (combinable: `"1h30m"`). Same for `initial_delay`.
/// Cron expressions are validated at compile time.
///
/// ```ignore
/// #[scheduled(every = 30)]                    // every 30 seconds
/// async fn cleanup(&self) { ... }
///
/// #[scheduled(every = "5m")]                  // every 5 minutes
/// async fn sync_data(&self) { ... }
///
/// #[scheduled(every = "2h", initial_delay = "10s")]
/// async fn sync(&self) { ... }
///
/// #[scheduled(cron = "0 */5 * * * *")]        // cron expression
/// async fn report(&self) { ... }
/// ```
///
/// This attribute is consumed by [`routes`] — it is a no-op on its own.
#[proc_macro_attribute]
pub fn scheduled(_args: TokenStream, input: TokenStream) -> TokenStream {
    input
}

/// Mark a method on a `#[bean]` impl or a `#[routes]` controller as an
/// **async executor job**.
///
/// The body is moved off the calling thread onto a
/// [`PoolExecutor`](r2e_executor::PoolExecutor) held in a field; calling the
/// method returns `Result<JobHandle<T>, RejectedError>` instead of `T`.
/// Useful for long-running side work (PDF generation, third-party calls,
/// batch jobs) that should not block the caller.
///
/// Requirements:
/// - method is `async fn(&self, ...) -> T`
/// - the bean/controller has a field of type `PoolExecutor`
///   (default field name: `executor`; override with `executor = "name"`)
/// - the bean/controller is `Clone + Send + Sync + 'static`
///   (beans already are; add `#[derive(Clone)]` alongside `#[controller(...)]`).
///
/// ```ignore
/// #[derive(Clone)]
/// pub struct ReportService {
///     executor: PoolExecutor,
/// }
///
/// #[bean]
/// impl ReportService {
///     pub fn new(executor: PoolExecutor) -> Self {
///         Self { executor }
///     }
///
///     #[async_exec]
///     async fn generate_pdf(&self) -> PdfBytes { /* heavy work */ unimplemented!() }
/// }
/// ```
///
/// On a controller, the same attribute works inside the `#[routes]` impl —
/// the controller core is a bean:
///
/// ```ignore
/// #[routes]
/// impl ReportController {
///     #[post("/reports")]
///     async fn create(&self) -> Json<()> {
///         let _job = self.generate_pdf().expect("executor running");
///         Json(())
///     }
///
///     #[async_exec]
///     async fn generate_pdf(&self) -> PdfBytes { /* heavy work */ unimplemented!() }
/// }
/// ```
///
/// This attribute is consumed by [`bean`] / [`routes`] — it is a no-op on its own.
#[proc_macro_attribute]
pub fn async_exec(_args: TokenStream, input: TokenStream) -> TokenStream {
    input
}

/// Apply a middleware function to a route.
///
/// The function is `async fn(Request, Next) -> impl IntoResponse`; with the
/// `state` flag it receives the controller first:
/// `async fn(Arc<Self>, Request, Next) -> impl IntoResponse`.
///
/// ```ignore
/// #[middleware(my_middleware_fn)]
/// #[get("/protected")]
/// async fn protected(&self) -> Json<Data> { ... }
///
/// #[middleware(check_tenant, state)]
/// #[get("/tenant")]
/// async fn tenant(&self) -> Json<Data> { ... }
/// ```
///
/// This attribute is consumed by [`routes`] — it is a no-op on its own.
#[proc_macro_attribute]
pub fn middleware(_args: TokenStream, input: TokenStream) -> TokenStream {
    input
}

/// Apply a Tower layer directly to a single route.
///
/// Unlike [`middleware`] (which takes an `async fn(Request, Next)`),
/// `#[layer]` takes an arbitrary expression that evaluates to a Tower `Layer`
/// and calls `.layer(expr)` on the route handler.
///
/// ```ignore
/// use r2e::http::layers::timeout::TimeoutLayer;
/// use std::time::Duration;
///
/// #[get("/slow")]
/// #[layer(TimeoutLayer::new(Duration::from_secs(2)))]
/// async fn slow_endpoint(&self) -> Json<&'static str> { ... }
/// ```
///
/// The closure form `#[layer(|this: &Self| expr)]` builds the layer from the
/// controller core, once at registration. When `expr` calls a helper method
/// returning `impl RouteLayer`, give the helper a `+ use<>` clause under
/// edition 2024: a return-position `impl Trait` captures the `&self`
/// lifetime there, and the closure then fails with "lifetime may not live
/// long enough". `#[routes]` adds that clause to route handlers itself, but
/// not to helpers outside them.
///
/// ```ignore
/// use r2e::http::DefaultBodyLimit;
/// use r2e::http::routing::RouteLayer;
///
/// impl UploadController {
///     fn body_limit(&self) -> impl RouteLayer + use<> {
///         DefaultBodyLimit::max(self.max_bytes)
///     }
/// }
///
/// #[routes]
/// #[layer(|this: &Self| this.body_limit())]
/// impl UploadController { /* ... */ }
/// ```
///
/// This attribute is consumed by [`routes`] — it is a no-op on its own.
#[proc_macro_attribute]
pub fn layer(_args: TokenStream, input: TokenStream) -> TokenStream {
    input
}

/// Declare an **SSE** (Server-Sent Events) endpoint.
///
/// The method should return an `impl Stream<Item = Result<SseEvent, Infallible>>`.
/// The macro wraps the result in `Sse::new()` with keep-alive.
///
/// ```ignore
/// #[sse("/events")]
/// async fn events(&self) -> impl Stream<Item = Result<SseEvent, Infallible>> {
///     self.broadcaster.subscribe()
/// }
///
/// #[sse("/events", keep_alive = 15)]   // custom keep-alive interval
/// #[sse("/events", keep_alive = false)] // disable keep-alive
/// ```
///
/// This attribute is consumed by [`routes`] — it is a no-op on its own.
#[proc_macro_attribute]
pub fn sse(_args: TokenStream, input: TokenStream) -> TokenStream {
    input
}

/// Declare a **WebSocket** endpoint.
///
/// The handler receives a `WsStream` (or raw `WebSocket`) parameter.
/// The macro generates the `WebSocketUpgrade` extraction and `on_upgrade` call.
///
/// ```ignore
/// // Pattern 1: WsStream parameter (recommended)
/// #[ws("/chat")]
/// async fn chat(&self, mut ws: WsStream, Path(room): Path<String>) { ... }
///
/// // Pattern 2: return impl WsHandler (framework manages the loop)
/// #[ws("/echo")]
/// async fn echo(&self) -> impl WsHandler { EchoHandler }
///
/// // Subprotocol negotiation (`Sec-WebSocket-Protocol`), most preferred first
/// #[ws("/collab", protocols = ["collab.v2", "collab.v1"])]
/// async fn collab(&self, mut ws: WsStream) {
///     let version = ws.protocol(); // Some("collab.v2") | Some("collab.v1") | None
/// }
///
/// // Size limits, in bytes: a `usize` expression, or the name of a plain sync
/// // `&self -> usize` method of this impl block (a config-driven bound)
/// #[ws("/voice", max_message_size = 64 * 1024, max_frame_size = "frame_limit")]
/// async fn voice(&self, mut ws: WsStream) { ... }
///
/// // A bound that depends on the request: the method borrows the route's own
/// // parameters, matched by type
/// fn room_limit(&self, Path(room): &Path<String>) -> usize { ... }
///
/// #[ws("/rooms/{room}", max_message_size = "room_limit")]
/// async fn room(&self, Path(room): Path<String>, mut ws: WsStream) { ... }
/// ```
///
/// `protocols = [..]` takes `&'static str` expressions (literals or consts).
/// The first entry the client also offered is echoed back in the upgrade
/// response; when none matches, the upgrade still happens with no subprotocol
/// and `WsStream::protocol()` is `None`.
///
/// `max_message_size = ..` and `max_frame_size = ..` bound what the session
/// reads from the client; each is optional and the defaults (64 MiB / 16 MiB)
/// apply otherwise. A method-name value is called at each upgrade, after
/// guards, identity and parameter extraction: besides `&self` it may take any
/// of the route's parameters as `&T` (not the socket), and a
/// `#[request_helper]` reads the struct-level identity from `self`. With
/// `max_message_size` set, the frame limit is clamped to it, so an oversized
/// message closes the connection without being buffered in full.
///
/// This attribute is consumed by [`routes`] — it is a no-op on its own.
#[proc_macro_attribute]
pub fn ws(_args: TokenStream, input: TokenStream) -> TokenStream {
    input
}

/// Declare the success status code a route is documented with.
///
/// Every route is documented at 200 by default, whatever its HTTP method: that
/// is what a handler returning a plain body answers. The attribute does not
/// change the response — use it when the handler answers another status
/// itself, so the OpenAPI spec matches.
///
/// ```ignore
/// #[post("/users")]
/// #[status(201)]
/// async fn create(&self, body: Json<CreateUser>) -> Result<(StatusCode, Json<User>), HttpError> { ... }
///
/// #[delete("/users/{id}")]
/// #[status(204)]
/// async fn delete(&self, Path(id): Path<u64>) -> StatusResult { ... }
/// ```
///
/// This attribute is consumed by [`routes`] — it is a no-op on its own.
#[proc_macro_attribute]
pub fn status(_args: TokenStream, input: TokenStream) -> TokenStream {
    input
}

/// Specify the response type explicitly for OpenAPI documentation.
///
/// Use this when the return type is opaque (e.g., `impl IntoResponse`) and
/// cannot be probed for `ResponseBodySchema`. `T` is probed for
/// `ResponseBodySchema` first, then as `Json<T>` (`T: JsonSchema`), so both a
/// JSON DTO and a custom multi-media-type response work. A concrete custom
/// return type needs no `#[returns]`: implement `ResponseBodySchema` on it.
///
/// ```ignore
/// #[get("/widgets/{id}")]
/// #[returns(Widget)]
/// async fn get_widget(&self, Path(id): Path<u64>) -> impl IntoResponse { ... }
/// ```
///
/// This attribute is consumed by [`routes`] — it is a no-op on its own.
#[proc_macro_attribute]
pub fn returns(_args: TokenStream, input: TokenStream) -> TokenStream {
    input
}

/// Mark a handler parameter as a **raw Axum extractor** (documentation only).
///
/// This is a no-op marker attribute. All handler parameters that are not
/// annotated with `#[inject(identity)]` or `#[managed]` are already passed
/// as raw Axum extractors. Use `#[raw]` to make this intent explicit:
///
/// ```ignore
/// #[get("/")]
/// async fn handler(
///     &self,
///     #[raw] connect_info: ConnectInfo<SocketAddr>,
///     #[raw] headers: HeaderMap,
/// ) -> Json<&'static str> { ... }
/// ```
///
/// This attribute is consumed by [`routes`] — it is a no-op on its own.
#[proc_macro_attribute]
pub fn raw(_args: TokenStream, input: TokenStream) -> TokenStream {
    input
}

/// Mark a handler parameter as a **managed resource** with automatic lifecycle.
///
/// Managed resources implement [`r2e_core::ManagedResource`] and have their
/// lifecycle (acquire/finalize/abort) handled automatically by the macro. The parameter
/// type must be a mutable reference (`&mut T`).
///
/// The most common use case is database transactions via `Tx<DB>`:
///
/// ```ignore
/// use r2e::r2e_data_sqlx::Tx;
/// use sqlx::Sqlite;
///
/// #[post("/users")]
/// async fn create(
///     &self,
///     body: Json<CreateUser>,
///     #[managed] tx: &mut Tx<'_, Sqlite>,
/// ) -> Result<Json<User>, HttpError> {
///     sqlx::query("INSERT INTO users (name) VALUES (?)")
///         .bind(&body.name)
///         .execute(tx.connection())
///         .await?;
///     Ok(Json(user))
/// }
/// ```
///
/// The generated handler will:
/// 1. Call `ManagedResource::acquire()` before the method body
/// 2. Pass `&mut resource` to the method
/// 3. Build the HTTP response and call `ManagedResource::finalize(outcome)`
/// 4. Call `abort()` from a drop guard on panic, cancellation, partial acquire,
///    or failed finalization
///
/// For `Tx<DB>`:
/// - `acquire()` begins a new transaction
/// - responses below status 400 commit the transaction
/// - `4xx`/`5xx` responses roll it back explicitly
///
/// This attribute is consumed by [`routes`] — it is a no-op on its own.
#[proc_macro_attribute]
pub fn managed(_args: TokenStream, input: TokenStream) -> TokenStream {
    input
}

// ---------------------------------------------------------------------------
// Multipart
// ---------------------------------------------------------------------------

/// Derive macro for typed multipart form extraction.
///
/// Generates a `FromMultipart` impl that extracts fields from a
/// `multipart/form-data` request body.
///
/// # Supported field types
///
/// | Rust type | Extraction |
/// |-----------|-----------|
/// | `String` | Required text field |
/// | `UploadedFile` | Required file upload |
/// | `Vec<UploadedFile>` | All files for the field name |
/// | `Bytes` | Raw bytes from either text or file field |
/// | `Option<T>` | Optional version of any above type |
/// | Other (`i32`, `bool`, ...) | Text field parsed via `FromStr` |
///
/// # Example
///
/// ```ignore
/// use r2e::web::multipart::{FromMultipart, UploadedFile, TypedMultipart};
///
/// #[derive(FromMultipart)]
/// pub struct ProfileUpload {
///     pub name: String,
///     pub bio: Option<String>,
///     pub age: i32,
///     pub avatar: UploadedFile,
///     pub attachments: Vec<UploadedFile>,
/// }
///
/// #[post("/profile")]
/// async fn upload(&self, TypedMultipart(form): TypedMultipart<ProfileUpload>) -> Json<String> {
///     Json(format!("Hello {}, got {} bytes", form.name, form.avatar.len()))
/// }
/// ```
#[proc_macro_derive(FromMultipart)]
pub fn derive_from_multipart(input: TokenStream) -> TokenStream {
    #[cfg(feature = "multipart")]
    {
        from_multipart::expand(input)
    }
    #[cfg(not(feature = "multipart"))]
    {
        let _ = input;
        syn::Error::new(
            proc_macro2::Span::call_site(),
            "#[derive(FromMultipart)] requires the `multipart` feature on `r2e` (or `r2e-core` / `r2e-macros`)",
        )
        .to_compile_error()
        .into()
    }
}

// ---------------------------------------------------------------------------
// Bean / DI macros
// ---------------------------------------------------------------------------

/// Mark a method as a **post-construct hook** — called after the bean
/// graph is fully resolved.
///
/// The annotated method must take `&self` and return either `()` or
/// `Result<(), Box<dyn Error + Send + Sync>>`. It may be `async`.
/// Multiple `#[post_construct]` methods are called in declaration order.
///
/// ```ignore
/// #[bean]
/// impl CveRepository {
///     pub fn new(pool: DbPool) -> Self { Self { pool } }
///
///     #[post_construct]
///     async fn cleanup_stale_runs(&self) -> Result<(), Box<dyn Error + Send + Sync>> {
///         self.fail_stale_runs().await?;
///         Ok(())
///     }
/// }
/// ```
///
/// This attribute is consumed by [`bean`] — it is a no-op on its own.
#[proc_macro_attribute]
pub fn post_construct(_args: TokenStream, input: TokenStream) -> TokenStream {
    input
}

/// Mark a method as a **pre-destroy (disposal) hook** — called during the
/// server's graceful shutdown, the symmetric counterpart of
/// [`post_construct`].
///
/// The annotated method must take `&self` and return either `()` or
/// `Result<(), Box<dyn Error + Send + Sync>>`. It may be `async`. Multiple
/// `#[pre_destroy]` methods are called in declaration order. An `Err` is
/// **logged and swallowed** — disposal never aborts shutdown.
///
/// Works on `#[bean]` impls (via [`PreDestroy`](r2e_core::PreDestroy), read by
/// value from the resolved graph — a pinned `override_bean` skips the hook) and
/// on `#[routes]` controller impls (run from the core `Arc` at shutdown). It
/// cannot be combined with a route / `#[scheduled]` / `#[consumer]` /
/// `#[async_exec]` / `#[post_construct]` marker on the same method, and takes no
/// parameters.
///
/// ```ignore
/// #[bean]
/// impl ConnectionPool {
///     pub fn new(cfg: PoolConfig) -> Self { /* ... */ }
///
///     #[pre_destroy]
///     async fn close(&self) -> Result<(), Box<dyn Error + Send + Sync>> {
///         self.drain_and_close().await?;
///         Ok(())
///     }
/// }
/// ```
///
/// This attribute is consumed by [`bean`] / [`routes`] — it is a no-op on its own.
#[proc_macro_attribute]
pub fn pre_destroy(_args: TokenStream, input: TokenStream) -> TokenStream {
    input
}

/// Mark a method as a **startup observer** — called at server startup, once the
/// whole bean graph *and* every controller core exist.
///
/// This is the bean/controller-level counterpart of the builder's
/// `.on_start(closure)`, and it is later than
/// [`post_construct`]: a `#[post_construct]` hook runs *inside*
/// `build_state()`, while the graph is still being assembled, so it cannot
/// observe controllers or anything registered after it. An `#[on_start]` hook
/// runs after the whole application is assembled and before the server binds.
///
/// The annotated method must take `&self` and return either `()` or
/// `Result<(), Box<dyn Error + Send + Sync>>`. It may be `async`. An `Err`
/// **aborts boot**, exactly like an `Err` from an `.on_start(…)` closure.
///
/// `#[on_start(order = N)]` sets the run order (`i32`, default `0`, ascending;
/// ties keep registration order — bean hooks before controller hooks, each in
/// declaration order). Ordering is global: every `#[on_start]` hook in the
/// application is sorted into one list.
///
/// `#[on_start(once)]` runs the hook **once per process** instead of once per
/// startup — the attribute form of
/// [`AppBuilder::on_start_once`](r2e_core::AppBuilder::on_start_once). It
/// changes nothing in production (one boot = one cycle); under `r2e dev` the
/// binary is hot-patched in place, and a `once` hook runs on the first cycle
/// only, so crash recovery / lock claiming / one-off backfills stop repeating
/// on every patch. A patch that CHANGES the hook body does not re-run it —
/// the guard is a process-global flag, not a fingerprint. Composes with
/// `order`: `#[on_start(once, order = -10)]`.
///
/// Works on `#[bean]` impls (via [`OnStart`](r2e_core::OnStart), read by value
/// from the resolved graph — a pinned `override_bean` skips the hook) and on
/// `#[routes]` controller impls (run from the core `Arc`). It cannot be
/// combined with a route / `#[scheduled]` / `#[consumer]` / `#[async_exec]` /
/// `#[post_construct]` / `#[pre_destroy]` marker on the same method, takes no
/// parameters, and takes no `#[intercept]`.
///
/// Unlike `#[pre_destroy]`, these hooks DO run under `TestApp::boot` /
/// `build_with_consumers` (there is a startup there; there is no shutdown).
///
/// ```ignore
/// #[bean]
/// impl WarmCache {
///     pub fn new(store: Store) -> Self { /* ... */ }
///
///     #[on_start(order = -10)]
///     async fn preload(&self) -> Result<(), Box<dyn Error + Send + Sync>> {
///         self.load().await?;
///         Ok(())
///     }
/// }
/// ```
///
/// This attribute is consumed by [`bean`] / [`routes`] — it is a no-op on its own.
#[proc_macro_attribute]
pub fn on_start(_args: TokenStream, input: TokenStream) -> TokenStream {
    input
}

/// Attribute macro on an `impl` block — marks the type as a bean and
/// generates a [`Bean`](r2e_core::beans::Bean) trait impl.
///
/// The macro finds the first associated function that returns `Self` (the
/// constructor) and uses its parameter types as dependencies resolved from
/// the [`BeanContext`](r2e_core::beans::BeanContext).
///
/// # Example
///
/// ```ignore
/// #[bean]
/// impl UserService {
///     pub fn new(event_bus: LocalEventBus) -> Self {
///         Self { event_bus, users: Default::default() }
///     }
/// }
/// ```
///
/// The constructor must be an associated function (no `self` receiver) that
/// returns `Self` or the concrete type name.
#[proc_macro_attribute]
pub fn bean(args: TokenStream, input: TokenStream) -> TokenStream {
    bean_attr::expand(args, input)
}

/// Attribute macro on a free function — marks it as a producer and generates
/// a [`Producer`](r2e_core::beans::Producer) trait impl.
///
/// The macro generates a PascalCase struct from the function name
/// (e.g., `create_pool` → `CreatePool`) and implements the `Producer` trait
/// on it, with the function's return type as `Producer::Output`.
///
/// Supports both sync and async functions. Parameters are resolved from the
/// [`BeanContext`](r2e_core::beans::BeanContext) unless annotated with
/// `#[config("key")]`, in which case they are resolved from `R2eConfig`.
///
/// # Example
///
/// ```ignore
/// #[producer]
/// async fn create_pool(#[config("app.db.url")] url: String) -> SqlitePool {
///     SqlitePool::connect(&url).await.unwrap()
/// }
///
/// // Use with the builder:
/// AppBuilder::new()
///     .provide(config)
///     .register::<CreatePool>()   // registers SqlitePool
///     .build_state()
///     .await
/// ```
///
/// # Arguments
///
/// - `start` — register the produced value as a background service
///   ([`ServiceComponent`](r2e_core::ServiceComponent)); its `Deps` are folded
///   into the producer's own.
/// - `after(A, B, ..)` — **ordering-only** dependency edges. Each type joins
///   `Producer::dependencies()` (so the graph builds it first) and
///   `Producer::Deps` (so a missing registration is a compile error), but
///   becomes no function parameter. This is the declarative form of the unused
///   `_guard: InstanceGuard` parameter people write today:
///
///   ```ignore
///   #[producer(after(InstanceGuard))]
///   async fn create_doris_db(settings: DorisSettings) -> DorisDb { .. }
///   ```
///
///   Naming a type that is already a parameter is an error — a parameter is
///   already an edge.
///
/// # Return type
///
/// The return type IS the bean key, with one exception: a **literal**
/// `Result<T, E>` is split into `Producer::Output = T` + `Producer::Error = E`.
/// A one-argument alias (`anyhow::Result<T>`, `std::io::Result<T>`) is
/// rejected — the macro matches tokens and cannot see the hidden error type;
/// spell `Result<T, anyhow::Error>` out, or return `T` directly.
#[proc_macro_attribute]
pub fn producer(args: TokenStream, input: TokenStream) -> TokenStream {
    producer_attr::expand(args, input)
}

/// Attribute macro on a struct — generates a
/// [`FeatureModule`](r2e_core::di::module::FeatureModule) impl from a
/// declarative listing of providers, controllers, exports, and imports.
///
/// Every key is optional and defaults to empty. Register the module with
/// `.register_module::<M>()` on the builder — providers join the bean graph,
/// controllers are wired automatically at `build_state()`, and the
/// closed-subgraph encapsulation checks run at compile time.
///
/// An `imports(...)` entry is either a bean type or `module(OtherModule)`. The
/// latter appends the imported module's exports to this module's imports, so
/// composition never restates the exported bean types. Importing a module only
/// *requires* its exports; the app must still `.register_module::<OtherModule>()`
/// (deliberate — two modules importing the same module do not double-register).
///
/// `grpc_services(...)` is the transport peer of `controllers(...)`: the slice
/// owns its gRPC services, so they may inject the module's **private**
/// providers (the app-level `.register_grpc_service::<S>()` checks deps against
/// the application state, so its deps would have to be exported). They are
/// dependency-checked module-locally at `register_module` and registered by
/// `build_state()`. The key implies the `GrpcServer` plugin — it is appended to
/// `RequiredPlugins`, so a missing one is a compile error naming it.
///
/// # Example
///
/// ```ignore
/// #[module(
///     providers(OrderRepo, OrderService),
///     controllers(OrderController),
///     grpc_services(OrderGrpcService),         // may inject OrderRepo (private)
///     exports(OrderService),
///     imports(DbPool, module(BillingModule)),  // DbPool + BillingModule::Exports
/// )]
/// pub struct OrderModule;
///
/// AppBuilder::new()
///     .provide(db_pool)
///     .register_module::<BillingModule>()      // still register imported modules
///     .register_module::<OrderModule>()
///     .build_state()
///     .await
/// ```
#[proc_macro_attribute]
pub fn module(args: TokenStream, input: TokenStream) -> TokenStream {
    module_attr::expand(args, input)
}

/// Derive macro for simple beans whose `#[inject]` fields are resolved
/// from the [`BeanContext`](r2e_core::beans::BeanContext).
///
/// Fields annotated with `#[inject]` are pulled from the context.
/// Fields without `#[inject]` use `Default::default()`.
///
/// # Example
///
/// ```ignore
/// #[derive(Clone, Bean)]
/// pub struct OrderService {
///     #[inject] user_service: UserService,
///     #[inject] event_bus: LocalEventBus,
/// }
/// ```
#[proc_macro_derive(Bean, attributes(inject, config, live_config, config_section, default))]
pub fn derive_bean(input: TokenStream) -> TokenStream {
    bean_derive::expand(input)
}

/// Derive macro for **provision bundles** — collapse one `.provide(env.field)`
/// line per field into a single
/// [`provide_all`](r2e_core::AppBuilder::provide_all) call.
///
/// Typically applied to an [`App::Env`](r2e_core::App::Env): the generated
/// [`ProvideBundle`](r2e_core::di::bundle::ProvideBundle) impl emits exactly the
/// chain you would have written by hand, so the compile-time provision list `P`
/// grows with one entry per field, **in field order**, and each field type must
/// be `Clone + Send + Sync + 'static` like any provided bean.
///
/// ```ignore
/// #[derive(Clone, ProvideBundle)]
/// pub struct AppEnv {
///     pub config: R2eConfig,      // → override_config(..) — not a bean
///     pub pool: DbPool,           // → .provide(..)
///     pub s3: Option<S3Client>,   // → .provide(..) — the bean type is Option<S3Client>
/// }
///
/// // in App::build
/// b.provide_all(env).load_config::<Settings>()
/// ```
///
/// Field rules:
///
/// - **`R2eConfig`** — at most one field may be an
///   [`R2eConfig`](r2e_core::config::R2eConfig); it becomes
///   [`override_config`](r2e_core::AppBuilder::override_config) instead of a
///   provision, which removes the "call `override_config` before `load_config`"
///   ordering constraint from the app (`provide_all` itself must still run
///   before `load_config`). Two `R2eConfig` fields are a compile error.
///   Detection is **textual**: any field whose type path ends in `R2eConfig`
///   (with no generic arguments) is taken to be the config, so a type alias to
///   it is *not* recognised and an unrelated type of that name *is*.
/// - **`Option<T>`** — provided as-is. `Option<T>` is a first-class bean type in
///   R2E (keyed by `TypeId::of::<Option<T>>()`, injected as a hard dependency),
///   exactly like a `#[producer] -> Option<T>`; the bundle does not unwrap it
///   and does not conditionally skip the provision — a compile-time provision
///   list cannot depend on a runtime value.
/// - every other field is `.provide(..)`-ed.
///
/// Generic structs, tuple structs, unit structs, and enums are rejected.
#[proc_macro_derive(ProvideBundle)]
pub fn derive_provide_bundle(input: TokenStream) -> TokenStream {
    provide_bundle_derive::expand(input)
}

/// Derive macro for guards/interceptors with bean deps — generates the
/// [`DecoratorSpec`](r2e_core::DecoratorSpec) plumbing so the type can be
/// used in `#[guard(...)]` / `#[pre_guard(...)]` / `#[intercept(...)]`
/// without hand-writing a config spec + product pair.
///
/// The derived struct is the finished guard/interceptor (implement
/// `Guard<I>` / `Interceptor<R>` on it). Field attributes:
/// - `#[inject]` — resolved from the bean graph at controller registration
///   (compile-checked, like a controller `#[inject]`)
/// - `#[config("key")]` / `#[config_section(prefix = "...")]` — resolved
///   from `R2eConfig`
/// - plain fields — config set at the attribute site via the generated
///   `Type::spec(...)` constructor (declaration order)
///
/// Caveats: a *misspelled* field attribute is not rejected — the field
/// silently becomes a `spec(...)` constructor argument (the site then fails
/// to compile with an arity/type error rather than an attribute error). And
/// since `spec(...)` shares the struct's visibility, plain-field types must
/// be at least as visible as the struct (E0446 otherwise).
///
/// # Example
///
/// ```ignore
/// #[derive(DecoratorBean)]
/// pub struct DbAuditLog {
///     #[inject] pool: SqlitePool,
///     prefix: String,
/// }
///
/// impl<R: Send> Interceptor<R> for DbAuditLog { /* uses self.pool */ }
///
/// #[intercept(DbAuditLog::spec("api".into()))]
/// async fn create(&self) -> Json<User> { ... }
/// ```
#[proc_macro_derive(DecoratorBean, attributes(inject, config, live_config, config_section))]
pub fn derive_decorator_bean(input: TokenStream) -> TokenStream {
    decorator_bean_derive::expand(input)
}

/// Derive macro for background services — generates
/// [`ServiceComponent`](r2e_core::ServiceComponent) so the type can be
/// registered via
/// [`SpawnService::spawn_service`](r2e_core::SpawnService::spawn_service)
/// (extension trait, in the prelude) or produced by `#[producer(start)]`.
///
/// Field attributes mirror `#[controller(...)]`:
/// - `#[inject]` — clone from the bean graph (type must impl `Clone + Send + Sync`)
/// - `#[config("key")]` — resolve from `R2eConfig`
/// - `#[config_section(prefix = "...")]` — typed config section
/// - `#[live_config("key")]` — runtime-updatable `LiveConfig<T>` handle
///
/// The derive emits, besides `from_context`/`start`:
/// - `type Deps` — the type-level list of beans `from_context` pulls
///   (`R2eConfig` and `LiveConfigRegistry` included when the relevant field
///   kinds are present). It is compile-checked against the application state
///   at the registration call site, so a service reading an absent bean is a
///   compile error rather than a `ctx.get()` panic at startup.
/// - `config_keys()` — the declared `#[config]` / `#[config_section]` /
///   `#[live_config]` keys, presence-validated (`Required` only) when the
///   service is registered.
///
/// The user supplies an async `run(&self, rt::CancelToken)` method on the
/// struct; the generated `start` simply forwards to it.
///
/// # Turning a service off: `#[service(enabled = "…")]`
///
/// The struct attribute `#[service(enabled = "name")]` emits
/// [`ServiceComponent::enabled`](r2e_core::ServiceComponent::enabled). `name`
/// is looked up among the struct's own fields first — the usual case, a
/// `#[config("…")] enabled: bool` flag — and read as a `&self` method
/// returning `bool` otherwise:
///
/// ```ignore
/// #[derive(BackgroundService)]
/// #[service(enabled = "enabled")]
/// pub struct EmailWorker {
///     #[config("email.worker.enabled")] enabled: bool,
///     #[inject] mailer: Mailer,
/// }
/// ```
///
/// A disabled service is still registered, still resolves its beans, still
/// runs `from_context`, and still has its config keys/sections validated —
/// only `run()` is skipped, with an `info!` naming the service and the gate
/// (the *config key*, when the derive can see one). Turning a service off must
/// never turn its configuration errors off with it.
///
/// # Example
///
/// ```ignore
/// use r2e::prelude::*;
/// use r2e::rt::CancelToken;
///
/// #[derive(BackgroundService)]
/// pub struct EmailWorker {
///     #[inject] mailer: Mailer,
///     #[inject] executor: PoolExecutor,
///     #[config("email.batch_size")] batch_size: i64,
/// }
///
/// impl EmailWorker {
///     async fn run(&self, shutdown: CancelToken) { /* loop ... */ }
/// }
///
/// // Register in builder (`SpawnService` comes from the prelude):
/// app.spawn_service::<EmailWorker>();
/// ```
#[proc_macro_derive(
    BackgroundService,
    attributes(service, inject, config, live_config, config_section)
)]
pub fn derive_background_service(input: TokenStream) -> TokenStream {
    bg_service_derive::expand(input)
}

/// Derive macro that generates a [`Cacheable`](r2e_core::Cacheable) impl
/// using the JSON codec facade ([`r2e_core::json`]).
///
/// The type must implement `Serialize` and `DeserializeOwned`.
///
/// # Example
///
/// ```ignore
/// #[derive(Serialize, Deserialize, Cacheable)]
/// pub struct UserList {
///     pub users: Vec<User>,
/// }
/// ```
#[proc_macro_derive(Cacheable)]
pub fn derive_cacheable(input: TokenStream) -> TokenStream {
    cacheable_derive::expand(input)
}

/// Derive macro for strongly-typed configuration sections.
///
/// Generates a [`ConfigProperties`](r2e_core::config::typed::ConfigProperties)
/// impl that maps config keys (under a runtime prefix) to struct fields.
///
/// The prefix is provided at call-site (`from_config(&config, Some("app.database"))`),
/// not on the struct itself.
///
/// # Field attributes
///
/// | Attribute | Description |
/// |-----------|-------------|
/// | `#[config(default = <expr>)]` | Default value if key is missing |
/// | `#[config(key = "nested.key")]` | Override the config key path |
/// | `#[config(env = "VAR")]` | Explicit env var fallback |
/// | `#[config(section)]` | Nested `ConfigProperties` struct |
/// | `Option<T>` field type | Automatically optional (returns `None` if missing) |
/// | No attribute + non-Option | Required — `from_config()` returns error if missing |
///
/// Doc comments on fields become property descriptions in metadata.
///
/// # Validation
///
/// If the struct also derives `garde::Validate` (any `#[garde(...)]`
/// attribute on a field or on the struct), `from_config()` runs the garde
/// rules after construction and returns `ConfigError::Validation` with the
/// full dotted keys of every violation.
///
/// # Example
///
/// ```ignore
/// #[derive(ConfigProperties, Clone, Debug)]
/// pub struct DatabaseConfig {
///     /// Database connection URL
///     pub url: String,
///
///     /// Connection pool size (default: 10)
///     #[config(default = 10)]
///     pub pool_size: i64,
///
///     /// Optional connection timeout in seconds
///     pub timeout: Option<i64>,
/// }
///
/// // Usage:
/// let db_config = DatabaseConfig::from_config(&config, Some("app.database"))?;
/// ```
#[proc_macro_derive(ConfigProperties, attributes(config))]
pub fn derive_config_properties(input: TokenStream) -> TokenStream {
    config_derive::expand(input)
}

/// Derive macro that generates a [`FromConfigValue`] impl via serde deserialization.
///
/// The type must also implement `serde::Deserialize`. This is useful for enums
/// and other types where manual `FromConfigValue` would be tedious.
///
/// # Example
///
/// ```ignore
/// #[derive(serde::Deserialize, FromConfigValue, Clone, Debug)]
/// #[serde(rename_all = "lowercase")]
/// pub enum AppMode {
///     Development,
///     Production,
///     Staging,
/// }
/// ```
///
/// The generated impl delegates to [`deserialize_value`](r2e_core::config::deserialize_value),
/// which converts the `ConfigValue` to JSON and uses serde to deserialize.
#[proc_macro_derive(FromConfigValue)]
pub fn derive_from_config_value(input: TokenStream) -> TokenStream {
    from_config_value_derive::expand(input)
}

// ---------------------------------------------------------------------------
// gRPC support
// ---------------------------------------------------------------------------

/// Attribute macro for wiring a tonic-generated service trait into R2E.
///
/// The first argument is the path to the tonic-generated service trait
/// (e.g., `proto::user_service_server::UserService`). An optional
/// `descriptor = <expr>` argument names the service's encoded
/// `FileDescriptorSet` (`&'static [u8]`, typically
/// `tonic::include_file_descriptor_set!(...)` bytes) so gRPC server
/// reflection (`GrpcServer::with_reflection()`) can describe the service:
///
/// ```ignore
/// #[grpc_routes(proto::user_service_server::UserService, descriptor = proto::FILE_DESCRIPTOR_SET)]
/// ```
///
/// The struct must use [`macro@controller`] (for `#[inject]`, `#[config]`,
/// the request scope and the metadata module). The macro generates:
///
/// - A wrapper struct implementing the tonic trait: per call it builds an
///   HTTP head (`Parts`) from the tonic request, extracts the struct request
///   scope (`#[inject(identity)]` / `#[inject(request)]` fields) and any
///   `#[inject(identity)]` method parameter through the HTTP extractor
///   contract, runs the guards, then calls the method on the request façade
///   — all before a server stream opens
/// - An `impl GrpcService<S, W>` for the controller, generic over the state;
///   a missing extractor bean is a compile error at `register_grpc_service`
///
/// # Example
///
/// ```ignore
/// #[controller]
/// pub struct UserGrpcService {
///     #[inject] user_service: UserService,
///     #[inject(identity)] user: AuthenticatedUser,
///     #[config("grpc.max_page_size")] max_page: i64,
/// }
///
/// #[grpc_routes(proto::user_service_server::UserService)]
/// impl UserGrpcService {
///     #[intercept(Logged::info())]
///     async fn get_user(
///         &self,
///         request: Request<GetUserRequest>,
///     ) -> Result<Response<GetUserResponse>, Status> {
///         // ...
///     }
/// }
/// ```
#[proc_macro_attribute]
pub fn grpc_routes(args: TokenStream, input: TokenStream) -> TokenStream {
    #[cfg(feature = "grpc")]
    {
        let args = syn::parse_macro_input!(args as grpc_routes_parsing::GrpcRoutesArgs);
        let item = syn::parse_macro_input!(input as syn::ItemImpl);
        match grpc_routes_parsing::parse(args, item) {
            Ok(def) => grpc_codegen::generate(&def).into(),
            Err(err) => err.to_compile_error().into(),
        }
    }
    #[cfg(not(feature = "grpc"))]
    {
        let _ = (args, input);
        syn::Error::new(
            proc_macro2::Span::call_site(),
            "#[grpc_routes] requires the `grpc` feature on `r2e` (or `r2e-macros`)",
        )
        .to_compile_error()
        .into()
    }
}

/// Marker attribute declaring an MCP tool method inside `#[routes]`.
///
/// Arguments: `name = "..."`, `title = "..."`, `description = "..."` and the
/// annotation flags `read_only`, `destructive`, `idempotent`, `open_world`
/// (bare or `= <bool>`). This is a no-op on its own — it is consumed by
/// `#[routes]`.
#[proc_macro_attribute]
pub fn tool(_args: TokenStream, input: TokenStream) -> TokenStream {
    input
}

/// Marker attribute declaring an MCP resource method inside `#[routes]`.
///
/// Arguments: `uri = "..."` (required), `name = "..."`, `title = "..."`,
/// `description = "..."`, `mime_type = "..."`, `ttl = "30s"` (a duration
/// string, or whole seconds: `ttl = 30`) and `cache_scope = "public"` /
/// `"private"` (the `ttlMs` / `cacheScope` of the read result, unless the
/// method's return sets them), plus `scopes`/`any_scopes`.
/// This is a no-op on its own — it is consumed by `#[routes]`.
#[proc_macro_attribute]
pub fn resource(_args: TokenStream, input: TokenStream) -> TokenStream {
    input
}

/// Marker attribute declaring an MCP prompt method inside `#[routes]`.
///
/// Arguments: `name = "..."`, `title = "..."`, `description = "..."`, plus
/// `scopes`/`any_scopes`. Prompt arguments are derived from the method's
/// `Params<T>` schema. This is a no-op on its own — it is consumed by
/// `#[routes]`.
#[proc_macro_attribute]
pub fn prompt(_args: TokenStream, input: TokenStream) -> TokenStream {
    input
}

/// Marker attribute declaring an MCP completion provider inside
/// `#[routes]`: suggestions for a prompt argument or resource-template
/// variable, wired with `#[prompt(complete(arg = "method"))]` /
/// `#[resource(uri = "…", complete(var = "method"))]`.
///
/// Takes no arguments. The method takes a `Completion` (plus optionally
/// `#[inject(identity)]` and `CancelToken`) and returns
/// `impl IntoCompletion` (`Vec<String>`, `Completions`, or a `Result` of
/// either). This is a no-op on its own — it is consumed by `#[routes]`.
#[proc_macro_attribute]
pub fn completion(_args: TokenStream, input: TokenStream) -> TokenStream {
    input
}

/// Marker attribute declaring an MCP extension method inside `#[routes]`:
/// a JSON-RPC method the MCP specification does not define (`skills/list`),
/// served on the same endpoint as the tools.
///
/// Arguments: `name = "namespace/verb"` (required — the JSON-RPC method
/// name), plus `scopes`/`any_scopes`. The method takes `Params<T>` (the
/// request's `params`, `T: Deserialize`), `MethodCall`, `CancelToken`,
/// `McpSession`, `Progress` and `#[inject(identity)]`, and returns
/// `impl IntoMethodResult` (`Json<T>`, `serde_json::Value`, `()`, or a
/// `Result` of either). This is a no-op on its own — it is consumed by
/// `#[routes]`.
#[proc_macro_attribute]
pub fn method(_args: TokenStream, input: TokenStream) -> TokenStream {
    input
}

/// Mark an MCP `Params<T>` type as an object-shaped argument structure.
///
/// Only structs with named fields are accepted. Combine this derive with
/// `serde::Deserialize` and `schemars::JsonSchema`.
#[proc_macro_derive(ObjectParams)]
pub fn derive_object_params(input: TokenStream) -> TokenStream {
    #[cfg(feature = "mcp")]
    {
        object_params_derive::expand(input)
    }
    #[cfg(not(feature = "mcp"))]
    {
        let _ = input;
        syn::Error::new(
            proc_macro2::Span::call_site(),
            "#[derive(ObjectParams)] requires the `mcp` feature on `r2e` (or `r2e-macros`)",
        )
        .to_compile_error()
        .into()
    }
}

// ---------------------------------------------------------------------------
// Params derive
// ---------------------------------------------------------------------------

/// Derive macro for aggregating path, query, and header parameters into a
/// single struct.
///
/// Fields are annotated with `#[param(path)]`, `#[query]`, or
/// `#[header("Name")]` to indicate their extraction source. The generated
/// `FromRequestParts` implementation extracts and parses each field
/// automatically.
///
/// # Attributes
///
/// | Attribute | Source | Default name |
/// |---|---|---|
/// | `#[param(path)]` | URL path segments | field name |
/// | `#[param(path, name = "userId")]` | URL path segments | custom name |
/// | `#[query]` | Query string | field name |
/// | `#[query(name = "q")]` | Query string | custom name |
/// | `#[header("X-Custom")]` | HTTP headers | explicit name |
///
/// `Option<T>` fields are optional (absent = `None`).
/// Non-Option fields are required (absent = 400 Bad Request).
/// Conversion uses `FromStr` for non-String types.
///
/// # Example
///
/// ```ignore
/// #[derive(Params, garde::Validate)]
/// struct GetUserParams {
///     #[param(path)]
///     id: u64,
///
///     #[query]
///     #[garde(range(min = 1))]
///     page: Option<u32>,
///
///     #[header("X-Tenant-Id")]
///     #[garde(length(min = 1))]
///     tenant_id: String,
/// }
///
/// #[get("/{id}")]
/// async fn get(&self, params: GetUserParams) -> Json<User> {
///     // params.id, params.page, params.tenant_id extracted and validated
/// }
/// ```
#[proc_macro_derive(Params, attributes(query, header, param, params))]
pub fn derive_params(input: TokenStream) -> TokenStream {
    params_derive::expand(input)
}

/// Derive macro for ergonomic HTTP error types.
///
/// Generates `impl Display`, `impl IntoResponse`, `impl Error`, and
/// `impl From<T>` (for `#[from]` fields) from a simple enum declaration.
///
/// # Variant attributes
///
/// Each variant **must** have an `#[error(...)]` attribute:
///
/// | Form | Description |
/// |------|-------------|
/// | `#[error(status = NOT_FOUND, message = "...")]` | Explicit status + message |
/// | `#[error(status = NOT_FOUND)]` | Status only — message is inferred |
/// | `#[error(status = 429)]` | Numeric status code |
/// | `#[error(transparent)]` | Delegate to inner type's `IntoResponse` |
///
/// # Field attributes
///
/// | Attribute | Description |
/// |-----------|-------------|
/// | `#[from]` | Generate `From<T>` impl and use source for `Error::source()` |
///
/// # Message inference (when `message` is omitted)
///
/// 1. Single `String` field → uses the field value
/// 2. `#[from]` field → `source.to_string()`
/// 3. Unit variant → humanized name (`AlreadyExists` → `"Already exists"`)
///
/// # Message interpolation
///
/// - `{0}`, `{1}` for tuple fields
/// - `{field_name}` for named fields
///
/// # Example
///
/// ```ignore
/// #[derive(Debug, ApiError)]
/// pub enum MyError {
///     #[error(status = NOT_FOUND, message = "User not found: {0}")]
///     NotFound(String),
///
///     #[error(status = INTERNAL_SERVER_ERROR, message = "Database error")]
///     Database(#[from] sqlx::Error),
///
///     #[error(status = BAD_REQUEST)]
///     Validation(String),           // no message → uses field value
///
///     #[error(status = CONFLICT)]
///     AlreadyExists,                // unit variant → "Already exists"
///
///     #[error(transparent)]
///     Inner(#[from] HttpError),      // delegates to inner IntoResponse
/// }
/// ```
#[proc_macro_derive(ApiError, attributes(error, from))]
pub fn derive_api_error(input: TokenStream) -> TokenStream {
    api_error_derive::expand(input)
}

// ---------------------------------------------------------------------------
// Entry-point macros
// ---------------------------------------------------------------------------

/// Marks an `async fn main()` as the R2E application entry point.
///
/// Wraps the function body in a Tokio multi-thread runtime. It installs no
/// `tracing` subscriber: `build_state()` does, from the application's own
/// `tracing:` section (`tracing.enabled: false` to install nothing).
///
/// The canonical entry point declares the app via `impl r2e::App` and calls
/// [`r2e::launch`](r2e_core::launch) from a **parameterless** main:
///
/// ```ignore
/// #[r2e::main]
/// async fn main() {
///     r2e::launch::<MyApp>().await.unwrap();
/// }
/// ```
///
/// `main` must take no parameters (the old `setup`-by-convention hot-reload
/// path was removed; hot-reload now lives inside `launch`).
///
/// # Optional arguments
///
/// | Argument | Default | Description |
/// |----------|---------|-------------|
/// | `flavor` | `"multi_thread"` | Tokio runtime flavor |
/// | `worker_threads` | Tokio default | Number of worker threads |
/// | `max_blocking_threads` | Tokio default (512) | Max threads for blocking tasks |
/// | `thread_stack_size` | Tokio default (2 MiB) | Stack size per worker thread in bytes |
/// | `thread_name` | Tokio default | Worker thread name prefix |
/// | `global_queue_interval` | Tokio default (31) | How often to check the global queue |
/// | `event_interval` | Tokio default (61) | Max events processed per tick |
/// | `thread_keep_alive` | Tokio default (10s) | Keep-alive for blocking threads (seconds) |
/// | `start_paused` | `false` | Start runtime with time paused (useful for tests) |
///
/// # Examples
///
/// ```ignore
/// #[r2e::main]
/// async fn main() {
///     AppBuilder::new()
///         .build_state().await
///         .serve("0.0.0.0:8080").await.unwrap();
/// }
///
/// #[r2e::main(flavor = "current_thread")]
/// async fn main() { /* single-threaded runtime */ }
///
/// #[r2e::main(worker_threads = 4)]
/// async fn main() { /* 4 worker threads */ }
///
/// #[r2e::main(thread_stack_size = 8388608, max_blocking_threads = 128)]
/// async fn main() { /* 8 MiB stack, 128 blocking threads */ }
///
/// #[r2e::main(thread_name = "r2e-worker", thread_keep_alive = 30)]
/// async fn main() { /* named threads, 30s keep-alive */ }
/// ```
#[proc_macro_attribute]
pub fn main(args: TokenStream, input: TokenStream) -> TokenStream {
    main_attr::expand_main(args, input)
}

/// Marks an `async fn` as an R2E test.
///
/// Wraps the function body in a Tokio **multi-thread** runtime. The
/// subscriber is installed by the first `build_state()` of the process (a
/// booted `TestApp` included), from the test profile's `tracing:` section.
///
/// # App tests (`app = ...`)
///
/// With `app = <App type>`, the macro boots the [`App`](r2e_core::App)
/// implementation into a `TestApp` (test profile forced, `TestJwt` validators
/// pinned) and binds the test function's parameters from it:
///
/// - `app: TestApp` — the booted app,
/// - `jwt: TestJwt` — the app's auto-wired `TestJwt`,
/// - `#[inject] service: UserService` — any bean from the resolved graph.
///
/// Optional arguments:
///
/// - `with = |b| ...` — builder pre-configuration hook, the place to pin
///   mocks (`b.override_bean(...)`) and patch config
///   (`b.override_config_value(...)`),
/// - `jwt = false` — skip the `TestJwt` auto-wiring (`boot_plain`).
///
/// # Examples
///
/// ```ignore
/// #[r2e::test]
/// async fn test_health() {
///     let app = TestApp::from(build_router().await);
///     let res = app.get("/health").await;
///     assert_eq!(res.status(), 200);
/// }
///
/// #[r2e::test(app = MyApp)]
/// async fn lists_users(app: TestApp) {
///     app.get("/users").as_user("alice", &["user"]).send().await.assert_ok();
/// }
///
/// #[r2e::test(app = MyApp, with = |b| b.override_bean(FakeMailer::new()))]
/// async fn with_mock(app: TestApp, #[inject] mailer: FakeMailer) { /* ... */ }
/// ```
#[proc_macro_attribute]
pub fn test(args: TokenStream, input: TokenStream) -> TokenStream {
    main_attr::expand_test(args, input)
}

/// Attribute macro on an inherent `impl` block — generates one Cargo test per
/// `#[case]` method while sharing the suite instance and lifecycle hooks.
#[proc_macro_attribute]
pub fn test_suite(args: TokenStream, input: TokenStream) -> TokenStream {
    test_suite_attr::expand(args, input)
}

/// Marks a method inside `#[r2e::test_suite]` as a generated test case.
#[proc_macro_attribute]
pub fn case(_args: TokenStream, input: TokenStream) -> TokenStream {
    input
}

/// Marks the suite initializer inside `#[r2e::test_suite]`.
#[proc_macro_attribute]
pub fn before_all(_args: TokenStream, input: TokenStream) -> TokenStream {
    input
}

/// CamelCase alias for J2E-style suites.
#[proc_macro_attribute]
#[allow(non_snake_case)]
pub fn beforeAll(_args: TokenStream, input: TokenStream) -> TokenStream {
    input
}

/// Marks a per-case setup hook inside `#[r2e::test_suite]`.
#[proc_macro_attribute]
pub fn before_each(_args: TokenStream, input: TokenStream) -> TokenStream {
    input
}

/// CamelCase alias for J2E-style suites.
#[proc_macro_attribute]
#[allow(non_snake_case)]
pub fn beforeEach(_args: TokenStream, input: TokenStream) -> TokenStream {
    input
}

/// Marks a per-case teardown hook inside `#[r2e::test_suite]`.
#[proc_macro_attribute]
pub fn after_each(_args: TokenStream, input: TokenStream) -> TokenStream {
    input
}

/// CamelCase alias for J2E-style suites.
#[proc_macro_attribute]
#[allow(non_snake_case)]
pub fn afterEach(_args: TokenStream, input: TokenStream) -> TokenStream {
    input
}

/// Marks the suite finalizer inside `#[r2e::test_suite]`.
#[proc_macro_attribute]
pub fn after_all(_args: TokenStream, input: TokenStream) -> TokenStream {
    input
}

/// CamelCase alias for J2E-style suites.
#[proc_macro_attribute]
#[allow(non_snake_case)]
pub fn afterAll(_args: TokenStream, input: TokenStream) -> TokenStream {
    input
}
