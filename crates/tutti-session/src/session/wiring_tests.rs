//! Session machinery that no declaration reaches, tested over the `pub(crate)`
//! graph: a swap's seeding of values a declaration cannot hold, the gain lane of
//! a wire an app cannot address, the compensation published for main output
//! channels fed by hand, a node no key names, and a cell entry the update
//! sweeps.

#![allow(
    unreachable_pub,
    reason = "a node declared with the cells form is the `Node` of its pub config, so it is pub"
)]

use crate::Target;
use std::num::NonZeroU32;
use std::sync::Arc;

use tutti_buffers::{ChannelLayout, ChannelTopology, InterleavedMut};
use tutti_graph_node::{
    Cx, DeclaredUnit, Event, ForkByClone, HasPublished, HostValues, Initials, IntoNode, Io, Node,
    NodeConfig, NodeParts, Offset, OutEvents, ParamNode, ParamSet, Params, Prepare, Shape, Status,
    declare_params,
};
use tutti_nodes::testing::Const;
use tutti_nodes::{CompressorConfig, KeySource};
use tutti_nodes::{LimiterConfig, LimiterControls, LimiterNode};
use tutti_rt::{Param, Publisher, Reader};
use tutti_ump::Ump;
use tutti_units::{Db, Gain, Hz, Q, SampleRate, Samples, Seconds, UnitParam};

use crate::{
    ChangedBy, ChannelEdge, Click, Declarations, Graph, InputPort, MainOutput, Mention, NodeDecl,
    OutputPort, Session, SessionEvent, ValueErrorKind, WireStart as _, Wires,
};

#[path = "../../tests/support/echo_node.rs"]
mod echo_node;
use echo_node::RelayConfig;

fn session() -> Session {
    Session::builder()
        .outputs_floor(ChannelLayout::MONO)
        .outputs(ChannelLayout::MONO)
        .sample_rate(SampleRate::SR_48K)
        .block_dates(crate::BlockDates::Frames)
        .build()
        .expect("builds")
}

// ---------------------------------------------------------------------------
// A swap's seeding.
// ---------------------------------------------------------------------------

/// A node with a `Hz` cutoff and a `Q`, the second declared only when `with_q`.
#[derive(Clone)]
struct Tone {
    cutoff: Param<Hz>,
    q: Param<Q>,
    with_q: bool,
}

impl Tone {
    fn new(cutoff: f64, q: f64) -> Self {
        Self {
            cutoff: Param::new(Hz::new(cutoff)),
            q: Param::new(Q::new(q)),
            with_q: true,
        }
    }

    /// The same node declaring only its cutoff.
    fn without_q(mut self) -> Self {
        self.with_q = false;
        self
    }
}

impl Node for Tone {
    fn shape(&self) -> Shape {
        Shape::source_unassigned(ChannelLayout::MONO)
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
        io.output(0).fill(0.0);
        Status::Modified
    }
    fn reset(&mut self) {}
}

impl ParamNode for Tone {
    fn param_set(&self) -> ParamSet {
        if self.with_q {
            return self.declared_set();
        }
        ParamSet::builder()
            .param(
                DeclaredUnit::of::<Hz>(),
                UnitParam::Cutoff,
                self.cutoff.cell(),
            )
            .build()
    }
    fn fork_fresh(&self) -> Self {
        let mut fork = self.clone();
        fork.cutoff.detach();
        fork.q.detach();
        fork
    }
}

declare_params!([] Tone, n { Cutoff => Hz = &n.cutoff, Q => Q = &n.q });

/// A node whose cutoff is in seconds: the address `Tone`'s cutoff has, in
/// another unit.
#[derive(Clone)]
struct Delay {
    cutoff: Param<Seconds>,
}

impl Node for Delay {
    fn shape(&self) -> Shape {
        Shape::source_unassigned(ChannelLayout::MONO)
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
        io.output(0).fill(0.0);
        Status::Modified
    }
    fn reset(&mut self) {}
}

impl ParamNode for Delay {
    fn param_set(&self) -> ParamSet {
        self.declared_set()
    }
    fn fork_fresh(&self) -> Self {
        let mut fork = self.clone();
        fork.cutoff.detach();
        fork
    }
}

declare_params!([] Delay, n { Cutoff => Seconds = &n.cutoff });

/// **A value the incoming param does not take is not seeded**: a cell holding a
/// NaN (a write never leaves one) stays at the incoming initial, never clamped.
#[test]
fn a_value_a_write_refuses_is_not_seeded() {
    let mut s = session();
    let outgoing = Tone::new(1_000.0, 0.7);
    let cutoff = outgoing.cutoff.clone();
    let tone = s.graph.add(Params(outgoing));
    cutoff.store(Hz::new(f64::NAN));

    let tone = s
        .graph
        .replace(tone, Params(Tone::new(1_000.0, 0.7)))
        .unwrap_or_else(|_| panic!("the replace is accepted"));

    assert_eq!(s.get(tone.cutoff()).unwrap(), Hz::new(1_000.0));
}

/// **An address in another unit is not seeded**: the cutoff of `Tone` in Hz
/// does not become the cutoff of `Delay` in seconds, and the key of the node
/// that was replaced names no param of the new type.
#[test]
fn an_address_in_another_unit_is_not_seeded() {
    let mut s = session();
    let tone = s.graph.add(Params(Tone::new(1_000.0, 0.7)));
    s.set(tone.cutoff().to(Hz::new(800.0))).unwrap();

    let delay = s
        .graph
        .replace(
            tone,
            Params(Delay {
                cutoff: Param::new(Seconds::new(0.25)),
            }),
        )
        .unwrap_or_else(|_| panic!("the replace is accepted"));

    assert_eq!(s.get(delay.cutoff()).unwrap(), Seconds::new(0.25));
    let refused = s.get(tone.cutoff()).unwrap_err();
    assert_eq!(refused.kind, ValueErrorKind::NoSuchTarget);
}

/// **An address the incoming node lacks is dropped**: a call on it is
/// `NoSuchTarget`, and the address the node still has keeps its value.
#[test]
fn an_address_the_incoming_node_lacks_is_no_such_target() {
    let mut s = session();
    let tone = s.graph.add(Params(Tone::new(1_000.0, 0.7)));
    s.set((tone.cutoff().to(Hz::new(800.0)), tone.q().to(Q::new(2.0))))
        .unwrap();

    let tone = s
        .graph
        .replace(tone, Params(Tone::new(1_000.0, 0.7).without_q()))
        .unwrap_or_else(|_| panic!("the replace is accepted"));

    assert_eq!(s.get(tone.cutoff()).unwrap(), Hz::new(800.0));
    let refused = s.set(tone.q().to(Q::new(1.0))).unwrap_err();
    assert_eq!(refused.kind, ValueErrorKind::NoSuchTarget);
    assert!(refused.target.expect("it names the key").is(tone.q()));
}

// ---------------------------------------------------------------------------
// The gain lane of a declared wire.
// ---------------------------------------------------------------------------

/// A constant 1.0 through the relay `"relay"` (its cutoff at `cutoff`) to the
/// main output, the first wire with the initial gain `gain`.
fn gained(gain: f64, cutoff: f64) -> Declarations<&'static str, Graph> {
    let mut d = Declarations::default();
    d.extend([NodeDecl::new("src", ForkByClone(Const::mono(1.0)))]);
    d.extend([NodeDecl::new(
        "relay",
        RelayConfig::new(ChannelLayout::MONO).cutoff(Hz::new(cutoff)),
    )]);
    d.extend([Mention::new("src")
        .connect(Mention::new("relay"))
        .unfaded()
        .initial_gain(Gain::new(gain))]);
    d.extend([Mention::new("relay").connect(MainOutput).unfaded()]);
    d
}

/// The last block's samples of a one-channel render, once a moved weight has
/// finished its one-block ramp.
fn settled(s: &mut Session) -> f32 {
    let _ = s.update();
    let mut block = vec![f32::NAN; 128];
    for _ in 0..2 {
        s.render(&mut InterleavedMut::new(&mut block, ChannelLayout::MONO).unwrap());
    }
    block[127]
}

/// The gain target of the wire from `"src"` to `"relay"`.
fn gain_target(s: &Session) -> crate::SlotTarget<crate::GainKind> {
    let src = s.key::<ForkByClone<Const>>(&"src").unwrap();
    let relay = s.key::<RelayConfig>(&"relay").unwrap();
    s.graph
        .gain_target(OutputPort::new(src, 0), InputPort::new(relay, 0))
        .unwrap()
}

/// **A changed initial gain is written, in the patch's one gesture with a param
/// change**, and reaches the render.
#[test]
fn a_changed_initial_gain_is_written_in_one_gesture_with_a_param() {
    let mut s = session();
    s.patch(gained(0.5, 1_000.0)).unwrap();
    assert_eq!(settled(&mut s), 0.5);
    let key = s.key::<RelayConfig>(&"relay").unwrap();
    let mut watcher = s.watch((key.cutoff(), gain_target(&s))).unwrap();

    s.patch(gained(0.25, 2_000.0)).unwrap();

    let (cutoff, gain) = watcher.changes().unwrap();
    let (cutoff, gain) = (cutoff.unwrap(), gain.unwrap());
    assert_eq!(gain.value, Gain::new(0.25));
    assert_eq!(gain.by, ChangedBy::App);
    assert_eq!(cutoff.gesture.unwrap().id, gain.gesture.unwrap().id);
    assert_eq!(settled(&mut s), 0.25);
}

/// **A gain that was set wins over an initial that did not change**.
#[test]
fn a_set_gain_wins_over_an_unchanged_initial() {
    let mut s = session();
    s.patch(gained(0.5, 1_000.0)).unwrap();
    let target = gain_target(&s);
    s.set(target.to(Gain::new(0.125))).unwrap();

    s.patch(gained(0.5, 1_000.0)).unwrap();

    assert_eq!(settled(&mut s), 0.125);
}

// ---------------------------------------------------------------------------
// Main output channels fed by hand.
// ---------------------------------------------------------------------------

/// A limiter's lookahead is the latency; the one the engine ships.
fn limiter() -> LimiterNode<f32> {
    LimiterNode::<f32>::from(
        LimiterConfig::new(ChannelTopology::MONO).controls(LimiterControls {
            threshold: Db::new(-1.0),
            ceiling: Db::new(-0.3),
            ..LimiterControls::DEFAULT
        }),
    )
}

fn stereo(rate: SampleRate) -> Session {
    Session::builder()
        .outputs_floor(ChannelLayout::STEREO)
        .sample_rate(rate)
        .block_dates(crate::BlockDates::Frames)
        .build()
        .expect("builds")
}

/// ch0 through a limiter, ch1 dry: ch1's source must pre-roll to match.
/// Returns the limiter's node latency.
fn skewed(s: &mut Session) -> (tutti_graph_node::NodeKey, Samples) {
    let a = s.graph.add(ForkByClone(Const::mono(1.0)));
    let eff = s.graph.add(limiter());
    let b = s.graph.add(ForkByClone(Const::mono(1.0)));
    s.graph
        .connect(OutputPort::new(a, 0), InputPort::new(eff, 0))
        .unwrap();
    s.graph
        .connect(OutputPort::new(eff, 0), MainOutput::channel(0))
        .unwrap();
    s.graph
        .connect(OutputPort::new(b, 0), MainOutput::channel(1))
        .unwrap();
    let lat = s.graph.node_latency(eff).unwrap();
    // Every test built on this graph compares against `lat`; if the limiter
    // ever reported no latency they would all agree on zero and pass while
    // testing nothing.
    assert!(lat.get() > 0, "LimiterNode must report its lookahead");
    (eff.erase(), lat)
}

/// **The published figures are exactly the `Plan::compensation` /
/// `total_latency` it sent the executor**, so a pre-roll a source outside the
/// graph reads cannot drift off the delay the graph applies. The channel that
/// carries the limiter pre-rolls by zero (the dry one by its lookahead), and the
/// total is the lookahead: the figure a DAW displays is exactly the one the
/// table does not contain. Nothing is spliced in to get there: both outputs
/// still read the nodes they were wired to.
#[test]
fn the_published_figures_are_the_plans_and_nothing_is_spliced_in() {
    let mut s = stereo(SampleRate::SR_44K1);
    let (eff, lat) = skewed(&mut s);
    let _ = s.update();
    assert!(!s.graph.has_uncommitted_edits(), "committed");

    assert_eq!(s.latency(), lat, "total latency is the limiter's lookahead");
    assert_eq!(
        s.compensation().to_vec().first().copied(),
        Some(Samples::new(0)),
        "the channel that defines the latency pre-rolls by zero"
    );
    assert_eq!(
        s.compensation().to_vec().get(1).copied(),
        Some(lat),
        "the dry channel pre-rolls by the lookahead"
    );
    assert_eq!(
        s.graph.held_delay(ChannelEdge::new(
            OutputPort::new(eff, 0),
            MainOutput::channel(0)
        )),
        Some(None),
        "the limiter still feeds channel 0 directly"
    );
}

/// **A re-prepare to a new rate republishes the figures once it resumes**, with
/// nothing else marking the graph edited: the limiter's lookahead is a time, so
/// its latency in samples moves with the rate, and the resumed plan compensates
/// by the new figure: the update whose collect resumes the plan publishes its
/// figures.
#[test]
fn a_re_prepare_republishes_the_figures_once_it_resumes() {
    let mut s = stereo(SampleRate::SR_44K1);
    let a = s.graph.add(ForkByClone(Const::mono(1.0)));
    let eff = s.graph.add(limiter());
    s.graph
        .connect(OutputPort::new(a, 0), InputPort::new(eff, 0))
        .unwrap();
    s.graph
        .connect(OutputPort::new(eff, 0), MainOutput::channel(0))
        .unwrap();
    s.graph
        .connect(OutputPort::new(a, 0), MainOutput::channel(1))
        .unwrap();
    let at_44k = s.graph.node_latency(eff).unwrap();
    let _ = s.update();
    assert_eq!(s.latency(), at_44k);
    let mut out = [0.0f32; 2];
    s.render(&mut InterleavedMut::one_frame(&mut out).unwrap());

    s.set_sample_rate(SampleRate::SR_48K).unwrap();
    for _ in 0..3 {
        s.render(&mut InterleavedMut::one_frame(&mut out).unwrap());
        let _ = s.update();
    }
    let at_48k = s.graph.node_latency(eff).unwrap();
    assert_ne!(at_48k, at_44k, "the lookahead moved in samples");
    assert_eq!(s.latency(), at_48k);
    assert_eq!(
        s.compensation().to_vec().get(1),
        Some(&at_48k),
        "the dry channel pre-rolls by the new figure"
    );
}

/// **The published latency shrinks when the latency-bearing node leaves.** Two
/// paths reach the outputs: one through a lookahead limiter, one dry. The dry
/// channel pre-rolls to match, which is the whole figure. Removing the limiter
/// takes the channel it fed to silence, and with nothing latency-bearing left
/// the published latency is nothing at all.
#[test]
fn the_published_latency_shrinks_when_the_latency_bearing_node_leaves() {
    let mut s = stereo(SampleRate::SR_48K);
    let dry = s.graph.add(ForkByClone(Const::mono(1.0)));
    let src = s.graph.add(ForkByClone(Const::mono(1.0)));
    let lim = s.graph.add(limiter());
    s.graph
        .connect(OutputPort::new(src, 0), InputPort::new(lim, 0))
        .unwrap()
        .unfaded();
    s.graph
        .connect(OutputPort::new(lim, 0), MainOutput::channel(0))
        .unwrap()
        .unfaded();
    s.graph
        .connect(OutputPort::new(dry, 0), MainOutput::channel(1))
        .unwrap()
        .unfaded();
    let _ = s.update();

    let before = s.latency();
    assert!(
        before > Samples::new(0),
        "the limiter reports latency, so the graph has a figure to display"
    );
    assert_eq!(
        s.compensation().to_vec().as_slice(),
        [Samples::new(0), before],
        "the dry channel pre-rolls by the limiter's lookahead"
    );

    s.remove(lim).unwrap();
    // The limiter's output fades out over 256 frames before the node goes,
    // and the figure with it.
    for _ in 0..6 {
        for _ in 0..64 {
            s.render(&mut InterleavedMut::one_frame(&mut [0.0; 2]).unwrap());
        }
        let _ = s.update();
    }
    let _ = s.update();
    assert!(s.latency() < before, "the figure shrank");
    assert_eq!(
        s.latency(),
        Samples::new(0),
        "and with nothing latency-bearing left, to nothing at all"
    );
    assert_eq!(
        s.compensation().to_vec().as_slice(),
        [Samples::new(0), Samples::new(0)]
    );
}

// ---------------------------------------------------------------------------
// Nodes no key names.
// ---------------------------------------------------------------------------

/// Writes six note-ons a block to a port that takes four.
#[derive(Clone, PartialEq)]
struct Loud;

impl Loud {
    const SHAPE: Shape = Shape::EMPTY
        .events(0, 1)
        .event_capacity(NonZeroU32::new(4).unwrap());
    const OUT: OutEvents = Self::SHAPE
        .event_output(0)
        .expect("one event output is declared");
}

impl Node for Loud {
    fn shape(&self) -> Shape {
        Self::SHAPE
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
        for note in 0..6u32 {
            let _ = io.event_out(Self::OUT).push(Event::midi(
                Offset::ZERO,
                Ump([0x4090_0000 | note << 8, 0x8000_0000, 0, 0]),
            ));
        }
        Status::Silent
    }
    fn reset(&mut self) {}
}

/// **Events lost at a declared node's port are named by its key; those at a
/// node no key names are counted once in `EventsDroppedElsewhere`.** Both nodes
/// refuse two of six note-ons in the one block they render: the declared one is
/// `EventsDropped { key: "loud", port: Some(0), count: 2 }`, the node the graph
/// was handed directly is never the subject of an event, and its two are the
/// whole of `EventsDroppedElsewhere`.
#[test]
fn a_loss_at_a_declared_port_names_the_key_and_one_at_a_keyless_node_is_counted_elsewhere() {
    let mut s = session();
    s.patch(NodeDecl::new("loud", ForkByClone(Loud)))
        .expect("patches");
    let _stray = s.graph.add(ForkByClone(Loud));
    let _ = s.update();
    let mut out = [0.0f32];
    s.render(&mut InterleavedMut::one_frame(&mut out).unwrap());
    let events = s.update();

    let named: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            SessionEvent::EventsDropped {
                key, port, count, ..
            } => Some((*key, *port, *count)),
            _ => None,
        })
        .collect();
    assert_eq!(named, [("loud", Some(0), 2)], "{events:?}");
    let elsewhere: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            SessionEvent::EventsDroppedElsewhere(count) => Some(*count),
            _ => None,
        })
        .collect();
    assert_eq!(elsewhere, [2], "{events:?}");
}

/// **A node no patch declared survives a patch**: the session's own click node
/// stays in the graph through a patch that declares other keys, or none, and a
/// later patch still names it.
#[test]
fn a_node_no_patch_declared_survives_a_patch() {
    let mut s = Session::builder().build().expect("builds");
    s.patch(NodeDecl::new("a", ForkByClone(Const::mono(0.0))))
        .unwrap();

    let patched = s
        .patch(Declarations::<&'static str, Graph>::default())
        .unwrap();

    assert_eq!(patched.removed, ["a"]);
    s.patch(Click.connect(MainOutput))
        .expect("the click is still the session's");
}

// ---------------------------------------------------------------------------
// A cell entry the update sweeps.
// ---------------------------------------------------------------------------

/// A kind no session addresses.
pub enum Unaddressed {}

impl tutti_graph_node::PublishedKind for Unaddressed {
    type Value = u8;
}

/// A source of silence that publishes a value of a kind the session does not
/// know.
pub struct Silent {
    level: Publisher<u8>,
    reader: Reader<u8>,
}

/// What makes a [`Silent`].
#[derive(Clone)]
pub struct SilentConfig;

impl NodeConfig for SilentConfig {
    type Node = Silent;

    fn build(&self, _: &HostValues) -> Silent {
        let level = Publisher::new(0);
        let reader = level.reader();
        Silent { level, reader }
    }

    fn same_structure(&self, _: &Self) -> bool {
        true
    }

    fn initials(&self) -> Initials {
        Initials::new()
    }
}

impl HasPublished<Unaddressed> for Silent {}

impl IntoNode for Silent {
    type Controls = ();

    fn into_parts(self) -> NodeParts<()> {
        let level = Arc::new(self.level.clone());
        NodeParts::new(Box::new(self), (), None, None).published::<Silent, Unaddressed>(level)
    }
}

impl Node for Silent {
    fn shape(&self) -> Shape {
        Shape::source_unassigned(ChannelLayout::MONO)
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
        let level = *self.reader.lend();
        io.output(0).fill(f32::from(level));
        Status::Modified
    }
    fn reset(&mut self) {}
}

/// **A node that publishes a kind the session does not know is added and
/// renders**: the session has nothing that can address the value, and leaves it
/// out.
#[test]
fn a_node_publishing_an_unknown_kind_is_added_and_renders() {
    let mut s = session();
    s.patch((
        NodeDecl::new("silent", SilentConfig),
        Mention::new("silent").connect(MainOutput).unfaded(),
    ))
    .unwrap();
    let _ = s.update();
    let mut out = [f32::NAN];
    s.render(&mut InterleavedMut::one_frame(&mut out).unwrap());
    assert_eq!(out[0], 0.0, "the value starts at its default");
}

/// **An entry of a kind the session does not address is swept all the same**:
/// the update frees the value a block held across a replacement. A reader of the
/// cell stands in for a block in progress across the publish.
#[test]
fn an_update_frees_the_value_of_an_unaddressed_entry_a_block_held() {
    let mut s = session();
    let node = SilentConfig.build(&HostValues::new());
    let publisher = node.level.clone();
    let mut block = publisher.reader();
    let silent = s.graph.add(node);
    s.graph
        .connect(silent.output(0), MainOutput::channel(0))
        .unwrap()
        .unfaded();
    let _ = s.update();
    {
        let _held = block.lend();
        publisher.publish(7);
        assert_eq!(publisher.retired_len(), 1, "the first value is held");
    }
    let _ = s.update();
    assert_eq!(publisher.retired_len(), 0, "the sweep freed it");
}

/// **A bus wire is the bus edge of its sink**: a source's output bus declared into
/// a side-chain compressor's key bus is what `bus_sources` of that bus lists, and a
/// wire into a bus the node lacks (a compressor that listens to its own signal has
/// one input bus) is refused by name.
#[test]
fn a_bus_wire_is_the_bus_edge_of_its_sink() {
    let mut s = session();
    let wired = |key: KeySource, bus: u8| {
        (
            NodeDecl::new(
                "comp",
                CompressorConfig::new(ChannelTopology::MONO).key(key),
            ),
            NodeDecl::new("kick", ForkByClone(Const::mono(0.5))),
            Mention::new("kick")
                .bus_output(0)
                .connect(Mention::new("comp").bus_input(bus)),
        )
    };
    let refused = s.patch(wired(KeySource::Own, 1)).unwrap_err();
    assert!(
        matches!(
            refused,
            crate::PatchError::Wire {
                cause: crate::ConnectError::Bus(tutti_graph::BusError::NoSuchBus { .. }),
                ..
            }
        ),
        "a bus the node lacks is no input: {refused:?}"
    );
    s.patch(wired(KeySource::Sidechain, 1)).expect("declares");
    let _ = s.update();
    let comp = s.key::<CompressorConfig>(&"comp").expect("declared");
    let kick = s.key::<ForkByClone<Const>>(&"kick").expect("declared");
    assert!(
        !s.graph
            .remove_bus_edge(kick.bus_output(0), comp.bus_input(0), true),
        "the main bus has no bus source"
    );
    assert!(
        s.graph
            .remove_bus_edge(kick.bus_output(0), comp.bus_input(1), true),
        "the sidechain bus is fed by the kick"
    );
}
