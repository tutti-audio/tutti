//! A commit that moves a node's audio wiring is reported once, by the update
//! that sends it: a port gaining its first source or consumer, or losing its
//! last. A commit that moves nothing reports nothing, and a node it leaves
//! alone is not listed.

use tutti_buffers::{ChannelLayout, ChannelTopology};
use tutti_graph_node::{
    Bus, BusRole, Buses, Cx, ForkByClone, Io, Node, Prepare, Shape, Status, Wired,
};
use tutti_nodes::testing::Const;
use tutti_session::{MainOutput, Mention, NodeDecl, Session, SessionEvent, WireStart, Wires};

/// A stereo main bus and a mono aux bus on each side: ports 0 and 1 are the
/// main bus, port 2 the aux.
#[derive(Clone, PartialEq)]
struct Bused;

impl Node for Bused {
    fn shape(&self) -> Shape {
        let side = |role| {
            let stereo = ChannelTopology::unassigned(ChannelLayout::STEREO).unwrap();
            let mono = ChannelTopology::unassigned(ChannelLayout::MONO).unwrap();
            Buses::NONE
                .with(Bus::main(stereo))
                .and_then(|b| b.with(Bus::new(mono, role)))
                .unwrap()
        };
        Shape::buses(side(BusRole::Sidechain), side(BusRole::Aux))
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, _: Io<'_>) -> Status {
        Status::Silent
    }
    fn reset(&mut self) {}
}

fn wired(inputs: u64, outputs: u64) -> Wired {
    Wired {
        inputs: (0..64).filter(|c| inputs >> c & 1 == 1).collect(),
        outputs: (0..64).filter(|c| outputs >> c & 1 == 1).collect(),
    }
}

/// The `Rewired` events, by key.
fn rewired(events: &[SessionEvent]) -> Vec<(&'static str, Wired, Wired)> {
    let mut out: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            SessionEvent::Rewired { key, was, now } => Some((*key, *was, *now)),
            _ => None,
        })
        .collect();
    out.sort_by_key(|r| r.0);
    out
}

/// **A connect and the removal of the last source each report once, and only
/// the nodes with a bus to activate that they moved.** `a -> x.aux`, `x.aux ->
/// output 0`, with `idle` (also bused) untouched and `a` (no aux bus) never
/// listed: the connecting update reports `x` gaining a source and a
/// consumer on its aux port; an update that changes nothing reports nothing;
/// cutting `a -> x` reports `x` losing its source; removing `x` reports
/// nothing, there is no node left to notify.
#[test]
fn a_connect_and_the_loss_of_the_last_source_are_each_reported_once() {
    let mut s = Session::builder()
        .outputs_floor(ChannelLayout::MONO)
        .outputs(ChannelLayout::MONO)
        .build()
        .expect("builds");
    let nodes = || {
        (
            NodeDecl::new("a", ForkByClone(Const::mono(0.5))),
            NodeDecl::new("x", ForkByClone(Bused)),
            NodeDecl::new("idle", ForkByClone(Bused)),
        )
    };
    s.patch(nodes()).expect("patches");
    assert_eq!(rewired(&s.update()), [], "unwired nodes: nothing moved");

    let source = || {
        Mention::new("a")
            .output(0)
            .connect(Mention::new("x").input(2))
            .unfaded()
    };
    s.patch((
        nodes(),
        source(),
        Mention::new("x")
            .bus_output(1)
            .connect(MainOutput)
            .unfaded(),
    ))
    .expect("patches");
    let events = s.update();
    assert_eq!(rewired(&events), [("x", wired(0, 0), wired(0b100, 0b100))]);
    assert_eq!(rewired(&s.update()), [], "reported once");

    s.patch((
        nodes(),
        Mention::new("x")
            .bus_output(1)
            .connect(MainOutput)
            .unfaded(),
    ))
    .expect("patches");
    assert_eq!(
        rewired(&s.update()),
        [("x", wired(0b100, 0b100), wired(0, 0b100))],
        "the last source going is reported"
    );

    s.patch((NodeDecl::new("a", ForkByClone(Const::mono(0.5))),))
        .expect("patches");
    assert_eq!(
        rewired(&s.update()),
        [],
        "a removed node has nothing to tell"
    );
}
