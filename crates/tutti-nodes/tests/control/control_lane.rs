//! `ControlLaneNode` a target's `ControlProgram` evaluated on
//! the play-clock grid and sent as segments, against analytic figures and
//! invariants of the render (never another reference render).
//!
//! The 200-lane
//! one-participant == parallel and no-allocation gates are in
//! `rt_no_alloc_modulation.rs`, beside the gated pool they share.

use tutti_graph::testing::param_in;
use tutti_graph::{
    EdgeId, Editor, EventEdge, EventInputPort, EventOutputPort, Executor, ForkTarget, OutputPort,
    ParamIn, PortSource, testing::declare_outputs, testing::feed_output,
};

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use tutti_buffers::MaxBlock;
use tutti_curve::Exponent;
use tutti_fixtures::cycle_blocks;

use atomic_float::AtomicF64;
use tutti_buffers::ChannelLayout;
use tutti_curve::{Breakpoint, Trajectory};
use tutti_graph_node::{
    Cx, ForkByClone, InEvents, Io, Law, MAX_TRANSPORT_CHANGES, Node, NodeKey, Offset, OutEvents,
    PARAM_EVENTS_PER_ID, ParamEvent, ParamKind, ParamSegment, Prepare, RenderMode, Shape, Status,
    TransportChanges, TransportPosition, control_in, declick_frames,
};
use tutti_modulation::{
    Amount, ControlProgram, ControlProgramBuilder, Curve, DepthBy, InputLayer, Layer, LayerClock,
    LayerId, LfoShape, PeriodPoint, Polarity, RateAnchor, SourceId, Waveform,
};
use tutti_music::{FrameClock, LoopRange};
use tutti_nodes::automation::{
    ControlLaneNode, ForeignLaneConfig, LaneControls, LaneKind, PortLane, UnitLaneConfig,
};
use tutti_rt::ParamCell;
use tutti_units::LineRange;
use tutti_units::{
    Beat, BeatsPerCycle, Bipolar, Bpm, Frame, Hz, Normalized, ParamId, ParamKey, Phase,
    PhaseIncrement, SampleRate, Samples, UnitParam,
};

const RATE: f64 = 48_000.0;
/// 24 000 frames a beat: beat figures land on whole frames.
const TEMPO: Bpm = Bpm::of(120.0);
const FPB: f64 = 24_000.0;
const STEP: usize = tutti_music::CONTROL_GRID.stride() as usize;

// ---------------------------------------------------------------- nodes --

/// Declares `Cutoff` (base 0) and writes the value its port reads, per
/// frame.
#[derive(Clone)]
struct Probe;

impl Node for Probe {
    fn shape(&self) -> Shape {
        Shape::source_unassigned(ChannelLayout::MONO).params(&[UnitParam::Cutoff])
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
        let param = io.param(0);
        match param.narrowed() {
            Some(v) => io.output(0).copy_from_slice(v),
            None => io.output(0).fill(0.0),
        }
        Status::Modified
    }
    fn reset(&mut self) {}
    fn param_base(&self, port: usize) -> Option<f64> {
        (port == 0).then_some(0.0)
    }
}

/// A plugin's view of a lane: takes the segments on its event input as a
/// hosted plugin's delivery does (`ParamSegment::raw_value_after` from each
/// event's frame) and writes, per frame, on output 0 the base plus the
/// offset held to the range; on output 1 a mark on each base segment's
/// frame: 1 for a `Linear` segment, 2 for any other shape; and on outputs 2
/// to 5 the base, the offset and the range's low and high bound as they
/// stand (a range is 0 to 1 until one arrives).
#[derive(Clone)]
struct SegSink {
    last: Option<(ParamSegment, u64)>,
    offset: Option<(ParamSegment, u64)>,
    range: (f64, f64),
    tape: Tape,
}

impl Default for SegSink {
    fn default() -> Self {
        Self {
            last: None,
            offset: None,
            range: (0.0, 1.0),
            tape: Tape::default(),
        }
    }
}

/// What a [`SegSink`] was sent and when: each event's absolute frame and its
/// kind ([`BASE`], [`OFFSET`], [`RANGE`]), kept in atomics so the audio
/// thread records without allocating.
#[derive(Clone)]
struct Tape {
    events: Arc<[AtomicU64; TAPE]>,
    len: Arc<AtomicUsize>,
}

impl Default for Tape {
    fn default() -> Self {
        Self {
            events: Arc::new(std::array::from_fn(|_| AtomicU64::new(0))),
            len: Arc::default(),
        }
    }
}

/// Events a [`Tape`] holds.
const TAPE: usize = 512;
const BASE: u64 = 1;
const OFFSET: u64 = 2;
const RANGE: u64 = 3;

impl Tape {
    fn record(&self, frame: u64, kind: u64) {
        let n = self.len.load(Ordering::Relaxed);
        if let Some(slot) = self.events.get(n) {
            slot.store(frame << 3 | kind, Ordering::Relaxed);
            self.len.store(n + 1, Ordering::Release);
        }
    }

    /// `(frame, kind)` of every event since the last call, in order.
    fn take(&self) -> Vec<(u64, u64)> {
        let n = self.len.swap(0, Ordering::Acquire);
        self.events[..n]
            .iter()
            .map(|e| e.load(Ordering::Relaxed))
            .map(|e| (e >> 3, e & 7))
            .collect()
    }
}

/// Outputs a [`SegSink`] writes.
const SINK_OUTPUTS: u16 = 6;

impl SegSink {
    const SHAPE: Shape =
        Shape::source_unassigned(ChannelLayout::from_count(SINK_OUTPUTS)).events(1, 0);
    const IN: InEvents = Self::SHAPE.event_input(0).expect("declared");
}

impl Node for SegSink {
    fn shape(&self) -> Shape {
        Self::SHAPE
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, cx: &Cx<'_>, mut io: Io<'_>) -> Status {
        let n = io.frames();
        let base = cx.env.frame.get();
        let events = io.events(Self::IN).params();
        let mut k = 0;
        for i in 0..n {
            let mut mark = 0.0f32;
            while let Some(s) = events
                .get(k)
                .filter(|e| e.offset.index() == i)
                .map(|e| e.kind)
            {
                k += 1;
                let at = base + i as u64;
                match s {
                    ParamKind::Segment(s) => {
                        self.last = Some((s, at));
                        mark = if s.shape() == Law::Linear { 1.0 } else { 2.0 };
                        self.tape.record(at, BASE);
                    }
                    ParamKind::Offset(s) => {
                        self.offset = Some((s, at));
                        self.tape.record(at, OFFSET);
                    }
                    ParamKind::Range(_, r) => {
                        self.range = (r.lo().get(), r.hi().get());
                        self.tape.record(at, RANGE);
                    }
                    ParamKind::Ramp(_) => {}
                }
            }
            let held = |piece: Option<(ParamSegment, u64)>| {
                piece.map_or(0.0, |(s, at)| {
                    s.raw_value_after(Samples::new((base + i as u64 - at) as usize))
                })
            };
            let (b, o) = (held(self.last), held(self.offset));
            let sum = if self.last.is_some() {
                (b + o).clamp(self.range.0, self.range.1)
            } else {
                0.0
            };
            io.output(0)[i] = control_in(sum);
            io.output(1)[i] = mark;
            io.output(2)[i] = control_in(b);
            io.output(3)[i] = control_in(o);
            io.output(4)[i] = control_in(self.range.0);
            io.output(5)[i] = control_in(self.range.1);
        }
        Status::Modified
    }
    fn reset(&mut self) {
        self.last = None;
        self.offset = None;
        self.range = (0.0, 1.0);
    }
}

/// A signal source: sends each planned segment, addressed to a foreign id
/// (a lane's input source), on its frame.
#[derive(Clone)]
struct Feed {
    plan: Vec<(u64, ParamSegment)>,
}

impl Feed {
    const SHAPE: Shape = Shape::EMPTY.events(0, 1).param_events();
    const OUT: OutEvents = Self::SHAPE.event_output(0).expect("declared");
}

impl Node for Feed {
    fn shape(&self) -> Shape {
        Self::SHAPE
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, cx: &Cx<'_>, mut io: Io<'_>) -> Status {
        for &(at, seg) in &self.plan {
            if let Some(o) = cx.env.offset_of(Frame::new(at)) {
                io.event_out(Self::OUT)
                    .push_param(ParamEvent::segment(o, seg))
                    .expect("room");
            }
        }
        Status::Modified
    }
    fn reset(&mut self) {}
}

// ---------------------------------------------------------------- rigs ---

fn cutoff(node: u64) -> ParamIn {
    param_in(NodeKey(node), UnitParam::Cutoff)
}

fn out(node: u64, port: u16) -> PortSource {
    PortSource::Node(OutputPort::new(NodeKey(node), port))
}

/// An editor with a probe at each of `probes` (cutoff ranged `range`), its
/// outputs the probes' in order; committed, so the range cells exist.
fn probes(max: usize, probes: &[u64], range: (f64, f64)) -> (Editor, Executor) {
    let (mut ed, exec) = Editor::new(Prepare::new(
        SampleRate::of(RATE),
        MaxBlock::of(Samples::new(max)),
    ));
    for &p in probes {
        ed.insert(NodeKey(p), "probe", ForkByClone(Probe));
        {
            let channel = u16::try_from(ed.spec().topology.outputs.len()).expect("a width");
            declare_outputs(&mut ed, ChannelLayout::from_count(channel + 1));
            ed.connect_edge(EdgeId::into_output(channel, out(p, 0)))
                .unwrap()
        };
    }
    for &p in probes {
        ed.set_param_range(cutoff(p), tutti_graph::testing::line(range.0, range.1))
            .expect("a probe");
    }
    ed.commit().expect("commits");
    (ed, exec)
}

/// A native lane for `probe`'s cutoff: knob `knob` (its own cell, as a
/// node's `Param` cell would be), the port's own range cell.
fn native(
    ed: &Editor,
    probe: u64,
    program: ControlProgram,
    knob: Option<f64>,
) -> ControlLaneNode<PortLane> {
    native_on(ed, probe, program, knob.map(knob_cell))
}

/// A knob cell at `value`, as a node's `Param` cell would be.
fn knob_cell(value: f64) -> ParamCell {
    Arc::new(AtomicF64::new(value)).into()
}

/// [`native`] over the knob cell `knob`, which the caller keeps to write.
fn native_on(
    ed: &Editor,
    probe: u64,
    program: ControlProgram,
    knob: Option<ParamCell>,
) -> ControlLaneNode<PortLane> {
    let mut config = UnitLaneConfig::new(ParamKey::<Hz>::CUTOFF.addr(), program)
        .range(ed.param_range_cell(cutoff(probe)).expect("committed"));
    if let Some(k) = knob {
        config = config.knob(k);
    }
    ControlLaneNode::from(config)
}

/// Inserts `lane` at `key`, wired to `probe`'s cutoff; returns its controls.
fn wire(ed: &mut Editor, key: u64, lane: ControlLaneNode<PortLane>, probe: u64) -> LaneControls {
    let controls = ed.insert(NodeKey(key), "lane", lane).controls;
    ed.connect_param(cutoff(probe), EventOutputPort::new(NodeKey(key), 0))
        .unwrap();
    controls
}

/// Inserts a `SegSink` at `sink` fed by `lane` at `key`, its outputs
/// appended to the graph's.
fn wire_sink<K: LaneKind>(
    ed: &mut Editor,
    key: u64,
    lane: ControlLaneNode<K>,
    sink: u64,
) -> LaneControls {
    wire_taped(ed, key, lane, sink, &Tape::default())
}

/// [`wire_sink`] with its sink recording on `tape`.
fn wire_taped<K: LaneKind>(
    ed: &mut Editor,
    key: u64,
    lane: ControlLaneNode<K>,
    sink: u64,
    tape: &Tape,
) -> LaneControls {
    let controls = ed.insert(NodeKey(key), "lane", lane).controls;
    let sink_node = SegSink {
        tape: tape.clone(),
        ..SegSink::default()
    };
    ed.insert(NodeKey(sink), "sink", ForkByClone(sink_node));
    ed.connect_events(
        EventInputPort::new(NodeKey(sink), 0),
        EventEdge::Direct(EventOutputPort::new(NodeKey(key), 0)),
    )
    .unwrap();
    for port in 0..SINK_OUTPUTS {
        let channel = u16::try_from(ed.spec().topology.outputs.len()).expect("a width");
        feed_output(ed, channel, [out(sink, port)]);
    }
    controls
}

/// One block of `n` frames: every output channel's frames.
fn block(
    ed: &mut Editor,
    exec: &mut Executor,
    t: &TransportPosition,
    ch: &TransportChanges,
    n: usize,
) -> Vec<Vec<f32>> {
    let outs = ed.spec().topology.outputs.len();
    let mut bufs = vec![vec![0.0f32; n]; outs];
    {
        let mut refs: Vec<&mut [f32]> = bufs.iter_mut().map(|b| &mut b[..]).collect();
        exec.process_with_changes(n, t, ch, &[], &mut refs);
    }
    ed.collect();
    bufs
}

/// The host's playhead: a frame clock from beat 0 at `TEMPO`.
struct Host {
    clock: FrameClock,
}

impl Host {
    fn new() -> Self {
        Self {
            clock: FrameClock::new(Beat::new(0.0), TEMPO, SampleRate::of(RATE)),
        }
    }

    fn rolling(&self) -> TransportPosition {
        TransportPosition::counted(true, TEMPO, self.clock.origin(), None)
    }

    /// One rolling block of `n`, appended channel by channel to `all`.
    fn roll(&mut self, ed: &mut Editor, exec: &mut Executor, n: usize, all: &mut Vec<Vec<f32>>) {
        let t = self.rolling();
        let got = block(ed, exec, &t, &TransportChanges::NONE, n);
        append(all, got);
        self.clock.advance(Samples::new(n), None);
    }
}

fn append(all: &mut Vec<Vec<f32>>, got: Vec<Vec<f32>>) {
    all.resize(got.len().max(all.len()), Vec::new());
    for (a, g) in all.iter_mut().zip(got) {
        a.extend(g);
    }
}

/// A ragged block schedule up to `max`, summing to `total`.
fn ragged(total: usize, max: usize) -> Vec<usize> {
    cycle_blocks(
        &[1, max, 7, 64, max - 1, 33, 2, 100].map(|n| n.min(max)),
        total,
    )
}

// ------------------------------------------------------------- programs --

fn amount(depth: f64) -> Amount {
    Amount {
        depth: Bipolar::of(depth),
        polarity: Polarity::Bipolar,
        curve: Law::Linear,
    }
}

fn beats(per_cycle: f64) -> LayerClock {
    LayerClock::Beats {
        per_cycle: BeatsPerCycle::of(per_cycle),
        phase: PhaseIncrement::new(0.0),
    }
}

fn seconds(rate: f64) -> LayerClock {
    LayerClock::Seconds {
        rate: Hz::new(rate),
        phase: PhaseIncrement::new(0.0),
        anchor: None,
    }
}

fn wave(shape: LfoShape) -> Waveform {
    Waveform::Shape { shape, seed: 0 }
}

fn layer(id: u64, clock: LayerClock, wave: Waveform, amount: Amount) -> Layer {
    Layer {
        id: LayerId(id),
        clock,
        wave,
        amount,
        depth_by: None,
    }
}

fn program(automation: Option<Arc<dyn Curve>>, layers: Vec<Layer>) -> ControlProgram {
    let mut builder = ControlProgramBuilder::new().layers(layers);
    if let Some(automation) = automation {
        builder = builder.automation(automation);
    }
    builder.build().expect("a valid program")
}

/// The line `lo..=hi` of a plugin parameter's normalised value.
fn unit_line(lo: f64, hi: f64) -> LineRange<Normalized> {
    LineRange::new(Normalized::of(lo), Normalized::of(hi)).expect("ordered")
}

/// A linear trajectory through `points` (beat, value).
fn trajectory(points: &[(f64, f64)]) -> Trajectory<Hz> {
    let mut e = Trajectory::new();
    for &(b, v) in points {
        e.add_breakpoint(Breakpoint::new(Beat::new(b), Hz::new(v)));
    }
    e
}

/// The triangle `LfoShape::Triangle` draws, in `f64`.
fn triangle(cycles: f64) -> f64 {
    let p = cycles.rem_euclid(1.0) * 4.0;
    if p < 1.0 {
        p
    } else if p < 3.0 {
        2.0 - p
    } else {
        p - 4.0
    }
}

// ---------------------------------------------------------------- tests --

/// Automation replaces the knob, offsets add to it, and the clamp is per
/// frame:
///
/// - knob 1000 under a constant 500 automation reads 500.0 on every frame,
///   on a native port (exact mode) and, on a plugin lane (the program's own
///   evaluation: a plugin lane never takes exact mode) over knob 1 under a
///   constant 0.25, reads 0.25;
/// - a ±100 bar-locked square (depth 0.125 of a 100..900 range) on knob 500
///   reads 600.0 for the first two beats and 400.0 for the next two, its
///   edge on its own frame (48 000) inside a block;
/// - a linear 0 → 10 piece over one beat under a bound of 5.0625 meets it
///   at frame 12 150, off the grid (12 150 = 379·32 + 22), and holds it: on
///   a native port (exact mode; the port clamps) and, a tenth the size
///   (0 → 1 under 0.50625), on a plugin lane, which clamps nothing: it
///   sends the whole ramp (the base reaches 1) and the range 0 to 0.50625,
///   and the delivery rig holds their sum to it.
#[test]
fn automation_replaces_the_knob_and_the_clamp_is_per_frame() {
    // Knob 1000, automation 500.
    let (mut ed, mut exec) = probes(128, &[2], (0.0, 2000.0));
    let flat: Arc<dyn Curve> = Arc::new(trajectory(&[(0.0, 500.0)]));
    let lane = native(
        &ed,
        2,
        program(Some(Arc::clone(&flat)), vec![]),
        Some(1000.0),
    );
    wire(&mut ed, 1, lane, 2);
    let flat_unit: Arc<dyn Curve> = Arc::new(trajectory(&[(0.0, 0.25)]));
    let plugin = ForeignLaneConfig::new(
        ParamId::new(9),
        program(Some(flat_unit), vec![]),
        unit_line(0.0, 1.0),
    )
    .knob(Normalized::of(1.0))
    .build()
    .0;
    wire_sink(&mut ed, 3, plugin, 4);
    ed.commit().expect("commits");
    let (mut host, mut all) = (Host::new(), Vec::new());
    for _ in 0..20 {
        host.roll(&mut ed, &mut exec, 128, &mut all);
    }
    for (name, v, want) in [("native", &all[0], 500.0), ("plugin", &all[1], 0.25)] {
        assert!(
            v.iter().all(|&v| v == want),
            "{name}: the automation, not the knob"
        );
    }

    // A ±100 square on knob 500.
    let (mut ed, mut exec) = probes(512, &[2], (100.0, 900.0));
    let square = layer(1, beats(4.0), wave(LfoShape::Square), amount(0.125));
    let lane = native(&ed, 2, program(None, vec![square]), Some(500.0));
    wire(&mut ed, 1, lane, 2);
    ed.commit().expect("commits");
    let (mut host, mut all) = (Host::new(), Vec::new());
    while all.first().map_or(0, Vec::len) < 96_000 {
        host.roll(&mut ed, &mut exec, 448, &mut all);
    }
    for (f, &v) in all[0][..96_000].iter().enumerate() {
        let want = if f < 48_000 { 600.0 } else { 400.0 };
        assert_eq!(v, want, "frame {f}");
    }

    // A clamped ramp, native and plugin.
    const BOUND: f32 = 5.0625;
    let ramp = |top: f64| -> Arc<dyn Curve> { Arc::new(trajectory(&[(0.0, 0.0), (1.0, top)])) };
    let (mut ed, mut exec) = probes(128, &[2], (0.0, f64::from(BOUND)));
    let lane = native(&ed, 2, program(Some(ramp(10.0)), vec![]), Some(0.0));
    wire(&mut ed, 1, lane, 2);
    let plugin = ForeignLaneConfig::new(
        ParamId::new(9),
        program(Some(ramp(1.0)), vec![]),
        unit_line(0.0, f64::from(BOUND) / 10.0),
    )
    .build()
    .0;
    wire_sink(&mut ed, 3, plugin, 4);
    ed.commit().expect("commits");
    let (mut host, mut all) = (Host::new(), Vec::new());
    for _ in 0..200 {
        host.roll(&mut ed, &mut exec, 128, &mut all);
    }
    for (name, v, tenths) in [("native", &all[0], 1.0), ("plugin", &all[1], 10.0)] {
        let bound = (f64::from(BOUND) / tenths) as f32;
        for (f, &got) in v.iter().enumerate() {
            let line = 10.0 / tenths * f as f64 / FPB;
            let want = line.min(f64::from(BOUND) / tenths);
            assert!(got <= bound, "{name}, frame {f}: {got} past the bound");
            assert!(
                (f64::from(got) - want).abs() <= 1e-4,
                "{name}, frame {f}: {got} vs {want}"
            );
            if f > 12_150 {
                assert_eq!(got, bound, "{name}, frame {f}: held at the bound");
            }
        }
    }
    // The plugin lane's own legs: the ramp whole and the range.
    assert_eq!(all[3].last(), Some(&1.0), "the base is not clamped");
    assert!(all[6].iter().all(|&hi| hi == BOUND / 10.0), "the range");
}

/// An export (a fork of the live graph rendered in 1024-frame blocks) is the
/// live render, bit for bit, from the play start on: for every layer kind
/// (beats, seconds, drawn, random and smooth random, `depth_by`, automation
/// in exact mode, automation under a layer) on native ports, and a plugin
/// lane's points. Live runs stopped first, then starts inside a block on
/// frame 421 (not a grid multiple), and renders ragged blocks.
#[test]
fn an_export_is_the_live_render_bit_for_bit() {
    let lanes: Vec<ControlProgram> = {
        let shaped: Arc<dyn Curve> = {
            // A range cutting into the 1500 breakpoint bends its two pieces, which
            // go as grid pieces beside the exact ones.
            let mut e = Trajectory::new().with_range(Hz::new(0.0), Hz::new(1200.0));
            e.add_breakpoint(
                Breakpoint::new(Beat::new(0.0), Hz::new(300.0))
                    .law(Law::PowerIn(Exponent::of(2.0))),
            );
            e.add_breakpoint(
                Breakpoint::new(Beat::new(0.37), Hz::new(1500.0))
                    .law(Law::PowerInOut(Exponent::of(2.0))),
            );
            e.add_breakpoint(Breakpoint::new(Beat::new(1.1), Hz::new(900.0)).law(Law::Hold));
            e.add_breakpoint(Breakpoint::new(Beat::new(1.9), Hz::new(600.0)));
            Arc::new(e)
        };
        let drawn = Waveform::Drawn(Arc::from(vec![
            PeriodPoint {
                at: Phase::new(0.0),
                value: -1.0,
                curve: Law::Linear,
            },
            PeriodPoint {
                at: Phase::new(0.3),
                value: 0.8,
                curve: Law::PowerIn(Exponent::of(2.0)),
            },
            PeriodPoint {
                at: Phase::new(0.7),
                value: 0.2,
                curve: Law::PowerInOut(Exponent::of(2.0)),
            },
        ]));
        let curved = Amount {
            curve: Law::PowerIn(Exponent::of(2.0)),
            ..amount(0.2)
        };
        vec![
            program(
                None,
                vec![layer(1, beats(1.5), wave(LfoShape::Sine), amount(0.3))],
            ),
            program(
                None,
                vec![layer(1, seconds(3.7), wave(LfoShape::Triangle), curved)],
            ),
            program(None, vec![layer(1, beats(0.75), drawn, amount(0.25))]),
            program(
                None,
                vec![
                    layer(
                        1,
                        beats(0.5),
                        Waveform::Shape {
                            shape: LfoShape::Random,
                            seed: 9,
                        },
                        amount(0.1),
                    ),
                    layer(
                        2,
                        seconds(5.0),
                        Waveform::Shape {
                            shape: LfoShape::RandomSmooth,
                            seed: 3,
                        },
                        amount(0.1),
                    ),
                ],
            ),
            program(
                None,
                vec![Layer {
                    depth_by: Some(DepthBy {
                        clock: beats(1.0),
                        wave: wave(LfoShape::Square),
                        amount: DepthBy::UNIT,
                    }),
                    ..layer(1, seconds(2.0), wave(LfoShape::Sine), amount(0.3))
                }],
            ),
            program(Some(Arc::clone(&shaped)), vec![]),
            program(
                Some(shaped),
                vec![layer(
                    1,
                    seconds(7.0),
                    wave(LfoShape::Sawtooth),
                    amount(0.05),
                )],
            ),
        ]
    };
    let keys: Vec<u64> = (0..lanes.len() as u64).map(|k| 100 + k).collect();
    let (mut ed, mut exec) = probes(128, &keys, (20.0, 2000.0));
    for (k, p) in lanes.into_iter().enumerate() {
        let lane = native(&ed, keys[k], p, Some(440.0));
        wire(&mut ed, 200 + k as u64, lane, keys[k]);
    }
    let foreign = program(
        None,
        vec![layer(1, seconds(4.3), wave(LfoShape::Sine), amount(0.4))],
    );
    wire_sink(
        &mut ed,
        300,
        ForeignLaneConfig::new(ParamId::new(5), foreign, unit_line(0.0, 1.0))
            .knob(Normalized::of(0.5))
            .build()
            .0,
        301,
    );
    ed.commit().expect("commits");

    // Three stopped blocks, then the fork, then live starts at offset 37.
    let stopped = TransportPosition::new(false, TEMPO, Beat::new(0.0), None);
    for _ in 0..3 {
        block(&mut ed, &mut exec, &stopped, &TransportChanges::NONE, 128);
    }
    let (mut fed, mut fexec) = ed
        .fork(
            ForkTarget::MainOutput,
            Prepare::new(SampleRate::of(RATE), MaxBlock::of(Samples::new(1024)))
                .with_render_mode(RenderMode::Offline),
        )
        .expect("forks");
    let total = 60_000;

    let mut host = Host::new();
    let mut ch = TransportChanges::NONE;
    ch.push(
        Offset::of(Samples::new(37), Samples::new(128)),
        host.rolling(),
    )
    .expect("room");
    let mut live = block(&mut ed, &mut exec, &stopped, &ch, 128);
    for c in &mut live {
        c.drain(..37);
    }
    host.clock.advance(Samples::new(128 - 37), None);
    for n in ragged(total - (128 - 37), 128) {
        host.roll(&mut ed, &mut exec, n, &mut live);
    }

    let (mut host, mut export) = (Host::new(), Vec::new());
    while export.first().map_or(0, Vec::len) < total {
        host.roll(&mut fed, &mut fexec, 1024, &mut export);
    }
    // The plugin lane's base (its knob) and its range hold one value.
    let sink = live.len() - usize::from(SINK_OUTPUTS);
    let held = [sink + 2, sink + 4, sink + 5];
    for (c, (l, e)) in live.iter().zip(&export).enumerate() {
        assert!(
            held.contains(&c) || l.iter().any(|&v| v != l[0]),
            "channel {c} moves: the comparison walks pieces"
        );
        for f in 0..total {
            assert_eq!(
                l[f].to_bits(),
                e[f].to_bits(),
                "channel {c}, frame {f} of play: live {} vs export {}",
                l[f],
                e[f]
            );
        }
    }
}

/// One LFO on two targets is phase-coherent: a second lane with the same
/// program, wired in later at a frame off the grid, renders the first's
/// bits from its first grid point after its connect crossfade (the port
/// fades in from its base over `DECLICK`).
#[test]
fn one_lfo_on_two_targets_is_phase_coherent() {
    let p = || {
        program(
            None,
            vec![
                layer(1, seconds(3.0), wave(LfoShape::Sine), amount(0.2)),
                layer(2, beats(0.5), wave(LfoShape::Triangle), amount(0.1)),
            ],
        )
    };
    let (mut ed, mut exec) = probes(128, &[2, 3], (0.0, 2000.0));
    let first = native(&ed, 2, p(), Some(1000.0));
    wire(&mut ed, 10, first, 2);
    ed.commit().expect("commits");
    let (mut host, mut all) = (Host::new(), Vec::new());
    for n in ragged(5_000, 128) {
        host.roll(&mut ed, &mut exec, n, &mut all);
    }
    let joined = all[0].len();
    assert_ne!(joined % STEP, 0, "joins off the grid");
    let second = native(&ed, 3, p(), Some(1000.0));
    wire(&mut ed, 11, second, 3);
    ed.commit().expect("commits");
    let blocks = ragged(20_000, 128);
    host.roll(&mut ed, &mut exec, blocks[0], &mut all);
    let from = (joined + declick_frames(SampleRate::of(RATE)).get()).next_multiple_of(STEP);
    for &n in &blocks[1..] {
        host.roll(&mut ed, &mut exec, n, &mut all);
    }
    for (f, (a, b)) in all[0].iter().zip(&all[1]).enumerate().skip(from) {
        assert_eq!(
            a.to_bits(),
            b.to_bits(),
            "frame {f}: {} vs {}, joined {joined}, from {from}",
            a,
            b
        );
    }
}

/// A rate edit through an anchor: two lanes that read it on
/// different blocks, both before the anchor, are phase-identical at every
/// frame before, at and after it; the triangle follows 3 Hz up to the
/// anchor and 5 Hz from it, continuously, with no step larger than one
/// frame's slope; and after a stop and a play start (a new epoch) the stale
/// anchor is ignored: the layer runs at 5 Hz from phase 0.
#[test]
fn a_rate_anchor_holds_two_lanes_in_phase() {
    let tri = |clock| {
        program(
            None,
            vec![layer(1, clock, wave(LfoShape::Triangle), amount(0.25))],
        )
    };
    let (mut ed, mut exec) = probes(128, &[2, 3], (100.0, 900.0));
    let a = native(&ed, 2, tri(seconds(3.0)), Some(500.0));
    let b = native(&ed, 3, tri(seconds(3.0)), Some(500.0));
    let (ca, cb) = (wire(&mut ed, 10, a, 2), wire(&mut ed, 11, b, 3));
    ed.commit().expect("commits");
    let (mut host, mut all) = (Host::new(), Vec::new());
    const AT: u64 = 4_010;
    let anchored = |epoch: u32| {
        tri(LayerClock::Seconds {
            rate: Hz::new(5.0),
            phase: PhaseIncrement::new(0.0),
            anchor: Some(RateAnchor {
                epoch,
                at: Frame::new(AT),
                phase: 3.0 * AT as f64 / RATE,
                prev_rate: Hz::new(3.0),
            }),
        })
    };
    for k in 0..100 {
        if k == 20 {
            ca.publish(anchored(ed.play_reading().epoch));
        }
        if k == 25 {
            cb.publish(anchored(ed.play_reading().epoch));
        }
        host.roll(&mut ed, &mut exec, 128, &mut all);
    }
    let anchor_cycles = 3.0 * AT as f64 / RATE;
    let want = |f: usize| {
        let c = if (f as u64) < AT {
            3.0 * f as f64 / RATE
        } else {
            anchor_cycles + 5.0 * (f as u64 - AT) as f64 / RATE
        };
        500.0 + 200.0 * triangle(c)
    };
    let slope = 4.0 * 5.0 / RATE * 200.0;
    for f in 0..all[0].len() {
        let (a, b) = (f64::from(all[0][f]), f64::from(all[1][f]));
        assert!(
            (a - want(f)).abs() <= 1e-3,
            "a, frame {f}: {a} vs {}",
            want(f)
        );
        assert!(
            (b - want(f)).abs() <= 1e-3,
            "b, frame {f}: {b} vs {}",
            want(f)
        );
        if f > 0 {
            let step = (a - f64::from(all[0][f - 1])).abs();
            assert!(step <= slope * 1.001, "frame {f}: a step of {step}");
        }
    }

    // Stop, then start again: a new epoch, the anchor stale.
    let stopped = TransportPosition::new(false, TEMPO, Beat::new(0.0), None);
    block(&mut ed, &mut exec, &stopped, &TransportChanges::NONE, 128);
    let mut host = Host::new();
    let mut again = Vec::new();
    for _ in 0..40 {
        host.roll(&mut ed, &mut exec, 128, &mut again);
    }
    for (f, &v) in again[0].iter().enumerate() {
        let want = 500.0 + 200.0 * triangle(5.0 * f as f64 / RATE);
        assert!(
            (f64::from(v) - want).abs() <= 1e-3,
            "after the restart, frame {f}: {v} vs {want}"
        );
    }
}

/// A range edit rescales an offset from the next block with no republish:
/// a ±100 square (depth 0.125 of 100..900) on knob 500
/// reads 600; the range moves to 100..700 between blocks, and the lane
/// ramps from 600 to 575 (0.125 of 600) by the next grid point and holds
/// it.
#[test]
fn a_range_edit_rescales_on_the_next_block() {
    let (mut ed, mut exec) = probes(128, &[2], (100.0, 900.0));
    let square = layer(1, beats(4.0), wave(LfoShape::Square), amount(0.125));
    let lane = native(&ed, 2, program(None, vec![square]), Some(500.0));
    wire(&mut ed, 1, lane, 2);
    ed.commit().expect("commits");
    let (mut host, mut all) = (Host::new(), Vec::new());
    for _ in 0..10 {
        host.roll(&mut ed, &mut exec, 100, &mut all);
    }
    assert!(all[0].iter().all(|&v| v == 600.0));
    ed.set_param_range(cutoff(2), tutti_graph::testing::line(100.0, 700.0))
        .expect("a probe");
    let edit = all[0].len();
    assert_ne!(edit % STEP, 0, "the edit lands off the grid");
    for _ in 0..10 {
        host.roll(&mut ed, &mut exec, 100, &mut all);
    }
    let grid = edit.next_multiple_of(STEP);
    assert_eq!(
        all[0][edit], 600.0,
        "the ramp starts from the value in flight"
    );
    for (f, &v) in all[0].iter().enumerate().take(grid).skip(edit + 1) {
        assert!(v < 600.0 && v > 575.0, "frame {f}: {v}, ramping");
    }
    for (f, &v) in all[0].iter().enumerate().skip(grid) {
        assert_eq!(v, 575.0, "frame {f}");
    }
}

/// **A lane sees two depths stored between two blocks, however their bits
/// combine.** Two constant layers on a span of 800 add `800 * (d1 + d2)` to the
/// knob 500. The cells go from `0.125` and `0.125` to `0.125 + 2^-11` (one
/// mantissa bit, 44) and `0.1875` (the top mantissa bit, 51): the second flip
/// is the first rotated left by 7, so a fold of the cells' bits as
/// `acc.rotl(7) ^ id ^ bits` is the same before and after and the lane would
/// miss the move. It reads `700` before and `750.390625` after.
#[test]
fn a_lane_sees_two_depths_stored_in_one_block_whatever_their_bits() {
    use tutti_rt::Param;
    let (mut ed, mut exec) = probes(128, &[2], (100.0, 900.0));
    let constant = |id| Layer {
        id: LayerId(id),
        clock: beats(4.0),
        wave: Waveform::Const(1.0),
        amount: amount(0.125),
        depth_by: None,
    };
    let (d1, d2) = (
        Param::new(Bipolar::of(0.125)),
        Param::new(Bipolar::of(0.125)),
    );
    let mut program = ControlProgramBuilder::new()
        .layers(vec![constant(1), constant(2)])
        .build()
        .expect("a valid program");
    program
        .bind_depths([(LayerId(1), d1.handle()), (LayerId(2), d2.handle())])
        .expect("two cells");
    let lane = native(&ed, 2, program, Some(500.0));
    wire(&mut ed, 1, lane, 2);
    ed.commit().expect("commits");
    let (mut host, mut all) = (Host::new(), Vec::new());
    for _ in 0..10 {
        host.roll(&mut ed, &mut exec, 100, &mut all);
    }
    assert!(all[0].iter().all(|&v| v == 700.0), "{:?}", all[0].last());

    d1.store(Bipolar::of(0.125 + 2.0f64.powi(-11)));
    d2.store(Bipolar::of(0.1875));
    for _ in 0..10 {
        host.roll(&mut ed, &mut exec, 100, &mut all);
    }
    let last = f64::from(*all[0].last().unwrap());
    assert!(
        (last - 750.390_625).abs() < 1e-3,
        "the lane missed it: {last}"
    );
}

/// A plugin lane under shaped automation sends linear grid pieces, never
/// exact mode: every segment it sends is `Linear`, a point
/// lands on every grid frame, and the value there is the curve's.
#[test]
fn a_plugin_lane_sends_linear_grid_pieces() {
    let mut e = Trajectory::new();
    e.add_breakpoint(
        Breakpoint::new(Beat::new(0.0), Hz::new(0.1)).law(Law::PowerIn(Exponent::of(2.0))),
    );
    e.add_breakpoint(
        Breakpoint::new(Beat::new(0.3), Hz::new(0.9)).law(Law::PowerInOut(Exponent::of(2.0))),
    );
    e.add_breakpoint(Breakpoint::new(Beat::new(0.6), Hz::new(0.4)));
    let curve: Arc<dyn Curve> = Arc::new(e);
    let (mut ed, mut exec) = Editor::new(Prepare::new(
        SampleRate::of(RATE),
        MaxBlock::of(Samples::new(128)),
    ));
    let lane = ForeignLaneConfig::new(
        ParamId::new(3),
        ControlProgram::from_curve(Arc::clone(&curve)),
        unit_line(0.0, 1.0),
    )
    .build()
    .0;
    wire_sink(&mut ed, 1, lane, 2);
    ed.commit().expect("commits");
    let (mut host, mut all) = (Host::new(), Vec::new());
    for n in ragged(16_000, 128) {
        host.roll(&mut ed, &mut exec, n, &mut all);
    }
    let (values, marks) = (&all[0], &all[1]);
    assert!(marks.iter().all(|&m| m != 2.0), "a shaped segment was sent");
    for f in (0..values.len()).step_by(STEP) {
        assert_eq!(marks[f], 1.0, "frame {f}: a grid point");
        let want = curve.value_at(Beat::new(f as f64 / FPB)).expect("a value");
        assert!(
            (f64::from(values[f]) - want).abs() <= 1e-6,
            "frame {f}: {} vs {want}",
            values[f]
        );
    }
}

/// A program published between two blocks is read by the next block: a flat
/// 500 republished as a flat 700 has moved by that block's last frame and
/// settles at 700. Nothing but the republish moves a flat lane (no corner,
/// no knob or range edit), so a republish the lane failed to see would hold
/// 500 forever.
#[test]
fn a_publish_between_two_blocks_is_read_by_the_next_block() {
    let flat = |v: f64| -> ControlProgram {
        let curve: Arc<dyn Curve> = Arc::new(trajectory(&[(0.0, v)]));
        program(Some(curve), vec![])
    };
    let (mut ed, mut exec) = probes(128, &[2], (0.0, 2000.0));
    let lane = native(&ed, 2, flat(500.0), None);
    let controls = wire(&mut ed, 1, lane, 2);
    ed.commit().expect("commits");
    let (mut host, mut all) = (Host::new(), Vec::new());
    for _ in 0..10 {
        host.roll(&mut ed, &mut exec, 128, &mut all);
    }
    assert!(
        all[0].iter().all(|&v| v == 500.0),
        "flat 500 before the publish"
    );
    controls.publish(flat(700.0));
    host.roll(&mut ed, &mut exec, 128, &mut all);
    let next = *all[0].last().expect("one block");
    assert_ne!(next, 500.0, "the next block reads the republished program");
    for _ in 0..40 {
        host.roll(&mut ed, &mut exec, 128, &mut all);
    }
    assert_eq!(*all[0].last().expect("rolled"), 700.0, "settles at 700");
}

/// An LFO's phase survives a depth edit: a 2.5 Hz sine on the play clock,
/// depth 0.25 then 0.4 of a 2000 span, reads `1000 + depth · 2000 ·
/// sin(2π · 2.5 · play / rate)` on every grid frame before the edit and
/// after it (within 1e-6 of depth): the republish changes the depth, not
/// the phase.
#[test]
fn an_lfos_phase_survives_a_depth_edit() {
    let sine = |depth| {
        program(
            None,
            vec![layer(1, seconds(2.5), wave(LfoShape::Sine), amount(depth))],
        )
    };
    let (mut ed, mut exec) = probes(128, &[2], (0.0, 2000.0));
    let lane = native(&ed, 2, sine(0.25), Some(1000.0));
    let controls = wire(&mut ed, 1, lane, 2);
    ed.commit().expect("commits");
    let (mut host, mut all) = (Host::new(), Vec::new());
    for _ in 0..47 {
        host.roll(&mut ed, &mut exec, 100, &mut all);
    }
    let edit = all[0].len();
    controls.publish(sine(0.4));
    for _ in 0..200 {
        host.roll(&mut ed, &mut exec, 100, &mut all);
    }
    let settled = edit.next_multiple_of(STEP);
    for f in (0..all[0].len()).step_by(STEP) {
        if (edit..settled).contains(&f) {
            continue;
        }
        let depth = if f < edit { 0.25 } else { 0.4 };
        let phase = std::f64::consts::TAU * 2.5 * f as f64 / RATE;
        let want = 1000.0 + depth * 2000.0 * phase.sin();
        let got = f64::from(all[0][f]);
        assert!(
            (got - want).abs() <= 1e-6 * depth * 2000.0 + 1e-4,
            "frame {f}: {got} vs {want}"
        );
    }
}

/// A `Linear` triangle is exact at every frame (its pieces are lines
/// between corners), and a `Linear` sine at 10 Hz stays within the
/// bound, `(2πfh)²/8` of its depth (2.2e-4 at h = 32), at every frame.
#[test]
fn a_triangle_is_exact_and_a_sine_within_the_bound() {
    let (mut ed, mut exec) = probes(128, &[2, 3], (-10_000.0, 10_000.0));
    let tri = program(
        None,
        vec![layer(
            1,
            seconds(10.0),
            wave(LfoShape::Triangle),
            amount(0.025),
        )],
    );
    let sine = program(
        None,
        vec![layer(1, seconds(10.0), wave(LfoShape::Sine), amount(0.025))],
    );
    // ±500 on a span of 20 000.
    let a = native(&ed, 2, tri, Some(1000.0));
    wire(&mut ed, 10, a, 2);
    let b = native(&ed, 3, sine, Some(1000.0));
    wire(&mut ed, 11, b, 3);
    ed.commit().expect("commits");
    let (mut host, mut all) = (Host::new(), Vec::new());
    for n in ragged(24_000, 128) {
        host.roll(&mut ed, &mut exec, n, &mut all);
    }
    let bound = (std::f64::consts::TAU * 10.0 * STEP as f64 / RATE).powi(2) / 8.0 * 500.0;
    for (f, (&t, &s)) in all[0].iter().zip(&all[1]).enumerate() {
        let c = 10.0 * f as f64 / RATE;
        let tri = 1000.0 + 500.0 * triangle(c);
        let sine = 1000.0 + 500.0 * (std::f64::consts::TAU * c).sin();
        let (t, s) = (f64::from(t), f64::from(s));
        assert!((t - tri).abs() <= 2e-4, "triangle, frame {f}: {t} vs {tri}");
        assert!(
            (s - sine).abs() <= bound + 2e-4,
            "sine, frame {f}: {s} vs {sine}, bound {bound}"
        );
    }
}

/// The curves the linear bound's formula gives no bound for err at 10 Hz
/// (h = 32 at 48 kHz) by the figures measured here, as a fraction of
/// depth: a bipolar sine through each, and a bipolar triangle through
/// `Stepped`. `Stepped` is 0 below full magnitude and 1 only at it, a
/// single point: the sine's peak lands on a frame (1200) the grid does
/// not, so the lane reads 0 where the curve is 1; the triangle's peak is a
/// corner, so the lane evaluates 1 there (frame 1200) and ramps to 0 by
/// the next grid point (1216): the frame after the peak reads 15/16 of
/// depth where the curve is 0. How wide the spike is depends on where the
/// grid falls. The
/// smooth curves' figures are pinned to 10 % (they read `sin` and `powf`,
/// which differ in the last bits across targets); `Stepped`'s are exact
/// fractions, pinned to 1e-3.
#[test]
fn the_curves_with_no_bound_err_as_measured() {
    let cases: [(LfoShape, Law, f64, f64); 3] = [
        (LfoShape::Sine, Law::PowerIn(Exponent::of(0.5)), 0.0512, 0.1),
        (LfoShape::Sine, Law::Hold, 1.0, 1e-3),
        (LfoShape::Triangle, Law::Hold, 0.9375, 1e-3),
    ];
    let keys: Vec<u64> = (0..cases.len() as u64).map(|k| k + 2).collect();
    let (mut ed, mut exec) = probes(128, &keys, (-10_000.0, 10_000.0));
    for (&(shape, curve, ..), &k) in cases.iter().zip(&keys) {
        let a = Amount {
            curve,
            ..amount(0.025)
        };
        let p = program(None, vec![layer(1, seconds(10.0), wave(shape), a)]);
        // ±500 on a span of 20 000.
        let lane = native(&ed, k, p, Some(1000.0));
        wire(&mut ed, k + 100, lane, k);
    }
    ed.commit().expect("commits");
    let (mut host, mut all) = (Host::new(), Vec::new());
    for n in ragged(24_000, 128) {
        host.roll(&mut ed, &mut exec, n, &mut all);
    }
    for (i, &(shape, curve, figure, within)) in cases.iter().enumerate() {
        let mut err = 0.0f64;
        for (f, &v) in all[i].iter().enumerate() {
            let c = 10.0 * f as f64 / RATE;
            let x = match shape {
                LfoShape::Triangle => triangle(c),
                _ => (std::f64::consts::TAU * c).sin(),
            };
            let mag = curve.eval(Normalized::clamped(x.abs())).get();
            let want = 1000.0 + 500.0 * mag * x.signum();
            err = err.max((f64::from(v) - want).abs() / 500.0);
        }
        assert!(
            (err - figure).abs() <= within * figure,
            "{shape:?} through {curve:?}: error {err}, measured {figure}"
        );
    }
}

/// Capacity: a 703.125 Hz square (120 edges per 4096
/// frames, between frames and on them) in 4096-frame blocks takes the grid
/// and every edge with nothing thinned or dropped, exact at every frame;
/// a 140.625 Hz square in 16 384-frame blocks (512 grid points and 96
/// edges a block) thins its grid to stay within 256 and counts each block,
/// still exact (a square is flat between its edges).
#[test]
fn the_lane_keeps_every_corner_within_its_capacity() {
    for (max, rate, cycles_per_frame, thinned) in [
        (4096usize, 703.125f64, 15.0 / 1024.0, 0u64),
        (16_384, 140.625, 3.0 / 1024.0, 2),
    ] {
        let (mut ed, mut exec) = probes(max, &[2], (0.0, 2000.0));
        let square = layer(1, seconds(rate), wave(LfoShape::Square), amount(0.25));
        let lane = native(&ed, 2, program(None, vec![square]), Some(1000.0));
        let controls = wire(&mut ed, 1, lane, 2);
        ed.commit().expect("commits");
        let (mut host, mut all) = (Host::new(), Vec::new());
        for _ in 0..2 {
            host.roll(&mut ed, &mut exec, max, &mut all);
        }
        for (f, &v) in all[0].iter().enumerate() {
            let c: f64 = f as f64 * cycles_per_frame;
            let want = if c.fract() < 0.5 { 1500.0 } else { 500.0 };
            assert_eq!(v, want, "{max}-frame blocks, frame {f}");
        }
        assert_eq!(controls.blocks_thinned(), thinned, "{max}-frame blocks");
        assert_eq!(controls.blocks_truncated(), 0, "{max}-frame blocks");
    }
}

/// An input layer's offset is exactly `depth × span × x`:
/// knob 10, depth 0.5 of a 0..96 range, a source stepping to 0.5 then
/// 0.25 reads 34.0 then 22.0 from the step's own frame (300, off the
/// grid); a ramp to 1.0 lands 58.0 on its arrival frame. Stopped, so the
/// lane holds between input events.
#[test]
fn an_input_offset_is_exact_from_its_frame() {
    let (mut ed, mut exec) = probes(128, &[2], (0.0, 96.0));
    let input = InputLayer {
        id: LayerId(1),
        source: SourceId::new(ParamId::new(7)),
        amount: amount(0.5),
    };
    let p = ControlProgramBuilder::new()
        .inputs(vec![input])
        .build()
        .expect("valid");
    let lane = native(&ed, 2, p, Some(10.0));
    wire(&mut ed, 1, lane, 2);
    let step = |v| ParamSegment::by_id(ParamId::new(7), v, v, Samples::new(0));
    let ramp = ParamSegment::by_id(ParamId::new(7), 0.25, 1.0, Samples::new(200));
    let arrive = 600 + ramp.arrives_after().get();
    ed.insert(
        NodeKey(5),
        "feed",
        ForkByClone(Feed {
            plan: vec![(0, step(0.5)), (300, step(0.25)), (600, ramp)],
        }),
    );
    feed_into(&mut ed, 5, 1);
    ed.commit().expect("commits");
    let stopped = TransportPosition::new(false, TEMPO, Beat::new(0.0), None);
    let mut all = Vec::new();
    for _ in 0..10 {
        let got = block(&mut ed, &mut exec, &stopped, &TransportChanges::NONE, 128);
        append(&mut all, got);
    }
    let v = &all[0];
    for (f, &got) in v.iter().enumerate() {
        if f < 300 {
            assert_eq!(got, 34.0, "frame {f}");
        } else if f < 600 {
            assert_eq!(got, 22.0, "frame {f}");
        } else if f >= arrive {
            assert_eq!(got, 58.0, "frame {f}");
        } else {
            assert!(got > 22.0 && got < 58.0, "frame {f}: {got}, ramping");
        }
    }
}

/// Connects the `Feed` at `feed` to the lane at `lane`'s event input.
fn feed_into(ed: &mut Editor, feed: u64, lane: u64) {
    ed.connect_events(
        EventInputPort::new(NodeKey(lane), 0),
        EventEdge::Direct(EventOutputPort::new(NodeKey(feed), 0)),
    )
    .unwrap();
}

/// **A republish that reads a new source frees a slot for it.** A program
/// reading sources 1..=8 (every input slot, each at 0.0) is republished to
/// read source 9 alone at depth 0.5 of a 0..96 range; source 9 stepping to
/// 0.5 on frame 640 reads 10 + 24 = 34.0 from that frame.
#[test]
fn a_republished_program_reads_a_new_source() {
    let (mut ed, mut exec) = probes(128, &[2], (0.0, 96.0));
    let input = |src: u32, depth: f64| InputLayer {
        id: LayerId(u64::from(src)),
        source: SourceId::new(ParamId::new(src)),
        amount: amount(depth),
    };
    let eight: Vec<InputLayer> = (1..=8).map(|k| input(k, 0.1)).collect();
    let p = ControlProgramBuilder::new()
        .inputs(eight)
        .build()
        .expect("valid");
    let lane = native(&ed, 2, p, Some(10.0));
    let controls = wire(&mut ed, 1, lane, 2);
    let step = |src: u32, v: f64| ParamSegment::by_id(ParamId::new(src), v, v, Samples::new(0));
    let mut plan: Vec<(u64, ParamSegment)> = (1..=8).map(|k| (0, step(k, 0.0))).collect();
    plan.push((640, step(9, 0.5)));
    ed.insert(NodeKey(5), "feed", ForkByClone(Feed { plan }));
    feed_into(&mut ed, 5, 1);
    ed.commit().expect("commits");
    let stopped = TransportPosition::new(false, TEMPO, Beat::new(0.0), None);
    let mut all = Vec::new();
    for k in 0..10 {
        if k == 4 {
            let nine = ControlProgramBuilder::new()
                .inputs(vec![input(9, 0.5)])
                .build()
                .expect("valid");
            controls.publish(nine);
        }
        let got = block(&mut ed, &mut exec, &stopped, &TransportChanges::NONE, 128);
        append(&mut all, got);
    }
    for (f, &got) in all[0].iter().enumerate() {
        let want = if f < 640 { 10.0 } else { 34.0 };
        assert_eq!(got, want, "frame {f}");
    }
}

/// **A reused source id starts from nothing**. A lane reads source 3 at depth 0.5 of a 0..96
/// range on knob 10, and source 3 steps to 0.5 on frame 0: 34.0. A republish drops the source
/// (the lane ramps to 10.0 by the next grid point), then another reads source 3 again, as a
/// new source given the old id would be, which has not sent yet: it contributes 0, so the lane
/// reads 10.0, never the removed source's 0.5. When the new source sends 0.25 on frame 1 000,
/// 22.0.
#[test]
fn a_reused_source_id_starts_from_nothing() {
    let (mut ed, mut exec) = probes(128, &[2], (0.0, 96.0));
    let reads3 = || {
        let input = InputLayer {
            id: LayerId(1),
            source: SourceId::new(ParamId::new(3)),
            amount: amount(0.5),
        };
        ControlProgramBuilder::new()
            .inputs(vec![input])
            .build()
            .expect("valid")
    };
    let lane = native(&ed, 2, reads3(), Some(10.0));
    let controls = wire(&mut ed, 1, lane, 2);
    let step = |v| ParamSegment::by_id(ParamId::new(3), v, v, Samples::new(0));
    let plan = vec![(0, step(0.5)), (1_000, step(0.25))];
    ed.insert(NodeKey(5), "feed", ForkByClone(Feed { plan }));
    feed_into(&mut ed, 5, 1);
    ed.commit().expect("commits");
    let stopped = TransportPosition::new(false, TEMPO, Beat::new(0.0), None);
    let mut all = Vec::new();
    for k in 0..10 {
        if k == 2 {
            controls.publish(ControlProgram::default());
        }
        if k == 4 {
            controls.publish(reads3());
        }
        let got = block(&mut ed, &mut exec, &stopped, &TransportChanges::NONE, 128);
        append(&mut all, got);
    }
    for (f, &got) in all[0].iter().enumerate() {
        let want = match f {
            0..256 => 34.0,
            // The first republish ramps to the knob by the next grid
            // point.
            256..288 => {
                assert!((10.0..=34.0).contains(&got), "frame {f}: {got}, ramping");
                continue;
            }
            288..1_000 => 10.0,
            _ => 22.0,
        };
        assert_eq!(got, want, "frame {f}");
    }
}

/// **Only an input the program reads is a point.** A stopped plugin lane
/// whose program reads source 7 sends one piece at frame 0 and holds; a
/// feed sending source 99 (which it does not read) every 10 frames adds no
/// piece, so an unread source (or MIDI) uses none of the lane's capacity.
#[test]
fn an_unread_source_is_no_point() {
    let (mut ed, mut exec) = probes(128, &[], (0.0, 1.0));
    let input = InputLayer {
        id: LayerId(1),
        source: SourceId::new(ParamId::new(7)),
        amount: amount(0.5),
    };
    let p = ControlProgramBuilder::new()
        .inputs(vec![input])
        .build()
        .expect("valid");
    let lane = ForeignLaneConfig::new(ParamId::new(3), p, unit_line(0.0, 1.0))
        .knob(Normalized::of(0.25))
        .build()
        .0;
    wire_sink(&mut ed, 1, lane, 2);
    let step = |v| ParamSegment::by_id(ParamId::new(99), v, v, Samples::new(0));
    let plan = (1..60).map(|k| (k * 10, step(k as f64 / 100.0))).collect();
    ed.insert(NodeKey(5), "feed", ForkByClone(Feed { plan }));
    feed_into(&mut ed, 5, 1);
    ed.commit().expect("commits");
    let stopped = TransportPosition::new(false, TEMPO, Beat::new(0.0), None);
    let mut all = Vec::new();
    for _ in 0..5 {
        let got = block(&mut ed, &mut exec, &stopped, &TransportChanges::NONE, 128);
        append(&mut all, got);
    }
    let marks: Vec<usize> = (0..all[1].len()).filter(|&f| all[1][f] != 0.0).collect();
    assert_eq!(marks, [0], "one piece, at frame 0");
    assert!(all[0].iter().all(|&v| v == 0.25), "the knob, held");
}

/// **A resync tells a new target a steady lane's value.** A stopped lane
/// with knob 250 sends one held value and nothing more, so
/// re-wiring it from probe 2 to probe 3 leaves probe 3 at its own base
/// until something moves. `LaneControls::resync` makes the next block send
/// at frame 0: probe 3 hears it on that block's first frame (through the
/// port's connect crossfade) and reads 250.0 once the crossfade ends. This
/// is what the reconcile calls after it re-wires a lane.
#[test]
fn a_resync_sends_a_steady_lane_to_its_new_target() {
    let (mut ed, mut exec) = probes(64, &[2, 3], (0.0, 1000.0));
    let lane = native(&ed, 2, program(None, vec![]), Some(250.0));
    let controls = wire(&mut ed, 1, lane, 2);
    ed.commit().expect("commits");
    let stopped = TransportPosition::new(false, TEMPO, Beat::new(0.0), None);
    let run = |ed: &mut Editor, exec: &mut Executor| {
        block(ed, exec, &stopped, &TransportChanges::NONE, 64)
    };
    for _ in 0..3 {
        run(&mut ed, &mut exec);
    }
    let got = run(&mut ed, &mut exec);
    assert!(got[0].iter().all(|&v| v == 250.0), "probe 2 has it");
    let from = EventOutputPort::new(NodeKey(1), 0);
    assert!(ed.disconnect_param(cutoff(2), from));
    ed.connect_param(cutoff(3), from).unwrap();
    ed.commit().expect("commits");
    for _ in 0..3 {
        let got = run(&mut ed, &mut exec);
        assert!(
            got[1].iter().all(|&v| v != 250.0),
            "steady: probe 3 has not heard it"
        );
    }
    controls.resync();
    // The port's connect crossfade (`DECLICK` frames from the commit,
    // 192 frames ago) is still running: the value it fades to is now 250,
    // so frame 0 already moves, and from the crossfade's end the port reads
    // 250 exactly.
    let done = declick_frames(SampleRate::of(RATE)).get() - 3 * 64;
    let mut after = Vec::new();
    for _ in 0..3 {
        append(&mut after, run(&mut ed, &mut exec));
    }
    assert!(
        after[1][0] > 0.0,
        "frame 0 of the resync's block has heard it"
    );
    for (f, &v) in after[1].iter().enumerate().skip(done) {
        assert_eq!(v, 250.0, "frame {f} after the resync");
    }
}

/// A lane-fed fork reads its value at frame 0: the fork's lane
/// is fresh and sends on its first frame, from the program, knob and range
/// at the gather; a later live knob write and republish reach the live
/// lane, not the fork.
#[test]
fn a_lane_fed_fork_reads_its_value_at_frame_0() {
    let (mut ed, mut exec) = probes(64, &[2], (0.0, 1000.0));
    let knob = knob_cell(300.0);
    let lane = native_on(&ed, 2, program(None, vec![]), Some(knob.clone()));
    let controls = wire(&mut ed, 1, lane, 2);
    ed.commit().expect("commits");
    let (mut host, mut live) = (Host::new(), Vec::new());
    for _ in 0..5 {
        host.roll(&mut ed, &mut exec, 64, &mut live);
    }
    assert!(live[0].iter().all(|&v| v == 300.0));

    let (mut fed, mut fexec) = ed
        .fork(
            ForkTarget::MainOutput,
            Prepare::new(SampleRate::of(RATE), MaxBlock::of(Samples::new(64)))
                .with_render_mode(RenderMode::Offline),
        )
        .expect("forks");
    knob.store(700.0, std::sync::atomic::Ordering::Release);
    let flat: Arc<dyn Curve> = Arc::new(trajectory(&[(0.0, 50.0)]));
    controls.publish(program(Some(flat), vec![]));

    let (mut fhost, mut forked) = (Host::new(), Vec::new());
    for _ in 0..5 {
        fhost.roll(&mut fed, &mut fexec, 64, &mut forked);
    }
    for (f, &v) in forked[0].iter().enumerate() {
        assert_eq!(v, 300.0, "fork, frame {f}");
    }
    for _ in 0..5 {
        host.roll(&mut ed, &mut exec, 64, &mut live);
    }
    assert_eq!(
        *live[0].last().unwrap(),
        50.0,
        "the live lane took the edit"
    );
}

/// **A plugin lane hands its base, its offset and its range apart, never
/// their sum.** Range 0.2 to 0.8 (a span of 0.6), stopped, three blocks:
///
/// - **Base only**: a knob at 0.25 and no layer sends 0.25 and an offset of
///   0, and the range; a write to the knob (`store`) moves the base to
///   0.75 and nothing else, and a lane built with no knob refuses it.
/// - **Offset only**: a constant layer of depth 0.5 and no base (no knob,
///   no automation) sends no base and no offset, as it has no value, and
///   still the range.
/// - **Both**: the knob at 0.25 and the layer send the base 0.25 and the
///   offset `0.5 × 0.6 = 0.3`, the offset scaled by the span, and the
///   delivery rig reads their sum 0.55.
///
/// Spec: tutti.params.deliver#1
#[test]
fn a_plugin_lane_hands_base_offset_and_range_apart() {
    let run = |knob: Option<f64>, write: bool, layers: Vec<Layer>| {
        let config =
            ForeignLaneConfig::new(ParamId::new(3), program(None, layers), unit_line(0.2, 0.8));
        let (lane, controls) = match knob {
            Some(k) => config.knob(Normalized::of(k)).build(),
            None => config.build(),
        };
        let (mut ed, mut exec) = probes(128, &[], (0.0, 1.0));
        wire_sink(&mut ed, 1, lane, 2);
        ed.commit().expect("commits");
        let stopped = TransportPosition::new(false, TEMPO, Beat::new(0.0), None);
        let mut all = Vec::new();
        for n in 0..3 {
            if n == 2 && write {
                assert!(controls.store(Normalized::of(0.75)));
            }
            let got = block(&mut ed, &mut exec, &stopped, &TransportChanges::NONE, 128);
            append(&mut all, got);
        }
        (all, controls)
    };
    let konst = layer(1, beats(1.0), Waveform::Const(1.0), amount(0.5));
    let near = |got: &[f32], want: f64, what: &str| {
        for (f, &v) in got.iter().enumerate() {
            assert!((f64::from(v) - want).abs() < 1e-6, "{what}, frame {f}: {v}");
        }
    };
    let ranged = |all: &[Vec<f32>]| {
        near(&all[4], 0.2, "low bound");
        near(&all[5], 0.8, "high bound");
    };

    let (all, controls) = run(Some(0.25), true, vec![]);
    near(&all[2][..256], 0.25, "base");
    // The write is a ramp from the value in flight over one grid step.
    near(&all[2][256 + STEP..], 0.75, "base after the knob write");
    near(&all[3], 0.0, "offset");
    ranged(&all);
    assert_eq!(controls.value(), Some(Normalized::of(0.75)));

    let (all, controls) = run(None, false, vec![konst.clone()]);
    near(&all[2], 0.0, "no base");
    near(&all[3], 0.0, "no offset");
    assert!(all[1].iter().all(|&m| m == 0.0), "no segment sent");
    ranged(&all);
    assert!(!controls.store(Normalized::of(1.0)), "no knob");
    assert_eq!(controls.value(), None);

    let (all, _) = run(Some(0.25), false, vec![konst]);
    near(&all[2], 0.25, "base");
    near(&all[3], 0.3, "offset");
    near(&all[0], 0.55, "their sum, as the delivery rig reads it");
    ranged(&all);
}

/// **A plugin lane sends its range once at frame 0 of every block, and a piece
/// at rest only after a resync or an edit.** A steady lane (knob 0.25, a
/// constant layer) sends its base, its offset and its range on frame 0 of its
/// first block and exactly one range event on each block after; a resync
/// sends all three on the next block's first frame; a range edit rescales the
/// offset, a piece from the value in flight to the new one (a grid step, then
/// held).
///
/// Spec: tutti.params.deliver#1
#[test]
fn a_plugin_lane_sends_its_range_every_block_and_a_piece_after_a_resync_or_an_edit() {
    let konst = layer(1, beats(1.0), Waveform::Const(1.0), amount(0.5));
    let (lane, ranges) = ForeignLaneConfig::new(
        ParamId::new(3),
        program(None, vec![konst]),
        unit_line(0.0, 1.0),
    )
    .knob(Normalized::of(0.25))
    .build();
    let (mut ed, mut exec) = probes(128, &[], (0.0, 1.0));
    let tape = Tape::default();
    wire_taped(&mut ed, 1, lane, 2, &tape);
    ed.commit().expect("commits");
    let stopped = TransportPosition::new(false, TEMPO, Beat::new(0.0), None);
    let mut roll = || {
        block(&mut ed, &mut exec, &stopped, &TransportChanges::NONE, 128);
        tape.take()
    };
    assert_eq!(
        roll(),
        [(0, RANGE), (0, BASE), (0, OFFSET)],
        "everything, once"
    );
    assert_eq!(roll(), [(128, RANGE)], "one range event while steady");
    ranges.lane().resync();
    assert_eq!(
        roll(),
        [(256, RANGE), (256, BASE), (256, OFFSET)],
        "a resync sends all"
    );
    assert_eq!(roll(), [(384, RANGE)], "and then the range alone");
    ranges.publish_range(unit_line(0.0, 0.5));
    assert_eq!(
        roll(),
        [
            (512, RANGE),
            (512, BASE),
            (512, OFFSET),
            (512 + STEP as u64, BASE),
            (512 + STEP as u64, OFFSET),
        ],
        "the range, and the offset its span scales, ramped then held"
    );
}

/// **A constant layer (a macro) does not move.** A plugin lane whose one
/// layer is `Waveform::Const(1.0)` at depth 0.5 of a 0..1 range, on knob 0.25,
/// sends one piece at frame 0 and holds 0.75, rolling (the beat moves, so
/// a beat-clocked wave would walk the grid) and stopped with the layer on
/// a seconds clock (the play clock moves, so a seconds-clocked wave would
/// walk it), and stopped beside a beat-clocked sine (which holds while
/// stopped, at 0 on beat 0), also when that sine's `depth_by` is a
/// constant on a seconds clock: a macro costs the lane one held value, not
/// a piece every the control grid (`tutti_music::CONTROL_GRID`) frames.
#[test]
fn a_constant_layer_is_one_held_value() {
    let konst = |clock| layer(1, clock, Waveform::Const(1.0), amount(0.5));
    let sine = layer(2, beats(1.0), wave(LfoShape::Sine), amount(0.25));
    let scaled = Layer {
        depth_by: Some(DepthBy {
            clock: seconds(3.0),
            wave: Waveform::Const(1.0),
            amount: DepthBy::UNIT,
        }),
        ..sine.clone()
    };
    let cases = [
        (vec![konst(beats(1.0))], true),
        (vec![konst(seconds(3.0))], false),
        (vec![konst(seconds(3.0)), sine], false),
        (vec![konst(beats(1.0)), scaled], false),
    ];
    for (layers, rolling) in cases {
        let (mut ed, mut exec) = probes(128, &[], (0.0, 1.0));
        let p = program(None, layers);
        let lane = ForeignLaneConfig::new(ParamId::new(3), p, unit_line(0.0, 1.0))
            .knob(Normalized::of(0.25))
            .build()
            .0;
        wire_sink(&mut ed, 1, lane, 2);
        ed.commit().expect("commits");
        let mut host = Host::new();
        let stopped = TransportPosition::new(false, TEMPO, Beat::new(0.0), None);
        let mut all = Vec::new();
        for _ in 0..8 {
            if rolling {
                host.roll(&mut ed, &mut exec, 128, &mut all);
            } else {
                let got = block(&mut ed, &mut exec, &stopped, &TransportChanges::NONE, 128);
                append(&mut all, got);
            }
        }
        let marks: Vec<usize> = (0..all[1].len()).filter(|&f| all[1][f] != 0.0).collect();
        assert_eq!(marks, [0], "rolling {rolling}: one piece, at frame 0");
        assert!(
            all[0].iter().all(|&v| v == 0.75),
            "rolling {rolling}: knob + 0.5 × span"
        );
    }
}

/// What disturbs a plugin lane's walk in a block of `frames`.
#[derive(Clone, Copy, Debug)]
enum Disturbance {
    /// A rolling transport.
    None,
    /// A seek at every block's start, after a first block of 31 frames: the
    /// block starts off the control grid.
    Seek,
    /// A loop of 300 frames that wraps inside the block.
    LoopWrap,
    /// `MAX_TRANSPORT_CHANGES` seeks inside every block.
    Changes,
}

/// The most events one block of a plugin lane sent for its id over eight
/// blocks of `frames`, with a base move (a knob write), the program's offsets
/// (a sine layer) and the range (an edit) active, under `disturbance`.
fn most_events(frames: usize, disturbance: Disturbance) -> usize {
    let sine = layer(1, beats(1.0), wave(LfoShape::Sine), amount(0.5));
    let (lane, controls) = ForeignLaneConfig::new(
        ParamId::new(3),
        program(None, vec![sine]),
        unit_line(0.0, 1.0),
    )
    .knob(Normalized::of(0.25))
    .build();
    let (mut ed, mut exec) = probes(frames, &[], (0.0, 1.0));
    let tape = Tape::default();
    wire_taped(&mut ed, 1, lane, 2, &tape);
    ed.commit().expect("commits");
    let looping = LoopRange::new(Beat::new(0.0), Beat::new(300.0 / FPB));
    let mut clock = FrameClock::new(Beat::new(0.0), TEMPO, SampleRate::of(RATE));
    let seek = |n: u32, k: u32| {
        TransportPosition::new(
            true,
            TEMPO,
            Beat::new(0.05 + f64::from(n * 9 + k) * 0.01),
            None,
        )
    };
    if matches!(disturbance, Disturbance::Seek) {
        let t = TransportPosition::counted(true, TEMPO, clock.origin(), None);
        block(&mut ed, &mut exec, &t, &TransportChanges::NONE, 31);
        tape.take();
    }
    let mut most = 0;
    for n in 0..8u32 {
        if n == 3 {
            assert!(controls.store(Normalized::of(0.75)));
            controls.publish_range(unit_line(0.1, 0.9));
        }
        let mut changes = TransportChanges::NONE;
        let t = match disturbance {
            Disturbance::None => TransportPosition::counted(true, TEMPO, clock.origin(), None),
            Disturbance::Seek => seek(n, 0),
            Disturbance::LoopWrap => {
                TransportPosition::counted(true, TEMPO, clock.origin(), looping)
            }
            Disturbance::Changes => {
                for k in 1..=MAX_TRANSPORT_CHANGES {
                    let at = Offset::of(
                        Samples::new(k * frames / (MAX_TRANSPORT_CHANGES + 1) + 1),
                        Samples::new(frames),
                    );
                    changes.push(at, seek(n, k as u32)).expect("room");
                }
                seek(n, 0)
            }
        };
        block(&mut ed, &mut exec, &t, &changes, frames);
        clock.advance(
            Samples::new(frames),
            looping.filter(|_| matches!(disturbance, Disturbance::LoopWrap)),
        );
        most = most.max(tape.take().len());
    }
    most
}

/// **A plugin lane sends at most `PARAM_EVENTS_PER_ID.in_block` events for its
/// id in a block**, at any block length: the rate a delivery sizes its room
/// from follows the block. The block has a base move (a knob write), the
/// program's offsets (a sine layer) and the range (an edit) all active, and
/// every point a lane adds besides its grid: an unaligned seek (a frame-0
/// point off the grid at phase 31), a loop's wrap, and the most transport
/// changes a block holds.
///
/// Spec: tutti.params.deliver#1
#[test]
fn a_plugin_lane_sends_no_more_events_per_block_than_the_protocol_rate() {
    for disturbance in [
        Disturbance::None,
        Disturbance::Seek,
        Disturbance::LoopWrap,
        Disturbance::Changes,
    ] {
        for frames in [32, 100, 128, 1000, 4096] {
            let rate = PARAM_EVENTS_PER_ID.in_block(MaxBlock::of(Samples::new(frames)));
            let most = most_events(frames, disturbance);
            assert!(
                most <= rate,
                "{disturbance:?}: {most} events for one id in a block of {frames}, the rate is {rate}"
            );
        }
    }
}

/// **The protocol's rate counts the control grid's points**: a block of one
/// grid stride holds one point, so the rate's count grows by the two events of
/// a point (a base and an offset) for every further stride.
#[test]
fn the_param_event_rate_follows_the_control_grid() {
    let stride = tutti_music::CONTROL_GRID.stride() as usize;
    let at = |frames| PARAM_EVENTS_PER_ID.in_block(MaxBlock::of(Samples::new(frames)));
    assert_eq!(
        at(16 * stride) - at(8 * stride),
        2 * 8,
        "two events a grid point"
    );
}

/// **A plugin lane's off-grid points are bounded**: a block that offers more
/// program corners (a 700 Hz square's edges, 34 frames apart) and input
/// arrivals (24 steps of a read source, at frames off the grid) than
/// `MAX_TRANSPORT_CHANGES` still sends at most `PARAM_EVENTS_PER_ID.in_block`
/// events for its id, with at most `MAX_TRANSPORT_CHANGES` frames off the
/// grid, and an arrival past that budget is heard on the next grid frame,
/// never on its own.
///
/// Spec: tutti.params.deliver#1
#[test]
fn a_plugin_lane_bounds_its_off_grid_points_by_the_budget() {
    const BLOCK: usize = 1024;
    const ARRIVALS: u64 = 24;
    let (mut ed, mut exec) = probes(BLOCK, &[], (0.0, 1.0));
    let input = InputLayer {
        id: LayerId(2),
        source: SourceId::new(ParamId::new(7)),
        amount: amount(0.5),
    };
    let square = layer(1, seconds(700.0), wave(LfoShape::Square), amount(0.25));
    let program = ControlProgramBuilder::new()
        .layers(vec![square])
        .inputs(vec![input])
        .build()
        .expect("valid");
    let (lane, _controls) = ForeignLaneConfig::new(ParamId::new(3), program, unit_line(0.0, 1.0))
        .knob(Normalized::of(0.25))
        .build();
    let tape = Tape::default();
    wire_taped(&mut ed, 1, lane, 2, &tape);
    let step = |v| ParamSegment::by_id(ParamId::new(7), v, v, Samples::new(0));
    let blocks = 3u64;
    let arrival = |b: u64, k: u64| b * BLOCK as u64 + 33 + 20 * k;
    let plan = (0..blocks)
        .flat_map(|b| (0..ARRIVALS).map(move |k| (arrival(b, k), k)))
        .map(|(at, k)| (at, step(0.1 + k as f64 / 100.0)))
        .collect();
    ed.insert(NodeKey(5), "feed", ForkByClone(Feed { plan }));
    feed_into(&mut ed, 5, 1);
    ed.commit().expect("commits");
    let stopped = TransportPosition::new(false, TEMPO, Beat::new(0.0), None);
    let budget = PARAM_EVENTS_PER_ID.in_block(MaxBlock::of(Samples::new(BLOCK)));
    let grid = STEP as u64;
    for b in 0..blocks {
        block(&mut ed, &mut exec, &stopped, &TransportChanges::NONE, BLOCK);
        let events = tape.take();
        assert!(
            events.len() <= budget,
            "block {b}: {} events, the rate is {budget}",
            events.len()
        );
        let mut off_grid: Vec<u64> = events
            .iter()
            .map(|&(frame, _)| frame)
            .filter(|frame| frame % grid != 0)
            .collect();
        off_grid.dedup();
        assert!(
            off_grid.len() <= MAX_TRANSPORT_CHANGES,
            "block {b}: points off the grid at {off_grid:?}"
        );
        // The arrivals past the budget are no point of their own: the lane
        // sends nothing at their frame and sends on the next grid frame.
        let late = (0..ARRIVALS)
            .map(|k| arrival(b, k))
            .filter(|at| !off_grid.contains(at) && *at > off_grid.last().copied().unwrap_or(0));
        for at in late.filter(|at| (at + 1) % BLOCK as u64 != 0) {
            let next = at.next_multiple_of(grid);
            assert!(
                events.iter().all(|&(frame, _)| frame != at),
                "block {b}: a point at the arrival {at} past the budget"
            );
            assert!(
                events.iter().any(|&(frame, _)| frame == next),
                "block {b}: no point at the grid frame {next} after the arrival {at}"
            );
        }
    }
}
