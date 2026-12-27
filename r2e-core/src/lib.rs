//! Runtime foundation of R2E — a Quarkus-like ergonomic layer over Axum with
//! compile-time dependency injection.
//!
//! Applications depend on the `r2e` facade crate, which re-exports this crate
//! (its prelude included). Depend on `r2e-core` directly only when writing an
//! integration crate.
//!
//! # Main pieces
//!
//! - **Assembly:** [`AppBuilder`] — `.provide(..)` beans, `.plugin(..)`,
//!   `.build_state().await` into a type-level HList state, then
//!   `.register_controller::<T>()` and serve. The [`App`] trait plus [`launch`]
//!   give one assembly path shared by `main`, dev-reload and tests.
//! - **Controllers:** the [`Controller`] trait, implemented by the
//!   `#[controller]` + `#[routes]` macros (re-exported from `r2e-macros`).
//! - **Beans:** [`Bean`], [`AsyncBean`], [`Producer`] and the lifecycle hooks
//!   [`PostConstruct`], [`OnStart`], [`PreDestroy`]; feature modules via
//!   [`FeatureModule`].
//! - **Plugins:** [`Plugin`] / [`PluginInstall`], the extension point used by
//!   every integration crate.
//! - **Guards and interceptors:** [`Guard`], [`PreAuthGuard`], [`Interceptor`],
//!   built once at registration through [`DecoratorSpec`].
//! - **Configuration:** [`R2eConfig`], [`ConfigProperties`], [`LiveConfig`].
//! - **Errors:** [`HttpError`] and the [`Rejection`] error hub.
//! - **Request-scoped resources:** [`ManagedResource`]; pagination with
//!   [`Page`] / [`Pageable`].
//! - **Facades:** [`rt`] (async runtime), [`http`] (the HTTP layer re-exported
//!   from `r2e-http`) and [`json`] (the JSON codec).
//!
//! # Example
//!
//! ```rust,ignore
//! use r2e::prelude::*;
//!
//! #[controller(path = "/hello")]
//! pub struct HelloController;
//!
//! #[routes]
//! impl HelloController {
//!     #[get("/")]
//!     async fn hello(&self) -> &'static str {
//!         "Hello, world!"
//!     }
//! }
//!
//! #[r2e::main]
//! async fn main() {
//!     AppBuilder::new()
//!         .build_state()
//!         .await
//!         .register_controller::<HelloController>()
//!         .serve("0.0.0.0:3000")
//!         .await
//!         .unwrap();
//! }
//! ```
//!
//! # Guides
//!
//! The user guide lives in the repository under
//! [`docs/book`](https://github.com/plawn/r2e/tree/master/docs/book) and
//! [`docs/features`](https://github.com/plawn/r2e/tree/master/docs/features).

pub mod beans;
pub mod builder;
pub mod builtins;
pub mod config;
pub mod controller;
pub mod decorators;
pub mod di;
pub mod error;
pub mod http;
pub mod meta;
pub mod plugin;
pub mod prelude;
/// Async-runtime facade — re-export of the [`r2e_rt`] crate.
///
/// `r2e-rt` sits at the bottom of the workspace graph (below `r2e-http`), so it
/// is the crate that owns the `tokio` dependency. `r2e_core::rt::…` keeps
/// resolving to exactly what it always did.
pub use r2e_rt as rt;
pub mod runtime;
pub mod type_list;
pub mod types;
pub mod web;

// Used by macro-generated code (schema construction) so user crates don't
// need a direct serde_json dependency. `Value` / `json!` only — typed
// (de)serialization goes through [`json`].
#[doc(hidden)]
pub use serde_json;

/// The JSON codec façade (`to_vec` / `from_slice` / `JsonError`, …).
///
/// The one place that (de)serializes typed values; the backend is a Cargo
/// feature (`json-sonic`). See `plans/json-codec-containment.md`.
pub use r2e_http::json;

pub use beans::{
    AsyncBean, Bean, BeanContext, BeanError, BeanRegistry, BootError, BuildHList, LoadableConfig,
    OnStart, OnStartHook, PostConstruct, PreDestroy, Producer,
};
pub use builder::{
    boot_error_report, exit_on_boot_error, launch, App, AppBuilder, BootableApp, ControllerTuple,
    PreparedApp, RegisterController, RegisterControllers, RegisterModule, RegisterModules,
    RunningApp, ServeContext, SpawnService, TaskRegistryHandle,
};
pub use builtins::http_trace::{HttpTrace, HttpTraceBuilder, HttpTraceConfig};
pub use builtins::request_id::{RequestId, RequestIdPlugin};
pub use builtins::secure_headers::SecureHeaders;
pub use builtins::AdvancedHealth;
pub use builtins::WorkerHealth;
#[doc(hidden)]
#[allow(deprecated)]
pub use builtins::ConfiguredTracing;
pub use config::{
    deserialize_value, supervise_secret_watch, supervise_secret_watch_with_backoff,
    validate_declared_keys, validate_declared_sections, validate_keys, validate_section,
    ConfigError, ConfigProperties, ConfigProvider, ConfigProviderContext, ConfigUpdateSink,
    ConfigValidationDetail, ConfigValidationError, ConfigValue, ConfigWatchContext,
    DefaultSecretResolver, DisabledSecretSource, FromConfigValue, InMemorySecretSource, LiveConfig,
    LiveConfigReceiver, LiveConfigRegistry, LiveConfigSnapshot, MissingKeyError, PluginConfig,
    PropertyMeta, R2eConfig, SecretProvider, SecretProviderContext, SecretProviderStatus,
    SecretRef, SecretResolver, SecretSource, SecretString, SecretUpdateSink, SecretWatchContext,
    SectionValidator,
};
pub use controller::{ContextConstruct, Controller, EndpointDeps};
pub use decorators::claims::{Audience, ClientAccess, RealmAccess, StandardClaims};
pub use decorators::decorator::{
    decorator_config_errors, BeanDecoFill, Decorate, DecoratorSpec, HasDecoSlot, SelfBuilt,
    SharedDecoSlot,
};
pub use decorators::guards::{
    default_method, no_extensions, parse_forwarded_ip, ClientIp, Guard, GuardContext, GuardError,
    Identity, NoIdentity, PathParam, PathParams, PreAuthGuard, PreAuthGuardContext,
};
pub use decorators::interceptors::{Cacheable, Interceptor, InterceptorContext};
pub use di::event_subscriber::EventSubscriber;
pub use di::late::Late;
pub use di::meta::MetaRegistry;
pub use di::module::FeatureModule;
pub use di::scheduled_source::ScheduledSource;
pub use error::{
    ErrorProjector, ErrorSchema, ErrorSchemaInfo, HttpError, HttpErrorExt, Rejection, RejectionKind,
};
pub use plugin::{
    DeferredAction, DeferredContext, GraphHandle, LayerSlot, Plugin, PluginBuildContext,
    PluginBuildError, PluginDeps, PluginInstall, PluginSetupContext, RoutesContext,
};
pub use r2e_tracing;
pub use r2e_tracing::{
    capture_boot_logs, installed, AlreadyInstalled, BootLogs, BoxedLayer, JsonOptions, LogFields,
    Suppress, TracingOptions,
};
pub use runtime::harness::WorkerHarness;
pub use runtime::http_trace::{
    with_request, with_request_state, DefaultRequestSpan, HttpTraceLayer, HttpTraceSettings,
    MakeRequestSpan, RequestOutcome, RequestSpan, SpanState,
};
#[cfg(unix)]
pub use runtime::ingress::attach_reuseport_cbpf;
pub use runtime::ingress::{
    reuseport_supported, reuseport_tcp, reuseport_udp, AffinityError, CbpfInsn,
};
pub use runtime::layers::default_cors;
pub use runtime::lifecycle::StopHandle;
pub use runtime::mailbox::{Mailbox, MailboxError, Mailboxes};
pub use runtime::panic::{PanicHook, PanicHookSlot, PanicOrigin, PanicReport, PANIC_TARGET};
pub use runtime::service::{ServiceComponent, StopPhase};
// Removed entry points, kept only as compile-time migration shims
// (docs/migration/tracing-single-path.md).
#[doc(hidden)]
#[allow(deprecated)]
pub use runtime::tracing::{
    ensure_tracing_installed, init_tracing, init_tracing_from_config, init_tracing_with_config,
    try_init_tracing_with_config,
};
pub use runtime::tracing_config::{JsonLogConfig, LogFormat, SpanEvents, TracingConfig};
pub use runtime::worker::{
    PerWorkerServiceFactory, WorkerContext, WorkerInfo, WorkerRole, WorkerService,
};
pub use runtime::worker_local::{WorkerLocal, WorkerLocalGuard};
pub use runtime::worker_set::{WorkerSet, WorkerSlot, WorkerSnapshot, WorkerState};
pub use type_list::{
    AllGroupsSatisfied, AllSatisfied, BeanAccess, BeanLookup, BeanState, Contains, HBlock, HCons,
    HNil, HasBean, Here, TAppend, TCons, TNil, There,
};
pub use web::extract::{
    assert_unambiguous_extractor, BeanExtract, FromRequestPartsVia, OptionalFromRequestPartsVia,
    PeerAddr, ViaAxum, ViaBean, ViaOpt,
};
pub use web::managed::{
    record_managed_finalize_error, ManagedContext, ManagedDeps, ManagedErr, ManagedGuard,
    ManagedOutcome, ManagedOutcomeKind, ManagedResource,
};
pub use web::pagination::{Page, Pageable};
pub use web::params::ParamLocation;
pub use web::request_head::RequestHead;

// Dev-reload helpers
#[cfg(feature = "dev-reload")]
pub use runtime::dev::{
    commit_dev_cycle, has_staged_dev_cycle, invalidate_state_cache, rollback_dev_cycle,
};

// Entry-point macros
pub use r2e_macros::main;
pub use r2e_macros::test;
pub use r2e_macros::test_suite;
