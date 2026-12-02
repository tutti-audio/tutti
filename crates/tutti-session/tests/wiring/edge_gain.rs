//! A declared wire's gain (doc 013, "Edge gain", G3): the lane a wire carries
//! with its `initial_gain`, what changing it does, and what leaving a wire out
//! does to its weight.
//!
//! Every figure is analytic: constants of exactly representable values and
//! weights, so the weighted fold `(0.0 + w * a) + b` is exact in `f32`.

use crate::committed::committed;
use crate::offline::offline;
use tutti_buffers::ChannelLayout;
use tutti_buffers::InterleavedMut;
use tutti_graph::ForkByClone;
use tutti_nodes::testing::{Const, Through};
use tutti_session::{Declarations, Graph, MainOutput, Mention, NodeDecl, Session, WireStart as _};
use tutti_units::Gain;

const A: f32 = 0.25;
const B: f32 = 0.5;
const BLOCK: usize = 64;

/// Where the constants `a` and `b` are wired: into a pass-through `sink` that
/// feeds the main output, into the main output itself, or into its right
/// channel alone.
#[derive(Clone, Copy)]
enum Ending {
    Sink,
    MainOutput,
    RightChannel,
}

impl Ending {
    /// The main channel the wires are heard on; the other one is silent for
    /// `RightChannel`.
    fn heard_on(self) -> usize {
        usize::from(matches!(self, Ending::RightChannel))
    }
}

/// The wires of one patch: `a` with its gain, and `b` with its gain, each
/// absent when `None`; a `Some(None)` is a plain wire.
#[derive(Clone, Copy)]
struct Wires {
    a: Option<Option<f64>>,
    b: Option<Option<f64>>,
}

const PLAIN: Wires = Wires {
    a: Some(None),
    b: Some(None),
};

fn patch(into: Ending, wires: Wires) -> Declarations<&'static str, Graph> {
    let mut d = Declarations::default();
    d.extend([
        NodeDecl::new("a", ForkByClone(Const::mono(A))),
        NodeDecl::new("b", ForkByClone(Const::mono(B))),
    ]);
    d.extend([NodeDecl::new("sink", ForkByClone(Through::mono()))]);
    d.extend([Mention::new("sink").connect(MainOutput).unfaded()]);
    for (key, gain) in [("a", wires.a), ("b", wires.b)] {
        let Some(gain) = gain else { continue };
        match into {
            Ending::Sink => {
                let wire = Mention::new(key).connect(Mention::new("sink")).unfaded();
                d.extend([match gain {
                    Some(g) => wire.initial_gain(Gain::new(g)),
                    None => wire,
                }]);
            }
            Ending::MainOutput => {
                let wire = Mention::new(key).connect(MainOutput).unfaded();
                d.extend([match gain {
                    Some(g) => wire.initial_gain(Gain::new(g)),
                    None => wire,
                }]);
            }
            Ending::RightChannel => {
                let wire = Mention::new(key)
                    .output(0)
                    .connect(MainOutput::input(1))
                    .unfaded();
                d.extend([match gain {
                    Some(g) => wire.initial_gain(Gain::new(g)),
                    None => wire,
                }]);
            }
        }
    }
    d
}

/// Commits and renders two blocks, so a weight that moved has finished its
/// one-block ramp; returns the last block's channel the ending feeds and how
/// many plans the update sent. A channel ending leaves the other channel
/// silent.
fn settled(s: &mut Session, into: Ending) -> (Vec<f32>, usize) {
    let sent = committed(&s.update());
    let mut block = vec![f32::NAN; BLOCK * 2];
    for _ in 0..2 {
        s.render(&mut InterleavedMut::new(&mut block, ChannelLayout::STEREO).unwrap());
    }
    let heard = into.heard_on();
    let channel = |c: usize| -> Vec<f32> { block.iter().skip(c).step_by(2).copied().collect() };
    if matches!(into, Ending::RightChannel) {
        assert!(
            all_are(&channel(1 - heard), 0.0),
            "the other channel is silent"
        );
    }
    (channel(heard), sent)
}

fn all_are(block: &[f32], want: f32) -> bool {
    block.iter().all(|x| x.to_bits() == want.to_bits())
}

/// A wire's gain is its weight in the sum, wherever the wire ends (a sink, the
/// main bus, one main channel): a plain wire is the plain sum; declaring a
/// gain is structural (one plan) and gives
/// the weighted fold; changing the declared gain is a control (no plan) and the
/// render follows; declaring the wire plain again is structural and gives the
/// plain sum.
#[test]
fn a_wire_gain_is_its_weight_declared_changed_and_cleared() {
    for into in [Ending::Sink, Ending::MainOutput, Ending::RightChannel] {
        let mut s = offline();
        s.patch(patch(into, PLAIN)).unwrap();
        let (block, _) = settled(&mut s, into);
        assert!(all_are(&block, A + B), "plain");

        let weighted = |a, b| Wires {
            a: Some(Some(a)),
            b: Some(Some(b)),
        };
        s.patch(patch(into, weighted(0.5, -0.25))).unwrap();
        let (block, sent) = settled(&mut s, into);
        assert!(all_are(&block, (0.0 + 0.5 * A) + -0.25 * B), "declared");
        assert_eq!(sent, 1, "a declared lane is structural");

        s.patch(patch(into, weighted(2.0, -0.25))).unwrap();
        let (block, sent) = settled(&mut s, into);
        assert!(all_are(&block, (0.0 + 2.0 * A) + -0.25 * B), "changed");
        assert_eq!(sent, 0, "a moved weight is a control, not a rewire");

        s.patch(patch(into, PLAIN)).unwrap();
        let (block, sent) = settled(&mut s, into);
        assert!(all_are(&block, A + B), "the plain sum again");
        assert_eq!(sent, 1, "clearing is structural");
    }
}

/// A wire that is left out takes its weight with it: the next commit is valid
/// (a stale entry would fail it), and the wire declared again is plain, not
/// weighted again.
#[test]
fn leaving_a_wire_out_drops_its_weight() {
    for into in [Ending::Sink, Ending::MainOutput, Ending::RightChannel] {
        let mut s = offline();
        s.patch(patch(
            into,
            Wires {
                a: Some(Some(0.5)),
                b: Some(None),
            },
        ))
        .unwrap();
        let (block, _) = settled(&mut s, into);
        assert!(all_are(&block, (0.0 + 0.5 * A) + B));

        s.patch(patch(
            into,
            Wires {
                a: None,
                b: Some(None),
            },
        ))
        .unwrap();
        let (block, sent) = settled(&mut s, into);
        assert!(all_are(&block, B), "valid, and just b");
        assert_eq!(sent, 1);

        s.patch(patch(into, PLAIN)).unwrap();
        let (block, _) = settled(&mut s, into);
        assert!(all_are(&block, A + B), "added back plain, no stale weight");
    }
}
