//! A node re-inserted with a narrower shape: [`SessionEvent::Unwired`] lists the
//! declared wires that lost an edge after their patch (a plugin rebind, tested
//! with the plugin in `main_thread`), a patch's own losses are the patch's
//! (`Patched::dormant`, or a wire its check refuses).

use tutti_buffers::{ChannelLayout, InterleavedMut};
use tutti_graph_node::{Cx, ForkByClone, Io, Node, Prepare, Shape, Status};
use tutti_session::{
    Declarations, Graph, Mention, NodeDecl, PatchError, Session, SessionEvent, WireStart as _,
};
use tutti_units::SampleRate;

/// No audio, `IN` event inputs and `OUT` event outputs.
#[derive(Clone, PartialEq)]
struct Ports<const IN: u16, const OUT: u16>;

impl<const IN: u16, const OUT: u16> Node for Ports<IN, OUT> {
    fn shape(&self) -> Shape {
        Shape::source_unassigned(ChannelLayout::MONO).events(IN, OUT)
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
        io.output(0).fill(0.0);
        Status::Modified
    }
    fn reset(&mut self) {}
}

fn refused_commit(events: &[SessionEvent]) -> bool {
    events
        .iter()
        .any(|e| matches!(e, SessionEvent::CommitRefused(_)))
}

/// A source with `out` event outputs.
#[derive(Clone, PartialEq)]
struct Events {
    out: u16,
}

impl Node for Events {
    fn shape(&self) -> Shape {
        Shape::source_unassigned(ChannelLayout::MONO).events(0, self.out)
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
        io.output(0).fill(0.0);
        Status::Modified
    }
    fn reset(&mut self) {}
}

fn unwired_in(events: &[SessionEvent]) -> bool {
    events
        .iter()
        .any(|e| matches!(e, SessionEvent::Unwired { .. }))
}

/// A patch of `src` with `out` event outputs and a sink of two event inputs,
/// with the wire from the source's output 1 into the sink when `wired`.
fn patch(out: u16, wired: bool) -> Declarations<&'static str, Graph> {
    let mut d = Declarations::default();
    d.extend([NodeDecl::new("src", ForkByClone(Events { out })).unfaded()]);
    d.extend([NodeDecl::new("sink", ForkByClone(Ports::<2, 0>))]);
    if wired {
        d.extend([Mention::new("src")
            .event_output(1)
            .connect(Mention::new("sink").event_input(1))]);
    }
    d
}

/// **A patch that narrows a node reports the wire it cost to the patch, never as
/// `Unwired`.** `src` has two event outputs, one wired into the sink. Re-declared
/// with one and the wire left out, the patch disconnects the wire first and the
/// swap drops nothing; re-declared with one and the wire kept, the patch is
/// refused at the wire, with nothing changed.
#[test]
fn a_patch_that_narrows_a_node_reports_the_loss_to_the_patch() {
    let mut s = Session::builder().build().expect("builds");
    s.patch(patch(2, true)).expect("patches");
    let _ = s.update();

    let refused = s.patch(patch(1, true)).expect_err("the port is gone");
    assert!(matches!(refused, PatchError::Wire { .. }), "{refused:?}");

    let patched = s.patch(patch(1, false)).expect("patches");
    assert_eq!(patched.rebuilt, ["src"]);
    assert!(patched.dormant.is_empty());
    let events = s.update();
    assert!(!refused_commit(&events), "{events:?}");
    assert!(!unwired_in(&events), "{events:?}");
}

/// **A swap that parked behind a re-prepare and lands narrower reports nothing
/// as `Unwired` either**: the patch that asked for it took the wire out first.
#[test]
fn a_parked_swap_that_lands_narrower_has_no_declared_wire_to_report() {
    let mut s = Session::builder().build().expect("builds");
    s.patch(patch(2, true)).expect("patches");
    let _ = s.update();
    s.set_sample_rate(SampleRate::SR_44K1).unwrap();
    let patched = s.patch(patch(1, false)).expect("patches");
    assert_eq!(patched.rebuilt, ["src"]);

    let mut out = [0.0f32];
    let mut events = Vec::new();
    for _ in 0..8 {
        events.extend(s.update());
        s.render(&mut InterleavedMut::one_frame(&mut out).unwrap());
    }
    assert!(
        events
            .iter()
            .any(|e| matches!(e, SessionEvent::Replaced { key: "src" })),
        "the swap landed: {events:?}"
    );
    assert!(!refused_commit(&events), "{events:?}");
    assert!(!unwired_in(&events), "{events:?}");
}

/// **A parked swap to a narrower shape, with the wire kept, is refused at the
/// patch**: the wire's check runs against the shapes the patch declares, not the
/// node still running, so the wire to the lost port never reaches the swap.
#[test]
fn a_parked_swap_that_keeps_a_wire_to_a_lost_port_is_refused() {
    let mut s = Session::builder().build().expect("builds");
    s.patch(patch(2, true)).expect("patches");
    let _ = s.update();
    s.set_sample_rate(SampleRate::SR_44K1).unwrap();

    let refused = s.patch(patch(1, true)).expect_err("the port is gone");

    assert!(matches!(refused, PatchError::Wire { .. }), "{refused:?}");
}
