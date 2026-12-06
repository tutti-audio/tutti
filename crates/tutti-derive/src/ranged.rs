//! `#[derive(Ranged)]`.

use proc_macro2::{Span, TokenStream as TokenStream2};
use quote::{ToTokens, quote};
use syn::parse::ParseStream;
use syn::{
    Data, DeriveInput, Expr, Fields, Ident, LitInt, LitStr, Token, Type, Visibility,
    spanned::Spanned,
};

use crate::units_crate;

/// The primitive integers whose error type is `Eq`, with their widths.
const INTEGERS: [(&str, u32); 12] = [
    ("u8", 8),
    ("u16", 16),
    ("u32", 32),
    ("u64", 64),
    ("u128", 128),
    ("usize", usize::BITS),
    ("i8", 8),
    ("i16", 16),
    ("i32", 32),
    ("i64", 64),
    ("i128", 128),
    ("isize", isize::BITS),
];

/// The range a type holds, as its attribute states it.
enum Range {
    /// `what = "..", valid = |raw| expr`: the predicate over the raw named `raw`.
    Valid {
        what: LitStr,
        raw: Ident,
        valid: Box<Expr>,
    },
    /// `bits = W`: `0..=(1 << W) - 1`.
    Bits(LitInt),
}

/// `#[ranged(error = Err, ..)]`, read.
struct Attr {
    error: Ident,
    range: Range,
    no_quantity: bool,
}

fn refusal(span: impl Spanned, ty: &Ident, why: &str) -> syn::Error {
    syn::Error::new(span.span(), format!("`{ty}` cannot derive Ranged: {why}"))
}

/// `|raw| expr`: the predicate's one binding and its body.
fn closure(input: ParseStream) -> syn::Result<(Ident, Expr)> {
    input.parse::<Token![|]>()?;
    let raw = input.parse::<Ident>()?;
    input.parse::<Token![|]>()?;
    Ok((raw, input.parse::<Expr>()?))
}

fn attr_of(input: &DeriveInput) -> syn::Result<Attr> {
    let ty = &input.ident;
    let mut attrs = input.attrs.iter().filter(|a| a.path().is_ident("ranged"));
    let (Some(attr), None) = (attrs.next(), attrs.next()) else {
        return Err(refusal(
            ty,
            ty,
            "it needs exactly one `#[ranged(error = Name, what = \"..\", valid = |raw| ..)]` or `#[ranged(error = Name, bits = W)]`",
        ));
    };
    let (mut error, mut what, mut valid, mut bits, mut no_quantity) =
        (None, None, None, None, false);
    attr.parse_nested_meta(|meta| {
        let once = |taken: bool| {
            if taken {
                Err(meta.error("each `ranged` key is given once"))
            } else {
                Ok(())
            }
        };
        if meta.path.is_ident("error") {
            once(error.is_some())?;
            error = Some(meta.value()?.parse::<Ident>()?);
        } else if meta.path.is_ident("what") {
            once(what.is_some())?;
            what = Some(meta.value()?.parse::<LitStr>()?);
        } else if meta.path.is_ident("valid") {
            once(valid.is_some())?;
            valid = Some(closure(meta.value()?)?);
        } else if meta.path.is_ident("bits") {
            once(bits.is_some())?;
            bits = Some(meta.value()?.parse::<LitInt>()?);
        } else if meta.path.is_ident("no_quantity") {
            once(no_quantity)?;
            no_quantity = true;
        } else {
            return Err(meta.error("expected `error`, `what`, `valid`, `bits` or `no_quantity`"));
        }
        Ok(())
    })?;
    let Some(error) = error else {
        return Err(refusal(
            attr,
            ty,
            "`#[ranged(error = Name)]` names its error type",
        ));
    };
    let range = match (what, valid, bits) {
        (Some(what), Some((raw, valid)), None) => Range::Valid {
            what,
            raw,
            valid: Box::new(valid),
        },
        (None, None, Some(width)) => Range::Bits(width),
        (_, _, Some(_)) => {
            return Err(refusal(
                attr,
                ty,
                "`bits` states the range: it takes no `what` or `valid`",
            ));
        }
        _ => {
            return Err(refusal(
                attr,
                ty,
                "the range is `what = \"..\", valid = |raw| ..` together, or `bits = W`",
            ));
        }
    };
    Ok(Attr {
        error,
        range,
        no_quantity,
    })
}

/// The one private field's type of a non-generic tuple struct.
fn raw_of(input: &DeriveInput) -> syn::Result<&Type> {
    let ty = &input.ident;
    let Data::Struct(data) = &input.data else {
        return Err(refusal(ty, ty, "only a struct holds a raw value"));
    };
    if !input.generics.params.is_empty() {
        return Err(refusal(
            input.generics.span(),
            ty,
            "a generic type has no one raw value",
        ));
    }
    let Fields::Unnamed(fields) = &data.fields else {
        return Err(refusal(ty, ty, "it is a tuple struct `Name(Raw)`"));
    };
    let mut fields = fields.unnamed.iter();
    let (Some(field), None) = (fields.next(), fields.next()) else {
        return Err(refusal(ty, ty, "it holds exactly one raw field"));
    };
    if !matches!(field.vis, Visibility::Inherited) {
        return Err(refusal(
            &field.vis,
            ty,
            "its field is private: a public one lets a refused raw in",
        ));
    }
    Ok(&field.ty)
}

/// The primitive a raw type is named by, when it is one identifier.
fn primitive(raw: &Type) -> Option<String> {
    let Type::Path(path) = raw else { return None };
    path.path
        .get_ident()
        .filter(|_| path.qself.is_none())
        .map(Ident::to_string)
}

pub(crate) fn expand(input: TokenStream2) -> syn::Result<TokenStream2> {
    let input: DeriveInput = syn::parse2(input)?;
    let ty = &input.ident;
    let raw = raw_of(&input)?;
    let attr = attr_of(&input)?;
    let name = primitive(raw);
    let integer = name
        .as_deref()
        .and_then(|n| INTEGERS.iter().find(|(int, _)| *int == n));
    let is_f64 = name.as_deref() == Some("f64");
    if attr.no_quantity && !is_f64 {
        return Err(refusal(
            ty,
            ty,
            "`no_quantity` is for an `f64` raw, the only one with a `Quantity`",
        ));
    }
    let err = &attr.error;
    let (what, binding, valid, width) = match &attr.range {
        Range::Valid { what, raw, valid } => {
            (what.value(), raw.clone(), valid.to_token_stream(), None)
        }
        Range::Bits(width) => {
            let Some((_, bits)) = integer else {
                return Err(refusal(raw, ty, "`bits` needs an integer raw"));
            };
            if name.as_deref().is_some_and(|n| n.starts_with('i')) {
                return Err(refusal(
                    raw,
                    ty,
                    "`bits` needs an unsigned raw: a signed one has no low-bits range",
                ));
            }
            let w: u32 = width.base10_parse()?;
            if w == 0 || w >= *bits {
                return Err(refusal(
                    width,
                    ty,
                    "a bits field is at least one bit and narrower than its integer",
                ));
            }
            (
                format!("within {w} bits"),
                Ident::new("raw", Span::call_site()),
                quote!(raw <= Self::MAX.0),
                Some(width),
            )
        }
    };
    let eq = (integer.is_some() || width.is_some()).then(|| quote!(Eq,));
    let vis = &input.vis;
    let new_doc = format!("The value, or `None` unless the raw is {what}. Never clamps.");
    let err_doc = format!("A raw value that is not {what}.");
    let panic_text = format!("not {what}").replace('{', "{{").replace('}', "}}");
    let units = units_crate();
    let quantity = (is_f64 && !attr.no_quantity).then(|| {
        quote! {
            impl #units::Quantity for #ty {
                #[inline]
                fn value(self) -> f64 {
                    self.0
                }
            }
        }
    });
    let bits = width.map(|width| {
        let max_doc = format!("The largest value, {width} bits all set.");
        quote! {
            const _: () = ::core::assert!(
                #width < <#raw>::BITS,
                "a bits field must be narrower than its integer"
            );

            impl #ty {
                #[doc = #max_doc]
                pub const MAX: Self = Self(((1 as #raw) << #width) - 1);

                /// The low bits of `raw` the type holds. Only for bits the wire
                /// has just framed; a value from anywhere else is checked with
                /// [`new`](Self::new).
                #[inline]
                #[must_use]
                pub const fn masked(raw: #raw) -> Self {
                    Self(raw & Self::MAX.0)
                }
            }
        }
    });
    Ok(quote! {
        #[doc = #err_doc]
        #[derive(Clone, Copy, Debug, PartialEq, #eq ::thiserror::Error)]
        #[error("{0:?} is not {what}", what = #what)]
        #vis struct #err(pub #raw);

        impl #ty {
            #[doc = #new_doc]
            #[inline]
            #[must_use]
            pub const fn new(#binding: #raw) -> ::core::option::Option<Self> {
                if #valid {
                    ::core::option::Option::Some(Self(#binding))
                } else {
                    ::core::option::Option::None
                }
            }

            /// The value for a literal or a constant. For a value that
            /// arrives from outside, use [`new`](Self::new).
            ///
            /// # Panics
            ///
            /// When the raw is refused by [`new`](Self::new); in a `const` that
            /// is a compile error.
            #[inline]
            #[must_use]
            #[track_caller]
            pub const fn of(raw: #raw) -> Self {
                match Self::new(raw) {
                    ::core::option::Option::Some(value) => value,
                    ::core::option::Option::None => ::core::panic!(#panic_text),
                }
            }

            /// The raw value.
            #[inline]
            #[must_use]
            pub const fn get(self) -> #raw {
                self.0
            }
        }

        impl ::core::convert::TryFrom<#raw> for #ty {
            type Error = #err;

            #[inline]
            fn try_from(raw: #raw) -> ::core::result::Result<Self, #err> {
                Self::new(raw).ok_or(#err(raw))
            }
        }

        impl ::core::convert::From<#ty> for #raw {
            #[inline]
            fn from(value: #ty) -> #raw {
                value.0
            }
        }

        #quantity
        #bits
    })
}
