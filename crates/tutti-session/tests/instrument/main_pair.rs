//! A node with five outputs is played by the two it names: the handle's strip
//! reads them, and the others stay on the node.

use crate::instrument_support::Rig;
use tutti_buffers::ChannelLayout;
use tutti_graph_node::{
    Cx, ForkByClone, HostValues, Initials, InstrumentNode, IntoNode, Io, Node, NodeConfig,
    NodeParts, Prepare, Shape, Status,
};
use tutti_session::{
    InstrumentDecl, MainOutput, Owner, PatchError, SessionEnd, WireEnds, WireStart,
};
use tutti_units::Losses;

/// Output `c` is the constant `c + 1`, whatever it is played.
#[derive(Clone)]
struct Five(u16);

impl Node for Five {
    fn shape(&self) -> Shape {
        Shape::source_unassigned(ChannelLayout::from_count(5)).events(self.0, 0)
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
        for c in 0..5 {
            io.output(c).fill(c as f32 + 1.0);
        }
        Status::Modified
    }
    fn reset(&mut self) {}
}

/// The config of a [`Dressed`]: it has no value or structure to compare.
#[derive(Clone)]
struct DressedConfig(Main);

/// Which pair of the five outputs is played, and how many event inputs the node has.
#[derive(Clone, Copy)]
struct Main([u16; 2], u16);

struct Dressed(ForkByClone<Five>, [u16; 2]);

impl IntoNode for Dressed {
    type Controls = ();
    fn into_parts(self) -> NodeParts<()> {
        self.0.into_parts()
    }
}
impl InstrumentNode<f32> for Dressed {
    fn main_outputs(&self) -> [u16; 2] {
        self.1
    }
}
impl NodeConfig<f32> for DressedConfig {
    type Node = Dressed;
    fn build(&self, _: &HostValues) -> Dressed {
        Dressed(ForkByClone(Five(self.0.1)), self.0.0)
    }
    fn same_structure(&self, other: &Self) -> bool {
        self.0.0 == other.0.0
    }
    fn initials(&self) -> Initials {
        Initials::default()
    }
}

/// The config of the node the tests play: its main pair is outputs 2 and 3.
fn dressed() -> DressedConfig {
    DressedConfig(Main([2, 3], 1))
}

#[test]
fn the_pair_a_node_names_is_the_one_played() {
    let mut rig = Rig::declared(crate::instrument_support::rig::offline_session(), dressed());
    rig.render_to(4 * crate::instrument_support::BLOCK);
    let at = rig.frame() - 1;
    assert_eq!((rig.left[at], rig.right[at]), (3.0, 4.0));
}

/// Wiring is the patch's: an instrument declared with no wire to the main output
/// is silent there, and the patch that adds the wire plays the same pair.
#[test]
fn a_declared_instrument_reaches_the_main_output_only_by_its_wire() {
    use tutti_buffers::{ChannelLayout, InterleavedMut};
    let mut session = crate::instrument_support::rig::offline_session();
    session
        .patch(InstrumentDecl::new("i", dressed()))
        .expect("an instrument");
    let _ = session.update();
    let mut buf = vec![0.0f32; 2 * crate::instrument_support::BLOCK];
    let mut last_block = |session: &mut tutti_session::Session| {
        for _ in 0..4 {
            session.render(&mut InterleavedMut::new(&mut buf, ChannelLayout::STEREO).unwrap());
            let _ = session.update();
        }
        buf[buf.len() - 2..].to_vec()
    };
    assert_eq!(
        last_block(&mut session),
        [0.0, 0.0],
        "nothing reaches the main output"
    );
    let instrument = InstrumentDecl::new("i", dressed());
    let wire = (&instrument).connect(MainOutput);
    session.patch((instrument, wire)).unwrap();
    assert_eq!(last_block(&mut session), [3.0, 4.0]);
}

/// A pair that names an output the node lacks refuses the patch, naming the port.
#[test]
fn a_pair_past_the_outputs_is_refused() {
    let mut session = crate::instrument_support::rig::offline_session();
    let refused = session
        .patch(InstrumentDecl::new("i", DressedConfig(Main([4, 5], 1))))
        .expect_err("output 5 does not exist");
    match refused {
        PatchError::Wire {
            ends: WireEnds::Channel(ends),
            cause: tutti_session::ConnectError::NoSuchOutPort(port),
        } => assert_eq!((ends.output, port.index()), (5, 5)),
        other => panic!("{other}"),
    }
}

/// A played node with no event input has no queue to take: the patch is
/// refused naming the missing input, and the same node with one is accepted.
#[test]
fn a_played_node_with_no_event_input_is_refused_by_name() {
    let mut session = crate::instrument_support::rig::offline_session();
    let refused = session
        .patch(InstrumentDecl::new("i", DressedConfig(Main([2, 3], 0))))
        .expect_err("no event input to play");
    match refused {
        PatchError::Wire {
            ends: WireEnds::Event(Owner::App("i"), 0, Owner::App("i"), 0),
            cause: tutti_session::ConnectError::NoSuchEventIn(_),
        } => {}
        other => panic!("{other}"),
    }
    session
        .patch(InstrumentDecl::new("i", dressed()))
        .expect("one event input takes the queue");
}

/// The keys count what their queue dropped: with a ring's worth of messages
/// waiting for frames far ahead, three more for frames still further are lost,
/// and the keys say so.
#[test]
fn the_keys_count_what_their_queue_dropped() {
    use tutti_units::Frame;
    let mut rig = Rig::declared(crate::instrument_support::rig::offline_session(), dressed());
    let on = crate::instrument_support::midi::note_on(0, 60, 100);
    for k in 0..256u64 {
        rig.keys_mut().push(Frame::new(1_000_000 + k), on).unwrap();
    }
    rig.block();
    assert_eq!(rig.keys().losses(), Losses::NONE);
    for k in 0..3u64 {
        rig.keys_mut().push(Frame::new(9_000_000 + k), on).unwrap();
    }
    rig.block();
    assert_eq!(rig.keys().losses(), Losses::evicted(3));
}

/// A main output of five channels is not fed from an instrument with sends: the
/// strip is a stereo pair, so the wire to a five-wide main output is refused
/// (a fold the main output does not make), and no channel reads a send.
#[test]
fn a_wide_main_output_refuses_the_strip_and_never_reads_the_sends() {
    use tutti_buffers::{ChannelLayout, InterleavedMut};
    use tutti_session::ConnectError;
    // A five-channel device: the main output is as wide as it.
    let mut session = tutti_session::Session::builder()
        .sample_rate(tutti_units::SampleRate::SR_48K)
        .max_block(tutti_buffers::MaxBlock::of(tutti_units::Samples::new(64)))
        .outputs(ChannelLayout::from(5u16))
        .build()
        .expect("an offline session builds");
    let instrument = InstrumentDecl::new("i", dressed());
    let wire = (&instrument).connect(MainOutput);
    match session.patch((instrument, wire)) {
        Err(PatchError::Wire {
            ends: WireEnds::Main(Owner::App("i"), Owner::Session(SessionEnd::MainOutput)),
            cause: ConnectError::MainOutputFold { .. },
        }) => {}
        other => panic!("{other:?}"),
    }
    let _ = session.update();
    let mut buf = vec![0.0f32; 64 * 5];
    session.render(&mut InterleavedMut::new(&mut buf, ChannelLayout::from(5u16)).unwrap());
    assert!(
        buf.iter().all(|&v| v == 0.0),
        "nothing reaches the main output"
    );
}
