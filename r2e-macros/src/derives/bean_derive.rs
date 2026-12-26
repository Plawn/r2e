use proc_macro::TokenStream;
use proc_macro2::TokenStream as TokenStream2;
use quote::quote;
use syn::{parse_macro_input, Data, DeriveInput, Fields};

use crate::model::field_resolver::{classify_fields, ClassifyOpts};
use crate::util::crate_path::r2e_core_path;
use crate::util::hash_tokens::hash_token_stream;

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

    let fields = match &input.data {
        Data::Struct(data) => match &data.fields {
            Fields::Named(named) => &named.named,
            _ => {
                return Err(syn::Error::new_spanned(
                    name,
                    "#[derive(Bean)] only works on structs with named fields:\n\
                     \n  #[derive(Bean, Clone)]\n  struct MyService {\n      #[inject] dep: OtherService,\n  }",
                ))
            }
        },
        _ => {
            return Err(syn::Error::new_spanned(
                name,
                "#[derive(Bean)] only works on structs — enums and unions are not supported",
            ))
        }
    };

    let krate = r2e_core_path();
    let classified = classify_fields(
        fields.iter(),
        &ClassifyOpts {
            allow_default: true,
            context_label: "bean",
        },
    )?;

    let owner = format!("bean `{name_str}`");
    let resolved = crate::model::field_resolver::resolve_struct_fields(
        &classified,
        &quote! { ctx },
        &owner,
        &krate,
        false,
    );
    let dep_type_ids = &resolved.dep_type_ids;
    let field_inits = &resolved.field_inits;
    let deps_type = resolved.deps_type(&krate);
    let build_version = hash_token_stream(&quote! { #fields });

    let config_prelude = resolved.config_prelude(&quote! { ctx }, &krate);
    let live_config_prelude = resolved.live_config_prelude(&quote! { ctx }, &krate);
    let config_keys_fn = resolved.config_keys_fn(&krate);

    Ok(quote! {
        impl #krate::beans::Bean for #name {
            // `#[derive(Bean)]` builds the struct field by field from the
            // graph — nothing in it can fail.
            type Error = ::std::convert::Infallible;
            type Deps = #deps_type;

            fn dependencies() -> Vec<(std::any::TypeId, &'static str)> {
                vec![#(#dep_type_ids),*]
            }

            #config_keys_fn

            const BUILD_VERSION: u64 = #build_version;

            fn build(
                ctx: &#krate::beans::BeanContext,
            ) -> ::std::result::Result<Self, Self::Error> {
                #config_prelude
                #live_config_prelude
                ::std::result::Result::Ok(Self {
                    #(#field_inits,)*
                })
            }
        }

        impl #krate::beans::Registrable for #name {
            type Provided = Self;
            type Deps = #deps_type;

            fn register_into(registry: &mut #krate::beans::BeanRegistry) {
                registry.register::<Self>();
            }
        }
    })
}
