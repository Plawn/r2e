//! Route-related attribute extraction.

use quote::quote;

use crate::model::route::{HttpMethod, RoutePath};
use crate::model::types::{LayerExpr, MiddlewareFn};
use crate::util::crate_path::r2e_security_path;

pub fn is_route_attr(attr: &syn::Attribute) -> bool {
    attr.path().is_ident("get")
        || attr.path().is_ident("post")
        || attr.path().is_ident("put")
        || attr.path().is_ident("delete")
        || attr.path().is_ident("patch")
        || attr.path().is_ident("any")
}

pub fn is_fallback_attr(attr: &syn::Attribute) -> bool {
    attr.path().is_ident("fallback")
}

/// Extract `#[fallback]`. Returns the attribute if present; errors if it
/// carries arguments (a fallback matches everything left over — it has no path).
pub fn extract_fallback_attr(attrs: &[syn::Attribute]) -> syn::Result<Option<&syn::Attribute>> {
    for attr in attrs {
        if is_fallback_attr(attr) {
            if !matches!(attr.meta, syn::Meta::Path(_)) {
                return Err(syn::Error::new_spanned(
                    attr,
                    "#[fallback] takes no arguments: it handles every request no other route matched",
                ));
            }
            return Ok(Some(attr));
        }
    }
    Ok(None)
}

pub fn is_sse_attr(attr: &syn::Attribute) -> bool {
    attr.path().is_ident("sse")
}

pub fn is_ws_attr(attr: &syn::Attribute) -> bool {
    attr.path().is_ident("ws")
}

pub fn extract_route_attr(attrs: &[syn::Attribute]) -> syn::Result<Option<(HttpMethod, String)>> {
    for attr in attrs {
        let method = if attr.path().is_ident("get") {
            Some(HttpMethod::Get)
        } else if attr.path().is_ident("post") {
            Some(HttpMethod::Post)
        } else if attr.path().is_ident("put") {
            Some(HttpMethod::Put)
        } else if attr.path().is_ident("delete") {
            Some(HttpMethod::Delete)
        } else if attr.path().is_ident("patch") {
            Some(HttpMethod::Patch)
        } else if attr.path().is_ident("any") {
            Some(HttpMethod::Any)
        } else {
            None
        };

        if let Some(method) = method {
            let route_path: RoutePath = attr.parse_args()?;
            return Ok(Some((method, route_path.path)));
        }
    }
    Ok(None)
}

/// A parsed route kind: a verb/`#[any]` route or a `#[fallback]` route.
pub struct RouteKind {
    pub method: HttpMethod,
    pub path: String,
    pub is_fallback: bool,
}

/// Extract a route-kind attribute: `#[get]`/`#[post]`/.../`#[any]` or `#[fallback]`.
/// Rejects combining `#[fallback]` with a method attribute.
pub fn extract_route_kind(attrs: &[syn::Attribute]) -> syn::Result<Option<RouteKind>> {
    let fallback_attr = extract_fallback_attr(attrs)?;
    let route = extract_route_attr(attrs)?;
    match (fallback_attr, route) {
        (Some(attr), Some(_)) => Err(syn::Error::new_spanned(
            attr,
            "#[fallback] cannot be combined with a method attribute: \
             it already matches every HTTP method on every unmatched path",
        )),
        (Some(_), None) => Ok(Some(RouteKind {
            method: HttpMethod::Any,
            path: String::new(),
            is_fallback: true,
        })),
        (None, Some((method, path))) => Ok(Some(RouteKind {
            method,
            path,
            is_fallback: false,
        })),
        (None, None) => Ok(None),
    }
}

pub fn extract_roles(attrs: &[syn::Attribute]) -> syn::Result<Vec<String>> {
    for attr in attrs {
        if attr.path().is_ident("roles") {
            return parse_required_roles(attr, "roles");
        }
    }
    Ok(Vec::new())
}

pub fn extract_all_roles(attrs: &[syn::Attribute]) -> syn::Result<Vec<String>> {
    for attr in attrs {
        if attr.path().is_ident("all_roles") {
            return parse_required_roles(attr, "all_roles");
        }
    }
    Ok(Vec::new())
}

fn parse_required_roles(attr: &syn::Attribute, name: &str) -> syn::Result<Vec<String>> {
    let args: syn::punctuated::Punctuated<syn::LitStr, syn::Token![,]> =
        attr.parse_args_with(syn::punctuated::Punctuated::parse_terminated)?;

    if args.is_empty() {
        return Err(syn::Error::new_spanned(
            attr,
            format!("#[{name}] requires at least one non-empty role"),
        ));
    }

    args.iter()
        .map(|lit| {
            let role = lit.value();
            if role.trim().is_empty() {
                Err(syn::Error::new_spanned(
                    lit,
                    format!("#[{name}] roles cannot be empty or whitespace-only"),
                ))
            } else {
                Ok(role)
            }
        })
        .collect()
}

pub fn roles_guard_expr(roles: &[String]) -> Option<syn::Expr> {
    if roles.is_empty() {
        return None;
    }
    let krate = r2e_security_path();
    let tokens = quote! {
        #krate::RolesGuard {
            required_roles: &[#(#roles),*],
        }
    };
    syn::parse2(tokens).ok()
}

pub fn all_roles_guard_expr(roles: &[String]) -> Option<syn::Expr> {
    if roles.is_empty() {
        return None;
    }
    let krate = r2e_security_path();
    let tokens = quote! {
        #krate::AllRolesGuard {
            required_roles: &[#(#roles),*],
        }
    };
    syn::parse2(tokens).ok()
}

/// Macro to extract multiple attributes by name and parse their arguments.
/// The name is inlined at compile time.
macro_rules! extract_attrs_by_name {
    ($attrs:expr, $name:literal) => {
        $attrs
            .iter()
            .filter(|a| a.path().is_ident($name))
            .map(|a| a.parse_args())
            .collect()
    };
}

pub fn extract_intercept_fns(attrs: &[syn::Attribute]) -> syn::Result<Vec<syn::Expr>> {
    extract_attrs_by_name!(attrs, "intercept")
}

pub fn extract_guard_fns(attrs: &[syn::Attribute]) -> syn::Result<Vec<syn::Expr>> {
    extract_attrs_by_name!(attrs, "guard")
}

/// `#[middleware(path)]` or `#[middleware(path, state)]`.
pub fn extract_middleware_fns(attrs: &[syn::Attribute]) -> syn::Result<Vec<MiddlewareFn>> {
    attrs
        .iter()
        .filter(|a| a.path().is_ident("middleware"))
        .map(|a| {
            a.parse_args_with(|input: syn::parse::ParseStream| {
                let path: syn::Path = input.parse()?;
                let mut with_state = false;
                if input.parse::<Option<syn::Token![,]>>()?.is_some() && !input.is_empty() {
                    let flag: syn::Ident = input.parse()?;
                    if flag != "state" {
                        return Err(syn::Error::new_spanned(
                            &flag,
                            "unknown #[middleware] flag — expected `state` \
                             (`#[middleware(my_fn, state)]` hands `my_fn` the controller core \
                             as `State<Arc<Self>>`)",
                        ));
                    }
                    with_state = true;
                    let _ = input.parse::<Option<syn::Token![,]>>()?;
                }
                if !input.is_empty() {
                    return Err(input.error(
                        "expected `#[middleware(my_fn)]` or `#[middleware(my_fn, state)]`",
                    ));
                }
                Ok(MiddlewareFn { path, with_state })
            })
        })
        .collect()
}

/// `#[layer(expr)]` (constant layer) or `#[layer(|this: &Self| expr)]`
/// (layer built from the controller core at registration).
pub fn extract_layer_exprs(attrs: &[syn::Attribute]) -> syn::Result<Vec<LayerExpr>> {
    attrs
        .iter()
        .filter(|a| a.path().is_ident("layer"))
        .map(|a| match a.parse_args::<syn::Expr>()? {
            syn::Expr::Closure(closure) => {
                if closure.inputs.len() != 1 {
                    return Err(syn::Error::new_spanned(
                        &closure.inputs,
                        "the #[layer] closure form takes exactly one argument, the controller \
                         core: `#[layer(|this: &Self| ..)]`",
                    ));
                }
                if closure.asyncness.is_some() {
                    return Err(syn::Error::new_spanned(
                        closure.asyncness,
                        "the #[layer] closure runs once at route registration and must return \
                         the layer synchronously — drop `async`",
                    ));
                }
                Ok(LayerExpr::FromSelf(closure))
            }
            expr => Ok(LayerExpr::Const(expr)),
        })
        .collect()
}

pub fn extract_pre_guard_fns(attrs: &[syn::Attribute]) -> syn::Result<Vec<syn::Expr>> {
    extract_attrs_by_name!(attrs, "pre_guard")
}

/// Extract `#[sse("/path")]` or `#[sse("/path", keep_alive = ...)]`.
/// Returns `(path, keep_alive)` if found.
pub fn extract_sse_attr(
    attrs: &[syn::Attribute],
) -> syn::Result<Option<(String, crate::model::types::SseKeepAlive)>> {
    for attr in attrs {
        if !attr.path().is_ident("sse") {
            continue;
        }
        // Parse arguments: first is the path, optionally followed by keep_alive = ...
        let args: syn::punctuated::Punctuated<syn::Expr, syn::Token![,]> =
            attr.parse_args_with(syn::punctuated::Punctuated::parse_terminated)?;

        let mut iter = args.iter();
        let path = match iter.next() {
            Some(syn::Expr::Lit(syn::ExprLit {
                lit: syn::Lit::Str(lit_str),
                ..
            })) => lit_str.value(),
            _ => {
                return Err(syn::Error::new_spanned(
                    attr,
                    "#[sse] requires a path string as first argument",
                ))
            }
        };

        let mut keep_alive = crate::model::types::SseKeepAlive::Default;

        for expr in iter {
            // Parse keep_alive = <value>
            if let syn::Expr::Assign(assign) = expr
                && let syn::Expr::Path(ref p) = *assign.left
                    && p.path.is_ident("keep_alive") {
                        match *assign.right.clone() {
                            syn::Expr::Lit(syn::ExprLit {
                                lit: syn::Lit::Bool(ref b),
                                ..
                            }) => {
                                if !b.value {
                                    keep_alive = crate::model::types::SseKeepAlive::Disabled;
                                }
                            }
                            syn::Expr::Lit(syn::ExprLit {
                                lit: syn::Lit::Int(ref i),
                                ..
                            }) => {
                                keep_alive =
                                    crate::model::types::SseKeepAlive::Interval(i.base10_parse()?);
                            }
                            _ => {
                                return Err(syn::Error::new_spanned(
                                    &assign.right,
                                    "keep_alive must be a bool or integer",
                                ))
                            }
                        }
                        continue;
                    }
            return Err(syn::Error::new_spanned(
                expr,
                "unexpected argument in #[sse]",
            ));
        }

        return Ok(Some((path, keep_alive)));
    }
    Ok(None)
}

/// Extract `#[status(N)]` — override default HTTP status code.
pub fn extract_status(attrs: &[syn::Attribute]) -> syn::Result<Option<u16>> {
    for attr in attrs {
        if attr.path().is_ident("status") {
            let lit: syn::LitInt = attr.parse_args()?;
            return Ok(Some(lit.base10_parse()?));
        }
    }
    Ok(None)
}

/// Extract `#[returns(T)]` — explicit response type for custom wrappers.
pub fn extract_returns(attrs: &[syn::Attribute]) -> syn::Result<Option<syn::Type>> {
    for attr in attrs {
        if attr.path().is_ident("returns") {
            let ty: syn::Type = attr.parse_args()?;
            return Ok(Some(ty));
        }
    }
    Ok(None)
}

/// Extract `///` doc comments from attributes.
/// Rustc desugars `/// text` into `#[doc = "text"]`.
/// Returns (summary, description): first non-empty line → summary, remaining → description.
pub fn extract_doc_comments(attrs: &[syn::Attribute]) -> (Option<String>, Option<String>) {
    let doc_lines: Vec<String> = attrs
        .iter()
        .filter_map(|attr| {
            if attr.path().is_ident("doc")
                && let syn::Meta::NameValue(nv) = &attr.meta
                    && let syn::Expr::Lit(syn::ExprLit {
                        lit: syn::Lit::Str(lit_str),
                        ..
                    }) = &nv.value
                    {
                        return Some(lit_str.value());
                    }
            None
        })
        .collect();

    if doc_lines.is_empty() {
        return (None, None);
    }

    // First non-empty trimmed line is the summary
    let mut summary = None;
    let mut desc_start = 0;
    for (i, line) in doc_lines.iter().enumerate() {
        let trimmed = line.trim();
        if !trimmed.is_empty() {
            summary = Some(trimmed.to_string());
            desc_start = i + 1;
            break;
        }
    }

    // Skip empty lines between summary and description
    while desc_start < doc_lines.len() && doc_lines[desc_start].trim().is_empty() {
        desc_start += 1;
    }

    // Remaining non-empty lines form the description
    let desc_lines: Vec<&str> = doc_lines[desc_start..].iter().map(|l| l.trim()).collect();
    let description = if desc_lines.is_empty() || desc_lines.iter().all(|l| l.is_empty()) {
        None
    } else {
        Some(desc_lines.join("\n").trim().to_string())
    };

    (summary, description)
}

/// Detect standard `#[deprecated]` attribute.
pub fn is_deprecated(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|a| a.path().is_ident("deprecated"))
}

/// One `#[ws]` size limit (`max_message_size` / `max_frame_size`).
pub enum WsLimit {
    /// `max_message_size = 64 * 1024` — any expression of type `usize`.
    Expr(syn::Expr),
    /// `max_message_size = "method"` — a sync `&self -> usize` method of the
    /// same impl block (plain, or a `#[request_helper]`), called at each
    /// upgrade: the value comes from a `#[config]` field, an injected bean,
    /// or the request — the method may borrow the route's own parameters
    /// (`&Path<..>`, the identity), matched by type.
    Method(syn::LitStr),
}

/// A parsed `#[ws("/path")]` /
/// `#[ws("/path", protocols = [..], max_message_size = .., max_frame_size = ..)]`.
pub struct WsAttr {
    pub path: String,
    /// Subprotocols the route supports, in decreasing order of preference.
    /// Each element is an expression of type `&'static str`.
    pub protocols: Vec<syn::Expr>,
    /// Largest message (in bytes) the session accepts; `None` = the default.
    pub max_message_size: Option<WsLimit>,
    /// Largest frame (in bytes) the session accepts; `None` = the default.
    pub max_frame_size: Option<WsLimit>,
}

const WS_UNKNOWN_ARGUMENT: &str = "unknown #[ws] argument: expected `protocols = [..]`, \
     `max_message_size = ..` or `max_frame_size = ..`";

fn parse_ws_limit(value: &syn::Expr) -> WsLimit {
    match value {
        syn::Expr::Lit(syn::ExprLit {
            lit: syn::Lit::Str(method),
            ..
        }) => WsLimit::Method(method.clone()),
        other => WsLimit::Expr(other.clone()),
    }
}

/// Extract `#[ws("/path")]` and its optional `key = value` arguments.
pub fn extract_ws_attr(attrs: &[syn::Attribute]) -> syn::Result<Option<WsAttr>> {
    for attr in attrs {
        if !attr.path().is_ident("ws") {
            continue;
        }
        let args: syn::punctuated::Punctuated<syn::Expr, syn::Token![,]> =
            attr.parse_args_with(syn::punctuated::Punctuated::parse_terminated)?;
        let mut iter = args.iter();
        let path = match iter.next() {
            Some(syn::Expr::Lit(syn::ExprLit {
                lit: syn::Lit::Str(lit_str),
                ..
            })) => lit_str.value(),
            _ => {
                return Err(syn::Error::new_spanned(
                    attr,
                    "#[ws] requires a path string as first argument",
                ))
            }
        };

        let mut protocols: Option<Vec<syn::Expr>> = None;
        let mut max_message_size: Option<WsLimit> = None;
        let mut max_frame_size: Option<WsLimit> = None;
        for expr in iter {
            let syn::Expr::Assign(assign) = expr else {
                return Err(syn::Error::new_spanned(expr, WS_UNKNOWN_ARGUMENT));
            };
            let key = match &*assign.left {
                syn::Expr::Path(p) => p.path.get_ident().map(|ident| ident.to_string()),
                _ => None,
            };
            let duplicate = |name: &str| {
                syn::Error::new_spanned(
                    &assign.left,
                    format!("duplicate `{name}` argument on #[ws]"),
                )
            };
            match key.as_deref() {
                Some("protocols") => {
                    if protocols.is_some() {
                        return Err(duplicate("protocols"));
                    }
                    let syn::Expr::Array(array) = &*assign.right else {
                        return Err(syn::Error::new_spanned(
                            &assign.right,
                            "`protocols` expects an array of `&'static str` — \
                             `protocols = [\"chat.v2\", \"chat.v1\"]`, most preferred first",
                        ));
                    };
                    if array.elems.is_empty() {
                        return Err(syn::Error::new_spanned(
                            array,
                            "`protocols` must list at least one subprotocol; \
                             drop the argument for a route that negotiates none",
                        ));
                    }
                    protocols = Some(array.elems.iter().cloned().collect());
                }
                Some("max_message_size") => {
                    if max_message_size.is_some() {
                        return Err(duplicate("max_message_size"));
                    }
                    max_message_size = Some(parse_ws_limit(&assign.right));
                }
                Some("max_frame_size") => {
                    if max_frame_size.is_some() {
                        return Err(duplicate("max_frame_size"));
                    }
                    max_frame_size = Some(parse_ws_limit(&assign.right));
                }
                _ => return Err(syn::Error::new_spanned(&assign.left, WS_UNKNOWN_ARGUMENT)),
            }
        }

        return Ok(Some(WsAttr {
            path,
            protocols: protocols.unwrap_or_default(),
            max_message_size,
            max_frame_size,
        }));
    }
    Ok(None)
}
