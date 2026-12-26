//! Entry-function generation for route / SSE / WS methods.
//!
//! Every endpoint gets ONE generated entry function, registered through a
//! `(state, Request)` closure — R2E's handler shape (`r2e_http::routing::Handler`). The entry function owns the whole request
//! pipeline in a fixed order — pre-auth guards, request-scoped data (identity +
//! `#[inject(request)]`), the param-level identity, guards, the remaining
//! extractors (body last), garde validation, `#[managed]` acquisition, the
//! interceptor chain around the method call, managed finalisation — and every
//! failure of that pipeline is a typed [`Rejection`] projected **once** through
//! the route's error envelope (see `r2e_core::error::projection`).

use proc_macro2::TokenStream;
use quote::{format_ident, quote};

use crate::model::types::*;
use crate::parsing::routes_parsing::RoutesImplDef;
use crate::util::crate_path::r2e_core_path;

mod emit;
mod pipeline;
mod plan;

use emit::{generate_single_handler, generate_sse_handler, generate_ws_handler};
use plan::{plan_endpoint, EndpointPlan};
pub(crate) use plan::extract_route_path_param_names;
#[cfg(feature = "openapi")]
pub(crate) use plan::Projection;
/// Generate all entry functions for a controller.
pub fn generate_handlers(def: &RoutesImplDef) -> TokenStream {
    let route_handlers: Vec<_> = def
        .route_methods
        .iter()
        .map(|rm| generate_single_handler(def, rm))
        .collect();

    let sse_handlers: Vec<_> = def
        .sse_methods
        .iter()
        .map(|sm| generate_sse_handler(def, sm))
        .collect();

    let ws_handlers: Vec<_> = def
        .ws_methods
        .iter()
        .map(|wm| generate_ws_handler(def, wm))
        .collect();

    quote! {
        #(#route_handlers)*
        #(#sse_handlers)*
        #(#ws_handlers)*
    }
}

pub(super) fn invocation_ident_for(controller: &syn::Ident, method: &syn::Ident) -> syn::Ident {
    format_ident!("__r2e_invoke_{}_{}", controller, method)
}

/// Non-state-generic execution body of a route / SSE endpoint (validation,
/// interceptors, user method call, `IntoResponse`). Split out of
/// `__r2e_invoke_*` (CT-1) so adding/reordering beans in the state HList does
/// not re-monomorphize handler bodies.
pub(super) fn exec_ident_for(controller: &syn::Ident, method: &syn::Ident) -> syn::Ident {
    format_ident!("__r2e_exec_{}_{}", controller, method)
}

/// Non-state-generic pre-auth guard runner for an endpoint (CT-1).
pub(super) fn pre_auth_ident_for(controller: &syn::Ident, method: &syn::Ident) -> syn::Ident {
    format_ident!("__r2e_pre_{}_{}", controller, method)
}

/// Non-state-generic post-auth guard runner for an endpoint (CT-1).
pub(super) fn guards_ident_for(controller: &syn::Ident, method: &syn::Ident) -> syn::Ident {
    format_ident!("__r2e_guards_{}_{}", controller, method)
}

/// The post-upgrade session body of a `#[ws]` method (runs on the socket).
pub(super) fn ws_session_ident_for(controller: &syn::Ident, method: &syn::Ident) -> syn::Ident {
    format_ident!("__r2e_session_{}_{}", controller, method)
}

/// The generic state ident shared by all state-generic generated items. Free
/// generated fns declare it themselves; items inside the `Controller` impl use
/// the impl's parameter of the same name.
pub(crate) fn state_generic() -> syn::Ident {
    format_ident!("__R2eS")
}

/// The marker generic carried by the request-data extractor (a tuple of
/// per-field `FromRequestPartsVia` markers, opaque to `#[routes]`).
pub(crate) fn data_marker() -> syn::Ident {
    format_ident!("__R2eMd")
}

/// The extraction marker for a route's param-level `#[inject(identity)]`.
/// Pascal-cased so the generated type parameter doesn't trip
/// `non_camel_case_types` in user crates.
pub(crate) fn identity_marker_for(method: &syn::Ident) -> syn::Ident {
    format_ident!(
        "__R2eMp{}",
        crate::util::type_utils::to_pascal_case(&method.to_string())
    )
}

/// Bounds placed on the generic state by every generated item that touches it:
/// the `Routes<S>` state requirements plus `BeanLookup`, the fixed vocabulary through
/// which guards, interceptors, managed resources and the error projection pull
/// beans from the state.
pub(super) fn state_bounds(krate: &TokenStream) -> TokenStream {
    quote! { Clone + Send + Sync + 'static + #krate::BeanLookup }
}

/// The generated request façade type for a controller. Route/SSE/WS methods are
/// emitted on `impl __R2eRequest_<Name>`; handler invocation runs on a borrow of
/// it. Application/config fields and core helpers are reached through its
/// `Deref<Target = Core>`.
pub(super) fn facade_ident_for(controller: &syn::Ident) -> syn::Ident {
    format_ident!("__R2eRequest_{}", controller)
}

/// The receiver type a route method is invoked on: the controller **core** for
/// `#[anonymous]` routes (no request-scoped extraction), the request façade
/// otherwise. Single decision point for all route kinds.
pub(super) fn receiver_ty_for(anonymous: bool, controller: &syn::Ident) -> TokenStream {
    if anonymous {
        quote! { #controller }
    } else {
        let facade = facade_ident_for(controller);
        quote! { #facade }
    }
}

/// The generated request-data extractor type for a controller. Carries the
/// request-scoped values (identity + `#[inject(request)]`) and is bound into the
/// façade alongside the captured core `Arc`.
pub(super) fn request_data_ident_for(controller: &syn::Ident) -> syn::Ident {
    format_ident!("__R2eRequestData_{}", controller)
}

/// The controller name as seen by guards: **module-qualified**, e.g.
/// `my_app::admin::UsersController`.
///
/// `GuardContext::controller_name` / `PreAuthGuardContext::controller_name` feed
/// identity-scoped guard state — rate-limit bucket keys above all — so the bare
/// type identifier is not enough: `public::UsersController::list` and
/// `admin::UsersController::list` would collide and share one budget. Prefixing
/// with `module_path!()` (expanded in the controller's own crate and module)
/// makes the name route-unique at zero macro cost — the whole thing is a
/// compile-time `&'static str` literal.
pub(crate) fn qualified_controller_name(controller: &syn::Ident) -> TokenStream {
    let bare = controller.to_string();
    quote! { ::core::concat!(::core::module_path!(), "::", #bare) }
}

/// Walk a method signature once and collect its typed params with indices,
/// dropping the `&self` receiver. Shared by HTTP / SSE / WS handler codegen.
pub(super) fn extract_sig_params(sig: &syn::Signature) -> Vec<(usize, &syn::PatType)> {
    sig.inputs
        .iter()
        .filter_map(|arg| match arg {
            syn::FnArg::Typed(pat_type) => Some(pat_type),
            syn::FnArg::Receiver(_) => None,
        })
        .enumerate()
        .collect()
}

/// The parameters an endpoint's entry fn extracts from the request, and
/// whether the last of them consumes the body.
///
/// The single source of truth shared by the three entry-fn generators
/// (route, `#[sse]`, `#[ws]`) and by the `RouteInfo` metadata generators in
/// `controller_impl.rs`, so the documented rejection kinds are computed over
/// exactly the parameters the runtime extracts and validates.
pub(super) struct RequestParams<'a> {
    /// `(typed-param index, param)`, in declaration order.
    pub params: Vec<(usize, &'a syn::PatType)>,
    /// The last param goes through `FromRequest` (consumes the body).
    pub last_consumes_body: bool,
}

impl<'a> RequestParams<'a> {
    fn new(sig: &'a syn::Signature, excluded: &[Option<usize>], last_consumes_body: bool) -> Self {
        let params = extract_sig_params(sig)
            .into_iter()
            .filter(|(i, _)| !excluded.contains(&Some(*i)))
            .collect();
        Self {
            params,
            last_consumes_body,
        }
    }

    /// A verb route: everything but `#[managed]` params and the identity.
    pub(super) fn route(rm: &'a RouteMethod) -> Self {
        let mut excluded: Vec<Option<usize>> =
            rm.managed_params.iter().map(|mp| Some(mp.index)).collect();
        excluded.push(rm.member.identity_param.as_ref().map(|p| p.index));
        Self::new(&rm.member.fn_item.sig, &excluded, true)
    }

    /// An `#[sse]` endpoint: everything but the identity; the last param may
    /// read the body.
    pub(super) fn sse(sm: &'a SseMethod) -> Self {
        Self::new(
            &sm.member.fn_item.sig,
            &[sm.member.identity_param.as_ref().map(|p| p.index)],
            true,
        )
    }

    /// A `#[ws]` endpoint: everything but the socket and the identity; an
    /// upgrade request has no body to read, so every param goes through
    /// `FromRequestParts`.
    pub(super) fn ws(wm: &'a WsMethod) -> Self {
        Self::new(
            &wm.member.fn_item.sig,
            &[
                wm.ws_param.as_ref().map(|p| p.index),
                wm.member.identity_param.as_ref().map(|p| p.index),
            ],
            false,
        )
    }

    /// The params as owned `PatType`s (metadata codegen).
    pub(super) fn owned(&self) -> Vec<syn::PatType> {
        self.params.iter().map(|(_, pt)| (*pt).clone()).collect()
    }
}

/// Check if a type is a known Axum wrapper (Json, Query, Path, Form).
pub(super) fn is_wrapper_type(ty: &syn::Type) -> bool {
    if let syn::Type::Path(type_path) = ty
        && let Some(segment) = type_path.path.segments.last()
    {
        let ident = segment.ident.to_string();
        return matches!(ident.as_str(), "Json" | "Query" | "Path" | "Form");
    }
    false
}


pub(super) fn entry_generics(
    def: &RoutesImplDef,
    fn_ident: &syn::Ident,
    anonymous: bool,
    identity_param: Option<&IdentityParam>,
    sig: &syn::Signature,
    managed: &[ManagedParam],
    krate: &TokenStream,
) -> (TokenStream, TokenStream) {
    let state = state_generic();
    let sb = state_bounds(krate);
    let mut generics: Vec<TokenStream> = vec![quote! { #state }];
    let mut bounds: Vec<TokenStream> = vec![quote! { #state: #sb }];
    if !anonymous {
        let md = data_marker();
        let data_name = request_data_ident_for(&def.controller_name);
        generics.push(quote! { #md });
        bounds.push(quote! { #data_name<#md>: #krate::web::extract::RequestData<#state> });
    }
    if let Some(id) = identity_param {
        let marker = identity_marker_for(fn_ident);
        let ty = &extract_sig_params(sig)
            .into_iter()
            .find(|(i, _)| *i == id.index)
            .expect("identity parameter index out of range")
            .1
            .ty;
        generics.push(quote! { #marker });
        bounds.push(quote! { #ty: #krate::web::extract::FromRequestPartsVia<#state, #marker> });
    }
    for mp in managed {
        let ty = crate::util::type_utils::staticize_lifetimes(&mp.ty);
        bounds.push(quote! { #ty: #krate::ManagedResource<#state> });
    }
    (quote! { <#(#generics),*> }, quote! { where #(#bounds,)* })
}

/// Turbofish naming the entry function's marker generics from inside the
/// `Controller` impl (where the same idents are the impl's parameters).
pub(super) fn entry_turbofish(
    fn_ident: &syn::Ident,
    anonymous: bool,
    has_identity_param: bool,
) -> TokenStream {
    let state = state_generic();
    let mut args: Vec<TokenStream> = vec![quote! { #state }];
    if !anonymous {
        let md = data_marker();
        args.push(quote! { #md });
    }
    if has_identity_param {
        let marker = identity_marker_for(fn_ident);
        args.push(quote! { #marker });
    }
    quote! { ::<#(#args),*> }
}


// ── Registration closures ────────────────────────────────────────────────
//
// Each endpoint registers a `move |state, req| async move { entry(..) }`
// closure. The closure captures the controller core `Arc` and the prebuilt
// decorator sets once at registration; the router clones it per request (one
// `Arc` increment each), and the body moves those clones into the entry
// function.

/// The shared closure shape. `extra_setup` runs at registration time (after
/// the decorator captures), `extra_args` are forwarded after `__core`.
fn registration_closure(
    def: &RoutesImplDef,
    fn_ident: &syn::Ident,
    plan: &EndpointPlan,
    has_identity_param: bool,
    extra_setup: TokenStream,
    extra_args: Vec<TokenStream>,
) -> TokenStream {
    let krate = r2e_core_path();
    let state = state_generic();
    let invocation = invocation_ident_for(&def.controller_name, fn_ident);
    let turbofish = entry_turbofish(fn_ident, plan.anonymous, has_identity_param);
    let capture_setup = plan.capture_setup();
    let capture_args = plan.capture_args();
    quote! {
        {
            let __core_capture = __ctrl.clone();
            #capture_setup
            #extra_setup
            move |__state: #state, __req: #krate::http::extract::Request| {
                async move {
                    #invocation #turbofish(
                        __state,
                        __req,
                        #(#capture_args,)*
                        __core_capture,
                        #(#extra_args,)*
                    ).await
                }
            }
        }
    }
}

/// Generate the closure registering an HTTP route.
pub(super) fn generate_route_closure(def: &RoutesImplDef, rm: &RouteMethod) -> TokenStream {
    let fn_ident = &rm.member.fn_item.sig.ident;
    let plan = plan_endpoint(
        def,
        fn_ident,
        &rm.member.decorators,
        true,
        &rm.path,
        &rm.member.fn_item.sig,
    );
    registration_closure(
        def,
        fn_ident,
        &plan,
        rm.member.identity_param.is_some(),
        quote! {},
        Vec::new(),
    )
}

/// Generate the closure registering an `#[sse]` endpoint. The shutdown token
/// is resolved ONCE here, at registration — not per request. Absent bean (an
/// app with no graph) = `None` = no termination wrapper behaviour.
pub(super) fn generate_sse_closure(def: &RoutesImplDef, sm: &SseMethod) -> TokenStream {
    let krate = r2e_core_path();
    let fn_ident = &sm.member.fn_item.sig.ident;
    let plan = plan_endpoint(
        def,
        fn_ident,
        &sm.member.decorators,
        false,
        &sm.path,
        &sm.member.fn_item.sig,
    );
    registration_closure(
        def,
        fn_ident,
        &plan,
        sm.member.identity_param.is_some(),
        quote! { let __shutdown_capture = #krate::web::sse::shutdown_token_of(__ctx); },
        vec![quote! { __shutdown_capture }],
    )
}

/// Generate the closure registering a `#[ws]` endpoint. The session registry
/// is a framework bean (not part of the state HList): resolved ONCE here from
/// the bean context and cloned into every upgrade.
pub(super) fn generate_ws_closure(def: &RoutesImplDef, wm: &WsMethod) -> TokenStream {
    let krate = r2e_core_path();
    let fn_ident = &wm.member.fn_item.sig.ident;
    let plan = plan_endpoint(
        def,
        fn_ident,
        &wm.member.decorators,
        false,
        &wm.path,
        &wm.member.fn_item.sig,
    );
    registration_closure(
        def,
        fn_ident,
        &plan,
        wm.member.identity_param.is_some(),
        quote! { let __ws_sessions_capture = #krate::builder::WsSessions::from_context(__ctx); },
        vec![quote! { __ws_sessions_capture }],
    )
}
