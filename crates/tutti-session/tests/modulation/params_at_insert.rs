//! A node's params are addressed as the patch declares the node, so a modulation
//! lane's knob is the node's own cell.
//!
//! The reconciler's insertion paths are a declared node's add and its swap; these
//! pin them: a lane finds a native param's knob through the node's `ParamSet`,
//! which the insertion keeps by key. They stand at the insertion paths rather than
//! at a fixture that addresses by hand, because a path that forgot to would leave
//! every hand-built suite green. The nodes are the suite's own `Level` (a host's
//! `ParamNode`) and an engine node, `DistortionNode`.

use crate::common;
use crate::common::declared::{BLOCK, LevelConfig, Parts, settle};
use crate::offline::offline_48k;
use tutti_session::{Modulatable, Target};

use tutti_buffers::ChannelLayout;
use tutti_modulation::Macro;
use tutti_nodes::{DistortionConfig, ShapeKind, Waveshape};
use tutti_session::{
    MainOutput, Mention, ModulatorDecl, NodeDecl, RangeDecl, Session, WireStart, Wires,
};
use tutti_units::LineRange;
use tutti_units::{Bipolar, Drive, Hz};

const BASE: f64 = 5.0;

/// A level node of the structure `tag` (a change of it is a crossfaded swap) with its
/// cutoff at `knob`, `0..=10`, a macro of 1 at depth 0.1 routed into it (offset 1), on the main output.
fn level(knob: f64, tag: u64) -> Parts {
    let node = NodeDecl::new("node", LevelConfig::new().cutoff(Hz::new(knob)).tag(tag));
    let offset = ModulatorDecl::macro_("offset", Macro(1.0));
    let mut d = Parts::default();
    d.extend([RangeDecl::new(
        node.ends().cutoff(),
        LineRange::new(Hz::new(0.0), Hz::new(10.0)).unwrap(),
    )]);
    d.extend([offset.modulate(node.ends().cutoff(), Bipolar::of(0.1))]);
    d.extend([offset]);
    d.extend([Mention::new("node").connect(MainOutput).unfaded()]);
    d.extend([node]);
    d
}

/// The effective cutoff of the level and its knob, after a few blocks.
fn level_reads(s: &mut Session) -> (f64, f64) {
    let _ = common::render(s, 8, BLOCK);
    let key = s.key::<LevelConfig>(&"node").unwrap();
    (
        s.get(key.cutoff().effective()).unwrap().get(),
        s.get(key.cutoff()).unwrap().get(),
    )
}

/// **A declared host's param node is addressed**: the lane rides on the knob the
/// node was built with, and a knob written through the session is the lane's.
#[test]
fn a_declared_param_node_is_addressed() {
    let mut s = offline_48k();
    s.patch(level(BASE, 0)).unwrap();
    settle(&mut s);
    assert_eq!(level_reads(&mut s), (BASE + 1.0, BASE), "the built knob");
    let key = s.key::<LevelConfig>(&"node").unwrap();
    s.set(key.cutoff().to(Hz::new(7.5))).unwrap();
    assert_eq!(
        level_reads(&mut s),
        (8.5, 7.5),
        "the knob is the node's cell"
    );
}

/// **A declared engine node is addressed**: a distortion's drive is the lane's
/// knob, built at `BASE` and written through the session.
#[test]
fn a_declared_engine_node_is_addressed() {
    let mut s = offline_48k();
    let node = NodeDecl::new(
        "node",
        DistortionConfig::new(ChannelLayout::STEREO, Waveshape::new(ShapeKind::Tanh))
            .drive(Drive::new(BASE)),
    );
    let offset = ModulatorDecl::macro_("offset", Macro(1.0));
    let mut d = Parts::default();
    d.extend([RangeDecl::new(
        node.ends().drive(),
        LineRange::new(Drive::new(0.0), Drive::new(10.0)).unwrap(),
    )]);
    d.extend([offset.modulate(node.ends().drive(), Bipolar::of(0.1))]);
    d.extend([offset]);
    d.extend([Mention::new("node").connect(MainOutput).unfaded()]);
    d.extend([node]);
    s.patch(d).unwrap();
    settle(&mut s);
    let key = s.key::<DistortionConfig>(&"node").unwrap();
    let reads = |s: &mut Session| {
        let _ = common::render(s, 8, BLOCK);
        (
            s.get(key.drive().effective()).unwrap().get(),
            s.get(key.drive()).unwrap().get(),
        )
    };
    assert_eq!(reads(&mut s), (BASE + 1.0, BASE), "the built knob");
    s.set(key.drive().to(Drive::new(7.5))).unwrap();
    assert_eq!(reads(&mut s), (8.5, 7.5), "the knob is the node's cell");
}

/// After a crossfade the lane's knob is the **incoming** node's cell: the lane
/// rides on the knob the incoming node was built with (3), not the outgoing
/// node's (5), and a write moves it.
#[test]
fn a_crossfade_hands_the_lane_the_incoming_nodes_cell() {
    let mut s = offline_48k();
    s.patch(level(BASE, 0)).unwrap();
    settle(&mut s);
    assert_eq!(
        level_reads(&mut s),
        (BASE + 1.0, BASE),
        "precondition: the lane"
    );

    let patched = s.patch(level(3.0, 1)).unwrap();
    assert_eq!(patched.rebuilt.len(), 1, "the node is swapped");
    settle(&mut s);
    assert_eq!(level_reads(&mut s), (4.0, 3.0), "not the outgoing cell");
    let key = s.key::<LevelConfig>(&"node").unwrap();
    s.set(key.cutoff().to(Hz::new(7.5))).unwrap();
    assert_eq!(level_reads(&mut s), (8.5, 7.5), "the incoming node's cell");
}
