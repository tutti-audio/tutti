//! What only the session's own declarations (`Session::mods_mut`) have: the
//! keys their targets are minted under and the view that reads them back. They
//! go with `Mods`; every other test declares in a patch.

use crate::common::session;
use crate::offline::{offline, offline_48k};
use tutti_buffers::ChannelLayout;
use tutti_graph::{Cx, ForkByClone, Io, Node, NodeKey, Prepare, Shape, Status};
use tutti_modulation::{Law, Lfo, Polarity, TargetKey, TimeSource};
use tutti_nodes::testing::Const;
use tutti_nodes::{SvfFilterConfig, SvfFilterNode, SvfType};
use tutti_session::{
    ChannelEdge, InputPort, Key, MainOutput, MixRef, ModSource, ModTarget, NoSuchModRoute,
    NoSuchModSource, OutputPort, ParamRef, RouteSpec, Session, SourceError,
};
use tutti_units::{Bipolar, Gain, Hz, Q, UnitParam};

use crate::common::probe::Pulse;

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

/// The key a session `ParamRef` names is its node's key bits.
#[test]
fn a_param_ref_round_trips_through_its_key() {
    let node = NodeKey(42);
    let p = ParamRef::unit(node, UnitParam::Cutoff);
    assert_eq!(p.key().node(), Some(42));
    assert_eq!(ParamRef::from_key(p.key()), Some(p));
    assert_eq!(
        ParamRef::from_key(TargetKey::edge(42)),
        None,
        "an edge is no param"
    );
}

// -------------------------------------------------------- the view --

fn filter(s: &mut Session) -> ParamRef {
    let lp = s.graph().add(SvfFilterNode::<f32>::from(
        SvfFilterConfig::new(ChannelLayout::MONO, SvfType::LowPass)
            .freq(Hz::new(1_000.0))
            .q(Q::new(0.7)),
    ));
    ParamRef::from(lp.cutoff())
}

/// **`routes_to` finds exactly the routes into a target, with what each was
/// declared with**, `routes` all of them in declaration order, and `sources`
/// the sources with what feeds them. A removed source takes its routes out of
/// every listing.
#[test]
fn routes_and_sources_are_found_again() {
    let mut s = session();
    let (a, b) = (filter(&mut s), filter(&mut s));
    let mut m = s.mods_mut();
    m.range_raw(a, 0.0, 1.0).unwrap();
    m.range_raw(b, 0.0, 1.0).unwrap();
    let lfo = m.lfo(Lfo::sine());
    let knob = m.macro_(0.5);
    let r1 = m
        .route(RouteSpec::new(lfo, a, Bipolar::of(0.25)).curve(Law::Smootherstep))
        .unwrap();
    let r2 = m
        .route(RouteSpec::new(knob, a, Bipolar::of(-0.5)).polarity(Polarity::Unipolar))
        .unwrap();
    let r3 = m.route(RouteSpec::new(knob, b, Bipolar::MAX)).unwrap();

    let view = s.mods();
    let into_a: Vec<_> = view.routes_to(a).collect();
    assert_eq!(
        into_a.iter().map(|r| r.id).collect::<Vec<_>>(),
        [r1, r2],
        "the routes into a, in order"
    );
    assert_eq!(
        (
            into_a[0].source,
            into_a[0].depth,
            into_a[0].polarity,
            into_a[0].curve
        ),
        (lfo, Bipolar::of(0.25), Polarity::Bipolar, Law::Smootherstep)
    );
    assert_eq!(
        (
            into_a[1].source,
            into_a[1].depth,
            into_a[1].polarity,
            into_a[1].curve
        ),
        (knob, Bipolar::of(-0.5), Polarity::Unipolar, Law::Linear)
    );
    assert_eq!(into_a[0].target, ModTarget::from(a));
    assert_eq!(
        view.routes_to(b).map(|r| r.id).collect::<Vec<_>>(),
        [r3],
        "and into b"
    );
    assert_eq!(view.routes().count(), 3);
    assert_eq!(view.route(r2), Some(into_a[1]));
    assert_eq!(
        view.sources()
            .map(|i| (i.id, i.source, i.fed_by))
            .collect::<Vec<_>>(),
        [
            (lfo, ModSource::from(Lfo::sine()), None),
            (
                knob,
                ModSource::Time(TimeSource::Macro { value: 0.5 }),
                None
            ),
        ]
    );

    s.mods_mut().remove_source(knob).unwrap();
    let view = s.mods();
    assert_eq!(view.routes().map(|r| r.id).collect::<Vec<_>>(), [r1]);
    assert_eq!(view.routes_to(b).count(), 0, "the source's routes went");
    assert_eq!(view.source(knob), None);
    assert_eq!(
        s.mods_mut().remove_route(r3),
        Err(NoSuchModRoute(r3)),
        "a route that went with its source is not there"
    );
    assert_eq!(
        s.mods_mut().set_source(knob, Lfo::sine()),
        Err(SourceError::NoSuchSource(NoSuchModSource(knob)))
    );
}

/// **Reading the declarations takes a shared borrow of the session**: a
/// reader of `mods()` does not mark the declarations edited. (A compile
/// property: `mods()` taking `&mut self` fails this function.)
#[test]
fn reading_the_declarations_needs_only_a_shared_session() {
    fn routes_in(s: &Session) -> usize {
        s.mods().routes().count()
    }
    assert_eq!(routes_in(&session()), 0);
}
