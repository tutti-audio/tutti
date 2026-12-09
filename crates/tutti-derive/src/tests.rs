use quote::quote;

use super::expand;
use crate::{
    checked_text, id, kinded, opaque_debug, params, payloads, ranged, stepped, valued_enum,
};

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
            "`Pair` cannot derive Params: field `a` is none of `#[required]`, `#[option(..)]`, `#[param(..)]` and `#[published_group]`",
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
            "`Pair` cannot derive Params: stepped param `a` is a value, or a `Vec` of them, that is set by address and lands whole",
        ),
        (
            quote! { #[params(node = N, cells = C)] struct Pair { #[param(Mode, stepped, default = 0)] a: [u8; 2] } },
            "`Pair` cannot derive Params: stepped param `a` is a value, or a `Vec` of them, that is set by address and lands whole",
        ),
        (
            quote! { #[params(node = N)] struct Pair { #[option(default = 0)] a: u8 } },
            "`Pair` cannot derive Params: `#[params(node = Node, cells = Cells)]` names the node and its cells",
        ),
        (
            quote! { #[params(node = N, cells = C)] struct Pair { #[required] #[option(default = 0)] a: u8 } },
            "`Pair` cannot derive Params: field `a` states more than one of `#[required]`, `#[option(..)]`, `#[param(..)]` and `#[published_group]`",
        ),
        (
            quote! { #[params(node = N, cells = C)] struct Pair { #[param(Cutoff, default = Hz::new(1.0))] #[param(Mode, default = 0)] a: Hz } },
            "`Pair` cannot derive Params: field `a` states more than one of `#[required]`, `#[option(..)]`, `#[param(..)]` and `#[published_group]`",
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

/// A counted param's length is checked at compile time: a set-only row against the address's
/// `u8` index, the port rows together against the node's port cap.
#[test]
fn a_counted_param_asserts_its_length_at_compile_time() {
    let out = params::expand(quote! {
        #[params(node = N, cells = C)]
        struct Cfg {
            #[param(Threshold, set, default = Db::new(0.0))] bands: [Db; 300],
            #[param(Cutoff, default = Hz::new(0.0))] cutoff: Hz,
            #[param(Q, default = Q::new(0.5))] qs: [Q; 33],
        }
    })
    .expect("expands")
    .to_string();
    assert!(out.contains("const { assert ! (300 <= 256"), "{out}");
    assert!(
        out.contains(
            "const { let __ports : usize = 0usize + 1usize + 33 ; assert ! (__ports <= :: tutti_graph_node :: MAX_PARAM_PORTS"
        ),
        "{out}"
    );
}

const SIZED: fn() -> proc_macro2::TokenStream = || {
    quote! {
        #[params(node = N, cells = C)]
        struct Cfg {
            #[param(Cutoff, default = Hz::new(0.0))] cutoff: Hz,
            #[required] bands: u16,
            #[param(Threshold, count = bands, default = spread)]
            thresholds: Vec<Db>,
            #[param(Ratio, set, count = bands, default = flat_ratio)]
            ratios: Vec<Ratio>,
            #[required] taps: u8,
            #[param(Gain, count = taps, default = flat)]
            gains: Vec<Db>,
        }
    }
};

/// A sized param is a boxed slice of cells walked over its own length, at the address of each
/// index, and is indexed like an array; the config has no chained option for it.
#[test]
fn a_sized_param_writes_boxed_cells_a_length_visit_and_no_chained_option() {
    let out = params::expand(SIZED()).expect("expands").to_string();
    assert!(
        out.contains("Box < [< Db as :: tutti_graph_node :: __private :: ParamEntry > :: Cell] >"),
        "{out}"
    );
    assert!(
        out.contains("for i in 0 .. n . cells . thresholds . len ()"),
        "{out}"
    );
    assert!(
        out.contains(
            "UnitAddr :: new (:: tutti_graph_node :: __private :: UnitParam :: Threshold , i as u8)"
        ),
        "{out}"
    );
    assert!(
        out.contains("HasParams < { :: tutti_graph_node :: __private :: UnitParam :: Threshold as u16 } > for N"),
        "{out}"
    );
    assert!(out.contains("self . thresholds . as_slice ()"), "{out}");
    assert!(
        !out.contains("pub fn thresholds") && !out.contains("pub fn ratios"),
        "{out}"
    );
    assert!(out.contains("pub fn cutoff"), "{out}");
}

/// An `unchained` option or param still gets its default and its place in the config, but the
/// config writes no chained option for it.
#[test]
fn an_unchained_field_writes_no_chained_option() {
    let out = params::expand(quote! {
        #[params(node = N, cells = C)]
        struct Cfg {
            #[option(default = None, unchained)] mode: Option<u8>,
            #[option(default = 1)] steps: u8,
            #[param(Cutoff, default = Hz::new(0.0))] cutoff: Hz,
            #[param(Depth, unchained)] depth: Option<Hz>,
        }
    })
    .expect("expands")
    .to_string();
    assert!(out.contains("mode : None"), "{out}");
    assert!(
        !out.contains("pub fn mode") && !out.contains("pub fn depth"),
        "{out}"
    );
    assert!(
        out.contains("pub fn steps") && out.contains("pub fn cutoff"),
        "{out}"
    );
}

/// The rows are field-major: each sized group stays where its field is.
#[test]
fn sized_groups_are_visited_in_field_order() {
    let out = params::expand(SIZED()).expect("expands").to_string();
    let at = |needle: &str| {
        out.find(needle)
            .unwrap_or_else(|| panic!("{needle}: {out}"))
    };
    let visit = at("fn declared_visit");
    let after = |needle: &str| visit + out[visit..].find(needle).expect(needle);
    assert!(after("UnitParam :: Cutoff") < after("UnitParam :: Threshold"));
    assert!(after("UnitParam :: Threshold") < after("UnitParam :: Ratio"));
    assert!(after("UnitParam :: Ratio") < after("UnitParam :: Gain"));
}

/// `new` bounds each count by its row's cap (a port by the node's port cap, a set-only row by
/// the `u8` index) and the port rows' total at run time, and documents the panics.
#[test]
fn a_sized_new_bounds_each_count_and_the_port_total() {
    let out = params::expand(SIZED()).expect("expands").to_string();
    assert!(
        out.contains(
            "(1 ..= :: tutti_graph_node :: MAX_PARAM_PORTS) . contains (& __len_thresholds)"
        ),
        "{out}"
    );
    assert!(
        out.contains("(1 ..= 256usize) . contains (& __len_ratios)"),
        "{out}"
    );
    assert!(
        out.contains("let __ports : usize = 0usize + 1usize + __len_thresholds + __len_gains"),
        "{out}"
    );
    assert!(out.contains("# Panics"), "{out}");
    assert!(
        !out.contains("const { assert ! (0usize"),
        "a runtime total: {out}"
    );
}

/// Each way a sized param is not a declaration is refused with one message.
#[test]
fn a_sized_param_refuses_what_it_cannot_declare() {
    let cfg = |fields: proc_macro2::TokenStream| quote! { #[params(node = N, cells = C)] struct Cfg { #fields } };
    for (input, expected) in [
        (
            cfg(quote! { #[param(Gain, count = nope, default = flat)] a: Vec<Db> }),
            "`Cfg` cannot derive Params: `count = nope` of param `a` names no field",
        ),
        (
            cfg(
                quote! { #[option(default = 1)] n: u8, #[param(Gain, count = n, default = flat)] a: Vec<Db> },
            ),
            "`Cfg` cannot derive Params: `count = n` of param `a` names a field that is not `#[required]`",
        ),
        (
            cfg(
                quote! { #[required] n: u8, #[param(Gain, count = n, default = Db::new(0.0))] a: [Db; 2] },
            ),
            "`Cfg` cannot derive Params: `count` on param `a` needs a `Vec` field",
        ),
        (
            cfg(quote! { #[required] n: u8, #[param(Gain, count = n)] a: Option<Db> }),
            "`Cfg` cannot derive Params: `count` on param `a` needs a `Vec` field",
        ),
        (
            cfg(quote! { #[param(Gain, default = flat)] a: Vec<Db> }),
            "`Cfg` cannot derive Params: param `a` is a `Vec` and needs `count = <expression over required fields>`",
        ),
        (
            cfg(
                quote! { #[required] n: u8, #[param(Gain, stepped, set, count = n, default = flat_step)] a: Vec<u8> },
            ),
            "`Cfg` cannot derive Params: stepped param `a` is a value, or a `Vec` of them, that is set by address and lands whole",
        ),
        (
            cfg(quote! { #[param(Gain, stepped, default = off)] a: [bool; 2] }),
            "`Cfg` cannot derive Params: stepped param `a` is a value, or a `Vec` of them, that is set by address and lands whole",
        ),
    ] {
        assert_eq!(params_refusal(input), expected);
    }
}

/// A counted stepped row is a boxed slice of writers, one per index at `(kind, index)`, with no
/// port, no chained option and no term in `same_structure`.
#[test]
fn a_counted_stepped_param_writes_one_writer_per_index_and_no_port() {
    let out = params::expand(quote! {
        #[params(node = N, cells = C)]
        struct Cfg {
            #[required] bands: u8,
            #[param(Bypass, stepped, count = bands, default = off)] bypass: Vec<bool>,
        }
    })
    .expect("expands")
    .to_string();
    assert!(
        out.contains("Box < [:: tutti_graph_node :: LiveWriter < bool >] >"),
        "{out}"
    );
    assert!(
        out.contains(". map (:: tutti_graph_node :: LiveWriter :: new)"),
        "{out}"
    );
    assert!(
        out.contains(". map (:: tutti_graph_node :: LiveWriter :: detached)"),
        "{out}"
    );
    assert!(
        out.contains("(1 ..= 256usize) . contains (& __len_bypass)"),
        "{out}"
    );
    assert!(!out.contains("__ports"), "no port: {out}");
    assert!(!out.contains("pub fn bypass"), "{out}");
    assert!(out.contains("self . bypass . as_slice ()"), "{out}");
}

/// A count that is an expression is evaluated in `new` as written and quoted in its panic.
#[test]
fn a_count_expression_is_evaluated_in_new_and_quoted_in_its_panic() {
    let out = params::expand(quote! {
        #[params(node = N, cells = C)]
        struct Cfg {
            #[required] bands: Bands,
            #[param(Cutoff, count = usize::from(bands.get()) - 1, default = split)] cutoffs: Vec<Hz>,
        }
    })
    .expect("expands")
    .to_string();
    assert!(
        out.contains("let __len_cutoffs : usize = usize :: from (bands . get ()) - 1 ;"),
        "{out}"
    );
    assert!(
        out.contains("`usize::from(bands.get()) - 1` is {}, but `cutoffs` takes 1 to {} indices"),
        "{out}"
    );
    assert!(
        out.contains("If `usize::from(bands.get()) - 1` is 0 or more than MAX_PARAM_PORTS"),
        "{out}"
    );
}

/// A config generic the node lacks is the cells' no more: `from_config` takes it, and a row
/// that names it is refused.
#[test]
fn a_config_generic_the_node_lacks_goes_to_from_config() {
    let out = params::expand(quote! {
        #[params(node = N<F>, cells = C, node_generics(F: Float))]
        struct Cfg<S: Sample> {
            #[required] paths: Paths<S>,
            #[param(Volume, default = Amplitude::UNITY)] gain: Amplitude,
        }
    })
    .expect("expands")
    .to_string();
    assert!(out.contains("pub (crate) struct C {"), "{out}");
    assert!(
        out.contains("pub (crate) fn from_config < S : Sample > (config : & Cfg < S >)"),
        "{out}"
    );
    assert!(
        out.contains(
            "impl < F : Float , S : Sample > :: tutti_graph_node :: NodeConfig < F > for Cfg < S >"
        ),
        "{out}"
    );
    let msg = params_refusal(quote! {
        #[params(node = N<F>, cells = C, node_generics(F: Float))]
        struct Cfg<S: Sample> {
            #[param(Volume, default = x)] gain: Gain<S>,
        }
    });
    assert!(msg.contains("`S`, a generic the node lacks"), "{msg}");
}

/// `controls = T` makes insertion build `T` from the node's own handles before it is boxed.
#[test]
fn a_controls_type_is_built_from_the_param_set_and_the_node() {
    let with = params::expand(quote! {
        #[params(node = N, cells = C, controls = Meters)]
        struct Cfg { #[param(Volume, default = x)] gain: Amplitude }
    })
    .expect("expands")
    .to_string();
    assert!(with.contains("type Controls = Meters ;"), "{with}");
    assert!(
        with.contains("< Meters as :: tutti_graph_node :: NodeControls < N >> :: from_node"),
        "{with}"
    );
    let without = params::expand(quote! {
        #[params(node = N, cells = C)]
        struct Cfg { #[param(Volume, default = x)] gain: Amplitude }
    })
    .expect("expands")
    .to_string();
    assert!(
        without.contains("type Controls = :: tutti_graph_node :: ParamSet ;"),
        "{without}"
    );
    assert!(!without.contains("NodeControls"), "{without}");
}

/// Every item the derive writes beside the config is `pub(crate)`: the cells struct and its
/// fields, `from_config`, `detached` and the `declared_*` methods.
#[test]
fn every_emitted_item_is_crate_visible() {
    let out = params::expand(quote! {
        #[params(node = N, cells = C)]
        struct Cfg { #[param(Volume, default = x)] gain: Amplitude }
    })
    .expect("expands")
    .to_string();
    for item in [
        "pub (crate) struct C",
        "pub (crate) gain :",
        "pub (crate) fn from_config",
        "pub (crate) fn detached",
        "pub (crate) fn declared_visit",
        "pub (crate) fn declared_ports",
        "pub (crate) fn declared_set",
        "pub (crate) fn declared_param <",
    ] {
        assert!(out.contains(item), "{item}: {out}");
    }
    assert!(!out.contains("pub struct"), "{out}");
    assert!(!out.contains("pub fn from_config"), "{out}");
}

/// `fork = path` builds the fork source from `&node` before the controls take the node's cells,
/// then the parts from the controls; the node is no `ParamNode` and needs no `Clone`.
#[test]
fn a_named_fork_is_made_before_the_controls_and_writes_no_param_node() {
    let out = params::expand(quote! {
        #[params(node = N<F>, cells = C, controls = Ctl, fork = N::<F>::fork_source)]
        struct Cfg<F> {
            #[param(Volume, default = x)] gain: Amplitude,
            #[published_group] drive: Drive,
        }
    })
    .expect("expands")
    .to_string();
    let at = |needle: &str| {
        out.find(needle)
            .unwrap_or_else(|| panic!("{needle}: {out}"))
    };
    assert!(at("N :: < F > :: fork_source") < at("from_node"), "{out}");
    assert!(!out.contains("param_parts"), "{out}");
    assert!(!out.contains("ParamNode"), "{out}");
    assert!(
        out.contains("Drive : :: tutti_graph_node :: PublishedGroup < F , Controls = Ctl >"),
        "{out}"
    );
    assert!(
        at("NodeParts :: new") < at("PublishedGroup < F >> :: declare"),
        "the group declares over the parts built from the controls: {out}"
    );
    assert!(out.contains("PublishedGroup < F >> :: initials"), "{out}");
}

/// A `#[published_group]` field is a constructor argument that is neither structure nor a cell.
#[test]
fn a_published_group_is_no_structure_and_no_cell() {
    let out = params::expand(quote! {
        #[params(node = N<F>, cells = C, controls = Ctl, fork = N::<F>::fork_source)]
        struct Cfg<F> {
            #[param(Volume, default = x)] gain: Amplitude,
            #[required] width: u8,
            #[published_group] drive: Drive,
        }
    })
    .expect("expands")
    .to_string();
    let same = &out[out.find("fn same_structure").expect("writes it")..];
    let same = &same[..same.find("fn initials").expect("writes it")];
    assert!(same.contains("width") && !same.contains("drive"), "{same}");
    let cells = &out[out.find("struct C").expect("writes it")..];
    let cells = &cells[..cells.find("impl").expect("an impl follows")];
    assert!(
        cells.contains("gain") && !cells.contains("drive"),
        "{cells}"
    );
    assert!(
        out.contains("drive : impl :: core :: convert :: Into < Drive >"),
        "{out}"
    );
}

/// `fork` without `controls`, and a group without both, are refused naming the config.
#[test]
fn a_fork_or_group_without_its_controls_is_refused() {
    let msg = params_refusal(quote! {
        #[params(node = N, cells = C, fork = N::fork_source)]
        struct Cfg { #[param(Volume, default = x)] gain: Amplitude }
    });
    assert!(
        msg.contains("`Cfg`") && msg.contains("add `controls = ..`"),
        "{msg}"
    );
    for attr in [
        quote!(#[params(node = N, cells = C)]),
        quote!(#[params(node = N, cells = C, controls = Ctl)]),
    ] {
        let msg = params_refusal(quote! {
            #attr
            struct Cfg { #[published_group] drive: Drive }
        });
        assert!(
            msg.contains("`Cfg`") && msg.contains("`controls = ..` and `fork = ..`"),
            "{msg}"
        );
    }
}

/// `fork = path` is typed by the node's first generic, so a node with none is refused.
#[test]
fn a_fork_needs_a_node_generic_over_the_lane_float() {
    let msg = params_refusal(quote! {
        #[params(node = N, cells = C, controls = Ctl, fork = N::fork_source)]
        struct Cfg { #[param(Volume, default = x)] gain: Amplitude }
    });
    assert!(
        msg.contains("`Cfg`") && msg.contains("the lane float"),
        "{msg}"
    );
}

/// A group shares no field with another entry, and a config has one.
#[test]
fn a_published_group_is_alone_on_its_field_and_in_its_config() {
    let attrs = quote!(#[params(node = N<F>, cells = C, controls = Ctl, fork = N::fork_source)]);
    let msg = params_refusal(quote! {
        #attrs
        struct Cfg<F> { #[published_group] #[required] drive: Drive }
    });
    assert!(
        msg.contains("`Cfg`") && msg.contains("more than one"),
        "{msg}"
    );
    let msg = params_refusal(quote! {
        #attrs
        struct Cfg<F> { #[published_group] #[param(Volume, default = x)] drive: Drive }
    });
    assert!(msg.contains("more than one"), "{msg}");
    let msg = params_refusal(quote! {
        #attrs
        struct Cfg<F> { #[published_group] a: Drive, #[published_group] b: Drive }
    });
    assert!(msg.contains("at most one `#[published_group]`"), "{msg}");
}

/// `new = ctor` writes a private required-argument constructor under that name and no `pub fn new`.
#[test]
fn a_named_constructor_is_private_and_replaces_the_public_new() {
    let named = params::expand(quote! {
        #[params(node = N, cells = C, new = from_placed)]
        struct Cfg { #[required] wave: u8, #[param(Volume, default = x)] gain: Amplitude }
    })
    .expect("expands")
    .to_string();
    assert!(named.contains("fn from_placed (wave : impl"), "{named}");
    assert!(!named.contains("pub fn from_placed"), "{named}");
    assert!(!named.contains("pub fn new"), "{named}");
    let plain = params::expand(quote! {
        #[params(node = N, cells = C)]
        struct Cfg { #[required] wave: u8, #[param(Volume, default = x)] gain: Amplitude }
    })
    .expect("expands")
    .to_string();
    assert!(plain.contains("pub fn new (wave : impl"), "{plain}");
}

/// `new = new` names the constructor the derive already writes; an unknown key lists `new`.
#[test]
fn a_constructor_named_new_and_an_unknown_key_are_refused() {
    let msg = params_refusal(quote! {
        #[params(node = N, cells = C, new = new)]
        struct Cfg { #[param(Volume, default = x)] gain: Amplitude }
    });
    assert!(
        msg.contains("`Cfg` cannot derive Params: `new = new` names the constructor the derive already writes; drop the attribute or name another"),
        "{msg}"
    );
    let msg = params_refusal(quote! {
        #[params(node = N, cells = C, build = x)]
        struct Cfg { #[param(Volume, default = x)] gain: Amplitude }
    });
    assert!(
        msg.contains("expected `node`, `cells`, `controls`, `fork`, `node_generics` or `new`"),
        "{msg}"
    );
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

fn ranged_out(input: proc_macro2::TokenStream) -> String {
    ranged::expand(input).expect("expands").to_string()
}

fn ranged_refusal(input: proc_macro2::TokenStream) -> String {
    ranged::expand(input).expect_err("refused").to_string()
}

/// An integer raw's error is `Eq`; an `f64` or a unit raw's is not.
#[test]
fn a_ranged_error_is_eq_only_for_an_integer_raw() {
    let eq = |raw: proc_macro2::TokenStream| {
        ranged_out(quote! {
            #[ranged(error = E, what = "small", valid = |raw| raw.get() < 4)]
            struct S(#raw);
        })
        .contains("PartialEq , Eq ,")
    };
    assert!(eq(quote!(u8)) && eq(quote!(usize)) && eq(quote!(i128)));
    assert!(!eq(quote!(f64)) && !eq(quote!(Db)) && !eq(quote!(f32)));
}

/// `Quantity` is written for an `f64` raw of the predicate form only.
#[test]
fn a_ranged_quantity_is_written_for_an_f64_raw_only() {
    let out = |raw: proc_macro2::TokenStream, flag: proc_macro2::TokenStream| {
        ranged_out(quote! {
            #[ranged(error = E, what = "positive", valid = |raw| raw > 0 #flag)]
            struct S(#raw);
        })
        .contains("Quantity for S")
    };
    assert!(out(quote!(f64), quote!()));
    assert!(!out(quote!(u8), quote!()) && !out(quote!(Db), quote!()));
    let interval = ranged_out(quote! {
        #[ranged(error = E, min = 0.0, max = 1.0, neutral = 0.5)]
        struct S(f64);
    });
    assert!(!interval.contains("Quantity for S"), "{interval}");
}

/// The `bits` form adds `MAX` and `masked`, its width assert and an `Eq` error.
#[test]
fn a_ranged_bits_form_adds_max_masked_and_the_width_assert() {
    let out = ranged_out(quote! {
        #[ranged(error = E, bits = 7)]
        struct Seven(u8);
    });
    assert!(
        out.contains("const MAX : Self") && out.contains("fn masked"),
        "{out}"
    );
    assert!(
        out.contains("7 < < u8 > :: BITS") && out.contains("Eq"),
        "{out}"
    );
    assert!(out.contains("within 7 bits"), "{out}");
    let plain = ranged_out(quote! {
        #[ranged(error = E, what = "small", valid = |raw| raw < 4)]
        struct S(u8);
    });
    assert!(
        !plain.contains("fn masked") && !plain.contains("MAX"),
        "{plain}"
    );
}

/// The literal interval form writes each ability, derives its predicate and words from the
/// literals, and writes no `Quantity` beside the `Unit` impl.
#[test]
fn a_ranged_interval_writes_every_ability() {
    let out = ranged_out(quote! {
        #[ranged(error = E, min = -1.0, max = 1.0, neutral = 0.0)]
        struct S(f64);
    });
    for ability in [
        "const MIN : Self = Self (- 1.0)",
        "const MAX : Self = Self (1.0)",
        "const fn clamped (raw : f64) -> Self",
        "const NEUTRAL : Self = Self (0.0)",
        "if raw . is_nan () { Self :: NEUTRAL }",
        "Unit for S",
        "fn from_raw (raw : f64) -> Self { Self :: clamped (raw) }",
        "Interval for S",
        "PartialOrd for S",
        "Display for S",
        "Default for S",
        "Neg for S",
        "if raw >= - 1.0 && raw <= 1.0 {",
    ] {
        assert!(out.contains(ability), "missing `{ability}` in {out}");
    }
    assert!(out.contains("within -1..=1"), "{out}");
    assert!(!out.contains("Quantity"), "{out}");
}

/// A path bound other than `f64::MAX` is refused with the accepted forms named.
#[test]
fn a_ranged_interval_bound_is_a_literal_or_f64_max() {
    for max in [quote!(f64::MIN), quote!(f32::MAX), quote!(MAX)] {
        let msg = ranged_refusal(quote! {
            #[ranged(error = E, min = 0.0, max = #max, neutral = 0.5)]
            struct S(f64);
        });
        assert!(
            msg.contains("float literal or the path `f64::MAX`"),
            "{msg}"
        );
    }
}

/// `max = f64::MAX` writes the path into the predicate and the words, never the digits.
#[test]
fn a_ranged_interval_may_end_at_f64_max() {
    let out = ranged_out(quote! {
        #[ranged(error = E, min = 0.0, max = f64::MAX, neutral = 0.0)]
        struct S(f64);
    });
    assert!(out.contains("raw <= f64 :: MAX"), "{out}");
    assert!(out.contains("within 0..=f64::MAX"), "{out}");
    assert!(
        out.contains("const MAX : Self = Self (f64 :: MAX)"),
        "{out}"
    );
    assert!(!out.contains("17976931348623157"), "{out}");
}

/// An `f64` raw is stored as `raw + 0.0` by `new` of either form and by an interval's
/// `clamped`, so negative zero is never held; an integer raw is stored as it is.
#[test]
fn a_ranged_f64_raw_is_stored_as_canonical_zero() {
    for attr in [
        quote!(min = 0.0, max = 1.0, neutral = 0.5),
        quote!(min = -1.0, max = 1.0, neutral = 0.0),
        quote!(what = "w", valid = |raw| raw >= 0.0),
    ] {
        let out = ranged_out(quote! {
            #[ranged(error = E, #attr)]
            struct S(f64);
        });
        assert!(out.contains("Some (Self (raw + 0.0))"), "{out}");
        if out.contains("fn clamped") {
            assert!(out.contains("else { Self (raw + 0.0) }"), "{out}");
        }
    }
    let int = ranged_out(quote! {
        #[ranged(error = E, what = "w", valid = |raw| raw < 4)]
        struct S(u8);
    });
    assert!(
        int.contains("Some (Self (raw))") && !int.contains("+ 0.0"),
        "{int}"
    );
}

/// `Neg` is written exactly for a range whose `min` is the negated `max`.
#[test]
fn a_ranged_interval_negates_only_when_symmetric() {
    let neg = |min: proc_macro2::TokenStream, max: proc_macro2::TokenStream| {
        ranged_out(quote! {
            #[ranged(error = E, min = #min, max = #max, neutral = 0.5)]
            struct S(f64);
        })
        .contains("Neg for S")
    };
    assert!(neg(quote!(-1.0), quote!(1.0)));
    assert!(!neg(quote!(0.0), quote!(1.0)));
    assert!(!neg(quote!(-1.0), quote!(2.0)));
}

/// The interval keys come together, take an `f64` raw, hold the neutral inside the range and
/// exclude the other range keys, and a bound is a literal or `f64::MAX` only.
#[test]
fn a_ranged_interval_refuses_a_partial_or_inconsistent_range() {
    for (attr, raw, want) in [
        (quote!(min = 0.0, max = 1.0), quote!(f64), "together"),
        (
            quote!(min = 0.0, max = 1.0, neutral = 2.0),
            quote!(f64),
            "within",
        ),
        (
            quote!(min = 0.0, max = 1.0, neutral = 0.5),
            quote!(f32),
            "`f64` raw",
        ),
        (
            quote!(min = 0.0, max = 1.0, neutral = 0.5, bits = 3),
            quote!(f64),
            "together",
        ),
        (
            quote!(min = 0.0, max = 1.0, neutral = 0.5, what = "w"),
            quote!(f64),
            "together",
        ),
    ] {
        let msg = ranged_refusal(quote! {
            #[ranged(error = E, #attr)]
            struct S(#raw);
        });
        assert!(msg.contains("`S`") && msg.contains(want), "{msg}");
    }
}

/// The closure's binding names the predicate's parameter and the body is kept whole.
#[test]
fn a_ranged_predicate_keeps_its_binding_and_body() {
    let out = ranged_out(quote! {
        #[ranged(error = E, what = "ok", valid = |k| k >= 1 && k <= f64 :: MAX as usize, )]
        struct S(usize);
    });
    assert!(
        out.contains("fn new (k : usize) -> :: core :: option :: Option < Self > { if k >= 1 && k <= f64 :: MAX as usize {"),
        "{out}"
    );
}

/// Each shape that is not a one-field private tuple struct with its attribute is refused,
/// naming the type.
#[test]
fn a_ranged_derive_refuses_what_it_cannot_write_naming_the_type() {
    let ok = quote!(#[ranged(error = E, what = "w", valid = |raw| raw < 4)]);
    let cases = [
        (quote!(#ok enum T { A }), "only a struct"),
        (quote!(#ok union T { a: u8 }), "only a struct"),
        (quote!(#ok struct T { a: u8 }), "tuple struct"),
        (quote!(#ok struct T;), "tuple struct"),
        (quote!(#ok struct T(u8, u8);), "exactly one raw field"),
        (quote!(#ok struct T<A>(A);), "generic"),
        (quote!(#ok struct T(pub u8);), "private"),
        (
            quote!(
                struct T(u8);
            ),
            "exactly one",
        ),
        (quote!(#ok #ok struct T(u8);), "exactly one"),
        (
            quote!(
                #[ranged(what = "w", valid = |raw| raw < 4)]
                struct T(u8);
            ),
            "names its error",
        ),
        (
            quote!(
                #[ranged(error = E, bits = 3, valid = |raw| raw < 4)]
                struct T(u8);
            ),
            "takes no `what` or `valid`",
        ),
        (
            quote!(
                #[ranged(error = E, what = "w")]
                struct T(u8);
            ),
            "together",
        ),
        (
            quote!(
                #[ranged(error = E, bits = 8)]
                struct T(u8);
            ),
            "narrower than its integer",
        ),
        (
            quote!(
                #[ranged(error = E, bits = 0)]
                struct T(u8);
            ),
            "at least one bit",
        ),
        (
            quote!(
                #[ranged(error = E, bits = 3)]
                struct T(f64);
            ),
            "integer raw",
        ),
        (
            quote!(
                #[ranged(error = E, bits = 3)]
                struct T(i16);
            ),
            "unsigned raw",
        ),
        (
            quote!(
                #[ranged(error = E, bits = 3, bits = 4)]
                struct T(u8);
            ),
            "once",
        ),
        (
            quote!(
                #[ranged(error = E, min = 0.0, max = 1.0, neutral = 0.5)]
                struct T(u8);
            ),
            "`f64` raw",
        ),
    ];
    for (input, reason) in cases {
        let msg = ranged_refusal(input);
        assert!(
            msg.contains(reason) && (msg.contains("`T`") || msg.contains("once")),
            "{reason}: {msg}"
        );
    }
}

fn id_refusal(input: proc_macro2::TokenStream) -> String {
    id::expand(input).expect_err("refused").to_string()
}

/// An opaque id's constructors are crate-private; `named` gives them the struct's visibility.
#[test]
fn an_id_is_opaque_unless_named() {
    let opaque = id::expand(quote!(
        pub struct T(NonZeroU64);
    ))
    .expect("expands")
    .to_string();
    let named = id::expand(quote!(
        #[id(named)]
        pub struct T(NonZeroU64);
    ))
    .expect("expands")
    .to_string();
    assert_eq!(opaque.matches("pub (crate) fn mint").count(), 1, "{opaque}");
    assert_eq!(opaque.matches("pub (crate) const fn of").count(), 1);
    assert_eq!(named.matches("pub (crate)").count(), 0, "{named}");
    assert!(named.contains("pub fn mint") && named.contains("pub const fn get"));
}

/// Each shape that is not a one-field `NonZeroU64` tuple struct is refused, naming the type.
#[test]
fn an_id_derive_refuses_what_it_cannot_write_naming_the_type() {
    let cases = [
        (
            quote!(
                enum T {
                    A,
                }
            ),
            "only a struct",
        ),
        (quote!(union T { a: u8 }), "only a struct"),
        (
            quote!(
                struct T {
                    a: NonZeroU64,
                }
            ),
            "tuple struct",
        ),
        (
            quote!(
                struct T;
            ),
            "tuple struct",
        ),
        (
            quote!(
                struct T(NonZeroU64, NonZeroU64);
            ),
            "tuple struct",
        ),
        (
            quote!(
                struct T<A>(NonZeroU64, A);
            ),
            "generic",
        ),
        (
            quote!(
                struct T(u64);
            ),
            "NonZeroU64",
        ),
        (
            quote!(
                #[id(open)]
                struct T(NonZeroU64);
            ),
            "only argument is `named`",
        ),
    ];
    for (input, reason) in cases {
        let msg = id_refusal(input);
        assert!(
            msg.contains(reason) && msg.contains("`T`"),
            "{reason}: {msg}"
        );
    }
}

/// The kinded impls bound only the type, not its kind, and `ord` adds the ordering.
#[test]
fn a_kinded_type_expands_without_a_kind_bound_and_orders_on_request() {
    let plain = kinded::expand(quote! { struct Slot<K>(u32, PhantomData<fn(K)>); })
        .expect("expands")
        .to_string();
    assert!(
        plain.contains("impl < K > :: core :: cmp :: PartialEq for Slot < K >"),
        "{plain}"
    );
    assert!(!plain.contains("Ord for"), "{plain}");
    let ordered = kinded::expand(quote! {
        #[kinded(ord)]
        struct Slot<K>(u32, PhantomData<fn(K)>);
    })
    .expect("expands")
    .to_string();
    assert!(
        ordered.contains(":: core :: cmp :: Ord for Slot < K >"),
        "{ordered}"
    );
}

/// A type with no kind parameter or no phantom field is refused.
#[test]
fn a_kinded_type_without_a_kind_or_phantom_is_refused_naming_the_type() {
    for input in [
        quote! { struct Slot(u32, PhantomData<u8>); },
        quote! { struct Slot<K>(u32, u8); },
        quote! { enum Slot<K> { A } },
    ] {
        let msg = kinded::expand(input).expect_err("refused").to_string();
        assert!(msg.contains("`Slot`") && msg.contains("Kinded"), "{msg}");
    }
}

fn wire_out(input: proc_macro2::TokenStream) -> String {
    valued_enum::expand_wire(input)
        .expect("expands")
        .to_string()
}

fn wire_refusal(input: proc_macro2::TokenStream) -> String {
    valued_enum::expand_wire(input)
        .expect_err("the input is refused")
        .to_string()
}

fn raw_out(input: proc_macro2::TokenStream) -> String {
    valued_enum::expand_raw(input).expect("expands").to_string()
}

fn raw_refusal(input: proc_macro2::TokenStream) -> String {
    valued_enum::expand_raw(input)
        .expect_err("the input is refused")
        .to_string()
}

fn text_out(input: proc_macro2::TokenStream) -> String {
    valued_enum::expand_text(input)
        .expect("expands")
        .to_string()
}

fn text_refusal(input: proc_macro2::TokenStream) -> String {
    valued_enum::expand_text(input)
        .expect_err("the input is refused")
        .to_string()
}

/// A wire enum writes `from_wire` and `wire` over each variant's byte, as written.
#[test]
fn a_wire_enum_writes_from_wire_and_wire_over_each_byte() {
    let out = wire_out(quote! {
        enum Sign { #[wire(0)] Positive, #[wire(0x7F)] Negative }
    });
    assert!(out.contains("const fn from_wire (byte : u8)"), "{out}");
    assert!(out.contains("const fn wire (self) -> u8"), "{out}");
    assert!(
        out.contains("0 => :: core :: option :: Option :: Some (Self :: Positive)")
            && out.contains("0x7F => :: core :: option :: Option :: Some (Self :: Negative)"),
        "{out}"
    );
    assert!(!out.contains(":: std"), "{out}");
}

/// A raw type renames the two methods, writes them over it and adds the table of variants.
#[test]
fn a_raw_enum_writes_const_methods_and_the_table() {
    let out = raw_out(quote! {
        #[raw_enum(raw = U4, to = subclass, from = from_subclass)]
        enum Row { #[wire(0x0)] First, #[wire(0xF)] Last }
    });
    for written in [
        "pub const ALL : & 'static [Self] = & [Self :: First , Self :: Last]",
        "pub const fn subclass (self) -> U4",
        "Self :: Last => < U4 > :: of (0xF)",
        "pub const fn from_subclass (raw : U4) -> :: core :: option :: Option < Self >",
        "match raw . get ()",
        "0xF => :: core :: option :: Option :: Some (Self :: Last)",
        "const _ : () = { let _ = < U4 > :: of (0x0) ; let _ = < U4 > :: of (0xF) ; } ;",
    ] {
        assert!(out.contains(written), "{written}: {out}");
    }
    assert!(
        !out.contains("from_wire") && !out.contains(":: std"),
        "{out}"
    );
}

/// The container attribute names the type and both methods, once each.
#[test]
fn a_raw_enum_refuses_a_missing_incomplete_or_repeated_attribute() {
    for (input, reason) in [
        (
            quote! { enum E { #[wire(1)] A } },
            "it needs `#[raw_enum(raw = Type, to = name, from = name)]`",
        ),
        (
            quote! { #[raw_enum(raw = U4)] enum E { #[wire(1)] A } },
            "it needs `#[raw_enum(raw = Type, to = name, from = name)]`",
        ),
        (
            quote! { #[raw_enum(raw = U4, raw = U7, to = a, from = b)] enum E { #[wire(1)] A } },
            "each `raw_enum` key is given once",
        ),
        (
            quote! { #[raw_enum(raw = U4, to = a, from = b, by = c)] enum E { #[wire(1)] A } },
            "expected `raw`, `to` or `from`",
        ),
        (
            quote! { #[raw_enum(raw = U4, to = a, from = b)] #[raw_enum(raw = U4, to = a, from = b)] enum E { #[wire(1)] A } },
            "given once",
        ),
        (
            quote! { #[raw_enum(raw = U4, to = a, from = b)] enum E { #[wire(1)] A, #[wire(1)] B } },
            "both have the value 1",
        ),
    ] {
        let msg = raw_refusal(input);
        assert!(
            msg.contains("`E`") && msg.contains(reason),
            "{reason}: {msg}"
        );
    }
}

/// Two variants with one byte could not both be read back.
#[test]
fn a_wire_enum_refuses_a_byte_two_variants_share() {
    let msg = wire_refusal(quote! {
        enum Sign { #[wire(1)] A, #[wire(0x01)] B }
    });
    assert!(
        msg.contains("`Sign`") && msg.contains("`A` and `B`") && msg.contains("value 1"),
        "{msg}"
    );
}

/// The byte is an integer literal that fits a `u8`, on every variant, once.
#[test]
fn a_wire_enum_refuses_a_variant_without_a_byte() {
    for (input, reason) in [
        (
            quote! { enum E { A } },
            "variant `A` needs exactly one `#[wire(..)]`",
        ),
        (
            quote! { enum E { #[wire(1)] #[wire(2)] A } },
            "variant `A` needs exactly one `#[wire(..)]`",
        ),
        (
            quote! { enum E { #[wire(256)] A } },
            "variant `A` has a value that is no byte",
        ),
        (
            quote! { enum E { #[wire("a")] A } },
            "variant `A` has a value that is no byte",
        ),
        (
            quote! { enum E { #[wire(-1)] A } },
            "variant `A` has a value that is no byte",
        ),
    ] {
        let msg = wire_refusal(input);
        assert!(msg.contains("`E`") && msg.contains(reason), "{msg}");
    }
}

/// What is no fieldless enum has no variants to number.
#[test]
fn a_wire_or_text_enum_refuses_what_is_not_a_fieldless_enum() {
    for refuse in [wire_refusal as fn(_) -> String, raw_refusal, text_refusal] {
        for (input, reason) in [
            (quote! { struct E { a: u8 } }, "only a fieldless enum"),
            (quote! { union E { a: u8, b: i8 } }, "only a fieldless enum"),
            (quote! { enum E<T> { A } }, "a generic enum"),
            (quote! { enum E {} }, "an enum with no variant"),
            (quote! { enum E { A(u8) } }, "variant `A` has fields"),
        ] {
            let msg = refuse(input);
            assert!(msg.contains("`E`") && msg.contains(reason), "{msg}");
        }
    }
}

/// A text enum writes `as_str`, `new` and `TryFrom<&str>` whose error lists every text.
#[test]
fn a_text_enum_writes_its_methods_and_lists_the_texts_in_declaration_order() {
    let out = text_out(quote! {
        #[text_enum(error = UnlistedText)]
        enum Kind { #[text("cc")] ControlChange, #[text("chPress")] ChannelPressure }
    });
    assert!(
        out.contains("const fn as_str (self) -> & 'static str"),
        "{out}"
    );
    assert!(out.contains("fn new (text : & str)"), "{out}");
    assert!(out.contains("type Error = UnlistedText"), "{out}");
    assert!(
        out.contains("UnlistedText { allowed : & [\"cc\" , \"chPress\"] }"),
        "{out}"
    );
    assert!(!out.contains(":: std"), "{out}");
}

/// Two variants with one text could not both be read back.
#[test]
fn a_text_enum_refuses_a_text_two_variants_share() {
    let msg = text_refusal(quote! {
        #[text_enum(error = UnlistedText)]
        enum Kind { #[text("cc")] A, #[text("cc")] B }
    });
    assert!(
        msg.contains("`Kind`") && msg.contains("`A` and `B`") && msg.contains("\"cc\""),
        "{msg}"
    );
}

/// The text is a string literal on every variant, once, and the error struct is named.
#[test]
fn a_text_enum_refuses_a_missing_or_wrong_value_or_error() {
    for (input, reason) in [
        (
            quote! { #[text_enum(error = E)] enum Kind { A } },
            "variant `A` needs exactly one `#[text(..)]`",
        ),
        (
            quote! { #[text_enum(error = E)] enum Kind { #[text(1)] A } },
            "variant `A` has a value that is no string",
        ),
        (
            quote! { enum Kind { #[text("a")] A } },
            "it needs exactly one `#[text_enum(error = Name)]`",
        ),
        (
            quote! { #[text_enum] enum Kind { #[text("a")] A } },
            "expected attribute arguments",
        ),
    ] {
        let msg = text_refusal(input);
        assert!(msg.contains("`Kind`") && msg.contains(reason), "{msg}");
    }
}

fn checked_out(input: proc_macro2::TokenStream) -> String {
    checked_text::expand(input).expect("expands").to_string()
}

fn checked_refusal(input: proc_macro2::TokenStream) -> String {
    checked_text::expand(input)
        .expect_err("the input is refused")
        .to_string()
}

/// The check is called before the store holds the text, so a character is named before a length.
#[test]
fn a_checked_text_runs_its_check_before_the_store_holds_the_text() {
    let out = checked_out(quote! {
        #[checked_text(error = PeTextError, held = Held, check = |t| alphabet(t, |b| b.is_ascii(), "ASCII"))]
        struct Name(Text<1, 8>);
    });
    let check = out.find("check (text) ?").expect("calls the check");
    let hold = out
        .find("as Held > :: hold (text)")
        .expect("holds the text");
    assert!(check < hold, "{out}");
    assert!(
        out.contains("| t | alphabet (t , | b | b . is_ascii () , \"ASCII\")"),
        "{out}"
    );
    for written in [
        "pub fn new (text : & str)",
        "pub fn as_str (& self)",
        "TryFrom < & str > for Name",
        "TryFrom < :: std :: string :: String > for Name",
        "From < Name > for :: std :: string :: String",
        "Display for Name",
    ] {
        assert!(out.contains(written), "{written}: {out}");
    }
}

/// A fn path is a check as a closure is.
#[test]
fn a_checked_text_check_may_be_a_fn_path() {
    let out = checked_out(quote! {
        #[checked_text(held = Held, error = E, check = checks::name)]
        struct Name(String);
    });
    assert!(out.contains("= checks :: name ;"), "{out}");
}

/// Without a tuple struct of one field and the whole attribute there is no text to check.
#[test]
fn a_checked_text_refuses_what_it_cannot_write_naming_the_type() {
    let attr = quote! { #[checked_text(error = E, held = H, check = f)] };
    for (input, reason) in [
        (
            quote! { #attr enum Name { A } },
            "only a struct holds checked text",
        ),
        (
            quote! { #attr struct Name { text: String } },
            "a tuple struct with one field",
        ),
        (
            quote! { #attr struct Name(String, u8); },
            "a tuple struct with one field",
        ),
        (
            quote! { #attr struct Name; },
            "a tuple struct with one field",
        ),
        (quote! { #attr struct Name<T>(T); }, "a generic type"),
        (
            quote! { #attr struct Name(pub String); },
            "its field is private",
        ),
        (
            quote! { struct Name(String); },
            "it needs exactly one `#[checked_text(",
        ),
        (
            quote! { #[checked_text(error = E, held = H)] struct Name(String); },
            "it needs exactly one `#[checked_text(",
        ),
        (
            quote! { #[checked_text(held = H, check = f)] struct Name(String); },
            "it needs exactly one `#[checked_text(",
        ),
        (
            quote! { #[checked_text(error = E, error = F, held = H, check = f)] struct Name(String); },
            "each `checked_text` key is given once",
        ),
        (
            quote! { #[checked_text(error = E, held = H, check = )] struct Name(String); },
            "expected a closure or a fn path",
        ),
    ] {
        let msg = checked_refusal(input);
        assert!(
            msg.contains("Name") && msg.contains(reason),
            "{reason}: {msg}"
        );
    }
}

fn payloads_out(input: proc_macro2::TokenStream) -> String {
    payloads::expand(input).expect("expands").to_string()
}

fn payloads_refusal(input: proc_macro2::TokenStream) -> String {
    payloads::expand(input)
        .expect_err("the input is refused")
        .to_string()
}

/// Each newtype variant gets a `From` of its payload and a `TryFrom` that hands the enum back.
#[test]
fn a_payloads_enum_converts_each_variant_both_ways() {
    let out = payloads_out(quote! {
        enum Data { Name(Text), List(List<Entry>) }
    });
    for written in [
        "From < Text > for Data",
        "TryFrom < Data > for Text",
        "From < List < Entry > > for Data",
        "TryFrom < Data > for List < Entry >",
        "type Error = Data",
        "other => :: core :: result :: Result :: Err (other)",
    ] {
        assert!(out.contains(written), "{written}: {out}");
    }
}

/// Two variants of one payload type would make `From` ambiguous.
#[test]
fn a_payloads_enum_refuses_a_payload_type_two_variants_hold() {
    let msg = payloads_refusal(quote! { enum Data { A(List<u8>), B(List < u8 >) } });
    assert!(
        msg.contains("`Data`") && msg.contains("`A` and `B`") && msg.contains("List"),
        "{msg}"
    );
}

/// Only an enum of one-field tuple variants converts.
#[test]
fn a_payloads_enum_refuses_what_is_not_a_newtype_enum() {
    for (input, reason) in [
        (quote! { struct Data(u8); }, "only an enum"),
        (quote! { enum Data<T> { A(T) } }, "a generic enum"),
        (quote! { enum Data {} }, "an enum with no variant"),
        (quote! { enum Data { A } }, "variant `A` is not a newtype"),
        (
            quote! { enum Data { A(u8, u8) } },
            "variant `A` is not a newtype",
        ),
        (
            quote! { enum Data { A { x: u8 } } },
            "variant `A` is not a newtype",
        ),
    ] {
        let msg = payloads_refusal(input);
        assert!(
            msg.contains("`Data`") && msg.contains(reason),
            "{reason}: {msg}"
        );
    }
}
