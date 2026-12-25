use proc_macro2::TokenStream;
use quote::{format_ident, quote};

use crate::codegen::{decorators, handlers};
use crate::parsing::routes_parsing::RoutesImplDef;
use crate::util::crate_path::r2e_core_path;
use crate::util::type_utils::{type_last_segment_is, unwrap_option_type, unwrap_result_type};

pub(super) fn generate_route_metadata(
    def: &RoutesImplDef,
    name: &syn::Ident,
    meta_mod: &syn::Ident,
) -> Vec<TokenStream> {
    let krate = r2e_core_path();

    def.route_methods
        .iter()
        // Proxy-shaped routes have no documentable OpenAPI operation:
        // `#[fallback]` matches whatever is left over, `#[any]` has no single
        // method, and `{*wildcard}` paths are not valid OpenAPI path templates.
        .filter(|rm| {
            !rm.is_fallback
                && rm.method != crate::model::route::HttpMethod::Any
                && !is_wildcard_path(&rm.path)
        })
        .map(|rm| {
            let route_path_str = &rm.path;
            let method = rm.method.as_routing_fn().to_uppercase();
            let op_id = format!("{}_{}", name, rm.member.fn_item.sig.ident);
            // Controller-level #[roles]/#[all_roles]/#[guard] apply to every
            // non-#[anonymous] route (anonymous opts out of the controller's
            // post-auth checks), so their metadata folds in on the same rule.
            let ctrl = &def.controller_decorators;
            let ctrl_applies = !rm.member.decorators.anonymous;
            let mut role_strs: Vec<&String> = rm
                .member.decorators
                .roles
                .iter()
                .chain(rm.member.decorators.all_roles.iter())
                .collect();
            if ctrl_applies {
                role_strs.extend(ctrl.roles.iter().chain(ctrl.all_roles.iter()));
            }
            let roles: Vec<_> = role_strs.iter().map(|r| quote! { #r.to_string() }).collect();

            let params_expr = params_expr(&rm.member.fn_item.sig, None, &krate);
            let request = handlers::RequestParams::route(rm);
            let extracted = request.owned();
            let body = extract_body_info(&extracted, request.last_consumes_body, &rm.method);
            let body_probe = body.probe_expr();
            let body_required = body.required;
            let body_unmapped_token = body.unmapped_token();
            let response = response_info(rm);
            let response_probe = &response.probe;
            let response_unmapped_token = match &response.unmapped {
                Some(name) => quote! { Some(#name.to_string()) },
                None => quote! { None },
            };

            // Extract doc comments for summary + description
            let (doc_summary, doc_description) =
                crate::extract::route::extract_doc_comments(&rm.member.fn_item.attrs);
            let summary_token = match doc_summary {
                Some(s) => quote! { Some(#s.to_string()) },
                None => quote! { None },
            };
            let description_token = match doc_description {
                Some(d) => quote! { Some(#d.to_string()) },
                None => quote! { None },
            };

            // Status: what the generated handler answers. It forwards the
            // user's return value untouched, so that is 200 for every method
            // unless the handler sets a status itself (`(StatusCode, T)`,
            // `StatusCode`, …) — which it declares with `#[status(N)]`.
            let status_code = rm.member.decorators.status_override.unwrap_or(200);

            let deprecated = rm.member.deprecated;

            let has_roles = !role_strs.is_empty();
            let static_kinds = static_rejection_kinds(
                def,
                &rm.member.decorators,
                rm.member.identity_param.as_ref(),
                has_roles,
                &extracted,
                request.last_consumes_body,
                &rm.method,
            );
            let kinds_expr = rejection_kinds_expr(
                &static_kinds,
                rm.member.decorators.anonymous,
                &extracted,
                meta_mod,
            );
            let error_schema =
                handlers::Projection::for_signature(&rm.member.fn_item.sig).schema_expr(&krate);

            quote! {
                {
                    let __path = #krate::di::meta::codegen::route_path(#meta_mod::PATH_PREFIX, #route_path_str);
                    let __params = #params_expr;
                    let __body: Option<#krate::di::meta::__BodyProbeResult> = #body_probe;
                    let __kinds: Vec<#krate::RejectionKind> = #kinds_expr;
                    // `None`: the return type has no `ResponseBodySchema` impl
                    // (or is opaque) → unmapped. `Some(vec![])`: no body.
                    let __response: Option<Vec<#krate::di::meta::ResponseContent>> = #response_probe;
                    #krate::di::meta::RouteInfo {
                        path: __path,
                        method: #method.to_string(),
                        operation_id: #op_id.to_string(),
                        summary: #summary_token,
                        description: #description_token,
                        request_body_unmapped: if __body.is_none() {
                            #body_unmapped_token
                        } else {
                            None
                        },
                        request_body: #krate::di::meta::codegen::request_body(__body, #body_required),
                        response_status: #status_code,
                        response_unmapped: if __response.is_none() {
                            #response_unmapped_token
                        } else {
                            None
                        },
                        response_contents: __response.unwrap_or_default(),
                        params: __params,
                        roles: vec![#(#roles),*],
                        tag: Some(#meta_mod::OPENAPI_TAG.to_string()),
                        deprecated: #deprecated,
                        rejection_kinds: __kinds,
                        error_schema: #error_schema,
                    }
                }
            }
        })
        .collect()
}

/// Whether a guard expression names a rate-limit guard (`RateLimit::per_user(..)`,
/// `PreRateLimit`, `ConfiguredRateLimit`, …): its only failure is `RateLimited`.
fn is_rate_limit_guard(expr: &syn::Expr) -> bool {
    decorators::spec_type_of(expr)
        .ok()
        .and_then(|(path, _)| path.segments.last().map(|s| s.ident.to_string()))
        .is_some_and(|name| name.contains("RateLimit"))
}

/// Rejection kinds known at macro time, as `RejectionKind` variant names.
///
/// Inference table (see `plans/error-projection.md` §6): the body extractor's
/// failures; `Path<T>` → `InvalidPath`, `Query<T>` → `InvalidQuery`, `Form<T>`
/// → `InvalidForm` on a GET (query string) or `InvalidBody` (422) + media-type,
/// size and read failures on a body-carrying method (both on `#[any]`), raw
/// `Bytes`/`String` bodies → read failures; an identity parameter →
/// `Unauthenticated`, `Option<..>` included (an absent credential is `None`,
/// but a present invalid one is still a 401);
/// roles → `Forbidden`; each guard → `Forbidden`, or `RateLimited` when it is
/// a rate-limit guard; and `Internal` always (handler, managed resources,
/// anything the framework cannot type). Controller-level guards fold in for
/// non-`#[anonymous]` routes only (the same rule as their execution);
/// pre-auth guards run on every route.
///
/// Runtime-only facts (struct identity, `#[derive(Params)]` locations, garde
/// validation, a custom body extractor) are added by [`rejection_kinds_expr`].
fn static_rejection_kinds(
    def: &RoutesImplDef,
    decorators: &crate::model::types::MethodDecorators,
    identity_param: Option<&crate::model::types::IdentityParam>,
    has_roles: bool,
    extracted: &[syn::PatType],
    last_consumes_body: bool,
    method: &crate::model::route::HttpMethod,
) -> Vec<&'static str> {
    use crate::model::route::HttpMethod;
    let mut kinds: Vec<&'static str> = Vec::new();

    // Body extractors declare their kinds through `RequestBodySchema`, read
    // at runtime by `rejection_kinds_expr` (`__body`). Only the non-body
    // extractors are known here by name.
    let n = extracted.len();
    for (pos, pt) in extracted.iter().enumerate() {
        let last = last_consumes_body && pos + 1 == n;
        if type_last_segment_is(&pt.ty, "Path") {
            kinds.push("InvalidPath");
        } else if type_last_segment_is(&pt.ty, "Query") {
            kinds.push("InvalidQuery");
        } else if last
            && type_last_segment_is(&pt.ty, "Form")
            && matches!(method, HttpMethod::Get | HttpMethod::Any)
        {
            // axum's `Form` reads the query string on GET/HEAD (400); on other
            // methods it is the body and `Form<T>: RequestBodySchema` applies.
            kinds.push("InvalidForm");
        }
    }

    if identity_param.is_some() {
        kinds.push("Unauthenticated");
    }
    if has_roles {
        kinds.push("Forbidden");
    }

    let ctrl = &def.controller_decorators;
    let post_auth = decorators.guard_fns.iter().chain(
        (!decorators.anonymous)
            .then_some(ctrl.guard_fns.iter())
            .into_iter()
            .flatten(),
    );
    let pre_auth = decorators
        .pre_auth_guard_fns
        .iter()
        .chain(ctrl.pre_auth_guard_fns.iter());
    for guard in post_auth.chain(pre_auth) {
        kinds.push(if is_rate_limit_guard(guard) {
            "RateLimited"
        } else {
            "Forbidden"
        });
    }

    kinds.push("Internal");
    kinds.sort_unstable();
    kinds.dedup();
    kinds
}

/// The type garde validation runs on for a handler parameter: the inner `T`
/// of a `Json<T>` / `Query<T>` / `Path<T>` / `Form<T>` wrapper (the entry
/// function validates `.0`), else the parameter type itself.
fn validation_target_type(ty: &syn::Type) -> syn::Type {
    if let syn::Type::Path(type_path) = ty
        && let Some(segment) = type_path.path.segments.last() {
            let ident = segment.ident.to_string();
            if matches!(ident.as_str(), "Json" | "Query" | "Path" | "Form")
                && let syn::PathArguments::AngleBracketed(ref args) = segment.arguments
                    && let Some(syn::GenericArgument::Type(inner)) = args.args.first() {
                        return inner.clone();
                    }
        }
    ty.clone()
}

/// The `RouteInfo::rejection_kinds` expression: the static kinds, plus what
/// only the compiled program knows — the struct-level identity
/// (`HAS_STRUCT_IDENTITY`, skipped by `#[anonymous]`), the locations of
/// `#[derive(Params)]` fields (`__params`, bound by the caller), whether a
/// parameter type implements `garde::Validate` (autoref probe, the same
/// decision `__maybe_validate` makes), and the kinds a custom body extractor
/// declares (`__body`, bound by the caller). Deduplicated, order-insensitive.
fn rejection_kinds_expr(
    static_kinds: &[&str],
    anonymous: bool,
    extracted: &[syn::PatType],
    meta_mod: &syn::Ident,
) -> TokenStream {
    let krate = r2e_core_path();
    let statics: Vec<TokenStream> = static_kinds
        .iter()
        .map(|k| {
            let ident = format_ident!("{}", k);
            quote! { #krate::RejectionKind::#ident }
        })
        .collect();
    let struct_identity = if anonymous {
        quote! { false }
    } else {
        quote! { #meta_mod::HAS_STRUCT_IDENTITY }
    };
    let validate_probes = extracted
        .iter()
        .map(|pt| metadata_probe(&validation_target_type(&pt.ty), "validates"));

    quote! {
        #krate::di::meta::codegen::rejection_kinds(
            vec![#(#statics),*],
            &__params,
            #struct_identity,
            false #(|| #validate_probes)*,
            __body.as_ref(),
        )
    }
}

/// Keep the autoref call at the concrete type site. A generic helper
/// without the relevant bound would always select the fallback.
fn metadata_probe(ty: &syn::Type, method: &str) -> TokenStream {
    let krate = r2e_core_path();
    // Extension traits in the caller's scope can also define e.g. body().
    let method = format_ident!("__r2e_{}", method);
    quote! {{
        #[allow(unused_imports)]
        use #krate::di::meta::codegen::Fallback as _;
        (&#krate::di::meta::codegen::Probe::<#ty>::VALUE).#method()
    }}
}

/// The `RouteInfo.params` expression for a handler signature.
///
/// Path parameters are the **placeholders of the route's full path template**
/// (`PATH_PREFIX ++ route_path`), one `ParamInfo` each — never the handler's
/// binding pattern, which is neither unique (`Path((a, b))`) nor required to
/// match the template. A `Path<T>` extractor only contributes the *types*:
/// `Path<(A, B)>` (or `Path<A>`) is zipped positionally with the placeholders
/// when the arities agree, which is the contract axum's `Path` enforces at
/// runtime. A placeholder no extractor types is documented as a `string`.
///
/// Every parameter type is also probed for `ParamsMetadata`, so
/// `#[derive(Params)]` structs publish their own fields; a path field they
/// declare wins over the positional typing.
///
/// Shared by verb routes and `#[sse]` / `#[ws]` routes — a streaming route
/// extracts its parameters exactly like a verb route, so it documents them the
/// same way. `skip_param` (an index over the *typed* parameters, `&self`
/// excluded) drops the WS socket parameter, which the upgrade supplies rather
/// than an extractor.
///
/// The caller binds `__path` once for both the parameters and RouteInfo.
fn params_expr(
    sig: &syn::Signature,
    skip_param: Option<usize>,
    krate: &TokenStream,
) -> TokenStream {
    let params: Vec<&syn::PatType> = sig
        .inputs
        .iter()
        .filter_map(|arg| match arg {
            syn::FnArg::Typed(pt) => Some(pt),
            // skip &self
            syn::FnArg::Receiver(_) => None,
        })
        .enumerate()
        .filter(|(i, _)| Some(*i) != skip_param)
        .map(|(_, pt)| pt)
        .collect();

    let path_extractors = path_extractor_types(&params, krate);

    // Autoref specialization: for each handler param type, probe for ParamsMetadata.
    // Types implementing ParamsMetadata return their param infos; others return empty vec.
    // Wrapper types like `Query<T>` / `Path<T>` are unwrapped first, since `T` is
    // where `ParamsMetadata` would be implemented.
    let probe_blocks: Vec<TokenStream> = params
        .iter()
        .map(|pt| {
            let ty = unwrap_extractor_inner(&pt.ty);
            quote! {
                {
                    let __probe = #krate::web::params::__ParamMetaProbe::<#ty>(::core::marker::PhantomData);
                    #[allow(unused_imports)]
                    use #krate::web::params::__NoParamsMeta as _;
                    __p.extend((&__probe).param_infos());
                }
            }
        })
        .collect();

    quote! {
        {
            let mut __p: Vec<#krate::di::meta::ParamInfo> = Vec::new();
            #(#probe_blocks)*
            #krate::di::meta::codegen::route_params(&__path, vec![#(#path_extractors),*], __p)
        }
    }
}

/// The typing of each `Path<T>` extractor among the handler's typed
/// parameters, as `Vec<(&str, Option<Value>)>` expressions: one entry per
/// element of a tuple `T`, a single entry otherwise. Each entry is the
/// OpenAPI type guessed from the type's name plus the type's own schema when
/// it implements `JsonSchema` (autoref probe, `None` otherwise).
fn path_extractor_types(params: &[&syn::PatType], krate: &TokenStream) -> Vec<TokenStream> {
    let entry = |ty: &syn::Type| {
        let name = type_to_openapi_str(ty);
        quote! {
            (
                #name,
                (&#krate::web::params::__ParamSchemaProbe::<#ty>(::core::marker::PhantomData))
                    .param_schema(),
            )
        }
    };
    params
        .iter()
        .filter(|pt| type_last_segment_is(&pt.ty, "Path"))
        .map(|pt| {
            let entries: Vec<TokenStream> = match unwrap_extractor_inner(&pt.ty) {
                syn::Type::Tuple(tuple) => tuple.elems.iter().map(entry).collect(),
                inner => vec![entry(&inner)],
            };
            quote! {
                {
                    #[allow(unused_imports)]
                    use #krate::web::params::__NoParamSchema as _;
                    vec![#(#entries),*]
                }
            }
        })
        .collect()
}

/// Unwrap generic wrapper types to get the inner type for metadata probing.
/// `Query<T>` → `T`, `Path<T>` → `T`, other types → unchanged.
fn unwrap_extractor_inner(ty: &syn::Type) -> syn::Type {
    if let syn::Type::Path(type_path) = ty
        && let Some(segment) = type_path.path.segments.last() {
            let ident_str = segment.ident.to_string();
            if matches!(ident_str.as_str(), "Query" | "Path")
                && let syn::PathArguments::AngleBracketed(ref args) = segment.arguments
                    && let Some(syn::GenericArgument::Type(inner)) = args.args.first() {
                        return inner.clone();
                    }
        }
    ty.clone()
}

/// Map a syn::Type to an OpenAPI type string by inspecting the last path segment.
/// Shared with the `FromMultipart` derive so path params and multipart text
/// fields classify primitives identically.
pub(crate) fn type_to_openapi_str(ty: &syn::Type) -> &'static str {
    if let syn::Type::Path(type_path) = ty
        && let Some(segment) = type_path.path.segments.last() {
            return match segment.ident.to_string().as_str() {
                "u8" | "u16" | "u32" | "u64" | "u128" | "usize" | "i8" | "i16" | "i32" | "i64"
                | "i128" | "isize" => "integer",
                "f32" | "f64" => "number",
                "bool" => "boolean",
                _ => "string",
            };
        }
    "string"
}

/// Whether a route path contains an axum `{*wildcard}` segment. Such paths
/// are not valid OpenAPI path templates, so the route is excluded from the spec.
fn is_wildcard_path(path: &str) -> bool {
    path.contains("{*")
}

/// The success-response classification of a route for `RouteInfo`.
struct ResponseInfo {
    /// Expression of type `Option<Vec<ResponseContent>>`: `Some(contents)`
    /// when the return type implements `ResponseBodySchema` (an empty vec is
    /// an intentional no-body return), `None` when it is unmapped.
    probe: TokenStream,
    /// The readable type name reported as `response_unmapped` when the probe
    /// yields `None`.
    unmapped: Option<String>,
}

/// Classify the route's successful response.
///
/// * `#[returns(T)]`: `T` is probed for `ResponseBodySchema`, then `Json<T>`
///   is — so `#[returns(User)]` on an `impl IntoResponse` handler documents
///   `application/json` with `User`'s schema when `User: JsonSchema`.
/// * No return type → no body.
/// * `impl Trait` → unmapped (nothing to probe).
/// * Otherwise the return type (its `Result<T, E>` unwrapped for the warning
///   name; the probe works on the full type since `Result<T, E>` delegates to
///   `T`) is probed. A type containing `impl Trait` (`Sse<impl Stream<..>>`)
///   cannot be named in a turbofish: `Sse<..>` documents an event stream, any
///   other such type is unmapped.
fn response_info(rm: &crate::model::types::RouteMethod) -> ResponseInfo {
    let krate = r2e_core_path();
    if let Some(returns_ty) = &rm.member.decorators.returns_type {
        let direct = response_probe_tokens(returns_ty);
        let json_ty: syn::Type = syn::parse_quote!(#krate::http::Json<#returns_ty>);
        let as_json = response_probe_tokens(&json_ty);
        return ResponseInfo {
            probe: quote! { #direct.or_else(|| #as_json) },
            unmapped: Some(readable_type(returns_ty)),
        };
    }
    let ret_ty = match &rm.member.fn_item.sig.output {
        syn::ReturnType::Default => {
            return ResponseInfo {
                probe: quote! { Some(Vec::new()) },
                unmapped: None,
            }
        }
        syn::ReturnType::Type(_, ty) => ty.as_ref(),
    };
    if matches!(ret_ty, syn::Type::ImplTrait(_)) {
        return ResponseInfo {
            probe: quote! { None },
            unmapped: Some(readable_type(ret_ty)),
        };
    }
    let unwrapped = unwrap_result_type(ret_ty);
    if contains_impl_trait(&quote!(#unwrapped)) {
        if type_last_segment_is(unwrapped, "Sse") {
            return ResponseInfo {
                probe: quote! { Some(vec![#krate::di::meta::ResponseContent::event_stream(None)]) },
                unmapped: None,
            };
        }
        return ResponseInfo {
            probe: quote! { None },
            unmapped: Some(readable_type(unwrapped)),
        };
    }
    ResponseInfo {
        probe: response_probe_tokens(ret_ty),
        unmapped: Some(readable_type(unwrapped)),
    }
}

/// An autoref-specialization probe of `ty` for `ResponseBodySchema`:
/// `Some(T::response_contents())` when implemented, `None` otherwise.
fn response_probe_tokens(ty: &syn::Type) -> TokenStream {
    metadata_probe(ty, "response")
}

/// Render a `syn::Type` as a readable Rust type name for warning messages,
/// collapsing the spaces `quote!` inserts around `<`, `>`, `,`, and `::`.
fn readable_type(ty: &syn::Type) -> String {
    quote!(#ty)
        .to_string()
        .replace(" <", "<")
        .replace("< ", "<")
        .replace(" >", ">")
        .replace("> ", ">")
        .replace(" ,", ",")
        .replace(" ::", "::")
        .replace(":: ", "::")
}

fn contains_impl_trait(tokens: &TokenStream) -> bool {
    tokens.clone().into_iter().any(|tt| match tt {
        proc_macro2::TokenTree::Ident(ident) => ident == "impl",
        proc_macro2::TokenTree::Group(group) => contains_impl_trait(&group.stream()),
        _ => false,
    })
}

/// The request-body classification of a route.
struct BodyInfo {
    /// The body extractor type (its `Option<..>` unwrapped), probed for
    /// `RequestBodySchema` at runtime. `None` when no parameter reads the body.
    ty: Option<syn::Type>,
    /// `false` for an `Option<..>`-wrapped extractor.
    required: bool,
}

impl BodyInfo {
    const NONE: Self = Self { ty: None, required: true };

    /// `Some("<readable type>")` token when a body-position parameter exists,
    /// reported as `request_body_unmapped` if its probe yields `None`.
    ///
    /// A `#[derive(Params)]` struct sits in body position whenever it is the
    /// last extracted parameter, but it is a `FromRequestParts` extractor
    /// (path + query) that never reads the body, and its fields are already
    /// published as parameters. The type name cannot tell it apart, so the
    /// token is gated by an autoref probe for `ParamsMetadata` (which the
    /// derive implements): `None` for a Params struct (#1170).
    fn unmapped_token(&self) -> TokenStream {
        match &self.ty {
            Some(ty) => {
                let name = readable_type(ty);
                let is_params = metadata_probe(ty, "is_params");
                quote! {
                    if #is_params { None } else { Some(#name.to_string()) }
                }
            }
            None => quote! { None },
        }
    }

    /// The `__body` binding: an autoref probe of the body type for
    /// `RequestBodySchema` — `Some(..)` when the type implements it (the
    /// framework's `Json`, `Bytes`, `String`, `Form`, `Multipart`,
    /// `TypedMultipart` and any custom extractor), `None` otherwise.
    fn probe_expr(&self) -> TokenStream {
        match &self.ty {
            Some(ty) => metadata_probe(ty, "body"),
            None => quote! { None },
        }
    }
}

/// Classify the route's request body: the last extracted parameter when the
/// entry function reads it through `FromRequest` — it is the only one that can
/// be a body extractor. `Option<X>` unwraps to `X` with `required: false`.
/// Parameter types that never read the body are skipped so the generated
/// metadata stays free of pointless probes; `Form<T>` on GET reads the query
/// string, not the body.
fn extract_body_info(
    extracted: &[syn::PatType],
    last_consumes_body: bool,
    method: &crate::model::route::HttpMethod,
) -> BodyInfo {
    if !last_consumes_body {
        return BodyInfo::NONE;
    }
    let Some(last) = extracted.last() else {
        return BodyInfo::NONE;
    };
    let (ty, required) = match unwrap_option_type(&last.ty) {
        Some(inner) => (inner.clone(), false),
        None => ((*last.ty).clone(), true),
    };
    if is_known_non_body_type(&ty) {
        return BodyInfo::NONE;
    }
    if type_last_segment_is(&ty, "Form") && matches!(method, crate::model::route::HttpMethod::Get) {
        return BodyInfo::NONE;
    }
    BodyInfo {
        ty: Some(ty),
        required,
    }
}

/// Parameter types that never read the body.
fn is_known_non_body_type(ty: &syn::Type) -> bool {
    if let syn::Type::Path(type_path) = ty
        && let Some(segment) = type_path.path.segments.last() {
            return matches!(
                segment.ident.to_string().as_str(),
                "Path" | "Query" | "HeaderMap" | "Method" | "Uri" | "Version" | "Extension"
                    | "ConnectInfo" | "State"
            );
        }
    matches!(ty, syn::Type::Reference(_))
}

/// Generate the off-request (transverse) wiring for a controller core.
///
/// Emits, at module scope, the decorator sets + container + `BeanDecoFill` for
/// intercepted `#[scheduled]`/`#[consumer]` methods, plus the `ScheduledSource`
/// / `EventSubscriber` impls (for `Arc<Core>` — cores live behind one `Arc` and
/// may not be `Clone`, so the task/consumer closures clone the `Arc`) and the
/// `PostConstruct` impl (for the core). Also returns the `Controller` method
/// overrides (`register_consumers`, `scheduled_tasks_boxed`, `fill_decos`,
/// `post_construct`) that delegate to those impls — each emitted only when the
/// controller actually has the relevant methods, so the trait defaults apply
/// otherwise.
///
/// The container + slot are the same `sched_container_ident` /
/// `sched_field_ident` the dispatch wrappers in `wrapping.rs` read, so direct
/// in-code calls run the chain too.

pub(super) fn generate_sse_route_metadata(
    def: &RoutesImplDef,
    name: &syn::Ident,
    meta_mod: &syn::Ident,
) -> Vec<TokenStream> {
    let krate = r2e_core_path();
    def.sse_methods
        .iter()
        .map(|sm| {
            let roles = streaming_effective_roles(def, &sm.member.decorators);
            // The same params the SSE entry fn extracts (its last may read
            // the body) — see `handlers::RequestParams`.
            let request = handlers::RequestParams::sse(sm);
            let extracted = request.owned();
            let body = extract_body_info(
                &extracted,
                request.last_consumes_body,
                &crate::model::route::HttpMethod::Get,
            );
            let kinds = static_rejection_kinds(
                def,
                &sm.member.decorators,
                sm.member.identity_param.as_ref(),
                !roles.is_empty(),
                &extracted,
                request.last_consumes_body,
                &crate::model::route::HttpMethod::Get,
            );
            emit_streaming_route_info(
                name,
                meta_mod,
                &sm.path,
                &sm.member.fn_item.sig,
                &roles,
                &kinds,
                &extracted,
                body.probe_expr(),
                body.required,
                body.unmapped_token(),
                quote! { vec![#krate::di::meta::ResponseContent::event_stream(None)] },
                sm.member.decorators.anonymous,
                &sm.member.fn_item.attrs,
                None,
                "SSE stream",
                // The same projection the entry fn renders with.
                handlers::Projection::for_sse(&sm.member.fn_item.sig).schema_expr(&krate),
            )
        })
        .collect()
}

pub(super) fn generate_ws_route_metadata(
    def: &RoutesImplDef,
    name: &syn::Ident,
    meta_mod: &syn::Ident,
) -> Vec<TokenStream> {
    def.ws_methods
        .iter()
        .map(|wm| {
            let roles = streaming_effective_roles(def, &wm.member.decorators);
            // The same params the WS entry fn extracts (none reads the body).
            let request = handlers::RequestParams::ws(wm);
            let extracted = request.owned();
            let kinds = static_rejection_kinds(
                def,
                &wm.member.decorators,
                wm.member.identity_param.as_ref(),
                !roles.is_empty(),
                &extracted,
                request.last_consumes_body,
                &crate::model::route::HttpMethod::Get,
            );
            emit_streaming_route_info(
                name,
                meta_mod,
                &wm.path,
                &wm.member.fn_item.sig,
                &roles,
                &kinds,
                &extracted,
                quote! { None },
                true,
                quote! { None },
                quote! { Vec::new() },
                wm.member.decorators.anonymous,
                &wm.member.fn_item.attrs,
                // The socket itself comes from the upgrade, not from an
                // extractor — it is not a documentable parameter.
                wm.ws_param.as_ref().map(|p| p.index),
                "WebSocket endpoint",
                quote! { None },
            )
        })
        .collect()
}

/// Effective (method + controller) role strings for a streaming route's
/// metadata. Controller-level decorators apply on the same rule as routes:
/// every non-`#[anonymous]` endpoint (anonymous opts out of the controller's
/// post-auth checks).
fn streaming_effective_roles(
    def: &RoutesImplDef,
    decorators: &crate::model::types::MethodDecorators,
) -> Vec<String> {
    let ctrl = &def.controller_decorators;
    let mut roles: Vec<String> = decorators
        .roles
        .iter()
        .chain(decorators.all_roles.iter())
        .cloned()
        .collect();
    if !decorators.anonymous {
        roles.extend(ctrl.roles.iter().chain(ctrl.all_roles.iter()).cloned());
    }
    roles
}

/// Emit a `RouteInfo` literal for SSE / WS routes.
///
/// Both emit a `GET` with empty body/response and a 200 status; they differ
/// only in the fallback summary and in which parameter the socket occupies.
/// Keeping this in one place makes adding a new streaming route kind (or a new
/// `RouteInfo` field) a single-edit affair.
///
/// Summary and description come from the method's doc comment, exactly as for
/// a verb route (`generate_route_metadata`), so moving a documented `#[get]`
/// to `#[sse]` keeps its OpenAPI prose. `fallback_summary` — "SSE stream" /
/// "WebSocket endpoint" — only applies to an undocumented method.
///
/// Parameters go through the same `params_expr` as a verb route: a streaming
/// method extracts `Path<T>` / `#[derive(Params)]` arguments like any other
/// handler, so it documents them the same way. `ws_param` is the index of the
/// socket parameter, excluded from that list.
///
/// `static_kinds` are the macro-time rejection kinds, computed over the same
/// extracted parameters as the entry fn (`handlers::RequestParams`);
/// `extracted` feeds the runtime garde probes and `body_probe` a custom body
/// extractor's declared kinds (SSE only — a WS endpoint reads no body), so a
/// `Query<T>` or a validated parameter is documented exactly as on a verb
/// route. `error_schema` is the caller's: `None` (application projection)
/// for a WS endpoint and an `#[sse]` returning a bare stream, the probed
/// envelope for an `#[sse]` returning `Result<S, E>`.
#[allow(clippy::too_many_arguments)]
fn emit_streaming_route_info(
    controller_name: &syn::Ident,
    meta_mod: &syn::Ident,
    path: &str,
    sig: &syn::Signature,
    roles: &[String],
    static_kinds: &[&str],
    extracted: &[syn::PatType],
    body_probe: TokenStream,
    body_required: bool,
    body_unmapped: TokenStream,
    response_contents: TokenStream,
    anonymous: bool,
    attrs: &[syn::Attribute],
    ws_param: Option<usize>,
    fallback_summary: &str,
    error_schema: TokenStream,
) -> TokenStream {
    let krate = r2e_core_path();
    let op_id = format!("{}_{}", controller_name, sig.ident);
    let params_expr = params_expr(sig, ws_param, &krate);
    let roles_tokens: Vec<_> = roles.iter().map(|r| quote! { #r.to_string() }).collect();
    let kinds_expr = rejection_kinds_expr(static_kinds, anonymous, extracted, meta_mod);

    let (doc_summary, doc_description) = crate::extract::route::extract_doc_comments(attrs);
    let summary = doc_summary.unwrap_or_else(|| fallback_summary.to_string());
    let description_token = match doc_description {
        Some(d) => quote! { Some(#d.to_string()) },
        None => quote! { None },
    };

    quote! {
        {
            let __path = #krate::di::meta::codegen::route_path(#meta_mod::PATH_PREFIX, #path);
            let __params = #params_expr;
            let __body: Option<#krate::di::meta::__BodyProbeResult> = #body_probe;
            let __kinds: Vec<#krate::RejectionKind> = #kinds_expr;
            #krate::di::meta::RouteInfo {
                path: __path,
                method: "GET".to_string(),
                operation_id: #op_id.to_string(),
                summary: Some(#summary.to_string()),
                description: #description_token,
                request_body_unmapped: if __body.is_none() { #body_unmapped } else { None },
                request_body: #krate::di::meta::codegen::request_body(__body, #body_required),
                response_status: 200,
                response_unmapped: None,
                response_contents: #response_contents,
                params: __params,
                roles: vec![#(#roles_tokens),*],
                tag: Some(#meta_mod::OPENAPI_TAG.to_string()),
                deprecated: false,
                rejection_kinds: __kinds,
                error_schema: #error_schema,
            }
        }
    }
}

