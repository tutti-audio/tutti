//! `#[derive(Payloads)]`.

use proc_macro2::TokenStream as TokenStream2;
use quote::quote;
use syn::{Data, DeriveInput, Fields, spanned::Spanned};

fn refusal(span: impl Spanned, ty: &syn::Ident, why: &str) -> syn::Error {
    syn::Error::new(span.span(), format!("`{ty}` cannot derive Payloads: {why}"))
}

pub(crate) fn expand(input: TokenStream2) -> syn::Result<TokenStream2> {
    let input: DeriveInput = syn::parse2(input)?;
    let ty = &input.ident;
    let Data::Enum(data) = &input.data else {
        return Err(refusal(ty, ty, "only an enum has variants to convert"));
    };
    if !input.generics.params.is_empty() {
        return Err(refusal(
            input.generics.span(),
            ty,
            "a generic enum has no one conversion",
        ));
    }
    let mut rows: Vec<(&syn::Ident, &syn::Type, String)> = Vec::new();
    for variant in &data.variants {
        let name = &variant.ident;
        let payload = match &variant.fields {
            Fields::Unnamed(fields) if fields.unnamed.len() == 1 => &fields.unnamed[0].ty,
            _ => {
                return Err(refusal(
                    variant.span(),
                    ty,
                    &format!("variant `{name}` is not a newtype `{name}(Payload)`"),
                ));
            }
        };
        let key = quote!(#payload).to_string();
        if let Some((first, ..)) = rows.iter().find(|(_, _, k)| *k == key) {
            return Err(refusal(
                variant.span(),
                ty,
                &format!("variants `{first}` and `{name}` both hold `{key}`"),
            ));
        }
        rows.push((name, payload, key));
    }
    if rows.is_empty() {
        return Err(refusal(
            ty,
            ty,
            "an enum with no variant has nothing to convert",
        ));
    }
    let impls = rows.iter().map(|(name, payload, _)| {
        quote! {
            impl ::core::convert::From<#payload> for #ty {
                fn from(value: #payload) -> Self {
                    Self::#name(value)
                }
            }

            impl ::core::convert::TryFrom<#ty> for #payload {
                type Error = #ty;

                fn try_from(data: #ty) -> ::core::result::Result<Self, #ty> {
                    match data {
                        #ty::#name(value) => ::core::result::Result::Ok(value),
                        other => ::core::result::Result::Err(other),
                    }
                }
            }
        }
    });
    Ok(quote! { #(#impls)* })
}
