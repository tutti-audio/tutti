//! The declared wiring vocabulary: what a main-bus wire to the main output
//! feeds and refuses, a wire's initial gain, and a port a wire names.
//!
//! Every figure is analytic: constants of exactly representable values.

use crate::committed::committed;
use crate::offline::offline;
use tutti_buffers::{ChannelLayout, ChannelTopology};
use tutti_buffers::{FoldError, InterleavedMut};
use tutti_graph_node::ForkByClone;
use tutti_nodes::PolarityConfig;
use tutti_nodes::testing::{Const, Through};
use tutti_session::{
    ChannelEnds, ConnectError, MainOutput, Mention, NodeDecl, Owner, PatchError, Session,
    SessionEnd, WireEnds, WireStart as _, Wires,
};
use tutti_units::Gain;

/// The first frame of a committed 64-frame block, per channel.
fn first_frame(s: &mut Session) -> [f32; 2] {
    let _ = s.update();
    let mut block = vec![f32::NAN; 64 * 2];
    s.render(&mut InterleavedMut::new(&mut block, ChannelLayout::STEREO).unwrap());
    [block[0], block[1]]
}

/// `source` declared under "src" and wired to the main output.
fn to_main(
    source: ForkByClone<Const>,
) -> impl tutti_session::IntoPatch<&'static str, tutti_session::Graph> {
    (
        NodeDecl::new("src", source),
        Mention::new("src").connect(MainOutput).unfaded(),
    )
}

/// **A main bus connected to the main output feeds its channels in order**: a stereo
/// constant (0.25, 0.5) is heard as (0.25, 0.5). A mono one, narrower than the
/// main output, is placed by speaker: a lone channel feeds the front pair of a stereo
/// main output at gain 1.0, so (0.5) is heard as (0.5, 0.5).
#[test]
fn a_main_bus_feeds_the_main_outputs_channels_in_order() {
    let mut s = offline();
    s.patch(to_main(ForkByClone(Const::frame(&[0.25, 0.5]))))
        .unwrap();
    assert_eq!(first_frame(&mut s), [0.25, 0.5]);

    let mut s = offline();
    s.patch(to_main(ForkByClone(Const::mono(0.5)))).unwrap();
    assert_eq!(first_frame(&mut s), [0.5, 0.5]);
}

/// **A mono bus into a declared stereo main output is placed by speaker** as into an
/// undeclared one: (0.5) is heard as (0.5, 0.5).
#[test]
fn a_mono_bus_feeds_both_channels_of_a_declared_stereo_main_output() {
    let mut s = offline();
    s.declare_main_output_topology(tutti_buffers::Bed::Stereo.topology())
        .expect("a stereo main output");
    s.patch(to_main(ForkByClone(Const::mono(0.5)))).unwrap();
    assert_eq!(first_frame(&mut s), [0.5, 0.5]);
}

/// **A narrower bus with no place on the main output is refused, never truncated**:
/// a main output declared as two unassigned channels names no speaker a mono bus
/// could feed, so the fold fails, the refusal names it, and nothing is stored.
#[test]
fn a_bus_with_no_place_on_the_main_output_is_refused() {
    let mut s = offline();
    s.declare_main_output_topology(ChannelTopology::unassigned(ChannelLayout::STEREO).unwrap())
        .expect("an unassigned stereo main output");
    let _ = s.update();
    let refused = s.patch(to_main(ForkByClone(Const::mono(0.5))));
    let Err(PatchError::Wire { ends, cause }) = refused else {
        panic!("a fold refusal, got {refused:?}");
    };
    assert_eq!(
        ends,
        WireEnds::Main(Owner::App("src"), Owner::Session(SessionEnd::MainOutput))
    );
    assert!(matches!(
        cause,
        ConnectError::MainOutputFold {
            cause: FoldError::Unassigned { .. },
            ..
        }
    ));
    assert!(s.key::<ForkByClone<Const>>(&"src").is_err());
    assert_eq!(committed(&s.update()), 0, "nothing was stored");
}

/// **A bus wider than the main output is refused, never truncated**, and nothing is
/// stored.
#[test]
fn a_bus_wider_than_the_main_output_is_refused() {
    let mut s = offline();
    let _ = s.update();
    let refused = s.patch(to_main(ForkByClone(Const::frame(&[1.0, 2.0, 3.0]))));
    let Err(PatchError::Wire { ends, cause }) = refused else {
        panic!("a width refusal, got {refused:?}");
    };
    assert_eq!(
        ends,
        WireEnds::Main(Owner::App("src"), Owner::Session(SessionEnd::MainOutput))
    );
    assert!(matches!(
        cause,
        ConnectError::MainOutputNarrow {
            from_width: 3,
            main_output_width: 2,
            ..
        }
    ));
    assert!(s.key::<ForkByClone<Const>>(&"src").is_err());
    assert_eq!(committed(&s.update()), 0, "nothing was stored");
}

/// **An input the node does not have is named and refused**, and nothing is
/// stored. (An output past the node's is
/// `patch_wires::a_bad_port_is_refused_with_nothing_changed`.)
#[test]
fn an_input_that_is_not_there_is_refused() {
    let mut s = offline();
    let _ = s.update();
    let src = NodeDecl::new("src", ForkByClone(Const::mono(0.5)));
    let through = NodeDecl::new("through", ForkByClone(Through::mono()));
    let wire = src.output(0).connect(through.input(1));
    let refused = s.patch((src, through, wire));
    assert!(
        matches!(
            &refused,
            Err(PatchError::Wire { cause: ConnectError::NoSuchInPort(p), .. }) if p.index() == 1
        ),
        "{refused:?}"
    );
    assert_eq!(committed(&s.update()), 0, "nothing was stored");
}

/// **A wire into a key follows the key to the node of another type it is
/// declared as**: `x` is a pass-through, then a polarity inversion (a config of
/// another type, so a new node), and the wires on either side of it are made
/// again onto the new node. The source's `[0.25, 0.5]` is heard as it was, then
/// inverted.
#[test]
fn a_wire_into_a_key_follows_the_key_to_a_node_of_another_type() {
    let mut s = offline();
    let wires = || {
        (
            NodeDecl::new("src", ForkByClone(Const::frame(&[0.25, 0.5]))),
            Mention::new("src").connect(Mention::new("x")).unfaded(),
            Mention::new("x").connect(MainOutput).unfaded(),
        )
    };
    let (src, into, out) = wires();
    let x = NodeDecl::new("x", ForkByClone(Through::new(ChannelLayout::STEREO)));
    s.patch((src, x, into, out)).unwrap();
    assert_eq!(first_frame(&mut s), [0.25, 0.5]);

    let (src, into, out) = wires();
    let x = NodeDecl::new("x", PolarityConfig::all(ChannelLayout::STEREO).unwrap());
    let patched = s.patch((src, x, into, out)).unwrap();

    assert_eq!(patched.readded, ["x"]);
    assert_eq!(first_frame(&mut s), [-0.25, -0.5]);
}

/// **A wire's initial gain weights the wire**: `0.5` of 0.5 is heard; a patch
/// that declares the wire without a gain makes it plain again; a gain that is not
/// a number is refused naming the wire and stores nothing.
#[test]
fn a_wires_initial_gain_weights_it() {
    let mut s = offline();
    let patch = |gain: Option<Gain>| {
        let src = NodeDecl::new("src", ForkByClone(Const::mono(0.5)));
        let through = NodeDecl::new("through", ForkByClone(Through::mono()));
        let wire = src.output(0).connect(through.input(0)).unfaded();
        let wire = match gain {
            Some(gain) => wire.initial_gain(gain),
            None => wire,
        };
        (
            src,
            through,
            wire,
            Mention::new("through").connect(MainOutput).unfaded(),
        )
    };
    s.patch(patch(Some(Gain::new(0.5)))).unwrap();
    assert_eq!(first_frame(&mut s), [0.25, 0.25]);
    s.patch(patch(None)).unwrap();
    assert_eq!(first_frame(&mut s), [0.5, 0.5]);

    assert_eq!(
        s.patch(patch(Some(Gain::new(f64::NAN)))).map(drop),
        Err(PatchError::NotFiniteGain(WireEnds::Channel(ChannelEnds {
            source: Owner::App("src"),
            output: 0,
            sink: Owner::App("through"),
            input: 0,
        })))
    );
    assert_eq!(committed(&s.update()), 0, "nothing was stored");
    assert_eq!(first_frame(&mut s), [0.5, 0.5], "the wire is as it was");
}
