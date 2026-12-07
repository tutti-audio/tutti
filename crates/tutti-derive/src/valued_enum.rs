//! `#[derive(WireEnum)]` and `#[derive(TextEnum)]`: a fieldless enum with one value per
//! variant, written as a variant attribute.

use proc_macro2::TokenStream as TokenStream2;
use quote::quote;
use syn::{Data, DeriveInput, Ident, Lit, LitInt, LitStr, Path, spanned::Spanned};

use crate::fieldless_variants;

/// The literal of a variant's one `#[attr(..)]`.
fn literal_of(variant: &syn::Variant, derive: &str, ty: &Ident, attr: &str) -> syn::Result<Lit> {
    let name = &variant.ident;
    let mut attrs = variant.attrs.iter().filter(|a| a.path().is_ident(attr));
    let (Some(found), None) = (attrs.next(), attrs.next()) else {
        return Err(syn::Error::new(
            variant.span(),
            format!(
                "`{ty}` cannot derive {derive}: variant `{name}` needs exactly one `#[{attr}(..)]`"
            ),
        ));
    };
    found.parse_args::<Lit>()
}

/// Each variant's name and value, in declaration order. `read` turns the attribute's literal
/// into the value to write and the key two variants may not share.
fn values<T>(
    input: &DeriveInput,
    derive: &str,
    attr: &str,
    read: impl Fn(Lit, &Ident, &Ident) -> syn::Result<(T, String)>,
) -> syn::Result<Vec<(Ident, T)>> {
    let ty = &input.ident;
    fieldless_variants(input, derive, "value")?;
    let Data::Enum(data) = &input.data else {
        unreachable!("`fieldless_variants` refuses what is not an enum")
    };
    let mut keys: Vec<(String, &Ident)> = Vec::new();
    let mut out = Vec::new();
    for variant in &data.variants {
        let name = &variant.ident;
        let lit = literal_of(variant, derive, ty, attr)?;
        let (value, key) = read(lit, ty, name)?;
        if let Some((_, first)) = keys.iter().find(|(k, _)| *k == key) {
            return Err(syn::Error::new(
                variant.span(),
                format!(
                    "`{ty}` cannot derive {derive}: variants `{first}` and `{name}` both have the value {key}"
                ),
            ));
        }
        keys.push((key, name));
        out.push((name.clone(), value));
    }
    Ok(out)
}

pub(crate) fn expand_wire(input: TokenStream2) -> syn::Result<TokenStream2> {
    let input: DeriveInput = syn::parse2(input)?;
    let ty = &input.ident;
    let rows = values(&input, "WireEnum", "wire", |lit, ty, name| {
        let refused = |span: proc_macro2::Span| {
            syn::Error::new(
                span,
                format!(
                    "`{ty}` cannot derive WireEnum: variant `{name}` has a value that is no byte"
                ),
            )
        };
        let Lit::Int(int) = lit else {
            return Err(refused(lit.span()));
        };
        let byte = int.base10_parse::<u8>().map_err(|_| refused(int.span()))?;
        Ok((int, byte.to_string()))
    })?;
    let names: Vec<&Ident> = rows.iter().map(|(name, _)| name).collect();
    let bytes: Vec<&LitInt> = rows.iter().map(|(_, byte)| byte).collect();
    Ok(quote! {
        impl #ty {
            /// The variant a wire byte names, or `None` for a byte the
            /// specification leaves undefined.
            #[must_use]
            pub const fn from_wire(byte: u8) -> ::core::option::Option<Self> {
                match byte {
                    #(#bytes => ::core::option::Option::Some(Self::#names),)*
                    _ => ::core::option::Option::None,
                }
            }

            /// The wire byte of the variant.
            #[must_use]
            pub const fn wire(self) -> u8 {
                match self {
                    #(Self::#names => #bytes,)*
                }
            }
        }
    })
}

/// `#[text_enum(error = Path)]`: the struct `Path { allowed: &'static [&'static str] }` a
/// refused text is answered with.
fn error_of(input: &DeriveInput) -> syn::Result<Path> {
    let ty = &input.ident;
    let mut attrs = input
        .attrs
        .iter()
        .filter(|a| a.path().is_ident("text_enum"));
    let (Some(attr), None) = (attrs.next(), attrs.next()) else {
        return Err(syn::Error::new(
            ty.span(),
            format!(
                "`{ty}` cannot derive TextEnum: it needs exactly one `#[text_enum(error = Name)]`"
            ),
        ));
    };
    let mut error = None;
    attr.parse_nested_meta(|meta| {
        if meta.path.is_ident("error") && error.is_none() {
            error = Some(meta.value()?.parse::<Path>()?);
            Ok(())
        } else {
            Err(meta.error("its only argument is `error = Name`, given once"))
        }
    })
    .map_err(|e| syn::Error::new(e.span(), format!("`{ty}` cannot derive TextEnum: {e}")))?;
    error.ok_or_else(|| {
        syn::Error::new(
            attr.span(),
            format!("`{ty}` cannot derive TextEnum: it needs `error = Name`"),
        )
    })
}

pub(crate) fn expand_text(input: TokenStream2) -> syn::Result<TokenStream2> {
    let input: DeriveInput = syn::parse2(input)?;
    let ty = &input.ident;
    fieldless_variants(&input, "TextEnum", "value")?;
    let error = error_of(&input)?;
    let rows = values(&input, "TextEnum", "text", |lit, ty, name| match lit {
        Lit::Str(text) => {
            let key = format!("{:?}", text.value());
            Ok((text, key))
        }
        other => Err(syn::Error::new(
            other.span(),
            format!(
                "`{ty}` cannot derive TextEnum: variant `{name}` has a value that is no string"
            ),
        )),
    })?;
    let names: Vec<&Ident> = rows.iter().map(|(name, _)| name).collect();
    let texts: Vec<&LitStr> = rows.iter().map(|(_, text)| text).collect();
    Ok(quote! {
        impl #ty {
            /// The property value.
            #[must_use]
            pub const fn as_str(self) -> &'static str {
                match self {
                    #(Self::#names => #texts,)*
                }
            }

            /// The variant a property value names, or `None` for other text.
            #[must_use]
            pub fn new(text: &str) -> ::core::option::Option<Self> {
                ::core::result::Result::ok(<Self as ::core::convert::TryFrom<&str>>::try_from(text))
            }
        }

        impl ::core::convert::TryFrom<&str> for #ty {
            type Error = #error;

            fn try_from(text: &str) -> ::core::result::Result<Self, #error> {
                match text {
                    #(#texts => ::core::result::Result::Ok(Self::#names),)*
                    _ => ::core::result::Result::Err(#error { allowed: &[#(#texts),*] }),
                }
            }
        }
    })
}
