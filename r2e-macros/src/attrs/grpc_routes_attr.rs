use proc_macro::TokenStream;

pub(crate) fn expand(args: TokenStream, input: TokenStream) -> TokenStream {
    #[cfg(feature = "grpc")]
    {
        let args = syn::parse_macro_input!(args as crate::parsing::grpc_routes_parsing::GrpcRoutesArgs);
        let item = syn::parse_macro_input!(input as syn::ItemImpl);
        match crate::parsing::grpc_routes_parsing::parse(args, item) {
            Ok(def) => crate::grpc_codegen::generate(&def).into(),
            Err(err) => err.to_compile_error().into(),
        }
    }
    #[cfg(not(feature = "grpc"))]
    {
        let _ = (args, input);
        syn::Error::new(
            proc_macro2::Span::call_site(),
            "#[grpc_routes] requires the `grpc` feature on `r2e` (or `r2e-macros`)",
        )
        .to_compile_error()
        .into()
    }
}
