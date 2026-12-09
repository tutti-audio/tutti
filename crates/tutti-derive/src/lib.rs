//! Derive macros for tutti's runtime types.
//!
//! A proc-macro crate holds only what a `macro_rules!` cannot say: a generator written
//! over a user's enum or struct. It depends on no tutti crate; the code it writes names
//! `::tutti_rt` (`AtomicWord`, `Id`), the graph crate (`Params`, `Stepped`: spelled once, in
//! `graph_crate`) or the units crate (`Ranged`: `units_crate`), which the deriving crate
//! depends on. `OpaqueDebug`, `Kinded`, `WireEnum`, `RawEnum`, `TextEnum` and `Payloads`
//! write `::core` paths and the user's own types only; `CheckedText` also names `::std`'s
//! `String`.
#![forbid(unsafe_code)]

use proc_macro::TokenStream;
use proc_macro2::TokenStream as TokenStream2;
use quote::quote;
use syn::{Data, DeriveInput, Fields, spanned::Spanned};

/// Implements `tutti_rt::AtomicWord` for a fieldless enum.
///
/// The word is the variant's discriminant, so explicit discriminants are kept and a word
/// that is no variant's discriminant decodes to `None`. The enum must be `Copy`. The
/// variant list is read from the enum, so it is written once.
///
/// A struct, a union, a generic enum, an empty enum and a variant with fields are
/// compile errors that name the type and the reason.
#[proc_macro_derive(AtomicWord)]
pub fn derive_atomic_word(input: TokenStream) -> TokenStream {
    expand(input.into())
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

fn expand(input: TokenStream2) -> syn::Result<TokenStream2> {
    let input: DeriveInput = syn::parse2(input)?;
    let ty = &input.ident;
    let names: Vec<&syn::Ident> = fieldless_variants(&input, "AtomicWord", "word")?
        .into_iter()
        .map(|v| &v.ident)
        .collect();
    Ok(quote! {
        impl ::tutti_rt::AtomicWord for #ty {
            fn to_word(self) -> u64 {
                match self {
                    #(#ty::#names => #ty::#names as u64,)*
                }
            }

            fn from_word(word: u64) -> ::core::option::Option<Self> {
                #(
                    if word == #ty::#names as u64 {
                        return ::core::option::Option::Some(#ty::#names);
                    }
                )*
                ::core::option::Option::None
            }
        }
    })
}

/// The variants of a fieldless, non-generic, non-empty enum, in declaration order; else an
/// error naming the type, `derive` and what `noun` the derive writes for it.
fn fieldless_variants<'a>(
    input: &'a DeriveInput,
    derive: &str,
    noun: &str,
) -> syn::Result<Vec<&'a syn::Variant>> {
    let ty = &input.ident;
    let Data::Enum(data) = &input.data else {
        return Err(syn::Error::new(
            ty.span(),
            format!("`{ty}` cannot derive {derive}: only a fieldless enum has a {noun}"),
        ));
    };
    if !input.generics.params.is_empty() {
        return Err(syn::Error::new(
            input.generics.span(),
            format!("`{ty}` cannot derive {derive}: a generic enum has no one {noun} encoding"),
        ));
    }
    if data.variants.is_empty() {
        return Err(syn::Error::new(
            ty.span(),
            format!("`{ty}` cannot derive {derive}: an enum with no variant has no {noun}"),
        ));
    }
    if let Some(variant) = data
        .variants
        .iter()
        .find(|v| !matches!(v.fields, Fields::Unit))
    {
        let name = &variant.ident;
        return Err(syn::Error::new(
            variant.span(),
            format!("`{ty}` cannot derive {derive}: variant `{name}` has fields"),
        ));
    }
    Ok(data.variants.iter().collect())
}

/// Implements `tutti_graph_node::Stepped` for a fieldless enum: its steps are its variants in
/// declaration order, whatever their discriminants.
///
/// A struct, a union, a generic enum, an empty enum and a variant with fields are compile
/// errors that name the type and the reason. The enum must be `Copy`, `PartialEq`, `Send` and
/// `Sync`, which `Stepped` requires, and `Debug` where it is a `#[derive(Params)]` field: the
/// cells struct that derive writes is `Debug`.
#[proc_macro_derive(Stepped)]
pub fn derive_stepped(input: TokenStream) -> TokenStream {
    stepped::expand(input.into())
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Writes a node's params from the config struct that states them: its cells, the config's
/// constructor and chained options, the node's rows and ports, and its `ParamNode`, `IntoNode`
/// and `NodeConfig` impls.
///
/// It is written on the node's config struct, whose fields are the config's values.
/// `#[params(node = Node, cells = Cells)]` names the node it builds and the cells struct it
/// writes; `node_generics(F: Float)` gives the node's own generics when they are not the
/// config's. A config generic the node lacks (`Config<S>` over `Node<F>`) is no generic of the
/// cells struct: `from_config::<S>(&Config<S>)` takes it, and no row's type may name it.
/// `controls = Controls` makes insertion return `Controls` instead of the `ParamSet`, built by
/// its `tutti_graph_node::NodeControls` impl from the `ParamSet` and the node. `fork = path`
/// (with `controls`, on a node whose first generic is the lane float) names the fn
/// `fn(&Node) -> Option<Box<dyn ForkSource<F>>>` that makes the node's fork source, for a node
/// whose fork is not a clone of itself: it runs before `NodeControls::from_node` takes the
/// node's take-once cells, and the node gets no `ParamNode` and needs no `Clone`. `new = ctor`
/// writes the required-argument constructor as a private `fn ctor` and no public `new`, for a
/// config whose own constructors call it (`new = new` is refused). Each field takes one
/// attribute:
///
/// - `#[param(Kind, default = ..)]`: a param addressed by the `UnitParam` `Kind`, whose value
///   the field's type is: a unit, an `Option<unit>` (a param the node has only when the config
///   gives a value; no `default`), or `[unit; N]` (`N` indices, each at `default`). A param is
///   a port the graph may modulate; `set` makes it reachable by address only, and `whole`
///   keeps the graph from smoothing its base.
/// - `#[param(Kind, count = len, default = ..)]` on a `Vec<unit>`: as many indices as the
///   `#[required]` field `len` holds (any `Copy + Into<usize>`), or the `usize` an expression
///   over the required fields gives (`count = usize::from(bands.get()) - 1`, evaluated in `new`),
///   each at `default`, a fn `(index, count) -> unit`. The cells are a boxed slice and `new` panics, named, for a
///   count of 0 or one past the row's cap (32 for a port, 256 for a `set` row) and for a node
///   whose port rows together pass 32. The config has no chained option for the field. Rows
///   are field-major.
/// - `#[param(Kind, stepped, default = ..)]`: a `tutti_graph_node::Stepped` value held as its step
///   index, reached by address and no port; on a `Vec` with `count`, one per index, set whole
///   (a fraction is refused by name).
/// - `#[required]`: a constructor argument, structure of the config.
/// - `#[option(default = ..)]`: a plain value with a default, structure of the config, no
///   cell.
/// - `#[published_group]` (at most one, with `controls` and `fork`): a constructor argument
///   whose type is a `tutti_graph_node::PublishedGroup` over the controls; it is no structure
///   and no cell, writes its initials, and declares its published cells over the parts once
///   the controls are built.
///
/// Everything the derive writes beside the config (the cells struct and its fields,
/// `from_config`, `detached`, the `declared_*` methods) is `pub(crate)`.
///
/// `unchained` beside either `#[option(..)]`'s default or a `#[param(..)]`'s kind writes no
/// chained option for the field, so a hand builder sets it with other values it goes with.
///
/// The node holds a field `cells` of the cells type (`pub(crate)`, so the derive's methods reach
/// it from the config's module) and, without `fork`, derives `Clone`; the config derives
/// `Clone`.
#[proc_macro_derive(Params, attributes(params, param, required, option, published_group))]
pub fn derive_params(input: TokenStream) -> TokenStream {
    params::expand(input.into())
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Implements `Debug` for a struct or enum as its name and `{ .. }`, showing no field.
///
/// The impl keeps the type's own generics, lifetimes, `?Sized` bounds and where clause and
/// adds no bound, so the type need not hold `Debug` values. A union is a compile error that
/// names the type.
#[proc_macro_derive(OpaqueDebug)]
pub fn derive_opaque_debug(input: TokenStream) -> TokenStream {
    opaque_debug::expand(input.into())
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Writes a range-checked type's `new`, const `of`, `get`, `TryFrom<Raw>`, `From<Self> for Raw`
/// and refused-raw error, and `tutti_units::Quantity` over an `f64` raw.
///
/// It is written on a tuple struct `Name(Raw)` with one private field and no generics. The
/// type derives `Clone`, `Copy`, `Debug` and `PartialEq` beside `Ranged` (`get` takes `self`
/// by value, which needs `Copy`), and `Eq`, `Hash`, `PartialOrd` and serde where it wants them; the derive
/// adds its traits to the error struct only. `#[ranged(error = Err, what = "..", valid = |raw| expr)]` names the
/// error struct `Err(pub Raw)` (`Eq` exactly when the raw is a primitive integer), the
/// range's words (`"within 1..=8"`: the error reads "`9` is not within 1..=8") and the
/// predicate, a `const` expression over the raw named by the closure's parameter, which a
/// NaN or an infinity must fail. `#[ranged(error = Err, min = a, max = b, neutral = n)]` is a closed
/// `f64` interval written as float literals or the path `f64::MAX` (the error reads "within
/// 0..=f64::MAX"): it adds `pub const MIN`, `MAX` and `NEUTRAL` (the value a
/// NaN reads), `Unit`, `Interval`, `PartialOrd`, `Display`, `Default` at `NEUTRAL`, and `Neg` when
/// `min == -max`. An `f64` raw never holds negative zero: `new` and the interval's `clamped` store
/// `raw + 0.0`, so a -0.0 is accepted and held as +0.0. `#[ranged(error = Err, bits = W)]` is the range
/// `0..=(1 << W) - 1` of an unsigned integer raw: it adds `pub const MAX` and `pub const fn masked`,
/// and a signed raw or a `W` as wide as the integer does not compile.
///
/// The code it writes names `::core`, `::thiserror` and the units crate (spelled once, in
/// `units_crate`), which the deriving crate depends on. An enum, a union, a named-field,
/// unit or multi-field struct, a generic type, a public field, a missing or repeated
/// attribute and a `bits` that is not narrower than its integer are compile errors that
/// name the type and the reason.
#[proc_macro_derive(Ranged, attributes(ranged))]
pub fn derive_ranged(input: TokenStream) -> TokenStream {
    ranged::expand(input.into())
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Writes a minted id's `mint`, const `new` and `of`, `get` and `Display`.
///
/// It is written on a tuple struct of one `NonZeroU64` field, with no generics; the site
/// writes the traits it wants beside it (`Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord,
/// Hash`; `get` takes `self` by value). The number is an identity, not a quantity: the first
/// id of a fresh `tutti_rt::Mint` is 1, and `Display` writes the bare number.
///
/// An id is opaque by default: `mint(&Mint)`, `new(raw) -> Option` (`None` for 0) and the
/// `#[track_caller]` const `of` (panics "an id is not 0") are `pub(crate)`, so only the
/// defining crate makes one and a holder cannot name a thing that was never minted.
/// `#[id(named)]` gives them the struct's visibility, for an id the caller chooses (the key of
/// a map the caller fills). `get` has the struct's visibility. No serde and no `TryFrom` are
/// written: a stored id writes its own `Deserialize` through `new`.
///
/// This is a minted public id, a different thing from `tutti_graph::Id<Tag>`, a position in
/// one of a plan's tables.
///
/// Its doctests are the tutti-rt `id` module's: a proc-macro crate cannot depend on its output.
///
/// An enum, a union, a named-field or multi-field struct, a generic type, a field that is not
/// `NonZeroU64` and an `#[id(..)]` argument other than `named` are compile errors that name the
/// type and the reason. The code it writes names `::tutti_rt` and `::core`.
#[proc_macro_derive(Id, attributes(id))]
pub fn derive_id(input: TokenStream) -> TokenStream {
    id::expand(input.into())
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Writes the impls of a value tagged with a kind: `Clone`, `Copy`, `PartialEq`, `Eq`, `Hash`
/// and `Debug`, and `PartialOrd` and `Ord` under `#[kinded(ord)]`.
///
/// It is written on a tuple struct `Name<K>(Raw, PhantomData<fn(K)>)` with one type parameter.
/// `K` only names the kind and is never built, so the impls carry no bound on it (a derive
/// would bound `K` by each trait). They compare, hash and order by the raw field, which must
/// itself be `Copy`, `Eq`, `Hash` and `Ord` as the impls need; `Debug` writes `Name(raw)`.
///
/// An enum, a union, a named-field struct, a type without exactly one type parameter and a
/// struct whose second field is no `PhantomData` are compile errors that name the type and
/// the reason. The code it writes names `::core`.
#[proc_macro_derive(Kinded, attributes(kinded))]
pub fn derive_kinded(input: TokenStream) -> TokenStream {
    kinded::expand(input.into())
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Writes `from_wire` and `wire` for a fieldless enum whose variants each stand for one byte.
///
/// The byte is a variant attribute, `#[wire(0x01)]`, an integer literal that fits a `u8`.
/// `const fn from_wire(u8) -> Option<Self>` is `None` for a byte no variant has, and
/// `const fn wire(self) -> u8` is the variant's byte. The enum writes its own `derive`
/// list (`Clone, Copy, Debug, PartialEq, Eq, Hash`).
///
/// A struct, a union, a generic enum, an empty enum, a variant with fields, a variant
/// without exactly one `#[wire(..)]`, a value that is no byte and a byte two variants share
/// are compile errors that name the type and the reason. [`RawEnum`] writes the values over
/// a range-checked type, and [`TextEnum`] over a string: each is a derive of its own, since
/// the three write different methods.
#[proc_macro_derive(WireEnum, attributes(wire))]
pub fn derive_wire_enum(input: TokenStream) -> TokenStream {
    valued_enum::expand_wire(input.into())
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Writes `const ALL: &'static [Self]` and two named const methods for a fieldless enum whose
/// variants each stand for one value of a range-checked type.
///
/// The value is a variant attribute, `#[wire(0x1)]`, an integer literal that fits a `u8`.
/// `#[raw_enum(raw = Raw, to = name, from = name)]` on the enum names the type (`Raw::of(u8)`,
/// `Raw::get() -> u8`) and the methods: `const fn name(self) -> Raw` and `const fn
/// name(Raw) -> Option<Self>`. `ALL` lists the variants in declaration order. A value
/// `Raw::of` refuses is a compile error. The enum writes its own `derive` list.
///
/// The refusals of [`WireEnum`] apply, and a missing, incomplete or repeated `#[raw_enum(..)]`
/// is a compile error that names the type and the reason.
#[proc_macro_derive(RawEnum, attributes(wire, raw_enum))]
pub fn derive_raw_enum(input: TokenStream) -> TokenStream {
    valued_enum::expand_raw(input.into())
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Writes `as_str`, `new` and `TryFrom<&str>` for a fieldless enum whose variants each stand
/// for one text.
///
/// The text is a variant attribute, `#[text("cc")]`, a string literal, and
/// `#[text_enum(error = UnlistedText)]` on the enum names the error struct, which has one
/// field `allowed: &'static [&'static str]`: every text in declaration order. `const fn
/// as_str(self) -> &'static str` is the variant's text, `new(&str) -> Option<Self>` and
/// `TryFrom<&str>` read a text back. The enum writes its own `derive` list (`Clone, Copy,
/// Debug, PartialEq, Eq, Hash`). See [`WireEnum`] for why this is a derive of its own.
///
/// A struct, a union, a generic enum, an empty enum, a variant with fields, a variant
/// without exactly one `#[text(..)]`, a value that is no string, a missing `error` and a
/// text two variants share are compile errors that name the type and the reason.
#[proc_macro_derive(TextEnum, attributes(text, text_enum))]
pub fn derive_text_enum(input: TokenStream) -> TokenStream {
    valued_enum::expand_text(input.into())
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Writes a checked text type's `new`, `as_str`, `TryFrom<&str>`, `TryFrom<String>`,
/// `From<Self> for String` and `Display`.
///
/// It is written on a tuple struct `Name(Store)` with one private field and no generics.
/// The type writes its own `derive` list (`Clone, Debug, PartialEq, Eq, Hash`) and, where it
/// is stored, `cfg_attr(feature = "serde", derive(Serialize, Deserialize), serde(try_from =
/// "String", into = "String"))`: a derive cannot add derives.
/// `#[checked_text(error = Err, held = Held, check = ..)]` names the error type (it
/// implements `From` of what the store refuses), the trait whose `fn hold(&str) ->
/// Result<Store, StoreError>` makes the store from the text, and the check: a closure or fn
/// path that is a `fn(&str) -> Result<(), Err>`. The check runs first, so a character the
/// type does not allow is named before a length, then `hold` makes the store and refuses a
/// length.
///
/// An enum, a union, a named-field, unit or multi-field struct, a generic type and a missing,
/// repeated or incomplete attribute are compile errors that name the type and the reason.
/// The code it writes names `::core` and `::std`'s `String` and `ToOwned`.
#[proc_macro_derive(CheckedText, attributes(checked_text))]
pub fn derive_checked_text(input: TokenStream) -> TokenStream {
    checked_text::expand(input.into())
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Writes `From<Payload> for Enum` and `TryFrom<Enum> for Payload` for each variant of an
/// enum whose variants are all newtypes.
///
/// The `TryFrom` error is the enum itself, handed back when it holds another variant. The
/// payload types are compared by their tokens, so a type written two ways is not seen as one;
/// a repeat the compiler finds is a conflicting impl.
///
/// A struct, a union, a generic enum, an empty enum, a variant that is not a one-field tuple
/// and two variants with the same payload type are compile errors that name the type and
/// the variants.
#[proc_macro_derive(Payloads)]
pub fn derive_payloads(input: TokenStream) -> TokenStream {
    payloads::expand(input.into())
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// The graph crate's path as derived code names it: the one place a derive spells the crate
/// that owns `Params`' and `Stepped`'s traits and support items.
fn graph_crate() -> TokenStream2 {
    quote!(::tutti_graph_node)
}

/// The units crate's path as derived code names it: the one place a derive spells the crate
/// that owns `Quantity`.
fn units_crate() -> TokenStream2 {
    quote!(::tutti_units)
}

mod checked_text;
mod id;
mod kinded;
mod opaque_debug;
mod params;
mod payloads;
mod ranged;
mod stepped;
mod valued_enum;

#[cfg(test)]
mod tests;
