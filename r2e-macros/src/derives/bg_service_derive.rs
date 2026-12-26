//! `#[derive(BackgroundService)]` — generates `impl ServiceComponent`.
//!
//! Mirrors the field resolution of `#[controller(...)]` (struct-level
//! identity is not supported here — background services have no request
//! context). The user implements an async `run(&self, rt::CancelToken)`
//! method on the struct; the derive wires `type Deps` + `config_keys` +
//! `from_context` + `start`.

use proc_macro::TokenStream;
use proc_macro2::TokenStream as TokenStream2;
use quote::quote;
use syn::{parse_macro_input, Data, DeriveInput, Fields};

use crate::model::field_resolver::{
    classify_fields, ClassifyOpts, FieldKind,
};
use crate::util::crate_path::r2e_core_path;

pub fn expand(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    match generate(&input) {
        Ok(output) => output.into(),
        Err(err) => err.to_compile_error().into(),
    }
}

fn generate(input: &DeriveInput) -> syn::Result<TokenStream2> {
    let name = &input.ident;
    let name_str = name.to_string();
    let krate = r2e_core_path();

    // Phase 4: services construct from the bean graph by type — a named state
    // no longer exists. Reject the removed `#[service(state = ...)]` attribute
    // with a migration hint. Accepted arguments: `enabled = "…"`,
    // `stop = "early" | "after_drain"`, `order = N` (after-drain only).
    let mut enabled_gate: Option<syn::LitStr> = None;
    let mut stop_phase: Option<(syn::LitStr, StopPhaseArg)> = None;
    let mut stop_order: Option<syn::LitInt> = None;
    for attr in &input.attrs {
        if attr.path().is_ident("service") {
            attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("state") {
                    Err(meta.error(
                        "`#[service(state = ...)]` was removed — background services are \
                         constructed from the bean graph by type; drop the attribute and make \
                         sure every #[inject] field type is provided/registered on the AppBuilder",
                    ))
                } else if meta.path.is_ident("enabled") {
                    if enabled_gate.is_some() {
                        return Err(meta.error("duplicate `enabled` in #[service(...)]"));
                    }
                    enabled_gate = Some(meta.value()?.parse::<syn::LitStr>()?);
                    Ok(())
                } else if meta.path.is_ident("stop") {
                    if stop_phase.is_some() {
                        return Err(meta.error("duplicate `stop` in #[service(...)]"));
                    }
                    let lit = meta.value()?.parse::<syn::LitStr>()?;
                    let phase = match lit.value().as_str() {
                        "early" => StopPhaseArg::Early,
                        "after_drain" => StopPhaseArg::AfterDrain,
                        other => {
                            return Err(syn::Error::new_spanned(
                                &lit,
                                format!(
                                    "unknown stop phase `{other}` in #[service(stop = ...)] — \
                                     expected \"early\" (cancelled before the HTTP drain, the \
                                     default) or \"after_drain\" (cancelled once in-flight \
                                     requests have finished)"
                                ),
                            ))
                        }
                    };
                    stop_phase = Some((lit, phase));
                    Ok(())
                } else if meta.path.is_ident("order") {
                    if stop_order.is_some() {
                        return Err(meta.error("duplicate `order` in #[service(...)]"));
                    }
                    stop_order = Some(meta.value()?.parse::<syn::LitInt>()?);
                    Ok(())
                } else {
                    Err(meta.error(
                        "unknown attribute in #[service(...)] — expected `enabled = \"<field or \
                         method>\"`, `stop = \"early\" | \"after_drain\"` or `order = <i32>`",
                    ))
                }
            })?;
        }
    }

    // `order` only means something on the after-drain lane; on the early lane
    // every service is cancelled at once, so an order there is a silent no-op
    // the author would mistake for sequencing.
    if let Some(order) = &stop_order
        && !matches!(stop_phase, Some((_, StopPhaseArg::AfterDrain))) {
            return Err(syn::Error::new_spanned(
                order,
                "#[service(order = …)] requires `stop = \"after_drain\"`: early services are \
                 all cancelled together before the HTTP drain, so they have no stop order",
            ));
        }
    let stop_fns = stop_fns(
        &krate,
        stop_phase.as_ref().map(|(_, p)| *p),
        stop_order.as_ref(),
    );

    let fields = match &input.data {
        Data::Struct(data) => match &data.fields {
            Fields::Named(named) => &named.named,
            Fields::Unit => {
                return generate_unit_impl(name, &krate, enabled_gate.as_ref(), &stop_fns);
            }
            _ => {
                return Err(syn::Error::new_spanned(
                    name,
                    "#[derive(BackgroundService)] requires named fields or a unit struct",
                ))
            }
        },
        _ => {
            return Err(syn::Error::new_spanned(
                name,
                "#[derive(BackgroundService)] only works on structs",
            ))
        }
    };

    let classified = classify_fields(
        fields.iter(),
        &ClassifyOpts {
            allow_default: false,
            context_label: "background service",
        },
    )?;

    let owner = format!("background service `{name_str}`");
    let resolved = crate::model::field_resolver::resolve_struct_fields(
        &classified,
        &quote! { __ctx },
        &owner,
        &krate,
        true,
    );
    let field_inits = &resolved.field_inits;
    let deps_type = resolved.deps_type(&krate);
    let config_keys_fn = resolved.config_keys_fn(&krate);
    let config_sections_fn = resolved.config_sections_fn(&krate);

    // `#[service(enabled = "name")]`: `name` is resolved against the struct's
    // own fields first (the common case — a `#[config("…")] enabled: bool`
    // flag, whose config key then becomes the logged gate label), and read as a
    // `&self` method otherwise. Nothing else can name a `bool` here, so the two
    // forms cannot be confused with each other.
    let enabled_fns = match &enabled_gate {
        None => quote! {},
        Some(lit) => {
            let raw = lit.value();
            let mut ident: syn::Ident = syn::parse_str(&raw).map_err(|_| {
                syn::Error::new_spanned(
                    lit,
                    "#[service(enabled = \"…\")] expects the name of a `bool` field or of a \
                     `&self` method returning `bool`",
                )
            })?;
            ident.set_span(lit.span());
            let field = classified.iter().find(|cf| *cf.name == ident);
            let (expr, label) = match field {
                Some(cf) => {
                    let label = match &cf.kind {
                        // A config-backed flag: name the KEY, which is the
                        // switch an operator actually flips.
                        FieldKind::Config { key, .. } | FieldKind::LiveConfig { key, .. } => {
                            key.clone()
                        }
                        _ => raw.clone(),
                    };
                    (quote! { self.#ident }, label)
                }
                None => (quote! { self.#ident() }, format!("{raw}()")),
            };
            quote! {
                fn enabled(&self) -> bool { #expr }

                fn enabled_gate() -> ::core::option::Option<&'static str> {
                    ::core::option::Option::Some(#label)
                }
            }
        }
    };

    let config_prelude = resolved.config_prelude(&quote! { __ctx }, &krate);
    let live_config_prelude = resolved.live_config_prelude(&quote! { __ctx }, &krate);

    Ok(quote! {
        impl #krate::ServiceComponent for #name {
            type Deps = #deps_type;

            #config_keys_fn

            #config_sections_fn

            #enabled_fns

            #stop_fns

            fn from_context(__ctx: &#krate::beans::BeanContext) -> Self {
                #config_prelude
                #live_config_prelude
                Self {
                    #(#field_inits,)*
                }
            }

            fn start(
                self,
                __shutdown: #krate::rt::CancelToken,
            ) -> impl ::core::future::Future<Output = ()> + Send {
                async move { self.run(__shutdown).await }
            }
        }
    })
}

/// `#[service(stop = …, order = …)]`, parsed.
#[derive(Clone, Copy, PartialEq, Eq)]
enum StopPhaseArg {
    Early,
    AfterDrain,
}

/// The `stop_phase` / `stop_order` overrides to emit — nothing when neither
/// argument is given, so a plain service keeps the trait defaults.
fn stop_fns(
    krate: &TokenStream2,
    phase: Option<StopPhaseArg>,
    order: Option<&syn::LitInt>,
) -> TokenStream2 {
    let phase_fn = match phase {
        None => quote! {},
        Some(StopPhaseArg::Early) => quote! {
            fn stop_phase() -> #krate::StopPhase { #krate::StopPhase::Early }
        },
        Some(StopPhaseArg::AfterDrain) => quote! {
            fn stop_phase() -> #krate::StopPhase { #krate::StopPhase::AfterDrain }
        },
    };
    let order_fn = match order {
        None => quote! {},
        Some(lit) => quote! {
            fn stop_order() -> i32 { #lit }
        },
    };
    quote! {
        #phase_fn
        #order_fn
    }
}

fn generate_unit_impl(
    name: &syn::Ident,
    krate: &TokenStream2,
    enabled_gate: Option<&syn::LitStr>,
    stop_fns: &TokenStream2,
) -> syn::Result<TokenStream2> {
    // A unit struct has no fields, so the gate can only be a `&self` method.
    let enabled_fns = match enabled_gate {
        None => quote! {},
        Some(lit) => {
            let raw = lit.value();
            let mut ident: syn::Ident = syn::parse_str(&raw).map_err(|_| {
                syn::Error::new_spanned(
                    lit,
                    "#[service(enabled = \"…\")] on a unit struct expects the name of a `&self` \
                     method returning `bool`",
                )
            })?;
            ident.set_span(lit.span());
            let label = format!("{raw}()");
            quote! {
                fn enabled(&self) -> bool { self.#ident() }

                fn enabled_gate() -> ::core::option::Option<&'static str> {
                    ::core::option::Option::Some(#label)
                }
            }
        }
    };

    Ok(quote! {
        impl #krate::ServiceComponent for #name {
            type Deps = #krate::type_list::TNil;

            #enabled_fns

            #stop_fns

            fn from_context(_ctx: &#krate::beans::BeanContext) -> Self { #name }

            fn start(
                self,
                __shutdown: #krate::rt::CancelToken,
            ) -> impl ::core::future::Future<Output = ()> + Send {
                async move { self.run(__shutdown).await }
            }
        }
    })
}
