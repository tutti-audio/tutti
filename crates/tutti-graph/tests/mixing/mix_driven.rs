//! A node's mix is a modulation target: an event output (a control lane) drives it through
//! `GraphSpec::connect_mix` at its `MixIn`, with the param port's rules,
//! its source is aligned to the node (`EventDelayKey::MixEvent`), and the mix cell
//! is the lane's one knob (`Editor::mix_cell`).
//!
//! Every figure is analytic: the expected render is `y * m + x̂ * (1 - m)` with
//! the `m` the driver's steps give at each frame, written out in the test.
//! The parallel executor is compared against the one-participant one, bit for bit.

#![allow(
    clippy::needless_range_loop,
    reason = "a frame index reads several outputs and the signal at that frame"
)]

use tutti_graph::testing::param_in;
use tutti_graph::{
    CompileError, CycleEdge, Edge, EdgeId, Editor, EventOutputPort, ForkTarget, GraphInvalid,
    GraphSpec, InputPort, MissingSource, MixIn, NodeMix, NodeMode, OutputPort, ParamIn,
    ParamRangeError, PortSource, Topology, ValidGraph, WireError, compile, testing as common,
    testing::WireDeclared,
};

use common::spec_of;

use std::collections::BTreeMap;
use std::sync::atomic::Ordering;

use common::{Harness, Kind, SpecBehaviour, TestNode, driver_value, input_signal, prepare};
use tutti_buffers::ChannelLayout;
use tutti_graph_node::{
    NodeKey, ParamPorts, ParamPortsError, RangeView, RenderMode, TransportPosition, Unforkable,
};
use tutti_units::ParamRange;
use tutti_units::{Mix, Tail, UnitAddr, UnitParam};

const BLOCK: usize = 32;
const PERIOD: u64 = 16;
/// The declared latency of the latent node under test.
const L: usize = 48;

fn key(n: u64) -> NodeKey {
    NodeKey(n)
}

fn at(node: u64) -> InputPort {
    InputPort::new(key(node), 0)
}

fn out(node: u64) -> PortSource {
    PortSource::Node(OutputPort::new(key(node), 0))
}

fn lane_out(node: u64) -> EventOutputPort {
    EventOutputPort::new(key(node), 0)
}

fn mix_of(node: u64) -> MixIn {
    MixIn(key(node))
}

/// `3 * x`, no latency: the node under test.
fn plain() -> Kind {
    Kind::Gain {
        gain: 3.0,
        width: 1,
    }
}

/// `3 * x`, its output not delayed, with a declared latency of `L`: its
/// aligned input is `x(n - L)`.
fn latent() -> Kind {
    Kind::Spec {
        behaviour: SpecBehaviour::Gain(3.0),
        ins: 1,
        outs: 1,
        latency: L,
        tail: Tail::None,
    }
}

fn driver(latency: usize) -> Kind {
    Kind::MixDriver {
        period: PERIOD,
        latency,
    }
}

/// A source with a declared latency it does not realise: its audio is there
/// from frame 0, and the compiler aligns what meets it.
fn latent_dc(value: f32, latency: usize) -> Kind {
    Kind::Spec {
        behaviour: SpecBehaviour::Dc(value),
        ins: 0,
        outs: 1,
        latency,
        tail: Tail::None,
    }
}

/// `y * m + x̂ * (1 - m)`: the exact expression the executor writes, with `m` the
/// mix narrowed to the `f32` graph's float.
fn blend(y: f32, x_hat: f32, m: f32) -> f32 {
    y * m + x_hat * (1.0 - m)
}

/// What the driver's steps say at frame `n`, `shift` frames late: its last
/// step (doubled: `-1.0` to `2.0`, off the blend on both sides), as the `f32`
/// graph's weight.
fn stepped(n: usize, shift: usize) -> Option<f32> {
    let f = n.checked_sub(shift)? as u64;
    Some((driver_value(f - f % PERIOD, PERIOD) * 2.0) as f32)
}

/// Node 1 is the driver, node 2 the node under test (fed by main input 0,
/// or by node 3 when there is one), and the mix of node 2 is driven by node 1.
struct Rig {
    kinds: BTreeMap<NodeKey, Kind>,
    spec: GraphSpec,
    /// The mix of the node (key 2) a harness starts at: its base.
    base: Option<Mix>,
    /// The range of the node's mix a harness starts with.
    range: Option<ParamRange>,
}

impl Rig {
    fn new(node: Kind, driver_latency: usize, source: Option<Kind>) -> Self {
        let mut kinds = BTreeMap::from([(key(1), driver(driver_latency)), (key(2), node)]);
        let mut t = Topology {
            inputs: ChannelLayout::MONO,
            ..Topology::default()
        };
        match source {
            Some(kind) => {
                kinds.insert(key(3), kind);
                t.nodes.insert(key(3), spec_of(&kinds[&key(3)]));
                t.connect(at(2), Edge::Direct(out(3)));
            }
            None => t.connect(at(2), Edge::Direct(PortSource::MainInput(0))),
        }
        for (&k, kind) in &kinds {
            t.nodes.insert(k, spec_of(kind));
        }
        t.set_outputs(vec![Some(out(2))]);
        let mut spec = GraphSpec::new(t);
        spec.connect_mix(mix_of(2), lane_out(1));
        Self {
            kinds,
            spec,
            base: None,
            range: None,
        }
    }

    fn graph(&self) -> ValidGraph {
        self.spec.validate().expect("valid")
    }
}

/// `blocks` more blocks of `harness` from frame `from`: the node's output
/// and the input.
fn run(harness: &mut Harness, from: usize, blocks: usize) -> (Vec<f32>, Vec<f32>) {
    let got = harness
        .run(&vec![BLOCK; blocks], from as u64)
        .swap_remove(0);
    (got, input_signal(from as u64, blocks * BLOCK))
}

/// `blocks` blocks of `BLOCK` frames on one and on four participants, the
/// node's output bit for bit; the one-participant render, with the input.
fn render_both(rig: &Rig, blocks: usize) -> (Vec<f32>, Vec<f32>) {
    common::agree_across_workers(
        [4],
        |workers| {
            let mut harness = Harness::with_workers(BLOCK, workers);
            if let Some(base) = rig.base {
                harness.start_mix(key(2), base);
            }
            if let Some(range) = rig.range {
                harness.start_param_range(mix_of(2), range);
            }
            harness.switch(&rig.graph(), &rig.kinds);
            run(&mut harness, 0, blocks)
        },
        |r| common::bits_of(&r.0),
    )
}

fn audio_delay_of(plan: &tutti_graph::Plan, key: tutti_graph::AudioDelayKey) -> Option<usize> {
    plan.audio_delays()
        .iter()
        .find(|d| d.key == key)
        .map(|d| d.len.get())
}

fn event_delay_of(plan: &tutti_graph::Plan, key: tutti_graph::EventDelayKey) -> Option<usize> {
    plan.event_delays()
        .iter()
        .find(|d| d.key == key)
        .map(|d| d.len.get())
}

fn plan_of(rig: &Rig) -> tutti_graph::Plan {
    compile(
        &rig.graph(),
        &common::shapes_of(&rig.kinds),
        &prepare(BLOCK),
        None,
    )
    .expect("compiles")
    .0
}

// ---------------------------------------------------------------------------
// The driven value.
// ---------------------------------------------------------------------------

/// A lane driving a node's mix renders the blend at the mix the driver's steps
/// give at every frame (clamped to the blend), for a node with no latency and
/// for a latent one (whose aligned input is its input `L` frames late), one-participant
/// and parallel.
#[test]
fn a_driven_mix_renders_the_analytic_blend() {
    for (kind, delay) in [(plain(), 0), (latent(), L)] {
        let rig = Rig::new(kind, 0, None);
        let (got, x) = render_both(&rig, 6);
        for (n, &g) in got.iter().enumerate() {
            let m = stepped(n, 0)
                .expect("the first step is on frame 0")
                .clamp(0.0, 1.0);
            let x_hat = n.checked_sub(delay).map_or(0.0, |i| x[i]);
            let want = blend(3.0 * x[n], x_hat, m);
            assert_eq!(g.to_bits(), want.to_bits(), "delay {delay}, frame {n}");
        }
    }
}

/// A driven block is never taken for a static one because its ends agree: with
/// a block of seven driver periods (112 frames) the lane's last frame is the
/// same step every block, so the previous block's value and this block's are
/// equal while the frames between differ.
#[test]
fn a_driven_block_whose_ends_agree_is_not_static() {
    const SEVEN: usize = 7 * PERIOD as usize;
    let rig = Rig::new(plain(), 0, None);
    let mut harness = Harness::new(SEVEN);
    harness.switch(&rig.graph(), &rig.kinds);
    for b in 0..4 {
        let input = input_signal((b * SEVEN) as u64, SEVEN);
        let a = harness.block(SEVEN, &input);
        for n in 0..SEVEN {
            let f = b * SEVEN + n;
            let m = stepped(f, 0).expect("step").clamp(0.0, 1.0);
            assert_eq!(
                a[0][n].to_bits(),
                blend(3.0 * input[n], input[n], m).to_bits(),
                "block {b}, frame {n}"
            );
        }
    }
}

/// The lane's value is clamped to `0..=1` whatever range the entry holds: the
/// default (unbounded, narrowed to the blend), a range
/// inside it, and one wider than it (`NodeMix::lane_range`).
#[test]
fn a_driven_mix_is_clamped_to_its_range_and_to_the_blend() {
    let wide = tutti_graph::testing::line(-5.0, 5.0);
    let narrow = tutti_graph::testing::line(0.25, 0.75);
    for (range, lo, hi) in [
        (None, 0.0, 1.0),
        (Some(wide), 0.0, 1.0),
        (Some(narrow), 0.25, 0.75),
    ] {
        let mut rig = Rig::new(plain(), 0, None);
        if let Some(r) = range {
            rig.range = Some(r);
        }
        let (got, x) = render_both(&rig, 4);
        for (n, &g) in got.iter().enumerate() {
            let m = stepped(n, 0).expect("step").clamp(lo, hi);
            assert_eq!(
                g.to_bits(),
                blend(3.0 * x[n], x[n], m).to_bits(),
                "range {range:?}, frame {n}"
            );
        }
    }
}

/// A range moved between blocks (`set_param_range`)
/// clamps from the next block on, the cell the editor writes being the one the
/// lane reads.
#[test]
fn a_range_moved_between_blocks_clamps_from_the_next() {
    let rig = Rig::new(plain(), 0, None);
    let mut harness = Harness::new(BLOCK);
    harness.switch(&rig.graph(), &rig.kinds);
    let (first, _) = run(&mut harness, 0, 2);
    harness.set_param_range(mix_of(2), tutti_graph::testing::line(0.5, 0.5));
    let (second, x) = run(&mut harness, 2 * BLOCK, 2);
    let (_, x0) = (0, input_signal(0, 2 * BLOCK));
    for (n, &g) in first.iter().enumerate() {
        let m = stepped(n, 0).expect("step").clamp(0.0, 1.0);
        assert_eq!(
            g.to_bits(),
            blend(3.0 * x0[n], x0[n], m).to_bits(),
            "frame {n}"
        );
    }
    for (n, &g) in second.iter().enumerate() {
        assert_eq!(
            g.to_bits(),
            blend(3.0 * x[n], x[n], 0.5).to_bits(),
            "frame {n}"
        );
    }
}

/// Before its first event a driven mix reads its base, and a source that goes
/// declicks from where it was to the base over `DECLICK` (the
/// param port's rule, one copy): one step (frame 0's, `-1.0`, clamped to
/// `0.0`) held, then a commit that
/// disconnects the source. Frame `j` after it is
/// `held * (1 - s) + base * s`, `s` the smootherstep at `(j + 1) / (DECLICK + 1)`,
/// and after that the
/// base: the node is the static blend (and, once the base is WET, plain again).
#[test]
fn a_source_that_goes_is_declicked_to_the_base() {
    let base = 0.75f64;
    let mut rig = Rig::new(plain(), 0, None);
    // One step only (frame 0): a period past the run.
    rig.kinds.insert(
        key(1),
        Kind::MixDriver {
            period: 1 << 20,
            latency: 0,
        },
    );
    let held = (driver_value(0, 1 << 20) * 2.0).clamp(0.0, 1.0);

    let mut harness = Harness::new(BLOCK);
    harness.start_mix(key(2), Mix::new(base));
    harness.switch(&rig.graph(), &rig.kinds);
    let (got, x) = run(&mut harness, 0, 2);
    for (n, &g) in got.iter().enumerate() {
        assert_eq!(
            g.to_bits(),
            blend(3.0 * x[n], x[n], held as f32).to_bits(),
            "held, frame {n}"
        );
    }
    rig.spec.disconnect_mix(mix_of(2), lane_out(1));
    harness.switch(&rig.graph(), &rig.kinds);
    let d = common::declick();
    let (got, x) = run(&mut harness, 2 * BLOCK, d / BLOCK + 2);
    for (j, &g) in got.iter().enumerate() {
        let m = if j < d {
            let (out, inn) = common::smooth_gains(j, d);
            (held * out + base * inn) as f32
        } else {
            base as f32
        };
        let want = blend(3.0 * x[j], x[j], m);
        // `f32` samples: the tolerance is a few ulps of the sample width.
        assert!((g - want).abs() < 1e-5, "frame {j}: {g}, want {want}");
    }
}

/// A driven lane's state survives a commit that keeps the node: the held value
/// does not fall back to the base.
#[test]
fn a_driven_lane_survives_a_commit_that_keeps_its_node() {
    let mut rig = Rig::new(plain(), 0, None);
    rig.kinds.insert(
        key(1),
        Kind::MixDriver {
            period: 1 << 20,
            latency: 0,
        },
    );
    let held = (driver_value(0, 1 << 20) * 2.0).clamp(0.0, 1.0);
    let mut harness = Harness::new(BLOCK);
    harness.start_mix(key(2), Mix::new(0.25));
    harness.switch(&rig.graph(), &rig.kinds);
    for round in 0..3 {
        let input = input_signal(0, BLOCK);
        let a = harness.block(BLOCK, &input);
        for n in 0..BLOCK {
            let want = blend(3.0 * input[n], input[n], held as f32);
            assert_eq!(
                a[0][n].to_bits(),
                want.to_bits(),
                "round {round}, frame {n}"
            );
        }
        harness.switch(&rig.graph(), &rig.kinds);
    }
}

/// **Mode wins over a driven mix**: a bypassed node writes its aligned input
/// whatever the lane says, and un-bypassing fades to the lane's value at each
/// frame, the lane having run all the while.
#[test]
fn the_mode_wins_over_a_driven_mix() {
    let rig = Rig::new(plain(), 0, None);
    let mut harness = Harness::new(BLOCK);
    harness.switch(&rig.graph(), &rig.kinds);
    harness.set_mode(key(2), NodeMode::Bypassed);
    let (got, x) = run(&mut harness, 0, 14);
    // After the declick the bypassed node is the input, whatever the lane.
    for n in 256..got.len() {
        assert_eq!(got[n].to_bits(), x[n].to_bits(), "bypassed, frame {n}");
    }
    harness.set_mode(key(2), NodeMode::Active);
    let from = 14 * BLOCK;
    let (got, x) = run(&mut harness, from, 12);
    // Past the fade (and the warm-up of a node with no latency: none), the
    // blend at the lane's mix.
    for n in 256..got.len() {
        let m = stepped(from + n, 0).expect("step").clamp(0.0, 1.0);
        assert_eq!(
            got[n].to_bits(),
            blend(3.0 * x[n], x[n], m).to_bits(),
            "active again, frame {n}"
        );
    }
}

// ---------------------------------------------------------------------------
// PDC.
// ---------------------------------------------------------------------------

/// A lane that arrives **late** raises its node's arrival, so the audio is
/// delayed to it and the lane itself needs no ring. Worked by hand: the driver
/// declares 32 frames of latency, the main input none, so node 2 arrives at
/// 32; its input gets a 32-frame ring (silent for the first 32 frames), the
/// lane none, and frame `n >= 32` is the blend of that delayed input at the
/// step of its own frame.
#[test]
fn a_late_lane_delays_the_audio_to_the_node() {
    let rig = Rig::new(plain(), 32, None);
    let plan = plan_of(&rig);
    assert_eq!(
        audio_delay_of(
            &plan,
            tutti_graph::AudioDelayKey::Edge {
                at: at(2),
                from: PortSource::MainInput(0)
            }
        ),
        Some(32)
    );
    assert_eq!(
        event_delay_of(
            &plan,
            tutti_graph::EventDelayKey::MixEvent {
                at: mix_of(2),
                from: lane_out(1)
            }
        ),
        None
    );
    let (got, x) = render_both(&rig, 4);
    for (n, &g) in got.iter().enumerate() {
        let want = if n < 32 {
            0.0
        } else {
            let m = stepped(n, 0).expect("step").clamp(0.0, 1.0);
            blend(3.0 * x[n - 32], x[n - 32], m)
        };
        assert_eq!(g.to_bits(), want.to_bits(), "frame {n}");
    }
}

/// A lane that arrives **early** is delayed to the node's arrival: the source
/// declares 48 frames of latency it does not realise, so the lane gets a
/// 48-frame event ring (`EventDelayKey::MixEvent`) and its
/// event stamped `f` lands on frame `f + 48`; until then the lane reads the
/// base (the set mix).
#[test]
fn an_early_lane_is_delayed_to_the_node() {
    let mut rig = Rig::new(plain(), 0, Some(latent_dc(1.0, 48)));
    rig.base = Some(Mix::new(0.25));
    let plan = plan_of(&rig);
    assert_eq!(
        event_delay_of(
            &plan,
            tutti_graph::EventDelayKey::MixEvent {
                at: mix_of(2),
                from: lane_out(1)
            }
        ),
        Some(48)
    );
    let (got, _) = render_both(&rig, 4);
    for (n, &g) in got.iter().enumerate() {
        let m = stepped(n, 48).map_or(0.25, |m| m.clamp(0.0, 1.0));
        assert_eq!(g.to_bits(), blend(3.0, 1.0, m).to_bits(), "frame {n}");
    }
}

// ---------------------------------------------------------------------------
// The refusals.
// ---------------------------------------------------------------------------

/// `connect_mix` is refused as `connect_param` is, and the mix address is the
/// graph's alone: a lane at a node that is not there is `UnknownMixNode`, a
/// source port the node does not have `MixSourceOutOfRange`, a lane from a
/// node the mix feeds a cycle (a mix edge in it), a node that declares the
/// reserved address cannot (`ParamPortsError::Reserved`), and an address no
/// node declares other than the mix's is still `UnknownParam`.
#[test]
fn the_mix_port_is_refused_as_a_param_is() {
    let rig = Rig::new(plain(), 0, None);
    let shapes = common::shapes_of(&rig.kinds);

    let mut ghost = rig.spec.clone();
    ghost.connect_mix(mix_of(9), lane_out(1));
    assert!(matches!(
        ghost.validate().unwrap_err()[..],
        [GraphInvalid::UnknownMixNode { missing, .. }] if missing == key(9)
    ));

    let mut port = rig.spec.clone();
    port.connect_mix(mix_of(2), EventOutputPort::new(key(1), 3));
    let err = compile(
        &port.validate().expect("valid"),
        &shapes,
        &prepare(BLOCK),
        None,
    )
    .expect_err("the driver has one event output");
    assert!(matches!(err, CompileError::MixSourceOutOfRange { at, .. } if at == mix_of(2)));

    // Node 2 emits events too (`Emitter`); a lane from it into node 1's mix,
    // with node 1's lane into node 2's, is a loop.
    let mut loop_rig = Rig::new(plain(), 0, None);
    loop_rig.kinds.insert(
        key(2),
        Kind::Emitter {
            period: 4,
            phase: 0,
        },
    );
    loop_rig
        .spec
        .topology
        .nodes
        .insert(key(2), spec_of(&loop_rig.kinds[&key(2)]));
    loop_rig.spec.topology.edges.clear();
    loop_rig.spec.topology.set_outputs(vec![Some(out(2))]);
    loop_rig.spec.connect_mix(mix_of(1), lane_out(2));
    let err = compile(
        &loop_rig.graph(),
        &common::shapes_of(&loop_rig.kinds),
        &prepare(BLOCK),
        None,
    )
    .expect_err("a mix lane in a loop");
    let CompileError::Cycle { edges } = err else {
        panic!("not a cycle: {err:?}");
    };
    assert!(edges.iter().any(|e| matches!(e, CycleEdge::Mix { .. })));

    // Another address nothing declares is as it was.
    let mut other = rig.spec.clone();
    other.connect_param(
        param_in(key(2), UnitAddr::new(UnitParam::Wet, 254)),
        lane_out(1),
    );
    let err = compile(
        &other.validate().expect("valid"),
        &shapes,
        &prepare(BLOCK),
        None,
    )
    .expect_err("no node declares it");
    assert!(matches!(err, CompileError::UnknownParam { .. }));

    // And a node cannot declare the mix's address.
    assert_eq!(
        ParamPorts::try_of(&[UnitAddr::from(UnitParam::Cutoff), NodeMix::ADDR]),
        Err(ParamPortsError::Reserved(NodeMix::ADDR))
    );
    assert!(ParamPorts::try_of(&[UnitAddr::new(UnitParam::Wet, 254)]).is_ok());
}

/// The mix is no `ParamIn`: `ParamIn::new` refuses its address and takes any
/// other, and `declared` yields each port of a list in port order.
#[test]
fn a_param_in_is_never_the_mix_address() {
    assert_eq!(ParamIn::new(key(1), NodeMix::ADDR), None);
    for addr in [
        UnitAddr::from(UnitParam::Cutoff),
        UnitAddr::new(UnitParam::Wet, 254),
        UnitAddr::new(UnitParam::Wet, 0),
    ] {
        let at = ParamIn::new(key(7), addr).expect("not the mix address");
        assert_eq!((at.node(), at.param()), (key(7), addr));
    }
    let ports = ParamPorts::of(&[
        UnitAddr::from(UnitParam::Q),
        UnitAddr::new(UnitParam::Cutoff, 1),
        UnitAddr::from(UnitParam::Cutoff),
    ]);
    let declared: Vec<_> = ParamIn::declared(key(3), &ports).collect();
    let want = vec![
        (
            0,
            ParamIn::new(key(3), UnitAddr::from(UnitParam::Q)).unwrap(),
        ),
        (
            1,
            ParamIn::new(key(3), UnitAddr::new(UnitParam::Cutoff, 1)).unwrap(),
        ),
        (
            2,
            ParamIn::new(key(3), UnitAddr::from(UnitParam::Cutoff)).unwrap(),
        ),
    ];
    assert_eq!(declared, want);
}

/// A call naming a node that is not there fails at the call, by name:
/// `connect_mix` with `MissingSource::Node`, `set_param_range` on a mix with
/// `ParamRangeError::NoSuchNode`; an arc is `InvalidMixRange` (a mix is not
/// circular), and nothing changes in either case.
#[test]
fn the_mix_calls_refuse_a_missing_node_and_an_arc() {
    let (mut ed, _exec) = Editor::new(prepare(BLOCK));
    ed.insert(key(1), "triple", Unforkable(TestNode::new(plain())));
    ed.insert(key(2), "driver", Unforkable(TestNode::new(driver(0))));
    assert_eq!(
        ed.connect_mix(mix_of(9), lane_out(2)),
        Err(WireError::Missing(MissingSource::Node { node: key(9) }))
    );
    assert_eq!(
        ed.connect_mix(mix_of(1), lane_out(9)),
        Err(WireError::Missing(MissingSource::Node { node: key(9) }))
    );
    assert!(ed.spec().mixes.is_empty());
    assert_eq!(
        ed.set_param_range(mix_of(9), tutti_graph::testing::line(0.0, 1.0)),
        Err(ParamRangeError::NoSuchNode { node: key(9) })
    );
    let arc: ParamRange = tutti_units::ArcRange::new(
        tutti_units::Azimuth::new(0.0),
        tutti_units::ArcDegrees::new(10.0),
    )
    .expect("an arc")
    .into();
    assert_eq!(
        ed.set_param_range(mix_of(1), arc),
        Err(ParamRangeError::InvalidMixRange { at: mix_of(1) })
    );
    assert_eq!(ed.connect_mix(mix_of(1), lane_out(2)), Ok(true));
    assert_eq!(ed.connect_mix(mix_of(1), lane_out(2)), Ok(false));
    assert!(ed.disconnect_mix(mix_of(1), lane_out(2)));
    assert!(ed.spec().mixes.is_empty());

    // Removing the mix's node, or its source's, drops the entry.
    for gone in [key(1), key(2)] {
        ed.connect_mix(mix_of(1), lane_out(2)).expect("wires");
        ed.remove(gone);
        assert!(ed.spec().mixes.is_empty(), "removed {gone:?}");
        ed.insert(gone, "again", Unforkable(TestNode::new(driver(0))));
    }
}

// ---------------------------------------------------------------------------
// One writer.
// ---------------------------------------------------------------------------

/// `3 * x`: the node of the editor tests.
#[derive(Clone)]
struct Triple;

impl tutti_graph_node::Node for Triple {
    fn shape(&self) -> tutti_graph_node::Shape {
        tutti_graph_node::Shape::through_unassigned(ChannelLayout::MONO)
    }
    fn prepare(&mut self, _: &tutti_graph_node::Prepare) {}
    fn process(
        &mut self,
        _: &tutti_graph_node::Cx<'_>,
        mut io: tutti_graph_node::Io<'_>,
    ) -> tutti_graph_node::Status {
        let n = io.frames();
        let (ins, mut outs) = io.split();
        for i in 0..n {
            outs.get(0)[i] = 3.0 * ins.get(0)[i];
        }
        tutti_graph_node::Status::Modified
    }
    fn reset(&mut self) {}
}

fn solo() -> (Editor, tutti_graph::Executor) {
    let (mut ed, mut exec) = Editor::new(prepare(BLOCK));
    ed.resize_inputs(ChannelLayout::MONO);
    ed.insert(key(1), "triple", tutti_graph_node::ForkByClone(Triple));
    ed.connect_edge(EdgeId::into_port(
        at(1),
        Edge::Direct(PortSource::MainInput(0)),
    ))
    .unwrap();
    ed.wire_declared_outputs(vec![out(1)]).unwrap();
    ed.set_mix(key(1), Mix::new(0.25)).expect("a node");
    ed.commit().expect("commits");
    exec.apply_pending();
    ed.collect();
    (ed, exec)
}

fn block(exec: &mut tutti_graph::Executor, input: &[f32]) -> Vec<f32> {
    let mut o = vec![0.0f32; input.len()];
    exec.process(
        input.len(),
        &TransportPosition::default(),
        &[input],
        &mut [&mut o[..]],
    );
    o
}

/// **The mix cell is the one writer's**: `mix_cell` is the very cell `set_mix`
/// stores into, so a write through it (a lane's knob) moves the mix, `mix`
/// reads it, a commit that nothing moved leaves it (the spec's copy is
/// behind), a spec edit that moved lands over it, and a fork starts at it. The
/// range cell is the mode cell's too.
#[test]
fn the_mix_cell_is_the_one_writer() {
    let (mut ed, mut exec) = solo();
    let input: Vec<f32> = input_signal(0, BLOCK);
    let knob = ed.mix_cell(key(1)).expect("a placed unit has a cell");
    block(&mut exec, &input);
    knob.store(0.75, Ordering::Release);
    assert_eq!(ed.mix(key(1)), Mix::new(0.75), "the cell is the mix");
    // Ramp block, then steady.
    block(&mut exec, &input);
    let o = block(&mut exec, &input);
    for n in 0..BLOCK {
        assert_eq!(
            o[n].to_bits(),
            blend(3.0 * input[n], input[n], 0.75).to_bits()
        );
    }
    // A commit that recompiles with nothing moved keeps the cell, and so does
    // one with nothing to send.
    ed.set_edge_gain(
        EdgeId::into_port(at(1), Edge::Direct(PortSource::MainInput(0))),
        tutti_units::Gain::UNITY,
    )
    .expect("the edge exists");
    for _ in 0..2 {
        ed.commit().expect("commits");
        exec.apply_pending();
        ed.collect();
        assert_eq!(ed.mix(key(1)), Mix::new(0.75));
    }
    // `set_mix` is the same writer.
    ed.set_mix(key(1), Mix::new(0.5)).expect("a node");
    assert_eq!(knob.load(Ordering::Acquire), 0.5);
    ed.set_mix(key(1), Mix::new(0.25)).expect("a node");
    knob.store(0.875, Ordering::Release);
    // A fork starts at the base the cell holds.
    let (fed, mut fexec) = ed
        .fork(
            ForkTarget::MainOutput,
            prepare(BLOCK).with_render_mode(RenderMode::Offline),
        )
        .expect("forks");
    assert_eq!(fed.mix(key(1)), Mix::new(0.875));
    let o = block(&mut fexec, &input);
    for n in 0..BLOCK {
        assert_eq!(
            o[n].to_bits(),
            blend(3.0 * input[n], input[n], 0.875).to_bits()
        );
    }
    // And its range is the mode cell's.
    let at = mix_of(1);
    let range = ed.mix_range_cell(at).expect("the mix has a range cell");
    assert_eq!(range.current(), NodeMix::DEFAULT_RANGE);
    ed.set_param_range(at, tutti_graph::testing::line(-3.0, 3.0))
        .expect("set");
    assert_eq!(
        range.current(),
        RangeView::Line { lo: 0.0, hi: 1.0 },
        "narrowed to the blend"
    );
    ed.set_param_range(at, tutti_graph::testing::line(0.25, 0.5))
        .expect("set");
    assert_eq!(range.current(), RangeView::Line { lo: 0.25, hi: 0.5 });
}
