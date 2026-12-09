//! MCP (Model Context Protocol) server support for R2E.
//!
//! Exposes `#[tool]` methods on `#[routes]` types over MCP's streamable
//! HTTP transport, with the same DX as HTTP controllers: `#[inject]`,
//! `#[config]`, guards (`#[roles]`/`#[guard]` — the SAME `Guard<I>` machinery
//! HTTP uses), interceptors, typed config, graceful shutdown, sharded
//! serving.
//!
//! rmcp is the wire only — R2E dispatches tools itself; every rmcp type
//! relevant to users stays behind this crate's own surface.
//!
//! # Example
//!
//! ```ignore
//! use r2e::prelude::*; // enable the `mcp` feature on the facade
//!
//! #[controller]
//! pub struct MathTools {
//!     #[inject] calc: CalcService,
//! }
//!
//! #[routes]
//! impl MathTools {
//!     /// Add two numbers.
//!     #[tool(name = "add", read_only)]
//!     async fn add(&self, Params(p): Params<AddIn>) -> Json<AddOut> {
//!         Json(self.calc.add(p.a, p.b))
//!     }
//! }
//!
//! AppBuilder::new()
//!     .provide(CalcService::new())
//!     .plugin(McpServer::new())
//!     .build_state()
//!     .await
//!     .register_mcp_service::<MathTools>()
//!     .serve_auto()
//! ```

pub mod auth;
mod catalog;
pub mod config;
pub mod dynamic;
pub mod elicitation;
mod mrtr;
pub mod error;
mod global;
pub mod guard;
pub mod handler;
mod identity;
#[cfg(feature = "loopback")]
pub mod loopback;
mod pagination;
pub mod params;
pub mod plugin;
pub mod progress;
pub mod registry;
mod request_log;
pub mod resource_updates;
pub mod result;
pub mod route;
pub mod service;
pub mod session;
#[cfg(feature = "testing")]
pub mod testing;
mod uri_template;

use r2e_core::type_list::AllSatisfied;
use r2e_core::EndpointDeps;

pub use auth::{
    McpAuthConfig, McpAuthorizer, McpBasicAuthConfig, McpPrincipal, McpPublicClientConfig,
    McpTokenValidator, ToolRequirements, ViaMcpAuth,
};
pub use config::{McpConfig, McpSessionConfig};
pub use dynamic::{
    DynamicPrompt, DynamicPromptHandler, DynamicResource, DynamicTool, DynamicToolHandler,
    NoParams, WithParams,
};
pub use elicitation::{ElicitError, Elicited, McpClient};
pub use error::{http_error_to_mcp, McpError};
pub use global::{McpRegistry, RegistryEdit};
pub use identity::McpCaller;
#[cfg(feature = "loopback")]
pub use loopback::{
    CallToolRequestParams, LoopbackConnect, LoopbackError, LoopbackIdentity, LoopbackSession,
    McpLoopback,
};
pub use params::{ObjectParams, Params, ToolParams};
pub use plugin::McpServer;
#[doc(hidden)]
pub use plugin::{rmcp_noise, RMCP_NOISE};
#[doc(hidden)]
pub use uri_template::UriTemplate;
pub use progress::Progress;
pub use registry::{McpServiceRegistry, RegisteredMcpService};
pub use resource_updates::McpResourceUpdates;
pub use result::{IntoPromptResult, IntoResourceResult, IntoToolResult, ResourceRead, WithMeta};
pub use route::{
    Completion, CompletionFuture, CompletionInvoke, CompletionProvider, CompletionRef, Completions,
    IntoCompletion, IntoMethodResult, McpGroup, McpRoutes, MethodCall, MethodFuture, MethodInvoke,
    MethodRoute, PromptArgumentDef, PromptCall, PromptFuture, PromptInvoke, PromptRoute,
    ResourceCall, ResourceFuture, ResourceInvoke, ResourceRoute, SchemaObject, ToolAnnotations,
    ToolCall, ToolFuture, ToolInvoke, ToolRoute,
};
pub use service::McpService;
pub use session::{
    InMemoryMcpSessionStore, McpMemberError, McpSession, McpSessionError, McpSessionInit,
    McpMember, McpView, McpViewFilter,
    McpSessionStore, McpSessionStoreError, McpSessionStoreFuture, McpSessions, SessionId,
    SessionInit, SessionToolset,
};

/// A finished JSON-RPC error (`code`, `message`, `data`): what
/// [`McpError::Rpc`] carries to the client as written.
pub use rmcp::model::ErrorData;
/// The free-form `_meta` object a tool, resource or prompt advertises in its
/// list entry (`ToolRoute::meta`, `#[tool(meta = …)]`, `DynamicTool::meta`).
/// Build one with [`meta!`].
pub use rmcp::model::MetaObject;
/// An MCP protocol revision (`ProtocolVersion::V_2025_11_25`, …), for
/// [`McpServer::max_protocol_version`].
pub use rmcp::model::ProtocolVersion;
/// The author of a [`PromptMessage`] (`user` / `assistant`).
pub use rmcp::model::Role as PromptMessageRole;

/// Build a [`MetaObject`] from a JSON object literal (`serde_json::json!`
/// syntax, braces required):
///
/// ```rust
/// use r2e_mcp::{meta, MetaObject};
///
/// let m: MetaObject = meta!({ "ui": { "resourceUri": "ui://widget" } });
/// assert_eq!(m["ui"]["resourceUri"], "ui://widget");
/// ```
#[macro_export]
macro_rules! meta {
    ({ $($tt:tt)* }) => {
        $crate::__macro_support::meta_from_value($crate::__macro_support::json!({ $($tt)* }))
    };
}
/// Raw wire result/content types, re-exported for tools, resources and
/// prompts that build results by hand without importing rmcp directly.
pub use rmcp::model::{
    CacheScope, CallToolResult, GetPromptResult, PromptMessage, ReadResourceResult,
    ResourceContents,
};

/// Re-export of `schemars` for generated code (input/output schema probes)
/// and for deriving `JsonSchema` on tool parameter types without a direct
/// dependency.
pub use schemars;

/// Extension trait for `AppBuilder` to register MCP services.
///
/// The MCP analog of `register_controller` for HTTP — including the
/// compile-time dependency check: the service's [`EndpointDeps`] (its core's
/// `#[inject]` fields plus every `#[intercept(...)]`/`#[guard(...)]` spec's
/// deps, emitted by `#[routes]`) are checked against the application
/// state via `AllSatisfied`, so a missing bean is a compile error at this
/// call site.
///
/// The members' `#[inject(identity)]` extractors are checked here too: each
/// identity type must implement
/// [`FromRequestPartsVia`](r2e_core::web::extract::FromRequestPartsVia)
/// against the application state, exactly as on an HTTP route.
///
/// `T`, `W` and `DepIdx` are inference-only witnesses (the same pattern as
/// [`RegisterController`](r2e_core::RegisterController)): call sites write
/// `.register_mcp_service::<MathTools>()` and never name them.
pub trait AppBuilderMcpExt<T, W, DepIdx>: Sized
where
    T: Clone + Send + Sync + 'static,
{
    /// Register an MCP service whose tools are wired into the MCP endpoint.
    ///
    /// The service is built immediately from the retained bean graph
    /// ([`AppBuilder::bean_context`](r2e_core::AppBuilder::bean_context)).
    ///
    /// # Panics
    ///
    /// Panics if config keys or sections declared on the service (or on any
    /// of its decorator specs) fail validation. Use
    /// [`try_register_mcp_service`](Self::try_register_mcp_service) for a
    /// non-panicking alternative.
    fn register_mcp_service<S>(self) -> Self
    where
        S: McpService<T, W> + EndpointDeps + Send + Sync,
        S::Deps: AllSatisfied<T, DepIdx>;

    /// Register an MCP service, returning config-validation errors instead
    /// of panicking.
    ///
    /// Behaves exactly like
    /// [`register_mcp_service`](Self::register_mcp_service) on success. On
    /// failure the service's aggregated
    /// [`ConfigValidationError`](r2e_core::config::ConfigValidationError) is
    /// returned and the builder is consumed.
    fn try_register_mcp_service<S>(self) -> Result<Self, r2e_core::config::ConfigValidationError>
    where
        S: McpService<T, W> + EndpointDeps + Send + Sync,
        S::Deps: AllSatisfied<T, DepIdx>;
}

impl<T, W, DepIdx> AppBuilderMcpExt<T, W, DepIdx> for r2e_core::AppBuilder<T>
where
    T: Clone + Send + Sync + 'static,
{
    fn register_mcp_service<S>(self) -> Self
    where
        S: McpService<T, W> + EndpointDeps + Send + Sync,
        S::Deps: AllSatisfied<T, DepIdx>,
    {
        self.try_register_mcp_service::<S>().unwrap_or_else(|err| {
            panic!(
                "{}",
                r2e_core::config::ConfigErrorReport::scoped(
                    "mcp service",
                    &std::any::type_name::<S>(),
                    &err
                )
            )
        })
    }

    fn try_register_mcp_service<S>(
        mut self,
    ) -> Result<Self, r2e_core::config::ConfigValidationError>
    where
        S: McpService<T, W> + EndpointDeps + Send + Sync,
        S::Deps: AllSatisfied<T, DepIdx>,
    {
        // Aggregated config validation, before anything is built — the MCP
        // peer of the `register_controller` banner. Covers the core's own
        // `#[config]` keys and every decorator spec's.
        if let Some(config) = self.r2e_config() {
            let errors = S::validate_config(config);
            if !errors.is_empty() {
                return Err(r2e_core::config::ConfigValidationError { errors });
            }
        }

        let registry = self
            .get_plugin_data::<McpServiceRegistry>()
            .expect(
                "McpServiceRegistry not found. Did you install `.plugin(McpServer::new())` before build_state()?",
            )
            .clone();

        // The builder's one core for `S` (per-type core store).
        let core = self.endpoint_core_or_insert::<S>(S::construct);
        registry.add_service(
            S::service_name(),
            S::routes(self.state(), core, self.bean_context()),
        );

        tracing::debug!(service = S::service_name(), "Registered MCP service");

        Ok(self)
    }
}

/// Re-exports for generated code.
#[doc(hidden)]
pub mod __macro_support {
    pub use crate::auth::tools::{check_access, ToolRequirements};
    pub use crate::elicitation::McpClient;
    pub use crate::error::{McpError, McpErrorProbe, ViaHttpResponse, ViaIntoMcpError};
    pub use crate::guard::member_guard_context;
    pub use crate::identity::{
        deposit_request_data, request_data, CallerProbe, CallerViaIdentity, CallerViaNone,
        CallerViaRoles, RequestScope,
    };
    pub use crate::params::private::Sealed as ObjectParamsSeal;
    pub use crate::params::{
        empty_object_schema, method_params, prompt_arguments_from_schema, schema_object_for,
        Params, ToolParams,
    };
    pub use crate::progress::Progress;
    pub use rmcp::model::CacheScope;
    pub use crate::result::{
        resource_cache_defaults, IntoPromptResult, IntoResourceResult, IntoToolResult,
    };
    pub use crate::route::{
        Completion, CompletionFuture, CompletionProvider, Completions, IntoCompletion,
        IntoMethodResult, McpGroup, McpRoutes, MethodCall, MethodFuture, MethodRoute, PromptCall,
        PromptFuture, PromptRoute, ResourceCall, ResourceFuture, ResourceRoute, SchemaObject,
        ToolAnnotations, ToolCall, ToolFuture, ToolRoute,
    };
    pub use crate::service::McpService;
    pub use crate::session::McpSession;
    pub use r2e_core::NoIdentity;
    pub use rmcp::model::{
        CallToolResult, GetPromptResult, MetaObject, ReadResourceResult, ResourceContents,
    };
    pub use serde_json::json;
    pub use serde_json::Value as MethodValue;

    /// The owned request parts an `#[inject(identity)]` extractor runs
    /// against: a copy of the transport request's parts (headers, URI,
    /// extensions — the `mcp.auth` deposits are `Arc`s, so a refcount bump),
    /// or empty parts for a hand-built call that carries none.
    pub fn call_parts(parts: Option<&r2e_core::http::Parts>) -> r2e_core::http::Parts {
        match parts {
            Some(parts) => parts.clone(),
            None => {
                r2e_core::http::Request::new(r2e_core::http::Body::empty())
                    .into_parts()
                    .0
            }
        }
    }

    /// `meta!` support: the `json!({ … })` literal is an object by
    /// construction.
    pub fn meta_from_value(value: serde_json::Value) -> MetaObject {
        match value {
            serde_json::Value::Object(map) => MetaObject::from(map),
            _ => unreachable!("meta! only accepts a braced object literal"),
        }
    }
}

pub mod prelude {
    //! Re-exports of the most commonly used MCP types.
    pub use crate::auth::{
        McpAuthConfig, McpAuthorizer, McpBasicAuthConfig, McpPrincipal, McpTokenValidator,
    };
    pub use crate::dynamic::{DynamicPrompt, DynamicResource, DynamicTool};
    pub use crate::elicitation::{ElicitError, Elicited, McpClient};
    pub use crate::error::McpError;
    pub use crate::global::McpRegistry;
    pub use crate::params::{ObjectParams, Params};
    pub use crate::plugin::McpServer;
    pub use crate::progress::Progress;
    pub use crate::resource_updates::McpResourceUpdates;
    pub use crate::result::{ResourceRead, WithMeta};
    pub use crate::route::{
        Completion, CompletionRef, Completions, MethodCall, PromptCall, ResourceCall, ToolCall,
    };
    pub use crate::service::McpService;
    pub use crate::session::{
        McpMemberError, McpSession, McpSessionInit, McpSessions, SessionId, SessionInit,
        McpMember, McpView, McpViewFilter,
        SessionToolset,
    };
    pub use crate::{meta, AppBuilderMcpExt, MetaObject};
    #[cfg(feature = "loopback")]
    pub use crate::loopback::{LoopbackError, LoopbackIdentity, LoopbackSession, McpLoopback};
}
