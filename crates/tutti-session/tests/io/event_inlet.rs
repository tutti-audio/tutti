//! `EventInletDecl`: MIDI a thread of
//! your own pushes into the session's graph, each event on its frame.
//!
//! The graph's suite (`tutti-graph/tests/event_inlet.rs`) holds the node:
//! offsets across block sizes, late, the counts, the rate, the silent fork.
//! This is the session's half: what is pushed is heard where the node is wired,
//! several inlets are independent, a second lease re-opens the ring, and, unlike
//! the audio inlet, there is no rate to refuse and an export fork is accepted.

#[cfg(feature = "export")]
use crate::bounced::{bounced, first_frames};
use crate::committed::committed;
use tutti_buffers::ChannelLayout;
use tutti_buffers::InterleavedMut;
#[cfg(feature = "export")]
use tutti_fixtures::WavePlanes;
use tutti_fixtures::midi;
use tutti_fixtures::midi::key_of;
use tutti_graph::{EventCapacity, EventTapOptions, EventTapReader, TapAlign, TapEvent};
use tutti_graph_node::{Cx, ForkByClone, Io, Node, Prepare, Shape, Status};
use tutti_rt::PushError;
use tutti_session::{
    EventInletDecl, InletLeaseError, KeyError, MainOutput, Mention, NodeDecl, Session, Stamp,
    WireStart, Wires,
};
use tutti_ump::{MidiChannel, U7, Ump};
use tutti_units::Losses;
use tutti_units::{Frame, SampleRate};

fn session() -> Session {
    Session::builder()
        .outputs_floor(ChannelLayout::MONO)
        .outputs(ChannelLayout::MONO)
        .sample_rate(SampleRate::SR_48K)
        .block_dates(tutti_session::BlockDates::Frames)
        .build()
        .expect("builds")
}

/// A MIDI 1.0 note-on, channel 0, velocity 100.
fn note(n: u8) -> Ump {
    midi::m1_note_on(MidiChannel::FIRST, n, U7::of(100))
}

fn frames(n: usize, s: &mut Session) {
    let mut out = [0.0f32];
    for _ in 0..n {
        s.render(&mut InterleavedMut::one_frame(&mut out).unwrap());
    }
}

fn drain(tap: &mut EventTapReader) -> Vec<(u64, u8)> {
    let mut buf = [TapEvent {
        at: tutti_units::Moment::new(Frame::new(0), tutti_units::SampleRate::SR_48K),
        ump: Ump::default(),
    }; 64];
    let n = tap.pop_into(&mut buf);
    buf[..n]
        .iter()
        .map(|e| (e.at.frame().get(), key_of(&e.ump).expect("a note").1.get()))
        .collect()
}

/// Events pushed to a prebuilt inlet come out of its port on their frames, and
/// two inlets are independent; a producer needs no rate.
#[test]
fn pushed_events_come_out_at_their_frames() {
    let mut s = session();
    let _ = s.update();
    s.patch((
        EventInletDecl::new("in", EventCapacity::of(64)),
        EventInletDecl::new("other", EventCapacity::of(64)),
    ))
    .expect("patches");
    let mut writer = s.event_inlet_writer(&"in").expect("declared as an inlet");
    let mut prebuilt = s
        .event_inlet_writer(&"other")
        .expect("declared as an inlet");
    let mut tap = s
        .open_event_tap(
            Mention::new("in").event_output(0),
            EventTapOptions::new(EventCapacity::of(64)).align(TapAlign::Raw),
        )
        .expect("the port exists");
    let mut tap2 = s
        .open_event_tap(
            Mention::new("other").event_output(0),
            EventTapOptions::new(EventCapacity::of(64)).align(TapAlign::Raw),
        )
        .expect("the port exists");
    let _ = s.update();

    writer.push(Frame::new(10), note(1)).unwrap();
    writer.push(Frame::new(300), note(2)).unwrap();
    writer.push(Stamp::NextBlock, note(3)).unwrap();
    prebuilt.push(Frame::new(10), note(9)).unwrap();
    frames(400, &mut s);
    let first = drain(&mut tap);
    assert_eq!(first.len(), 3);
    assert!(first.contains(&(10, 1)) && first.contains(&(300, 2)));
    assert_eq!(drain(&mut tap2), [(10, 9)], "the other inlet's own events");
    assert_eq!(writer.counts().losses(), Losses::NONE);
}

/// What an event inlet under `"in"` feeds: `Hear`, declared as a plain node and
/// wired to the main output.
fn declare(s: &mut Session, capacity: u32) {
    s.patch((
        EventInletDecl::new("in", EventCapacity::of(capacity)),
        NodeDecl::new("hear", ForkByClone(Hear)),
        Mention::new("in")
            .event_output(0)
            .connect(Mention::new("hear").event_input(0)),
        Mention::new("hear").connect(MainOutput).unfaded(),
    ))
    .expect("patches");
}

/// **A second lease opens a new ring and disconnects the first writer**: a
/// push through it answers `Disconnected` once the old node has left the graph,
/// and the new writer's events are the ones heard.
#[test]
fn a_second_lease_disconnects_the_first_writer() {
    let mut s = session();
    declare(&mut s, 8);
    let mut first = s.event_inlet_writer(&"in").expect("declared as an inlet");
    let _ = s.update();
    first.push(Stamp::NextBlock, note(1)).unwrap();

    let mut second = s
        .event_inlet_writer(&"in")
        .expect("a second lease re-opens");
    let mut out = [0.0f32];
    let mut gone = false;
    // The swap is a crossfade over the declick, and the old node is freed after
    // the update that follows it: a bounded number of blocks past the fade.
    for _ in 0..4 {
        let _ = s.update();
        frames(
            2 * tutti_graph_node::declick_frames(SampleRate::SR_48K).get() as usize,
            &mut s,
        );
        gone = first.push(Stamp::NextBlock, note(1)) == Err(PushError::Disconnected);
        if gone {
            break;
        }
    }
    assert!(gone, "the first writer still reaches a node of the graph");
    second.push(Stamp::NextBlock, note(2)).unwrap();
    s.render(&mut InterleavedMut::one_frame(&mut out).unwrap());
    assert_eq!(out[0], 1.0, "the new ring's event is heard");
}

/// A key that is no event inlet is refused by name.
#[test]
fn a_lease_of_another_kind_of_key_is_refused() {
    let mut s = session();
    declare(&mut s, 8);
    assert_eq!(
        s.event_inlet_writer(&"hear").map(drop),
        Err(InletLeaseError::Key(KeyError::OtherKind("hear")))
    );
    assert_eq!(
        s.inlet_writer(&"in").map(drop),
        Err(InletLeaseError::Key(KeyError::OtherKind("in"))),
        "an event inlet has no audio writer"
    );
}

/// A node that hears one event port and makes a sound of it, so an inlet wired
/// into it sits on the path to the output and a fork must carry it.
#[derive(Clone, PartialEq)]
struct Hear;

impl Hear {
    const SHAPE: Shape = Shape::source_unassigned(ChannelLayout::MONO).events(1, 0);
    const IN: tutti_graph_node::InEvents = Self::SHAPE
        .event_input(0)
        .expect("one event input is declared");
}

impl Node for Hear {
    fn shape(&self) -> Shape {
        Self::SHAPE
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
        let n = io.events(Self::IN).len() as f32;
        io.output(0).fill(n);
        Status::Modified
    }
    fn reset(&mut self) {}
}

/// An export fork of a graph whose output is fed by an event inlet is
/// accepted, where the audio inlet's is refused naming its key, and the fork
/// is silent: it hears none of what the live graph is pushed.
#[cfg(feature = "export")]
#[test]
fn an_export_fork_is_accepted_and_silent() {
    let mut s = session();
    declare(&mut s, 8);
    let mut writer = s.event_inlet_writer(&"in").expect("declared as an inlet");
    let _ = s.update();
    writer.push(Stamp::NextBlock, note(1)).unwrap();
    let forked = bounced(&mut s, first_frames(64))
        .expect("an inlet forks")
        .into_main_output()
        .to_planes();
    assert_eq!(forked, [[0.0; 64]], "the fork hears nothing");
    let mut out = [0.0f32];
    let mut live = 0.0f32;
    for _ in 0..64 {
        s.render(&mut InterleavedMut::one_frame(&mut out).unwrap());
        live += out[0];
    }
    assert!(live > 0.0, "the live graph hears the push");
}

/// **An event edge is never faded**: a note-off is a message, not a level.
/// An audio edge that is cut stays in the plan as a
/// fading edge and is dropped by a commit of its own when the fade has ended;
/// an event edge that is cut leaves the plan with the one commit that cuts it,
/// so nothing is pending after it, and what is pushed afterwards is heard by
/// nothing.
#[test]
fn an_event_edge_is_cut_with_one_commit_and_not_faded() {
    let mut s = session();
    declare(&mut s, 8);
    let mut writer = s.event_inlet_writer(&"in").expect("declared as an inlet");
    let _ = s.update();

    writer.push(Stamp::NextBlock, note(1)).unwrap();
    let mut out = [0.0f32];
    s.render(&mut InterleavedMut::one_frame(&mut out).unwrap());
    assert_eq!(out[0], 1.0, "wired: the push is heard");

    let patched = s
        .patch((
            EventInletDecl::new("in", EventCapacity::of(8)),
            NodeDecl::new("hear", ForkByClone(Hear)),
            Mention::new("hear").connect(MainOutput).unfaded(),
        ))
        .expect("patches without the event wire");
    assert!(patched.rebuilt.is_empty(), "the nodes are kept");
    let _ = s.update();
    // Past the span an audio edge would fade over.
    for _ in 0..(2 * tutti_graph_node::declick_frames(SampleRate::SR_48K).get()) {
        s.render(&mut InterleavedMut::one_frame(&mut out).unwrap());
    }
    assert_eq!(
        committed(&s.update()),
        0,
        "no commit collects a fade that ended"
    );

    writer.push(Stamp::NextBlock, note(2)).unwrap();
    let mut heard = 0.0;
    for _ in 0..64 {
        s.render(&mut InterleavedMut::one_frame(&mut out).unwrap());
        heard += out[0];
    }
    assert_eq!(heard, 0.0, "cut: the push reaches nothing");
}
