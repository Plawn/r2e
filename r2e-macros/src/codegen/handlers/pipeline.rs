use proc_macro2::TokenStream;
use quote::{format_ident, quote, quote_spanned};
use syn::spanned::Spanned;

use super::plan::{EndpointPlan, Projection};
use super::{
    data_marker, guards_ident_for, identity_marker_for, is_wrapper_type, pre_auth_ident_for,
    qualified_controller_name, receiver_ty_for, request_data_ident_for,
};
use crate::codegen::identity_path;
use crate::model::types::*;
use crate::parsing::routes_parsing::RoutesImplDef;
use crate::util::crate_path::r2e_core_path;

// ── Request pipeline (shared by route / SSE / WS entry functions) ────────

/// Parameters shared by the pipeline emitters.
pub(super) struct Pipeline<'a> {
    krate: TokenStream,
    def: &'a RoutesImplDef,
    fn_ident: &'a syn::Ident,
    fn_name_str: String,
    /// Module-qualified controller name expression for guard contexts.
    controller_name_q: TokenStream,
    meta_mod: syn::Ident,
    plan: &'a EndpointPlan,
    identity_param: Option<&'a IdentityParam>,
    projection: Projection,
    /// Expression of type `&S` naming the state (`&__state` at top level).
    state: TokenStream,
}

impl<'a> Pipeline<'a> {
    pub(super) fn new(
        def: &'a RoutesImplDef,
        fn_ident: &'a syn::Ident,
        plan: &'a EndpointPlan,
        identity_param: Option<&'a IdentityParam>,
        projection: Projection,
    ) -> Self {
        let controller_name = &def.controller_name;
        Self {
            krate: r2e_core_path(),
            def,
            fn_ident,
            fn_name_str: fn_ident.to_string(),
            controller_name_q: qualified_controller_name(controller_name),
            meta_mod: format_ident!("__r2e_meta_{}", controller_name),
            plan,
            identity_param,
            projection,
            state: quote! { &__state },
        }
    }

    pub(super) fn project(&self, rejection: TokenStream) -> TokenStream {
        self.projection
            .return_stmt(&self.krate, rejection, &self.state)
    }

    /// Split the request, snapshot the peer address.
    pub(super) fn open(&self) -> TokenStream {
        let krate = &self.krate;
        quote! {
            let (mut __parts, __body) = __req.into_parts();
            let __peer_addr = __parts
                .extensions
                .get::<#krate::http::ConnectInfo<::std::net::SocketAddr>>()
                .map(|__info| __info.0);
        }
    }

    /// Pre-auth guards split out into a non-state-generic helper function
    /// (`__r2e_pre_<Ctrl>_<fn>`) so guard futures are not monomorphized over
    /// the HList state `__R2eS` (CT-1).
    ///
    /// Returns `(helper_item, call_stmt)`. Both are empty when the endpoint
    /// has no pre-auth guards.
    pub(super) fn pre_auth_split(&self) -> (TokenStream, TokenStream) {
        let ctrl_fields = self.plan.ctrl_pre_fields();
        let method_fields = self.plan.pre_fields();
        if ctrl_fields.is_empty() && method_fields.is_empty() {
            return (quote! {}, quote! {});
        }
        let krate = &self.krate;
        let controller_name = &self.def.controller_name;
        let controller_name_q = &self.controller_name_q;
        let fn_name_str = &self.fn_name_str;
        let helper_ident = pre_auth_ident_for(controller_name, self.fn_ident);

        let mut helper_params = Vec::new();
        let mut call_args = Vec::new();
        if !ctrl_fields.is_empty() {
            let cs = self
                .plan
                .ctrl_set
                .as_ref()
                .expect("ctrl_pre_fields implies ctrl_set");
            let ty = &cs.struct_ident;
            helper_params.push(quote! { __ctrl_deco: &#ty });
            call_args.push(quote! { __ctrl_deco });
        }
        if !method_fields.is_empty() {
            let ps = self
                .plan
                .predeco_set
                .as_ref()
                .expect("pre_fields implies predeco_set");
            let ty = ps.ty();
            helper_params.push(quote! { __pre_deco: &#ty });
            call_args.push(quote! { __pre_deco });
        }

        let ctx = |method_name: TokenStream| {
            quote! {
                #krate::PreAuthGuardContext {
                    method_name: #method_name,
                    controller_name: #controller_name_q,
                    headers: &__parts.headers,
                    uri: &__parts.uri,
                    peer_addr: __peer_addr,
                    path_params: #krate::PathParams::EMPTY,
                }
            }
        };
        let check = |recv: TokenStream, field: &syn::Ident, ctx: TokenStream| {
            quote! {
                {
                    let __pre_ctx = #ctx;
                    if let ::core::result::Result::Err(__rej) =
                        #krate::PreAuthGuard::check(&#recv.#field, &__pre_ctx).await
                    {
                        return ::core::result::Result::Err(__rej);
                    }
                }
            }
        };
        let ctrl: Vec<TokenStream> = ctrl_fields
            .iter()
            .map(|f| check(quote! { __ctrl_deco }, f, ctx(quote! { "*" })))
            .collect();
        let method: Vec<TokenStream> = method_fields
            .iter()
            .map(|f| check(quote! { __pre_deco }, f, ctx(quote! { #fn_name_str })))
            .collect();

        let helper = quote! {
            #[allow(non_snake_case, unused_variables)]
            async fn #helper_ident(
                __parts: &#krate::http::header::Parts,
                __peer_addr: ::core::option::Option<::std::net::SocketAddr>,
                #(#helper_params,)*
            ) -> ::core::result::Result<(), #krate::Rejection> {
                #(#ctrl)*
                #(#method)*
                ::core::result::Result::Ok(())
            }
        };
        let project = self.project(quote! { __rej });
        let call = quote! {
            if let ::core::result::Result::Err(__rej) =
                #helper_ident(&__parts, __peer_addr, #(#call_args,)*).await
            {
                #project
            }
        };
        (helper, call)
    }

    /// Post-auth guards (plus stateless `RawPathParams` extraction) split out
    /// into a non-state-generic helper function (`__r2e_guards_<Ctrl>_<fn>`)
    /// so guard futures are not monomorphized over `__R2eS` (CT-1).
    ///
    /// Used on endpoints without `#[managed]` parameters (HTTP, SSE, WS).
    /// Returns `(helper_item, call_stmt)`.
    pub(super) fn guards_split(&self) -> (TokenStream, TokenStream) {
        if !self.plan.has_guards() {
            return (quote! {}, quote! {});
        }
        let krate = &self.krate;
        let controller_name = &self.def.controller_name;
        let controller_name_q = &self.controller_name_q;
        let fn_name_str = &self.fn_name_str;
        let helper_ident = guards_ident_for(controller_name, self.fn_ident);
        let receiver_ty = receiver_ty_for(self.plan.anonymous, controller_name);

        let mut helper_params = Vec::new();
        let mut call_args = Vec::new();

        // Param-level identity (when present) is passed as `Option<&Inner>` so
        // the helper needs no knowledge of `__R2eS` or `__R2eMp`.
        let identity_expr = if let Some(id) = self.identity_param {
            let inner_ty = &id.ty;
            let arg = format_ident!("__arg_{}", id.index);
            helper_params.push(quote! { __guard_id: ::core::option::Option<&#inner_ty> });
            if id.is_optional {
                call_args.push(quote! { #arg.as_ref() });
            } else {
                call_args.push(quote! { ::core::option::Option::Some(&#arg) });
            }
            quote! { __guard_id }
        } else if self.plan.anonymous {
            let meta_mod = &self.meta_mod;
            quote! { ::core::option::Option::<&#meta_mod::IdentityType>::None }
        } else {
            let meta_mod = &self.meta_mod;
            quote! { #meta_mod::guard_identity(__ctrl) }
        };

        let ctrl_fields = self.plan.ctrl_guard_fields();
        let method_fields = self.plan.method_guard_fields();
        if !ctrl_fields.is_empty() {
            let cs = self
                .plan
                .ctrl_set
                .as_ref()
                .expect("ctrl_guard_fields implies ctrl_set");
            let ty = &cs.struct_ident;
            helper_params.push(quote! { __ctrl_deco: &#ty });
            call_args.push(quote! { __ctrl_deco });
        }
        if !method_fields.is_empty() {
            let ds = self
                .plan
                .deco_set
                .as_ref()
                .expect("method_guard_fields implies deco_set");
            let ty = ds.ty();
            helper_params.push(quote! { __deco: &#ty });
            call_args.push(quote! { __deco });
        }

        let ctx = |method_name: TokenStream| {
            quote! {
                {
                    let mut __ctx = #krate::GuardContext::from_parts(
                        __parts,
                        #method_name,
                        #controller_name_q,
                        #identity_expr,
                        __path_params,
                    );
                    __ctx.peer_addr = __peer_addr;
                    __ctx
                }
            }
        };
        let check = |recv: TokenStream, field: &syn::Ident, ctx: TokenStream| {
            quote! {
                {
                    let __guard_ctx = #ctx;
                    if let ::core::result::Result::Err(__rej) =
                        #krate::Guard::check(&#recv.#field, &__guard_ctx).await
                    {
                        return ::core::result::Result::Err(__rej);
                    }
                }
            }
        };
        let ctrl: Vec<TokenStream> = ctrl_fields
            .iter()
            .map(|f| check(quote! { __ctrl_deco }, f, ctx(quote! { "*" })))
            .collect();
        let method: Vec<TokenStream> = method_fields
            .iter()
            .map(|f| check(quote! { __deco }, f, ctx(quote! { #fn_name_str })))
            .collect();

        let helper = quote! {
            #[allow(non_snake_case, unused_variables)]
            #[allow(clippy::too_many_arguments)]
            async fn #helper_ident(
                __ctrl: &#receiver_ty,
                __parts: &mut #krate::http::header::Parts,
                __peer_addr: ::core::option::Option<::std::net::SocketAddr>,
                #(#helper_params,)*
            ) -> ::core::result::Result<(), #krate::Rejection> {
                let __raw_path_params = match #krate::web::extract::extract_parts_unit::<
                    #krate::http::extract::RawPathParams,
                >(__parts)
                .await
                {
                    ::core::result::Result::Ok(__v) => __v,
                    #[allow(unreachable_code)]
                    ::core::result::Result::Err(__e) => {
                        #[allow(unused_imports)]
                        use #krate::web::extract::{ToRejectionOpaque as _, ToRejectionTyped as _};
                        return ::core::result::Result::Err(
                            (&#krate::web::extract::ToRejection::for_err(&__e)).convert(__e),
                        );
                    }
                };
                let __path_params = #krate::PathParams::from_raw(&__raw_path_params);
                #(#ctrl)*
                #(#method)*
                ::core::result::Result::Ok(())
            }
        };
        let project = self.project(quote! { __rej });
        let call = quote! {
            if let ::core::result::Result::Err(__rej) =
                #helper_ident(__ctrl, &mut __parts, __peer_addr, #(#call_args,)*).await
            {
                #project
            }
        };
        (helper, call)
    }

    /// Bind the receiver: extract the request-scoped data and build the
    /// façade (`__facade`, with `__ctrl: &Façade`), or borrow the core for
    /// `#[anonymous]` endpoints (`__ctrl: &Core`).
    pub(super) fn bind_receiver(&self) -> TokenStream {
        let controller_name = &self.def.controller_name;
        if self.plan.anonymous {
            return identity_path::bind_core(controller_name, quote! { __core });
        }
        let data_name = request_data_ident_for(controller_name);
        let md = data_marker();
        let names = identity_path::FacadeNames {
            meta_mod: &self.meta_mod,
            data_name: &data_name,
            data_marker: &md,
        };
        identity_path::bind_facade(
            &names,
            quote! { __core },
            identity_path::Arrival::ExtractHere {
                krate: &self.krate,
                state: quote! { &__state },
                on_reject: self.project(quote! { __rej }),
            },
        )
    }

    /// Bind the param-level `#[inject(identity)]` as `__arg_<i>` with the
    /// declared type.
    ///
    /// When the controller also declares a struct-level identity of the same
    /// type, the value `bind_receiver` already extracted is cloned instead of
    /// running the extractor a second time (task #1500): the `IdentityReuse`
    /// probe answers `Some(..)` only when the two types are the same and the
    /// type is `Clone`. Every other case — no struct-level identity, another
    /// type, a non-`Clone` identity, an `#[anonymous]` route (no façade) —
    /// extracts here (bean-backed, witness in the marker generic).
    pub(super) fn identity_param(&self, params: &[(usize, &syn::PatType)]) -> TokenStream {
        let Some(id) = self.identity_param else {
            return quote! {};
        };
        let krate = &self.krate;
        let arg = format_ident!("__arg_{}", id.index);
        let ty = &params
            .iter()
            .find(|(i, _)| *i == id.index)
            .expect("identity parameter index out of range")
            .1
            .ty;
        let marker = identity_marker_for(self.fn_ident);
        let project = self.project(quote! { ::core::convert::Into::into(__e) });
        let extract = quote_spanned! { ty.span() =>
            match <#ty as #krate::web::extract::FromRequestPartsVia<__R2eS, #marker>>
                ::from_request_parts_via(&mut __parts, &__state).await
            {
                Ok(__v) => __v,
                #[allow(unreachable_code)]
                Err(__e) => #project
            }
        };
        if self.plan.anonymous {
            return quote_spanned! { ty.span() => let #arg = #extract; };
        }
        let meta_mod = &self.meta_mod;
        let inner = &id.ty;
        // `Some(None)` is an absent *optional* struct-level identity: an
        // optional parameter is absent too, a required one extracts to get
        // its own rejection.
        let reused_arms = if id.is_optional {
            quote! { ::core::option::Option::Some(__v) => __v, }
        } else {
            quote! {
                ::core::option::Option::Some(::core::option::Option::Some(__v)) => __v,
            }
        };
        quote_spanned! { ty.span() =>
            // Bound first so the façade borrow ends before the fallback awaits.
            let __reused = {
                #[allow(unused_imports)]
                use #krate::web::extract::{IdentityReuseOpaque as _, IdentityReuseTyped as _};
                (&#krate::web::extract::IdentityReuse::<_, #inner>::new(
                    #meta_mod::guard_identity(&__facade),
                ))
                    .reuse()
            };
            let #arg: #ty = match __reused {
                #reused_arms
                _ => #extract,
            };
        }
    }

    /// Extract one `FromRequestParts` value from `__parts` into `binding`.
    ///
    /// Routes stateless extractors (`T: FromRequestParts<()>`) through
    /// `extract_parts_unit::<T>` via `ExtractPartsProbe` so serde / path /
    /// query parsing is monomorphized once on `()`, never over the HList
    /// state `__R2eS` (CT-1), while falling back to `FromRequestParts<__R2eS>`
    /// for state-dependent extractors (`BeanExtract`, `State`, `S: BeanLookup`).
    fn extract_parts(&self, binding: &syn::Ident, ty: &syn::Type) -> TokenStream {
        let krate = &self.krate;
        let project = self.project(quote! { __rej });
        quote_spanned! { ty.span() =>
            let #binding: #ty = match {
                #[allow(unused_imports)]
                use #krate::web::extract::{
                    ExtractPartsStateless as _, ExtractPartsWithState as _,
                };
                (&#krate::web::extract::ExtractPartsProbe::<#ty>::new())
                    .extract(&mut __parts, &__state)
                    .await
            } {
                Ok(__v) => __v,
                #[allow(unreachable_code)]
                Err(__e) => {
                    #[allow(unused_imports)]
                    use #krate::web::extract::ToRejectionTyped as _;
                    #[allow(unused_imports)]
                    use #krate::web::extract::ToRejectionOpaque as _;
                    let __rej = (&#krate::web::extract::ToRejection::for_err(&__e)).convert(__e);
                    #project
                }
            };
        }
    }

    /// Extract the trailing parameter through `FromRequest` — the one
    /// extractor allowed to consume the body. Consumes `__parts` + `__body`.
    ///
    /// Uses the 3-tier `ExtractBodyProbe` so stateless body extractors
    /// (`Json<T>`, `Form<T>`, `TypedMultipart<T>`, …) and stateless parts
    /// extractors (`Path<T>`, `Query<T>`, …) monomorphize once on `()`, never
    /// over `__R2eS` (CT-1), falling back to `FromRequest<__R2eS, _>` for
    /// state-dependent extractors.
    fn extract_body(&self, binding: &syn::Ident, ty: &syn::Type) -> TokenStream {
        let krate = &self.krate;
        let project = self.project(quote! { __rej });
        quote_spanned! { ty.span() =>
            let #binding: #ty = match {
                #[allow(unused_imports)]
                use #krate::web::extract::{
                    ExtractBodyPartsStateless as _, ExtractBodyStateless as _,
                    ExtractBodyWithState as _,
                };
                (&&#krate::web::extract::ExtractBodyProbe::<#ty>::new())
                    .extract(
                        #krate::http::extract::Request::from_parts(__parts, __body),
                        &__state,
                    )
                    .await
            } {
                Ok(__v) => __v,
                #[allow(unreachable_code)]
                Err(__e) => {
                    #[allow(unused_imports)]
                    use #krate::web::extract::ToRejectionTyped as _;
                    #[allow(unused_imports)]
                    use #krate::web::extract::ToRejectionOpaque as _;
                    let __rej = (&#krate::web::extract::ToRejection::for_err(&__e)).convert(__e);
                    #project
                }
            };
        }
    }

    /// The identity expression of a guard context.
    fn guard_identity_expr(&self) -> TokenStream {
        let arg;
        let source = if let Some(id) = self.identity_param {
            // Case A: param-level identity, already extracted.
            arg = format_ident!("__arg_{}", id.index);
            identity_path::GuardIdentity::Param {
                binding: &arg,
                optional: id.is_optional,
            }
        } else if self.plan.anonymous {
            // Case C: #[anonymous] — guards still run (e.g. rate limiting).
            identity_path::GuardIdentity::Anonymous
        } else {
            // Case B: struct-level identity or no identity, read off the façade.
            identity_path::GuardIdentity::Facade
        };
        identity_path::guard_identity(&self.meta_mod, source)
    }

    /// Request-head bindings (`__method`, `__uri`, `__headers`, `__extensions`:
    /// all `&`-references) plus `__path_params`.
    ///
    /// `owned` clones the four values out of `__parts` so the head can outlive
    /// later `&mut __parts` extractions (a `RequestHead` kept for `#[managed]`
    /// acquisition after the body was read); otherwise they borrow `__parts`
    /// directly — the borrows end with the last guard check.
    pub(super) fn head_bindings(&self, owned: bool) -> TokenStream {
        let krate = &self.krate;
        let raw = format_ident!("__raw_path_params");
        let raw_ty: syn::Type = syn::parse_quote! { #krate::http::extract::RawPathParams };
        let raw_extract = self.extract_parts(&raw, &raw_ty);
        let values = if owned {
            quote! {
                let __method_owned = __parts.method.clone();
                let __uri_owned = __parts.uri.clone();
                let __headers_owned = __parts.headers.clone();
                let __extensions_owned = __parts.extensions.clone();
                let __method = &__method_owned;
                let __uri = &__uri_owned;
                let __headers = &__headers_owned;
                let __extensions = &__extensions_owned;
            }
        } else {
            quote! {
                let __method = &__parts.method;
                let __uri = &__parts.uri;
                let __headers = &__parts.headers;
                let __extensions = &__parts.extensions;
            }
        };
        quote! {
            #raw_extract
            let __path_params = #krate::PathParams::from_raw(&__raw_path_params);
            #values
        }
    }

    /// The `RequestHead` handed to `#[managed]` acquisition. Requires
    /// [`Self::head_bindings`] in scope.
    pub(super) fn request_head(&self) -> TokenStream {
        let krate = &self.krate;
        quote! {
            let __r2e_head = #krate::RequestHead {
                method: __method,
                uri: __uri,
                headers: __headers,
                extensions: __extensions,
                path_params: __path_params,
                peer_addr: __peer_addr,
            };
        }
    }

    /// Post-auth guards: controller-level (`"*"` context, one stateful-guard
    /// bucket per controller) first, then the method's own. Requires
    /// `__parts` (not yet consumed by the body) and [`Self::head_bindings`]
    /// (`__path_params`) in scope.
    pub(super) fn guards(&self) -> TokenStream {
        let krate = &self.krate;
        let controller_name_q = &self.controller_name_q;
        let fn_name_str = &self.fn_name_str;
        let identity = self.guard_identity_expr();
        // `peer_addr` is the snapshot taken when the request was split
        // (`open`), not re-read from the post-extraction head: an extractor
        // that removes or replaces `ConnectInfo` must not change what the
        // guards see (pre-auth guards read the same snapshot).
        let ctx = |method_name: TokenStream| {
            quote! {
                {
                    let mut __ctx = #krate::GuardContext::from_parts(
                        &__parts,
                        #method_name,
                        #controller_name_q,
                        #identity,
                        __path_params,
                    );
                    __ctx.peer_addr = __peer_addr;
                    __ctx
                }
            }
        };
        let check = |recv: TokenStream, field: &syn::Ident, ctx: TokenStream| {
            let project = self.project(quote! { __rej });
            quote! {
                {
                    let __guard_ctx = #ctx;
                    if let Err(__rej) = #krate::Guard::check(&#recv.#field, &__guard_ctx).await {
                        #project
                    }
                }
            }
        };
        let ctrl: Vec<TokenStream> = self
            .plan
            .ctrl_guard_fields()
            .iter()
            .map(|f| check(quote! { __ctrl_deco }, f, ctx(quote! { "*" })))
            .collect();
        let method: Vec<TokenStream> = self
            .plan
            .method_guard_fields()
            .iter()
            .map(|f| check(quote! { __deco }, f, ctx(quote! { #fn_name_str })))
            .collect();
        quote! { #(#ctrl)* #(#method)* }
    }

    /// Extract the handler's own parameters (`__arg_<i>`), in declaration
    /// order: every one through `FromRequestParts`, except the last, which
    /// goes through `FromRequest` when `last_consumes_body` (consuming
    /// `__parts` + `__body`). When it does not, the body is left untouched.
    pub(super) fn params(&self, params: &[(usize, &syn::PatType)], last_consumes_body: bool) -> TokenStream {
        let mut out = Vec::new();
        let n = params.len();
        for (pos, (i, pt)) in params.iter().enumerate() {
            let arg = format_ident!("__arg_{}", i);
            if last_consumes_body && pos + 1 == n {
                out.push(self.extract_body(&arg, &pt.ty));
            } else {
                out.push(self.extract_parts(&arg, &pt.ty));
            }
        }
        quote! { #(#out)* }
    }

    /// Automatic garde validation of the given params, returning
    /// `Err(__rej)` (used inside non-state-generic `__r2e_exec_*` helpers).
    pub(super) fn validation_or_err(&self, params: &[(usize, &syn::PatType)]) -> TokenStream {
        self.validation_with(params, quote! { return ::core::result::Result::Err(__rej); })
    }

    /// Automatic garde validation of the given params (autoref
    /// specialization: types without `garde::Validate` compile to a no-op).
    pub(super) fn validation(&self, params: &[(usize, &syn::PatType)]) -> TokenStream {
        self.validation_with(params, self.project(quote! { __rej }))
    }

    fn validation_with(
        &self,
        params: &[(usize, &syn::PatType)],
        on_err: TokenStream,
    ) -> TokenStream {
        let krate = &self.krate;
        let calls: Vec<TokenStream> = params
            .iter()
            .map(|(i, pt)| {
                let arg = format_ident!("__arg_{}", i);
                let target = if is_wrapper_type(&pt.ty) {
                    // Json<T>, Query<T>, Path<T>, Form<T> → validate the inner .0
                    quote! { &#arg.0 }
                } else {
                    quote! { &#arg }
                };
                quote! {
                    {
                        #[allow(unused_imports)]
                        use #krate::web::validation::__DoValidate as _;
                        #[allow(unused_imports)]
                        use #krate::web::validation::__SkipValidate as _;
                        if let Err(__rej) = (&#krate::web::validation::__AutoValidator(#target)).__maybe_validate() {
                            #on_err
                        }
                    }
                }
            })
            .collect();
        quote! { #(#calls)* }
    }

    /// `#[managed]` acquisition. `state` names the `&S` to acquire against —
    /// `&__state` at top level, the `Copy` `__state_ref` inside interceptor
    /// closures. Requires `__r2e_head` in scope.
    pub(super) fn managed_acquire(&self, managed: &[ManagedParam], state: &TokenStream) -> TokenStream {
        let krate = &self.krate;
        let controller_name_str = self.def.controller_name.to_string();
        let fn_name_str = &self.fn_name_str;
        let stmts: Vec<TokenStream> = managed
            .iter()
            .map(|mp| {
                let arg = format_ident!("__arg_{}", mp.index);
                let ty = &mp.ty;
                let project = self.projection.return_stmt(
                    krate,
                    quote! { ::core::convert::Into::into(__e) },
                    state,
                );
                // `quote_spanned!` so a trait-bound error (`T: ManagedResource<S>`
                // not satisfied) points at the user's own `&mut T` parameter.
                quote_spanned! { ty.span() =>
                    let mut #arg = match #krate::ManagedGuard::<#ty, __R2eS>::acquire(
                        #krate::ManagedContext::new(#state, #controller_name_str, #fn_name_str)
                            .with_request(__r2e_head)
                    ).await {
                        Ok(__r) => __r,
                        Err(__e) => #project
                    };
                }
            })
            .collect();
        quote! { #(#stmts)* }
    }

    /// Run the handler call, convert to a `Response`, finalize every managed
    /// resource (reverse order) and project a finalisation failure.
    pub(super) fn call_and_finalize(
        &self,
        call: &TokenStream,
        managed: &[ManagedParam],
        state: &TokenStream,
    ) -> TokenStream {
        let krate = &self.krate;
        if managed.is_empty() {
            return quote! { #krate::http::response::IntoResponse::into_response(#call) };
        }
        let controller_name_str = self.def.controller_name.to_string();
        let fn_name_str = &self.fn_name_str;
        let releases: Vec<TokenStream> = managed
            .iter()
            .rev()
            .map(|mp| {
                let arg = format_ident!("__arg_{}", mp.index);
                let ty = &mp.ty;
                quote_spanned! { ty.span() =>
                    if let Err(__e) = #arg.finalize(&__managed_outcome).await {
                        #krate::record_managed_finalize_error(
                            &mut __managed_finalize_error,
                            ::core::convert::Into::into(__e),
                            #controller_name_str,
                            #fn_name_str,
                        );
                    }
                }
            })
            .collect();
        let project = self.projection.return_stmt(krate, quote! { __rej }, state);
        quote! {
            let __result = #call;
            let __response = #krate::http::response::IntoResponse::into_response(__result);
            let __managed_outcome = #krate::ManagedOutcome::from_status(__response.status());
            let mut __managed_finalize_error: ::core::option::Option<#krate::Rejection> =
                ::core::option::Option::None;
            #(#releases)*
            if let ::core::option::Option::Some(__rej) = __managed_finalize_error {
                #project
            }
            __response
        }
    }
}
