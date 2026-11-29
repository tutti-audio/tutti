//! Events that name a node name it by the key a patch declared it under; a
//! node no key names is never the subject of one.

use std::num::NonZeroU32;

use tutti_buffers::{ChannelLayout, InterleavedMut};
use tutti_graph::{
    Cx, Event, ForkByClone, Io, MAX_PORTS, Node, Offset, OutEvents, Prepare, Shape, Status,
};
use tutti_nodes::testing::Const;
use tutti_session::{NodeDecl, PatchError, ReplaceRefused, Session, SessionEvent};
use tutti_ump::Ump;
use tutti_units::SampleRate;

fn session() -> Session {
    Session::builder()
        .outputs_floor(ChannelLayout::MONO)
        .outputs(ChannelLayout::MONO)
        .sample_rate(SampleRate::SR_48K)
        .block_dates(tutti_session::BlockDates::Frames)
        .build()
        .expect("builds")
}

/// Updates and renders one block, `n` times: what the updates reported.
fn run(s: &mut Session, n: usize) -> Vec<SessionEvent> {
    let mut out = [0.0f32];
    let mut events = Vec::new();
    for _ in 0..n {
        events.extend(s.update());
        s.render(&mut InterleavedMut::one_frame(&mut out).unwrap());
    }
    events
}

/// A session with `Const` declared under "c" and its plan sent, then put
/// through a rate change: its next commits wait for the graph to re-prepare, so
/// a swap asked now is parked.
fn re_preparing() -> Session {
    let mut s = session();
    s.patch(NodeDecl::new("c", ForkByClone(Const::mono(1.0))))
        .expect("patches");
    let _ = run(&mut s, 2);
    s.set_sample_rate(SampleRate::SR_44K1).unwrap();
    s
}

/// A node whose shape follows `events`.
#[derive(Clone, PartialEq)]
struct Wide {
    events: u16,
}

impl Node for Wide {
    fn shape(&self) -> Shape {
        Shape::source_unassigned(ChannelLayout::MONO).events(0, self.events)
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
        io.output(0).fill(0.0);
        Status::Modified
    }
    fn reset(&mut self) {}
}

/// **A parked swap of a declared node lands under its key**: the update that
/// finds the graph resumed reports `Replaced` once, with the key the patch
/// declared, and no other swap event.
#[test]
fn a_parked_swap_is_reported_under_the_declared_key() {
    let mut s = re_preparing();
    let patched = s
        .patch(NodeDecl::new("c", ForkByClone(Const::mono(2.0))))
        .expect("patches");
    assert_eq!(patched.rebuilt, ["c"]);

    let events = run(&mut s, 8);
    let landed: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            SessionEvent::Replaced { key } => Some(*key),
            _ => None,
        })
        .collect();
    assert_eq!(landed, ["c"], "{events:?}");
    assert!(
        !events.iter().any(|e| matches!(
            e,
            SessionEvent::ReplaceFailed { .. } | SessionEvent::ReplaceDropped { .. }
        )),
        "{events:?}"
    );
}

/// "w" declared as a `Wide` of no event ports, then put through a rate change
/// and redeclared with one: the swap parks, and the shapes it is checked
/// against when it lands differ. The session, and what the updates after the
/// swap reported.
fn swap_refused_on_landing() -> (Session, Vec<SessionEvent>) {
    let mut s = session();
    s.patch(NodeDecl::new("w", ForkByClone(Wide { events: 0 })))
        .expect("patches");
    let _ = run(&mut s, 2);
    s.set_sample_rate(SampleRate::SR_44K1).unwrap();
    s.patch(NodeDecl::new("w", ForkByClone(Wide { events: 1 })))
        .expect("accepted: the shapes are checked when it lands");
    let events = run(&mut s, 8);
    (s, events)
}

/// **A parked swap over another shape fails under its key when it lands**: the
/// shapes are checked when the swap lands, and `ReplaceFailed` names the declared
/// key with `ShapeChanged`.
#[test]
fn a_parked_swap_that_fails_is_reported_under_the_declared_key() {
    let (_, events) = swap_refused_on_landing();
    let failed: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            SessionEvent::ReplaceFailed { key, refused } => Some((*key, refused)),
            _ => None,
        })
        .collect();
    assert!(
        matches!(
            failed.as_slice(),
            [("w", ReplaceRefused::ShapeChanged { .. })]
        ),
        "{events:?}"
    );
}

/// **A swap refused when it lands leaves the key's declaration unmet, so the
/// same patch tries the swap again.** The session reads the declaration the
/// node runs, not the one the refused swap asked for: the second patch is not
/// "unchanged" and reports the refusal at the call (`unconverged`, under the
/// key). Reading the new declaration instead would leave the node on its old
/// shape and the app told nothing.
#[test]
fn a_swap_refused_on_landing_is_tried_again_by_the_same_patch() {
    let (mut s, events) = swap_refused_on_landing();
    assert!(
        events
            .iter()
            .any(|e| matches!(e, SessionEvent::ReplaceFailed { key: "w", .. })),
        "{events:?}"
    );

    let again = s
        .patch(NodeDecl::new("w", ForkByClone(Wide { events: 1 })))
        .expect("patches");
    assert!(
        matches!(
            again.unconverged.as_slice(),
            [("w", ReplaceRefused::ShapeChanged { .. })]
        ),
        "the declaration is still unmet: {again:?}"
    );
}

/// **A removal drops a parked swap and names the key the node was declared
/// under**: the patch that omits the key removes the node, and the next update
/// reports `ReplaceDropped` for it once, never `Replaced` or `ReplaceFailed`.
#[test]
fn a_removal_reports_the_parked_swap_it_drops_under_the_declared_key() {
    let mut s = re_preparing();
    s.patch(NodeDecl::new("c", ForkByClone(Const::mono(2.0))))
        .expect("patches");
    let patched = s
        .patch(NodeDecl::new("other", ForkByClone(Const::mono(0.0))))
        .expect("patches");
    assert_eq!(patched.removed, ["c"]);

    let events = run(&mut s, 8);
    let dropped: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            SessionEvent::ReplaceDropped { key } => Some(*key),
            _ => None,
        })
        .collect();
    assert_eq!(dropped, ["c"], "{events:?}");
    assert!(
        !events.iter().any(|e| matches!(
            e,
            SessionEvent::Replaced { .. } | SessionEvent::ReplaceFailed { .. }
        )),
        "{events:?}"
    );
    assert!(
        run(&mut s, 4)
            .iter()
            .all(|e| !matches!(e, SessionEvent::ReplaceDropped { .. })),
        "reported once: the removed node's name does not outlive its update"
    );
}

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
    let _stray = s.graph().add(ForkByClone(Loud));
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

/// **A node with more ports than the graph compiles is refused at the call,
/// by its key**, not accepted and then refused by every commit: the widest
/// side is one past `MAX_PORTS` and the session is left as it was.
#[test]
fn a_node_with_too_many_ports_is_refused_by_its_key() {
    let mut s = session();
    let wide = MAX_PORTS as u16 + 1;
    assert_eq!(
        s.patch(NodeDecl::new("w", ForkByClone(Wide { events: wide })))
            .unwrap_err(),
        PatchError::TooManyPorts {
            key: "w",
            count: usize::from(wide),
        }
    );
    assert!(
        s.key::<ForkByClone<Wide>>(&"w").is_err(),
        "nothing was declared"
    );
    let events = run(&mut s, 4);
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, SessionEvent::CommitRefused(_))),
        "{events:?}"
    );
    s.patch(NodeDecl::new("w", ForkByClone(Wide { events: wide - 1 })))
        .expect("the limit itself is taken");
}
