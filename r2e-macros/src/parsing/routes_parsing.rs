use crate::extract::*;
use crate::model::types::*;
use crate::parsing::member::{
    parse_decorators, parse_member, reject_self_in_route_signature, MemberDef, MemberRules,
};

/// Parsed representation of a `#[routes] impl Name { ... }` block.
pub struct RoutesImplDef {
    pub controller_name: syn::Ident,
    /// Controller-level decorators from the impl-block attrs, parsed through
    /// the same plugin registry as method attrs (so ordering — roles-derived
    /// guards first in `guard_fns` — is shared by construction). Only the
    /// families with a controller-level meaning can be non-empty
    /// (`intercept_fns`, `guard_fns`, `pre_auth_guard_fns`, `roles`,
    /// `all_roles`); everything else is rejected up front by
    /// `reject_unsupported_impl_attrs`.
    ///
    /// Semantics: the sites are built ONCE per controller into a shared set
    /// and applied before each route's own decorators. Guard checks run with
    /// `method_name: "*"` in their context, so stateful guards (e.g.
    /// `RateLimit`) share one bucket across the controller. `#[anonymous]`
    /// routes skip the post-auth `guard_fns` (identity-dependent) but keep
    /// `pre_auth_guard_fns` and `intercept_fns`.
    pub controller_decorators: MethodDecorators,
    pub route_methods: Vec<RouteMethod>,
    pub sse_methods: Vec<SseMethod>,
    pub ws_methods: Vec<WsMethod>,
    pub consumer_methods: Vec<ConsumerMethod>,
    pub scheduled_methods: Vec<ScheduledMethod>,
    pub async_exec_methods: Vec<AsyncExecMethod>,
    /// `#[post_construct]` lifecycle methods (bodies stay on the core impl,
    /// recorded here to drive the `PostConstruct` impl codegen).
    pub post_construct_methods: Vec<crate::extract::lifecycle::PostConstructMethod>,
    /// `#[pre_destroy]` disposal methods (bodies stay on the core impl,
    /// recorded here to drive the `Controller::pre_destroy` override codegen).
    pub pre_destroy_methods: Vec<crate::extract::lifecycle::PreDestroyMethod>,
    /// `#[on_start]` startup observers (bodies stay on the core impl, recorded
    /// here to drive the `Controller::on_start` override codegen).
    pub on_start_methods: Vec<crate::extract::lifecycle::OnStartMethod>,
    /// `#[request_helper]` methods — emitted verbatim on the request façade
    /// (`impl __R2eRequest_<Name>`), so they can read the request-scoped identity
    /// / `#[inject(request)]` fields directly and reach core fields via `Deref`.
    pub request_helper_methods: Vec<syn::ImplItemFn>,
    pub other_methods: Vec<syn::ImplItemFn>,
    /// Everything the user wrote on the `impl` block that `#[routes]` does not
    /// consume — `#[allow]`/`#[deny]`, `#[rustfmt::skip]`, doc comments, third
    /// party inert attributes. The macro emits two brand-new impl blocks, so
    /// anything not carried over here is silently lost (task #985).
    pub impl_attrs: Vec<syn::Attribute>,
    /// Non-`fn` items of the `impl` block — associated `const`s and `type`s.
    /// They used to be swallowed by the classification loop, which turned
    /// `Self::PAGE_SIZE` into a bewildering E0599 (task #985).
    pub other_items: Vec<syn::ImplItem>,
}

/// Validate `#[anonymous]` against the rest of the method's surface.
///
/// Anonymous routes skip the struct identity: combining the marker with role
/// checks or a *required* identity parameter is contradictory, so reject those
/// with a targeted error. An **optional** identity parameter is allowed — it
/// never rejects the request, so it composes with "public" to express an
/// adaptive route (personalized when a valid credential is present).
/// (The "controller has no struct identity at all" case cannot be seen from
/// `#[routes]` — that one is a const-assert on `HAS_STRUCT_IDENTITY`, emitted
/// in codegen.)
fn validate_anonymous(member: &MemberDef) -> syn::Result<()> {
    let (decorators, identity_param, method) =
        (&member.decorators, &member.identity_param, &member.fn_item);
    if !decorators.anonymous {
        return Ok(());
    }
    if identity_param.as_ref().is_some_and(|p| !p.is_optional) {
        return Err(syn::Error::new(
            method.sig.ident.span(),
            "#[anonymous] cannot be combined with a required #[inject(identity)] parameter\n\n\
             The marker opts this route out of authentication; a required identity \
             parameter reintroduces it. Drop one of the two — or make the parameter \
             `Option<T>` for a public route that adapts to auth presence.",
        ));
    }
    if !decorators.roles.is_empty() || !decorators.all_roles.is_empty() {
        return Err(syn::Error::new(
            method.sig.ident.span(),
            "#[anonymous] cannot be combined with #[roles]/#[all_roles]\n\n\
             Role checks need an authenticated identity; an anonymous route has none.",
        ));
    }
    Ok(())
}

/// Strip the `#[raw]` no-op marker from handler params.
fn strip_raw_markers(method: &mut syn::ImplItemFn) {
    for arg in method.sig.inputs.iter_mut() {
        if let syn::FnArg::Typed(pat_type) = arg {
            pat_type.attrs.retain(|a| !a.path().is_ident("raw"));
        }
    }
}

/// Check if a type is a WS type (WsStream or WebSocket) by inspecting the last path segment.
fn is_ws_type(ty: &syn::Type) -> bool {
    if let syn::Type::Path(type_path) = ty {
        type_path
            .path
            .segments
            .last()
            .is_some_and(|s| s.ident == "WsStream" || s.ident == "WebSocket")
    } else {
        false
    }
}

/// Detect WsStream/WebSocket parameter in a method signature.
fn find_ws_param(method: &syn::ImplItemFn) -> syn::Result<Option<WsParam>> {
    let mut ws_param = None;
    let mut idx = 0;
    for arg in method.sig.inputs.iter() {
        if let syn::FnArg::Typed(pt) = arg {
            if is_ws_type(&pt.ty) {
                if ws_param.is_some() {
                    return Err(syn::Error::new_spanned(
                        pt,
                        "only one WsStream/WebSocket parameter allowed",
                    ));
                }
                let is_ws_stream = if let syn::Type::Path(type_path) = &*pt.ty {
                    type_path
                        .path
                        .segments
                        .last()
                        .is_some_and(|s| s.ident == "WsStream")
                } else {
                    false
                };
                ws_param = Some(WsParam {
                    index: idx,
                    is_ws_stream,
                });
            }
            idx += 1;
        }
    }
    Ok(ws_param)
}

/// Classify a `#[request_helper]` method.
///
/// The marked method is emitted verbatim on the request façade
/// (`impl __R2eRequest_<Name>`), alongside routes, so it can read the identity /
/// `#[inject(request)]` fields directly. Being a plain helper it must not double
/// as a route or any transverse/lifecycle marker, and it has no dispatch wrapper
/// to run an interceptor chain. Like route methods it runs on the façade, so
/// `Self` in its signature is rejected. `Ok(None)` when the method does not
/// carry the marker (the caller falls through to the next classification arm).
///
/// Returns the marker-stripped attributes when the method carried
/// `#[request_helper]` (the caller installs them and moves the method to
/// `request_helper_methods`).
fn classify_request_helper(
    sig: &syn::Signature,
    all_attrs: &[syn::Attribute],
) -> syn::Result<Option<Vec<syn::Attribute>>> {
    if !all_attrs
        .iter()
        .any(|a| a.path().is_ident("request_helper"))
    {
        return Ok(None);
    }
    let conflict = [
        (
            "a route verb (#[get], #[post], ...)",
            extract_route_kind(all_attrs)?.is_some(),
        ),
        ("#[sse]", extract_sse_attr(all_attrs)?.is_some()),
        ("#[ws]", extract_ws_attr(all_attrs)?.is_some()),
        ("#[consumer]", extract_consumer(all_attrs)?.is_some()),
        ("#[scheduled]", extract_scheduled(all_attrs)?.is_some()),
        ("#[async_exec]", extract_async_exec(all_attrs)?.is_some()),
        (
            "#[post_construct]",
            all_attrs
                .iter()
                .any(|a| a.path().is_ident("post_construct")),
        ),
        (
            "#[pre_destroy]",
            all_attrs.iter().any(|a| a.path().is_ident("pre_destroy")),
        ),
        (
            "#[on_start]",
            all_attrs.iter().any(|a| a.path().is_ident("on_start")),
        ),
        (
            "#[anonymous]",
            all_attrs.iter().any(|a| a.path().is_ident("anonymous")),
        ),
    ]
    .into_iter()
    .find_map(|(name, present)| present.then_some(name));
    if let Some(name) = conflict {
        return Err(syn::Error::new(
            sig.ident.span(),
            format!(
                "#[request_helper] cannot be combined with {name} on the same method — a request \
                 helper is a plain method emitted on the request façade, not a route or an \
                 off-request wiring hook"
            ),
        ));
    }
    if all_attrs.iter().any(|a| a.path().is_ident("intercept")) {
        return Err(syn::Error::new(
            sig.ident.span(),
            "#[intercept] on a #[request_helper] method is not supported — a plain helper has no \
             dispatch wrapper to run the interceptor chain",
        ));
    }
    // Runs on the façade, where `Self` no longer names the controller.
    reject_self_in_route_signature(sig, "request helper")?;
    Ok(Some(
        all_attrs
            .iter()
            .filter(|a| !a.path().is_ident("request_helper"))
            .cloned()
            .collect(),
    ))
}

/// Shared classifier for the two plain lifecycle hooks on a controller impl
/// (`#[post_construct]` and `#[pre_destroy]`). Both are `&self` bodies that stay
/// on the core impl, reject `#[intercept]`, and cannot double as a route or any
/// transverse marker — *including the other lifecycle hooks*. Checking `others`
/// here (rather than only in whichever arm happens to run first) keeps the
/// conflict sets symmetric by construction, independent of arm order.
///
/// Returns the marker-stripped attributes when the method carried `marker` (the
/// caller installs them and moves the method to `other_methods`); `Ok(None)`
/// when the method did not carry `marker` so the caller falls through to the
/// next classification arm. `combined_msg`/`intercept_msg` stay per-marker so
/// each diagnostic names its own hook.
fn classify_lifecycle_hook(
    sig: &syn::Signature,
    all_attrs: &[syn::Attribute],
    marker: &str,
    others: &[&str],
    combined_msg: &str,
    intercept_msg: &str,
) -> syn::Result<Option<Vec<syn::Attribute>>> {
    if !all_attrs.iter().any(|a| a.path().is_ident(marker)) {
        return Ok(None);
    }
    let combined = extract_consumer(all_attrs)?.is_some()
        || extract_scheduled(all_attrs)?.is_some()
        || extract_sse_attr(all_attrs)?.is_some()
        || extract_ws_attr(all_attrs)?.is_some()
        || extract_async_exec(all_attrs)?.is_some()
        || extract_route_kind(all_attrs)?.is_some()
        || all_attrs
            .iter()
            .any(|a| others.iter().any(|o| a.path().is_ident(o)));
    if combined {
        return Err(syn::Error::new(sig.ident.span(), combined_msg));
    }
    if all_attrs.iter().any(|a| a.path().is_ident("intercept")) {
        return Err(syn::Error::new(sig.ident.span(), intercept_msg));
    }
    // Strip the marker; the body is emitted on the core impl.
    Ok(Some(
        all_attrs
            .iter()
            .filter(|a| !a.path().is_ident(marker))
            .cloned()
            .collect(),
    ))
}

/// Reject route-family attributes that have no controller-level meaning on a
/// `#[routes]` impl block. Anything not in the supported set (`#[intercept]`,
/// `#[guard]`, `#[pre_guard]`, `#[roles]`, `#[all_roles]`, `#[middleware]`,
/// `#[layer]`) must be a targeted
/// compile error, never a silent no-op (same policy as the bean-side
/// `reject_stray_intercepts`).
fn reject_unsupported_impl_attrs(attrs: &[syn::Attribute]) -> syn::Result<()> {
    const UNSUPPORTED: &[&str] = &[
        "anonymous",
        "status",
        "returns",
        "consumer",
        "scheduled",
        "async_exec",
        "post_construct",
        "pre_destroy",
        "on_start",
        "request_helper",
    ];
    for attr in attrs {
        let name = if is_route_attr(attr)
            || is_fallback_attr(attr)
            || is_sse_attr(attr)
            || is_ws_attr(attr)
        {
            attr.path().get_ident().map(|i| i.to_string())
        } else {
            UNSUPPORTED
                .iter()
                .find(|n| attr.path().is_ident(n))
                .map(|n| n.to_string())
        };
        if let Some(name) = name {
            return Err(syn::Error::new_spanned(
                attr,
                format!(
                    "#[{name}] is not supported on a #[routes] impl block — controller-level \
                     decorators are #[intercept], #[guard], #[pre_guard], #[roles], \
                     #[all_roles], #[middleware], and #[layer]; place #[{name}] on individual \
                     methods instead"
                ),
            ));
        }
    }
    Ok(())
}

/// Attributes that survive onto the impl blocks `#[routes]` synthesizes must be
/// **inert and idempotent**, because there are two of them.
///
/// `#[routes]` replaces the one `impl` the user wrote with two — route methods
/// on the request façade, everything else on the controller core — so an
/// attribute written on it has to reach both or a lint allow would only cover
/// half the methods. That is fine for a lint/doc attribute and wrong for an
/// attribute macro: a procedural attribute placed *after* `#[routes]` would run
/// once per synthesized impl, duplicating whatever items it emits and handing
/// the second copy a hidden façade impl it never expected. Duplicating an
/// expansion is worse than dropping it, so anything outside the inert set is a
/// targeted error pointing at the one position where it runs exactly once:
/// above `#[routes]` (task #985).
///
/// Tool attributes (`#[rustfmt::skip]`, `#[clippy::…]`) are inert by
/// construction and pass. `#[cfg_attr]` passes because its whole point here is a
/// conditional lint allow — its payload inherits the same rule, which the
/// doc/CHANGELOG states.
fn reject_non_inert_impl_attrs(attrs: &[syn::Attribute]) -> syn::Result<()> {
    const INERT: &[&str] = &[
        "doc",
        "allow",
        "expect",
        "warn",
        "deny",
        "forbid",
        "deprecated",
        "cfg",
        "cfg_attr",
        "automatically_derived",
    ];
    const TOOLS: &[&str] = &["rustfmt", "clippy", "rust_analyzer"];

    for attr in attrs {
        let path = attr.path();
        if path.segments.len() > 1 {
            let first = &path.segments[0].ident;
            if TOOLS.iter().any(|t| first == t) {
                continue;
            }
        } else if let Some(ident) = path.get_ident()
            && INERT.iter().any(|n| ident == n)
        {
            continue;
        }
        let name = quote::ToTokens::to_token_stream(path).to_string();
        return Err(syn::Error::new_spanned(
            attr,
            format!(
                "#[{name}] is not supported below #[routes] on a controller impl block\n\n\
                 #[routes] replaces this `impl` with TWO synthesized ones (routes on the \
                 request façade, everything else on the controller core), so an attribute \
                 written here is applied to both — which duplicates an attribute macro's \
                 expansion instead of preserving it. Only inert attributes (doc comments, \
                 #[allow]/#[warn]/#[deny]/#[expect]/#[forbid], #[deprecated], #[cfg], \
                 #[cfg_attr], tool attributes) may sit here.\n\n\
                 \x20 hint: move #[{name}] ABOVE #[routes], where it runs exactly once on \
                 the impl block you wrote"
            ),
        ));
    }
    Ok(())
}

pub fn parse(item: syn::ItemImpl) -> syn::Result<RoutesImplDef> {
    // Extract controller name from self type
    let controller_name = match *item.self_ty {
        syn::Type::Path(ref type_path) => type_path
            .path
            .segments
            .last()
            .ok_or_else(|| syn::Error::new_spanned(&item.self_ty, "expected type name"))?
            .ident
            .clone(),
        _ => {
            return Err(syn::Error::new_spanned(
                &item.self_ty,
                "expected a type path",
            ))
        }
    };

    // Controller-level decorators on the impl block. Only the guard family,
    // #[intercept], #[middleware] and #[layer] are supported there — anything else from the route family is
    // rejected up front so it can never silently no-op. The scan runs first, so
    // the parsed struct's unsupported families are empty by construction.
    reject_unsupported_impl_attrs(&item.attrs)?;
    let rules = MemberRules::http();
    let controller_decorators = parse_decorators(&item.attrs, &rules)?;
    // Everything the decorator families did NOT claim belongs to the user and
    // must reach the emitted impl blocks.
    let impl_attrs = crate::extract::plugins::strip_known_attrs(item.attrs.clone());
    reject_non_inert_impl_attrs(&impl_attrs)?;

    // Scan `#[post_construct]` methods up front (the shared bean-side scan
    // validates `&self` / no extra params). Their bodies still flow to the core
    // impl below; this drives the generated `PostConstruct` impl. Done before
    // the `item.items` loop, whose `other_methods` catch-all would otherwise
    // swallow them silently.
    let post_construct_methods = crate::extract::lifecycle::scan_post_construct_methods(&item)?;
    let pre_destroy_methods = crate::extract::lifecycle::scan_pre_destroy_methods(&item)?;
    let on_start_methods = crate::extract::lifecycle::scan_on_start_methods(&item)?;

    // Classify methods
    let mut route_methods = Vec::new();
    let mut sse_methods = Vec::new();
    let mut ws_methods = Vec::new();
    let mut consumer_methods = Vec::new();
    let mut scheduled_methods = Vec::new();
    let mut async_exec_methods = Vec::new();
    let mut request_helper_methods = Vec::new();
    let mut other_methods = Vec::new();
    let mut other_items: Vec<syn::ImplItem> = Vec::new();

    for impl_item in item.items {
        // Keeping this as a match avoids reindenting the large classification
        // pipeline while making the intentionally ignored item kinds explicit.
        #[allow(clippy::single_match)]
        match impl_item {
            syn::ImplItem::Fn(mut method) => {
                let all_attrs = std::mem::take(&mut method.attrs);

                // `#[request_helper]` — a plain helper deliberately moved onto
                // the request façade so it can read the identity /
                // `#[inject(request)]` fields. Classified FIRST so any
                // conflicting marker yields a targeted request-helper error from
                // this arm (the later route/transverse/lifecycle arms never see
                // — and so never silently strip or retain — the marker).
                if let Some(attrs) = classify_request_helper(&method.sig, &all_attrs)? {
                    method.attrs = attrs;
                    request_helper_methods.push(method);
                    continue;
                }

                // `#[post_construct]` — a plain lifecycle hook. Its body stays on
                // the core impl (recorded in `post_construct_methods` above); it
                // cannot be combined with a route/transverse marker (including
                // `#[pre_destroy]`), and being a plain method it takes no
                // `#[intercept]`. Shared with the `#[pre_destroy]` arm below via
                // `classify_lifecycle_hook`.
                if let Some(attrs) = classify_lifecycle_hook(
                    &method.sig,
                    &all_attrs,
                    "post_construct",
                    &["pre_destroy", "on_start"],
                    "#[post_construct] cannot be combined with a route, #[scheduled], \
                     #[consumer], #[sse], #[ws], #[async_exec], #[pre_destroy], or \
                     #[on_start] on the same method — it is a plain lifecycle hook that \
                     runs once after the graph resolves",
                    "#[intercept] on a #[post_construct] method is not supported — a plain \
                     lifecycle hook has no dispatch wrapper to run the interceptor chain",
                )? {
                    method.attrs = attrs;
                    other_methods.push(method);
                    continue;
                }

                // `#[pre_destroy]` — a plain disposal hook, symmetric to
                // post_construct. Same combination/param rules; runs at shutdown.
                if let Some(attrs) = classify_lifecycle_hook(
                    &method.sig,
                    &all_attrs,
                    "pre_destroy",
                    &["post_construct", "on_start"],
                    "#[pre_destroy] cannot be combined with a route, #[scheduled], \
                     #[consumer], #[sse], #[ws], #[async_exec], #[post_construct], or \
                     #[on_start] on the same method — it is a plain disposal hook that \
                     runs once at shutdown",
                    "#[intercept] on a #[pre_destroy] method is not supported — a plain \
                     lifecycle hook has no dispatch wrapper to run the interceptor chain",
                )? {
                    method.attrs = attrs;
                    other_methods.push(method);
                    continue;
                }

                // `#[on_start]` — a plain startup observer. Same combination /
                // param rules as the two hooks above; it runs at boot, once the
                // whole graph and every controller core exist.
                if let Some(attrs) = classify_lifecycle_hook(
                    &method.sig,
                    &all_attrs,
                    "on_start",
                    &["post_construct", "pre_destroy"],
                    "#[on_start] cannot be combined with a route, #[scheduled], \
                     #[consumer], #[sse], #[ws], #[async_exec], #[post_construct], or \
                     #[pre_destroy] on the same method — it is a plain startup observer \
                     that runs once at boot",
                    "#[intercept] on a #[on_start] method is not supported — a plain \
                     lifecycle hook has no dispatch wrapper to run the interceptor chain",
                )? {
                    method.attrs = attrs;
                    other_methods.push(method);
                    continue;
                }

                // `#[async_exec]` rewrites the method into a pool-submission
                // wrapper. It MUST be recognized before the consumer/scheduled/
                // route branches below — those would otherwise classify (and
                // silently drop the async_exec rewrite on) a method carrying
                // both markers: a route would 404, a scheduled/consumer would
                // keep async_exec as a retained no-op attr. All async_exec
                // validation (conflict matrix, intercept, asyncness, receiver)
                // lives in the shared validator so the bean and controller
                // hosts stay in lockstep.
                if let Some(cfg) = extract_async_exec(&all_attrs)? {
                    crate::extract::async_exec::validate_async_exec_method(
                        &all_attrs,
                        &method.sig,
                        crate::extract::async_exec::AsyncExecHost::Controller,
                    )?;
                    method.attrs = strip_async_exec_attrs(all_attrs);
                    async_exec_methods.push(AsyncExecMethod {
                        executor_field: cfg.executor_field,
                        fn_item: method,
                    });
                    continue;
                }

                if let Some(config) = extract_consumer(&all_attrs)? {
                    if extract_scheduled(&all_attrs)?.is_some() {
                        return Err(syn::Error::new_spanned(
                            &method.sig,
                            "#[scheduled] and #[consumer] cannot be combined on the same method",
                        ));
                    }
                    let event_param = method
                        .sig
                        .inputs
                        .iter()
                        .find_map(|arg| match arg {
                            syn::FnArg::Typed(pt) => Some(pt),
                            _ => None,
                        })
                        .ok_or_else(|| {
                            syn::Error::new(
                                method.sig.ident.span(),
                                "consumer method must have an event parameter typed as Arc<EventType>:\n\
                                 \n  #[consumer(bus = \"event_bus\")]\n\
                                 \n  async fn on_event(&self, event: Arc<MyEvent>) { }",
                            )
                        })?;
                    let event_type = extract_event_type_from_arc(&event_param.ty)?;
                    let kind = classify_consumer_return(&method.sig.output);

                    // A responder (non-`()` return) is point-to-point: exactly
                    // one handler replies. The fan-out subscriber options
                    // (`topic`/`deserializer`/`filter`/`retry`/`dlq`) have no
                    // meaning there — `respond` takes only the handler — so
                    // reject them rather than silently ignore.
                    if matches!(kind, ConsumerKind::Responder { .. }) {
                        let bad = [
                            ("topic", config.topic.is_some()),
                            ("deserializer", config.deserializer.is_some()),
                            ("filter", config.filter.is_some()),
                            ("retry", config.retry.is_some()),
                            ("dlq", config.dlq.is_some()),
                        ]
                        .into_iter()
                        .find_map(|(name, present)| present.then_some(name));
                        if let Some(bad) = bad {
                            return Err(syn::Error::new(
                                method.sig.ident.span(),
                                format!(
                                    "`{bad}` is a fan-out subscriber option and cannot be used on a \
                                     responder #[consumer] (a method with a non-`()` return type).\n\
                                     \nA responder is point-to-point (registered via `EventBus::respond`): \
                                     exactly one handler replies to each `request`, so `topic`, `deserializer`, \
                                     `filter`, `retry`, and `dlq` do not apply.\n\
                                     \n  - For request-reply, keep only `bus`: #[consumer(bus = \"event_bus\")] \
                                     async fn handle(&self, event: Arc<Req>) -> Resp\n\
                                     \n  - For fan-out with {bad}, return `()` (or `Result<(), E>`) instead."
                                ),
                            ));
                        }
                    }

                    // Method-level `#[intercept]` sites (controller-level ones
                    // are prepended at codegen). Strip both `#[consumer]` and
                    // `#[intercept]` off the emitted body — the dispatch wrapper
                    // (wrapping.rs) rebuilds the intercepted form when present.
                    let intercept_fns = extract_intercept_fns(&all_attrs)?;
                    method.attrs = strip_consumer_attrs(all_attrs)
                        .into_iter()
                        .filter(|a| !a.path().is_ident("intercept"))
                        .collect();
                    consumer_methods.push(ConsumerMethod {
                        bus_field: config.bus_field,
                        topic: config.topic,
                        deserializer: config.deserializer,
                        filter: config.filter,
                        retry: config.retry,
                        dlq: config.dlq,
                        event_type,
                        kind,
                        intercept_fns,
                        fn_item: method,
                    });
                } else if let Some(config) = extract_scheduled(&all_attrs)? {
                    let intercept_fns = extract_intercept_fns(&all_attrs)?;
                    let has_self = matches!(method.sig.inputs.first(), Some(syn::FnArg::Receiver(_)));
                    let has_extra_params = method
                        .sig
                        .inputs
                        .iter()
                        .any(|arg| matches!(arg, syn::FnArg::Typed(_)));
                    if !has_self {
                        return Err(syn::Error::new(
                            method.sig.ident.span(),
                            "scheduled methods must take `&self`",
                        ));
                    }
                    if has_extra_params {
                        return Err(syn::Error::new(
                            method.sig.ident.span(),
                            "scheduled methods cannot have parameters other than &self — \
                             there is no HTTP request context. Use #[inject] struct fields for dependencies.",
                        ));
                    }
                    method.attrs = strip_scheduled_attrs(all_attrs);
                    scheduled_methods.push(ScheduledMethod {
                        config,
                        intercept_fns,
                        fn_item: method,
                    });
                } else if let Some((sse_path, keep_alive)) = extract_sse_attr(&all_attrs)? {
                    method.attrs = all_attrs;
                    let mut member = parse_member(method, &rules)?;
                    validate_anonymous(&member)?;
                    strip_raw_markers(&mut member.fn_item);
                    sse_methods.push(SseMethod {
                        path: sse_path,
                        keep_alive,
                        member,
                    });
                } else if let Some(ws_attr) = extract_ws_attr(&all_attrs)? {
                    method.attrs = all_attrs;
                    let mut member = parse_member(method, &rules)?;
                    validate_anonymous(&member)?;
                    let ws_param = find_ws_param(&member.fn_item)?;
                    strip_raw_markers(&mut member.fn_item);
                    ws_methods.push(WsMethod {
                        path: ws_attr.path,
                        protocols: ws_attr.protocols,
                        max_message_size: ws_attr.max_message_size,
                        max_frame_size: ws_attr.max_frame_size,
                        member,
                        ws_param,
                    });
                } else if let Some(route_kind) = extract_route_kind(&all_attrs)? {
                    method.attrs = all_attrs;
                    let mut member = parse_member(method, &rules)?;
                    let decorators = &member.decorators;

                    // #[middleware]/#[layer]/#[pre_guard] attach to a
                    // `.route(path, method_router)` registration; a fallback is
                    // registered via `Routes::fallback(handler)`, which takes
                    // no layers. #[guard] and #[intercept] run inside the
                    // generated handler and work as usual.
                    if route_kind.is_fallback
                        && (!decorators.pre_auth_guard_fns.is_empty()
                            || !decorators.middleware_fns.is_empty()
                            || !decorators.layer_exprs.is_empty())
                    {
                        return Err(syn::Error::new(
                            member.name.span(),
                            "#[pre_guard], #[middleware], and #[layer] are not supported on \
                                 #[fallback] routes — use #[guard]/#[intercept] (which run inside \
                                 the handler) or do the work in the handler body",
                        ));
                    }
                    validate_anonymous(&member)?;

                    // Detect #[managed] on handler params
                    let managed_params = extract_managed_params(&mut member.fn_item)?;
                    strip_raw_markers(&mut member.fn_item);

                    route_methods.push(RouteMethod {
                        method: route_kind.method,
                        path: route_kind.path,
                        member,
                        managed_params,
                        is_fallback: route_kind.is_fallback,
                    });
                } else {
                    // A plain (non-route, non-transverse) method has no dispatch
                    // wrapper to run an interceptor chain — reject a stray
                    // `#[intercept]` rather than silently ignore it (mirrors the
                    // bean `reject_stray_intercepts`).
                    if all_attrs.iter().any(|a| a.path().is_ident("intercept")) {
                        return Err(syn::Error::new(
                            method.sig.ident.span(),
                            "#[intercept] on a controller method is only supported on route, \
                             #[scheduled], or #[consumer] methods — a plain method has no dispatch \
                             wrapper to run the interceptor chain",
                        ));
                    }
                    method.attrs = all_attrs;
                    other_methods.push(method);
                }
            }
            // Associated consts / types / macros: not routes, but they are
            // part of the impl the user wrote, so they ride along on the core.
            other => other_items.push(other),
        }
    }

    // At most one #[fallback] per controller — a `Routes` has a single fallback slot.
    if let Some(rm) = route_methods.iter().filter(|m| m.is_fallback).nth(1) {
        return Err(syn::Error::new(
            rm.member.fn_item.sig.ident.span(),
            "a controller may declare at most one #[fallback] route",
        ));
    }

    // Controller-level #[pre_guard] attaches to every `.route(...)` registration;
    // a #[fallback] route goes through `Routes::fallback`, which takes no
    // per-route layers. Reject the combination rather than silently exempt the
    // fallback from a guard the impl block promises for ALL routes.
    if !controller_decorators.pre_auth_guard_fns.is_empty()
        && let Some(rm) = route_methods.iter().find(|m| m.is_fallback)
    {
        return Err(syn::Error::new(
            rm.member.fn_item.sig.ident.span(),
            "controller-level #[pre_guard] cannot be combined with a #[fallback] route — \
                 the fallback is registered via `Routes::fallback`, which takes no per-route \
                 layers, so the pre-guard could not apply to it. Move the #[pre_guard] to the \
                 individual routes, or guard the fallback's work with #[guard] / in its body.",
        ));
    }

    // A controller-level guard with nothing to apply to is exactly the silent
    // no-op this family of attributes is meant to eliminate — fail loud.
    let has_http_methods =
        !route_methods.is_empty() || !sse_methods.is_empty() || !ws_methods.is_empty();
    let has_non_anonymous_http = route_methods.iter().any(|m| !m.member.decorators.anonymous)
        || sse_methods.iter().any(|m| !m.member.decorators.anonymous)
        || ws_methods.iter().any(|m| !m.member.decorators.anonymous);
    if !controller_decorators.guard_fns.is_empty() && !has_non_anonymous_http {
        return Err(syn::Error::new(
            controller_name.span(),
            "controller-level #[guard]/#[roles]/#[all_roles] would apply to no route — it \
             targets the non-#[anonymous] route/#[sse]/#[ws] methods of this impl block, and \
             there are none",
        ));
    }
    // Controller-level #[middleware]/#[layer] wrap every `.route(...)`
    // registration (routes, #[sse], #[ws]); a #[fallback] is registered via
    // `Routes::fallback`, which takes no per-route layers, so it is skipped.
    // With no other route they would apply to nothing.
    let has_layerable_http = route_methods.iter().any(|m| !m.is_fallback)
        || !sse_methods.is_empty()
        || !ws_methods.is_empty();
    if (!controller_decorators.middleware_fns.is_empty()
        || !controller_decorators.layer_exprs.is_empty())
        && !has_layerable_http
    {
        return Err(syn::Error::new(
            controller_name.span(),
            "controller-level #[middleware]/#[layer] would apply to no route — they wrap the \
             route/#[sse]/#[ws] methods of this impl block, a #[fallback] route is skipped \
             (`Routes::fallback` takes no per-route layers), and there are no other routes",
        ));
    }
    if !controller_decorators.pre_auth_guard_fns.is_empty() && !has_http_methods {
        return Err(syn::Error::new(
            controller_name.span(),
            "controller-level #[pre_guard] would apply to no route — this impl block declares \
             no route/#[sse]/#[ws] methods",
        ));
    }

    // Route-scoped methods move to the request façade; `Self` in their public
    // signature would change meaning. Reject it with a targeted error.
    for rm in route_methods.iter().filter(|m| !m.member.decorators.anonymous) {
        reject_self_in_route_signature(&rm.member.fn_item.sig, "route")?;
    }
    for sm in sse_methods.iter().filter(|m| !m.member.decorators.anonymous) {
        reject_self_in_route_signature(&sm.member.fn_item.sig, "sse")?;
    }
    for wm in ws_methods.iter().filter(|m| !m.member.decorators.anonymous) {
        reject_self_in_route_signature(&wm.member.fn_item.sig, "ws")?;
    }

    // `max_message_size = "method"` / `max_frame_size = "method"` name a plain
    // method of this block; every method is classified by now.
    for wm in &ws_methods {
        for (name, limit) in [
            ("max_message_size", &wm.max_message_size),
            ("max_frame_size", &wm.max_frame_size),
        ] {
            if let Some(limit) = limit {
                check_ws_limit(name, limit, wm, &other_methods, &request_helper_methods)?;
            }
        }
    }

    Ok(RoutesImplDef {
        controller_name,
        controller_decorators,
        route_methods,
        sse_methods,
        ws_methods,
        consumer_methods,
        scheduled_methods,
        async_exec_methods,
        post_construct_methods,
        pre_destroy_methods,
        on_start_methods,
        request_helper_methods,
        other_methods,
        impl_attrs,
        other_items,
    })
}

/// Check a `#[ws(max_message_size = "...")]` / `#[ws(max_frame_size = "...")]`
/// method name against the host impl block's helpers: its *plain* methods and
/// its `#[request_helper]`s. The provider must be a **sync** `&self` method:
/// it is called at each upgrade, between the pipeline and the handshake. Its
/// `usize` return is enforced by an ascription at the call site. Beyond
/// `&self` it may take any of the route's own parameters by shared reference
/// (#1505) — see [`ws_limit_args`]. An expression limit needs no check.
fn check_ws_limit(
    name: &str,
    limit: &crate::extract::route::WsLimit,
    wm: &WsMethod,
    plain_methods: &[syn::ImplItemFn],
    request_helpers: &[syn::ImplItemFn],
) -> syn::Result<()> {
    let crate::extract::route::WsLimit::Method(lit) = limit else {
        return Ok(());
    };
    let target = lit.value();
    let Some((provider, on_facade)) = ws_limit_provider(lit, plain_methods, request_helpers)
    else {
        return Err(syn::Error::new(
            lit.span(),
            format!(
                "{name} = \"{target}\" does not name a plain method in this impl block\n\n\
                 A string names a plain, sync `&self` method returning `usize` (a size in \
                 bytes), defined in the same impl block as the #[ws] method — it cannot carry \
                 a route, #[scheduled], #[consumer], #[async_exec], or lifecycle marker.\n\n\
                 example:\n  fn message_limit(&self) -> usize {{ self.max_message_size }}\n\n  \
                 #[ws(\"/connect\", {name} = \"message_limit\")]\n  \
                 async fn connect(&self, ws: WsStream) {{ /* ... */ }}\n\n\
                 The method is called at each upgrade; read the limit from a \
                 `#[config(\"...\")]` field or an injected bean. For a fixed size, pass an \
                 expression instead: `{name} = 64 * 1024`."
            ),
        ));
    };
    let takes_shared_self = matches!(
        provider.sig.inputs.first(),
        Some(syn::FnArg::Receiver(receiver))
            if receiver.reference.is_some() && receiver.mutability.is_none()
    );
    if !takes_shared_self {
        return Err(syn::Error::new_spanned(
            &provider.sig,
            "a #[ws] size limit provider must be a `&self` method returning `usize`",
        ));
    }
    if provider.sig.asyncness.is_some() {
        return Err(syn::Error::new(
            lit.span(),
            format!(
                "{name} = \"{}\" names an `async fn` — the limit provider must be sync\n\n\
                 The limit is read at each upgrade, right before the handshake. Make the \
                 method a plain `fn(&self) -> usize`.",
                lit.value()
            ),
        ));
    }
    if on_facade && wm.member.decorators.anonymous {
        return Err(syn::Error::new(
            lit.span(),
            format!(
                "{name} = \"{target}\" names a #[request_helper], which an #[anonymous] route \
                 cannot call\n\n\
                 A #[request_helper] lives on the request façade and reads the struct-level \
                 identity; an #[anonymous] route skips identity extraction and has no façade. \
                 Make `{target}` a plain method (drop #[request_helper]), or drop #[anonymous]."
            ),
        ));
    }
    ws_limit_args(name, lit, provider, wm).map(|_| ())
}

/// The method a `#[ws]` size limit names, and whether it lives on the request
/// façade (a `#[request_helper]`) rather than on the core (a plain method).
pub(crate) fn ws_limit_provider<'a>(
    lit: &syn::LitStr,
    plain_methods: &'a [syn::ImplItemFn],
    request_helpers: &'a [syn::ImplItemFn],
) -> Option<(&'a syn::ImplItemFn, bool)> {
    let target = lit.value();
    let named = |methods: &'a [syn::ImplItemFn]| methods.iter().find(|m| m.sig.ident == target);
    named(plain_methods)
        .map(|m| (m, false))
        .or_else(|| named(request_helpers).map(|m| (m, true)))
}

/// Resolve the parameters of a `#[ws]` size limit provider against the
/// route's own (#1505): each provider parameter `&T` receives the route
/// parameter of type `T` — a `Path`, a `Query`, a param-level identity — which
/// the entry function has extracted by the time it reads the limit. Returns,
/// per provider parameter, the index of the route parameter it borrows (the
/// `__arg_<i>` numbering of the generated entry function).
///
/// Matched by type, compared token for token: a route has at most one
/// parameter of a given extractor type in practice, and a pattern
/// (`Path(room): Path<String>`) has no name to match on.
pub(crate) fn ws_limit_args(
    name: &str,
    lit: &syn::LitStr,
    provider: &syn::ImplItemFn,
    wm: &WsMethod,
) -> syn::Result<Vec<usize>> {
    use quote::ToTokens;

    let target = lit.value();
    let route = &wm.member.fn_item.sig.ident;
    // Token spelling: what types are compared on, and — spaces around the
    // punctuation removed — how they are shown.
    let spelling = |ty: &syn::Type| {
        ty.to_token_stream()
            .to_string()
            .replace(" < ", "<")
            .replace(" >", ">")
            .replace(" :: ", "::")
            .replace(" ,", ",")
            .replace("& ", "&")
    };
    let route_params: Vec<(usize, &syn::Type)> = wm
        .member
        .fn_item
        .sig
        .inputs
        .iter()
        .filter_map(|arg| match arg {
            syn::FnArg::Typed(pt) => Some(&*pt.ty),
            syn::FnArg::Receiver(_) => None,
        })
        .enumerate()
        .collect();
    let socket = wm.ws_param.as_ref().map(|p| p.index);

    let mut args = Vec::new();
    for input in provider.sig.inputs.iter().skip(1) {
        let syn::FnArg::Typed(param) = input else {
            continue;
        };
        let wanted = match &*param.ty {
            syn::Type::Reference(reference) if reference.mutability.is_none() => &*reference.elem,
            _ => {
                return Err(syn::Error::new_spanned(
                    &param.ty,
                    format!(
                        "a #[ws] size limit provider takes the route's parameters by shared \
                         reference\n\n\
                         `{name} = \"{target}\"` is called before the upgrade with `&self` and, \
                         for each of its parameters `&T`, a borrow of the parameter of type `T` \
                         of the #[ws] method — the route still owns them for the session.\n\n\
                         example:\n  fn {target}(&self, Path(room): &Path<String>) -> usize \
                         {{ /* ... */ }}"
                    ),
                ));
            }
        };
        let wanted_spelling = spelling(wanted);
        let matches: Vec<usize> = route_params
            .iter()
            .filter(|(_, ty)| spelling(ty) == wanted_spelling)
            .map(|(index, _)| *index)
            .collect();
        match matches.as_slice() {
            [index] if Some(*index) == socket => {
                return Err(syn::Error::new_spanned(
                    &param.ty,
                    format!(
                        "a #[ws] size limit provider cannot take the socket\n\n\
                         `{name} = \"{target}\"` is called before the upgrade, to bound what the \
                         socket will accept: there is no socket yet. Take the route's request \
                         parameters (`&Path<..>`, `&Query<..>`, the identity) instead."
                    ),
                ));
            }
            [index] => args.push(*index),
            [] => {
                let available: Vec<String> = route_params
                    .iter()
                    .filter(|(index, _)| Some(*index) != socket)
                    .map(|(_, ty)| format!("`&{}`", spelling(ty)))
                    .collect();
                let available = if available.is_empty() {
                    "it takes no request parameter".to_string()
                } else {
                    format!("it offers {}", available.join(", "))
                };
                return Err(syn::Error::new_spanned(
                    &param.ty,
                    format!(
                        "#[ws] method `{route}` has no parameter of type `{wanted_spelling}` to \
                         lend to `{name} = \"{target}\"`\n\n\
                         Each parameter `&T` of a size limit provider borrows the parameter of \
                         type `T` of the #[ws] method that names it, matched by type exactly as \
                         written; {available}. Add the parameter to `{route}`, or read the \
                         value from `&self`."
                    ),
                ));
            }
            _ => {
                return Err(syn::Error::new_spanned(
                    &param.ty,
                    format!(
                        "#[ws] method `{route}` has several parameters of type \
                         `{wanted_spelling}`: `{name} = \"{target}\"` cannot tell which one to \
                         borrow\n\n\
                         Provider parameters are matched to the route's by type. Give the two \
                         parameters distinct types (a newtype, or one struct for both)."
                    ),
                ));
            }
        }
    }
    Ok(args)
}
