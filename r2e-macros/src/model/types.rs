use crate::model::route::HttpMethod;

/// One parsed transport member: what every transport reads off a method,
/// before its own shape (HTTP path, MCP arguments, gRPC trait method) is
/// layered on top.
pub struct MemberDef {
    /// The method name.
    pub name: syn::Ident,
    /// The method item, decorator/marker attributes and the identity
    /// parameter's marker stripped.
    pub fn_item: syn::ImplItemFn,
    /// Parsed decorator attributes, restricted to the transport's plugins.
    pub decorators: MethodDecorators,
    /// The `#[inject(identity)]` handler parameter, if any.
    pub identity_param: Option<IdentityParam>,
    /// The doc comment, verbatim (line structure preserved).
    pub doc: Option<String>,
    /// Whether the method carries `#[deprecated]` (a standard attribute,
    /// left on the method).
    pub deprecated: bool,
}

pub struct InjectedField {
    pub name: syn::Ident,
    /// The declared field type. Used by `ContextConstruct` codegen
    /// (`ctx.get::<Ty>()`) and the controller's `Deps` list.
    pub ty: syn::Type,
}

pub struct IdentityField {
    pub name: syn::Ident,
    /// The user's own attributes on the field (doc comments, `#[allow]`, …),
    /// minus the `#[inject(...)]` helper. The field is stripped from the
    /// physical core struct and re-declared on the request-data extractor and
    /// the façade, so without carrying them here they vanish (task #985).
    pub attrs: Vec<syn::Attribute>,
    /// The type as declared on the struct (may be `Option<T>`). Used for the
    /// request-data field, the façade field, and `FromRequestParts` extraction.
    pub ty: syn::Type,
    /// The identity type unwrapped from `Option<T>`. Used for `IdentityType` and
    /// `guard_identity` (guards see `Option<&T>`, never `Option<&Option<T>>`).
    pub inner_ty: syn::Type,
    /// Whether the field was declared as `Option<T>`.
    pub is_optional: bool,
}

/// A `#[inject(request)]` field: any type implementing `FromRequestParts<State>`,
/// extracted per request and moved onto the generated request façade. Unlike
/// identity fields, request fields are not visible to guards. Multiple are
/// allowed; `Option<T>` is allowed.
pub struct RequestField {
    pub name: syn::Ident,
    pub ty: syn::Type,
    /// See [`IdentityField::attrs`].
    pub attrs: Vec<syn::Attribute>,
}

pub struct ConfigField {
    pub name: syn::Ident,
    pub key: String,
    pub ty_name: String,
    /// Whether the field was declared as `Option<T>`. Optional config fields
    /// are not emitted into the controller's `validate_config` key list (an
    /// absent key is legal → `None`) and initialize with a `NotFound → None`
    /// fallback instead of panicking.
    pub is_option: bool,
}

/// A `#[live_config("key")] field: LiveConfig<T>` controller field.
///
/// App-scoped exactly like [`ConfigField`] — resolved once at registration from
/// the `LiveConfigRegistry` bean and stored on the controller core. The handle
/// is the live part: per-request freshness comes from `field.get()`, not from
/// re-resolution. The key is reported in the core's `config_keys()` as
/// `ConfigKeyKind::Live`: never presence-validated (an absent value is legal —
/// `get()` returns a `Result`) and never fingerprinted (freshness arrives by
/// push, so rebuilding the core on an edit would be pointless churn).
pub struct LiveConfigField {
    pub name: syn::Ident,
    /// Declared field type (`LiveConfig<T>`). Kept for the resolution span.
    pub ty: syn::Type,
    pub key: String,
    pub ty_name: String,
}

pub struct ConfigSectionField {
    pub name: syn::Ident,
    pub ty: syn::Type,
    pub prefix: String,
}

pub struct ConsumerMethod {
    pub bus_field: String,
    pub topic: Option<String>,
    pub deserializer: Option<String>,
    pub filter: Option<String>,
    pub retry: Option<u32>,
    pub dlq: Option<String>,
    pub event_type: syn::Type,
    /// Whether the method is a plain fan-out subscriber (`-> ()` /
    /// `-> Result<(), E>`) or a request-reply responder (non-`()` return).
    pub kind: ConsumerKind,
    /// Method-level `#[intercept(...)]` sites. Controller-level intercepts are
    /// prepended (outermost) at codegen time, mirroring the scheduled path.
    pub intercept_fns: Vec<syn::Expr>,
    pub fn_item: syn::ImplItemFn,
}

/// How a `#[consumer]` method is wired against the [`EventBus`].
///
/// Determined from the method's return type: a `()` (or `Result<(), E>`)
/// return is a fan-out subscriber; any other return type is a Quarkus
/// `@ConsumeEvent`-style responder whose return value IS the reply.
#[derive(Clone)]
pub enum ConsumerKind {
    /// Fan-out subscriber — registered via `EventBus::subscribe`.
    Subscriber,
    /// Request-reply responder — registered via `EventBus::respond`. The
    /// method's return value is the reply payload.
    Responder {
        /// The reply payload type (`Resp`). For a fallible responder this is
        /// the `Ok` type unwrapped from `Result<Resp, E>`.
        resp_type: Box<syn::Type>,
        /// `true` when the method returns `Result<Resp, E>` (the `Err` is
        /// mapped to the responder error string → `EventBusError::Remote`).
        fallible: bool,
    },
}

#[derive(Clone)]
pub struct ScheduledConfig {
    /// Interval in milliseconds (parsed from integer seconds or duration string).
    pub every_ms: Option<u64>,
    pub cron: Option<String>,
    /// Initial delay in milliseconds (parsed from integer seconds or duration string).
    pub initial_delay_ms: Option<u64>,
    pub name: Option<String>,
    /// Self-overlap policy from `#[scheduled(overlap = "...")]` (default `Skip`).
    pub overlap: OverlapMode,
    /// Skip predicate from `#[scheduled(skip_if = "method")]` — names a plain
    /// `&self -> bool` method (sync or async) on the same impl block, checked
    /// before every tick (Quarkus `skipExecutionIf`). Kept as the literal for
    /// error spans; resolved against the impl block by each host macro.
    pub skip_if: Option<syn::LitStr>,
    /// Cadence provider from `#[scheduled(schedule = "method")]` — names a
    /// plain **sync** `&self -> ScheduleConfig` method on the same impl block,
    /// called once at registration (where the task definition is built), so
    /// the cadence can come from a `#[config]` field, an injected policy bean,
    /// or any computation. Mutually exclusive with `every`/`cron`/
    /// `initial_delay` (the method owns the whole `ScheduleConfig`). Kept as
    /// the literal for error spans; resolved against the impl block by each
    /// host macro.
    pub schedule: Option<syn::LitStr>,
}

/// Parsed `overlap = "..."` value for `#[scheduled]` — mirrors
/// `r2e_scheduler::OverlapPolicy`.
#[derive(Default, Clone, Copy)]
pub enum OverlapMode {
    /// Never run a job concurrently with itself (default).
    #[default]
    Skip,
    /// Let a job overlap with itself.
    Concurrent,
}

pub struct ScheduledMethod {
    pub config: ScheduledConfig,
    pub intercept_fns: Vec<syn::Expr>,
    pub fn_item: syn::ImplItemFn,
}

/// Method annotated with `#[async_exec]` — submitted to a `PoolExecutor`.
pub struct AsyncExecMethod {
    /// Name of the controller field holding the executor. Default: `executor`.
    pub executor_field: syn::Ident,
    /// Original `async fn` body, kept as-is and rendered as
    /// `__r2e_async_<name>_inner` in the impl block.
    pub fn_item: syn::ImplItemFn,
}

/// Shared decorator data extracted from method attributes.
/// Used by RouteMethod, SseMethod, WsMethod, and GrpcMethod.
#[derive(Default)]
pub struct MethodDecorators {
    pub roles: Vec<String>,
    pub all_roles: Vec<String>,
    pub intercept_fns: Vec<syn::Expr>,
    pub guard_fns: Vec<syn::Expr>,
    pub pre_auth_guard_fns: Vec<syn::Expr>,
    pub middleware_fns: Vec<MiddlewareFn>,
    pub layer_exprs: Vec<LayerExpr>,
    pub status_override: Option<u16>,
    pub returns_type: Option<syn::Type>,
    /// `#[anonymous]` — opt this route out of the controller's struct-level
    /// identity: no extraction runs and the method is emitted on the core
    /// (reading the identity field is a compile error).
    pub anonymous: bool,
}

/// One `#[middleware(..)]` entry.
pub struct MiddlewareFn {
    /// The middleware function.
    pub path: syn::Path,
    /// `#[middleware(fn, state)]`: registered with
    /// `MethodRoutes::middleware_fn_with_state`, handing the function the
    /// controller core as a leading `Arc<Self>` argument.
    pub with_state: bool,
}

/// One `#[layer(..)]` entry.
pub enum LayerExpr {
    /// Any expression evaluating to a tower `Layer` — today's form.
    Const(syn::Expr),
    /// `#[layer(|this: &Self| expr)]`: a closure over the controller core,
    /// called once at route registration (never per request).
    FromSelf(syn::ExprClosure),
}

pub struct IdentityParam {
    pub index: usize,
    /// The inner identity type (e.g. `AuthenticatedUser`), unwrapped from `Option<T>` if optional.
    pub ty: syn::Type,
    /// Whether the parameter was declared as `Option<T>`.
    pub is_optional: bool,
}

/// Parameter marked with `#[managed]` for automatic lifecycle management.
pub struct ManagedParam {
    pub index: usize,
    pub ty: syn::Type,
}

pub struct RouteMethod {
    pub method: HttpMethod,
    pub path: String,
    pub member: MemberDef,
    pub managed_params: Vec<ManagedParam>,
    /// `#[fallback]` route: registered via `Routes::fallback` instead of
    /// `.route(path, ...)`. `method`/`path` are placeholders (`Any` / `""`).
    pub is_fallback: bool,
}

/// Keep-alive configuration for SSE endpoints.
pub enum SseKeepAlive {
    /// Use the default keep-alive (Axum default).
    Default,
    /// Custom interval in seconds.
    Interval(u64),
    /// Disable keep-alive.
    Disabled,
}

pub struct SseMethod {
    pub path: String,
    pub keep_alive: SseKeepAlive,
    pub member: MemberDef,
}

/// One `#[ws]` size limit (`max_message_size` / `max_frame_size`).
pub enum WsLimit {
    /// `max_message_size = 64 * 1024` — any expression of type `usize`.
    Expr(syn::Expr),
    /// `max_message_size = "method"` — a sync `&self -> usize` method of the
    /// same impl block (plain, or a `#[request_helper]`), called at each
    /// upgrade: the value comes from a `#[config]` field, an injected bean,
    /// or the request — the method may borrow the route's own parameters
    /// (`&Path<..>`, the identity), matched by type.
    Method(syn::LitStr),
}

pub struct WsMethod {
    pub path: String,
    /// `protocols = [..]`: the subprotocols the route supports (most preferred
    /// first), each an expression of type `&'static str`. Empty = none.
    pub protocols: Vec<syn::Expr>,
    /// `max_message_size = ..`: largest message the session accepts, in bytes.
    pub max_message_size: Option<WsLimit>,
    /// `max_frame_size = ..`: largest frame the session accepts, in bytes.
    pub max_frame_size: Option<WsLimit>,
    pub member: MemberDef,
    /// Index of the WsStream/WebSocket parameter among typed params, or None if returning WsHandler.
    pub ws_param: Option<WsParam>,
}

pub struct WsParam {
    pub index: usize,
    /// True if the type is WsStream (vs raw WebSocket).
    pub is_ws_stream: bool,
}
