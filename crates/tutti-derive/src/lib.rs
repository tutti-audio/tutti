//! Derive macros for tutti's runtime types.
//!
//! A proc-macro crate holds only what a `macro_rules!` cannot say: a generator written
//! over a user's enum or struct. It depends on no tutti crate; the code it writes names
//! `::tutti_rt` (`AtomicWord`) or the graph crate (`Params`, `Stepped`: spelled once, in
//! `graph_crate`), which the deriving crate depends on. `OpaqueDebug` writes `::core` paths
//! only.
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
    let names = fieldless_variants(&input, "AtomicWord", "word")?;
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
) -> syn::Result<Vec<&'a syn::Ident>> {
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
    Ok(data.variants.iter().map(|v| &v.ident).collect())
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
/// config's. Each field takes one attribute:
///
/// - `#[param(Kind, default = ..)]`: a param addressed by the `UnitParam` `Kind`, whose value
///   the field's type is: a unit, an `Option<unit>` (a param the node has only when the config
///   gives a value; no `default`), or `[unit; N]` (`N` indices, each at `default`). A param is
///   a port the graph may modulate; `set` makes it reachable by address only, and `whole`
///   keeps the graph from smoothing its base.
/// - `#[param(Kind, stepped, default = ..)]`: a `tutti_graph_node::Stepped` value held as its step
///   index, reached by address and no port.
/// - `#[required]`: a constructor argument, structure of the config.
/// - `#[option(default = ..)]`: a plain value with a default, structure of the config, no
///   cell.
///
/// The node holds a field `cells` of the cells type and derives `Clone`; the config derives
/// `Clone`.
#[proc_macro_derive(Params, attributes(params, param, required, option))]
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

/// The graph crate's path as derived code names it: the one place a derive spells the crate
/// that owns `Params`' and `Stepped`'s traits and support items.
fn graph_crate() -> TokenStream2 {
    quote!(::tutti_graph_node)
}

mod opaque_debug;
mod params;
mod stepped;

#[cfg(test)]
mod tests;
