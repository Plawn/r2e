//! Shared `TestApp` boot-argument validation and codegen helpers used by
//! `#[r2e::test]` (`attrs/main_attr.rs`) and `#[r2e::test_suite]`
//! (`attrs/test_suite_attr.rs`).

use proc_macro2::TokenStream as TokenStream2;
use quote::quote;

use crate::util::runtime_args::{KeyedExpr, KeyedFlag, KeyedTypes};

/// Reject boot-only arguments (`env`, `with`, `resources`, `jwt`) when
/// `app = <App type>` is absent.
pub(crate) fn reject_app_only_args(
    env_expr: Option<&KeyedExpr>,
    with_expr: Option<&KeyedExpr>,
    resources: Option<&KeyedTypes>,
    jwt_key: Option<&KeyedFlag>,
    with_examples: bool,
) -> Option<syn::Error> {
    if let Some(env) = env_expr {
        let msg = if with_examples {
            "`env = ...` requires `app = <App type>` — the environment is handed to \
             `App::build`, so there is nothing to boot it into:\n\n\
             \x20 #[r2e::test(app = MyApp, env = ENV.get().await)]"
        } else {
            "`env = ...` requires `app = <App type>` — the environment is handed to \
             `App::build`, so there is nothing to boot it into"
        };
        return Some(syn::Error::new_spanned(env, msg));
    }
    if let Some(with) = with_expr {
        return Some(syn::Error::new_spanned(
            with,
            "`with = ...` requires `app = <App type>` — the hook pre-configures the \
             `AppBuilder` of the app being booted",
        ));
    }
    if let Some(resources) = resources {
        let msg = if with_examples {
            "`resources(...)` requires `app = <App type>` — a resource is started for, \
             and wired into, the app being booted:\n\n\
             \x20 #[r2e::test(app = MyApp, resources(Db))]"
        } else {
            "`resources(...)` requires `app = <App type>` — a resource is started for, \
             and wired into, the app being booted"
        };
        return Some(syn::Error::new_spanned(resources, msg));
    }
    if let Some(jwt) = jwt_key {
        return Some(syn::Error::new_spanned(
            jwt,
            "`jwt = ...` requires `app = <App type>` — it turns the harness's `TestJwt` \
             wiring off on the booted app",
        ));
    }
    None
}

/// Emit `(start_resources, boot_stmt)` binding `let __r2e_test_app = ...;`
/// for an `app = <App type>` test or test suite.
pub(crate) fn emit_test_app_boot(
    test_crate: &TokenStream2,
    app_ty: &syn::Path,
    with_expr: Option<&syn::Expr>,
    env_expr: Option<&syn::Expr>,
    resources: Option<&KeyedTypes>,
    jwt: bool,
) -> (TokenStream2, TokenStream2) {
    let configure: TokenStream2 = match with_expr {
        Some(expr) => quote! { #expr },
        None => quote! { |__r2e_b| __r2e_b },
    };
    let (start_resources, configure, adopt_resources) = match resources {
        Some(resources) => (
            resources.start_tokens(test_crate),
            quote! { __r2e_resources.configure(#configure) },
            quote! { .with_resources(__r2e_resources) },
        ),
        None => (quote! {}, configure, quote! {}),
    };
    let boot_call = match (jwt, env_expr) {
        (true, None) => quote! { #test_crate::TestApp::boot_with::<#app_ty>(#configure).await },
        (false, None) => quote! { #test_crate::TestApp::boot_plain::<#app_ty>(#configure).await },
        (true, Some(env)) => {
            quote! { #test_crate::TestApp::boot_with_env::<#app_ty>(#env, #configure).await }
        }
        (false, Some(env)) => {
            quote! { #test_crate::TestApp::boot_plain_env::<#app_ty>(#env, #configure).await }
        }
    };
    let boot_stmt = quote! { let __r2e_test_app = #boot_call #adopt_resources; };
    (start_resources, boot_stmt)
}
