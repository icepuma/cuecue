//! `#[derive(CueSchema)]`. Use it through `cuecue-codegen`, which holds the `CueSchema` trait
//! and documents the supported attributes.

mod attrs;
mod case;
mod expand;

use proc_macro::TokenStream;

/// Derives `cuecue_codegen::CueSchema`, reading `#[serde(...)]` and `#[cue(...)]` attributes.
#[proc_macro_derive(CueSchema, attributes(cue, serde))]
pub fn derive_cue_schema(input: TokenStream) -> TokenStream {
    let input = syn::parse_macro_input!(input as syn::DeriveInput);
    expand::expand(&input)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}
