//! What the session's own declarations (`Session::mods_mut`) keep until they
//! are deleted: the tests whose subject only `Mods` declares (a plugin
//! parameter, a scale's polarity), and the rigs they and `program_targets` share.
//!
//! Every test here declares through [`Session::mods_mut`], runs the session's
//! updates, and asserts on what the graph renders: the nodes are
//! [`ProbeUnit`]s, which write the value their param port reads to their
//! output, so a render is the delivered value frame by frame.

use crate::committed::committed;
use crate::common;
use tutti_buffers::ChannelLayout;
use tutti_buffers::InterleavedMut;

use tutti_graph::{Cx, ForkByClone, Io, Node, NodeKey, Prepare, Shape, Status};
use tutti_modulation::Polarity;
use tutti_nodes::testing::Const;
use tutti_session::{
    ChannelEdge, InputPort, Key, MainOutput, MixRef, ModSourceId, ModTarget, OutputPort, ParamRef,
    PolarityTarget, Problem, RouteSpec, Scale, Session, SessionEvent, TargetName,
};
use tutti_units::{Bipolar, Gain, SampleRate, UnitParam};

use crate::common::declared::RATE;
use crate::offline::{offline, offline_48k};
use common::probe::{ProbeUnit, Pulse};

/// An offline session of `outputs` channels at 48 kHz, rendered between updates
/// in device-sized blocks.
pub(crate) fn rig(outputs: usize) -> Session {
    Session::builder()
        .outputs_floor(ChannelLayout::clamped(outputs))
        .outputs(ChannelLayout::clamped(outputs))
        .sample_rate(SampleRate::of(RATE))
        .block_dates(tutti_session::BlockDates::Frames)
        .build()
        .expect("builds")
}

/// Output channel `c` from `nodes[c]`'s port 0.
pub(crate) fn main_output(s: &mut Session, nodes: &[NodeKey]) {
    for (c, &n) in nodes.iter().enumerate() {
        s.graph()
            .set_sources(MainOutput::channel(c), [OutputPort::new(n, 0)])
            .unwrap();
    }
}

/// Updates and renders until an update commits nothing: nodes committed, then
/// lanes, each landing at the block after its update. The bound is a hang guard.
pub(crate) fn settle(s: &mut Session) {
    let mut quiet = false;
    for _ in 0..16 {
        quiet = committed(&s.update()) == 0;
        render(s, 128, 128);
        if quiet {
            break;
        }
    }
    assert!(quiet, "the updates stopped committing");
    assert_eq!(
        s.mod_state().problems().next(),
        None,
        "the declarations apply"
    );
}

/// `frames` frames of every output, stopped, in `block`-frame blocks.
fn render_n(s: &mut Session, frames: usize, block: usize) -> Vec<Vec<f32>> {
    let channels = s.graph_ref().outputs();
    let mut out = vec![Vec::with_capacity(frames); channels];
    let mut interleaved = vec![0.0f32; block * channels];
    let layout = ChannelLayout::clamped(channels);
    let mut done = 0;
    while done < frames {
        let len = block.min(frames - done);
        s.render(&mut InterleavedMut::new(&mut interleaved[..len * channels], layout).unwrap());
        for frame in interleaved[..len * channels].chunks_exact(channels) {
            for (plane, &v) in out.iter_mut().zip(frame) {
                plane.push(v);
            }
        }
        done += len;
    }
    out
}

/// [`render_n`] of the first output.
pub(crate) fn render(s: &mut Session, frames: usize, block: usize) -> Vec<Vec<f32>> {
    let mut planes = render_n(s, frames, block);
    planes.truncate(1);
    planes
}

/// One update, then a block rendered, as a device would between updates.
pub(crate) fn frame(s: &mut Session) -> usize {
    let plans = committed(&s.update());
    render(s, 128, 128);
    plans
}

/// What one update reports of modulation.
fn reported(events: Vec<SessionEvent>) -> Vec<Problem> {
    events
        .into_iter()
        .filter_map(|e| match e {
            SessionEvent::Modulation(p) => Some(p),
            _ => None,
        })
        .collect()
}

/// A macro of 1 at depth 0.2 on the cutoff probe's `0..=1000` (knob 500),
/// scaled by a macro of 0.5 at depth 1:
/// `1000 * 0.2 * (1 * 0.5)` = 100 over the knob, so 600. Settled; returns the
/// session and the two macros.
fn scaled_scene() -> (Session, ParamRef, ModSourceId, ModSourceId) {
    let mut s = rig(1);
    let probe = s.graph().add(ProbeUnit::new(500.0));
    main_output(&mut s, &[probe.erase()]);
    let cutoff = ParamRef::unit(probe, UnitParam::Cutoff);
    let mut m = s.mods_mut();
    m.range_raw(cutoff, 0.0, 1_000.0).unwrap();
    let full = m.macro_(1.0);
    let half = m.macro_(0.5);
    let scaled = m
        .route(RouteSpec::new(full, cutoff, Bipolar::of(0.2)))
        .unwrap();
    m.scale(scaled, Some(Scale::new(half, Bipolar::of(1.0))))
        .unwrap();
    settle(&mut s);
    assert_eq!(*render(&mut s, 1_024, 128)[0].last().unwrap(), 600.0);
    let _ = s.update();
    (s, cutoff, full, half)
}

/// **A plugin parameter on a node with no event input is refused by target**:
/// the lane would feed an input the node does not have.
#[test]
fn a_plugin_parameter_on_a_node_with_no_event_input_is_refused() {
    let mut s = rig(1);
    let probe = s.graph().add(ProbeUnit::new(500.0));
    main_output(&mut s, &[probe.erase()]);
    let param = ParamRef::plugin(probe, tutti_units::ParamId::new(7));
    let mut m = s.mods_mut();
    m.range_raw(param, 0.0, 1.0).unwrap();
    let source = m.macro_(1.0);
    m.route(RouteSpec::new(source, param, Bipolar::of(0.5)))
        .unwrap();
    assert_eq!(
        reported(s.update()),
        [Problem::NoSuchEventInput {
            target: TargetName::Own(param.into()),
        }]
    );
    assert!(s.mod_state().lane(param.key()).is_none(), "nothing built");
}

/// **A scale's polarity is its own target.** From the scene's 600 (scale
/// `0.5` at depth 1, bipolar), a unipolar scale maps the macro's 0.5 to
/// `(0.5 + 1) / 2` = 0.75: `1000 * 0.2 * 0.75` = 150 over the knob, so 650.
/// The route's own polarity is not the scale's: the route's macro at 1 stays
/// 1 under unipolar, so writing it moves nothing.
#[test]
fn a_scales_polarity_shapes_the_scale_not_the_route() {
    let (mut s, _, full, _) = scaled_scene();
    let scaled = s.mods().routes().find(|r| r.source == full).unwrap().id;
    s.set(PolarityTarget::scale_of(scaled).to(Polarity::Unipolar))
        .unwrap();
    let _ = s.update();
    assert_eq!(*render(&mut s, 1_024, 128)[0].last().unwrap(), 650.0);
    s.set(scaled.polarity().to(Polarity::Unipolar)).unwrap();
    let _ = s.update();
    assert_eq!(*render(&mut s, 1_024, 128)[0].last().unwrap(), 650.0);
}

// ----------------------------------------------------- targets keyed --

/// The sources' levels.
const A: f32 = 0.5;
const B: f32 = 0.25;

/// Two always-on sources summed at output 0; the edge of the first, which has
/// a gain lane at unity (declared with the wire).
fn mixer(s: &mut Session) -> ChannelEdge {
    let level = |level| {
        ForkByClone(Pulse {
            from: 0,
            to: u64::MAX,
            level,
        })
    };
    let a = s.graph().add(level(A));
    let b = s.graph().add(level(B));
    s.graph()
        .connect(OutputPort::new(a, 0), MainOutput::channel(0))
        .unwrap()
        .unfaded()
        .gain(Gain::UNITY)
        .unwrap();
    s.graph()
        .connect(OutputPort::new(b, 0), MainOutput::channel(0))
        .unwrap()
        .unfaded();
    ChannelEdge::new(OutputPort::new(a, 0), MainOutput::channel(0))
}

/// An edge target keys once per edge, apart from a param's, and is no param.
#[test]
fn an_edge_target_keys_apart_and_goes_with_its_node() {
    let mut s = offline_48k();
    let edge = mixer(&mut s);
    let key = s.mods_mut().key(edge);
    assert_eq!(
        key,
        s.mods_mut().key(ModTarget::Edge(edge)),
        "one key an edge"
    );
    let param = ParamRef::unit(tutti_graph::NodeKey(1), UnitParam::Volume);
    assert_ne!(key, s.mods_mut().key(param));
    assert_eq!(ParamRef::from_key(key), None);
}

/// `out = in * 0.5`: a node whose output differs from its input, so the blend
/// is audible.
#[derive(Clone)]
struct Halve;

impl Node for Halve {
    fn shape(&self) -> Shape {
        Shape::through_unassigned(ChannelLayout::MONO)
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
        let (ins, mut outs) = io.split();
        for (o, &x) in outs.get(0).iter_mut().zip(ins.get(0)) {
            *o = x * 0.5;
        }
        Status::Modified
    }
    fn reset(&mut self) {}
}

/// `Const(A) -> Halve -> output 0`; the node and the render's blend at `m`.
fn halving_rig(s: &mut Session) -> Key<ForkByClone<Halve>> {
    let g = s.graph();
    let a = g.add(ForkByClone(Const::mono(A)));
    let halve = g.add(ForkByClone(Halve));
    g.set_sources(InputPort::new(halve, 0), [OutputPort::new(a, 0)])
        .unwrap();
    g.set_sources(MainOutput::channel(0), [OutputPort::new(halve, 0)])
        .unwrap();
    halve
}

/// A mix target keys once per node, apart from a param's of the same node and
/// from an edge's, and is no param.
#[test]
fn a_mix_target_keys_apart_from_a_param_of_its_node() {
    let mut s = offline();
    let node = halving_rig(&mut s);
    let key = s.mods_mut().key(MixRef::of(node));
    assert_eq!(key, s.mods_mut().key(ModTarget::Mix(MixRef::of(node))));
    assert_ne!(
        key,
        s.mods_mut().key(ParamRef::unit(node, UnitParam::Volume))
    );
    assert_eq!(ParamRef::from_key(key), None);
}
