//! Scanning and validation for lifecycle hook attributes (`#[post_construct]`,
//! `#[pre_destroy]`, `#[on_start]`) on `#[bean]` and `#[routes]` impl blocks.

use syn::{FnArg, ImplItem, ItemImpl, ReturnType};

use crate::util::type_utils::is_result_like;

/// One lifecycle (`#[post_construct]` / `#[pre_destroy]`) method's dispatch
/// shape.
pub(crate) struct LifecycleMethod {
    pub fn_name: syn::Ident,
    pub is_async: bool,
    pub returns_result: bool,
}

/// Back-compat alias: `#[post_construct]` methods.
pub(crate) type PostConstructMethod = LifecycleMethod;
/// `#[pre_destroy]` methods (same shape/rules as post-construct).
pub(crate) type PreDestroyMethod = LifecycleMethod;

/// One `#[on_start]` method: the shared lifecycle dispatch shape plus the
/// declared `order` (ascending, default `0`) and the `once` flag.
pub(crate) struct OnStartMethod {
    pub method: LifecycleMethod,
    pub order: i32,
    /// `#[on_start(once)]` — run on the first startup of the PROCESS only.
    /// Composes with `order`: a once-hook keeps its place in the ordering, it
    /// simply returns early on later hot-patch cycles.
    pub once: bool,
}

/// Scan all `&self` methods in an impl block for a lifecycle attribute
/// (`attr` = `"post_construct"` or `"pre_destroy"`). Validates `&self`-only
/// (no extra parameters). `human` names the attribute in the error message.
fn scan_lifecycle_methods(
    item_impl: &ItemImpl,
    attr: &str,
    human: &str,
) -> syn::Result<Vec<LifecycleMethod>> {
    Ok(scan_lifecycle_methods_with_attr(item_impl, attr, human)?
        .into_iter()
        .map(|(m, _)| m)
        .collect())
}

/// [`scan_lifecycle_methods`], but also returning the matched attribute so a
/// caller can parse its arguments (`#[on_start(order = N)]`).
fn scan_lifecycle_methods_with_attr(
    item_impl: &ItemImpl,
    attr: &str,
    human: &str,
) -> syn::Result<Vec<(LifecycleMethod, syn::Attribute)>> {
    let mut methods = Vec::new();

    for item in &item_impl.items {
        if let ImplItem::Fn(method) = item {
            let has_self = method
                .sig
                .inputs
                .iter()
                .any(|arg| matches!(arg, FnArg::Receiver(_)));
            if !has_self {
                continue;
            }

            let Some(marker) = method.attrs.iter().find(|a| a.path().is_ident(attr)) else {
                continue;
            };

            let param_count = method.sig.inputs.len();
            if param_count > 1 {
                return Err(syn::Error::new_spanned(
                    &method.sig,
                    format!("{human} method must take only `&self` — no additional parameters"),
                ));
            }

            let is_async = method.sig.asyncness.is_some();
            let returns_result = match &method.sig.output {
                ReturnType::Default => false,
                ReturnType::Type(_, ty) => is_result_like(ty),
            };

            methods.push((
                LifecycleMethod {
                    fn_name: method.sig.ident.clone(),
                    is_async,
                    returns_result,
                },
                marker.clone(),
            ));
        }
    }

    Ok(methods)
}

/// Scan all `&self` methods in an impl block for `#[post_construct]`.
pub(crate) fn scan_post_construct_methods(
    item_impl: &ItemImpl,
) -> syn::Result<Vec<PostConstructMethod>> {
    scan_lifecycle_methods(item_impl, "post_construct", "#[post_construct]")
}

/// Scan all `&self` methods in an impl block for `#[pre_destroy]`.
pub(crate) fn scan_pre_destroy_methods(item_impl: &ItemImpl) -> syn::Result<Vec<PreDestroyMethod>> {
    scan_lifecycle_methods(item_impl, "pre_destroy", "#[pre_destroy]")
}

/// Parse `#[on_start]` / `#[on_start(order = N)]` / `#[on_start(once)]` /
/// `#[on_start(once, order = N)]`. `N` is an `i32` literal, optionally
/// negative; the bare form means `order = 0` and `once = false`.
fn parse_on_start_args(attr: &syn::Attribute) -> syn::Result<(i32, bool)> {
    if matches!(attr.meta, syn::Meta::Path(_)) {
        return Ok((0, false));
    }
    let mut order = 0i32;
    let mut once = false;
    attr.parse_nested_meta(|meta| {
        if meta.path.is_ident("once") {
            if once {
                return Err(meta.error("duplicate `once` in #[on_start(...)]"));
            }
            once = true;
            return Ok(());
        }
        if !meta.path.is_ident("order") {
            return Err(meta.error(
                "unsupported #[on_start] argument — expected `order = <int>` and/or `once`",
            ));
        }
        let value = meta.value()?;
        let negative = value.peek(syn::Token![-]);
        if negative {
            value.parse::<syn::Token![-]>()?;
        }
        let lit: syn::LitInt = value.parse()?;
        let magnitude: i32 = lit.base10_parse()?;
        order = if negative { -magnitude } else { magnitude };
        Ok(())
    })?;
    Ok((order, once))
}

/// Scan all `&self` methods in an impl block for `#[on_start]`.
pub(crate) fn scan_on_start_methods(item_impl: &ItemImpl) -> syn::Result<Vec<OnStartMethod>> {
    scan_lifecycle_methods_with_attr(item_impl, "on_start", "#[on_start]")?
        .into_iter()
        .map(|(method, attr)| {
            let (order, once) = parse_on_start_args(&attr)?;
            Ok(OnStartMethod {
                method,
                order,
                once,
            })
        })
        .collect()
}

/// Enforce the full lifecycle conflict matrix on a `#[bean]` impl: none of
/// `#[post_construct]`, `#[pre_destroy]`, or `#[on_start]` may be combined
/// with another lifecycle hook or transverse marker (`#[scheduled]`,
/// `#[consumer]`, `#[async_exec]`, `#[intercept]`) on the same method.
pub(crate) fn reject_bean_lifecycle_clashes(item_impl: &ItemImpl) -> syn::Result<()> {
    const MATRIX: &[(&str, &[&str], &str)] = &[
        (
            "post_construct",
            &[
                "pre_destroy",
                "on_start",
                "scheduled",
                "consumer",
                "async_exec",
                "intercept",
            ],
            "#[post_construct] cannot be combined with #[pre_destroy], #[on_start], \
             #[scheduled], #[consumer], #[async_exec], or #[intercept] on the same method — \
             it is a plain initialization hook that runs once at graph construction",
        ),
        (
            "pre_destroy",
            &[
                "post_construct",
                "on_start",
                "scheduled",
                "consumer",
                "async_exec",
                "intercept",
            ],
            "#[pre_destroy] cannot be combined with #[post_construct], #[on_start], \
             #[scheduled], #[consumer], #[async_exec], or #[intercept] on the same method — \
             it is a plain disposal hook that runs once at shutdown",
        ),
        (
            "on_start",
            &[
                "post_construct",
                "pre_destroy",
                "scheduled",
                "consumer",
                "async_exec",
                "intercept",
            ],
            "#[on_start] cannot be combined with #[post_construct], #[pre_destroy], \
             #[scheduled], #[consumer], #[async_exec], or #[intercept] on the same \
             method — it is a plain startup observer that runs once at boot",
        ),
    ];

    for item in &item_impl.items {
        let ImplItem::Fn(m) = item else { continue };
        for &(hook, forbidden, message) in MATRIX {
            if !m.attrs.iter().any(|a| a.path().is_ident(hook)) {
                continue;
            }
            if m.attrs
                .iter()
                .any(|a| forbidden.iter().any(|f| a.path().is_ident(f)))
            {
                return Err(syn::Error::new_spanned(&m.sig, message));
            }
        }
    }
    Ok(())
}
