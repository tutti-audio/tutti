//! A port holds a set of sources and the graph sums it (doc 013, "Audio
//! fan-in sums", point 7): the wires a patch declares into one port, and the
//! output tap that hears a summed channel whole.
//!
//! Every figure is analytic: constants of exactly representable values, whose
//! sum is exact in `f32`.

use crate::committed::committed;
use crate::offline::offline;
use tutti_buffers::ChannelLayout;
use tutti_buffers::InterleavedMut;
use tutti_graph::ForkByClone;
use tutti_nodes::testing::{Const, Through};
use tutti_session::{Declarations, Graph, MainOutput, Mention, NodeDecl, Session, WireStart as _};
use tutti_units::Samples;

const A: f32 = 0.25;
const B: f32 = 0.5;
const C: f32 = 0.125;

/// Commits and renders one 64-frame block; returns output channel 0 and the
/// number of plans the update sent.
fn left(s: &mut Session) -> (Vec<f32>, usize) {
    let sent = committed(&s.update());
    let mut block = vec![f32::NAN; 64 * 2];
    s.render(&mut InterleavedMut::new(&mut block, ChannelLayout::STEREO).unwrap());
    (block.iter().step_by(2).copied().collect(), sent)
}

/// Constants `a`, `b`, `c` (`A`, `B`, `C`) and a pass-through `sink` on the
/// main output, with a wire from each of `sources` into the sink.
fn patch(sources: &[&'static str]) -> Declarations<&'static str, Graph> {
    let mut d = Declarations::default();
    d.extend([
        NodeDecl::new("a", ForkByClone(Const::mono(A))),
        NodeDecl::new("b", ForkByClone(Const::mono(B))),
        NodeDecl::new("c", ForkByClone(Const::mono(C))),
    ]);
    d.extend([NodeDecl::new("sink", ForkByClone(Through::mono()))]);
    d.extend(
        sources
            .iter()
            .map(|&from| Mention::new(from).connect(Mention::new("sink")).unfaded()),
    );
    d.extend([Mention::new("sink").connect(MainOutput).unfaded()]);
    d
}

/// Wires into one port sum, whatever order they are declared in, and a wire
/// declared twice is one wire (not a weight of 2).
#[test]
fn wires_into_one_port_sum() {
    let mut s = offline();
    s.patch(patch(&["b", "a"])).unwrap();
    assert!(left(&mut s).0.iter().all(|&x| x == A + B));
    s.patch(patch(&["a", "a"])).unwrap();
    assert!(left(&mut s).0.iter().all(|&x| x == A));
}

/// A port holds exactly the wires the patch declares: leaving one out takes
/// it out, down to one and to none (silence), and each change is one plan.
#[test]
fn a_port_holds_exactly_the_wires_declared() {
    let mut s = offline();
    s.patch(patch(&["a", "b"])).unwrap();
    let (block, sent) = left(&mut s);
    assert!(block.iter().all(|&x| x == A + B));
    assert_eq!(sent, 1);
    for (declared, want) in [
        (&["a"][..], A),
        (&[][..], 0.0),
        (&["c"][..], C),
        (&["b", "a"][..], A + B),
        (&["c"][..], C),
    ] {
        s.patch(patch(declared)).unwrap();
        let (block, sent) = left(&mut s);
        assert!(block.iter().all(|&x| x == want), "{declared:?}: {block:?}");
        assert_eq!(sent, 1, "{declared:?}: one change, one plan");
    }
}

/// A patch that declares the same set of wires, in any order, changes nothing,
/// so no plan is sent; a real change sends one.
#[test]
fn a_patch_that_changes_no_wire_sends_no_plan() {
    let mut s = offline();
    s.patch(patch(&["a", "b"])).unwrap();
    assert_eq!(left(&mut s).1, 1, "a change");
    for same in [&["a", "b"][..], &["b", "a"][..]] {
        s.patch(patch(same)).unwrap();
        assert_eq!(left(&mut s).1, 0, "{same:?}");
    }
    assert_eq!(left(&mut s).1, 0, "an update with no patch");
    s.patch(patch(&["a", "b", "c"])).unwrap();
    assert_eq!(left(&mut s).1, 1, "a new source");
}

/// The output tap hears a fan-in channel whole, before and after the fan-in
/// is wired, and follows it as it changes.
#[test]
fn the_output_tap_hears_the_sum() {
    let mut s = offline();
    s.patch(patch(&["a", "b"])).unwrap();
    let mut tap = s
        .open_main_output_tap(Samples::new(1_024))
        .expect("the sources exist")
        .into_reader();
    assert!(left(&mut s).0.iter().all(|&x| x == A + B));
    s.patch(patch(&["a", "b", "c"])).unwrap();
    assert!(left(&mut s).0.iter().all(|&x| x == A + B + C));

    let mut got = vec![f32::NAN; 128 * 2];
    let layout = tap.layout();
    assert_eq!(
        tap.pop_into(InterleavedMut::new(&mut got, layout).unwrap())
            .unwrap(),
        Samples::new(128)
    );
    let lane: Vec<f32> = got.iter().step_by(2).copied().collect();
    assert!(lane[..64].iter().all(|&x| x == A + B), "{lane:?}");
    assert!(lane[64..].iter().all(|&x| x == A + B + C), "{lane:?}");
    // The sink is mono: a mono bus feeds both channels of the stereo output.
    assert!(
        got.iter()
            .skip(1)
            .step_by(2)
            .zip(&lane)
            .all(|(r, l)| r == l)
    );
}
