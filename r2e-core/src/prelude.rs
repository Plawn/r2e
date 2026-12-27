//! R2E prelude — import everything you need with a single `use`.
//!
//! ```ignore
//! use r2e_core::prelude::*;
//!
//! #[controller(path = "/my")]
//! pub struct MyController {
//!     #[inject]  my_service: MyService,
//!     #[inject(identity)] user: AuthenticatedUser,
//!     #[config("app.greeting")] greeting: String,
//! }
//!
//! #[routes]
//! impl MyController {
//!     #[get("/hello")]
//!     async fn hello(&self) -> Json<String> {
//!         Json(self.greeting.clone())
//!     }
//! }
//! ```

// ── Macros (from r2e-macros) ────────────────────────────────────────────

/// Attribute macro — emits the physical struct plus its metadata, Axum
/// request façade, extractor, and `ContextConstruct` impl.
pub use r2e_macros::controller;

/// Attribute macro on `impl` blocks — generates Axum handlers, route wiring,
/// and `Controller` trait impl.
pub use r2e_macros::routes;

// HTTP method attributes
pub use r2e_macros::{any, delete, fallback, get, patch, post, put};

// Route-level attributes
pub use r2e_macros::{
    anonymous, guard, intercept, layer, managed, middleware, pre_guard, request_helper, returns,
    roles, status,
};

// SSE & WebSocket attributes
pub use r2e_macros::{sse, ws};

// Event & scheduling attributes
pub use r2e_macros::{consumer, scheduled};

// gRPC attribute
pub use r2e_macros::grpc_routes;
pub use r2e_macros::{completion, method, prompt, resource, tool, ObjectParams};

// Entry-point macro (r2e::test is NOT in prelude to avoid conflict with #[test])
pub use r2e_macros::main;
pub use r2e_macros::test_suite;
pub use r2e_macros::{
    afterAll, afterEach, after_all, after_each, beforeAll, beforeEach, before_all, before_each,
    case,
};

// Bean / DI macros
pub use r2e_macros::bean;
pub use r2e_macros::module;
pub use r2e_macros::producer;
pub use r2e_macros::BackgroundService;
pub use r2e_macros::Bean;
pub use r2e_macros::DecoratorBean;
pub use r2e_macros::ProvideBundle;

// Config macros
pub use r2e_macros::ConfigProperties;
pub use r2e_macros::FromConfigValue;

// Cache macros
pub use r2e_macros::Cacheable;

// Error macros
pub use r2e_macros::ApiError;

// ── Core types (from r2e-core) ──────────────────────────────────────────

pub use crate::beans::BootError;
pub use crate::builder::{
    launch, App, AppBuilder, BootableApp, PreparedApp, RegisterController, RegisterControllers,
    RegisterModule, RegisterModules, SpawnService,
};
pub use crate::runtime::lifecycle::StopHandle;
pub use crate::runtime::mailbox::Mailboxes;
pub use crate::runtime::worker::{WorkerContext, WorkerInfo, WorkerService};
pub use crate::runtime::worker_local::WorkerLocal;
pub use crate::builtins::WorkerHealth;
pub use crate::runtime::worker_set::WorkerSet;
// NOTE: `BeanAccess` is deliberately NOT in the prelude: its blanket impl puts
// a `get` method on every type, which would shadow inherent `get`s reached
// through `Deref` (e.g. `Arc<DashMap>::get`). Import it explicitly where
// needed: `use r2e_core::type_list::BeanAccess;`.
pub use crate::builtins::request_id::{RequestId, RequestIdPlugin};
pub use crate::builtins::secure_headers::SecureHeaders;
pub use crate::builtins::{
    AdvancedHealth, Cors, DevReload, Health, HttpTrace, HttpTraceBuilder, HttpTraceConfig,
    NormalizePath,
};
// Removed plugin, kept only so `.plugin(Tracing)` names the migration page.
#[doc(hidden)]
#[allow(deprecated)]
pub use crate::builtins::Tracing;
pub use crate::config::{
    ConfigError, ConfigProperties, ConfigProvider, ConfigProviderContext, ConfigUpdateSink,
    ConfigValidationDetail, ConfigValue, ConfigWatchContext, DisabledSecretSource, FromConfigValue,
    InMemorySecretSource, LiveConfig, LiveConfigReceiver, LiveConfigRegistry, LiveConfigSnapshot,
    NoChildren, PluginConfig, PropertyMeta, R2eConfig, SecretProvider, SecretProviderContext,
    SecretProviderStatus, SecretRef, SecretSource, SecretString, SecretUpdateSink,
    SecretWatchContext, SerdeConfig,
};
pub use crate::controller::ContextConstruct;
pub use crate::controller::Controller as ControllerTrait;
pub use crate::decorators::claims::{Audience, ClientAccess, RealmAccess, StandardClaims};
pub use crate::decorators::decorator::{DecoratorSpec, SelfBuilt};
pub use crate::decorators::guards::{
    ClientIp, Guard, GuardContext, GuardError, Identity, NoIdentity, PathParam, PathParams,
    PreAuthGuard, PreAuthGuardContext,
};
pub use crate::decorators::interceptors::{Interceptor, InterceptorContext};
pub use crate::di::event_subscriber::EventSubscriber;
pub use crate::di::module::FeatureModule;
pub use crate::di::scheduled_source::ScheduledSource;
pub use crate::error::{ErrorSchema, HttpError, HttpErrorExt, Rejection, RejectionKind};
pub use crate::plugin::{
    GraphHandle, LayerSlot, Plugin, PluginBuildContext, PluginBuildError, PluginSetupContext,
    RoutesContext,
};
pub use crate::runtime::http_trace::{
    with_request, with_request_state, MakeRequestSpan, RequestOutcome, RequestSpan, SpanState,
};
pub use crate::runtime::panic::{PanicOrigin, PanicReport};
pub use crate::runtime::tracing_config::{LogFormat, SpanEvents, TracingConfig};
pub use crate::type_list::BeanLookup;
pub use crate::web::extract::{
    BeanExtract, FromRequestPartsVia, OptionalFromRequestPartsVia, PeerAddr,
};
pub use crate::web::managed::{
    ManagedContext, ManagedDeps, ManagedErr, ManagedOutcome, ManagedOutcomeKind, ManagedResource,
};
pub use crate::web::pagination::{Page, Pageable};
pub use crate::web::request_head::RequestHead;

// ── Type aliases ──────────────────────────────────────────────────────────

pub use crate::types::{ApiResult, JsonResult, StatusResult};

// ── HTTP re-exports ────────────────────────────────────────────────────────

// Core types
pub use crate::http::{Body, Bytes, Extension, HeaderMap, Json, Routes, StatusCode, Uri};

// Extractors
pub use crate::http::extract::{
    ConnectInfo, DefaultBodyLimit, Form, FromRef, FromRequest, FromRequestParts, MatchedPath,
    OriginalUri, Path, Query, Request, State,
};

// Headers
pub use crate::http::header::{
    HeaderName, HeaderValue, Method, ACCEPT, AUTHORIZATION, CACHE_CONTROL, CONTENT_LENGTH,
    CONTENT_TYPE, COOKIE, HOST as HOST_HEADER, LOCATION, ORIGIN, REFERER, SET_COOKIE, USER_AGENT,
};

// Response types
pub use crate::http::response::{
    Html, IntoHttpResponse, IntoResponse, Redirect, Response, Sse, SseEvent, SseKeepAlive,
};

// Middleware
pub use crate::http::middleware::Next;

#[cfg(feature = "validation")]
pub use crate::web::validation::Validate;
pub use r2e_macros::Params;

// SSE broadcaster + typed topics + per-key rooms
pub use crate::web::sse::{
    LagPolicy, SseBroadcaster, SseRooms, SseSerializeError, SseSubscription, SseTopic,
};

#[cfg(feature = "multipart")]
pub use crate::web::multipart::{
    FromMultipart, Multipart, MultipartSchema, TypedMultipart, UploadedFile,
};

#[cfg(feature = "multipart")]
pub use r2e_macros::FromMultipart;

#[cfg(feature = "ws")]
pub use crate::http::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};

#[cfg(feature = "ws")]
pub use crate::web::ws::{
    WsBroadcastReceiver, WsBroadcaster, WsError, WsHandler, WsRooms, WsStream,
};

#[cfg(feature = "dev-reload")]
pub use crate::runtime::dev::invalidate_state_cache;
