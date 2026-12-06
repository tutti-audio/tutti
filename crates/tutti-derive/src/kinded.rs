//! `#[derive(Kinded)]`.

use proc_macro2::TokenStream as TokenStream2;
use quote::quote;
use syn::{Data, DeriveInput, Fields, GenericParam, Type, spanned::Spanned};

fn refusal(span: impl Spanned, ty: &syn::Ident, why: &str) -> syn::Error {
    syn::Error::new(span.span(), format!("`{ty}` cannot derive Kinded: {why}"))
}

/// Whether `#[kinded(ord)]` is written; any other argument is refused.
fn ordered(input: &DeriveInput) -> syn::Result<bool> {
    let mut ord = false;
    for attr in input.attrs.iter().filter(|a| a.path().is_ident("kinded")) {
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("ord") {
                ord = true;
                Ok(())
            } else {
                Err(refusal(
                    &meta.path,
                    &input.ident,
                    "its only argument is `ord`",
                ))
            }
        })?;
    }
    Ok(ord)
}

/// Whether a field's type is a `PhantomData`, however the path is written.
fn is_phantom(ty: &Type) -> bool {
    matches!(ty, Type::Path(path) if path.qself.is_none()
        && path.path.segments.last().is_some_and(|s| s.ident == "PhantomData"))
}

pub(crate) fn expand(input: TokenStream2) -> syn::Result<TokenStream2> {
    let input: DeriveInput = syn::parse2(input)?;
    let ty = &input.ident;
    let ord = ordered(&input)?;
    let Data::Struct(data) = &input.data else {
        return Err(refusal(ty, ty, "only a struct holds a kinded value"));
    };
    let [GenericParam::Type(kind)] = input.generics.params.iter().collect::<Vec<_>>()[..] else {
        return Err(refusal(
            input.generics.span(),
            ty,
            "it has exactly one type parameter, its kind",
        ));
    };
    let kind = &kind.ident;
    match &data.fields {
        Fields::Unnamed(fields)
            if fields.unnamed.len() == 2 && is_phantom(&fields.unnamed[1].ty) => {}
        _ => {
            return Err(refusal(
                ty,
                ty,
                "it is a tuple struct `Name<K>(Raw, PhantomData<..>)`",
            ));
        }
    }
    let name = ty.to_string();
    let ordering = ord.then(|| {
        quote! {
            impl<#kind> ::core::cmp::PartialOrd for #ty<#kind> {
                fn partial_cmp(&self, other: &Self) -> ::core::option::Option<::core::cmp::Ordering> {
                    ::core::option::Option::Some(::core::cmp::Ord::cmp(self, other))
                }
            }

            impl<#kind> ::core::cmp::Ord for #ty<#kind> {
                fn cmp(&self, other: &Self) -> ::core::cmp::Ordering {
                    ::core::cmp::Ord::cmp(&self.0, &other.0)
                }
            }
        }
    });
    Ok(quote! {
        impl<#kind> ::core::clone::Clone for #ty<#kind> {
            fn clone(&self) -> Self {
                *self
            }
        }

        impl<#kind> ::core::marker::Copy for #ty<#kind> {}

        impl<#kind> ::core::cmp::PartialEq for #ty<#kind> {
            fn eq(&self, other: &Self) -> bool {
                self.0 == other.0
            }
        }

        impl<#kind> ::core::cmp::Eq for #ty<#kind> {}

        impl<#kind> ::core::hash::Hash for #ty<#kind> {
            fn hash<H: ::core::hash::Hasher>(&self, state: &mut H) {
                ::core::hash::Hash::hash(&self.0, state);
            }
        }

        impl<#kind> ::core::fmt::Debug for #ty<#kind> {
            fn fmt(&self, f: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
                f.debug_tuple(#name).field(&self.0).finish()
            }
        }

        #ordering
    })
}
