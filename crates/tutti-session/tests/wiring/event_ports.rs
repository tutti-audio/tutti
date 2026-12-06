//! Event ports on declared nodes: `Mention::event_output(i)` and
//! `Mention::event_input(i)` are the event ports (index 0 the main one), and
//! the wires a patch declares between them are what a node is handed at its
//! event input.
//!
//! The figures are the events a tap on a sink's event input reads: each source
//! writes its own tag once a block.

use tutti_buffers::{ChannelLayout, InterleavedMut};
use tutti_graph::{EventCapacity, EventTapOptions, TapAlign, TapEvent};
use tutti_graph_node::{
    Cx, Event, ForkByClone, Io, Node, Offset, OutEvents, Prepare, Shape, Status,
};
use tutti_session::{
    ConnectError, Declarations, Graph, Mention, NodeDecl, PatchError, Session, WireStart as _,
};
use tutti_ump::Ump;
use tutti_units::{Frame, SampleRate};

/// A node with no audio that writes `tag` on its event output 0 once a block.
#[derive(Clone, PartialEq)]
struct Emit(u32);

impl Emit {
    const SHAPE: Shape = Shape::EMPTY.events(0, 1);
    const OUT: OutEvents = Self::SHAPE
        .event_output(0)
        .expect("one event output is declared");
}

impl Node for Emit {
    fn shape(&self) -> Shape {
        Self::SHAPE
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
        let _ = io
            .event_out(Self::OUT)
            .push(Event::midi(Offset::ZERO, Ump([self.0, 0, 0, 0])));
        Status::Silent
    }
    fn reset(&mut self) {}
}

/// A node with no audio and `IN` event inputs.
#[derive(Clone, PartialEq)]
struct Sink<const IN: u16>;

impl<const IN: u16> Node for Sink<IN> {
    fn shape(&self) -> Shape {
        Shape::EMPTY.events(IN, 0)
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, _: Io<'_>) -> Status {
        Status::Silent
    }
    fn reset(&mut self) {}
}

/// A node with `IN` event inputs and `OUT` event outputs and nothing else.
#[derive(Clone, PartialEq)]
struct Events<const IN: u16, const OUT: u16>;

impl<const IN: u16, const OUT: u16> Node for Events<IN, OUT> {
    fn shape(&self) -> Shape {
        Shape::EMPTY.events(IN, OUT)
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, _: Io<'_>) -> Status {
        Status::Silent
    }
    fn reset(&mut self) {}
}

const A: u32 = 0xA;
const B: u32 = 0xB;

fn session() -> Session {
    Session::builder()
        .outputs_floor(ChannelLayout::MONO)
        .outputs(ChannelLayout::MONO)
        .sample_rate(SampleRate::SR_48K)
        .block_dates(tutti_session::BlockDates::Frames)
        .build()
        .expect("builds")
}

/// The emitters `a` and `b`, a sink of `IN` event inputs, and a wire from each
/// of `from` (`"a"` or `"b"`) into input `input` of the sink.
fn wired<const IN: u16>(from: &[&'static str], input: u16) -> Declarations<&'static str, Graph> {
    let mut d = Declarations::default();
    d.extend([
        NodeDecl::new("a", ForkByClone(Emit(A))),
        NodeDecl::new("b", ForkByClone(Emit(B))),
    ]);
    d.extend([NodeDecl::new("sink", ForkByClone(Sink::<IN>))]);
    d.extend(from.iter().map(|&source| {
        Mention::new(source)
            .event_output(0)
            .connect(Mention::new("sink").event_input(input))
    }));
    d
}

/// One update, then one frame rendered.
fn block(s: &mut Session) {
    let _ = s.update();
    s.render(&mut InterleavedMut::one_frame(&mut [0.0f32]).unwrap());
}

/// The tags the tap has read, in order.
fn read(tap: &mut tutti_graph::EventTapReader) -> Vec<u32> {
    let mut buf = [TapEvent {
        at: tutti_units::Moment::new(Frame::new(0), tutti_units::SampleRate::SR_48K),
        ump: Ump::default(),
    }; 8];
    let n = tap.pop_into(&mut buf);
    let mut tags: Vec<u32> = buf[..n].iter().map(|e| e.ump.0[0]).collect();
    tags.sort_unstable();
    tags
}

/// A block rendered, then the tags the tap read.
fn tags(s: &mut Session, tap: &mut tutti_graph::EventTapReader) -> Vec<u32> {
    block(s);
    read(tap)
}

fn tap_of(s: &mut Session, input: u16) -> tutti_graph::EventTapReader {
    s.open_event_tap(
        Mention::new("sink").event_input(input),
        EventTapOptions::new(EventCapacity::of(8)).align(TapAlign::Raw),
    )
    .expect("the port exists")
}

/// **An event input holds exactly the wires declared into it**: a wire declared
/// twice is one wire (its source's event is handed once), events merge (a second
/// source joins the first), and leaving a wire out, down to none, takes it out.
#[test]
fn an_event_input_holds_exactly_the_wires_declared_into_it() {
    let mut s = session();
    s.patch(wired::<1>(&["a"], 0)).unwrap();
    let mut tap = tap_of(&mut s, 0);
    assert_eq!(tags(&mut s, &mut tap), [A]);

    s.patch(wired::<1>(&["a", "a"], 0)).unwrap();
    assert_eq!(tags(&mut s, &mut tap), [A], "once");

    s.patch(wired::<1>(&["b", "a"], 0)).unwrap();
    assert_eq!(
        tags(&mut s, &mut tap),
        [A, B],
        "a second source joins the first"
    );

    s.patch(wired::<1>(&["b"], 0)).unwrap();
    assert_eq!(tags(&mut s, &mut tap), [B], "a wire left out is gone");

    s.patch(wired::<1>(&[], 0)).unwrap();
    assert_eq!(
        tags(&mut s, &mut tap),
        Vec::<u32>::new(),
        "an empty set takes it all"
    );
}

/// **Port 0 is the main event port, and an index names another**: a wire onto
/// input 1 hands nothing at input 0.
#[test]
fn event_port_zero_is_the_main_port_and_an_index_names_another() {
    let mut s = session();
    s.patch(wired::<2>(&["a"], 1)).unwrap();
    let mut main = tap_of(&mut s, 0);
    let mut other = tap_of(&mut s, 1);
    block(&mut s);
    assert_eq!(
        read(&mut main),
        Vec::<u32>::new(),
        "the main input is unfed"
    );
    assert_eq!(read(&mut other), [A]);
}

/// **A port the node does not have, a node that is not declared, and a node
/// feeding itself are refused with the port named, and nothing is declared.**
#[test]
fn a_missing_event_port_is_refused_and_declares_nothing() {
    let mut s = session();
    let _ = s.update();
    let nodes = || {
        (
            NodeDecl::new("src", ForkByClone(Events::<0, 1>)),
            NodeDecl::new("sink", ForkByClone(Events::<1, 0>)),
            NodeDecl::new("both", ForkByClone(Events::<1, 1>)),
        )
    };
    let cause = |refused: Result<_, PatchError<&'static str>>| match refused {
        Err(PatchError::Wire { cause, .. }) => cause,
        other => panic!("a wire refusal, got {other:?}"),
    };

    let wire = Mention::new("src")
        .event_output(0)
        .connect(Mention::new("sink").event_input(1));
    assert!(matches!(
        cause(s.patch((nodes(), wire))),
        ConnectError::NoSuchEventIn(p) if p.port() == 1
    ));
    let wire = Mention::new("src")
        .event_output(1)
        .connect(Mention::new("sink").event_input(0));
    assert!(matches!(
        cause(s.patch((nodes(), wire))),
        ConnectError::NoSuchEventOut(p) if p.port() == 1
    ));
    // A sink with no event output has no output 0 either.
    let wire = Mention::new("sink")
        .event_output(0)
        .connect(Mention::new("src").event_input(0));
    assert!(matches!(
        cause(s.patch((nodes(), wire))),
        ConnectError::NoSuchEventOut(p) if p.port() == 0
    ));
    let wire = Mention::new("both")
        .event_output(0)
        .connect(Mention::new("both").event_input(0));
    assert!(matches!(
        cause(s.patch((nodes(), wire))),
        ConnectError::Itself(_)
    ));
    let wire = Mention::new("src")
        .event_output(0)
        .connect(Mention::new("gone").event_input(0));
    assert_eq!(
        s.patch((nodes(), wire)).unwrap_err(),
        PatchError::Undeclared("gone")
    );

    assert!(s.key::<ForkByClone<Events<0, 1>>>(&"src").is_err());
    let events = s.update();
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, tutti_session::SessionEvent::Committed)),
        "a refusal declares nothing: {events:?}"
    );
}
