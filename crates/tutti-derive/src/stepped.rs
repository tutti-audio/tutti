//! `#[derive(Stepped)]`.

use proc_macro2::TokenStream as TokenStream2;
use quote::quote;
use syn::DeriveInput;

use crate::{fieldless_variants, graph_crate};

pub(crate) fn expand(input: TokenStream2) -> syn::Result<TokenStream2> {
    let input: DeriveInput = syn::parse2(input)?;
    let ty = &input.ident;
    let names = fieldless_variants(&input, "Stepped", "step index")?;
    let count = u32::try_from(names.len()).expect("an enum has fewer than 2^32 variants");
    let steps: Vec<u32> = (0..count).collect();
    let graph = graph_crate();
    Ok(quote! {
        impl #graph::Stepped for #ty {
            const COUNT: u32 = #count;

            fn step(self) -> u32 {
                match self {
                    #(#ty::#names => #steps,)*
                }
            }

            fn from_step(index: u32) -> ::core::option::Option<Self> {
                match index {
                    #(#steps => ::core::option::Option::Some(#ty::#names),)*
                    _ => ::core::option::Option::None,
                }
            }
        }
    })
}
