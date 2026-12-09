//! Generate the hidden per-member invocation methods on the wrapper struct.

use proc_macro2::TokenStream;
use quote::{format_ident, quote, quote_spanned};
use syn::spanned::Spanned;

use crate::codegen::decorators::wrap_with_interceptor_refs;
use crate::codegen::handlers::qualified_controller_name;
use crate::codegen::identity_path;
use crate::parsing::mcp_routes_parsing::{McpMemberKind, McpRoutesImplDef, McpTool, McpToolArg};
use crate::util::crate_path::{r2e_core_path, r2e_mcp_path};

use super::invoke_ident;
use crate::codegen::decorators::MemberDecoSets;

/// Generate `impl __R2eMcp<Name> { async fn __r2e_<kind>_<fn>(...) ... }` —
/// one invocation method per member.
pub fn generate_invoke_impl(def: &McpRoutesImplDef, deco: &MemberDecoSets) -> TokenStream {
    if def.members.is_empty() {
        return quote! {};
    }
    let krate = r2e_core_path();
    let mcp = r2e_mcp_path();
    let wrapper_name = super::wrapper_ident(&def.controller_name);

    let methods: Vec<TokenStream> = def
        .members
        .iter()
        .enumerate()
        .map(|(i, tool)| generate_invoke_method(def, tool, deco, i, &krate, &mcp))
        .collect();

    quote! {
        #[doc(hidden)]
        impl #wrapper_name {
            #(#methods)*
        }
    }
}

/// One member's invocation method. Body order:
/// scope check (`check_access`, only when the member declares scopes) →
/// façade binding (the struct's request scope — `#[inject(identity)]` /
/// `#[inject(request)]` fields — was extracted once per HTTP request by the
/// endpoint layer and deposited in the parts; a service without request
/// scope builds the empty data by hand) → parameter identity extraction
/// (`FromRequestPartsVia` against the state — generic over the state and
/// the member's marker, both supplied by `routes()`) → guard checks (over
/// the parameter identity, else the struct identity read off the façade,
/// like HTTP) → params deserialization (tools/prompts) → method call on the
/// façade (interceptor-wrapped, arguments in original positional order) →
/// the family's result conversion (`IntoToolResult` / `IntoResourceResult`
/// / `IntoPromptResult` / `IntoCompletion`).
fn generate_invoke_method(
    def: &McpRoutesImplDef,
    tool: &McpTool,
    deco: &MemberDecoSets,
    member_index: usize,
    krate: &TokenStream,
    mcp: &TokenStream,
) -> TokenStream {
    let fn_name = &tool.member.name;
    let kind = tool.kind;
    let kind_str = kind.attr_name();
    let invoke_name = invoke_ident(kind, fn_name);
    let controller_name_str = def.controller_name.to_string();
    let fn_name_str = fn_name.to_string();
    let tool_name_str = tool.tool_name();
    let super::ControllerItems {
        meta_mod,
        data_name,
        data_marker,
        ..
    } = super::controller_items(&def.controller_name);

    // --- scope requirements prologue ---------------------------------------
    // Emitted only when the member declares scopes: `check_access` runs
    // BEFORE identity extraction and guards (a caller without the scope gets
    // the scope denial, not an identity/role error). Role requirements are
    // enforced by the guard below; unrestricted members pay nothing.
    let scope_check = if !tool.meta.scopes.is_empty() || !tool.meta.any_scopes.is_empty() {
        let req = super::requirements_expr(def, tool, mcp);
        quote! {
            #mcp::__macro_support::check_access(
                __call.parts.as_deref().map(|__p| &__p.extensions),
                #kind_str,
                #tool_name_str,
                &#req,
            )?;
        }
    } else {
        quote! {}
    };

    // --- façade binding -----------------------------------------------------
    // The struct's request scope follows the HTTP contract to the letter:
    // the `#[controller]`-generated `__R2eRequestData_<Name>` was extracted
    // ONCE per HTTP request by the endpoint layer (`routes()` hands it the
    // extraction closure) and travels in the parts' extensions, so every
    // member of every JSON-RPC message in that request binds the same
    // façade (`bind_request`, the HTTP handler's own call) from a clone of
    // it. A service without request-scoped fields never pays the lookup:
    // `unscoped_request_data` builds the empty data by hand, which also
    // keeps hand-built calls (tests, adapters) working for such services.
    let missing_scope = format!(
        "{} `{}`: the request-scoped fields of `{}` were not extracted (the call did not \
         come through the MCP endpoint)",
        kind_str, tool_name_str, controller_name_str,
    );
    let facade_stmts = identity_path::bind_facade(
        &identity_path::FacadeNames {
            meta_mod: &meta_mod,
            data_name: &data_name,
            data_marker: &data_marker,
        },
        quote! { ::std::sync::Arc::clone(&self.core) },
        identity_path::Arrival::FromDeposit {
            mcp,
            missing: missing_scope,
        },
    );
    let data_bound = quote! {
        #data_name<#data_marker>: ::core::clone::Clone
            + ::core::marker::Send
            + ::core::marker::Sync
            + 'static,
    };

    // --- parameter identity extraction ------------------------------------
    // The HTTP identity contract: the declared type (`I` or `Option<I>`) is
    // extracted through `FromRequestPartsVia<S, M>` against the application
    // state, from an owned copy of the transport request's parts (an extractor
    // takes `&mut Parts`; the call keeps sharing its `Arc<Parts>`). A failure
    // is the extractor's own `Rejection`, mapped by kind into `McpError`
    // (401 → `Unauthorized`). Runs before guards so `#[roles]` never sees a
    // half-authenticated call. Only a member that declares an identity pays
    // the copy — and the `mcp.auth` extensions in it are refcount bumps
    // (task #993).
    let identity_param = tool.identity_param();
    let identity_site = super::identity_site(tool);
    let (generics, state_arg, where_clause, identity_stmts) = match &identity_site {
        Some(site) => {
            let marker = &site.marker;
            let declared_ty = &site.declared_ty;
            (
                quote! { <#data_marker, __R2eS, #marker> },
                quote! { , __state: &__R2eS },
                quote! {
                    where
                        #data_bound
                        __R2eS: ::core::marker::Send + ::core::marker::Sync,
                        #declared_ty: #krate::web::extract::FromRequestPartsVia<__R2eS, #marker>,
                },
                quote_spanned! {declared_ty.span()=>
                    let __identity: #declared_ty = {
                        let mut __parts =
                            #mcp::__macro_support::call_parts(__call.parts.as_deref());
                        match <#declared_ty as #krate::web::extract::FromRequestPartsVia<
                            __R2eS,
                            #marker,
                        >>::from_request_parts_via(&mut __parts, __state)
                        .await
                        {
                            ::core::result::Result::Ok(__v) => __v,
                            ::core::result::Result::Err(__e) => {
                                return ::core::result::Result::Err(
                                    #mcp::__macro_support::McpError::from(
                                        ::core::convert::Into::<#krate::Rejection>::into(__e),
                                    ),
                                );
                            }
                        }
                    };
                },
            )
        }
        None => (
            quote! { <#data_marker> },
            quote! {},
            quote! { where #data_bound },
            quote! {},
        ),
    };

    // --- guard checks ------------------------------------------------------
    let wrapper = quote! { self };
    let controller_guards = deco.ctrl_guards(&wrapper);
    let member_guards = deco.member_guards(member_index, &wrapper);
    let has_controller_guards = !controller_guards.is_empty();
    let has_member_guards = !member_guards.is_empty();
    let has_guards = has_controller_guards || has_member_guards;
    let guard_stmts = if has_guards {
        // A parameter identity wins; otherwise the struct identity is read
        // off the façade (`None` typed to the controller's `IdentityType`
        // when it declares none) — the HTTP handler's own three cases.
        let identity_binding = format_ident!("__identity");
        let identity_ref = identity_path::guard_identity(
            &meta_mod,
            match identity_param {
                Some(p) => identity_path::GuardIdentity::Param {
                    binding: &identity_binding,
                    optional: p.is_optional,
                },
                None => identity_path::GuardIdentity::Facade,
            },
        );
        let controller_checks: Vec<TokenStream> = controller_guards
            .iter()
            .map(|place| {
                quote! {
                    if let ::core::result::Result::Err(__resp) =
                        #krate::Guard::check(&#place, &__ctrl_gctx).await
                    {
                        return ::core::result::Result::Err(
                            #mcp::__macro_support::McpError::from(__resp),
                        );
                    }
                }
            })
            .collect();
        let member_checks: Vec<TokenStream> = member_guards
            .iter()
            .map(|place| {
                quote! {
                    if let ::core::result::Result::Err(__resp) =
                        #krate::Guard::check(&#place, &__member_gctx).await
                    {
                        return ::core::result::Result::Err(
                            #mcp::__macro_support::McpError::from(__resp),
                        );
                    }
                }
            })
            .collect();
        // Guard contexts carry the module-qualified controller name, like the
        // HTTP and gRPC ones: rate-limit buckets key on it.
        let controller_name_q = qualified_controller_name(&def.controller_name);
        let controller_context = if has_controller_guards {
            quote! {
                let __ctrl_gctx = #mcp::__macro_support::member_guard_context(
                    __call.parts.as_deref(),
                    "*",
                    #controller_name_q,
                    #identity_ref,
                );
                #(#controller_checks)*
            }
        } else {
            quote! {}
        };
        let member_context = if has_member_guards {
            quote! {
                let __member_gctx = #mcp::__macro_support::member_guard_context(
                    __call.parts.as_deref(),
                    #fn_name_str,
                    #controller_name_q,
                    #identity_ref,
                );
                #(#member_checks)*
            }
        } else {
            quote! {}
        };
        quote! {
            {
                #controller_context
                #member_context
            }
        }
    } else {
        quote! {}
    };

    // --- params deserialization ---------------------------------------------
    let has_call = tool.args.iter().any(|arg| matches!(arg, McpToolArg::Call));
    let has_cancel = tool
        .args
        .iter()
        .any(|arg| matches!(arg, McpToolArg::Cancel));
    let has_progress = tool
        .args
        .iter()
        .any(|arg| matches!(arg, McpToolArg::Progress));
    let params_stmts = match tool.params_type() {
        Some(params_ty) => {
            // Preserve the arguments inside a call passed to the method. This
            // is the only clone needed for the Params + Call combination.
            let arguments = if has_call {
                quote! { __call.arguments.clone() }
            } else {
                quote! { __call.arguments }
            };
            if kind == McpMemberKind::Method {
                // A method's params are the raw JSON-RPC `params`: only
                // `Deserialize` is needed (no schema is advertised).
                let params = if has_call {
                    quote! { __call.params.clone() }
                } else {
                    quote! { __call.params }
                };
                quote_spanned! {params_ty.span()=>
                    let __params = #mcp::__macro_support::method_params::<#params_ty>(#params)?;
                }
            } else {
            // Spanned at the params type so a missing `Deserialize`/`JsonSchema`
            // is a trait-bound error pointing at the user's type.
            quote_spanned! {params_ty.span()=>
                let __params = <#params_ty as #mcp::__macro_support::ToolParams>::from_arguments(
                    #arguments,
                )?;
            }
            }
        }
        None => quote! {},
    };

    // A call is moved into the method. Save only fields that are also needed
    // independently, instead of cloning the complete call context.
    let saved_call_fields = {
        let cancel = (has_call && has_cancel).then(|| {
            quote! { let __cancel = __call.cancel.clone(); }
        });
        let progress = (has_call && has_progress).then(|| {
            quote! { let __progress = __call.progress.clone(); }
        });
        // `McpClient<'_>` borrows the channel: an owned copy that outlives
        // the method call (the call itself may be moved into it).
        let channel = tool
            .args
            .iter()
            .any(|arg| matches!(arg, McpToolArg::Client))
            .then(|| {
                quote! { let __channel = __call.channel.clone(); }
            });
        let resource_uri = (has_call && kind == McpMemberKind::Resource).then(|| {
            quote! { let __resource_uri = __call.uri.clone(); }
        });
        // `ToolCall::session` is always `Some` from the transport; `None`
        // only for hand-built calls (tests, adapters), reported plainly.
        let session = tool
            .args
            .iter()
            .any(|arg| matches!(arg, McpToolArg::Session))
            .then(|| {
                let missing = format!(
                    "{} `{}` takes an McpSession but the call carries none",
                    kind.attr_name(),
                    fn_name_str,
                );
                quote! {
                    let __session = match __call.session.clone() {
                        ::core::option::Option::Some(__s) => __s,
                        ::core::option::Option::None => {
                            return ::core::result::Result::Err(
                                #mcp::__macro_support::McpError::Internal(
                                    ::std::string::String::from(#missing),
                                ),
                            );
                        }
                    };
                }
            });
        quote! {
            #cancel
            #progress
            #channel
            #resource_uri
            #session
        }
    };

    // --- method call (original positional argument order) -------------------
    let call_args: Vec<TokenStream> = tool
        .args
        .iter()
        .map(|arg| match arg {
            McpToolArg::Identity => quote! { __identity },
            McpToolArg::Params(_) => quote! { #mcp::__macro_support::Params(__params) },
            McpToolArg::Call => quote! { __call },
            McpToolArg::Cancel if has_call => quote! { __cancel },
            McpToolArg::Cancel => quote! { __call.cancel.clone() },
            McpToolArg::Session => quote! { __session },
            McpToolArg::Progress if has_call => quote! { __progress },
            McpToolArg::Progress => quote! { __call.progress.clone() },
            McpToolArg::Client => quote! { #mcp::__macro_support::McpClient::new(&__channel) },
        })
        .collect();

    let method_call = quote! { __ctrl.#fn_name(#(#call_args),*).await };

    // Impl-level products live once on the wrapper and precede the member's
    // own products. References are borrowed for the duration of this invoke;
    // no nested Arc clone is needed.
    let interceptor_refs: Vec<TokenStream> = deco
        .intercepts(member_index, &quote! { self })
        .into_iter()
        .map(|place| quote! { &#place })
        .collect();
    let has_intercepts = !interceptor_refs.is_empty();
    let body = if has_intercepts {
        wrap_with_interceptor_refs(
            method_call,
            &fn_name_str,
            &controller_name_str,
            &interceptor_refs,
            krate,
        )
    } else {
        method_call
    };
    // `-> Result<X, E>` (two arguments): `E` is projected onto `McpError`
    // before the family conversion (`McpErrorProbe`: `Into<McpError>` first —
    // unchanged for every error that converted before — then
    // `IntoHttpResponse`, a `#[derive(ApiError)]` type). Any other spelling
    // (an alias, `anyhow::Result<X>`) keeps the conversion trait's own
    // `E: Into<McpError>` bound.
    let body = if crate::util::type_utils::two_arg_result_ok_type(&tool.member.fn_item.sig.output)
        .is_some()
    {
        quote! {
            ::core::result::Result::map_err({ #body }, |__e| {
                #[allow(unused_imports)]
                use #mcp::__macro_support::{ViaHttpResponse as _, ViaIntoMcpError as _};
                #mcp::__macro_support::McpErrorProbe::new(__e).__r2e_into_mcp_error()
            })
        }
    } else {
        body
    };

    // --- family-specific call type, return type and result conversion ------
    let call_ty = match kind {
        McpMemberKind::Tool => quote! { #mcp::__macro_support::ToolCall },
        McpMemberKind::Resource => quote! { #mcp::__macro_support::ResourceCall },
        McpMemberKind::Prompt => quote! { #mcp::__macro_support::PromptCall },
        McpMemberKind::Completion => quote! { #mcp::__macro_support::Completion },
        McpMemberKind::Method => quote! { #mcp::__macro_support::MethodCall },
    };
    let ok_ty = match kind {
        McpMemberKind::Tool => quote! { #mcp::__macro_support::CallToolResult },
        McpMemberKind::Resource => quote! { #mcp::__macro_support::ReadResourceResult },
        McpMemberKind::Prompt => quote! { #mcp::__macro_support::GetPromptResult },
        McpMemberKind::Completion => quote! { #mcp::__macro_support::Completions },
        McpMemberKind::Method => quote! { #mcp::__macro_support::MethodValue },
    };
    let convert = match kind {
        McpMemberKind::Tool => quote! {
            #mcp::__macro_support::IntoToolResult::into_tool_result(__result)
        },
        McpMemberKind::Resource => {
            let mime = match &tool.meta.mime_type {
                Some(m) => quote! { ::core::option::Option::Some(#m) },
                None => quote! { ::core::option::Option::None },
            };
            let uri = if has_call {
                quote! { &__resource_uri }
            } else {
                quote! { &__call.uri }
            };
            let convert = quote! {
                #mcp::__macro_support::IntoResourceResult::into_resource_result(
                    __result,
                    #uri,
                    #mime,
                )
            };
            // `#[resource(ttl, cache_scope)]`: defaults for what the method's
            // own return leaves unset.
            if tool.meta.ttl_ms.is_none() && tool.meta.cache_private.is_none() {
                convert
            } else {
                let ttl = match tool.meta.ttl_ms {
                    Some(ms) => quote! { ::core::option::Option::Some(#ms) },
                    None => quote! { ::core::option::Option::None },
                };
                let scope = match tool.meta.cache_private {
                    Some(true) => quote! {
                        ::core::option::Option::Some(#mcp::__macro_support::CacheScope::Private)
                    },
                    Some(false) => quote! {
                        ::core::option::Option::Some(#mcp::__macro_support::CacheScope::Public)
                    },
                    None => quote! { ::core::option::Option::None },
                };
                quote! {
                    #mcp::__macro_support::resource_cache_defaults(#convert, #ttl, #scope)
                }
            }
        }
        McpMemberKind::Prompt => {
            let desc = match tool.meta.description.as_ref().or(tool.member.doc.as_ref()) {
                Some(d) => quote! { ::core::option::Option::Some(#d) },
                None => quote! { ::core::option::Option::None },
            };
            quote! {
                #mcp::__macro_support::IntoPromptResult::into_prompt_result(__result, #desc)
            }
        }
        McpMemberKind::Completion => quote! {
            #mcp::__macro_support::IntoCompletion::into_completion(__result)
        },
        McpMemberKind::Method => quote! {
            #mcp::__macro_support::IntoMethodResult::into_method_result(__result)
        },
    };

    quote! {
        #[allow(non_snake_case)]
        async fn #invoke_name #generics(
            &self,
            __call: #call_ty
            #state_arg
        ) -> ::core::result::Result<#ok_ty, #mcp::__macro_support::McpError>
        #where_clause
        {
            #scope_check
            #facade_stmts
            #identity_stmts
            #guard_stmts
            #params_stmts
            #saved_call_fields
            let __result = { #body };
            #convert
        }
    }
}
