use quote::quote;

use super::expand;
use crate::{opaque_debug, params, stepped};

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

fn stepped_refusal(input: proc_macro2::TokenStream) -> String {
    stepped::expand(input)
        .expect_err("the input is refused")
        .to_string()
}

fn params_refusal(input: proc_macro2::TokenStream) -> String {
    params::expand(input)
        .expect_err("the input is refused")
        .to_string()
}

/// A fieldless enum's steps are its variants in declaration order, whatever
/// their discriminants.
#[test]
fn a_stepped_enum_numbers_its_variants_in_declaration_order() {
    let out = stepped::expand(quote! { enum Rate { Slow = 9, Fast = 4, Off } })
        .expect("expands")
        .to_string();
    assert!(out.contains("Stepped for Rate"), "{out}");
    assert!(out.contains("const COUNT : u32 = 3u32"), "{out}");
    let slow = out.find("Rate :: Slow => 0u32").expect("slow is step 0");
    let fast = out.find("Rate :: Fast => 1u32").expect("fast is step 1");
    assert!(!out.contains("Option"), "the decode is total: {out}");
    let off = out
        .find("_ => Rate :: Off")
        .expect("the last variant holds");
    assert!(slow < fast && fast < off, "{out}");
}

/// Each way a type has no step index is refused naming the type.
#[test]
fn a_stepped_derive_refuses_what_is_not_a_fieldless_enum() {
    for (input, why) in [
        (quote! { struct Pair { a: u8 } }, "only a fieldless enum"),
        (quote! { enum Mode<T> { Off, On } }, "generic"),
        (
            quote! { enum Mode { Off, On(u8) } },
            "variant `On` has fields",
        ),
        (quote! { enum Never {} }, "no variant"),
    ] {
        let msg = stepped_refusal(input);
        assert!(
            msg.contains("cannot derive Stepped") && msg.contains(why),
            "{msg}"
        );
    }
}

/// A config with a float param, a stepped one, an option and a counted group
/// declares each, in field order, with the unit its field states.
#[test]
fn a_params_derive_declares_each_field_in_order_with_its_unit() {
    let out = params::expand(quote! {
        #[params(node = Voice, cells = VoiceCells)]
        struct VoiceConfig {
            #[required] layout: Layout,
            #[param(Cutoff, default = Hz::new(440.0))] cutoff: Hz,
            #[param(Mode, stepped, default = Wave::Sine)] wave: Wave,
            #[param(Threshold, default = Db::new(-6.0))] bands: [Db; 2],
            #[option(default = 0)] seed: u64,
        }
    })
    .expect("expands")
    .to_string();
    let at = |needle: &str| {
        out.find(needle)
            .unwrap_or_else(|| panic!("{needle}: {out}"))
    };
    // The visits are in field order: cutoff, wave, then the counted group.
    assert!(at("UnitParam :: Cutoff") < at("UnitParam :: Mode"));
    assert!(at("UnitParam :: Mode") < at("UnitParam :: Threshold"));
    assert!(out.contains("row :: < Hz , _ >"), "{out}");
    assert!(out.contains("row :: < Wave , _ >"), "{out}");
    assert!(out.contains("row :: < Db , _ >"), "{out}");
    assert!(out.contains("LiveWriter < Wave >"), "{out}");
    assert!(
        out.contains(
            "HasParam < { :: tutti_graph_node :: __private :: UnitParam :: Mode as u16 } > for Voice"
        ),
        "{out}"
    );
    assert!(
        out.contains("HasParams <"),
        "the counted kind is indexed: {out}"
    );
    assert!(
        out.contains("layout : impl :: core :: convert :: Into < Layout >"),
        "{out}"
    );
}

/// Everything the derive writes names the graph crate through the one function.
#[test]
fn a_params_derive_names_the_graph_crate_only_as_the_one_path() {
    let out = params::expand(quote! {
        #[params(node = Voice, cells = VoiceCells)]
        struct VoiceConfig { #[param(Cutoff, default = Hz::new(440.0))] cutoff: Hz }
    })
    .expect("expands")
    .to_string();
    let graph = crate::graph_crate().to_string();
    assert!(out.contains(&graph), "{out}");
    assert!(!out.replace(&graph, "").contains("tutti_"), "{out}");
}

/// Each way a config is not a declaration is refused with one message that names
/// the type and the field.
#[test]
fn a_params_derive_refuses_what_it_cannot_declare() {
    for (input, expected) in [
        (
            quote! { enum Mode { Off } },
            "`Mode` cannot derive Params: only a struct with named fields states params",
        ),
        (
            quote! { struct Pair(u8); },
            "`Pair` cannot derive Params: only a struct with named fields states params",
        ),
        (
            quote! { #[params(node = N, cells = C)] struct Pair<'a> { #[option(default = 0)] a: &'a u8 } },
            "`Pair` cannot derive Params: a config is generic over types only",
        ),
        (
            quote! { struct Pair { #[option(default = 0)] a: u8 } },
            "`Pair` cannot derive Params: it needs `#[params(node = Node, cells = Cells)]`",
        ),
        (
            quote! { #[params(node = N, cells = C)] struct Pair { a: u8 } },
            "`Pair` cannot derive Params: field `a` is none of `#[required]`, `#[option(..)]` and `#[param(..)]`",
        ),
        (
            quote! { #[params(node = N, cells = C)] struct Pair { #[param(Cutoff)] a: Hz } },
            "`Pair` cannot derive Params: param `a` has no `default = ..`",
        ),
        (
            quote! { #[params(node = N, cells = C)] struct Pair { #[param(stepped, default = 0)] a: u8 } },
            "`Pair` cannot derive Params: param `a` names no kind",
        ),
        (
            quote! { #[params(node = N, cells = C)] struct Pair { #[param(Mode, stepped, set, default = 0)] a: u8 } },
            "`Pair` cannot derive Params: stepped param `a` is one value that is set by address and lands whole",
        ),
        (
            quote! { #[params(node = N, cells = C)] struct Pair { #[param(Mode, stepped, default = 0)] a: [u8; 2] } },
            "`Pair` cannot derive Params: stepped param `a` is one value that is set by address and lands whole",
        ),
        (
            quote! { #[params(node = N)] struct Pair { #[option(default = 0)] a: u8 } },
            "`Pair` cannot derive Params: `#[params(node = Node, cells = Cells)]` names the node and its cells",
        ),
        (
            quote! { #[params(node = N, cells = C)] struct Pair { #[required] #[option(default = 0)] a: u8 } },
            "`Pair` cannot derive Params: field `a` states more than one of `#[required]`, `#[option(..)]` and `#[param(..)]`",
        ),
        (
            quote! { #[params(node = N, cells = C)] struct Pair { #[param(Cutoff, default = Hz::new(1.0))] #[param(Mode, default = 0)] a: Hz } },
            "`Pair` cannot derive Params: field `a` states more than one of `#[required]`, `#[option(..)]` and `#[param(..)]`",
        ),
    ] {
        assert_eq!(params_refusal(input), expected);
    }
}

/// A default is one expression: a comma inside its generic arguments is part of it.
#[test]
fn a_default_expression_keeps_the_commas_inside_it() {
    let out = params::expand(quote! {
        #[params(node = N, cells = C)]
        struct Cfg {
            #[param(Cutoff, default = Foo::<A, B>::new(1, 2), set)] cutoff: Hz,
            #[option(default = Bar::<C, D>::new())] bar: Bar,
        }
    })
    .expect("expands")
    .to_string();
    assert!(
        out.contains("cutoff : Foo :: < A , B > :: new (1 , 2)"),
        "{out}"
    );
    assert!(out.contains("bar : Bar :: < C , D > :: new ()"), "{out}");
}

/// A counted param's length is checked against the address's `u8` index at compile
/// time, so the index cast never aliases.
#[test]
fn a_counted_param_asserts_its_length_fits_the_address_index() {
    let out = params::expand(quote! {
        #[params(node = N, cells = C)]
        struct Cfg { #[param(Threshold, default = Db::new(0.0))] bands: [Db; 300] }
    })
    .expect("expands")
    .to_string();
    assert!(out.contains("const { assert ! (300 <= 256"), "{out}");
}

/// The opaque impl keeps the type's generics, lifetime, `?Sized` bound and where clause as
/// declared and adds no `Debug` bound.
#[test]
fn an_opaque_debug_impl_keeps_the_declared_generics_and_adds_no_bound() {
    let out = opaque_debug::expand(quote! {
        struct Held<'a, T: ?Sized, U> where U: Copy { a: &'a T, b: U }
    })
    .expect("expands")
    .to_string();
    assert!(
        out.contains(
            "impl < 'a , T : ? Sized , U > :: core :: fmt :: Debug for Held < 'a , T , U > where U : Copy"
        ),
        "{out}"
    );
    assert!(
        !out.contains("Debug ,") && !out.contains(": :: core :: fmt :: Debug"),
        "{out}"
    );
    assert!(out.contains("debug_struct (\"Held\")"), "{out}");
}

/// An enum expands to the impl that names it.
#[test]
fn an_opaque_debug_enum_expands_naming_the_type() {
    let out = opaque_debug::expand(quote! { enum Kind { A(u8), B } })
        .expect("expands")
        .to_string();
    assert!(out.contains("Debug for Kind"), "{out}");
    assert!(out.contains("debug_struct (\"Kind\")"), "{out}");
}

/// A union has no opaque form.
#[test]
fn an_opaque_debug_union_is_refused_naming_the_type() {
    let msg = opaque_debug::expand(quote! { union Bits { a: u8, b: i8 } })
        .expect_err("refused")
        .to_string();
    assert!(
        msg.contains("`Bits`") && msg.contains("OpaqueDebug"),
        "{msg}"
    );
}
