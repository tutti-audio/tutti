//! A declared wire from one output channel to one channel of the main output
//! (`MainOutput::input(i)`): what it puts on each main channel, the refusal of a
//! channel the output lacks, and the gain a wire to a main channel carries.
//!
//! Every figure is analytic: constants of exactly representable values.

use crate::committed::committed;
use crate::offline::offline;
use tutti_buffers::{ChannelLayout, InterleavedMut};
use tutti_graph::ForkByClone;
use tutti_nodes::testing::Const;
use tutti_session::{
    ConnectError, Declarations, Graph, MainOutput, Mention, NodeDecl, PatchError, Session,
    WireEnds, WireStart as _,
};
use tutti_units::Gain;

const A: f32 = 0.25;
const B: f32 = 0.5;

/// The first frame of the committed block, per main channel.
fn first_frame(s: &mut Session) -> [f32; 2] {
    let _ = s.update();
    let mut block = vec![f32::NAN; 64 * 2];
    s.render(&mut InterleavedMut::new(&mut block, ChannelLayout::STEREO).unwrap());
    [block[0], block[1]]
}

fn sources() -> Declarations<&'static str, Graph> {
    let mut d = Declarations::default();
    d.extend([
        NodeDecl::new("a", ForkByClone(Const::mono(A))),
        NodeDecl::new("b", ForkByClone(Const::mono(B))),
    ]);
    d
}

/// **A wire to a main channel puts the source there and silence elsewhere**:
/// source channel 0 to main channel 1 is heard on 1 alone, and the other way
/// round on channel 0 alone.
#[test]
fn a_wire_to_a_main_channel_feeds_that_channel_only() {
    for (to, want) in [(1, [0.0, A]), (0, [A, 0.0])] {
        let mut s = offline();
        let mut d = sources();
        d.extend([Mention::new("a")
            .output(0)
            .connect(MainOutput::input(to))
            .unfaded()]);
        s.patch(d).expect("the channel is there");
        assert_eq!(first_frame(&mut s), want, "main channel {to}");
    }
}

/// **A channel the main output lacks is refused by name, and nothing is
/// stored**: the stereo output has no channel 2.
#[test]
fn a_main_channel_past_the_output_is_refused() {
    let mut s = offline();
    let _ = s.update();
    let mut d = sources();
    d.extend([Mention::new("a").output(0).connect(MainOutput::input(2))]);
    let Err(PatchError::Wire { ends, cause }) = s.patch(d) else {
        panic!("a refusal of the wire");
    };
    assert!(matches!(ends, WireEnds::Channel(_)), "{ends:?}");
    assert_eq!(cause, ConnectError::NoSuchInPort(MainOutput::channel(2)));
    assert_eq!(committed(&s.update()), 0, "nothing was stored");
}

/// **Declaring the same wire again changes nothing**: the second patch sends
/// no plan.
#[test]
fn a_main_channel_wire_declared_twice_commits_once() {
    let mut s = offline();
    let declared = || {
        let mut d = sources();
        d.extend([Mention::new("a")
            .output(0)
            .connect(MainOutput::input(1))
            .unfaded()]);
        d
    };
    s.patch(declared()).unwrap();
    assert_eq!(committed(&s.update()), 1);
    s.patch(declared()).unwrap();
    assert_eq!(committed(&s.update()), 0, "the wire is kept");
}

/// **Wires into one main channel sum, and a wire's initial gain weights it**:
/// `a` at gain 0.5 and `b` at 2 into channel 1 are `0.5 * A + 2 * B`, and the
/// other channel stays silent.
#[test]
fn wires_into_one_main_channel_sum_with_their_gains() {
    let mut s = offline();
    let mut d = sources();
    d.extend([
        Mention::new("a")
            .output(0)
            .connect(MainOutput::input(1))
            .unfaded()
            .initial_gain(Gain::new(0.5)),
        Mention::new("b")
            .output(0)
            .connect(MainOutput::input(1))
            .unfaded()
            .initial_gain(Gain::new(2.0)),
    ]);
    s.patch(d).unwrap();
    assert_eq!(first_frame(&mut s), [0.0, (0.0 + 0.5 * A) + 2.0 * B]);
}
