//! `#[derive(CheckedText)]`.

use proc_macro2::{TokenStream as TokenStream2, TokenTree};
use quote::quote;
use syn::{
    Data, DeriveInput, Fields, Path, Token, Type, Visibility, parse::ParseStream, spanned::Spanned,
};

fn refusal(span: impl Spanned, ty: &syn::Ident, why: &str) -> syn::Error {
    syn::Error::new(
        span.span(),
        format!("`{ty}` cannot derive CheckedText: {why}"),
    )
}

/// The tokens up to the next comma outside a group: a closure or a fn path.
fn until_comma(input: ParseStream) -> syn::Result<TokenStream2> {
    let mut tokens = TokenStream2::new();
    while !input.is_empty() && !input.peek(Token![,]) {
        tokens.extend([input.parse::<TokenTree>()?]);
    }
    if tokens.is_empty() {
        return Err(input.error("expected a closure or a fn path"));
    }
    Ok(tokens)
}

/// `#[checked_text(error = Err, held = Held, check = ..)]`, read.
struct Attr {
    error: Type,
    held: Path,
    check: TokenStream2,
}

fn attr_of(input: &DeriveInput) -> syn::Result<Attr> {
    let ty = &input.ident;
    let needs = "it needs exactly one `#[checked_text(error = Err, held = Held, check = ..)]`";
    let mut attrs = input
        .attrs
        .iter()
        .filter(|a| a.path().is_ident("checked_text"));
    let (Some(attr), None) = (attrs.next(), attrs.next()) else {
        return Err(refusal(ty, ty, needs));
    };
    let (mut error, mut held, mut check) = (None, None, None);
    attr.parse_nested_meta(|meta| {
        let once = |taken: bool| {
            if taken {
                Err(meta.error("each `checked_text` key is given once"))
            } else {
                Ok(())
            }
        };
        if meta.path.is_ident("error") {
            once(error.is_some())?;
            error = Some(meta.value()?.parse::<Type>()?);
        } else if meta.path.is_ident("held") {
            once(held.is_some())?;
            held = Some(meta.value()?.parse::<Path>()?);
        } else if meta.path.is_ident("check") {
            once(check.is_some())?;
            check = Some(until_comma(meta.value()?)?);
        } else {
            return Err(meta.error("expected `error`, `held` or `check`"));
        }
        Ok(())
    })
    .map_err(|e| refusal(e.span(), ty, &e.to_string()))?;
    match (error, held, check) {
        (Some(error), Some(held), Some(check)) => Ok(Attr { error, held, check }),
        _ => Err(refusal(ty, ty, needs)),
    }
}

pub(crate) fn expand(input: TokenStream2) -> syn::Result<TokenStream2> {
    let input: DeriveInput = syn::parse2(input)?;
    let ty = &input.ident;
    let Data::Struct(data) = &input.data else {
        return Err(refusal(ty, ty, "only a struct holds checked text"));
    };
    if !input.generics.params.is_empty() {
        return Err(refusal(
            input.generics.span(),
            ty,
            "a generic type has no one text",
        ));
    }
    let store = match &data.fields {
        Fields::Unnamed(fields) if fields.unnamed.len() == 1 => {
            let field = &fields.unnamed[0];
            if !matches!(field.vis, Visibility::Inherited) {
                return Err(refusal(
                    &field.vis,
                    ty,
                    "its field is private: a public one lets a refused text in",
                ));
            }
            &field.ty
        }
        _ => {
            return Err(refusal(
                ty,
                ty,
                "it is a tuple struct with one field `Name(Store)`",
            ));
        }
    };
    let Attr { error, held, check } = attr_of(&input)?;
    Ok(quote! {
        impl #ty {
            /// The value, or `None` when `text` breaks the limit. [`TryFrom`]
            /// says which.
            #[must_use]
            pub fn new(text: &str) -> ::core::option::Option<Self> {
                ::core::result::Result::ok(<Self as ::core::convert::TryFrom<&str>>::try_from(text))
            }

            /// The text.
            #[must_use]
            pub fn as_str(&self) -> &str {
                ::core::convert::AsRef::as_ref(&self.0)
            }
        }

        impl ::core::convert::TryFrom<&str> for #ty {
            type Error = #error;

            fn try_from(text: &str) -> ::core::result::Result<Self, #error> {
                let check: fn(&str) -> ::core::result::Result<(), #error> = #check;
                check(text)?;
                <#store as #held>::hold(text)
                    .map(Self)
                    .map_err(<#error as ::core::convert::From<_>>::from)
            }
        }

        impl ::core::convert::TryFrom<::std::string::String> for #ty {
            type Error = #error;

            fn try_from(text: ::std::string::String) -> ::core::result::Result<Self, #error> {
                <Self as ::core::convert::TryFrom<&str>>::try_from(text.as_str())
            }
        }

        impl ::core::convert::From<#ty> for ::std::string::String {
            fn from(value: #ty) -> ::std::string::String {
                ::std::borrow::ToOwned::to_owned(value.as_str())
            }
        }

        impl ::core::fmt::Display for #ty {
            fn fmt(&self, f: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
                f.write_str(self.as_str())
            }
        }
    })
}
