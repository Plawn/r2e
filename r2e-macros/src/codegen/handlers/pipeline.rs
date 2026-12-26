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

    pub(super) fn project_expr(&self, rejection: TokenStream) -> TokenStream {
        self.projection
            .project_expr(&self.krate, rejection, &self.state)
    }

    /// Single import bringing all `__R2e`-prefixed autoref specialization
    /// traits into scope once per generated function (CT-4).
    pub(super) fn pipeline_traits_import(&self) -> TokenStream {
        let krate = &self.krate;
        quote! {
            #[allow(unused_imports)]
            use #krate::web::extract::__pipeline_traits::*;
        }
    }

    /// Split the request and snapshot the peer address in one helper call.
    pub(super) fn open(&self) -> TokenStream {
        let krate = &self.krate;
        quote! {
            let (mut __parts, __body, __peer_addr) = #krate::web::extract::split_request(__req);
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

        let check = |recv: TokenStream, field: &syn::Ident, method_name: TokenStream| {
            quote! {
                #krate::web::extract::check_pre_guard(
                    &#recv.#field,
                    __parts,
                    __peer_addr,
                    #controller_name_q,
                    #method_name,
                ).await?;
            }
        };
        let ctrl: Vec<TokenStream> = ctrl_fields
            .iter()
            .map(|f| check(quote! { __ctrl_deco }, f, quote! { "*" }))
            .collect();
        let method: Vec<TokenStream> = method_fields
            .iter()
            .map(|f| check(quote! { __pre_deco }, f, quote! { #fn_name_str }))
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
        let call = quote! {
            #helper_ident(&__parts, __peer_addr, #(#call_args,)*).await?;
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

        let check = |recv: TokenStream, field: &syn::Ident, method_name: TokenStream| {
            quote! {
                #krate::web::extract::check_guard(
                    &#recv.#field,
                    __parts,
                    __peer_addr,
                    #controller_name_q,
                    #method_name,
                    #identity_expr,
                    __path_params,
                ).await?;
            }
        };
        let ctrl: Vec<TokenStream> = ctrl_fields
            .iter()
            .map(|f| check(quote! { __ctrl_deco }, f, quote! { "*" }))
            .collect();
        let method: Vec<TokenStream> = method_fields
            .iter()
            .map(|f| check(quote! { __deco }, f, quote! { #fn_name_str }))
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
                let __raw_path_params =
                    #krate::web::extract::extract_raw_path_params(__parts).await?;
                let __path_params = #krate::PathParams::from_raw(&__raw_path_params);
                #(#ctrl)*
                #(#method)*
                ::core::result::Result::Ok(())
            }
        };
        let call = quote! {
            #helper_ident(__ctrl, &mut __parts, __peer_addr, #(#call_args,)*).await?;
        };
        (helper, call)
    }

    /// Bind the receiver: extract the request-scoped data and build the
    /// façade (`__facade`, with `__ctrl: &Façade`), or borrow the core for
    /// `#[anonymous]` endpoints (`__ctrl: &Core`).
    ///
    /// Propagates rejection via `return Err(__rej)` inside the entry function's
    /// `Result<Response, Rejection>` pipeline block (CT-4).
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
                on_reject: quote! { { return ::core::result::Result::Err(__rej); } },
            },
        )
    }

    /// Bind the param-level `#[inject(identity)]` as `__arg_<i>` with the
    /// declared type.
    ///
    /// Requires `pipeline_traits_import()` in scope and runs inside a
    /// `Result<Response, Rejection>` block.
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
        let extract = quote_spanned! { ty.span() =>
            <#ty as #krate::web::extract::FromRequestPartsVia<__R2eS, #marker>>
                ::from_request_parts_via(&mut __parts, &__state)
                .await
                .map_err(::core::convert::Into::into)?
        };
        if self.plan.anonymous {
            return quote_spanned! { ty.span() => let #arg = #extract; };
        }
        let meta_mod = &self.meta_mod;
        let inner = &id.ty;
        let reused_arms = if id.is_optional {
            quote! { ::core::option::Option::Some(__v) => __v, }
        } else {
            quote! {
                ::core::option::Option::Some(::core::option::Option::Some(__v)) => __v,
            }
        };
        quote_spanned! { ty.span() =>
            let __reused = (&#krate::web::extract::IdentityReuse::<_, #inner>::new(
                #meta_mod::guard_identity(&__facade),
            ))
            .reuse();
            let #arg: #ty = match __reused {
                #reused_arms
                _ => #extract,
            };
        }
    }

    /// Extract one `FromRequestParts` value from `__parts` into `binding`.
    ///
    /// Requires `pipeline_traits_import()` in scope and runs inside a
    /// `Result<Response, Rejection>` block (CT-4).
    fn extract_parts(&self, binding: &syn::Ident, ty: &syn::Type) -> TokenStream {
        let krate = &self.krate;
        quote_spanned! { ty.span() =>
            let #binding: #ty = (&#krate::web::extract::ExtractPartsProbe::<#ty>::new())
                .extract(&mut __parts, &__state)
                .await
                .map_err(|__e| {
                    #[allow(unreachable_code)]
                    (&#krate::web::extract::ToRejection::for_err(&__e)).convert(__e)
                })?;
        }
    }

    /// Extract the trailing parameter through `FromRequest` — the one
    /// extractor allowed to consume the body. Consumes `__parts` + `__body`.
    ///
    /// Requires `pipeline_traits_import()` in scope and runs inside a
    /// `Result<Response, Rejection>` block (CT-4).
    fn extract_body(&self, binding: &syn::Ident, ty: &syn::Type) -> TokenStream {
        let krate = &self.krate;
        quote_spanned! { ty.span() =>
            let #binding: #ty = (&&#krate::web::extract::ExtractBodyProbe::<#ty>::new())
                .extract(
                    #krate::http::extract::Request::from_parts(__parts, __body),
                    &__state,
                )
                .await
                .map_err(|__e| {
                    #[allow(unreachable_code)]
                    (&#krate::web::extract::ToRejection::for_err(&__e)).convert(__e)
                })?;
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
            let __raw_path_params =
                #krate::web::extract::extract_raw_path_params(&mut __parts).await?;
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

    /// Post-auth guards for `#[managed]` routes (runs inside the entry
    /// function's `Result<Response, Rejection>` block).
    pub(super) fn guards(&self) -> TokenStream {
        let krate = &self.krate;
        let controller_name_q = &self.controller_name_q;
        let fn_name_str = &self.fn_name_str;
        let identity = self.guard_identity_expr();
        let check = |recv: TokenStream, field: &syn::Ident, method_name: TokenStream| {
            quote! {
                #krate::web::extract::check_guard(
                    &#recv.#field,
                    &__parts,
                    __peer_addr,
                    #controller_name_q,
                    #method_name,
                    #identity,
                    __path_params,
                ).await?;
            }
        };
        let ctrl: Vec<TokenStream> = self
            .plan
            .ctrl_guard_fields()
            .iter()
            .map(|f| check(quote! { __ctrl_deco }, f, quote! { "*" }))
            .collect();
        let method: Vec<TokenStream> = self
            .plan
            .method_guard_fields()
            .iter()
            .map(|f| check(quote! { __deco }, f, quote! { #fn_name_str }))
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
    /// `Err(__rej)` via `?` (requires `pipeline_traits_import()` in scope).
    pub(super) fn validation_or_err(&self, params: &[(usize, &syn::PatType)]) -> TokenStream {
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
                    (&#krate::web::validation::__AutoValidator(#target)).__maybe_validate()?;
                }
            })
            .collect();
        quote! { #(#calls)* }
    }

    /// `#[managed]` acquisition. `state` names the `&S` to acquire against —
    /// `&__state` at top level, the `Copy` `__state_ref` inside interceptor
    /// closures. Requires `__r2e_head` in scope.
    ///
    /// When `propagate_err` is true (no interceptors; running inside the
    /// `Result<Response, Rejection>` pipeline block), failures propagate via
    /// `?` to the single tail projection; when false (inside an interceptor
    /// closure returning `Response`), failures project directly.
    pub(super) fn managed_acquire(
        &self,
        managed: &[ManagedParam],
        state: &TokenStream,
        propagate_err: bool,
    ) -> TokenStream {
        let krate = &self.krate;
        let controller_name_str = self.def.controller_name.to_string();
        let fn_name_str = &self.fn_name_str;
        let stmts: Vec<TokenStream> = managed
            .iter()
            .map(|mp| {
                let arg = format_ident!("__arg_{}", mp.index);
                let ty = &mp.ty;
                // `quote_spanned!` so a trait-bound error (`T: ManagedResource<S>`
                // not satisfied) points at the user's own `&mut T` parameter.
                if propagate_err {
                    quote_spanned! { ty.span() =>
                        let mut #arg = #krate::ManagedGuard::<#ty, __R2eS>::acquire(
                            #krate::ManagedContext::new(#state, #controller_name_str, #fn_name_str)
                                .with_request(__r2e_head)
                        )
                        .await
                        .map_err(::core::convert::Into::into)?;
                    }
                } else {
                    let project = self.projection.return_stmt(
                        krate,
                        quote! { ::core::convert::Into::into(__e) },
                        state,
                    );
                    quote_spanned! { ty.span() =>
                        let mut #arg = match #krate::ManagedGuard::<#ty, __R2eS>::acquire(
                            #krate::ManagedContext::new(#state, #controller_name_str, #fn_name_str)
                                .with_request(__r2e_head)
                        ).await {
                            Ok(__r) => __r,
                            Err(__e) => #project
                        };
                    }
                }
            })
            .collect();
        quote! { #(#stmts)* }
    }

    /// Run the handler call, convert to a `Response`, finalize every managed
    /// resource (reverse order) and project or propagate a finalisation failure.
    pub(super) fn call_and_finalize(
        &self,
        call: &TokenStream,
        managed: &[ManagedParam],
        state: &TokenStream,
        propagate_err: bool,
    ) -> TokenStream {
        let krate = &self.krate;
        if managed.is_empty() {
            return if propagate_err {
                quote! { ::core::result::Result::Ok(#krate::http::response::IntoResponse::into_response(#call)) }
            } else {
                quote! { #krate::http::response::IntoResponse::into_response(#call) }
            };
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
        let tail = if propagate_err {
            quote! {
                if let ::core::option::Option::Some(__rej) = __managed_finalize_error {
                    return ::core::result::Result::Err(__rej);
                }
                ::core::result::Result::Ok(__response)
            }
        } else {
            let project = self.projection.return_stmt(krate, quote! { __rej }, state);
            quote! {
                if let ::core::option::Option::Some(__rej) = __managed_finalize_error {
                    #project
                }
                __response
            }
        };
        quote! {
            let __result = #call;
            let __response = #krate::http::response::IntoResponse::into_response(__result);
            let __managed_outcome = #krate::ManagedOutcome::from_status(__response.status());
            let mut __managed_finalize_error: ::core::option::Option<#krate::Rejection> =
                ::core::option::Option::None;
            #(#releases)*
            #tail
        }
    }
}
