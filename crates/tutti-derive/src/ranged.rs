//! `#[derive(Ranged)]`.

use proc_macro2::{Span, TokenStream as TokenStream2};
use quote::{ToTokens, quote};
use syn::parse::ParseStream;
use syn::{
    Data, DeriveInput, Expr, Fields, Ident, LitFloat, LitInt, LitStr, Token, Type, Visibility,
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
    /// `min = -1.0, max = 1.0, neutral = 0.0`: a closed `f64` interval and the value a NaN reads.
    Interval {
        min: Bound,
        max: Bound,
        neutral: Bound,
    },
}

/// A bound written in an attribute: a float literal with its sign, or the path `f64::MAX`.
#[derive(Clone)]
struct Bound {
    tokens: TokenStream2,
    value: f64,
    /// How the bound reads in a message: the number, or `f64::MAX` (never its 309 digits).
    words: String,
}

impl Bound {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        if input.peek(Ident) {
            let path = input.parse::<syn::Path>()?;
            let names: Vec<String> = path.segments.iter().map(|s| s.ident.to_string()).collect();
            if path.leading_colon.is_some()
                || names != ["f64", "MAX"]
                || path.segments.iter().any(|s| !s.arguments.is_empty())
            {
                return Err(syn::Error::new(
                    path.span(),
                    "a bound is a float literal or the path `f64::MAX`",
                ));
            }
            return Ok(Self {
                tokens: quote!(f64::MAX),
                value: f64::MAX,
                words: "f64::MAX".to_owned(),
            });
        }
        let negative = input.parse::<Option<Token![-]>>()?;
        let lit = input.parse::<LitFloat>()?;
        let magnitude: f64 = lit.base10_parse()?;
        let (tokens, value) = match negative {
            Some(minus) => (quote!(#minus #lit), -magnitude),
            None => (quote!(#lit), magnitude),
        };
        Ok(Self {
            tokens,
            value,
            words: value.to_string(),
        })
    }
}

/// `#[ranged(error = Err, ..)]`, read.
struct Attr {
    error: Ident,
    range: Range,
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
    let (mut error, mut what, mut valid, mut bits) = (None, None, None, None);
    let (mut min, mut max, mut neutral) = (None, None, None);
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
        } else if meta.path.is_ident("min") {
            once(min.is_some())?;
            min = Some(Bound::parse(meta.value()?)?);
        } else if meta.path.is_ident("max") {
            once(max.is_some())?;
            max = Some(Bound::parse(meta.value()?)?);
        } else if meta.path.is_ident("neutral") {
            once(neutral.is_some())?;
            neutral = Some(Bound::parse(meta.value()?)?);
        } else {
            return Err(
                meta.error("expected `error`, `what`, `valid`, `bits`, `min`, `max` or `neutral`")
            );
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
    let range = match (what, valid, bits, min, max, neutral) {
        (None, None, None, Some(min), Some(max), Some(neutral)) => {
            if !(min.value <= neutral.value && neutral.value <= max.value) {
                return Err(refusal(attr, ty, "`neutral` lies within `min..=max`"));
            }
            Range::Interval { min, max, neutral }
        }
        (what, valid, bits, None, None, None) => match (what, valid, bits) {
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
        },
        _ => {
            return Err(refusal(
                attr,
                ty,
                "the literal range is `min`, `max` and `neutral` together, and no other range key",
            ));
        }
    };
    Ok(Attr { error, range })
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
    let err = &attr.error;
    let (what, binding, valid, width) = match &attr.range {
        Range::Valid { what, raw, valid } => {
            (what.value(), raw.clone(), valid.to_token_stream(), None)
        }
        Range::Interval { min, max, .. } => {
            if !is_f64 {
                return Err(refusal(
                    raw,
                    ty,
                    "`min`, `max` and `neutral` need an `f64` raw",
                ));
            }
            let (low, high) = (&min.tokens, &max.tokens);
            (
                format!("within {}..={}", min.words, max.words),
                Ident::new("raw", Span::call_site()),
                quote!(raw >= #low && raw <= #high),
                None,
            )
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
    // `raw + 0.0` holds -0.0 as +0.0 and leaves every other float as it is.
    let held = if is_f64 {
        quote!(#binding + 0.0)
    } else {
        quote!(#binding)
    };
    let panic_text = format!("not {what}").replace('{', "{{").replace('}', "}}");
    let units = units_crate();
    let quantity = (is_f64 && !matches!(attr.range, Range::Interval { .. })).then(|| {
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
    let interval = match &attr.range {
        Range::Interval { min, max, neutral } => Some(interval(ty, min, max, neutral)),
        _ => None,
    };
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
                    ::core::option::Option::Some(Self(#held))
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
        #interval
    })
}

/// What a closed `f64` interval adds: its ends, the saturating constructor, `Unit`, order,
/// `Display`, `NEUTRAL` and `Default` at it, `Neg` for a symmetric range and `Interval`.
fn interval(ty: &Ident, min: &Bound, max: &Bound, neutral: &Bound) -> TokenStream2 {
    let units = units_crate();
    let (low, high, mid) = (&min.tokens, &max.tokens, &neutral.tokens);
    let min_doc = format!("The smallest value, {}.", min.words);
    let max_doc = format!("The largest value, {}.", max.words);
    let neutral_doc = format!(
        "The neutral value, {}: `Default` and the reading of a NaN.",
        neutral.words
    );
    let clamped_doc = format!(
        "`raw` held within `{}..={}`: a NaN is the neutral {}, an infinity its nearer end.",
        min.words, max.words, neutral.words
    );
    let symmetric = min.value == -max.value;
    let neg = symmetric.then(|| {
        quote! {
            impl ::core::ops::Neg for #ty {
                type Output = Self;
                #[inline]
                fn neg(self) -> Self {
                    Self(0.0 - self.0)
                }
            }
        }
    });
    quote! {
        impl #ty {
            #[doc = #min_doc]
            pub const MIN: Self = Self(#low);
            #[doc = #max_doc]
            pub const MAX: Self = Self(#high);
            #[doc = #neutral_doc]
            pub const NEUTRAL: Self = Self(#mid);

            #[doc = #clamped_doc]
            #[inline]
            #[must_use]
            pub const fn clamped(raw: f64) -> Self {
                if raw.is_nan() {
                    Self::NEUTRAL
                } else if raw < #low {
                    Self::MIN
                } else if raw > #high {
                    Self::MAX
                } else {
                    Self(raw + 0.0)
                }
            }
        }

        /// `from_raw` saturates ([`clamped`](Self::clamped)): a parameter cell holds any float,
        /// and a unit's `from_raw` cannot refuse.
        impl #units::Unit for #ty {
            type Raw = f64;
            #[inline]
            fn from_raw(raw: f64) -> Self {
                Self::clamped(raw)
            }
            #[inline]
            fn to_raw(self) -> f64 {
                self.0
            }
        }

        impl #units::Interval for #ty {}

        impl ::core::cmp::PartialOrd for #ty {
            #[inline]
            fn partial_cmp(&self, other: &Self) -> ::core::option::Option<::core::cmp::Ordering> {
                self.0.partial_cmp(&other.0)
            }
        }

        impl ::core::fmt::Display for #ty {
            #[inline]
            fn fmt(&self, f: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
                ::core::fmt::Display::fmt(&self.0, f)
            }
        }

        /// The neutral value.
        impl ::core::default::Default for #ty {
            #[inline]
            fn default() -> Self {
                Self::NEUTRAL
            }
        }

        #neg
    }
}
