//! `#[derive(Id)]`.

use proc_macro2::TokenStream as TokenStream2;
use quote::quote;
use syn::{Data, DeriveInput, Fields, Type, spanned::Spanned};

fn refusal(span: impl Spanned, ty: &syn::Ident, why: &str) -> syn::Error {
    syn::Error::new(span.span(), format!("`{ty}` cannot derive Id: {why}"))
}

/// Whether `#[id(named)]` is written; any other argument is refused.
fn named(input: &DeriveInput) -> syn::Result<bool> {
    let mut named = false;
    for attr in input.attrs.iter().filter(|a| a.path().is_ident("id")) {
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("named") {
                named = true;
                Ok(())
            } else {
                Err(refusal(
                    &meta.path,
                    &input.ident,
                    "its only argument is `named`",
                ))
            }
        })?;
    }
    Ok(named)
}

/// Whether a field's type is `NonZeroU64`, however the path is written.
fn is_non_zero_u64(ty: &Type) -> bool {
    matches!(ty, Type::Path(path) if path.qself.is_none()
        && path.path.segments.last().is_some_and(|s| s.ident == "NonZeroU64"))
}

pub(crate) fn expand(input: TokenStream2) -> syn::Result<TokenStream2> {
    let input: DeriveInput = syn::parse2(input)?;
    let ty = &input.ident;
    let Data::Struct(data) = &input.data else {
        return Err(refusal(ty, ty, "only a struct holds an id"));
    };
    if !input.generics.params.is_empty() {
        return Err(refusal(
            input.generics.span(),
            ty,
            "a generic type has no one id",
        ));
    }
    let field = match &data.fields {
        Fields::Unnamed(fields) if fields.unnamed.len() == 1 => &fields.unnamed[0],
        _ => {
            return Err(refusal(
                ty,
                ty,
                "it is a tuple struct with one field `Name(NonZeroU64)`",
            ));
        }
    };
    if !is_non_zero_u64(&field.ty) {
        return Err(refusal(&field.ty, ty, "its field is a `NonZeroU64`"));
    }
    let vis = &input.vis;
    let ctor = if named(&input)? {
        quote!(#vis)
    } else {
        quote!(pub(crate))
    };
    Ok(quote! {
        impl #ty {
            /// The next id of `mint`: one `Mint` never hands out an id twice.
            #[inline]
            #[must_use]
            #[allow(dead_code)]
            #ctor fn mint(mint: &::tutti_rt::Mint) -> Self {
                Self(mint.mint())
            }

            /// The id numbered `raw`, or `None` for 0, which no `Mint` hands out.
            #[inline]
            #[must_use]
            #[allow(dead_code)]
            #ctor const fn new(raw: u64) -> ::core::option::Option<Self> {
                match ::core::num::NonZeroU64::new(raw) {
                    ::core::option::Option::Some(raw) => ::core::option::Option::Some(Self(raw)),
                    ::core::option::Option::None => ::core::option::Option::None,
                }
            }

            /// The id numbered `raw`, for a literal or a constant. For a
            /// number that arrives from outside, use [`new`](Self::new).
            ///
            /// # Panics
            ///
            /// When `raw` is 0; in a `const` that is a compile error.
            #[inline]
            #[must_use]
            #[track_caller]
            #[allow(dead_code)]
            #ctor const fn of(raw: u64) -> Self {
                match Self::new(raw) {
                    ::core::option::Option::Some(id) => id,
                    ::core::option::Option::None => ::core::panic!("an id is not 0"),
                }
            }

            /// The number.
            #[inline]
            #[must_use]
            #[allow(dead_code)]
            #vis const fn get(self) -> u64 {
                self.0.get()
            }
        }

        impl ::core::fmt::Display for #ty {
            fn fmt(&self, f: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
                ::core::fmt::Display::fmt(&self.0, f)
            }
        }
    })
}
