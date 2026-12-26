//! Controller trait implementation generation.

use proc_macro2::TokenStream;

use quote::{format_ident, quote};

use crate::codegen::transverse::{self, ConsumerMethodDef, DecoFieldDef, ScheduledSourceMethod};
use crate::model::types::{LayerExpr, MethodDecorators, MiddlewareFn};
use crate::parsing::routes_parsing::RoutesImplDef;
use crate::util::crate_path::r2e_core_path;


#[cfg(feature = "openapi")]
mod openapi;

#[cfg(feature = "openapi")]
use openapi::{generate_route_metadata, generate_sse_route_metadata, generate_ws_route_metadata};
/// Generate the `Controller<State>` trait implementation.
pub fn generate_controller_impl(def: &RoutesImplDef) -> TokenStream {
    let krate = r2e_core_path();
    let name = &def.controller_name;
    let meta_mod = format_ident!("__r2e_meta_{}", name);

    // Single registration path: each route captures the application core `Arc`
    // once at build time, then per request extracts `__R2eRequestData_<Name>`
    // and binds the façade. Consumers/scheduled tasks receive that same core;
    // a consumer/scheduled method touching a request-scoped field
    // fails to compile naturally because that field lives on the façade, not the
    // core impl.
    let route_registrations = generate_route_registrations(def);
    let sse_route_registrations = generate_sse_route_registrations(def);
    let ws_route_registrations = generate_ws_route_registrations(def);
    // Controller deps = core `ContextConstruct::Deps` ++ every decorator
    // site's `<Spec as DecoratorSpec>::Deps`. Emitted once, on the
    // `EndpointDeps` carrier — checked by `AllSatisfied` at
    // `register_controller()` and by `ModuleDepsSatisfied` at
    // `register_module()`.
    let deps_fold = super::registration::controller_deps_fold(def);
    // Same site set, config side: a decorator bean's `#[config]` keys are
    // declared on its `DecoratorSpec` but only the host knows the sites, so the
    // controller's aggregated `validate_config` reports them at
    // `register_controller()` — before any `build_decorator` runs.
    let decorator_config_stmts = super::decorators::decorator_config_key_stmts(
        super::decorators::controller_site_exprs(def),
    );
    #[cfg(feature = "openapi")]
    let register_meta_fn = {
        let route_metadata_items = generate_route_metadata(def, name, &meta_mod);
        let sse_metadata_items = generate_sse_route_metadata(def, name, &meta_mod);
        let ws_metadata_items = generate_ws_route_metadata(def, name, &meta_mod);
        let mut stmts = Vec::new();
        if !route_metadata_items.is_empty() {
            stmts.push(quote! { __registry.extend(vec![#(#route_metadata_items),*]); });
        }
        if !sse_metadata_items.is_empty() {
            stmts.push(quote! { __registry.extend(vec![#(#sse_metadata_items),*]); });
        }
        if !ws_metadata_items.is_empty() {
            stmts.push(quote! { __registry.extend(vec![#(#ws_metadata_items),*]); });
        }
        quote! {
            fn register_meta(__registry: &mut #krate::di::meta::MetaRegistry) {
                #(#stmts)*
            }
        }
    };
    #[cfg(not(feature = "openapi"))]
    let register_meta_fn = quote! {};
    // Off-request (transverse) wiring: ScheduledSource / EventSubscriber /
    // BeanDecoFill / PostConstruct impls (module scope) + the Controller method
    // overrides that delegate to them.
    let (transverse_items, transverse_fns) = generate_transverse(def, name);

    let has_fallback = def.route_methods.iter().any(|rm| rm.is_fallback);

    // #[fallback] is app-wide (it handles every request no other route
    // matched), so it only makes sense on a controller mounted at the root.
    // PATH_PREFIX lives on the #[controller] side — enforce cross-macro with
    // a const assert on the meta module.
    let fallback_prefix_assert = if has_fallback {
        quote! {
            const _: () = {
                const fn __r2e_is_root_prefix(p: &str) -> bool {
                    let b = p.as_bytes();
                    b.is_empty() || (b.len() == 1 && b[0] == b'/')
                }
                match #meta_mod::PATH_PREFIX {
                    None => {}
                    Some(p) => assert!(
                        __r2e_is_root_prefix(p),
                        "#[fallback] requires a controller without a path prefix: the fallback \
                         handles every unmatched request app-wide, which a `path = \"...\"` \
                         prefix would not scope. Move it to a root-mounted controller."
                    ),
                }
            };
        }
    } else {
        quote! {}
    };

    // Controller-level (impl-level) decorator products (`#[intercept]`,
    // `#[guard]`/`#[roles]`/`#[all_roles]`, `#[pre_guard]`), built ONCE per
    // controller and shared (via `Arc` clones) across every HTTP surface — so
    // a stateful impl-level decorator keeps a single instance, not one per
    // route. Emitted when some surface actually captures it: any route (they
    // take the set whenever it exists — interceptors and/or guards), or an
    // SSE/WS endpoint when the set carries guards, or any endpoint when it
    // carries pre-guards (the entry function runs them first).
    let ctrl_deco_items = super::decorators::generate_ctrl_deco_items(def);
    let ctrl_router_setup = super::decorators::ctrl_deco_set(def)
        .filter(|set| {
            let has_sse_ws = !def.sse_methods.is_empty() || !def.ws_methods.is_empty();
            !def.route_methods.is_empty()
                || (has_sse_ws
                    && (!set.guard_fields.is_empty() || !set.pre_guard_fields.is_empty()))
        })
        .map(|set| {
            let ctor = &set.ctor_ident;
            quote! { let __r2e_ctrl_deco = ::std::sync::Arc::new(#ctor(__ctx)); }
        });

    // Application-scoped router body. The controller Arc is captured once at
    // router build time and reused per request; route decorator sets are
    // built here from the resolved bean context, once per route.
    let layer_setup = generate_layer_setup(def);
    let application_router_body = quote! {
        |__ctrl: ::std::sync::Arc<#name>, __ctx: &#krate::beans::BeanContext| {
            #ctrl_router_setup
            #layer_setup
            let __inner = #krate::http::Routes::new()
                #(#route_registrations)*
                #(#sse_route_registrations)*
                #(#ws_route_registrations)*;
            match #meta_mod::PATH_PREFIX {
                Some("/") | None => __inner,
                Some(__prefix) => #krate::http::Routes::new().nest(__prefix, __inner),
            }
        }
    };

    // ── State-generic impl assembly ─────────────────────────────────────
    //
    // The impl is generic over the state `__R2eS` plus one opaque marker per
    // extraction site: `__R2eMd` for the request-data struct (a tuple of
    // per-field markers, shape known only to `#[controller]`) and one
    // `__R2eMp_<fn>` per param-level `#[inject(identity)]`. The markers are
    // folded into the `Controller<S, W>` witness parameter so registration can
    // infer them (E0207 forbids leaving them unconstrained on the impl).
    let state_ident = super::handlers::state_generic();
    let data_name = format_ident!("__R2eRequestData_{}", name);
    let state_bounds = super::handlers::state_bounds(&krate);

    let mut witness = super::registration::Witness::new();
    {
        let mut push_identity = |fn_item: &syn::ImplItemFn, index: usize| {
            let declared_ty = fn_item
                .sig
                .inputs
                .iter()
                .filter_map(|arg| match arg {
                    syn::FnArg::Typed(pt) => Some(pt),
                    syn::FnArg::Receiver(_) => None,
                })
                .nth(index)
                .map(|pt| &*pt.ty)
                .expect("identity parameter index out of range");
            witness.push_identity(&fn_item.sig.ident, quote! { #declared_ty });
        };
        for rm in &def.route_methods {
            if let Some(ref p) = rm.member.identity_param {
                push_identity(&rm.member.fn_item, p.index);
            }
        }
        for sm in &def.sse_methods {
            if let Some(ref p) = sm.member.identity_param {
                push_identity(&sm.member.fn_item, p.index);
            }
        }
        for wm in &def.ws_methods {
            if let Some(ref p) = wm.member.identity_param {
                push_identity(&wm.member.fn_item, p.index);
            }
        }
    }
    let md = witness.data_marker();
    let witness_generics = witness.generics();
    let witness_tuple = witness.tuple();
    let data_marker_pred = witness.data_marker_pred();
    let marker_preds = witness.marker_preds();
    let identity_bounds = witness.identity_bounds();
    let endpoint_deps_impl = deps_fold.carrier_impl(name);

    // Managed resource bounds, deduplicated by type tokens.
    let mut managed_seen = std::collections::HashSet::new();
    let mut managed_bounds: Vec<TokenStream> = Vec::new();
    for rm in &def.route_methods {
        for mp in &rm.managed_params {
            let ty = crate::util::type_utils::staticize_lifetimes(&mp.ty);
            if managed_seen.insert(quote!(#ty).to_string()) {
                managed_bounds.push(quote! { #ty: #krate::ManagedResource<#state_ident> });
            }
        }
    }

    quote! {
        // Shared controller-level interceptor set (module scope): one struct +
        // constructor, one instance per surface.
        #ctrl_deco_items

        // Transverse decorator sets + container/fill impl and the
        // ScheduledSource/EventSubscriber/PostConstruct impls (module scope:
        // the container type is downcast in the intercepted method bodies).
        #transverse_items

        #fallback_prefix_assert

        // State-independent carrier of the full dep list (core ++ decorator
        // deps) — lets `register_module` check decorator deps in the NoState
        // phase, where `Controller<S, W>::Deps` is not yet nameable.
        #endpoint_deps_impl

        impl<#state_ident, #witness_generics>
            #krate::Controller<#state_ident, #witness_tuple> for #name
        where
            #state_ident: #state_bounds,
            #data_marker_pred
            #marker_preds
            #data_name<#md>: #krate::web::extract::RequestData<#state_ident>,
            #identity_bounds
            #(#managed_bounds,)*
        {
            type Deps = <#name as #krate::EndpointDeps>::Deps;

            fn construct(_state: &#state_ident, __ctx: &#krate::beans::BeanContext) -> Self {
                <#name as #krate::ContextConstruct>::from_context(__ctx)
            }

            fn routes(
                __state: &#state_ident,
                __core: ::std::sync::Arc<Self>,
                __ctx: &#krate::beans::BeanContext,
            ) -> #krate::http::Routes<#state_ident> {
                (#application_router_body)(__core, __ctx)
            }

            #register_meta_fn

            #transverse_fns

            fn validate_config(
                __config: &#krate::config::R2eConfig,
            ) -> Vec<#krate::config::MissingKeyError> {
                #[allow(unused_mut)]
                let mut __errors = #meta_mod::validate_config(__config);
                #(#decorator_config_stmts)*
                __errors
            }
        }
    }
}

/// Generate route metadata for OpenAPI documentation.

fn generate_transverse(def: &RoutesImplDef, name: &syn::Ident) -> (TokenStream, TokenStream) {
    let krate = r2e_core_path();
    let state_ident = super::handlers::state_generic();
    let owner_name = name.to_string();

    let mut module_items: Vec<TokenStream> = Vec::new();
    // One container field per METHOD-level-intercepted transverse method
    // (scheduled OR consumer) — drives the container struct + fill impl.
    let mut deco_fields: Vec<DecoFieldDef> = Vec::new();

    // Shared controller-level (impl-level) interceptor set, applied to the
    // transverse surface when the controller has such interceptors and at least
    // one scheduled/consumer method. Built ONCE at fill (stored in the
    // container's `__ctrl` field) so every transverse method shares one instance.
    let ctrl_set = super::decorators::ctrl_deco_set(def);
    // Only the interceptor fields matter off-request: controller-level guards
    // are HTTP-only, so a set that exists for guards alone must not promote
    // scheduled bodies or add the container's `__ctrl` field.
    let ctrl_for_transverse = ctrl_set
        .as_ref()
        .is_some_and(|s| !s.intercept_fields.is_empty())
        && (!def.scheduled_methods.is_empty() || !def.consumer_methods.is_empty());

    // ── Scheduled decorator sets (method-level interceptors only) ──
    let mut sched_sets: Vec<Option<super::decorators::DecoSet>> = Vec::new();
    for sm in &def.scheduled_methods {
        let intercept_exprs: Vec<&syn::Expr> = sm.intercept_fns.iter().collect();
        let (items, set) = super::decorators::generate_named_deco_items(
            name,
            "Sched",
            &sm.fn_item.sig.ident,
            &[],
            &intercept_exprs,
            quote! {},
        );
        module_items.push(items);
        if let Some(ref s) = set {
            deco_fields.push(DecoFieldDef {
                field: super::decorators::sched_field_ident(&sm.fn_item.sig.ident),
                set_ty: s.ty().clone(),
                ctor: s.ctor_ident.clone(),
            });
        }
        sched_sets.push(set);
    }

    // ── Consumer decorator sets (method-level interceptors only) ──
    for cm in &def.consumer_methods {
        let intercept_exprs: Vec<&syn::Expr> = cm.intercept_fns.iter().collect();
        let (items, set) = super::decorators::generate_named_deco_items(
            name,
            "Cons",
            &cm.fn_item.sig.ident,
            &[],
            &intercept_exprs,
            quote! {},
        );
        module_items.push(items);
        if let Some(ref s) = set {
            deco_fields.push(DecoFieldDef {
                field: super::decorators::sched_field_ident(&cm.fn_item.sig.ident),
                set_ty: s.ty().clone(),
                ctor: s.ctor_ident.clone(),
            });
        }
    }

    // The container/fill is needed for method-level sets OR the shared
    // controller-level set.
    let has_decos = !deco_fields.is_empty() || ctrl_for_transverse;

    // ── Container + BeanDecoFill for the core (slot = the `DecoSlot` field) ──
    if has_decos {
        let container = super::decorators::sched_container_ident(name);
        let slot_access = quote! { self.__r2e_decos };
        let ctrl_field = ctrl_for_transverse.then(|| {
            let set = ctrl_set
                .as_ref()
                .expect("ctrl_for_transverse implies ctrl_set");
            transverse::CtrlContainerField {
                set_ty: set.struct_ident.clone(),
                ctor: set.ctor_ident.clone(),
            }
        });
        module_items.push(transverse::deco_container_and_fill(
            &container,
            &quote! { #name },
            &slot_access,
            &deco_fields,
            ctrl_field.as_ref(),
        ));
    }

    // ── PostConstruct impl for the core ──
    if !def.post_construct_methods.is_empty() {
        module_items.push(transverse::post_construct_impl(
            &quote! { #name },
            &def.post_construct_methods,
        ));
    }

    // ── Controller method overrides ──
    //
    // A controller core is not a legal `ScheduledSource`/`EventSubscriber` impl
    // target (`Arc<Core>` breaks the orphan rule, and the bare core is not
    // `Clone`), so the task-def / subscribe-block bodies are embedded directly
    // in the overrides, cloning the passed `Arc<Self>` core.
    let mut controller_fns: Vec<TokenStream> = Vec::new();

    if !def.consumer_methods.is_empty() {
        let consumers: Vec<ConsumerMethodDef> = def
            .consumer_methods
            .iter()
            .map(|cm| ConsumerMethodDef {
                bus_field: format_ident!("{}", cm.bus_field),
                event_type: cm.event_type.clone(),
                fn_name: cm.fn_item.sig.ident.clone(),
                kind: cm.kind.clone(),
                topic: cm.topic.clone(),
                deserializer: cm.deserializer.clone(),
                filter: cm.filter.clone(),
                retry: cm.retry,
                dlq: cm.dlq.clone(),
            })
            .collect();
        // Custom `deserializer` assoc fns live on the concrete core.
        let blocks =
            transverse::event_subscribe_blocks(&quote! { __core }, &quote! { #name }, &consumers);
        controller_fns.push(quote! {
            fn register_consumers(
                _state: #state_ident,
                __core: ::std::sync::Arc<Self>,
            ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
                Box::pin(async move {
                    #(#blocks)*
                })
            }
        });
    }

    if !def.scheduled_methods.is_empty() {
        let methods: syn::Result<Vec<ScheduledSourceMethod>> = def
            .scheduled_methods
            .iter()
            .zip(sched_sets.iter())
            .map(|(sm, set)| {
                Ok(ScheduledSourceMethod {
                    fn_name: sm.fn_item.sig.ident.clone(),
                    config: sm.config.clone(),
                    // Intercepted methods self-intercept in their dispatch wrapper
                    // (sync sources promoted to `async fn`), so the emitted call is
                    // awaited when the source is async OR it runs method-level
                    // interceptors OR it runs the shared controller-level ones.
                    emitted_async: sm.fn_item.sig.asyncness.is_some()
                        || set.is_some()
                        || ctrl_for_transverse,
                    // `skip_if` predicates live among the impl block's plain
                    // methods (routes/consumers/scheduled are classified away
                    // from `other_methods` during parsing).
                    skip: crate::codegen::scheduled::resolve_skip_if(
                        &sm.config,
                        def.other_methods.iter(),
                    )?,
                    schedule: crate::codegen::scheduled::resolve_schedule(
                        &sm.config,
                        def.other_methods.iter(),
                    )?,
                })
            })
            .collect();
        match methods {
            // An unresolvable `skip_if` surfaces as a compile_error at module
            // scope (this generator is infallible; the trait default applies).
            Err(e) => module_items.push(e.to_compile_error()),
            Ok(methods) => {
                let task_defs =
                    transverse::scheduled_task_defs(&quote! { __core }, &owner_name, &methods);
                // On the manual (test) path `scheduled_tasks_boxed` is called without a
                // prior `register_controller`, so fill the slot here too before building
                // tasks. Registration already filled it via `fill_decos`; the slot's
                // `OnceLock` makes the repeat a no-op. Emitted only when a slot exists.
                let slot_fill = if has_decos {
                    quote! {
                        #krate::BeanDecoFill::__r2e_fill_decos(&*__core, __ctx);
                    }
                } else {
                    quote! {}
                };
                controller_fns.push(quote! {
                    fn scheduled_tasks_boxed(
                        _state: &#state_ident,
                        __core: ::std::sync::Arc<Self>,
                        __ctx: &#krate::beans::BeanContext,
                    ) -> Vec<Box<dyn std::any::Any + Send>> {
                        #slot_fill
                        vec![#(#task_defs),*]
                    }
                });
            }
        }
    }

    if has_decos {
        controller_fns.push(quote! {
            fn fill_decos(__core: &::std::sync::Arc<Self>, __ctx: &#krate::beans::BeanContext) {
                #krate::BeanDecoFill::__r2e_fill_decos(&**__core, __ctx);
            }
        });
    }

    if !def.post_construct_methods.is_empty() {
        controller_fns.push(quote! {
            fn post_construct(
                __core: ::std::sync::Arc<Self>,
            ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), Box<dyn std::error::Error + Send + Sync>>> + Send>> {
                Box::pin(async move {
                    #krate::beans::PostConstruct::post_construct(&*__core).await
                })
            }
        });
    }

    // `#[pre_destroy]` disposal hooks. Controller cores are not `Clone`, so they
    // cannot impl the `PreDestroy` trait (its supertrait); the disposal calls are
    // inlined here, run from the core `Arc` at shutdown. An `Err` is logged and
    // swallowed (disposal never aborts shutdown).
    if !def.pre_destroy_methods.is_empty() {
        let calls = transverse::pre_destroy_calls(
            &quote! { __self },
            &owner_name,
            &def.pre_destroy_methods,
        );
        controller_fns.push(quote! {
            const HAS_PRE_DESTROY: bool = true;

            fn pre_destroy(
                __core: ::std::sync::Arc<Self>,
            ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
                Box::pin(async move {
                    let __self: &Self = &*__core;
                    #(#calls)*
                })
            }
        });
    }

    // `#[on_start]` startup observers. Like `pre_destroy`, controller cores are
    // not `Clone` and so cannot impl the `OnStart` trait; each hook binds a
    // clone of the core `Arc` instead. The builder merges these with the bean
    // hooks and awaits them in `order` at startup — an `Err` aborts boot.
    if !def.on_start_methods.is_empty() {
        let pushes = transverse::on_start_pushes(
            &quote! { ::std::sync::Arc::clone(&__core) },
            &def.on_start_methods,
        );
        controller_fns.push(quote! {
            fn on_start(
                __core: ::std::sync::Arc<Self>,
            ) -> Vec<(i32, #krate::beans::OnStartHook)> {
                let mut __r2e_hooks: Vec<(i32, #krate::beans::OnStartHook)> = Vec::new();
                #(#pushes)*
                __r2e_hooks
            }
        });
    }

    (quote! { #(#module_items)* }, quote! { #(#controller_fns)* })
}


// ── Application-scoped route registrations ─────────────────────────────
//
// These produce the `.route(path, METHOD(closure))` fragments registered
// inside the state-aware application-controller closure. Each fragment
// captures the controller `Arc` (and the prebuilt decorator sets) once and
// forwards to the entry function emitted by `handlers.rs`, which runs the
// whole request pipeline — pre-auth guards included.

fn generate_route_registrations(def: &RoutesImplDef) -> Vec<TokenStream> {
    let krate = r2e_core_path();
    def.route_methods
        .iter()
        .map(|rm| {
            let path = &rm.path;
            let method_fn = format_ident!("{}", rm.method.as_routing_fn());
            let closure = super::handlers::generate_route_closure(def, rm);
            if rm.is_fallback {
                // #[fallback]: handles everything no other route matched.
                // Method-level #[middleware]/#[layer]/#[pre_guard] are
                // rejected at parse time and controller-level
                // #[middleware]/#[layer] skip it (`Routes::fallback` takes no
                // per-route layers), so the closure is registered bare.
                quote! {
                    .fallback(#closure)
                }
            } else {
                let layers = route_layer_chain(def, &rm.member.decorators);
                quote! {
                    .route(
                        #path,
                        #krate::http::routing::#method_fn(#closure)
                            #layers
                    )
                }
            }
        })
        .collect()
}

fn generate_sse_route_registrations(def: &RoutesImplDef) -> Vec<TokenStream> {
    let krate = r2e_core_path();
    def.sse_methods
        .iter()
        .map(|sm| {
            let path = &sm.path;
            let closure = super::handlers::generate_sse_closure(def, sm);
            let layers = route_layer_chain(def, &sm.member.decorators);
            quote! {
                .route(
                    #path,
                    #krate::http::routing::get(#closure)
                        #layers
                )
            }
        })
        .collect()
}

fn generate_ws_route_registrations(def: &RoutesImplDef) -> Vec<TokenStream> {
    let krate = r2e_core_path();
    def.ws_methods
        .iter()
        .map(|wm| {
            let path = &wm.path;
            let closure = super::handlers::generate_ws_closure(def, wm);
            let layers = route_layer_chain(def, &wm.member.decorators);
            quote! {
                .route(
                    #path,
                    #krate::http::routing::get(#closure)
                        #layers
                )
            }
        })
        .collect()
}

// ── Tower layers (#[middleware] / #[layer]) ───────────────────────────────
//
// Emitted inside the application router body, where the controller core is
// bound as `__ctrl: Arc<Controller>`. Per route, method-level layers come
// first and controller-level ones last: the last `.layer()` call is the
// outermost, so the controller's layers wrap the method's. Within one level,
// `#[middleware]`s are applied before `#[layer]`s, each in declaration order.
//
// `MethodRoutes::layer` is R2E's (`r2e_http::routing`): it pins the error
// type to `Infallible` itself, so the chain needs no turbofish, and
// `#[middleware]` goes through `MethodRoutes::middleware_fn[_with_state]`
// rather than a raw `from_fn` layer — the generated code never names a
// backend routing type.

/// Name of the binding holding the `i`-th controller-level `#[layer]`, built
/// once per controller and cloned onto each route.
fn ctrl_layer_ident(i: usize) -> syn::Ident {
    format_ident!("__r2e_ctrl_layer_{}", i)
}

/// `.middleware_fn(f)` / `.middleware_fn_with_state(core, f)`.
fn middleware_layer(mw: &MiddlewareFn) -> TokenStream {
    let path = &mw.path;
    if mw.with_state {
        quote! {
            .middleware_fn_with_state(::std::clone::Clone::clone(&__ctrl), #path)
        }
    } else {
        quote! {
            .middleware_fn(#path)
        }
    }
}

/// The expression building one `#[layer]` value. The closure form goes
/// through a generic helper so `|this| ..` infers `this: &Controller`.
fn layer_value(def: &RoutesImplDef, layer: &LayerExpr) -> TokenStream {
    let name = &def.controller_name;
    match layer {
        LayerExpr::Const(expr) => quote! { #expr },
        LayerExpr::FromSelf(closure) => quote! {
            __r2e_layer_from_core::<#name, _>(&*__ctrl, #closure)
        },
    }
}

/// Whether any `#[layer]` (method or controller level) uses the closure form,
/// i.e. whether the router body needs `__r2e_layer_from_core`.
fn uses_layer_closure(def: &RoutesImplDef) -> bool {
    let is_closure = |d: &MethodDecorators| {
        d.layer_exprs
            .iter()
            .any(|l| matches!(l, LayerExpr::FromSelf(_)))
    };
    is_closure(&def.controller_decorators)
        || def
            .route_methods
            .iter()
            .filter(|m| !m.is_fallback)
            .any(|m| is_closure(&m.member.decorators))
        || def.sse_methods.iter().any(|m| is_closure(&m.member.decorators))
        || def.ws_methods.iter().any(|m| is_closure(&m.member.decorators))
}

/// Router-body prelude for the layer chains: the closure helper (when used)
/// and one binding per controller-level `#[layer]`, evaluated once.
fn generate_layer_setup(def: &RoutesImplDef) -> TokenStream {
    let helper = uses_layer_closure(def).then(|| {
        quote! {
            #[inline(always)]
            fn __r2e_layer_from_core<__C: ?::std::marker::Sized, __L>(
                core: &__C,
                build: impl ::std::ops::FnOnce(&__C) -> __L,
            ) -> __L {
                build(core)
            }
        }
    });
    let ctrl_layers = def
        .controller_decorators
        .layer_exprs
        .iter()
        .enumerate()
        .map(|(i, layer)| {
            let ident = ctrl_layer_ident(i);
            let value = layer_value(def, layer);
            quote! { let #ident = #value; }
        });
    quote! {
        #helper
        #(#ctrl_layers)*
    }
}

/// The `.layer(..)` chain of one non-fallback route: method-level layers
/// (inner), then controller-level layers (outer).
fn route_layer_chain(def: &RoutesImplDef, method: &MethodDecorators) -> TokenStream {
    let method_mw = method.middleware_fns.iter().map(middleware_layer);
    let method_layers = method.layer_exprs.iter().map(|layer| {
        let value = layer_value(def, layer);
        quote! { .layer(#value) }
    });
    let ctrl = &def.controller_decorators;
    let ctrl_mw = ctrl.middleware_fns.iter().map(middleware_layer);
    let ctrl_layers = (0..ctrl.layer_exprs.len()).map(|i| {
        let ident = ctrl_layer_ident(i);
        quote! { .layer(::std::clone::Clone::clone(&#ident)) }
    });
    quote! {
        #(#method_mw)*
        #(#method_layers)*
        #(#ctrl_mw)*
        #(#ctrl_layers)*
    }
}
