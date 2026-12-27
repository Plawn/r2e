use quote::quote;
use syn::Type;

/// Check if a type is `Option<T>`.
pub fn is_option_type(ty: &Type) -> bool {
    unwrap_option_type(ty).is_some()
}

/// Map a `syn::Type` to an OpenAPI primitive type string by inspecting the last
/// path segment. Shared between OpenAPI route metadata, `FromMultipart`, and
/// `Params` derives so every surface classifies primitives identically.
pub(crate) fn type_to_openapi_str(ty: &Type) -> &'static str {
    if let Type::Path(type_path) = ty
        && let Some(segment) = type_path.path.segments.last()
    {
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

/// Check whether `ty` is a path type whose last segment ident equals `name`.
///
/// Matches `Name`, `a::b::Name`, `Name<T>`, etc. — but not `NotName`, `NameExt`,
/// or types with a different last segment. Non-path types always return `false`.
pub fn type_last_segment_is(ty: &Type, name: &str) -> bool {
    matches!(ty, Type::Path(p) if p.path.segments.last().is_some_and(|s| s.ident == name))
}

/// Check whether `ty` is a `Result<_, _>`-shaped type, matching any of the
/// framework's Result aliases (`Result`, `ApiResult`, `JsonResult`).
pub fn is_result_like(ty: &Type) -> bool {
    let Type::Path(p) = ty else { return false };
    let Some(last) = p.path.segments.last() else {
        return false;
    };
    matches!(
        last.ident.to_string().as_str(),
        "Result" | "ApiResult" | "JsonResult"
    )
}

/// Return `true` if `ty` is the unit type `()`.
pub fn is_unit_type(ty: &Type) -> bool {
    matches!(ty, Type::Tuple(t) if t.elems.is_empty())
}

/// If `ty` is a `Result`-shaped type (`Result`/`ApiResult`/`JsonResult`),
/// return its first (`Ok`) type argument. Returns `None` for non-`Result`
/// types or aliases with no angle-bracketed arguments.
pub fn result_ok_type(ty: &Type) -> Option<&Type> {
    if !is_result_like(ty) {
        return None;
    }
    let Type::Path(p) = ty else { return None };
    let last = p.path.segments.last()?;
    let syn::PathArguments::AngleBracketed(args) = &last.arguments else {
        return None;
    };
    args.args.iter().find_map(|a| match a {
        syn::GenericArgument::Type(t) => Some(t),
        _ => None,
    })
}

/// The `X` of a function declared `-> Result<X, E>` — last path segment
/// `Result`, exactly two type arguments — or `None` for any other output
/// (`Result<X>` aliases, `tonic::Result<X>`, a non-`Result` type). The
/// error-projection codegen (`#[grpc_routes]`, MCP members) rewrites only
/// this spelling, where the error type is named and can be probed.
pub fn two_arg_result_ok_type(output: &syn::ReturnType) -> Option<&Type> {
    let syn::ReturnType::Type(_, ty) = output else {
        return None;
    };
    result_ok_err_types(ty).map(|(ok, _)| ok)
}

/// Extract the single type argument `T` from a path type whose last segment
/// equals `name` (e.g. `Json<T>`, `Params<T>`, `Option<T>`).
pub fn unwrap_single_generic_arg<'a>(ty: &'a Type, name: &str) -> Option<&'a Type> {
    if !type_last_segment_is(ty, name) {
        return None;
    }
    let Type::Path(type_path) = ty else {
        return None;
    };
    let syn::PathArguments::AngleBracketed(args) = &type_path.path.segments.last()?.arguments
    else {
        return None;
    };
    match args.args.first() {
        Some(syn::GenericArgument::Type(inner)) => Some(inner),
        _ => None,
    }
}

/// Unwrap `Result<T, E>` / `ApiResult<T>` / `JsonResult<T>` to `T`, leaving
/// every other type unchanged.
pub fn unwrap_result_type(ty: &Type) -> &Type {
    result_ok_type(ty).unwrap_or(ty)
}

/// Extract `T` from `Json<T>` (including fully-qualified paths).
pub fn unwrap_json_type(ty: &Type) -> Option<&Type> {
    unwrap_single_generic_arg(ty, "Json")
}

/// If `ty` is `Option<X>` (or `std::option::Option<X>`), return `Some(X)`.
/// Otherwise, return `None`.
pub fn unwrap_option_type(ty: &Type) -> Option<&Type> {
    let Type::Path(type_path) = ty else {
        return None;
    };
    let segments = &type_path.path.segments;

    // Match `Option<X>` or `std::option::Option<X>`
    let last = segments.last()?;
    if last.ident != "Option" {
        return None;
    }

    let syn::PathArguments::AngleBracketed(args) = &last.arguments else {
        return None;
    };

    if args.args.len() != 1 {
        return None;
    }

    match &args.args[0] {
        syn::GenericArgument::Type(inner) => Some(inner),
        _ => None,
    }
}

/// Convert a snake_case name to PascalCase.
pub fn to_pascal_case(s: &str) -> String {
    s.split('_')
        .map(|word| {
            let mut chars = word.chars();
            match chars.next() {
                None => String::new(),
                Some(c) => c.to_uppercase().collect::<String>() + chars.as_str(),
            }
        })
        .collect()
}

/// The single diagnostic every host emits for a `name = "..."` bean qualifier.
///
/// R2E has no named beans: the graph is keyed by type, and the only way to have
/// two beans of the same underlying type is to give them two types. Emitted
/// verbatim by `#[inject(name = ...)]` (every host) and by
/// `#[producer(name = ...)]`, so the fix reads identically everywhere.
pub const NAMED_BEAN_MSG: &str =
    "named beans are not supported: R2E has no bean qualifiers — the bean graph is keyed by type\n\
     \n  declare a newtype instead, and inject it by type:\
     \n\
     \n    #[derive(Clone)]\
     \n    pub struct ReadPool(pub PgPool);\
     \n\
     \n    #[producer] fn read_pool(..) -> ReadPool { .. }\
     \n    #[inject] pool: ReadPool,";

/// True when an `#[inject(...)]` attribute carries a `name = "..."` argument.
///
/// Parse failures answer `false`: the host's own argument validation reports
/// them, and a malformed attribute is not a named-bean declaration.
fn inject_has_name(attr: &syn::Attribute) -> bool {
    let syn::Meta::List(list) = &attr.meta else {
        return false;
    };
    let mut found = false;
    let _ = list.parse_nested_meta(|meta| {
        if meta.path.is_ident("name") {
            found = true;
        }
        // Consume `= <value>` so parsing reaches every argument.
        if meta.input.peek(syn::Token![=]) {
            let _: syn::Expr = meta.value()?.parse()?;
        }
        Ok(())
    });
    found
}

/// Reject `#[inject(name = "...")]` on any host — fields or parameters.
///
/// The single shared rejection: controllers, `#[bean]` / `#[producer]` params,
/// `#[derive(Bean)]`, `#[derive(DecoratorBean)]` and
/// `#[derive(BackgroundService)]` fields all call it, so the message is the same
/// wherever a user reaches for a qualifier.
pub fn reject_named_inject(attrs: &[syn::Attribute]) -> syn::Result<()> {
    for attr in attrs {
        if attr.path().is_ident("inject") && inject_has_name(attr) {
            return Err(syn::Error::new_spanned(attr, NAMED_BEAN_MSG));
        }
    }
    Ok(())
}

/// Validate `#[inject(...)]` arguments on a **bean-like** host: `#[bean]` and
/// `#[producer]` parameters, `#[derive(Bean)]` / `#[derive(DecoratorBean)]` /
/// `#[derive(BackgroundService)]` fields.
///
/// These hosts are app-scoped only, so `#[inject]` takes no arguments at all —
/// `identity` / `request` are `#[controller]`-only request scopes and
/// `name = "..."` does not exist anywhere.
pub fn check_bean_inject_args(attrs: &[syn::Attribute]) -> syn::Result<()> {
    reject_named_inject(attrs)?;
    for attr in attrs {
        if !attr.path().is_ident("inject") {
            continue;
        }
        if matches!(attr.meta, syn::Meta::List(_)) {
            return Err(syn::Error::new_spanned(
                attr,
                "`#[inject(...)]` takes no arguments here: this host is app-scoped\n\
                 \n  #[inject]  — clone an app-scoped bean\
                 \n\
                 \n`identity` / `request` are request scopes, available on `#[controller]` fields only.",
            ));
        }
    }
    Ok(())
}

/// Parse a `#[config("app.key")]` attribute against its declared type, producing
/// the key and a stringified type name.
pub fn parse_config_field(attr: &syn::Attribute, ty: &Type) -> syn::Result<(String, String)> {
    let key: syn::LitStr = attr.parse_args()?;
    let key = key.value();
    let ty_name = quote!(#ty).to_string();
    Ok((key, ty_name))
}

/// Parse a `#[live_config("app.key")]` attribute against its declared type,
/// producing the key and a stringified type name.
///
/// Same shape as [`parse_config_field`], but a bare `#[live_config]` gets a
/// targeted error instead of syn's generic "expected attribute arguments"
/// message.
pub fn parse_live_config_field(attr: &syn::Attribute, ty: &Type) -> syn::Result<(String, String)> {
    if !matches!(attr.meta, syn::Meta::List(_)) {
        return Err(syn::Error::new_spanned(
            attr,
            "#[live_config] requires a config key:\n\
             \n  #[live_config(\"app.key\")] url: LiveConfig<String>",
        ));
    }
    parse_config_field(attr, ty)
}

/// Build the actionable remediation sentence appended to a required-config
/// panic message.
///
/// The `R2E_` overlay mapping is strict (`_`→`.`, nothing else), so a key
/// containing `-` or an in-segment `_` (`database.min-idle`,
/// `database.max_idle`) is **not** addressable via any `R2E_` var — those
/// keys point at YAML / `${VAR}` placeholders. Purely dotted keys name their
/// full working var, `R2E_` prefix included (unprefixed env vars are ignored
/// by the overlay).
pub fn config_hint_sentence(key: &str) -> String {
    if key.contains('-') || key.contains('_') {
        "Add it to application.yaml (keys containing '-' or '_' are not addressable via R2E_ env vars; use a ${VAR} placeholder for env-driven values).".to_string()
    } else {
        let env = key.replace('.', "_").to_uppercase();
        format!("Add it to application.yaml or set env var `R2E_{env}`.")
    }
}

/// Parse `#[config_section(prefix = "...")]` and return the prefix string.
pub fn parse_config_section_prefix(attr: &syn::Attribute) -> syn::Result<String> {
    let mut prefix: Option<String> = None;
    if let syn::Meta::List(_) = &attr.meta {
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("prefix") {
                let value = meta.value()?;
                let lit: syn::LitStr = value.parse()?;
                prefix = Some(lit.value());
                Ok(())
            } else {
                Err(meta.error("expected `prefix` in #[config_section(prefix = \"...\")]"))
            }
        })?;
    }
    prefix.ok_or_else(|| {
        syn::Error::new_spanned(
            attr,
            "#[config_section] requires a prefix: #[config_section(prefix = \"app\")]",
        )
    })
}

/// Rewrite every `'_` (inferred) lifetime in a type to `'static`, so the type
/// can appear in a where-clause bound (E0637 forbids `'_` there).
///
/// Used for `#[managed]` parameter types like `&mut Tx<'_, Sqlite>`: the
/// handler's expression position infers the lifetime, but the generated
/// `Ty: ManagedResource<S>` bound must name it — and `ManagedResource`
/// resources are `'static` by construction.
pub fn staticize_lifetimes(ty: &Type) -> Type {
    use syn::visit_mut::VisitMut;
    struct Staticize;
    impl VisitMut for Staticize {
        fn visit_lifetime_mut(&mut self, lt: &mut syn::Lifetime) {
            if lt.ident == "_" {
                lt.ident = syn::Ident::new("static", lt.ident.span());
            }
        }
    }
    let mut ty = ty.clone();
    Staticize.visit_type_mut(&mut ty);
    ty
}

/// Split a literal `Result<T, E>` into `(T, E)`.
///
/// Only a path whose last segment is `Result` with exactly two angle-bracketed
/// type arguments matches. Single-argument aliases (`ApiResult<T>`,
/// `JsonResult<T>`) deliberately do NOT: bean and producer constructors need
/// both halves (`Self::Error` is the second), and an alias hides one of them.
pub fn result_ok_err_types(ty: &Type) -> Option<(&Type, &Type)> {
    let Type::Path(p) = ty else { return None };
    let last = p.path.segments.last()?;
    if last.ident != "Result" {
        return None;
    }
    let syn::PathArguments::AngleBracketed(args) = &last.arguments else {
        return None;
    };
    let tys: Vec<&Type> = args
        .args
        .iter()
        .filter_map(|a| match a {
            syn::GenericArgument::Type(t) => Some(t),
            _ => None,
        })
        .collect();
    if tys.len() == 2 && args.args.len() == 2 {
        Some((tys[0], tys[1]))
    } else {
        None
    }
}

/// Reject a **single-argument** `Result<T>` alias where the macro has to split
/// `Result<T, E>` into its two halves.
///
/// [`result_ok_err_types`] matches tokens, not resolved types: it demands a
/// literal `Result<T, E>` because `Producer::Error` / `Bean::Error` is the
/// second half and an alias hides it. `anyhow::Result<Pool>`,
/// `std::io::Result<Pool>` and any `Result<T>` alias therefore fall through to
/// the *infallible* arm — and the bean silently gets registered under the type
/// `anyhow::Result<Pool>` instead of `Pool`, with `Error = Infallible` and a
/// `?` in the body that no longer compiles for a reason nobody can read.
///
/// So the declaration is the error: the last path segment says `Result` and
/// exactly one type argument follows, which no fallible R2E constructor ever
/// spells. `host` names the macro in the message.
pub fn reject_single_arg_result_alias(ty: &Type, host: &str) -> syn::Result<()> {
    let Type::Path(p) = ty else { return Ok(()) };
    let Some(last) = p.path.segments.last() else {
        return Ok(());
    };
    if last.ident != "Result" {
        return Ok(());
    }
    let syn::PathArguments::AngleBracketed(args) = &last.arguments else {
        return Ok(());
    };
    let type_args = args
        .args
        .iter()
        .filter(|a| matches!(a, syn::GenericArgument::Type(_)))
        .count();
    if type_args != 1 || args.args.len() != 1 {
        return Ok(());
    }
    let rendered = quote!(#ty).to_string().replace(' ', "");
    Err(syn::Error::new_spanned(
        ty,
        format!(
            "{host} cannot read `{rendered}`: a one-argument `Result` alias hides the error \
             type\n\n\
             R2E splits a literal `Result<T, E>` into the produced bean (`T`) and the boot \
             error (`E`) by matching tokens — it cannot resolve the alias, and treating this \
             as a plain type would register the bean under `{rendered}` itself.\n\n\
             \x20 hint: spell both halves out — `-> Result<T, anyhow::Error>` — or return the \
             value directly with `-> T` if construction cannot fail"
        ),
    ))
}

/// Extract raw `///` (`#[doc = "..."]`) lines from `attrs`, preserving order.
pub fn extract_doc_lines(attrs: &[syn::Attribute]) -> Vec<String> {
    attrs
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
        .collect()
}

/// Reject an `unsafe fn` that R2E's generated code is the *only* caller of.
///
/// `#[producer]` and the `#[bean]` constructor are invoked from a generated
/// safe method (`Producer::produce` / `Bean::build`), which has no way to
/// discharge an `unsafe` contract: the DI container calls it, nobody else, and
/// the container knows nothing about the invariants the `unsafe` keyword is
/// asking the caller to uphold. Re-emitting the `unsafe fn` and calling it from
/// safe code would either be a hard E0133 (what shipped before this check) or,
/// with an `unsafe { }` block added, a silent discharge of a contract on the
/// user's behalf. Neither is honest, so the declaration itself is the error
/// (task #985).
///
/// `host` names the macro in the message (`#[producer]` / `#[bean]`), `callee`
/// names the generated caller.
pub fn reject_unsafe_constructor(
    sig: &syn::Signature,
    host: &str,
    callee: &str,
) -> syn::Result<()> {
    let Some(unsafety) = &sig.unsafety else {
        return Ok(());
    };
    Err(syn::Error::new_spanned(
        unsafety,
        format!(
            "{host} cannot be applied to an `unsafe fn`\n\n\
             R2E generates `{callee}`, a safe method that is the only caller. \
             The bean graph cannot discharge an `unsafe` contract — it knows \
             nothing about the invariants the keyword asks the caller to \
             uphold.\n\n\
             \x20 hint: drop `unsafe` from the signature and wrap the unsafe \
             work in an `unsafe {{ }}` block inside the body, where you can \
             write the SAFETY comment that justifies it"
        ),
    ))
}
