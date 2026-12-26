use proc_macro2::TokenStream;
use quote::{format_ident, quote, quote_spanned};
use syn::spanned::Spanned;

use super::plan::{EndpointPlan, Projection};
use super::{
    data_marker, identity_marker_for, is_wrapper_type, qualified_controller_name,
    request_data_ident_for,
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

    /// Pre-auth guards: controller-level (`"*"` context) first, then the
    /// method's own. They run before ANY extraction — no identity, no body.
    pub(super) fn pre_auth_guards(&self) -> TokenStream {
        let krate = &self.krate;
        let controller_name_q = &self.controller_name_q;
        let fn_name_str = &self.fn_name_str;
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
            let project = self.project(quote! { __rej });
            quote! {
                {
                    let __pre_ctx = #ctx;
                    if let Err(__rej) = #krate::PreAuthGuard::check(&#recv.#field, &__pre_ctx).await {
                        #project
                    }
                }
            }
        };
        let ctrl: Vec<TokenStream> = self
            .plan
            .ctrl_pre_fields()
            .iter()
            .map(|f| check(quote! { __ctrl_deco }, f, ctx(quote! { "*" })))
            .collect();
        let method: Vec<TokenStream> = self
            .plan
            .pre_fields()
            .iter()
            .map(|f| check(quote! { __pre_deco }, f, ctx(quote! { #fn_name_str })))
            .collect();
        quote! { #(#ctrl)* #(#method)* }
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

    /// Extract one `FromRequestParts` value from `__parts` into `binding`,
    /// converting a foreign rejection through the `ToRejection` probe (typed
    /// `Into<Rejection>` when available, opaque `Response` otherwise).
    fn extract_parts(&self, binding: &syn::Ident, ty: &syn::Type) -> TokenStream {
        let krate = &self.krate;
        let project = self.project(quote! { __rej });
        quote_spanned! { ty.span() =>
            let #binding = match <#ty as #krate::http::extract::FromRequestParts<__R2eS>>
                ::from_request_parts(&mut __parts, &__state).await
            {
                Ok(__v) => __v,
                #[allow(unreachable_code)]
                Err(__e) => {
                    #[allow(unused_imports)]
                    use #krate::web::extract::ToRejectionTyped as _;
                    #[allow(unused_imports)]
                    use #krate::web::extract::ToRejectionOpaque as _;
                    let __rej = (&#krate::web::extract::ToRejection::<
                        <#ty as #krate::http::extract::FromRequestParts<__R2eS>>::Rejection,
                    >::new()).convert(__e);
                    #project
                }
            };
        }
    }

    /// Extract the trailing parameter through `FromRequest` — the one
    /// extractor allowed to consume the body. Consumes `__parts` + `__body`.
    fn extract_body(&self, binding: &syn::Ident, ty: &syn::Type) -> TokenStream {
        let krate = &self.krate;
        let project = self.project(quote! { __rej });
        quote_spanned! { ty.span() =>
            let #binding = match <#ty as #krate::http::extract::FromRequest<__R2eS, _>>
                ::from_request(
                    #krate::http::extract::Request::from_parts(__parts, __body),
                    &__state,
                ).await
            {
                Ok(__v) => __v,
                #[allow(unreachable_code)]
                Err(__e) => {
                    #[allow(unused_imports)]
                    use #krate::web::extract::ToRejectionTyped as _;
                    #[allow(unused_imports)]
                    use #krate::web::extract::ToRejectionOpaque as _;
                    let __rej = (&#krate::web::extract::ToRejection::<
                        <#ty as #krate::http::extract::FromRequest<__R2eS, _>>::Rejection,
                    >::new()).convert(__e);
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

    /// Automatic garde validation of the given params (autoref
    /// specialization: types without `garde::Validate` compile to a no-op).
    pub(super) fn validation(&self, params: &[(usize, &syn::PatType)]) -> TokenStream {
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
                let project = self.project(quote! { __rej });
                quote! {
                    {
                        #[allow(unused_imports)]
                        use #krate::web::validation::__DoValidate as _;
                        #[allow(unused_imports)]
                        use #krate::web::validation::__SkipValidate as _;
                        if let Err(__rej) = (&#krate::web::validation::__AutoValidator(#target)).__maybe_validate() {
                            #project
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
