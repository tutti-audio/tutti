//! Route rules through the session: what a rule wires from the hardware
//! input's ports, a union of rules, and a disabled rule.
//!
//! The rest of it is in `midi.rs`
//! (`route_rules_wire_the_hardware_input`: one channel's ports and the
//! channelless one, an any-channel rule, the fallback, unrouting) and in
//! `tutti-midi-runtime`'s `compile_routes` tests; what neither had is the
//! union of two rules on one target and a rule that is disabled, which are
//! here.

use std::collections::BTreeSet;

use crate::common::{Keyed, every_input_port, input_ports, with_input};
use crate::declared::node_key;
use tutti_graph::{Cx, ForkByClone, Io, Node, Prepare, Shape, Status};
use tutti_graph::{EventOutputPort, NodeKey};
use tutti_midi_runtime::MidiInputPorts;
use tutti_session::{Declarations, Feeder, MidiError, MidiRouteRule, NodeDecl, Offline, Session};
use tutti_ump::MidiChannel;

/// A stand-in synth: one MIDI event input.
#[derive(Clone, PartialEq)]
struct Sink;

impl Node for Sink {
    fn shape(&self) -> Shape {
        Shape::EMPTY.events(1, 0)
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, _: Io<'_>) -> Status {
        Status::Modified
    }
    fn reset(&mut self) {}
}

/// Declares a `Sink` under each name of `sinks`
/// under each name of `sinks` and a `Mute` under each of `mutes`: their node
/// names, sinks first.
fn declare<const S: usize, const M: usize>(
    s: &mut Session,
    sinks: [&'static str; S],
    mutes: [&'static str; M],
) -> ([&'static str; S], [&'static str; M]) {
    let mut d = Declarations::default();
    d.extend(sinks.map(|name| NodeDecl::new(name, ForkByClone(Sink))));
    d.extend(mutes.map(|name| NodeDecl::new(name, ForkByClone(Mute))));
    s.patch(d).expect("patches");
    (sinks, mutes)
}

fn session() -> (Keyed, NodeKey) {
    with_input(None)
}

/// The input ports that feed `node` by the routes.
fn ports(s: &Session, input: NodeKey, name: &'static str) -> BTreeSet<EventOutputPort> {
    s.graph_ref()
        .feed(node_key::<Offline, Sink>(s, name), Feeder::Routes)
        .unwrap()
        .iter()
        .map(|e| {
            assert_eq!(e.node(), input);
            *e
        })
        .collect()
}

/// **Two channel rules on one target take the union of their ports and the
/// channelless one, beside an any-channel rule on another target taking all
/// seventeen.**
#[test]
fn two_rules_on_one_target_take_the_union() {
    let (mut s, input) = session();
    let ([lead, pad], []) = declare(&mut s, ["lead", "pad"], []);
    s.midi()
        .route(MidiRouteRule::new().channel(MidiChannel::of(2)).to(lead))
        .unwrap();
    s.midi()
        .route(MidiRouteRule::new().channel(MidiChannel::of(5)).to(lead))
        .unwrap();
    s.midi().route(MidiRouteRule::new().to(pad)).unwrap();
    assert_eq!(
        ports(&s, input, lead),
        input_ports(MidiInputPorts::FIRST_GROUP, input, 0, &[2, 5])
    );
    assert_eq!(
        ports(&s, input, pad),
        every_input_port(MidiInputPorts::FIRST_GROUP, input)
    );
}

/// **A disabled rule routes nothing, and arming it wires its target again**,
/// through the host's `set_routes`.
#[test]
fn a_disabled_rule_routes_nothing_until_it_is_armed() {
    let (mut s, input) = session();
    let ([lead], []) = declare(&mut s, ["lead"], []);
    let lead_node = node_key::<Offline, Sink>(&s, lead);
    let resolve = move |_: &'static str| Some(lead_node);
    let armed = MidiRouteRule::new().channel(MidiChannel::FIRST).to(lead);
    s.midi().set_routes(input, [&armed], None, resolve).unwrap();
    assert!(!ports(&s, input, lead).is_empty(), "armed");

    let off = MidiRouteRule::new()
        .channel(MidiChannel::FIRST)
        .to(lead)
        .disabled();
    s.midi().set_routes(input, [&off], None, resolve).unwrap();
    assert!(ports(&s, input, lead).is_empty(), "disabled");

    s.midi().set_routes(input, [&armed], None, resolve).unwrap();
    assert!(!ports(&s, input, lead).is_empty(), "re-armed");
}

/// A node with no event input: it takes no MIDI.
#[derive(Clone, PartialEq)]
struct Mute;

impl Node for Mute {
    fn shape(&self) -> Shape {
        Shape::EMPTY
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, _: Io<'_>) -> Status {
        Status::Modified
    }
    fn reset(&mut self) {}
}

/// **A rule naming a target that takes no MIDI is refused at the call**, with
/// the target named, and nothing is declared.
#[test]
fn a_rule_to_a_target_without_an_event_input_is_refused() {
    let (mut s, input) = session();
    let ([lead], [mute]) = declare(&mut s, ["lead"], ["mute"]);
    let refused = s.midi().route(MidiRouteRule::new().to(lead).to(mute));
    assert!(
        matches!(refused, Err(MidiError::NoEventInput(n)) if n == mute),
        "{refused:?}"
    );
    assert!(
        ports(&s, input, lead).is_empty(),
        "the refused rule wired none of its targets"
    );
}

/// **A fallback that takes no MIDI is refused at the call**, and the fallback
/// in force is kept.
#[test]
fn a_fallback_without_an_event_input_is_refused() {
    let (mut s, input) = session();
    let ([lead], [mute]) = declare(&mut s, ["lead"], ["mute"]);
    s.midi().set_route_fallback(Some(&lead)).unwrap();
    let refused = s.midi().set_route_fallback(Some(&mute));
    assert!(
        matches!(refused, Err(MidiError::NoEventInput(n)) if n == mute),
        "{refused:?}"
    );
    assert!(!ports(&s, input, lead).is_empty(), "kept");
}

/// **`set_routes` from a node with no event outputs is refused as not an input.**
#[test]
fn set_routes_from_a_node_that_is_not_an_input_is_refused() {
    let (mut s, _input) = session();
    let ([lead], [mute]) = declare(&mut s, ["lead"], ["mute"]);
    let rule = MidiRouteRule::new().to(lead);
    let mute_node = node_key::<Offline, Mute>(&s, mute);
    let refused = s
        .midi()
        .set_routes(mute_node, [&rule], None, |_: &'static str| None);
    assert!(
        matches!(refused, Err(MidiError::NotAnInput(n)) if n == mute_node),
        "{refused:?}"
    );
}
