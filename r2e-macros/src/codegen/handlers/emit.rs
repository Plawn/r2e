use proc_macro2::TokenStream;
use quote::{format_ident, quote, quote_spanned};
use syn::spanned::Spanned;

use super::pipeline::Pipeline;
use super::plan::{plan_endpoint, sse_returns_result, Projection};
use super::{
    entry_generics, exec_ident_for, extract_sig_params, invocation_ident_for, receiver_ty_for,
    ws_session_ident_for, RequestParams,
};
use crate::codegen::decorators;
use crate::model::types::*;
use crate::parsing::routes_parsing::RoutesImplDef;
use crate::util::crate_path::r2e_core_path;

// ── HTTP route entry function ────────────────────────────────────────────

/// Generate the entry function of an HTTP route.
///
/// # Design invariant
///
/// When interceptors are present, they **always wrap the raw handler call** —
/// `IntoResponse::into_response()` is applied *after* the outermost
/// interceptor, so type-constrained interceptors like `Cache` (which requires
/// `R: Cacheable`) see the handler's native type.
///
/// **Exception:** with `#[managed]` params AND interceptors, the managed
/// lifecycle (acquire → call → finalize) runs inside the interceptor closure
/// and converts to `Response` there, because a finalisation failure must be
/// projected in place of the handler's response. Type-constrained
/// interceptors therefore don't combine with `#[managed]` params.
pub(super) fn generate_single_handler(def: &RoutesImplDef, rm: &RouteMethod) -> TokenStream {
    let krate = r2e_core_path();
    let controller_name = &def.controller_name;
    let fn_ident = &rm.member.fn_item.sig.ident;
    let plan = plan_endpoint(
        def,
        fn_ident,
        &rm.member.decorators,
        true,
        &rm.path,
        &rm.member.fn_item.sig,
    );
    let pipeline = Pipeline::new(
        def,
        fn_ident,
        &plan,
        rm.member.identity_param.as_ref(),
        Projection::for_signature(&rm.member.fn_item.sig),
    );

    let all_params = extract_sig_params(&rm.member.fn_item.sig);
    let managed_indices: std::collections::HashSet<usize> =
        rm.managed_params.iter().map(|mp| mp.index).collect();
    // Request-extracted params: everything but `#[managed]` and the identity.
    let request = RequestParams::route(rm);
    let extracted = &request.params;

    let call_args: Vec<TokenStream> = all_params
        .iter()
        .map(|(i, _)| {
            let arg = format_ident!("__arg_{}", i);
            if managed_indices.contains(i) {
                quote! { #arg.resource_mut() }
            } else {
                quote! { #arg }
            }
        })
        .collect();
    let call = if rm.member.fn_item.sig.asyncness.is_some() {
        quote! { __ctrl.#fn_ident(#(#call_args),*).await }
    } else {
        quote! { __ctrl.#fn_ident(#(#call_args),*) }
    };

    let has_managed = !rm.managed_params.is_empty();
    let has_body = !extracted.is_empty();

    let open = pipeline.open();
    let traits_import = pipeline.pipeline_traits_import();
    let (pre_auth_helper, pre_auth) = pipeline.pre_auth_split();
    let bind = pipeline.bind_receiver();
    let identity = pipeline.identity_param(&all_params);
    let params = pipeline.params(extracted, request.last_consumes_body);
    let body_sink = (!has_body).then(|| quote! { let _ = __body; });

    let fn_name_str = fn_ident.to_string();
    let controller_name_str = controller_name.to_string();
    let (guards_helper, head, request_head, guards, validation, exec_helper, inner) =
        if !has_managed {
            // Non-managed route (the common case): split guards, validation,
            // interceptors, user handler call and `IntoResponse` out of the
            // state-generic `__r2e_invoke_*` shell into non-generic helpers
            // so changing the bean HList does not re-monomorphize route bodies
            // (CT-1).
            let (guards_helper, guards_call) = pipeline.guards_split();
            let receiver_ty = receiver_ty_for(plan.anonymous, controller_name);
            let exec_ident = exec_ident_for(controller_name, fn_ident);

            let mut exec_deco_params = Vec::new();
            let mut exec_deco_args = Vec::new();
            if !plan.ctrl_intercept_fields().is_empty() {
                let cs = plan
                    .ctrl_set
                    .as_ref()
                    .expect("ctrl_intercept_fields implies ctrl_set");
                let ty = &cs.struct_ident;
                exec_deco_params.push(quote! { __ctrl_deco: &#ty });
                exec_deco_args.push(quote! { __ctrl_deco });
            }
            if !plan.method_intercept_fields().is_empty() {
                let ds = plan
                    .deco_set
                    .as_ref()
                    .expect("method_intercept_fields implies deco_set");
                let ty = ds.ty();
                exec_deco_params.push(quote! { __deco: &#ty });
                exec_deco_args.push(quote! { __deco });
            }

            let exec_val_params: Vec<TokenStream> = all_params
                .iter()
                .map(|(i, pt)| {
                    let arg = format_ident!("__arg_{}", i);
                    let ty = &pt.ty;
                    quote! { #arg: #ty }
                })
                .collect();
            let exec_val_args: Vec<TokenStream> = all_params
                .iter()
                .map(|(i, _)| {
                    let arg = format_ident!("__arg_{}", i);
                    quote! { #arg }
                })
                .collect();

            let validation_in_exec = pipeline.validation_or_err(extracted);
            let exec_traits = (!extracted.is_empty()).then(|| pipeline.pipeline_traits_import());
            let exec_body = if plan.has_intercepts() {
                let wrapped = decorators::wrap_with_interceptor_refs(
                    call.clone(),
                    &fn_name_str,
                    &controller_name_str,
                    &plan.interceptor_refs(),
                    &krate,
                );
                quote! { #krate::http::response::IntoResponse::into_response(#wrapped) }
            } else {
                quote! { #krate::http::response::IntoResponse::into_response(#call) }
            };

            let exec_helper = quote! {
                #[allow(non_snake_case, unused_variables, unused_mut)]
                #[allow(clippy::too_many_arguments)]
                async fn #exec_ident(
                    __ctrl: &#receiver_ty,
                    #(#exec_deco_params,)*
                    #(#exec_val_params,)*
                ) -> ::core::result::Result<#krate::http::response::Response, #krate::Rejection> {
                    #exec_traits
                    #validation_in_exec
                    ::core::result::Result::Ok(#exec_body)
                }
            };
            let exec_call = quote! {
                #exec_ident(
                    __ctrl,
                    #(#exec_deco_args,)*
                    #(#exec_val_args,)*
                ).await
            };
            (
                guards_helper,
                None,
                None,
                guards_call,
                quote! {},
                exec_helper,
                exec_call,
            )
        } else {
            // `#[managed]` route: acquisition and finalisation depend on
            // `&__state`. The `RequestHead` kept for acquisition must survive
            // body extraction (which consumes `__parts`), so head values are
            // cloned out first when the route also extracts params.
            let head_owned = has_body;
            let head = Some(pipeline.head_bindings(head_owned));
            let request_head = Some(pipeline.request_head());
            let guards = pipeline.guards();
            let validation = pipeline.validation_or_err(extracted);
            let inner = if plan.has_intercepts() {
                // Managed lifecycle inside the interceptor closure (see the
                // invariant above). `__state_ref` is `Copy`, so the nested
                // closures can capture it for acquisition and projection.
                let state_ref = quote! { __state_ref };
                let acquire = pipeline.managed_acquire(&rm.managed_params, &state_ref, false);
                let finalize =
                    pipeline.call_and_finalize(&call, &rm.managed_params, &state_ref, false);
                let wrapped = decorators::wrap_with_interceptor_refs(
                    quote! { #acquire #finalize },
                    &fn_name_str,
                    &controller_name_str,
                    &plan.interceptor_refs(),
                    &krate,
                );
                quote! {
                    ::core::result::Result::Ok({
                        let __state_ref: &__R2eS = &__state;
                        #wrapped
                    })
                }
            } else {
                let state = quote! { &__state };
                let acquire = pipeline.managed_acquire(&rm.managed_params, &state, true);
                let finalize = pipeline.call_and_finalize(&call, &rm.managed_params, &state, true);
                quote! {
                    #acquire
                    #finalize
                }
            };
            (
                quote! {},
                head,
                request_head,
                guards,
                validation,
                quote! {},
                inner,
            )
        };

    let (generics, where_clause) = entry_generics(
        def,
        fn_ident,
        plan.anonymous,
        rm.member.identity_param.as_ref(),
        &rm.member.fn_item.sig,
        &rm.managed_params,
        &krate,
    );
    let deco_params = plan.entry_params();
    let deco_items = &plan.deco_items;
    let predeco_items = &plan.predeco_items;
    let invocation = invocation_ident_for(controller_name, fn_ident);
    let core_ty = quote! { ::std::sync::Arc<#controller_name> };
    let project_tail = pipeline.project_expr(quote! { __rej });

    quote! {
        #deco_items
        #predeco_items
        #pre_auth_helper
        #guards_helper
        #exec_helper

        #[allow(non_snake_case, unused_variables, unused_mut)]
        #[allow(clippy::too_many_arguments)]
        async fn #invocation #generics(
            __state: __R2eS,
            __req: #krate::http::extract::Request,
            #(#deco_params,)*
            __core: #core_ty,
        ) -> #krate::http::response::Response #where_clause {
            let __res: ::core::result::Result<#krate::http::response::Response, #krate::Rejection> = async {
                #traits_import
                #open
                #pre_auth
                #bind
                #identity
                #head
                #request_head
                #guards
                #params
                #body_sink
                #validation
                #inner
            }.await;
            match __res {
                ::core::result::Result::Ok(__resp) => __resp,
                ::core::result::Result::Err(__rej) => #project_tail,
            }
        }
    }
}

// ── SSE entry function ───────────────────────────────────────────────────

/// Generate the entry function of an `#[sse("/path")]` method.
///
/// Same pipeline as an HTTP route minus interceptors and `#[managed]`; the
/// stream is wrapped in the shutdown terminator and the keep-alive policy.
///
/// A method returning `Result<S, E>` (#1508) answers `Err(e)` as `e`'s own
/// response, before any stream exists, and projects the pipeline's rejections
/// through `E` when it is an envelope — both exactly as a verb route does.
pub(super) fn generate_sse_handler(def: &RoutesImplDef, sm: &SseMethod) -> TokenStream {
    let krate = r2e_core_path();
    let controller_name = &def.controller_name;
    let fn_ident = &sm.member.fn_item.sig.ident;
    let plan = plan_endpoint(
        def,
        fn_ident,
        &sm.member.decorators,
        false,
        &sm.path,
        &sm.member.fn_item.sig,
    );
    let pipeline = Pipeline::new(
        def,
        fn_ident,
        &plan,
        sm.member.identity_param.as_ref(),
        Projection::for_sse(&sm.member.fn_item.sig),
    );

    let all_params = extract_sig_params(&sm.member.fn_item.sig);
    let request = RequestParams::sse(sm);
    let extracted = &request.params;
    let call_args: Vec<TokenStream> = all_params
        .iter()
        .map(|(i, _)| {
            let arg = format_ident!("__arg_{}", i);
            quote! { #arg }
        })
        .collect();
    let call = if sm.member.fn_item.sig.asyncness.is_some() {
        quote! { __ctrl.#fn_ident(#(#call_args),*).await }
    } else {
        quote! { __ctrl.#fn_ident(#(#call_args),*) }
    };

    let keep_alive = match sm.keep_alive {
        SseKeepAlive::Default => quote! {
            #krate::http::response::Sse::new(__stream)
                .keep_alive(#krate::http::response::SseKeepAlive::default())
        },
        SseKeepAlive::Interval(secs) => quote! {
            #krate::http::response::Sse::new(__stream)
                .keep_alive(
                    #krate::http::response::SseKeepAlive::new()
                        .interval(::std::time::Duration::from_secs(#secs))
                )
        },
        SseKeepAlive::Disabled => quote! { #krate::http::response::Sse::new(__stream) },
    };

    // `Result<S, E>`: the refusal is the handler's error rendered as on a
    // verb route (no stream, no keep-alive); only `Ok` reaches the wrapper.
    let stream = if sse_returns_result(&sm.member.fn_item.sig) {
        quote! {
            match #call {
                ::core::result::Result::Ok(__stream) => __stream,
                ::core::result::Result::Err(__err) => {
                    return ::core::result::Result::Ok(
                        #krate::http::response::IntoResponse::into_response(__err),
                    );
                }
            }
        }
    } else {
        call
    };

    let has_body = !extracted.is_empty();
    let open = pipeline.open();
    let traits_import = pipeline.pipeline_traits_import();
    let (pre_auth_helper, pre_auth) = pipeline.pre_auth_split();
    let bind = pipeline.bind_receiver();
    let identity = pipeline.identity_param(&all_params);
    let (guards_helper, guards) = pipeline.guards_split();
    let params = pipeline.params(extracted, request.last_consumes_body);
    let body_sink = (!has_body).then(|| quote! { let _ = __body; });

    let receiver_ty = receiver_ty_for(plan.anonymous, controller_name);
    let exec_ident = exec_ident_for(controller_name, fn_ident);
    let exec_val_params: Vec<TokenStream> = all_params
        .iter()
        .map(|(i, pt)| {
            let arg = format_ident!("__arg_{}", i);
            let ty = &pt.ty;
            quote! { #arg: #ty }
        })
        .collect();
    let exec_val_args: Vec<TokenStream> = all_params
        .iter()
        .map(|(i, _)| {
            let arg = format_ident!("__arg_{}", i);
            quote! { #arg }
        })
        .collect();
    let validation_in_exec = pipeline.validation_or_err(extracted);
    let exec_traits = (!extracted.is_empty()).then(|| pipeline.pipeline_traits_import());
    let exec_helper = quote! {
        #[allow(non_snake_case, unused_variables, unused_mut)]
        #[allow(clippy::too_many_arguments)]
        async fn #exec_ident(
            __ctrl: &#receiver_ty,
            #(#exec_val_params,)*
            __r2e_shutdown: ::core::option::Option<#krate::rt::ShutdownToken>,
        ) -> ::core::result::Result<#krate::http::response::Response, #krate::Rejection> {
            #exec_traits
            #validation_in_exec
            let __stream = #krate::web::sse::until_shutdown(#stream, __r2e_shutdown);
            ::core::result::Result::Ok(
                #krate::http::response::IntoResponse::into_response(#keep_alive),
            )
        }
    };
    let project_tail = pipeline.project_expr(quote! { __rej });

    let (generics, where_clause) = entry_generics(
        def,
        fn_ident,
        plan.anonymous,
        sm.member.identity_param.as_ref(),
        &sm.member.fn_item.sig,
        &[],
        &krate,
    );
    let deco_params = plan.entry_params();
    let deco_items = &plan.deco_items;
    let predeco_items = &plan.predeco_items;
    let invocation = invocation_ident_for(controller_name, fn_ident);
    let core_ty = quote! { ::std::sync::Arc<#controller_name> };

    quote! {
        #deco_items
        #predeco_items
        #pre_auth_helper
        #guards_helper
        #exec_helper

        #[allow(non_snake_case, unused_variables, unused_mut)]
        #[allow(clippy::too_many_arguments)]
        async fn #invocation #generics(
            __state: __R2eS,
            __req: #krate::http::extract::Request,
            #(#deco_params,)*
            __core: #core_ty,
            __r2e_shutdown: ::core::option::Option<#krate::rt::ShutdownToken>,
        ) -> #krate::http::response::Response #where_clause {
            let __res: ::core::result::Result<#krate::http::response::Response, #krate::Rejection> = async {
                #traits_import
                #open
                #pre_auth
                #bind
                #identity
                #guards
                #params
                #body_sink
                #exec_ident(__ctrl, #(#exec_val_args,)* __r2e_shutdown).await
            }.await;
            match __res {
                ::core::result::Result::Ok(__resp) => __resp,
                ::core::result::Result::Err(__rej) => #project_tail,
            }
        }
    }
}

// ── WS entry function ────────────────────────────────────────────────────

/// Generate the entry function of a `#[ws("/path")]` method plus its
/// post-upgrade session body.
///
/// The entry function judges the handshake FIRST (`WebSocketUpgrade`
/// extraction: method, `Connection`, `Upgrade`, `Sec-WebSocket-Key`,
/// `Sec-WebSocket-Version`), then runs the pipeline (pre-auth guards, request
/// data, identity, guards, the non-socket params) and hands the receiver +
/// params to the upgrade callback, which runs the session body on the tracked
/// lane (`WsSessions::run_session`).
///
/// Handshake first (#1526): a request that is not an upgrade can never open a
/// socket, so nothing with a side effect may run for it — not an identity
/// extractor consuming a single-use ticket, not a guard, not a pre-auth guard
/// counting toward a rate limit. Bare axum behaves the same way with
/// `WebSocketUpgrade` as its first extractor.
pub(super) fn generate_ws_handler(def: &RoutesImplDef, wm: &WsMethod) -> TokenStream {
    let krate = r2e_core_path();
    let controller_name = &def.controller_name;
    let fn_ident = &wm.member.fn_item.sig.ident;
    let plan = plan_endpoint(
        def,
        fn_ident,
        &wm.member.decorators,
        false,
        &wm.path,
        &wm.member.fn_item.sig,
    );
    let pipeline = Pipeline::new(
        def,
        fn_ident,
        &plan,
        wm.member.identity_param.as_ref(),
        Projection::Default,
    );
    let receiver_ty = receiver_ty_for(plan.anonymous, controller_name);
    let fn_name_str = fn_ident.to_string();

    // How a live session names itself in the `shutdown_grace_period` warning.
    // `ws:` + the declaration site, mirroring `spawn_service`'s component type
    // name — the route path is not usable here (it lives on `#[controller]`, as
    // the `PATH_PREFIX` const, and `#[routes]` never sees its value).
    let session_label = syn::LitStr::new(
        &format!("ws:{controller_name}::{fn_name_str}"),
        fn_ident.span(),
    );

    let all_params = extract_sig_params(&wm.member.fn_item.sig);
    let ws_param_index = wm.ws_param.as_ref().map(|p| p.index);
    // Request-extracted params: everything but the socket and the identity.
    // None of them may consume the body: an upgrade request has none, so
    // every handler param goes through `FromRequestParts`.
    let request = RequestParams::ws(wm);
    let extracted = &request.params;
    // Forwarded into the session body: every param but the socket.
    let forwarded: Vec<(usize, &syn::PatType)> = all_params
        .iter()
        .copied()
        .filter(|(i, _)| Some(*i) != ws_param_index)
        .collect();
    let session_params: Vec<TokenStream> = forwarded
        .iter()
        .map(|(i, pt)| {
            let arg = format_ident!("__arg_{}", i);
            let ty = &pt.ty;
            quote! { #arg: #ty }
        })
        .collect();
    let forwarded_args: Vec<TokenStream> = forwarded
        .iter()
        .map(|(i, _)| {
            let arg = format_ident!("__arg_{}", i);
            quote! { #arg }
        })
        .collect();

    // The session body: WsStream/WebSocket param, or a returned `WsHandler`.
    let session_body = if let Some(ref ws_p) = wm.ws_param {
        let call_args: Vec<TokenStream> = all_params
            .iter()
            .map(|(i, _)| {
                if Some(*i) == ws_param_index {
                    if ws_p.is_ws_stream {
                        quote! { __ws_stream }
                    } else {
                        quote! { __socket }
                    }
                } else {
                    let arg = format_ident!("__arg_{}", i);
                    quote! { #arg }
                }
            })
            .collect();
        // `with_shutdown`, not `new`: this is what makes the session's receive
        // loop end itself (1001 Going Away) when the app shuts down. A raw
        // `WebSocket` param opts out — it is still tracked, but only its own
        // loop can decide when to stop.
        let setup = ws_p.is_ws_stream.then(|| {
            quote! {
                let __ws_stream = #krate::web::ws::WsStream::with_shutdown(__socket, __shutdown);
            }
        });
        let call = if wm.member.fn_item.sig.asyncness.is_some() {
            quote! { __ctrl.#fn_ident(#(#call_args),*).await; }
        } else {
            quote! { __ctrl.#fn_ident(#(#call_args),*); }
        };
        quote! { #setup #call }
    } else {
        let call_args: Vec<TokenStream> = all_params
            .iter()
            .map(|(i, _)| {
                let arg = format_ident!("__arg_{}", i);
                quote! { #arg }
            })
            .collect();
        let call = if wm.member.fn_item.sig.asyncness.is_some() {
            quote! { let __handler = __ctrl.#fn_ident(#(#call_args),*).await; }
        } else {
            quote! { let __handler = __ctrl.#fn_ident(#(#call_args),*); }
        };
        quote! {
            #call
            #krate::web::ws::run_ws_handler(
                #krate::web::ws::WsStream::with_shutdown(__socket, __shutdown),
                __handler,
            ).await;
        }
    };

    let open = pipeline.open();
    let traits_import = pipeline.pipeline_traits_import();
    let (pre_auth_helper, pre_auth) = pipeline.pre_auth_split();
    let bind = pipeline.bind_receiver();
    let identity = pipeline.identity_param(&all_params);
    let (guards_helper, guards) = pipeline.guards_split();
    let params = pipeline.params(extracted, request.last_consumes_body);
    let validation = pipeline.validation_or_err(extracted);
    // The handshake is judged before everything else (#1526); only a missing
    // upgrade state on the connection (426 — not the client's fault, and the
    // in-process `TestApp` case) is deferred until after the pipeline.
    let upgrade = quote! {
        let __ws_handshake = #krate::web::ws::__judge_handshake(
            #krate::web::extract::extract_parts_unit::<#krate::http::ws::WebSocketUpgrade>(
                &mut __parts,
            )
            .await,
        )?;
    };
    let upgrade_ready = quote! {
        let __ws_upgrade = __ws_handshake?;
    };
    // `protocols = [..]`: negotiate the subprotocol on the upgrade. The first
    // entry of the route's list that the client also offered is echoed back in
    // `Sec-WebSocket-Protocol` and readable from the socket; anything else the
    // client offered (a ticket smuggled as a protocol, say) is never echoed.
    let negotiate = (!wm.protocols.is_empty()).then(|| {
        let protocols = &wm.protocols;
        let count = protocols.len();
        quote! {
            let __ws_protocols: [&'static str; #count] = [#(#protocols),*];
            let __ws_upgrade = __ws_upgrade.protocols(__ws_protocols);
        }
    });
    // `max_message_size = ..` / `max_frame_size = ..`: bound what the session
    // reads. Evaluated here, after the whole pipeline, so a refused request
    // never pays for it; a `"method"` value reads the controller (core, or
    // façade for a `#[request_helper]`) and borrows the route parameters it
    // declares (#1505) — all extracted by now, none moved into the session yet.
    let limit_value = |name: &str, limit: &Option<crate::extract::route::WsLimit>| match limit {
        None => quote! { ::core::option::Option::None },
        Some(crate::extract::route::WsLimit::Expr(expr)) => {
            quote_spanned! { expr.span() =>
                ::core::option::Option::Some({
                    let __ws_limit: usize = #expr;
                    __ws_limit
                })
            }
        }
        Some(crate::extract::route::WsLimit::Method(lit)) => {
            // Spanned on the attribute literal: a wrong return type is
            // reported there.
            let method = syn::Ident::new(&lit.value(), lit.span());
            // Validated at parse time (`check_ws_limit`): the provider exists
            // and each of its parameters names one route parameter.
            let lent: Vec<syn::Ident> = crate::parsing::routes_parsing::ws_limit_provider(
                lit,
                &def.other_methods,
                &def.request_helper_methods,
            )
            .and_then(|(provider, _)| {
                crate::parsing::routes_parsing::ws_limit_args(name, lit, provider, wm).ok()
            })
            .unwrap_or_default()
            .into_iter()
            .map(|i| format_ident!("__arg_{}", i))
            .collect();
            quote_spanned! { lit.span() =>
                ::core::option::Option::Some({
                    let __ws_limit: usize = __ctrl.#method(#(&#lent),*);
                    __ws_limit
                })
            }
        }
    };
    let limits = (wm.max_message_size.is_some() || wm.max_frame_size.is_some()).then(|| {
        let message = limit_value("max_message_size", &wm.max_message_size);
        let frame = limit_value("max_frame_size", &wm.max_frame_size);
        quote! {
            let __ws_upgrade = #krate::web::ws::__limit_upgrade(__ws_upgrade, #message, #frame);
        }
    });

    // The upgrade callback owns the receiver for the whole socket lifetime:
    // the façade (its `Arc` + request data) or the core `Arc` itself.
    let owned_receiver = if plan.anonymous {
        quote! { let __owned = __core; }
    } else {
        quote! { let __owned = __facade; }
    };

    let (generics, where_clause) = entry_generics(
        def,
        fn_ident,
        plan.anonymous,
        wm.member.identity_param.as_ref(),
        &wm.member.fn_item.sig,
        &[],
        &krate,
    );
    let deco_params = plan.entry_params();
    let deco_items = &plan.deco_items;
    let predeco_items = &plan.predeco_items;
    let invocation = invocation_ident_for(controller_name, fn_ident);
    let session = ws_session_ident_for(controller_name, fn_ident);
    let core_ty = quote! { ::std::sync::Arc<#controller_name> };
    let project_tail = pipeline.project_expr(quote! { __rej });

    quote! {
        #deco_items
        #predeco_items
        #pre_auth_helper
        #guards_helper

        #[allow(non_snake_case, unused_variables)]
        #[allow(clippy::too_many_arguments)]
        async fn #session(
            __ctrl: &#receiver_ty,
            #(#session_params,)*
            __socket: #krate::http::ws::WebSocket,
            __shutdown: ::core::option::Option<#krate::rt::CancelToken>,
        ) {
            #session_body
        }

        #[allow(non_snake_case, unused_variables, unused_mut)]
        #[allow(clippy::too_many_arguments)]
        async fn #invocation #generics(
            __state: __R2eS,
            __req: #krate::http::extract::Request,
            #(#deco_params,)*
            __core: #core_ty,
            __ws_sessions: #krate::builder::WsSessions,
        ) -> #krate::http::response::Response #where_clause {
            let __res: ::core::result::Result<#krate::http::response::Response, #krate::Rejection> = async {
                #traits_import
                #open
                // Handshake first (#1526): a non-upgrade request is refused
                // before anything with a side effect runs for it.
                #upgrade
                #pre_auth
                #bind
                #identity
                #guards
                #params
                #validation
                #upgrade_ready
                #negotiate
                #limits
                let _ = __body;
                #owned_receiver
                ::core::result::Result::Ok(
                    #krate::http::response::IntoResponse::into_response(
                        __ws_upgrade.on_upgrade(move |__socket| async move {
                            // The session body does NOT run in this detached task when
                            // the app is served through `run()`: `run_session` moves it
                            // to the tracked lane, so shutdown joins it under
                            // `shutdown_grace_period` instead of killing it with the
                            // runtime. Unserved apps (`TestApp`) run it right here.
                            __ws_sessions.run_session(#session_label, move |__shutdown| async move {
                                #session(
                                    &__owned,
                                    #(#forwarded_args,)*
                                    __socket,
                                    __shutdown,
                                ).await
                            }).await
                        })
                    )
                )
            }.await;
            match __res {
                ::core::result::Result::Ok(__resp) => __resp,
                ::core::result::Result::Err(__rej) => #project_tail,
            }
        }
    }
}

