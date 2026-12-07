//! `#[derive(WireEnum)]`, `#[derive(RawEnum)]` and `#[derive(TextEnum)]`: a fieldless enum
//! with one value per variant, written as a variant attribute.

use proc_macro2::TokenStream as TokenStream2;
use quote::quote;
use syn::{DeriveInput, Ident, Lit, LitInt, LitStr, Path, Type, spanned::Spanned};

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
    let mut keys: Vec<(String, &Ident)> = Vec::new();
    let mut out = Vec::new();
    for variant in fieldless_variants(input, derive, "value")? {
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

/// `#[raw_enum(raw = Type, to = name, from = name)]`: the range-checked type the values are
/// written over and the names of the two methods.
struct Raw {
    ty: Type,
    to: Ident,
    from: Ident,
}

fn raw_of(input: &DeriveInput) -> syn::Result<Raw> {
    let ty = &input.ident;
    let refused = |span: proc_macro2::Span, why: &str| {
        syn::Error::new(span, format!("`{ty}` cannot derive RawEnum: {why}"))
    };
    let mut attrs = input.attrs.iter().filter(|a| a.path().is_ident("raw_enum"));
    let Some(attr) = attrs.next() else {
        return Err(refused(
            ty.span(),
            "it needs `#[raw_enum(raw = Type, to = name, from = name)]`",
        ));
    };
    if attrs.next().is_some() {
        return Err(refused(attr.span(), "its `#[raw_enum(..)]` is given once"));
    }
    let (mut raw, mut to, mut from) = (None, None, None);
    attr.parse_nested_meta(|meta| {
        let slot = |taken: bool| {
            if taken {
                Err(meta.error("each `raw_enum` key is given once"))
            } else {
                Ok(())
            }
        };
        if meta.path.is_ident("raw") {
            slot(raw.is_some())?;
            raw = Some(meta.value()?.parse::<Type>()?);
        } else if meta.path.is_ident("to") {
            slot(to.is_some())?;
            to = Some(meta.value()?.parse::<Ident>()?);
        } else if meta.path.is_ident("from") {
            slot(from.is_some())?;
            from = Some(meta.value()?.parse::<Ident>()?);
        } else {
            return Err(meta.error("expected `raw`, `to` or `from`"));
        }
        Ok(())
    })
    .map_err(|e| refused(e.span(), &e.to_string()))?;
    match (raw, to, from) {
        (Some(ty), Some(to), Some(from)) => Ok(Raw { ty, to, from }),
        _ => Err(refused(
            attr.span(),
            "it needs `#[raw_enum(raw = Type, to = name, from = name)]`",
        )),
    }
}

/// Each variant's name and byte, in declaration order.
fn byte_rows(input: &DeriveInput, derive: &str) -> syn::Result<Vec<(Ident, LitInt)>> {
    values(input, derive, "wire", |lit, ty, name| {
        let refused = |span: proc_macro2::Span| {
            syn::Error::new(
                span,
                format!(
                    "`{ty}` cannot derive {derive}: variant `{name}` has a value that is no byte"
                ),
            )
        };
        let Lit::Int(int) = lit else {
            return Err(refused(lit.span()));
        };
        let byte = int.base10_parse::<u8>().map_err(|_| refused(int.span()))?;
        Ok((int, byte.to_string()))
    })
}

pub(crate) fn expand_raw(input: TokenStream2) -> syn::Result<TokenStream2> {
    let input: DeriveInput = syn::parse2(input)?;
    let ty = &input.ident;
    let rows = byte_rows(&input, "RawEnum")?;
    let Raw { ty: raw, to, from } = raw_of(&input)?;
    let names: Vec<&Ident> = rows.iter().map(|(name, _)| name).collect();
    let bytes: Vec<&LitInt> = rows.iter().map(|(_, byte)| byte).collect();
    Ok(quote! {
        impl #ty {
            /// Every variant, in declaration order.
            pub const ALL: &'static [Self] = &[#(Self::#names),*];

            /// The value of the variant.
            #[must_use]
            pub const fn #to(self) -> #raw {
                match self {
                    #(Self::#names => <#raw>::of(#bytes),)*
                }
            }

            /// The variant with this value, or `None` when no variant has it.
            #[must_use]
            pub const fn #from(raw: #raw) -> ::core::option::Option<Self> {
                match raw.get() {
                    #(#bytes => ::core::option::Option::Some(Self::#names),)*
                    _ => ::core::option::Option::None,
                }
            }
        }

        const _: () = {
            #(let _ = <#raw>::of(#bytes);)*
        };
    })
}

pub(crate) fn expand_wire(input: TokenStream2) -> syn::Result<TokenStream2> {
    let input: DeriveInput = syn::parse2(input)?;
    let ty = &input.ident;
    let rows = byte_rows(&input, "WireEnum")?;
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
            /// The text of the variant.
            #[must_use]
            pub const fn as_str(self) -> &'static str {
                match self {
                    #(Self::#names => #texts,)*
                }
            }

            /// The variant a text names, or `None` for other text.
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
