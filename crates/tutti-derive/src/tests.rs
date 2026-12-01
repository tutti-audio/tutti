use quote::quote;

use super::expand;

fn refusal(input: proc_macro2::TokenStream) -> String {
    expand(input).expect_err("the input is refused").to_string()
}

/// A fieldless enum expands to an impl of the trait that names every variant.
#[test]
fn a_fieldless_enum_expands_to_an_impl_naming_each_variant() {
    let out = expand(quote! { enum Rate { Slow = 1, Fast = 4 } })
        .expect("expands")
        .to_string();
    assert!(out.contains("AtomicWord for Rate"), "{out}");
    assert!(
        out.contains("Rate :: Slow") && out.contains("Rate :: Fast"),
        "{out}"
    );
}

/// A struct has no variants to encode.
#[test]
fn a_struct_is_refused_naming_the_type() {
    let msg = refusal(quote! { struct Pair { a: u8 } });
    assert!(
        msg.contains("`Pair`") && msg.contains("only a fieldless enum"),
        "{msg}"
    );
}

/// A union has no variants to encode.
#[test]
fn a_union_is_refused_naming_the_type() {
    let msg = refusal(quote! { union Bits { a: u8, b: i8 } });
    assert!(
        msg.contains("`Bits`") && msg.contains("only a fieldless enum"),
        "{msg}"
    );
}

/// A variant that carries data is not one word.
#[test]
fn a_variant_with_fields_is_refused_naming_it() {
    for input in [
        quote! { enum Mode { Off, On(u8) } },
        quote! { enum Mode { Off, On { level: u8 } } },
    ] {
        let msg = refusal(input);
        assert!(
            msg.contains("`Mode`") && msg.contains("variant `On` has fields"),
            "{msg}"
        );
    }
}

/// A generic enum has no one encoding.
#[test]
fn a_generic_enum_is_refused_naming_the_type() {
    let msg = refusal(quote! { enum Mode<T> { Off, On } });
    assert!(msg.contains("`Mode`") && msg.contains("generic"), "{msg}");
}

/// An enum with no variant has no word to give.
#[test]
fn an_empty_enum_is_refused_naming_the_type() {
    let msg = refusal(quote! { enum Never {} });
    assert!(
        msg.contains("`Never`") && msg.contains("no variant"),
        "{msg}"
    );
}
