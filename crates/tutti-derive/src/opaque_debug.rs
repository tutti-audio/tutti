//! `#[derive(OpaqueDebug)]`.

use proc_macro2::TokenStream as TokenStream2;
use quote::quote;
use syn::{Data, DeriveInput};

pub(crate) fn expand(input: TokenStream2) -> syn::Result<TokenStream2> {
    let input: DeriveInput = syn::parse2(input)?;
    let ty = &input.ident;
    if matches!(input.data, Data::Union(_)) {
        return Err(syn::Error::new(
            ty.span(),
            format!("`{ty}` cannot derive OpaqueDebug: a union has no opaque form"),
        ));
    }
    let name = ty.to_string();
    let (impl_generics, ty_generics, where_clause) = input.generics.split_for_impl();
    Ok(quote! {
        impl #impl_generics ::core::fmt::Debug for #ty #ty_generics #where_clause {
            fn fmt(&self, f: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
                f.debug_struct(#name).finish_non_exhaustive()
            }
        }
    })
}
