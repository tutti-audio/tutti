//! Wiring bus to bus: a bus edge is a fold between two declared topologies, lowered to
//! weighted lanes, and nothing in the compiler or the executors knows it.
//!
//! From the spec: each figure is analytic (the fold's own table, written out
//! here), never another render. A render is compared with another only as the
//! parallel executor against the one-participant one.

use tutti_graph::{
    AudioDelayKey, BusError, BusFeed, BusFold, BusOutputPort, BusSide, CommitError, CompileError,
    Edge, EdgeGain, EdgeGainError, EdgeId, Editor, GraphSpec, InputPort, Lowering, NodeBus, Op,
    OutputPort, Plan, PortSource, ValidGraph, compile, testing as common,
    testing::WireDeclared,
    testing::{declare_outputs, feed_output},
};

use common::spec_of;
use tutti_fixtures::signal::bits as bits_of;

use std::collections::BTreeMap;

use common::{Harness, Kind, TestNode, bits, input_signal, prepare, shapes_of};
use tutti_buffers::{BufferError, Float, FoldError};
use tutti_buffers::{ChannelLayout, ChannelSet, ChannelTopology};
use tutti_graph_node::{Bus, BusRole, Buses, Node, NodeKey, TransportPosition, Unforkable};
use tutti_units::{Gain, SampleRate, Samples, Tail};

const BLOCK: usize = 64;

fn key(n: u64) -> NodeKey {
    NodeKey(n)
}

fn ch(n: usize) -> ChannelLayout {
    ChannelLayout::try_from(n).expect("a test width is small")
}

fn at(node: u64, port: u16) -> InputPort {
    InputPort::new(key(node), port)
}

fn out_port(node: u64, port: u16) -> PortSource {
    PortSource::Node(OutputPort::new(key(node), port))
}

fn lane(sink: u64, port: u16, from: PortSource) -> EdgeId {
    EdgeId::into_port(at(sink, port), Edge::Direct(from))
}

fn main_bus(topology: ChannelTopology) -> Bus {
    Bus::new(topology, BusRole::Main)
}

/// The SMPTE order of `n` channels (1, 2 or 6 here), as a main bus.
fn smpte(n: usize) -> Bus {
    main_bus(ChannelTopology::default_for(ch(n)).unwrap())
}

fn unassigned(n: usize) -> Bus {
    main_bus(ChannelTopology::unassigned(ch(n)).expect("fits a bus"))
}

fn buses(list: &[Bus]) -> Buses {
    Buses::new(list).expect("few enough buses")
}

fn bused(inner: Kind, ins: &[Bus], outs: &[Bus]) -> Kind {
    Kind::Bused {
        inner: Box::new(inner),
        buses_in: Box::new(buses(ins)),
        buses_out: Box::new(buses(outs)),
    }
}

/// A source of `n` channels: main input `c` scaled by one, on `n` ports,
/// declaring `out` as its output bus.
fn source(n: usize, out: Bus) -> Kind {
    bused(
        Kind::Gain {
            gain: 1.0,
            width: n,
        },
        &[unassigned(n)],
        &[out],
    )
}

/// A pass-through of `n` channels declaring `input` as its input bus.
fn sink(n: usize, input: Bus) -> Kind {
    bused(Kind::Thru { width: n }, &[input], &[unassigned(n)])
}

fn bus_ref(node: u64, bus: u8) -> NodeBus {
    NodeBus::new(key(node), bus)
}

fn feed(source: BusOutputPort, fold: BusFold) -> BusFeed {
    BusFeed {
        source,
        fold,
        fade: tutti_graph::EdgeFade::None,
    }
}

fn from(node: u64, bus: u8) -> BusOutputPort {
    BusOutputPort::Node(bus_ref(node, bus))
}

/// A graph value and the kinds that make its nodes, built by hand.
#[derive(Clone)]
struct Rig {
    spec: GraphSpec,
    kinds: BTreeMap<NodeKey, Kind>,
}

impl Rig {
    fn new(inputs: usize) -> Self {
        let mut spec = GraphSpec::default();
        spec.topology.inputs = ChannelLayout::from_count(inputs as u16);
        Self {
            spec,
            kinds: BTreeMap::new(),
        }
    }

    fn add(&mut self, node: u64, kind: Kind) {
        self.spec.topology.nodes.insert(key(node), spec_of(&kind));
        self.kinds.insert(key(node), kind);
    }

    /// Main input channel `c` into port `c` of `node`, for every port.
    fn feed_main_inputs(&mut self, node: u64, width: usize) {
        for c in 0..width as u16 {
            self.spec
                .topology
                .connect(at(node, c), Edge::Direct(PortSource::MainInput(c)));
        }
    }

    /// Every output channel of `node`, in order, is a graph output.
    fn output_all(&mut self, node: u64, width: usize) {
        let sources: Vec<Option<PortSource>> =
            (0..width as u16).map(|c| Some(out_port(node, c))).collect();
        self.spec.topology.set_outputs(sources);
        common::declare_spec_outputs(&mut self.spec);
    }

    fn lowering(&self) -> Result<Lowering, BusError> {
        self.spec.lowered(&shapes_of(&self.kinds))
    }

    fn valid(&self) -> ValidGraph {
        self.lowering()
            .expect("lowers")
            .spec
            .validate()
            .expect("valid")
    }

    fn plan(&self) -> Plan {
        compile(
            &self.valid(),
            &shapes_of(&self.kinds),
            &prepare(BLOCK),
            None,
        )
        .expect("compiles")
        .0
    }

    /// `blocks` blocks on `workers` participants.
    fn render(&self, workers: usize, blocks: usize) -> Vec<Vec<f32>> {
        let mut harness = Harness::with_workers(BLOCK, workers);
        // A lane's weight is the fold's: the harness starts it at that base.
        let lowering = self.lowering().expect("lowers");
        for (&id, &weight) in &lowering.lanes {
            harness.start_edge_gain(id, weight);
        }
        harness.switch(&lowering.spec.validate().expect("valid"), &self.kinds);
        harness.run(&vec![BLOCK; blocks], 0)
    }

    /// One-participant and parallel renders, which must be bit for bit the same.
    fn render_both(&self, blocks: usize) -> Vec<Vec<f32>> {
        common::agree_across_workers([4], |workers| self.render(workers, blocks), |r| bits(r))
    }
}

/// Main input channel `c` over `blocks` blocks: the signal scaled by `2^-c`
/// (the harness's rule), exact.
fn main_input(c: usize, blocks: usize) -> Vec<f32> {
    (0..blocks)
        .flat_map(|b| input_signal::<f32>((b * BLOCK) as u64, BLOCK))
        .map(|x| x * 0.5f32.powi(c as i32))
        .collect()
}

/// `src` channels of SMPTE main input through a source node (key 1) into a
/// pass-through (key 2) of `dst` SMPTE channels by one bus edge; every channel
/// of the pass-through is an output.
fn fold_rig(src: usize, dst: usize) -> Rig {
    let mut rig = Rig::new(src);
    rig.add(1, source(src, smpte(src)));
    rig.feed_main_inputs(1, src);
    rig.add(2, sink(dst, smpte(dst)));
    assert!(rig.spec.connect_bus(from(1, 0), bus_ref(2, 0)));
    rig.output_all(2, dst);
    rig
}

fn weighted_ops(plan: &Plan) -> usize {
    plan.ops()
        .iter()
        .filter(|o| matches!(o, Op::WeightedSum { .. }))
        .count()
}

/// `((0 + w_0 * a_0) + w_1 * a_1) + ..`: a multiply and an add per lane, two
/// roundings, in source order: how a sink sums its weighted lanes.
fn weighted_fold(terms: &[(f64, &[f32])], i: usize) -> f32 {
    // The render is `f32`: each weight narrows to it.
    terms
        .iter()
        .fold(0.0f32, |acc, &(w, a)| acc + w as f32 * a[i])
}

// ---------------------------------------------------------------------------
// Analytic folds.
// ---------------------------------------------------------------------------

/// Stereo into mono is `0.5 L + 0.5 R`, exactly: two weighted lanes of `0.5`
/// into the one channel, summed in source order, one-participant and parallel alike.
#[test]
fn stereo_into_mono_is_half_left_plus_half_right() {
    let rig = fold_rig(2, 1);
    let lowering = rig.lowering().unwrap();
    // The lanes are the spec's figures: one per source channel, 0.5 each.
    assert_eq!(
        lowering.lanes.values().map(|w| w.get()).collect::<Vec<_>>(),
        [0.5, 0.5]
    );
    let blocks = 6;
    let got = rig.render_both(blocks);
    let (l, r) = (main_input(0, blocks), main_input(1, blocks));
    let expected: Vec<u32> = (0..l.len())
        .map(|i| weighted_fold(&[(0.5, &l), (0.5, &r)], i).to_bits())
        .collect();
    assert_eq!(bits(&got), [expected]);
    // The signal is not silent, so the test is not vacuous.
    assert!(got[0].iter().any(|&x| x != 0.0));
}

/// 5.1 into stereo is the fold's ITU table: each side takes its front, the
/// centre at -3 dB and its surround at -3 dB, and the LFE is dropped. Each
/// destination channel is the sum of its lanes in source-port order.
#[test]
fn five_one_into_stereo_follows_the_itu_rows() {
    let rig = fold_rig(6, 2);
    // The fold's rows (`Fold::contributions`): left is FL, C at -3 dB and Ls
    // at -3 dB; right is FR, C and Rs. The LFE (channel 3) feeds neither.
    let lowering = rig.lowering().unwrap();
    let weights: Vec<(EdgeId, f64)> = lowering
        .lanes
        .iter()
        .map(|(&id, w)| (id, w.get()))
        .collect();
    let expect = [
        (lane(2, 0, out_port(1, 0)), 1.0),
        (lane(2, 0, out_port(1, 2)), f64::MINUS_3_DB),
        (lane(2, 0, out_port(1, 4)), f64::MINUS_3_DB),
        (lane(2, 1, out_port(1, 1)), 1.0),
        (lane(2, 1, out_port(1, 2)), f64::MINUS_3_DB),
        (lane(2, 1, out_port(1, 5)), f64::MINUS_3_DB),
    ];
    assert_eq!(weights, expect);

    let blocks = 6;
    let got = rig.render_both(blocks);
    let ch6: Vec<Vec<f32>> = (0..6).map(|c| main_input(c, blocks)).collect();
    let side = |front: usize, surround: usize| -> Vec<u32> {
        (0..ch6[0].len())
            .map(|i| {
                // The unity lane is a plain addend, the others weighted.
                weighted_fold(
                    &[
                        (1.0, &ch6[front]),
                        (f64::MINUS_3_DB, &ch6[2]),
                        (f64::MINUS_3_DB, &ch6[surround]),
                    ],
                    i,
                )
                .to_bits()
            })
            .collect()
    };
    assert_eq!(bits(&got), [side(0, 4), side(1, 5)]);
}

/// Mono into stereo is a copy of the one channel to both sides at unity: two
/// plain edges, no weighted lane anywhere in the plan.
#[test]
fn mono_into_stereo_copies_to_both_sides() {
    let rig = fold_rig(1, 2);
    let lowering = rig.lowering().unwrap();
    assert_eq!(
        lowering.lanes.keys().copied().collect::<Vec<_>>(),
        [lane(2, 0, out_port(1, 0)), lane(2, 1, out_port(1, 0)),]
    );
    assert!(lowering.lanes.values().all(|w| w.get() == 1.0));
    assert!(
        lowering.spec.gains.is_empty(),
        "unity lanes are plain edges"
    );
    assert_eq!(weighted_ops(&rig.plan()), 0);

    let blocks = 4;
    let got = rig.render_both(blocks);
    let x = common::bits_of(&main_input(0, blocks));
    assert_eq!(bits(&got), [x.clone(), x]);
}

/// 7.1 into stereo, read out as the matrix: the lowering's lane weight from
/// source channel `k` into destination channel `o` is the fold's entry, with
/// a missing lane a zero. `Lo` takes FL and, at -3 dB, C, Ls and Lb; `Ro` the
/// mirror; the LFE neither. (This is what `DownmixNode`'s unit-pulse test
/// pinned, now through the bus edge it was deleted for.)
#[test]
fn seven_one_into_stereo_reads_out_the_matrix() {
    let m = f64::MINUS_3_DB;
    let want = [
        [1.0, 0.0, m, 0.0, m, 0.0, m, 0.0],
        [0.0, 1.0, m, 0.0, 0.0, m, 0.0, m],
    ];
    let lowering = fold_rig(8, 2).lowering().unwrap();
    for (o, row) in want.iter().enumerate() {
        for (k, &entry) in row.iter().enumerate() {
            let got = lowering
                .lanes
                .get(&lane(2, o as u16, out_port(1, k as u16)))
                .map_or(0.0, |w| w.get());
            assert_eq!(got, entry, "destination {o}, source {k}");
        }
    }
}

/// Widening zero-fills: stereo into 5.1 passes the harness through at unity and
/// leaves the four new channels silent; nothing invents a centre (placement
/// is a panner's, put there on purpose). A silent destination channel has no
/// lane at all.
#[test]
fn widening_zero_fills_the_new_channels() {
    let rig = fold_rig(2, 6);
    let lowering = rig.lowering().unwrap();
    assert_eq!(
        lowering.lanes.keys().copied().collect::<Vec<_>>(),
        [lane(2, 0, out_port(1, 0)), lane(2, 1, out_port(1, 1))]
    );
    let blocks = 4;
    let got = rig.render_both(blocks);
    let (l, r) = (main_input(0, blocks), main_input(1, blocks));
    assert_eq!(bits(&got[..2]), [bits_of(&l), bits_of(&r)]);
    assert!(l.iter().any(|&x| x != 0.0), "not a vacuous test");
    for (c, channel) in got.iter().enumerate().skip(2) {
        assert!(channel.iter().all(|&x| x.to_bits() == 0), "channel {c}");
    }
}

// ---------------------------------------------------------------------------
// The identity: plain edges, the hand-wired plan.
// ---------------------------------------------------------------------------

/// Equal topologies lower to plain per-channel edges, and the plan is the
/// hand-wired graph's, op for op (the plans are compared, not renders).
#[test]
fn a_same_topology_bus_edge_is_the_hand_wired_plan() {
    let mut bus = Rig::new(2);
    bus.add(1, source(2, smpte(2)));
    bus.feed_main_inputs(1, 2);
    bus.add(2, sink(2, smpte(2)));
    bus.spec.connect_bus(from(1, 0), bus_ref(2, 0));
    bus.output_all(2, 2);

    let mut wired = bus.clone();
    wired.spec.bus_edges.clear();
    for c in 0..2 {
        wired
            .spec
            .topology
            .connect(at(2, c), Edge::Direct(out_port(1, c)));
    }

    let lowering = bus.lowering().unwrap();
    assert_eq!(lowering.spec.topology, wired.spec.topology);
    assert!(lowering.spec.gains.is_empty());
    assert!(lowering.spec.bus_edges.is_empty());
    assert_eq!(bus.plan(), wired.plan());
    assert_eq!(weighted_ops(&bus.plan()), 0);
}

// ---------------------------------------------------------------------------
// A fold beside an ordinary source.
// ---------------------------------------------------------------------------

/// A bus edge and an ordinary source on the same input channel sum both, in
/// source order (the bus edge's source node sorts first here).
#[test]
fn a_bus_edge_sums_with_a_plain_source_on_the_same_channel() {
    let mut rig = fold_rig(2, 1);
    rig.add(
        3,
        Kind::Const {
            value: 0.25,
            width: 1,
        },
    );
    rig.spec
        .topology
        .connect(at(2, 0), Edge::Direct(out_port(3, 0)));
    let blocks = 6;
    let got = rig.render_both(blocks);
    let (l, r) = (main_input(0, blocks), main_input(1, blocks));
    let expected: Vec<u32> = (0..l.len())
        .map(|i| {
            let fold = weighted_fold(&[(0.5, &l), (0.5, &r)], i);
            (fold + 0.25).to_bits()
        })
        .collect();
    assert_eq!(bits(&got), [expected]);
}

// ---------------------------------------------------------------------------
// Refusals.
// ---------------------------------------------------------------------------

fn editor(kinds: &[(u64, Kind)], inputs: usize) -> (Editor, tutti_graph::Executor) {
    let (mut ed, exec) = Editor::new(prepare(BLOCK));
    for (n, kind) in kinds {
        ed.insert(key(*n), "test", Unforkable(TestNode::new(kind.clone())));
    }
    ed.resize_inputs(ChannelLayout::from_count(inputs as u16));
    (ed, exec)
}

/// A bus edge whose topologies cannot be folded is refused at the call, with
/// the fold's own reason, and nothing is stored: unassigned channels meet
/// another bus only at its width, as a relabelling (`Unassigned`), whether that
/// bus is unassigned or named.
#[test]
fn an_unfoldable_bus_edge_is_refused_at_the_call_and_stores_nothing() {
    let (mut ed, _exec) = editor(
        &[
            (1, source(3, unassigned(3))),
            (2, sink(2, unassigned(2))),
            (3, sink(2, smpte(2))),
        ],
        0,
    );
    let refused = ed.connect_bus(from(1, 0), bus_ref(2, 0)).unwrap_err();
    assert!(
        matches!(
            refused,
            BusError::Fold {
                error: FoldError::Unassigned { .. },
                ..
            }
        ),
        "{refused:?}"
    );
    let refused = ed.connect_bus(from(1, 0), bus_ref(3, 0)).unwrap_err();
    assert_eq!(
        refused,
        BusError::Fold {
            from: from(1, 0),
            to: bus_ref(3, 0),
            error: FoldError::Unassigned {
                src: ch(3),
                dst: ch(2)
            }
        }
    );
    assert!(ed.spec().bus_edges.is_empty(), "nothing is stored");
}

/// The main input is an unassigned bus: with no main input at all there is
/// nothing to read (`Empty`), and one wider than a bus is refused by name.
#[test]
fn the_main_input_is_an_unassigned_bus() {
    let (mut ed, _exec) = editor(&[(1, sink(2, unassigned(2)))], 0);
    let refused = ed
        .connect_bus(BusOutputPort::MainInput, bus_ref(1, 0))
        .unwrap_err();
    assert!(
        matches!(
            refused,
            BusError::Fold {
                error: FoldError::Buffer(BufferError::ZeroWidth),
                ..
            }
        ),
        "{refused:?}"
    );
    // Unassigned(2) into unassigned(2): the same width folds.
    ed.resize_inputs(ch(2));
    ed.connect_bus(BusOutputPort::MainInput, bus_ref(1, 0))
        .unwrap();
    // Wider than a bus holds.
    ed.resize_inputs(ch(17));
    ed.disconnect_bus(BusOutputPort::MainInput, bus_ref(1, 0));
    let refused = ed
        .connect_bus(BusOutputPort::MainInput, bus_ref(1, 0))
        .unwrap_err();
    assert_eq!(refused, BusError::MainInputTooWide { width: 17 });
}

/// A node or a bus that does not exist, and a bus asked for on the wrong side,
/// are named; a source names an **output** bus and a sink an **input** bus.
#[test]
fn a_missing_node_a_missing_bus_and_a_wrong_side_are_named() {
    // Node 1: one input bus, two output buses. Node 2: two input buses, one
    // output.
    let two_out = bused(
        Kind::Gain {
            gain: 1.0,
            width: 4,
        },
        &[unassigned(4)],
        &[smpte(2), smpte(2)],
    );
    let two_in = bused(
        Kind::Thru { width: 4 },
        &[smpte(2), smpte(2)],
        &[unassigned(4)],
    );
    let (mut ed, _exec) = editor(&[(1, two_out), (2, two_in)], 0);

    assert_eq!(
        ed.connect_bus(from(9, 0), bus_ref(2, 0)),
        Err(BusError::NoSuchNode { node: key(9) })
    );
    assert_eq!(
        ed.connect_bus(from(1, 0), bus_ref(9, 0)),
        Err(BusError::NoSuchNode { node: key(9) })
    );
    // Node 1 has two output buses and one input bus: bus 1 as a *sink* is the
    // wrong side.
    assert_eq!(
        ed.connect_bus(from(2, 0), bus_ref(1, 1)),
        Err(BusError::NoSuchBus {
            bus: bus_ref(1, 1),
            side: BusSide::Input
        })
    );
    // Node 2 has two input buses and one output bus: bus 1 as a *source* is
    // the wrong side.
    assert_eq!(
        ed.connect_bus(from(2, 1), bus_ref(1, 0)),
        Err(BusError::NoSuchBus {
            bus: bus_ref(2, 1),
            side: BusSide::Output
        })
    );
    assert!(ed.spec().bus_edges.is_empty());
    // And the buses that do exist connect: node 1's second output bus into
    // node 2's second input bus.
    ed.connect_bus(from(1, 1), bus_ref(2, 1)).unwrap();
    let lanes = ed.lowered().unwrap().lanes;
    assert_eq!(
        lanes.keys().copied().collect::<Vec<_>>(),
        [lane(2, 2, out_port(1, 2)), lane(2, 3, out_port(1, 3)),],
        "a bus is the run of ports after the earlier buses"
    );
}

/// A lane that lands on an edge the spec already has is refused, whichever
/// came first: at the call when the plain edge is there, at the commit when it
/// came after (the commit says `CompileError::Bus`).
#[test]
fn a_lane_on_a_plain_edge_is_refused() {
    let kinds = [(1, source(2, smpte(2))), (2, sink(2, smpte(2)))];
    let (mut ed, mut exec) = editor(&kinds, 2);
    ed.connect_edge(EdgeId::into_port(at(2, 0), Edge::Direct(out_port(1, 0))))
        .unwrap();
    let id = lane(2, 0, out_port(1, 0));
    assert_eq!(
        ed.connect_bus(from(1, 0), bus_ref(2, 0)),
        Err(BusError::Overlaps { id })
    );
    assert!(ed.spec().bus_edges.is_empty());

    // The other way round: the bus edge first, then the plain edge.
    let (mut ed, _exec2) = editor(&kinds, 2);
    ed.connect_bus(from(1, 0), bus_ref(2, 0)).unwrap();
    ed.connect_edge(EdgeId::into_port(at(2, 0), Edge::Direct(out_port(1, 0))))
        .unwrap();
    assert_eq!(
        ed.commit(),
        Err(CommitError::Compile(CompileError::Bus(
            BusError::Overlaps { id }
        )))
    );
    exec.apply_pending();
}

/// A node replaced by one whose bus no longer folds fails the commit with the
/// bus error, never a silent drop; the plan sent last stays.
#[test]
fn a_replaced_node_whose_bus_no_longer_folds_fails_the_commit() {
    let (mut ed, mut exec) = editor(&[(1, source(2, smpte(2))), (2, sink(2, smpte(2)))], 2);
    ed.connect_bus(from(1, 0), bus_ref(2, 0)).unwrap();
    ed.commit().expect("commits");
    exec.apply_pending();
    ed.collect();
    // A source of three unassigned channels: no place in a named stereo bus.
    ed.insert(
        key(1),
        "test",
        Unforkable(TestNode::new(source(3, unassigned(3)))),
    );
    let refused = ed.commit().unwrap_err();
    assert!(
        matches!(
            refused,
            CommitError::Compile(CompileError::Bus(BusError::Fold { .. }))
        ),
        "{refused:?}"
    );
}

/// A bus edge's lanes carry the fold's weights and no gain of the author's:
/// `set_edge_gain` refuses a lane by name, a hand-written entry at a lane's
/// edge fails the lowering, and the lane's cell is nobody's knob.
#[test]
fn a_bus_lane_takes_no_gain_of_the_authors() {
    let (mut ed, mut exec) = editor(&[(1, source(2, smpte(2))), (2, sink(1, smpte(1)))], 2);
    ed.connect_bus(from(1, 0), bus_ref(2, 0)).unwrap();
    let id = lane(2, 0, out_port(1, 0));
    assert_eq!(
        ed.set_edge_gain(id, Gain::new(0.25)),
        Err(EdgeGainError::BusLane { id })
    );
    ed.commit().expect("commits");
    exec.apply_pending();
    ed.collect();
    assert_eq!(
        ed.set_edge_gain(id, Gain::new(0.25)),
        Err(EdgeGainError::BusLane { id })
    );
    assert!(ed.edge_gain_cell(id).is_none(), "no knob on a bus lane");
    assert!(ed.spec().gains.is_empty(), "the author's spec has no entry");
    // An edge that is neither the spec's nor a lane is still a plain miss.
    let none = lane(2, 0, out_port(7, 0));
    assert_eq!(
        ed.set_edge_gain(none, Gain::new(0.25)),
        Err(EdgeGainError::NoSuchEdge { id: none })
    );
    // A hand-written entry at a lane's edge is the author's weight where the
    // fold's goes.
    let mut written = ed.spec().clone();
    written.set_edge_gain(id, EdgeGain::default());
    assert_eq!(
        written.lowered(ed.shapes()).unwrap_err(),
        BusError::GainOnLane { id }
    );
}

// ---------------------------------------------------------------------------
// The lowering is a pure function.
// ---------------------------------------------------------------------------

/// The same inputs lower to the same edges and weights, however the bus edges
/// were declared: sources listed in either order, and the lowering run twice.
#[test]
fn the_lowering_is_a_pure_function_of_the_spec() {
    let build = |order: &[u64]| {
        let mut rig = Rig::new(2);
        rig.add(1, source(2, smpte(2)));
        rig.add(3, source(2, smpte(2)));
        rig.add(2, sink(1, smpte(1)));
        for &n in order {
            rig.spec.connect_bus(from(n, 0), bus_ref(2, 0));
        }
        rig
    };
    let (a, b) = (build(&[1, 3]), build(&[3, 1]));
    assert_eq!(a.spec.bus_edges, b.spec.bus_edges, "a set, in source order");
    let first = a.lowering().unwrap();
    assert_eq!(first, a.lowering().unwrap());
    assert_eq!(first, b.lowering().unwrap());
    // Four lanes: two source channels from each of two nodes.
    assert_eq!(first.lanes.len(), 4);
}

// ---------------------------------------------------------------------------
// The editor's commit, end to end.
// ---------------------------------------------------------------------------

fn render_block(
    exec: &mut tutti_graph::Executor,
    inputs: &[Vec<f32>],
    outs: usize,
) -> Vec<Vec<f32>> {
    let frames = inputs[0].len();
    let ins: Vec<&[f32]> = inputs.iter().map(Vec::as_slice).collect();
    let mut bufs = vec![vec![0.0f32; frames]; outs];
    let mut refs: Vec<&mut [f32]> = bufs.iter_mut().map(Vec::as_mut_slice).collect();
    exec.process(frames, &TransportPosition::default(), &ins, &mut refs);
    bufs
}

/// The editor commits a bus edge as its lanes, and removing it removes the
/// lanes and their weights, not the author's own edges: the render is the fold
/// while it is connected and the author's lane alone after.
#[test]
fn connecting_and_removing_a_bus_edge_round_trips_through_the_editor() {
    let (mut ed, mut exec) = editor(
        &[
            (1, source(2, smpte(2))),
            (2, sink(1, smpte(1))),
            (
                3,
                Kind::Const {
                    value: 0.5,
                    width: 1,
                },
            ),
        ],
        2,
    );
    for c in 0..2u16 {
        ed.connect_edge(EdgeId::into_port(
            at(1, c),
            Edge::Direct(PortSource::MainInput(c)),
        ))
        .unwrap();
    }
    ed.wire_declared_outputs(vec![out_port(2, 0)]).unwrap();
    // The author's own lane: the constant into the sink at a weight of 0.25.
    let own = lane(2, 0, out_port(3, 0));
    ed.connect_edge(EdgeId::into_port(at(2, 0), Edge::Direct(out_port(3, 0))))
        .unwrap();
    ed.set_edge_gain(own, Gain::new(0.25))
        .expect("the author's edge");

    ed.connect_bus(from(1, 0), bus_ref(2, 0)).unwrap();
    ed.commit().expect("commits");
    exec.apply_pending();
    ed.collect();

    let x: Vec<f32> = input_signal(0, BLOCK);
    let inputs = vec![x.clone(), x.iter().map(|v| v * 0.5).collect()];
    let got = render_block(&mut exec, &inputs, 1);
    let expected: Vec<u32> = (0..BLOCK)
        .map(|i| {
            // PortSource order: the source node 1's lanes, then node 3's.
            let fold = weighted_fold(&[(0.5, &inputs[0]), (0.5, &inputs[1])], i);
            (fold + 0.25 * 0.5).to_bits()
        })
        .collect();
    assert_eq!(bits(&got), [expected]);

    // Removal: the lanes and their weights go, the author's stay.
    assert!(ed.disconnect_bus(from(1, 0), bus_ref(2, 0)));
    assert!(
        !ed.disconnect_bus(from(1, 0), bus_ref(2, 0)),
        "already gone"
    );
    assert!(ed.lowered().unwrap().lanes.is_empty());
    ed.commit().expect("commits");
    exec.apply_pending();
    ed.collect();
    assert!(ed.spec().has_edge(own));
    assert!(ed.spec().gains.contains_key(&own));
    let got = render_block(&mut exec, &inputs, 1);
    // The weighted lane ramps from the weight the plan before gave it only
    // when the lane is kept; a lane the new plan has starts at its value.
    let alone: Vec<u32> = (0..BLOCK).map(|_| (0.25f32 * 0.5).to_bits()).collect();
    assert_eq!(bits(&got), [alone]);
}

/// Removing a node removes the bus edges that touch it, as it removes its
/// edges; a stale bus edge would fail every later commit.
#[test]
fn removing_a_node_removes_its_bus_edges() {
    let (mut ed, mut exec) = editor(
        &[
            (1, source(2, smpte(2))),
            (2, sink(1, smpte(1))),
            (3, source(2, smpte(2))),
        ],
        0,
    );
    ed.connect_bus(from(1, 0), bus_ref(2, 0)).unwrap();
    ed.connect_bus(from(3, 0), bus_ref(2, 0)).unwrap();
    ed.remove(key(1));
    assert_eq!(
        ed.spec().bus_edges[&bus_ref(2, 0)],
        [feed(from(3, 0), BusFold::Speakers)]
    );
    ed.remove(key(2));
    assert!(ed.spec().bus_edges.is_empty());
    ed.commit().expect("commits");
    exec.apply_pending();
}

// ---------------------------------------------------------------------------
// PDC.
// ---------------------------------------------------------------------------

fn latent(n: usize, latency: usize, out: Bus) -> Kind {
    bused(
        Kind::Spec {
            behaviour: common::SpecBehaviour::Gain(1.0),
            ins: n,
            outs: n,
            latency,
            tail: Tail::None,
        },
        &[unassigned(n)],
        &[out],
    )
}

fn delays(plan: &Plan) -> BTreeMap<AudioDelayKey, Samples> {
    assert!(plan.event_delays().is_empty(), "no event is delayed");
    plan.audio_delays().iter().map(|d| (d.key, d.len)).collect()
}

/// A bus edge's sources align like any edges, lane by lane: a stereo source of
/// 4 frames of latency and a second of 9 into one mono bus, and an ordinary
/// source of none, are all brought to 9: each lane of the first by 5 (a ring
/// per `(sink port, source)`), the ordinary one by 9, the latest by none.
#[test]
fn a_bus_edges_lanes_align_like_any_edges() {
    let mut rig = Rig::new(2);
    rig.add(1, latent(2, 4, smpte(2)));
    rig.feed_main_inputs(1, 2);
    rig.add(4, latent(2, 9, smpte(2)));
    rig.feed_main_inputs(4, 2);
    rig.add(
        3,
        Kind::Const {
            value: 0.25,
            width: 1,
        },
    );
    rig.add(2, sink(1, smpte(1)));
    rig.spec.connect_bus(from(1, 0), bus_ref(2, 0));
    rig.spec.connect_bus(from(4, 0), bus_ref(2, 0));
    rig.spec
        .topology
        .connect(at(2, 0), Edge::Direct(out_port(3, 0)));
    rig.output_all(2, 1);
    let got = delays(&rig.plan());
    let ring = |from: PortSource| AudioDelayKey::Edge { at: at(2, 0), from };
    let expected = BTreeMap::from([
        (ring(out_port(1, 0)), Samples::new(5)),
        (ring(out_port(1, 1)), Samples::new(5)),
        (ring(out_port(3, 0)), Samples::new(9)),
    ]);
    // Node 1 declares 4 frames and node 4 declares 9: a lane of node 1 is
    // 5 frames early.
    assert_eq!(got, expected);
    // The lowered spec is what the latency fold reads, too.
    let lowered = rig.lowering().unwrap().spec;
    assert_eq!(
        tutti_graph::latency_plan(&lowered, SampleRate::SR_48K).total(),
        Samples::new(9),
    );
    let unlowered = tutti_graph::latency_plan(&rig.spec, SampleRate::SR_48K);
    assert_ne!(
        unlowered,
        tutti_graph::latency_plan(&lowered, SampleRate::SR_48K)
    );
}

// ---------------------------------------------------------------------------
// Forks.
// ---------------------------------------------------------------------------

/// A fork of a graph with a bus edge is the lowered graph: the bus edge's
/// lanes are edges and its weights gains in the fork, and the fork renders the
/// fold (the fork is reachability over the lanes, too: the source is forked).
#[test]
fn a_fork_of_a_bus_edge_renders_the_fold() {
    use tutti_graph::{ForkTarget, Renderer};
    use tutti_graph_node::{Cx, ForkByClone, Io, Shape, Status};

    #[derive(Clone)]
    struct Stereo;
    impl Node for Stereo {
        fn shape(&self) -> Shape {
            Shape::buses(tutti_graph_node::Buses::NONE, buses(&[smpte(2)]))
        }
        fn prepare(&mut self, _: &tutti_graph_node::Prepare) {}
        fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
            io.output(0)[0] = 0.25;
            io.output(1)[0] = 0.75;
            Status::Constant
        }
        fn reset(&mut self) {}
    }
    #[derive(Clone)]
    struct Mono;
    impl Node for Mono {
        fn shape(&self) -> Shape {
            Shape::buses(
                buses(&[smpte(1)]),
                tutti_graph_node::Buses::unassigned(ChannelLayout::MONO),
            )
        }
        fn prepare(&mut self, _: &tutti_graph_node::Prepare) {}
        fn process(&mut self, _: &Cx<'_>, _: Io<'_>) -> Status {
            Status::Bypass
        }
        fn reset(&mut self) {}
    }

    let (mut ed, exec) = Editor::new(prepare(BLOCK));
    ed.insert(key(1), "stereo", ForkByClone(Stereo));
    ed.insert(key(2), "mono", ForkByClone(Mono));
    ed.connect_bus(from(1, 0), bus_ref(2, 0)).unwrap();
    ed.wire_declared_outputs(vec![out_port(2, 0)]).unwrap();
    ed.commit().expect("commits");
    let (fork_ed, fork_exec) = ed
        .fork(ForkTarget::MainOutput, prepare(BLOCK))
        .expect("forkable");
    let got = Renderer::new(fork_ed, fork_exec).render(2 * BLOCK);
    assert_eq!(got.len(), 1);
    let want = (0.0f32 + 0.5 * 0.25) + 0.5 * 0.75;
    assert!(got[0].iter().all(|&x| x == want), "{:?}", &got[0][..4]);
    drop((ed, exec));
}

// ---------------------------------------------------------------------------
// The main output as a bus sink.
// ---------------------------------------------------------------------------

fn main_output_lane(channel: u16, from: PortSource) -> EdgeId {
    EdgeId::into_output(channel, from)
}

/// `src` channels of SMPTE main input through a source node (key 1) into a
/// declared main output of `dst` SMPTE channels by one bus edge, and nothing else:
/// the outputs are the main output's width and no ordinary source feeds them.
fn main_output_rig(src: usize, dst: usize) -> Rig {
    let mut rig = Rig::new(src);
    rig.add(1, source(src, smpte(src)));
    rig.feed_main_inputs(1, src);
    rig.spec.main_output = ChannelSet::from(smpte(dst).topology);
    rig.spec.topology.outputs = vec![Vec::new(); dst];
    assert!(rig.spec.connect_bus_to_main_output(from(1, 0)));
    rig
}

/// 5.1 into a declared stereo main output is the fold's ITU table on the output
/// channels: each side takes its front, the centre at -3 dB and its
/// surround at -3 dB, the LFE dropped, as lanes of the outputs' sums in
/// source-port order; one-participant and parallel agree.
#[test]
fn five_one_into_a_stereo_main_output_follows_the_itu_rows() {
    let rig = main_output_rig(6, 2);
    let lowering = rig.lowering().unwrap();
    let weights: Vec<(EdgeId, f64)> = lowering
        .lanes
        .iter()
        .map(|(&id, w)| (id, w.get()))
        .collect();
    let expect = [
        (main_output_lane(0, out_port(1, 0)), 1.0),
        (main_output_lane(0, out_port(1, 2)), f64::MINUS_3_DB),
        (main_output_lane(0, out_port(1, 4)), f64::MINUS_3_DB),
        (main_output_lane(1, out_port(1, 1)), 1.0),
        (main_output_lane(1, out_port(1, 2)), f64::MINUS_3_DB),
        (main_output_lane(1, out_port(1, 5)), f64::MINUS_3_DB),
    ];
    assert_eq!(weights, expect);
    assert!(lowering.spec.main_output_sources.is_empty() && lowering.spec.bus_edges.is_empty());

    let blocks = 6;
    let got = rig.render_both(blocks);
    let ch6: Vec<Vec<f32>> = (0..6).map(|c| main_input(c, blocks)).collect();
    let side = |front: usize, surround: usize| -> Vec<u32> {
        (0..ch6[0].len())
            .map(|i| {
                weighted_fold(
                    &[
                        (1.0, &ch6[front]),
                        (f64::MINUS_3_DB, &ch6[2]),
                        (f64::MINUS_3_DB, &ch6[surround]),
                    ],
                    i,
                )
                .to_bits()
            })
            .collect()
    };
    assert_eq!(bits(&got), [side(0, 4), side(1, 5)]);
}

/// A main output edge between equal topologies lowers to plain output sources, and
/// the plan is the hand-wired graph's (the plans are compared, not renders).
#[test]
fn a_same_topology_main_output_edge_is_the_hand_wired_plan() {
    let bus = main_output_rig(2, 2);
    let mut wired = bus.clone();
    wired.spec.main_output_sources.clear();
    wired.output_all(1, 2);

    let lowering = bus.lowering().unwrap();
    assert_eq!(lowering.spec.topology, wired.spec.topology);
    assert!(lowering.spec.gains.is_empty());
    assert_eq!(bus.plan(), wired.plan());
    assert_eq!(weighted_ops(&bus.plan()), 0);
}

/// A bus edge that cannot fold to the declared main output is refused at the
/// call with `MainOutputFold`, storing nothing and moving no revision.
#[test]
fn a_bus_edge_that_cannot_fold_to_the_main_output_is_refused_and_stores_nothing() {
    // Three unassigned channels have no place in a named stereo.
    let (mut ed, _exec) = editor(&[(1, source(3, unassigned(3)))], 3);
    ed.declare_main_output(
        ChannelSet::from(smpte(2).topology),
        ed.spec().main_output_id.next(),
    )
    .unwrap();
    declare_outputs(&mut ed, tutti_buffers::ChannelLayout::clamped(2));
    let before = ed.revision();
    assert!(matches!(
        ed.connect_bus_to_main_output(from(1, 0)),
        Err(BusError::MainOutputFold {
            error: FoldError::Unplaced { .. } | FoldError::Unassigned { .. },
            ..
        })
    ));
    assert!(ed.spec().main_output_sources.is_empty());
    assert_eq!(ed.revision(), before);
}

/// A main output wider than a topology holds has no speakers: a bus edge into
/// it is read by index, channel `k` of the bus on output `k` at unity, and the
/// outputs past the bus stay silent.
#[test]
fn a_bus_edge_into_a_main_output_past_the_topology_cap_goes_by_index() {
    let (mut ed, _exec) = editor(&[(1, source(6, smpte(6)))], 0);
    let wide = ChannelSet::default_for(ChannelLayout::from_count(20));
    assert!(wide.topology().is_none());
    ed.declare_main_output(wide, ed.spec().main_output_id.next())
        .unwrap();
    ed.connect_bus_to_main_output(from(1, 0)).unwrap();
    let lowering = ed.lowered().unwrap();
    let outputs = &lowering.spec.topology.outputs;
    assert_eq!(outputs.len(), 20);
    for (c, sources) in outputs.iter().enumerate() {
        let want = if c < 6 {
            vec![out_port(1, c as u16)]
        } else {
            vec![]
        };
        assert_eq!(*sources, want, "output {c}");
    }
    assert!(lowering.spec.gains.is_empty(), "every lane is at unity");
}

/// A main output lane on an output channel an ordinary source already feeds is
/// refused, whichever came first: at the call when the ordinary source is
/// there, at the commit when it came after.
#[test]
fn a_main_output_lane_on_an_ordinary_output_source_is_refused() {
    let (mut ed, _exec) = editor(&[(1, source(2, smpte(2)))], 2);
    ed.declare_main_output(
        ChannelSet::from(smpte(2).topology),
        ed.spec().main_output_id.next(),
    )
    .unwrap();
    declare_outputs(&mut ed, tutti_buffers::ChannelLayout::clamped(2));
    feed_output(&mut ed, 0, [out_port(1, 0)]);
    let lane = main_output_lane(0, out_port(1, 0));
    assert_eq!(
        ed.connect_bus_to_main_output(from(1, 0)),
        Err(BusError::Overlaps { id: lane })
    );
    assert!(ed.spec().main_output_sources.is_empty());

    // The other order: the ordinary source arrives after the main output edge.
    ed.wire_outputs([None, None]).unwrap();
    ed.connect_bus_to_main_output(from(1, 0)).unwrap();
    feed_output(&mut ed, 0, [out_port(1, 0)]);
    let refused = ed.commit().unwrap_err();
    assert!(
        matches!(
            refused,
            CommitError::Compile(CompileError::Bus(BusError::Overlaps { id })) if id == lane
        ),
        "{refused:?}"
    );
}

/// A main output re-declared to a topology the edge no longer folds to fails the
/// commit with the bus error, never a silent drop; declared back, it
/// commits. The plan sent last stays in between.
#[test]
fn a_redeclared_main_output_that_no_longer_folds_fails_the_commit() {
    let (mut ed, mut exec) = editor(&[(1, source(2, smpte(2)))], 2);
    for c in 0..2u16 {
        ed.connect_edge(EdgeId::into_port(
            at(1, c),
            Edge::Direct(PortSource::MainInput(c)),
        ))
        .unwrap();
    }
    ed.declare_main_output(
        ChannelSet::from(smpte(2).topology),
        ed.spec().main_output_id.next(),
    )
    .unwrap();
    declare_outputs(&mut ed, tutti_buffers::ChannelLayout::clamped(2));
    ed.connect_bus_to_main_output(from(1, 0)).unwrap();
    ed.commit().expect("commits");
    exec.apply_pending();
    ed.collect();

    // Named stereo has no place in one unassigned channel.
    ed.declare_main_output(
        ChannelSet::from(unassigned(1).topology),
        ed.spec().main_output_id.next(),
    )
    .unwrap();
    let refused = ed.commit().unwrap_err();
    assert!(
        matches!(
            refused,
            CommitError::Compile(CompileError::Bus(BusError::MainOutputFold { .. }))
        ),
        "{refused:?}"
    );
    // A main output with no channels has nothing to fold to.
    ed.declare_main_output(
        ChannelSet::unassigned(ChannelLayout::EMPTY),
        ed.spec().main_output_id.next(),
    )
    .unwrap();
    let refused = ed.commit().unwrap_err();
    assert!(
        matches!(
            refused,
            CommitError::Compile(CompileError::Bus(BusError::MainOutputFold { .. }))
        ),
        "{refused:?}"
    );
    // A re-declaration it folds to re-lowers: stereo to mono is 0.5 L + 0.5 R.
    ed.declare_main_output(
        ChannelSet::from(smpte(1).topology),
        ed.spec().main_output_id.next(),
    )
    .unwrap();
    declare_outputs(&mut ed, tutti_buffers::ChannelLayout::clamped(1));
    ed.commit().expect("commits");
    exec.apply_pending();
    ed.collect();
    let x = input_signal(0, BLOCK);
    let inputs = vec![x.clone(), x.iter().map(|v| v * 0.5).collect()];
    let got = render_block(&mut exec, &inputs, 1);
    let expected: Vec<u32> = (0..BLOCK)
        .map(|i| weighted_fold(&[(0.5, &inputs[0]), (0.5, &inputs[1])], i).to_bits())
        .collect();
    assert_eq!(bits(&got), [expected]);
}

/// Connecting and removing a main output edge round trips through the editor (the
/// disconnect reports whether it was there), and removing a node drops its
/// main output bus edges, as it drops its other bus edges; a stale one would fail
/// every later commit.
#[test]
fn main_output_edges_connect_disconnect_and_go_with_their_node() {
    let (mut ed, mut exec) = editor(&[(1, source(2, smpte(2))), (3, source(2, smpte(2)))], 0);
    ed.declare_main_output(
        ChannelSet::from(smpte(2).topology),
        ed.spec().main_output_id.next(),
    )
    .unwrap();
    declare_outputs(&mut ed, tutti_buffers::ChannelLayout::clamped(2));
    ed.connect_bus_to_main_output(from(3, 0)).unwrap();
    ed.connect_bus_to_main_output(from(1, 0)).unwrap();
    ed.connect_bus_to_main_output(from(1, 0)).unwrap();
    assert_eq!(
        ed.spec().main_output_sources,
        [
            feed(from(1, 0), BusFold::Speakers),
            feed(from(3, 0), BusFold::Speakers)
        ],
        "source order, once"
    );
    assert!(ed.disconnect_bus_from_main_output(from(3, 0)));
    assert!(!ed.disconnect_bus_from_main_output(from(3, 0)));
    ed.connect_bus_to_main_output(from(3, 0)).unwrap();
    ed.remove(key(1));
    assert_eq!(
        ed.spec().main_output_sources,
        [feed(from(3, 0), BusFold::Speakers)]
    );
    ed.commit().expect("commits");
    exec.apply_pending();
}

/// A fork of a graph with a bus edge into the main output is the lowered graph: the
/// source is forked (reachability over the main output lanes) and the fork renders
/// the fold on the outputs, which is what an export of the main output hears.
#[test]
fn a_fork_of_a_main_output_edge_renders_the_fold() {
    use tutti_graph::{ForkTarget, Renderer};
    use tutti_graph_node::{Cx, ForkByClone, Io, Shape, Status};

    #[derive(Clone)]
    struct Stereo;
    impl Node for Stereo {
        fn shape(&self) -> Shape {
            Shape::buses(tutti_graph_node::Buses::NONE, buses(&[smpte(2)]))
        }
        fn prepare(&mut self, _: &tutti_graph_node::Prepare) {}
        fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
            io.output(0)[0] = 0.25;
            io.output(1)[0] = 0.75;
            Status::Constant
        }
        fn reset(&mut self) {}
    }

    let (mut ed, exec) = Editor::new(prepare(BLOCK));
    ed.insert(key(1), "stereo", ForkByClone(Stereo));
    ed.declare_main_output(
        ChannelSet::from(smpte(1).topology),
        ed.spec().main_output_id.next(),
    )
    .unwrap();
    declare_outputs(&mut ed, tutti_buffers::ChannelLayout::clamped(1));
    ed.connect_bus_to_main_output(from(1, 0)).unwrap();
    ed.commit().expect("commits");
    let (fork_ed, fork_exec) = ed
        .fork(ForkTarget::MainOutput, prepare(BLOCK))
        .expect("forkable");
    let got = Renderer::new(fork_ed, fork_exec).render(2 * BLOCK);
    assert_eq!(got.len(), 1);
    let want = (0.0f32 + 0.5 * 0.25) + 0.5 * 0.75;
    assert!(got[0].iter().all(|&x| x == want), "{:?}", &got[0][..4]);
    drop((ed, exec));
}

/// A repeated bus is its bands in order: a bus edge from band 1 of a stereo
/// split reads the split's ports 2 and 3, and a band past the last is no bus.
#[test]
fn a_bus_edge_reads_the_band_it_names() {
    let stereo = smpte(2);
    let bands = Bus::banded(stereo.topology, BusRole::Main, 2).expect("two bands");
    let mut rig = Rig::new(4);
    rig.add(1, source(4, bands));
    rig.feed_main_inputs(1, 4);
    rig.add(2, sink(2, stereo));
    let band_1 = BusOutputPort::Node(NodeBus::new(key(1), 0).with_band(1));
    assert!(rig.spec.connect_bus(band_1, bus_ref(2, 0)));
    rig.output_all(2, 2);
    let lowering = rig.lowering().unwrap();
    assert_eq!(
        lowering.lanes.keys().copied().collect::<Vec<_>>(),
        [lane(2, 0, out_port(1, 2)), lane(2, 1, out_port(1, 3))]
    );

    let (mut ed, _exec) = editor(&[(1, source(4, bands)), (2, sink(2, stereo))], 4);
    let past = NodeBus::new(key(1), 0).with_band(2);
    assert_eq!(
        ed.connect_bus(BusOutputPort::Node(past), bus_ref(2, 0)),
        Err(BusError::NoSuchBus {
            bus: past,
            side: BusSide::Output
        })
    );
}
