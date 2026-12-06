//! A declared wire from one output channel to one channel of the main output
//! (`MainOutput::input(i)`): what it puts on each main channel, the refusal of a
//! channel the output lacks, and the gain a wire to a main channel carries.
//!
//! Every figure is analytic: constants of exactly representable values.

use crate::committed::committed;
use crate::offline::offline;
use tutti_buffers::{ChannelLayout, InterleavedMut};
use tutti_graph_node::ForkByClone;
use tutti_modulation::Macro;
use tutti_nodes::testing::Const;
use tutti_session::{
    ConnectError, Declarations, Graph, MainOutput, Mention, ModulatorDecl, NodeDecl, PatchError,
    RangeDecl, Session, WireEnds, WireStart as _, Wires,
};
use tutti_units::{Bipolar, Gain, LineRange};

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

/// **A wire left out of a later patch leaves its channel without it and the
/// rest untouched**: `a` to channel 0, `b` and `a` to channel 1 are
/// `[A, B + A]`; leaving out `a`'s wire to channel 1 is `[A, B]`, leaving out
/// `b`'s as well is `[A, 0]` (a channel with no wire is silent), and leaving
/// out every wire is `[0, 0]`. Each patch sends one plan, and channel 0 is the
/// same bits throughout the first three.
#[test]
fn a_main_channel_wire_left_out_leaves_the_other_wires_untouched() {
    let wire = |from: &'static str, to| {
        Mention::new(from)
            .output(0)
            .connect(MainOutput::input(to))
            .unfaded()
    };
    let mut s = offline();
    let mut patch = |wires: &[(&'static str, usize)]| {
        let mut d = sources();
        d.extend(wires.iter().map(|&(from, to)| wire(from, to)));
        s.patch(d).unwrap();
        let sent = committed(&s.update());
        (first_frame(&mut s), sent)
    };
    let (frame, sent) = patch(&[("a", 0), ("b", 1), ("a", 1)]);
    assert_eq!(frame, [A, (0.0 + B) + A]);
    assert_eq!(sent, 1);
    for (kept, want) in [
        (&[("a", 0), ("b", 1)][..], [A, B]),
        (&[("a", 0)][..], [A, 0.0]),
        (&[][..], [0.0, 0.0]),
    ] {
        let (frame, sent) = patch(kept);
        assert_eq!(frame.map(f32::to_bits), want.map(f32::to_bits), "{kept:?}");
        assert_eq!(sent, 1, "{kept:?}: the omitted wire is one structural edit");
    }
}

/// **A route onto a main-channel wire's gain scales that channel by the
/// analytic amount**: the wire's gain is `w = base + depth * macro * span`,
/// here `1.0 + 0.25 * 0.5 * 4 = 1.5` over the range `-2..=2`, so channel 1 is
/// `0.0 + 1.5 * A` and channel 0 is silent.
#[test]
fn a_route_onto_a_main_channel_wires_gain_scales_that_channel() {
    let wire = Mention::new("a")
        .output(0)
        .connect(MainOutput::input(1))
        .unfaded()
        .initial_gain(Gain::new(1.0));
    let source = ModulatorDecl::macro_("macro", Macro(0.5));
    let mut d = sources();
    d.extend([RangeDecl::new(
        wire.gain(),
        LineRange::new(Gain::new(-2.0), Gain::new(2.0)).unwrap(),
    )]);
    d.extend([source.modulate(wire.gain(), Bipolar::of(0.25))]);
    d.extend([source]);
    d.extend([wire]);
    let mut s = offline();
    s.patch(d).unwrap();
    for _ in 0..4 {
        let _ = s.update();
    }
    assert_eq!(s.modulation_problems(), vec![], "the declarations apply");
    // Past the lane's first block the figure is exact.
    let mut block = vec![f32::NAN; 64 * 2];
    for _ in 0..12 {
        s.render(&mut InterleavedMut::new(&mut block, ChannelLayout::STEREO).unwrap());
    }
    let want = [0.0f32, 0.0 + 1.5 * A];
    for frame in block.as_chunks::<2>().0 {
        assert_eq!(frame.map(f32::to_bits), want.map(f32::to_bits));
    }
}
