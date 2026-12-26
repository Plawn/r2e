use proc_macro2::TokenStream;
use quote::quote;

use super::extract_sig_params;
use crate::codegen::decorators;
use crate::model::types::*;
use crate::parsing::routes_parsing::RoutesImplDef;
use crate::util::crate_path::r2e_core_path;

// ── Error projection ─────────────────────────────────────────────────────

/// How a route projects the [`Rejection`]s of its request pipeline.
pub(crate) enum Projection {
    /// Probe the handler's declared return type: `Result<T, E>` with an
    /// envelope `E` projects through `E`; anything else falls back to the
    /// application projection. Resolved by autoref specialization at
    /// compile time, so the fallback costs nothing where it applies.
    Probe(Box<syn::Type>),
    /// The application projection (`ErrorProjector` bean, else `HttpError`).
    /// Used when the error type cannot be named as a type argument (`impl
    /// Trait` outside a `Result`'s success type), for WS endpoints, for SSE
    /// endpoints returning a bare stream, and for infallible handlers.
    Default,
}

impl Projection {
    /// From a handler signature: its output type when it is nameable.
    ///
    /// Only the error type selects the envelope, so a `Result<impl Trait, E>`
    /// (`Result` / `std::result::Result` / `core::result::Result`) with a
    /// nameable `E` probes through the stand-in `Result<(), E>` — the probe
    /// places no bound on the success type. `impl Trait` anywhere else (in
    /// `E`, or a non-`Result` opaque return) keeps the application
    /// projection.
    pub(crate) fn for_signature(sig: &syn::Signature) -> Self {
        match &sig.output {
            syn::ReturnType::Default => Self::Default,
            syn::ReturnType::Type(_, ty) => {
                if !contains_impl_trait(ty) {
                    Self::Probe(ty.clone())
                } else if let Some(err) = result_error_type(ty).filter(|e| !contains_impl_trait(e))
                {
                    Self::Probe(Box::new(
                        syn::parse_quote! { ::core::result::Result<(), #err> },
                    ))
                } else {
                    Self::Default
                }
            }
        }
    }

    /// For an `#[sse]` method: its `E` when it returns `Result<S, E>`
    /// (see [`sse_returns_result`]), the application projection for a bare
    /// stream — whose type is never an envelope, so it is not probed.
    pub(crate) fn for_sse(sig: &syn::Signature) -> Self {
        if sse_returns_result(sig) {
            Self::for_signature(sig)
        } else {
            Self::Default
        }
    }

    /// The `RouteInfo::error_schema` expression: the probed return type's
    /// envelope schema (`Some` for `Result<T, E>` with an envelope `E`), or
    /// `None` when the route documents through the application projection.
    pub(crate) fn schema_expr(&self, krate: &TokenStream) -> TokenStream {
        match self {
            Self::Probe(ty) => quote! {
                {
                    #[allow(unused_imports)]
                    use #krate::error::projection::ProjectEnvelope as _;
                    #[allow(unused_imports)]
                    use #krate::error::projection::ProjectFallback as _;
                    (&#krate::error::projection::ProjectionProbe::<#ty>::new()).error_schema()
                }
            },
            Self::Default => quote! { None },
        }
    }

    /// A projected `Response` expression for a `Rejection` expression (used
    /// once at the tail of an entry function, CT-4). `state` is `&S`.
    pub(super) fn project_expr(
        &self,
        krate: &TokenStream,
        rejection: TokenStream,
        state: &TokenStream,
    ) -> TokenStream {
        match self {
            Self::Probe(ty) => quote! {
                {
                    #[allow(unused_imports)]
                    use #krate::error::projection::{ProjectEnvelope as _, ProjectFallback as _};
                    (&#krate::error::projection::ProjectionProbe::<#ty>::new())
                        .project(#rejection, #state)
                }
            },
            Self::Default => quote! {
                #krate::error::projection::project_default(#rejection, #state)
            },
        }
    }

    /// A `return <projected response>;` statement for a `Rejection` expression.
    /// `state` is an expression of type `&S` (`S: BeanLookup`).
    pub(super) fn return_stmt(
        &self,
        krate: &TokenStream,
        rejection: TokenStream,
        state: &TokenStream,
    ) -> TokenStream {
        let expr = self.project_expr(krate, rejection, state);
        quote! { { return #expr; } }
    }
}

/// `ty` without redundant parentheses (`(T)`) or invisible macro groups.
fn peel_type(mut ty: &syn::Type) -> &syn::Type {
    loop {
        match ty {
            syn::Type::Paren(p) => ty = &p.elem,
            syn::Type::Group(g) => ty = &g.elem,
            _ => return ty,
        }
    }
}

/// Whether an `#[sse]` method is fallible: declared `-> Result<S, E>`, read
/// syntactically like [`result_error_type`] (an alias such as a crate's own
/// `Result<S>` is not resolved and is treated as a stream type).
///
/// A fallible method refuses before the stream opens: `Err(e)` is rendered
/// the way a verb route renders it (`IntoResponse`), `Ok(stream)` gets the
/// shutdown terminator and the keep-alive.
pub(super) fn sse_returns_result(sig: &syn::Signature) -> bool {
    match &sig.output {
        syn::ReturnType::Default => false,
        syn::ReturnType::Type(_, ty) => result_error_type(ty).is_some(),
    }
}

/// `E` when `ty` is syntactically `Result<T, E>` spelled `Result`,
/// `std::result::Result` or `core::result::Result` (leading `::` allowed).
/// Aliases (`io::Result<T>`, a crate's own `Result<T>`) are not resolved.
fn result_error_type(ty: &syn::Type) -> Option<&syn::Type> {
    let syn::Type::Path(tp) = peel_type(ty) else {
        return None;
    };
    if tp.qself.is_some() {
        return None;
    }
    let names: Vec<String> = tp
        .path
        .segments
        .iter()
        .map(|s| s.ident.to_string())
        .collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    if !matches!(
        names.as_slice(),
        ["Result"] | ["std", "result", "Result"] | ["core", "result", "Result"]
    ) {
        return None;
    }
    if tp
        .path
        .segments
        .iter()
        .rev()
        .skip(1)
        .any(|s| !s.arguments.is_none())
    {
        return None;
    }
    let syn::PathArguments::AngleBracketed(args) = &tp.path.segments.last()?.arguments else {
        return None;
    };
    let mut types = args.args.iter().filter_map(|a| match a {
        syn::GenericArgument::Type(t) => Some(t),
        _ => None,
    });
    let (_ok, err) = (types.next()?, types.next()?);
    if types.next().is_some() || args.args.len() != 2 {
        return None;
    }
    Some(err)
}

fn contains_impl_trait(ty: &syn::Type) -> bool {
    struct Finder(bool);
    impl<'ast> syn::visit::Visit<'ast> for Finder {
        fn visit_type_impl_trait(&mut self, _: &'ast syn::TypeImplTrait) {
            self.0 = true;
        }
    }
    let mut finder = Finder(false);
    syn::visit::Visit::visit_type(&mut finder, ty);
    finder.0
}

// ── Decorator plan ───────────────────────────────────────────────────────

/// Everything an endpoint's entry function and its registration closure must
/// agree on about decorator sets: which sets exist (after spec-type
/// degradation), and which fields of each apply to this endpoint.
///
/// Computed by ONE function ([`plan_endpoint`]) from the same inputs on both
/// sides, so a spec-type error can never produce an arity mismatch between
/// the closure call and the entry function's signature.
pub(super) struct EndpointPlan {
    /// Per-method set (guards + method-level interceptors) items; carries the
    /// `compile_error!` when a spec type is not inferable.
    pub(super) deco_items: TokenStream,
    pub(super) predeco_items: TokenStream,
    pub(super) deco_set: Option<decorators::DecoSet>,
    pub(super) predeco_set: Option<decorators::DecoSet>,
    /// The shared controller-level set, when this endpoint captures it.
    pub(super) ctrl_set: Option<decorators::CtrlDecoSet>,
    pub(super) anonymous: bool,
}

/// Build the decorator plan of one endpoint.
///
/// `intercepts_apply` is true for HTTP routes only — SSE/WS endpoints never run
/// the interceptor chain, so they capture the controller-level set only for
/// its guard / pre-guard fields.
pub(super) fn plan_endpoint(
    def: &RoutesImplDef,
    fn_ident: &syn::Ident,
    decorators: &MethodDecorators,
    intercepts_apply: bool,
    path: &str,
    sig: &syn::Signature,
) -> EndpointPlan {
    let krate = r2e_core_path();
    let intercept_exprs: Vec<&syn::Expr> = if intercepts_apply {
        decorators.intercept_fns.iter().collect()
    } else {
        Vec::new()
    };
    let path_module = generate_path_param_module(path, sig, &krate);
    let (deco_items, deco_set) = decorators::generate_deco_items(
        def,
        fn_ident,
        &decorators.guard_fns,
        &intercept_exprs,
        path_module,
    );
    let (predeco_items, predeco_set) =
        decorators::generate_predeco_items(def, fn_ident, decorators);

    // Degradation: when any spec (method-level guard/interceptor, or any
    // controller-level decorator) is not inferable, drop every set so the
    // only error the user sees is the spec-type one. The compile_error comes
    // from this method's own deco/predeco items for method-level specs and
    // from `generate_ctrl_deco_items` (once per controller) for
    // controller-level specs — degradation is never silent.
    let specs_ok = decorators::specs_ok_with_ctrl(
        def,
        decorators
            .guard_fns
            .iter()
            .chain(intercept_exprs.iter().copied()),
    );
    let ctrl_set = decorators::ctrl_deco_set(def)
        .filter(|_| specs_ok)
        .filter(|s| {
            intercepts_apply || !s.guard_fields.is_empty() || !s.pre_guard_fields.is_empty()
        });

    EndpointPlan {
        deco_items,
        predeco_items,
        deco_set: deco_set.filter(|_| specs_ok),
        predeco_set: predeco_set.filter(|_| specs_ok),
        ctrl_set,
        anonymous: decorators.anonymous,
    }
}

impl EndpointPlan {
    /// Controller-level post-auth guards apply to every route EXCEPT
    /// `#[anonymous]` ones: the marker opts the route out of the controller's
    /// auth surface, so identity-driven controller guards must not fire there
    /// (pre-guards and interceptors still do).
    pub(super) fn ctrl_guard_fields(&self) -> &[syn::Ident] {
        match &self.ctrl_set {
            Some(s) if !self.anonymous => &s.guard_fields,
            _ => &[],
        }
    }

    pub(super) fn ctrl_pre_fields(&self) -> &[syn::Ident] {
        self.ctrl_set
            .as_ref()
            .map(|s| s.pre_guard_fields.as_slice())
            .unwrap_or(&[])
    }

    pub(super) fn ctrl_intercept_fields(&self) -> &[syn::Ident] {
        self.ctrl_set
            .as_ref()
            .map(|s| s.intercept_fields.as_slice())
            .unwrap_or(&[])
    }

    pub(super) fn method_guard_fields(&self) -> &[syn::Ident] {
        self.deco_set
            .as_ref()
            .map(|s| s.guard_fields.as_slice())
            .unwrap_or(&[])
    }

    pub(super) fn method_intercept_fields(&self) -> &[syn::Ident] {
        self.deco_set
            .as_ref()
            .map(|s| s.intercept_fields.as_slice())
            .unwrap_or(&[])
    }

    pub(super) fn pre_fields(&self) -> &[syn::Ident] {
        self.predeco_set
            .as_ref()
            .map(|s| s.guard_fields.as_slice())
            .unwrap_or(&[])
    }

    /// Any post-auth guard (controller- or method-level) runs on this endpoint.
    pub(super) fn has_guards(&self) -> bool {
        !self.ctrl_guard_fields().is_empty() || !self.method_guard_fields().is_empty()
    }

    pub(super) fn has_intercepts(&self) -> bool {
        !self.ctrl_intercept_fields().is_empty() || !self.method_intercept_fields().is_empty()
    }

    /// Combined interceptor refs, impl-level (shared) outermost then
    /// method-level — unchanged execution order.
    pub(super) fn interceptor_refs(&self) -> Vec<TokenStream> {
        let mut refs: Vec<TokenStream> = Vec::new();
        for f in self.ctrl_intercept_fields() {
            refs.push(quote! { &__ctrl_deco.#f });
        }
        for f in self.method_intercept_fields() {
            refs.push(quote! { &__deco.#f });
        }
        refs
    }

    /// Decorator-set parameters of the entry function (after `__req`).
    pub(super) fn entry_params(&self) -> Vec<TokenStream> {
        let mut params = Vec::new();
        if let Some(cs) = &self.ctrl_set {
            let ty = &cs.struct_ident;
            params.push(quote! { __ctrl_deco: &#ty });
        }
        if let Some(ps) = &self.predeco_set {
            let ty = ps.ty();
            params.push(quote! { __pre_deco: &#ty });
        }
        if let Some(ds) = &self.deco_set {
            let ty = ds.ty();
            params.push(quote! { __deco: &#ty });
        }
        params
    }

    /// Registration-time construction of the captured sets (closure side).
    /// The method's sets are built once here, from the resolved graph, and
    /// captured as one `Arc` each; the shared controller-level set
    /// (`__r2e_ctrl_deco`, built once in the router body) is captured by an
    /// `Arc` clone so every route shares one instance.
    pub(super) fn capture_setup(&self) -> TokenStream {
        let ctrl = self.ctrl_set.as_ref().map(|_| {
            quote! { let __ctrl_deco_capture = ::std::sync::Arc::clone(&__r2e_ctrl_deco); }
        });
        let pre = self.predeco_set.as_ref().map(|s| {
            let ctor = &s.ctor_ident;
            quote! { let __pre_deco_capture = ::std::sync::Arc::new(#ctor(__ctx)); }
        });
        let deco = self.deco_set.as_ref().map(|s| {
            let ctor = &s.ctor_ident;
            quote! { let __deco_capture = ::std::sync::Arc::new(#ctor(__ctx)); }
        });
        quote! { #ctrl #pre #deco }
    }

    /// The matching call arguments (same order as [`Self::entry_params`]).
    pub(super) fn capture_args(&self) -> Vec<TokenStream> {
        let mut args = Vec::new();
        if self.ctrl_set.is_some() {
            args.push(quote! { &__ctrl_deco_capture });
        }
        if self.predeco_set.is_some() {
            args.push(quote! { &__pre_deco_capture });
        }
        if self.deco_set.is_some() {
            args.push(quote! { &__deco_capture });
        }
        args
    }
}

// ── Path-parameter symbols (`mod path { const id: PathParam<T> }`) ───────

struct PathParamSymbol {
    ident: syn::Ident,
    name: String,
    ty: syn::Type,
}

/// Extract `{name}` parameters from an Axum-style route path.
pub(crate) fn extract_route_path_param_names(path: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut rest = path;

    while let Some(open) = rest.find('{') {
        let after_open = &rest[open + 1..];
        let Some(close) = after_open.find('}') else {
            break;
        };
        let raw = &after_open[..close];
        let name = raw
            .split(':')
            .next()
            .unwrap_or(raw)
            .trim()
            .trim_start_matches('*');
        if !name.is_empty() {
            names.push(name.to_string());
        }
        rest = &after_open[close + 1..];
    }

    names
}

fn path_wrapper_inner_type(ty: &syn::Type) -> Option<syn::Type> {
    let syn::Type::Path(type_path) = ty else {
        return None;
    };
    let segment = type_path.path.segments.last()?;
    if segment.ident != "Path" {
        return None;
    }
    let syn::PathArguments::AngleBracketed(args) = &segment.arguments else {
        return None;
    };
    args.args.iter().find_map(|arg| match arg {
        syn::GenericArgument::Type(ty) => Some(ty.clone()),
        _ => None,
    })
}

fn flatten_path_inner_types(ty: &syn::Type) -> Vec<syn::Type> {
    match ty {
        syn::Type::Tuple(tuple) => tuple.elems.iter().cloned().collect(),
        other => vec![other.clone()],
    }
}

fn collect_pat_idents(pat: &syn::Pat, out: &mut Vec<String>) {
    match pat {
        syn::Pat::Ident(ident) => {
            let mut name = ident.ident.to_string();
            if name != "_" {
                if let Some(stripped) = name.strip_prefix('_')
                    && !stripped.is_empty()
                {
                    name = stripped.to_string();
                }
                out.push(name);
            }
        }
        syn::Pat::Tuple(tuple) => {
            for elem in &tuple.elems {
                collect_pat_idents(elem, out);
            }
        }
        syn::Pat::TupleStruct(tuple_struct) => {
            for elem in &tuple_struct.elems {
                collect_pat_idents(elem, out);
            }
        }
        _ => {}
    }
}

fn path_extractor_info(sig: &syn::Signature) -> Option<(Vec<String>, Vec<syn::Type>)> {
    for (_, param) in extract_sig_params(sig) {
        let Some(inner_ty) = path_wrapper_inner_type(&param.ty) else {
            continue;
        };
        let mut pat_names = Vec::new();
        collect_pat_idents(&param.pat, &mut pat_names);
        return Some((pat_names, flatten_path_inner_types(&inner_ty)));
    }
    None
}

fn infer_path_param_symbols(path: &str, sig: &syn::Signature) -> Vec<PathParamSymbol> {
    let route_names = extract_route_path_param_names(path);
    let (pat_names, path_types) = path_extractor_info(sig).unwrap_or_default();

    let mut ordered_names = if pat_names.is_empty() {
        route_names.clone()
    } else {
        pat_names
    };

    for name in route_names {
        if !ordered_names.iter().any(|known| known == &name) {
            ordered_names.push(name);
        }
    }

    let fallback_ty: syn::Type = syn::parse_quote! { () };
    let mut symbols = Vec::new();
    let mut seen = std::collections::HashSet::new();

    for (index, name) in ordered_names.into_iter().enumerate() {
        if !seen.insert(name.clone()) {
            continue;
        }
        let Ok(ident) = syn::parse_str::<syn::Ident>(&name) else {
            continue;
        };
        let ty = path_types
            .get(index)
            .cloned()
            .unwrap_or_else(|| fallback_ty.clone());
        symbols.push(PathParamSymbol { ident, name, ty });
    }

    symbols
}

fn generate_path_param_module(
    path: &str,
    sig: &syn::Signature,
    krate: &TokenStream,
) -> TokenStream {
    let symbols = infer_path_param_symbols(path, sig);
    if symbols.is_empty() {
        return quote! {};
    }

    let consts: Vec<TokenStream> = symbols
        .iter()
        .map(|symbol| {
            let ident = &symbol.ident;
            let name = &symbol.name;
            let ty = &symbol.ty;
            quote! {
                pub const #ident: #krate::PathParam<#ty> = #krate::PathParam::new(#name);
            }
        })
        .collect();

    quote! {
        #[allow(non_snake_case)]
        #[allow(non_upper_case_globals)]
        mod path {
            use super::*;
            #(#consts)*
        }
    }
}

