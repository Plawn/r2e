pub(crate) mod bean_attr;
pub(crate) mod controller_attr;
pub(crate) mod grpc_routes_attr;
pub(crate) mod main_attr;
pub(crate) mod module_attr;
pub(crate) mod producer_attr;
pub(crate) mod routes_attr;
pub(crate) mod test_suite_attr;
pub(crate) mod test_support;

use proc_macro::TokenStream;

/// Reject decorator markers placed above the transforming macro on an impl block.
///
/// Attribute macros expand top-down, so a decorator placed above `#[routes]` /
/// `#[bean]` / `#[grpc_routes]` would otherwise be silently dropped. Re-emits
/// the original tokens alongside the compile error so the real diagnostic is
/// not buried under "method not found" cascades.
pub(crate) fn deny_decorator_above_impl(name: &str, input: TokenStream) -> TokenStream {
    let Ok(item) = syn::parse::<syn::ItemImpl>(input.clone()) else {
        return input;
    };
    let has_transformer = item.attrs.iter().any(|a| {
        a.path().segments.last().is_some_and(|s| {
            s.ident == "routes" || s.ident == "bean" || s.ident == "grpc_routes"
        })
    });
    let msg = if has_transformer {
        format!(
            "#[{name}] is placed above the transforming macro — attribute macros expand \
             top-down, so the macro below never sees it and the decorator would be silently \
             dropped. Move #[{name}] BELOW #[routes]/#[bean]/#[grpc_routes]."
        )
    } else {
        format!(
            "#[{name}] on an impl block does nothing on its own — it is consumed by \
             #[routes] (or #[bean]). Add the consuming macro above the impl block, with \
             #[{name}] below it."
        )
    };
    let err: TokenStream = syn::Error::new(proc_macro2::Span::call_site(), msg)
        .to_compile_error()
        .into();
    let mut out = err;
    out.extend(input);
    out
}
