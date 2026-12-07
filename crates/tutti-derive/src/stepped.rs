//! `#[derive(Stepped)]`.

use proc_macro2::TokenStream as TokenStream2;
use quote::quote;
use syn::DeriveInput;

use crate::{fieldless_variants, graph_crate};

pub(crate) fn expand(input: TokenStream2) -> syn::Result<TokenStream2> {
    let input: DeriveInput = syn::parse2(input)?;
    let ty = &input.ident;
    let names: Vec<&syn::Ident> = fieldless_variants(&input, "Stepped", "step index")?
        .into_iter()
        .map(|v| &v.ident)
        .collect();
    let count = u32::try_from(names.len()).expect("an enum has fewer than 2^32 variants");
    let steps: Vec<u32> = (0..count).collect();
    // The last variant is the catch-all: an index past the count holds at the last step.
    let (last, rest) = names
        .split_last()
        .expect("`fieldless_variants` refuses an empty enum");
    let rest_steps = &steps[..rest.len()];
    let graph = graph_crate();
    Ok(quote! {
        impl #graph::Stepped for #ty {
            const COUNT: u32 = #count;

            fn step(self) -> u32 {
                match self {
                    #(#ty::#names => #steps,)*
                }
            }

            fn from_step(index: u32) -> Self {
                match index {
                    #(#rest_steps => #ty::#rest,)*
                    _ => #ty::#last,
                }
            }
        }
    })
}
