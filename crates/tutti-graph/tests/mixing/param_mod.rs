//! Compiler-owned param ports:
//! a node declares its params in its `Shape`, a spec drives each from at
//! most one event output (a control lane's), and the compiler fuses
//! the source's ramps and segments, the base and the clamp into one step of
//! the node's op.
//!
//! What is pinned here:
//!
//! - an unconnected param reads its base, never 0;
//! - an event source's value is clamped to the port's range, frame by frame;
//! - an event source replaces the base from its first event (a first ramp
//!   from the base); connecting a second one replaces the first;
//! - a base move under a source that has not spoken ramps over the declick;
//! - connecting and disconnecting a source at runtime crossfades instead of
//!   stepping;
//! - a step or a `ParamRamp` lands on its frame; a shaped ramp hits its
//!   analytic value at every frame and hands over on its frame when
//!   interrupted;
//! - a node that cannot say its base is never driven;
//! - a unit's first block (an insert, a replace, a fork) is not declicked;
//! - an event source's held value survives an edit to its node's other
//!   ports, and a PDC delay appearing on (or growing on) its path;
//! - a fork whose source sends its value on its first block (as a control
//!   lane does) reads that value from frame 0;
//! - a curve segment (`ParamSegment`) hits its analytic value at every
//!   frame across blocks of any length, hands over on its frame when
//!   interrupted, and is clamped by a range without being rewritten;
//! - a NaN range is refused; removing a driven node leaves the graph
//!   committable;
//! - a parallel render and the one-participant render agree bit for bit on random
//!   driven graphs (steps, ramps, shaped ramps and curve segments among
//!   their sources), across recompiles, base moves, latency changes and
//!   regenerations.
//!
//! A param takes no audio-rate source, and one port takes one source: a lane
//! sums and shapes before it sends, and audio-rate modulation is a node's own
//! audio input. The sample-accuracy contract row is
//! `tests/executor/contract.rs`'s `param_echo`, and the allocation gate
//! `tests/rt_no_alloc.rs`'s `modulated_params_are_allocation_free`.

use tutti_graph::testing::WireDeclared;

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use tutti_buffers::MaxBlock;
use tutti_fixtures::{cycle_blocks, fixed_blocks};
use tutti_graph::EdgeId;
use tutti_graph::testing as common;
use tutti_graph::{Curvature, Exponent, RangeView};

use proptest::prelude::*;
use tutti_buffers::ChannelLayout;
use tutti_graph::NodeKey;
use tutti_graph::{
    Cx, Editor, EventOutputPort, Executor, ForkByClone, ForkTarget, Io, Law, Node, ParamEvent,
    ParamIn, ParamInput, ParamRamp, ParamRangeError, ParamSegment, Prepare, Shape, Status,
    Unforkable,
};
use tutti_graph::{Edge, InputPort, OutputPort, PortSource};
use tutti_units::ParamRange;
use tutti_units::{Hz, Latency, ParamKey, Q, Real, SampleRate, Samples, UnitParam};

const RATE: SampleRate = SampleRate::SR_48K;

/// `DECLICK` in frames at [`RATE`].
fn declick() -> usize {
    tutti_graph::declick_frames(RATE).get()
}

/// The smootherstep `x³(6x² − 15x + 10)` at frame `j` of an `n`-frame fade,
/// `x = (j + 1) / (n + 1)`, written out in `f64`.
fn smootherstep(j: usize, n: usize) -> f64 {
    let x = (j + 1) as f64 / (n + 1) as f64;
    x * x * x * (6.0 * x * x - 15.0 * x + 10.0)
}

fn prepare(max: usize) -> Prepare {
    Prepare::new(RATE, MaxBlock::of(Samples::new(max)))
}

/// A base cell, as a node's `Param<U>` would hand it out.
#[derive(Clone, Default)]
struct Cell(Arc<AtomicU32>);

impl Cell {
    fn new(v: f32) -> Self {
        Self(Arc::new(AtomicU32::new(v.to_bits())))
    }
    fn get(&self) -> f32 {
        f32::from_bits(self.0.load(Ordering::Acquire))
    }
    fn set(&self, v: f32) {
        self.0.store(v.to_bits(), Ordering::Release);
    }
}

/// Declares `Cutoff` and `Q`. Writes param 0's value at every frame to
/// output 0 and param 1's to output 1 (a param reading its base writes the
/// base as it stands, one load per block), and on output 2 which params read
/// frames (bit `k`). Its one audio input is ignored: it is there for a PDC
/// sibling. Returns `Modified`, so it is never skipped.
#[derive(Clone)]
struct Probe {
    bases: [Cell; 2],
    /// Answer `param_base` (a node that cannot say is never driven).
    answers: bool,
    /// The params it declares, in port order (`Cutoff, Q` unless
    /// [`reversed`](Self::reversed)).
    declared: [UnitParam; 2],
    /// A third readout: its params' corners ([`ParamInput::corners`]), 1 on
    /// each of port 0's corner frames plus 2 on each of port 1's.
    corners: bool,
    /// How often the executor asked each port's base (`param_base`).
    asked: [Arc<AtomicU32>; 2],
}

impl Probe {
    fn new(cutoff: &Cell, q: &Cell) -> Self {
        Self {
            bases: [cutoff.clone(), q.clone()],
            answers: true,
            declared: [UnitParam::Cutoff, UnitParam::Q],
            corners: false,
            asked: Default::default(),
        }
    }

    /// With the corners readout.
    fn with_corners(mut self) -> Self {
        self.corners = true;
        self
    }

    /// Declaring `Q, Cutoff`: port 0 is `Q`, read from `q`, and written to
    /// output 0.
    fn reversed(cutoff: &Cell, q: &Cell) -> Self {
        Self {
            bases: [q.clone(), cutoff.clone()],
            answers: true,
            declared: [UnitParam::Q, UnitParam::Cutoff],
            corners: false,
            asked: Default::default(),
        }
    }
}

impl Node for Probe {
    fn shape(&self) -> Shape {
        // Output 0 is its main channel, which a bypass passes its input to;
        // the other two are readouts.
        Shape::buses(
            tutti_graph::Buses::unassigned(ChannelLayout::MONO),
            tutti_graph::Buses::unassigned(ChannelLayout::MONO),
        )
        .ports(
            ChannelLayout::MONO,
            ChannelLayout::from_count(if self.corners { 4 } else { 3 }),
        )
        .params(&self.declared)
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
        // Outputs 1 and 2 are the ports past the main bus.
        let readouts = self.shape().spare_out().expect("two readouts");
        // Writes param `p` (its base, its smoothed base or its frames) to
        // `out`; whether it was driven.
        let write = |out: &mut [f32], p: ParamInput<'_>, base: f32| match p {
            ParamInput::Base => {
                out.fill(base);
                false
            }
            ParamInput::Smoothing { narrow: v, .. } => {
                out.copy_from_slice(v);
                false
            }
            ParamInput::Frames { narrow: v, .. } => {
                out.copy_from_slice(v);
                true
            }
        };
        let (p0, p1) = (io.param(0), io.param(1));
        let mut framed = u32::from(write(io.output(0), p0, self.bases[0].get()));
        framed |= u32::from(write(
            io.bus_output(readouts).get(0),
            p1,
            self.bases[1].get(),
        )) << 1;
        io.bus_output(readouts).get(1).fill(framed as f32);
        if self.corners {
            let mut bus = io.bus_output(readouts);
            let out = bus.get(2);
            out.fill(0.0);
            for (k, p) in [p0, p1].into_iter().enumerate() {
                for &c in p.corners() {
                    out[c as usize] += (1 << k) as f32;
                }
            }
        }
        Status::Modified
    }
    fn reset(&mut self) {}
    fn param_base(&self, port: usize) -> Option<f64> {
        if let Some(asked) = self.asked.get(port) {
            asked.fetch_add(1, Ordering::Relaxed);
        }
        (self.answers && port < 2).then(|| f64::from(self.bases[port].get()))
    }
}

/// A step of `param` to `value` (a zero-length ramp) at `offset`.
fn step(offset: tutti_graph::Offset, param: UnitParam, value: f64) -> ParamEvent {
    let ramp = match param {
        UnitParam::Q => ParamRamp::new(ParamKey::<Q>::Q, Q::new(value), Samples::new(0)),
        _ => ParamRamp::new(ParamKey::<Hz>::CUTOFF, Hz::new(value), Samples::new(0)),
    };
    ParamEvent::ramp(offset, ramp)
}

/// A deterministic signal in `[-1, 1]` of the absolute frame, stepping
/// every frame (so a mistimed read shows).
fn signal_at(seed: u64, frame: u64) -> f64 {
    let h = frame.wrapping_add(1).wrapping_mul(seed | 1).rotate_left(17) ^ seed;
    (h % 201) as f64 / 100.0 - 1.0
}

/// The `f32` word a port hears of `signal_at`: the one narrowing.
fn signal_word(seed: u64, frame: u64) -> f32 {
    signal_at(seed, frame) as f32
}

/// A source stepping `Cutoff` and `Q` to `signal_at(seed, frame)` on every
/// frame, and writing the same signal to its one audio output (what a PDC
/// sibling is fed).
#[derive(Clone)]
struct Signal {
    seed: u64,
}

impl Signal {
    const SHAPE: Shape = Shape::source_unassigned(ChannelLayout::MONO)
        .events(0, 1)
        .param_events()
        .event_capacity(tutti_graph::testing::cap_of(256));
    const OUT: tutti_graph::OutEvents = Self::SHAPE.event_output(0).expect("declared");
}

impl Node for Signal {
    fn shape(&self) -> Shape {
        Self::SHAPE
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, cx: &Cx<'_>, mut io: Io<'_>) -> Status {
        let start = cx.env.frame.get();
        for i in 0..io.frames() {
            let v = signal_at(self.seed, start + i as u64);
            // The audio output is an `f32` sample.
            io.output(0)[i] = v as f32;
            let o = io.offset(i).expect("inside");
            for p in [UnitParam::Cutoff, UnitParam::Q] {
                let _ = io.event_out(Self::OUT).push_param(step(o, p, v));
            }
        }
        Status::Modified
    }
    fn reset(&mut self) {}
}

/// A source stepping `Cutoff` and `Q` to `value` at the start of every block
/// (a constant a port hears whenever it starts listening).
#[derive(Clone)]
struct Hold {
    value: f64,
}

impl Hold {
    const SHAPE: Shape = Shape::EMPTY
        .events(0, 1)
        .param_events()
        .event_capacity(tutti_graph::testing::cap_of(4));
    const OUT: tutti_graph::OutEvents = Self::SHAPE.event_output(0).expect("declared");
}

impl Node for Hold {
    fn shape(&self) -> Shape {
        Self::SHAPE
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
        let o = io.offset(0).expect("a block has a frame");
        for p in [UnitParam::Cutoff, UnitParam::Q] {
            let _ = io.event_out(Self::OUT).push_param(step(o, p, self.value));
        }
        Status::Silent
    }
    fn reset(&mut self) {}
}

/// A pure delay of `n` frames, declared as processing latency: the PDC
/// sibling.
struct Lag {
    n: usize,
    ring: Vec<f32>,
    pos: usize,
}

impl Lag {
    fn new(n: usize) -> Self {
        Self {
            n,
            ring: vec![0.0; n.max(1)],
            pos: 0,
        }
    }
}

impl Node for Lag {
    fn shape(&self) -> Shape {
        Shape::through_unassigned(ChannelLayout::MONO).latency(Latency::new(Samples::new(self.n)))
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
        for i in 0..io.frames() {
            let x = io.input(0)[i];
            if self.n == 0 {
                io.output(0)[i] = x;
                continue;
            }
            io.output(0)[i] = self.ring[self.pos];
            self.ring[self.pos] = x;
            self.pos = (self.pos + 1) % self.n;
        }
        Status::Modified
    }
    fn reset(&mut self) {
        self.ring.fill(0.0);
        self.pos = 0;
    }
}

/// Sends one `ParamRamp` per `(absolute frame, param, target, length)`, and
/// each `(absolute frame, segment)`, on its frame, in frame order whatever
/// the plans' order.
/// The events a block of [`Ramps`] may write.
const EVENT_ROOM: u16 = 64;

#[derive(Clone)]
struct Ramps {
    plan: Vec<(u64, UnitParam, f64, usize)>,
    /// Curve segments, each on its absolute frame (after the frame's
    /// ramps).
    segs: Vec<(u64, ParamSegment)>,
    /// Ramps built whole (a shaped one), each on its absolute frame (after
    /// the frame's `plan` ramps, before its segments).
    shaped: Vec<(u64, ParamRamp)>,
    /// The block's events in frame order, reserved in `prepare` for the
    /// event output's room.
    events: Vec<ParamEvent>,
}

impl Ramps {
    /// Steps (zero-length ramps) only.
    fn steps(steps: &[(u64, UnitParam, f64)]) -> Self {
        Self {
            plan: steps.iter().map(|&(at, p, v)| (at, p, v, 0)).collect(),
            segs: Vec::new(),
            shaped: Vec::new(),
            events: Vec::new(),
        }
    }
}

impl Ramps {
    const SHAPE: Shape = Shape::EMPTY
        .events(0, 1)
        .param_events()
        .event_capacity(tutti_graph::testing::cap_of(EVENT_ROOM as u32));
    const OUT: tutti_graph::OutEvents = Self::SHAPE.event_output(0).expect("declared");
}

impl Node for Ramps {
    fn shape(&self) -> Shape {
        Self::SHAPE
    }
    fn prepare(&mut self, _: &Prepare) {
        self.events.reserve(usize::from(EVENT_ROOM));
    }
    fn process(&mut self, cx: &Cx<'_>, mut io: Io<'_>) -> Status {
        let start = cx.env.frame.get();
        let inside = |at: u64| at >= start && at < start + io.frames() as u64;
        self.events.clear();
        // Each event is placed after the ones at its frame or before, so the
        // block's events end in frame order (ramps before segments on one
        // frame, each in plan order) without a sort's scratch allocation.
        let place = |events: &mut Vec<ParamEvent>, e: ParamEvent| {
            let at = events.partition_point(|x| x.offset <= e.offset);
            events.insert(at, e);
        };
        for &(at, param, target, len) in &self.plan {
            if !inside(at) {
                continue;
            }
            let ramp = match param {
                UnitParam::Q => ParamRamp::new(ParamKey::<Q>::Q, Q::new(target), Samples::new(len)),
                _ => ParamRamp::new(ParamKey::<Hz>::CUTOFF, Hz::new(target), Samples::new(len)),
            };
            let offset = io.offset((at - start) as usize).expect("inside");
            place(&mut self.events, ParamEvent::ramp(offset, ramp));
        }
        for &(at, ramp) in &self.shaped {
            if inside(at) {
                let offset = io.offset((at - start) as usize).expect("inside");
                place(&mut self.events, ParamEvent::ramp(offset, ramp));
            }
        }
        for &(at, seg) in &self.segs {
            if inside(at) {
                let offset = io.offset((at - start) as usize).expect("inside");
                place(&mut self.events, ParamEvent::segment(offset, seg));
            }
        }
        for e in self.events.drain(..) {
            let _ = io.event_out(Self::OUT).push_param(e);
        }
        Status::Silent
    }
    fn reset(&mut self) {}
}

fn port(node: u64, port: u16) -> OutputPort {
    OutputPort::new(NodeKey(node), port)
}

/// Event output 0 of `node`.
fn ev(node: u64) -> EventOutputPort {
    EventOutputPort::new(NodeKey(node), 0)
}

fn param(node: u64, p: UnitParam) -> ParamIn {
    ParamIn {
        node: NodeKey(node),
        param: p.into(),
    }
}

const PROBE: u64 = 10;

/// An editor with a `Probe` at [`PROBE`] whose three outputs are the graph's.
fn probe_graph(max: usize, cutoff: &Cell, q: &Cell) -> (Editor, Executor) {
    let (mut ed, exec) = Editor::new(prepare(max));
    ed.insert(NodeKey(PROBE), "probe", Unforkable(Probe::new(cutoff, q)));
    ed.wire_declared_outputs((0..3).map(|c| PortSource::Node(port(PROBE, c))))
        .unwrap();
    (ed, exec)
}

/// Render `frames` in blocks of `block`, returning the three outputs.
fn render(exec: &mut Executor, ed: &mut Editor, frames: usize, block: usize) -> [Vec<f32>; 3] {
    let mut out: [Vec<f32>; 3] = Default::default();
    let mut done = 0;
    while done < frames {
        let n = block.min(frames - done);
        let b = common::block(exec, n, 3);
        ed.collect();
        for (o, x) in out.iter_mut().zip(b) {
            o.extend(x);
        }
        done += n;
    }
    out
}

/// An unconnected param reads its base: `Io::param` says `Base`, and the
/// node's own control is what sounds — never 0. A range with no source is
/// still no modulation.
#[test]
fn an_unconnected_param_reads_its_base_never_zero() {
    let (cutoff, q) = (Cell::new(440.0), Cell::new(0.7));
    let (mut ed, mut exec) = probe_graph(64, &cutoff, &q);
    ed.set_param_range(
        param(PROBE, UnitParam::Cutoff),
        tutti_graph::testing::line(0.0, 100.0),
    )
    .expect("a range");
    ed.commit().expect("commits");
    let out = render(&mut exec, &mut ed, 300, 64);
    assert!(out[0].iter().all(|&x| x == 440.0), "the base, unclamped");
    assert!(out[1].iter().all(|&x| x == 0.7));
    assert!(out[2].iter().all(|&x| x == 0.0), "no param read frames");
}

/// An event source's value reaches the param sample for sample, from the
/// port's first frame, and is clamped to the port's range: an unbounded
/// port reads the source exactly, a bounded one reads it clamped.
///
/// A port has one event source (a lane sums and shapes before it sends), so the
/// clamp and the per-frame timing are the properties held here.
#[test]
fn an_event_sources_value_is_clamped_to_the_range() {
    let (cutoff, q) = (Cell::new(100.0), Cell::new(1.0));
    let (mut ed, mut exec) = probe_graph(64, &cutoff, &q);
    ed.insert(NodeKey(1), "sig", Unforkable(Signal { seed: 7 }));
    {
        ed.connect_param(param(PROBE, UnitParam::Cutoff), ev(1))
            .unwrap();
        ed.connect_param(param(PROBE, UnitParam::Q), ev(1)).unwrap();
    }
    ed.set_param_range(
        param(PROBE, UnitParam::Q),
        tutti_graph::testing::line(-0.5, 0.5),
    )
    .expect("a range");
    ed.commit().expect("commits");
    let out = render(&mut exec, &mut ed, 500, 64);
    #[allow(clippy::needless_range_loop, reason = "three outputs at one frame")]
    for i in 0..500 {
        let a = signal_word(7, i as u64);
        assert_eq!(out[0][i], a, "frame {i}: the source, unbounded");
        assert_eq!(out[1][i], a.clamp(-0.5, 0.5), "frame {i}: clamped");
        assert_eq!(out[2][i], 3.0, "both params read frames");
    }
    assert!(
        out[1].contains(&0.5) && out[1].contains(&-0.5),
        "the clamp was exercised at both ends"
    );
}

/// A base moved under a source that has not spoken yet ramps linearly over
/// the declick, as an unconnected port's does: frame `j` of `n` is
/// `from + (to - from) * (j + 1) / n`, across blocks, landing on the new
/// base. The port is smoothed, not driven.
#[test]
fn a_base_move_under_a_silent_source_ramps_over_the_declick() {
    let (cutoff, q) = (Cell::new(100.0), Cell::new(1.0));
    let (mut ed, mut exec) = probe_graph(64, &cutoff, &q);
    ed.insert(NodeKey(1), "quiet", Unforkable(Ramps::steps(&[])));
    ed.connect_param(param(PROBE, UnitParam::Cutoff), ev(1))
        .unwrap();
    ed.commit().expect("commits");
    let _ = render(&mut exec, &mut ed, 512, 64);
    cutoff.set(200.0);
    let n = declick();
    let out = render(&mut exec, &mut ed, n + 64, 64);
    for (j, &x) in out[0].iter().enumerate().take(n - 1) {
        let want = 100.0 + 100.0 * ((j + 1) as f64 / n as f64);
        assert_eq!(x, want as f32, "frame {j}");
    }
    assert!(
        out[0][n - 1..].iter().all(|&x| x == 200.0),
        "the new base from the ramp's last frame"
    );
    assert!(out[2].iter().all(|&x| x == 0.0), "never driven");
}

/// A port with an event source delivers `Frames` only through its connect's
/// declick and from its source's first event on; before that, and once
/// the disconnect's declick is over, it reads `Base`.
#[test]
fn a_connected_param_reads_frames_through_its_declick_and_once_its_source_has_spoken() {
    const BLOCK: usize = 64;
    // The first block after the connect's fade, then three blocks on which the
    // source has not spoken, then the block of the ramp.
    let after = (declick() / BLOCK + 1) * BLOCK;
    let spoken = after + 3 * BLOCK;
    let (cutoff, q) = (Cell::new(100.0), Cell::new(1.0));
    let (mut ed, mut exec) = probe_graph(BLOCK, &cutoff, &q);
    // One ramp, 10 frames long, inside the block at `spoken` after the connect
    // (the undriven block renders first, so its frames are offset by one block).
    let ramps = Ramps {
        plan: vec![((spoken + BLOCK) as u64 + 4, UnitParam::Cutoff, 300.0, 10)],
        segs: Vec::new(),
        shaped: Vec::new(),
        events: Vec::new(),
    };
    ed.insert(NodeKey(1), "ramp", Unforkable(ramps));
    ed.commit().expect("commits");
    let undriven = render(&mut exec, &mut ed, BLOCK, BLOCK);
    assert!(
        undriven[0].iter().all(|&x| x == 100.0),
        "no source: the base"
    );
    assert!(undriven[2].iter().all(|&x| x == 0.0), "no source: Base");

    let at = param(PROBE, UnitParam::Cutoff);
    ed.connect_param(at, ev(1)).unwrap();
    ed.commit().expect("connects");
    let out = render(&mut exec, &mut ed, spoken + 5 * BLOCK, BLOCK);
    let at_rest = spoken + 4 + 10;
    for (i, &framed) in out[2].iter().enumerate() {
        // A block's port state is the state at its start: the block the declick
        // ends in still delivers.
        let want = if (after..spoken).contains(&i) {
            0.0
        } else {
            1.0
        };
        assert_eq!(
            framed, want,
            "frame {i}: Frames through the declick (frames 0..{after}) and from the first \
             event's block (frame {spoken}) on, Base between"
        );
    }
    assert!(
        // The connect's crossfade between equal values, to within f32 rounding.
        out[0][..spoken].iter().all(|&x| (x - 100.0).abs() < 1e-3),
        "before its first event the source leaves the base"
    );
    assert_eq!(
        out[0][spoken + 4 + 9],
        300.0,
        "the ramp lands on its last frame"
    );
    assert!(
        out[0][at_rest..].iter().all(|&x| x == 300.0),
        "at rest, blocks after the ramp ended, every frame is its end value"
    );

    assert!(ed.disconnect_param(at, ev(1)));
    ed.commit().expect("disconnects");
    let off = render(&mut exec, &mut ed, spoken + BLOCK, BLOCK);
    assert_eq!(off[2][0], 1.0, "Frames through the disconnect's declick");
    assert_eq!(*off[2].last().expect("rendered"), 0.0, "Base again");
    assert_eq!(*off[0].last().expect("rendered"), 100.0, "on the base");
}

/// A source that never sends an event is not a source: its port reads
/// `Base`, at the base's value, on every block after the connect's declick.
#[test]
fn a_silent_source_leaves_its_port_on_the_base_after_the_declick() {
    const BLOCK: usize = 64;
    let after = (declick() / BLOCK + 1) * BLOCK;
    let (cutoff, q) = (Cell::new(100.0), Cell::new(1.0));
    let (mut ed, mut exec) = probe_graph(BLOCK, &cutoff, &q);
    ed.insert(NodeKey(1), "silent", Unforkable(Ramps::steps(&[])));
    ed.commit().expect("commits");
    // A port's first block has nothing to fade from; the connect follows a run block.
    let first = render(&mut exec, &mut ed, BLOCK, BLOCK);
    assert!(first[2].iter().all(|&x| x == 0.0), "no source: Base");
    ed.connect_param(param(PROBE, UnitParam::Cutoff), ev(1))
        .unwrap();
    ed.commit().expect("connects");
    let out = render(&mut exec, &mut ed, after + 12 * BLOCK, BLOCK);
    for (i, &framed) in out[2].iter().enumerate() {
        let want = if i / BLOCK * BLOCK < declick() {
            1.0
        } else {
            0.0
        };
        assert_eq!(framed, want, "frame {i}: Frames only through the declick");
    }
    assert!(
        out[0].iter().all(|&x| (x - 100.0).abs() < 1e-3),
        "the base throughout, to within f32 rounding"
    );
    assert!(
        out[0][after..].iter().all(|&x| x == 100.0),
        "past the declick the port reads the base itself"
    );
}

/// Connecting a source at full swing, and disconnecting it, crossfade over
/// `DECLICK`: no frame-to-frame step larger than the fade's
/// steepest slope (the smootherstep's, `15/8` per fade length), and a disconnected param is back on its base (`Base`) once the
/// fade is over.
#[test]
fn connecting_and_disconnecting_at_runtime_does_not_click() {
    let (cutoff, q) = (Cell::new(0.0), Cell::new(0.0));
    let (mut ed, mut exec) = probe_graph(64, &cutoff, &q);
    ed.insert(NodeKey(1), "one", Unforkable(Hold { value: 1.0 }));
    ed.commit().expect("commits");
    let mut all = render(&mut exec, &mut ed, 128, 64)[0].clone();

    let at = param(PROBE, UnitParam::Cutoff);
    ed.connect_param(at, ev(1)).unwrap();
    ed.commit().expect("connects");
    let on = render(&mut exec, &mut ed, 1024, 64);
    assert_eq!(*on[0].last().expect("rendered"), 1.0, "fully driven");
    all.extend(&on[0]);

    assert!(ed.disconnect_param(at, ev(1)));
    ed.commit().expect("disconnects");
    let off = render(&mut exec, &mut ed, 1024, 64);
    assert_eq!(*off[0].last().expect("rendered"), 0.0, "back on the base");
    assert_eq!(*off[2].last().expect("rendered"), 0.0, "reading Base again");
    all.extend(&off[0]);

    let slope = 1.875 / declick() as f32 + 1e-6;
    for (i, w) in all.windows(2).enumerate() {
        assert!(
            (w[1] - w[0]).abs() <= slope,
            "a step of {} at frame {}: a click",
            w[1] - w[0],
            i + 1
        );
    }
}

/// A port first driven after the unit has run undriven for many blocks is
/// still a connection, not a first block: the first driven block fades from
/// the base. The unit's one first block is the earliest block it ran, whatever
/// the plan then drove, so a port that spent it undriven is not fresh when a
/// lane arrives. The step asks the node the base of every port the graph
/// smooths in every block, to see it move.
#[test]
fn a_port_first_driven_blocks_after_the_units_first_fades_from_its_base() {
    const BLOCK: usize = 64;
    let (cutoff, q) = (Cell::new(0.25), Cell::new(0.5));
    let (mut ed, mut exec) = Editor::new(prepare(BLOCK));
    let probe = Probe::new(&cutoff, &q);
    let asked = probe.asked.clone();
    let asks = || asked.each_ref().map(|a| a.load(Ordering::Relaxed));
    ed.insert(NodeKey(PROBE), "probe", Unforkable(probe));
    ed.wire_declared_outputs((0..3).map(|c| PortSource::Node(port(PROBE, c))))
        .unwrap();
    ed.insert(NodeKey(1), "one", Unforkable(Hold { value: 1.0 }));
    ed.commit().expect("commits");
    let undriven = render(&mut exec, &mut ed, 5 * BLOCK, BLOCK);
    assert!(undriven[0].iter().all(|&x| x == 0.25), "the base");
    assert_eq!(asks(), [5, 5], "every block asked both smoothed ports");

    ed.connect_param(param(PROBE, UnitParam::Cutoff), ev(1))
        .unwrap();
    ed.commit().expect("connects");
    let d = declick();
    let out = render(&mut exec, &mut ed, BLOCK, BLOCK);
    // Frame `j` of the fade is `base · (1 - s) + 1 · s`, `s` the smootherstep
    // at `(j + 1) / (d + 1)`: it starts at the base, not at the source.
    for (j, &v) in out[0].iter().enumerate() {
        let s = smootherstep(j, d);
        let want = 0.25 * (1.0 - s) + s;
        assert!(
            (f64::from(v) - want).abs() < 1e-5,
            "frame {j}: {v}, want {want}"
        );
    }
    assert!(out[0][0] < 0.26, "frame 0 is the base, not the source");
    assert!(out[1].iter().all(|&x| x == 0.5), "Q was never driven");
    assert_eq!(asks(), [6, 6], "every block asked both smoothed ports");
}

/// A step lands on its frame: a zero-length `ParamRamp` at frame `k`
/// reaches the param at `k` exactly, under block sizes that put `k`
/// anywhere in its block; a ramp of `len` frames lands on its target at
/// `k + len - 1`.
#[test]
fn a_modulation_step_lands_on_its_frame() {
    for block in [1usize, 7, 63, 64, 65, 128] {
        for k in [300u64, 301, 383, 384, 400] {
            let (cutoff, q) = (Cell::new(0.0), Cell::new(0.0));
            let (mut ed, mut exec) = probe_graph(128, &cutoff, &q);
            ed.insert(
                NodeKey(2),
                "ramps",
                Unforkable(Ramps {
                    plan: vec![
                        (k, UnitParam::Cutoff, 2.0, 0),
                        (k, UnitParam::Q, 3.0, 0),
                        (k + 20, UnitParam::Q, 5.0, 8),
                    ],
                    segs: Vec::new(),
                    shaped: Vec::new(),
                    events: Vec::new(),
                }),
            );
            {
                ed.connect_param(param(PROBE, UnitParam::Cutoff), ev(2))
                    .unwrap();
                ed.connect_param(param(PROBE, UnitParam::Q), ev(2)).unwrap();
            }
            ed.commit().expect("commits");
            let out = render(&mut exec, &mut ed, 512, block);
            let k = k as usize;
            let ctx = format!("block {block}, step at {k}");
            assert_eq!(out[0][k - 1], 0.0, "{ctx}: before the step");
            assert_eq!(out[0][k], 2.0, "{ctx}: the step on its frame");
            assert_eq!(out[1][k - 1], 0.0, "{ctx}: before the ramp");
            assert_eq!(out[1][k], 3.0, "{ctx}: a zero-length ramp on its frame");
            assert_eq!(
                out[1][k + 20],
                3.0 + 2.0 / 8.0,
                "{ctx}: the ramp's first step"
            );
            assert!(out[1][k + 26] < 5.0, "{ctx}: not there early");
            assert_eq!(out[1][k + 27], 5.0, "{ctx}: on target on its last frame");
        }
    }
}

/// A node that cannot say its base is never driven, whatever is connected:
/// it keeps reading `Base`, so a param is never driven from a base of 0.
#[test]
fn a_node_without_a_base_is_never_modulated() {
    let (cutoff, q) = (Cell::new(440.0), Cell::new(1.0));
    let (mut ed, mut exec) = Editor::new(prepare(64));
    let mut probe = Probe::new(&cutoff, &q);
    probe.answers = false;
    ed.insert(NodeKey(PROBE), "probe", Unforkable(probe));
    ed.wire_declared_outputs((0..3).map(|c| PortSource::Node(port(PROBE, c))))
        .unwrap();
    ed.insert(NodeKey(1), "one", Unforkable(Hold { value: 1.0 }));
    ed.connect_param(param(PROBE, UnitParam::Cutoff), ev(1))
        .unwrap();
    ed.commit().expect("commits");
    let out = render(&mut exec, &mut ed, 256, 64);
    assert!(out[0].iter().all(|&x| x == 440.0));
    assert!(out[2].iter().all(|&x| x == 0.0));
}

/// A param the node does not declare, or a source port the node does not
/// have, is refused at the call, naming it.
#[test]
fn undeclared_params_and_missing_sources_are_refused() {
    let (cutoff, q) = (Cell::new(0.0), Cell::new(0.0));
    let (mut ed, _exec) = probe_graph(64, &cutoff, &q);
    ed.insert(NodeKey(1), "sig", Unforkable(Signal { seed: 1 }));
    // An undeclared param is refused at the call (the compile-level
    // `UnknownParam` is pinned over a hand-built spec in
    // `mix_driven::the_mix_port_is_refused_as_a_param_is`).
    assert_eq!(
        ed.connect_param(param(PROBE, UnitParam::Drive), ev(1)),
        Err(tutti_graph::WireError::Missing(
            tutti_graph::MissingSource::Param {
                node: NodeKey(PROBE),
                param: UnitParam::Drive.into(),
            }
        )),
    );
    // A source port the node does not have is refused at the call.
    assert_eq!(
        ed.connect_param(
            param(PROBE, UnitParam::Cutoff),
            EventOutputPort::new(NodeKey(1), 3),
        ),
        Err(tutti_graph::WireError::Missing(
            tutti_graph::MissingSource::EventPort {
                node: NodeKey(1),
                port: 3,
                width: 1,
            }
        )),
    );
}

/// Removing a node drops every param edge that names it: the ports it
/// drove lose their source, and the ports other nodes drive keep theirs —
/// so the value never names a node the graph no longer holds.
#[test]
fn removing_a_node_drops_its_param_edges() {
    let (cutoff, q) = (Cell::new(0.0), Cell::new(0.0));
    let (mut ed, mut exec) = probe_graph(64, &cutoff, &q);
    ed.insert(NodeKey(1), "a", Unforkable(Signal { seed: 3 }));
    ed.insert(NodeKey(2), "b", Unforkable(Signal { seed: 5 }));
    ed.connect_param(param(PROBE, UnitParam::Cutoff), ev(1))
        .unwrap();
    ed.connect_param(param(PROBE, UnitParam::Q), ev(2)).unwrap();
    ed.commit().expect("commits");
    let _ = render(&mut exec, &mut ed, 64, 64);

    ed.remove(NodeKey(1));
    let params = &ed.spec().params;
    assert_eq!(
        params.get(&param(PROBE, UnitParam::Cutoff)).copied(),
        None,
        "the removed node's source is gone"
    );
    assert_eq!(
        params.get(&param(PROBE, UnitParam::Q)).copied(),
        Some(ev(2)),
        "the other stays"
    );
    ed.commit().expect("the value names no removed node");
    // Past the cutoff's declick back to its base.
    let out = render(&mut exec, &mut ed, declick() + 64, 64);
    assert_eq!(*out[2].last().expect("rendered"), 2.0, "Q is still driven");
}

/// A crossfade keeps its key's param state: the two units must declare the
/// same params, and one that declares others is refused (`FadeShape`), as a
/// fade between other ports is. A fade between two that agree keeps the
/// held value through it, with no declick (the source did not change): the
/// source spoke once, at frame 0, so a unit that faded in with fresh state
/// would read its base.
#[test]
fn a_fade_keeps_the_params_it_declares() {
    struct CutoffOnly;
    impl Node for CutoffOnly {
        fn shape(&self) -> Shape {
            Shape::buses(
                tutti_graph::Buses::unassigned(ChannelLayout::MONO),
                tutti_graph::Buses::unassigned(ChannelLayout::from_count(3)),
            )
            .params(&[UnitParam::Cutoff])
        }
        fn prepare(&mut self, _: &Prepare) {}
        fn process(&mut self, _: &Cx<'_>, _: Io<'_>) -> Status {
            Status::Silent
        }
        fn reset(&mut self) {}
    }

    let (cutoff, q) = (Cell::new(0.0), Cell::new(0.0));
    let (mut ed, mut exec) = probe_graph(64, &cutoff, &q);
    ed.insert(
        NodeKey(1),
        "once",
        Unforkable(Ramps::steps(&[(0, UnitParam::Cutoff, 1.0)])),
    );
    ed.connect_param(param(PROBE, UnitParam::Cutoff), ev(1))
        .unwrap();
    ed.commit().expect("commits");
    let _ = render(&mut exec, &mut ed, 512, 64);

    let fade = tutti_graph::Fade::new(Samples::new(128));
    assert!(
        matches!(
            ed.replace(NodeKey(PROBE), Unforkable(CutoffOnly), fade),
            Err(tutti_graph::ReplaceError::FadeShape { .. })
        ),
        "a unit declaring other params cannot fade in"
    );
    let (c2, q2) = (Cell::new(0.0), Cell::new(0.0));
    ed.replace(NodeKey(PROBE), Unforkable(Probe::new(&c2, &q2)), fade)
        .expect("the same params fade");
    ed.commit().expect("commits");
    let out = render(&mut exec, &mut ed, 256, 64);
    assert!(
        out[0].iter().all(|&x| x == 1.0),
        "held all through the fade, no declick: {:?}",
        &out[0][..8]
    );
}

/// **A bypassed node's params go on stepping**: a parked node is not called,
/// but its param ports follow the timeline as a skipped node's do, so a source
/// that spoke while the node was out is heard when it comes back. The source
/// steps `Cutoff` to 7 at frame 300, while the probe is parked; un-bypassed at
/// frame 640 it reads 7 once the fade is over, not its base.
#[test]
fn a_parked_nodes_params_keep_stepping() {
    let (cutoff, q) = (Cell::new(0.0), Cell::new(0.0));
    let (mut ed, mut exec) = probe_graph(64, &cutoff, &q);
    ed.insert(
        NodeKey(1),
        "once",
        Unforkable(Ramps::steps(&[(300, UnitParam::Cutoff, 7.0)])),
    );
    ed.connect_param(param(PROBE, UnitParam::Cutoff), ev(1))
        .unwrap();
    ed.set_mode(NodeKey(PROBE), tutti_graph::NodeMode::Bypassed)
        .expect("a node");
    ed.commit().expect("commits");
    let parked = render(&mut exec, &mut ed, 640, 64);
    assert!(parked[0].iter().all(|&x| x == 0.0), "bypassed: the input");
    ed.set_mode(NodeKey(PROBE), tutti_graph::NodeMode::Active)
        .expect("a node");
    let back = render(&mut exec, &mut ed, 512, 64);
    assert!(
        back[0][256..].iter().all(|&x| x == 7.0),
        "the step spoken while parked: {:?}",
        &back[0][256..260]
    );
}

/// A unit's first block is not a change of sources: a probe inserted with a
/// source already connected, and one hard-replaced at its key, read the
/// source's value from their first frame — no fade in from the base.
#[test]
fn a_units_first_block_is_not_declicked() {
    let (cutoff, q) = (Cell::new(0.0), Cell::new(0.0));
    let (mut ed, mut exec) = probe_graph(64, &cutoff, &q);
    ed.insert(NodeKey(1), "one", Unforkable(Hold { value: 1.0 }));
    ed.connect_param(param(PROBE, UnitParam::Cutoff), ev(1))
        .unwrap();
    ed.commit().expect("commits");
    let out = render(&mut exec, &mut ed, 128, 64);
    assert!(
        out[0].iter().all(|&x| x == 1.0),
        "driven from the first frame: {:?}",
        &out[0][..4]
    );
    // A new generation at the key: a new unit, so a first block again.
    ed.insert(NodeKey(PROBE), "probe", Unforkable(Probe::new(&cutoff, &q)));
    ed.commit().expect("replaces");
    let out = render(&mut exec, &mut ed, 128, 64);
    assert!(out[0].iter().all(|&x| x == 1.0), "{:?}", &out[0][..4]);
}

/// An event source's held value belongs to the port, not to the plan: a
/// port holding +500 from a one-off step stays at 500 through a commit that
/// changes its node's other port (Q gains a source), and through one that
/// changes nothing of it (a range on Q).
///
/// A port has one source, so the edit changes the node's port list instead of
/// adding a second source.
#[test]
fn an_event_sources_held_value_survives_an_edit_to_its_node() {
    let (cutoff, q) = (Cell::new(0.0), Cell::new(0.0));
    let (mut ed, mut exec) = probe_graph(64, &cutoff, &q);
    ed.insert(
        NodeKey(2),
        "once",
        Unforkable(Ramps::steps(&[(10, UnitParam::Cutoff, 500.0)])),
    );
    ed.insert(NodeKey(1), "sig", Unforkable(Signal { seed: 9 }));
    let at = param(PROBE, UnitParam::Cutoff);
    assert!(!ed.spec().params.contains_key(&at));
    ed.connect_param(at, ev(2)).unwrap();
    ed.commit().expect("commits");
    let out = render(&mut exec, &mut ed, 512, 64);
    assert_eq!(out[0][511], 500.0, "holding the step's value");

    ed.connect_param(param(PROBE, UnitParam::Q), ev(1)).unwrap();
    ed.commit().expect("Q gains a source");
    let out = render(&mut exec, &mut ed, 512, 64);
    assert!(
        out[0].iter().all(|&x| x == 500.0),
        "still 500 with Q driven beside it: {:?}",
        out[0].iter().find(|&&x| x != 500.0)
    );

    ed.set_param_range(
        param(PROBE, UnitParam::Q),
        tutti_graph::testing::line(-0.5, 0.5),
    )
    .expect("a range");
    ed.commit().expect("a range on Q");
    let out = render(&mut exec, &mut ed, 512, 64);
    assert!(out[0].iter().all(|&x| x == 500.0), "the port holds");
}

/// The port rule: an event source **replaces** the base.
/// A knob at 1000 with a step to 500 at frame 10 reads 1000 until frame
/// 10 and exactly 500.0 from it on (automation replaces the knob); a knob
/// move under it changes nothing; a first ramp starts from the base at its
/// frame; and a disconnect hands the port back to the base through the
/// declick.
#[test]
fn an_event_source_replaces_the_base_from_its_first_event() {
    let (cutoff, q) = (Cell::new(1000.0), Cell::new(2000.0));
    let (mut ed, mut exec) = probe_graph(64, &cutoff, &q);
    ed.insert(
        NodeKey(2),
        "ramps",
        Unforkable(Ramps {
            // A step to 500 at frame 10; a 100-frame ramp to 1000 from frame
            // 20 on the other param, whose base is 2000.
            plan: vec![
                (10, UnitParam::Cutoff, 500.0, 0),
                (20, UnitParam::Q, 1000.0, 100),
            ],
            segs: Vec::new(),
            shaped: Vec::new(),
            events: Vec::new(),
        }),
    );
    for p in [UnitParam::Cutoff, UnitParam::Q] {
        ed.connect_param(param(PROBE, p), ev(2)).unwrap();
    }
    ed.commit().expect("commits");
    let out = render(&mut exec, &mut ed, 128, 64);
    assert!(
        out[0][..10].iter().all(|&x| x == 1000.0),
        "the knob, before"
    );
    assert!(
        out[0][10..].iter().all(|&x| x == 500.0),
        "the automation, not knob + automation: {}",
        out[0][10]
    );
    assert!(out[1][..20].iter().all(|&x| x == 2000.0));
    assert_eq!(out[1][20], 2000.0 + (1000.0 - 2000.0) * (1.0 / 100.0));
    assert_eq!(out[1][119], 1000.0, "landed");
    cutoff.set(3000.0);
    let out = render(&mut exec, &mut ed, 64, 64);
    assert!(
        out[0].iter().all(|&x| x == 500.0),
        "a knob move is overridden"
    );

    assert!(ed.disconnect_param(param(PROBE, UnitParam::Cutoff), ev(2)));
    ed.commit().expect("disconnects");
    let d = declick();
    let out = render(&mut exec, &mut ed, 2 * d, 64);
    // From 500 to the knob (3000) through the declick: frame `j` of the
    // fade is `500 · (1 - s) + 3000 · s`, `s` the smootherstep at
    // `(j + 1) / (d + 1)`.
    for (j, &v) in out[0].iter().enumerate().take(d) {
        let s = smootherstep(j, d);
        let want = 500.0 * (1.0 - s) + 3000.0 * s;
        assert!(
            (f64::from(v) - want).abs() < 1e-2,
            "frame {j}: {v}, want {want}"
        );
    }
    assert!(out[0][d..].iter().all(|&x| x == 3000.0), "back on the knob");
}

/// A port takes one event source: connecting a second replaces the first
/// (and hands it back), the port follows the new one after the declick,
/// and disconnecting the one no longer there is a no-op.
///
/// A port's source is one `Option<EventOutputPort>`, so two cannot be represented.
#[test]
fn a_second_event_source_replaces_the_first() {
    let (cutoff, q) = (Cell::new(0.0), Cell::new(0.0));
    let (mut ed, mut exec) = probe_graph(64, &cutoff, &q);
    ed.insert(NodeKey(2), "two", Unforkable(Hold { value: 2.0 }));
    ed.insert(NodeKey(3), "three", Unforkable(Hold { value: 3.0 }));
    let at = param(PROBE, UnitParam::Cutoff);
    ed.connect_param(at, ev(2)).unwrap();
    ed.commit().expect("commits");
    let out = render(&mut exec, &mut ed, 64, 64);
    assert!(out[0].iter().all(|&x| x == 2.0));

    ed.connect_param(at, ev(3)).unwrap();
    assert_eq!(
        ed.spec().params[&at],
        ev(3),
        "the second replaces the first"
    );
    assert!(
        !ed.disconnect_param(at, ev(2)),
        "node 2 no longer drives the port"
    );
    assert_eq!(ed.spec().params.get(&at).copied(), Some(ev(3)));
    ed.commit().expect("one source");
    let out = render(&mut exec, &mut ed, declick() + 64, 64);
    assert_eq!(*out[0].last().expect("rendered"), 3.0, "the new source");
}

/// A PDC delay that appears on a param source's path, or grows, never
/// drops the port to its base: a probe held at +1 by a one-off step stays
/// at +1 when a 100-frame sibling moves its arrival (a new delay on the
/// source's events), and again when the sibling grows to 150 (the delay
/// retuned longer). The held value is the port's, not the delay line's.
///
/// An event delay carries only events, so the property is that the port
/// keeps what it holds.
#[test]
fn a_delay_appearing_on_a_param_source_holds_its_last_value() {
    let (cutoff, q) = (Cell::new(0.0), Cell::new(0.0));
    let (mut ed, mut exec) = probe_graph(64, &cutoff, &q);
    ed.insert(
        NodeKey(1),
        "once",
        Unforkable(Ramps::steps(&[(0, UnitParam::Cutoff, 1.0)])),
    );
    ed.insert(NodeKey(4), "feed", Unforkable(Signal { seed: 2 }));
    ed.connect_param(param(PROBE, UnitParam::Cutoff), ev(1))
        .unwrap();
    ed.commit().expect("commits");
    let _ = render(&mut exec, &mut ed, 256, 64);

    for lag in [100, 150] {
        ed.insert(NodeKey(3), "lag", Unforkable(Lag::new(lag)));
        ed.connect_edge(EdgeId::into_port(
            InputPort::new(NodeKey(3), 0),
            Edge::Direct(PortSource::Node(port(4, 0))),
        ))
        .unwrap();
        ed.connect_edge(EdgeId::into_port(
            InputPort::new(NodeKey(PROBE), 0),
            Edge::Direct(PortSource::Node(port(3, 0))),
        ))
        .unwrap();
        ed.commit().expect("the sibling moves the arrival");
        let delay = ed
            .base()
            .expect("a plan")
            .event_delays()
            .iter()
            .find(|d| matches!(d.key, tutti_graph::EventDelayKey::ParamEvent { .. }))
            .map(|d| d.len);
        assert_eq!(
            delay,
            Some(Samples::new(lag)),
            "the param source is delayed"
        );
        let out = render(&mut exec, &mut ed, 512, 64);
        assert!(
            out[0].iter().all(|&x| x == 1.0),
            "lag {lag}: a dropout at frame {:?}",
            out[0].iter().position(|&x| x != 1.0)
        );
    }
}

/// A source of [`Hold`]'s steps that declares processing latency: its
/// events are about frames `latency` earlier than the block's.
struct LatentHold {
    value: f64,
    latency: usize,
}

impl Node for LatentHold {
    fn shape(&self) -> Shape {
        Hold { value: self.value }
            .shape()
            .latency(Latency::new(Samples::new(self.latency)))
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, cx: &Cx<'_>, io: Io<'_>) -> Status {
        Hold { value: self.value }.process(cx, io)
    }
    fn reset(&mut self) {}
}

/// A param source counts toward its target's arrival in both solves: a
/// latent source holds its target back by its latency, so the compiler's
/// total latency is the source's and the source's events are not delayed,
/// and `latency::plan` over the whole spec (`GraphSpec`'s `LatencyGraph`,
/// what a latency readout folds) reports the same total.
///
/// This test pins the spec's fold of param sources (`compile_passes.rs` pins its
/// event sources).
#[test]
fn a_param_source_counts_toward_arrival_in_both_solves() {
    let (cutoff, q) = (Cell::new(0.0), Cell::new(0.0));
    let (mut ed, mut exec) = probe_graph(64, &cutoff, &q);
    ed.insert(
        NodeKey(1),
        "latent",
        Unforkable(LatentHold {
            value: 2.0,
            latency: 37,
        }),
    );
    ed.connect_param(param(PROBE, UnitParam::Cutoff), ev(1))
        .unwrap();
    ed.commit().expect("commits");
    let plan = ed.base().expect("a plan");
    assert_eq!(plan.total_latency(), Latency::new(Samples::new(37)));
    assert_eq!(
        tutti_graph::latency_plan(ed.spec(), RATE).total(),
        Samples::new(37),
        "the spec's own fold agrees"
    );
    assert!(
        !plan
            .event_delays()
            .iter()
            .any(|d| matches!(d.key, tutti_graph::EventDelayKey::ParamEvent { .. })),
        "the target waits for the source; the source is not delayed"
    );
    let out = render(&mut exec, &mut ed, 128, 64);
    assert_eq!(out[0][127], 2.0, "the source drives the port");
}

/// A stand-in for a control lane: a source that sends its value (a step on
/// `Cutoff` and on `Q`) on its first block after `prepare`, and on no other.
/// A fork prepares its copy, so a forked one speaks at the fork's frame 0:
/// the fork requirement.
#[derive(Clone)]
struct OnFirstBlock {
    cutoff: f64,
    q: f64,
    pending: bool,
}

impl OnFirstBlock {
    const SHAPE: Shape = Shape::EMPTY
        .events(0, 1)
        .param_events()
        .event_capacity(tutti_graph::testing::cap_of(4));
    const OUT: tutti_graph::OutEvents = Self::SHAPE.event_output(0).expect("declared");
}

impl Node for OnFirstBlock {
    fn shape(&self) -> Shape {
        Self::SHAPE
    }
    fn prepare(&mut self, _: &Prepare) {
        self.pending = true;
    }
    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
        if std::mem::take(&mut self.pending) {
            let o = io.offset(0).expect("a block has a frame");
            let _ = io
                .event_out(Self::OUT)
                .push_param(step(o, UnitParam::Cutoff, self.cutoff));
            let _ = io
                .event_out(Self::OUT)
                .push_param(step(o, UnitParam::Q, self.q));
        }
        Status::Silent
    }
    fn reset(&mut self) {
        self.pending = true;
    }
}

/// A lane-fed fork reads its value at frame 0: the live graph's ports hold
/// what their source sent once, long ago; the fork's source is a fresh,
/// prepared copy that sends its value on its first block, and the fork's
/// ports (fresh too) take it from their first frame, undeclicked.
///
/// A fork does not seed its ports from the live ones: a fresh source speaks
/// instead. The lane itself is held to this in `tutti-nodes`
/// (`ControlLaneNode`'s fork test).
#[test]
fn a_lane_fed_fork_reads_its_value_at_frame_0() {
    let (cutoff, q) = (Cell::new(0.0), Cell::new(0.0));
    let (mut ed, mut exec) = Editor::new(prepare(64));
    ed.insert(
        NodeKey(PROBE),
        "probe",
        ForkByClone(Probe::new(&cutoff, &q)),
    );
    ed.wire_declared_outputs((0..3).map(|c| PortSource::Node(port(PROBE, c))))
        .unwrap();
    ed.insert(
        NodeKey(2),
        "lane",
        ForkByClone(OnFirstBlock {
            cutoff: 500.0,
            q: 3.0,
            pending: true,
        }),
    );
    for p in [UnitParam::Cutoff, UnitParam::Q] {
        ed.connect_param(param(PROBE, p), ev(2)).unwrap();
    }
    ed.commit().expect("commits");
    let live = render(&mut exec, &mut ed, 600, 64);
    assert_eq!((live[0][599], live[1][599]), (500.0, 3.0), "live, held");

    let (mut fed, mut fexec) = ed.fork(ForkTarget::MainOutput, prepare(64)).expect("forks");
    let out = render(&mut fexec, &mut fed, 10, 10);
    #[allow(clippy::needless_range_loop, reason = "two outputs at one frame")]
    for i in 0..10 {
        assert_eq!(out[0][i], 500.0, "frame {i}: the cutoff, from frame 0");
        assert_eq!(out[1][i], 3.0, "frame {i}: the Q, from frame 0");
    }
}

/// Removing a driven node — the target of a param edge — takes its ports'
/// entries with it, so the next commit (and every one after) goes through
/// instead of naming a node that is gone; and the executor hands the
/// retired unit's param state back rather than freeing it on the audio
/// thread.
#[test]
fn removing_a_modulated_target_leaves_the_graph_committable() {
    let (cutoff, q) = (Cell::new(0.0), Cell::new(0.0));
    let (mut ed, mut exec) = probe_graph(64, &cutoff, &q);
    ed.insert(NodeKey(1), "sig", Unforkable(Signal { seed: 3 }));
    ed.connect_param(param(PROBE, UnitParam::Cutoff), ev(1))
        .unwrap();
    ed.set_param_range(
        param(PROBE, UnitParam::Q),
        tutti_graph::testing::line(0.0, 1.0),
    )
    .expect("a range");
    ed.commit().expect("commits");
    let _ = render(&mut exec, &mut ed, 64, 64);

    ed.remove(NodeKey(PROBE));
    assert!(
        ed.spec().params.keys().all(|at| at.node != NodeKey(PROBE)),
        "no entry names the removed target"
    );
    ed.commit().expect("the graph without the target commits");
    let _ = render(&mut exec, &mut ed, 64, 64);
    ed.insert(NodeKey(2), "sig", Unforkable(Signal { seed: 4 }));
    ed.commit().expect("and so does the next edit");
}

/// A re-prepare checks every unit out; a driven unit's param state comes
/// back with it in the box, freed on the control side, and the resumed
/// unit is driven again from its first block.
#[test]
fn a_reprepare_hands_param_state_back() {
    let (cutoff, q) = (Cell::new(0.0), Cell::new(0.0));
    let (mut ed, mut exec) = probe_graph(64, &cutoff, &q);
    ed.insert(NodeKey(1), "one", Unforkable(Hold { value: 1.0 }));
    ed.connect_param(param(PROBE, UnitParam::Cutoff), ev(1))
        .unwrap();
    ed.commit().expect("commits");
    let _ = render(&mut exec, &mut ed, 128, 64);
    ed.reprepare(prepare(128)).expect("reprepares");
    exec.apply_pending();
    ed.collect();
    exec.apply_pending();
    ed.collect();
    let out = render(&mut exec, &mut ed, 256, 128);
    assert!(out[0].iter().all(|&x| x == 1.0), "{:?}", &out[0][..4]);
}

// ---- curve segments ---------------------------------------------------------

/// The block schedules a segment test renders under: one frame, odd and
/// even fixed sizes, the maximum, and a ragged one.
fn segment_schedules(total: usize) -> Vec<Vec<usize>> {
    vec![
        fixed_blocks(1, total),
        fixed_blocks(7, total),
        fixed_blocks(64, total),
        fixed_blocks(65, total),
        fixed_blocks(128, total),
        cycle_blocks(&[1, 128, 7, 64, 127, 33, 2], total),
    ]
}

/// A probe whose `Cutoff` (base 0) is driven by one `Ramps` source sending
/// `plan` and `segs`, rendered under `blocks`: the cutoff per frame.
fn render_segments(
    plan: Vec<(u64, UnitParam, f64, usize)>,
    segs: Vec<(u64, ParamSegment)>,
    blocks: &[usize],
) -> Vec<f32> {
    render_moves(plan, Vec::new(), segs, blocks)
}

/// [`render_segments`], with whole ramps (`shaped`) sent too.
fn render_moves(
    plan: Vec<(u64, UnitParam, f64, usize)>,
    shaped: Vec<(u64, ParamRamp)>,
    segs: Vec<(u64, ParamSegment)>,
    blocks: &[usize],
) -> Vec<f32> {
    let (cutoff, q) = (Cell::new(0.0), Cell::new(0.0));
    let (mut ed, mut exec) = probe_graph(128, &cutoff, &q);
    ed.insert(
        NodeKey(1),
        "ramps",
        Unforkable(Ramps {
            plan,
            segs,
            shaped,
            events: Vec::new(),
        }),
    );
    ed.connect_param(
        param(PROBE, UnitParam::Cutoff),
        EventOutputPort::new(NodeKey(1), 0),
    )
    .unwrap();
    ed.commit().expect("commits");
    let mut out = Vec::new();
    for &n in blocks {
        out.extend(render(&mut exec, &mut ed, n, n)[0].iter().copied());
    }
    out
}

/// A segment's analytic value `j` frames after its event, in `f64`, from
/// the shapes' closed forms written out here (not `Law::eval`).
fn analytic(from: f64, to: f64, shape: Law, position: f64, length: f64, j: u64) -> f64 {
    let t = (position + j as f64) / length;
    if t >= 1.0 || t.is_nan() {
        return to;
    }
    let g = match shape {
        Law::Linear => t,
        Law::Hold => 0.0,
        Law::PowerIn(p) => t.powf(p.get()),
        Law::PowerOut(p) => 1.0 - (1.0 - t).powf(p.get()),
        Law::PowerInOut(p) if t < 0.5 => (2.0 * t).powf(p.get()) / 2.0,
        Law::PowerInOut(p) => 1.0 - (2.0 - 2.0 * t).powf(p.get()) / 2.0,
        Law::Exp(k) => {
            let k = k.get();
            ((k * t).exp() - 1.0) / (k.exp() - 1.0)
        }
        Law::Smootherstep => t * t * t * (t * (t * 6.0 - 15.0) + 10.0),
    };
    from + (to - from) * g
}

/// A curve segment hits its analytic value at every frame — within a
/// block, across block boundaries (one spans eight 128-frame blocks), under
/// one-frame, odd, even and ragged blocks — and holds its end value once
/// there. Three shapes: an integer power (IEEE-exact), an exponential
/// (libm: hence a tolerance rather than bits), and an ease-out resumed part-way
/// along its length.
#[test]
fn a_segment_hits_its_analytic_values_per_frame() {
    // The lane is `f32`, written once from the `f64` figure: half an `f32` ulp
    // at 5, about 2.4e-7, and a little for libm.
    const TOL: f64 = 5e-7;
    let key = ParamKey::<Hz>::CUTOFF;
    let a = (Law::PowerIn(Exponent::of(2.0)), 0.0, 1.0, 1000usize);
    let b = (Law::Exp(Curvature::of(4.0)), 2.0, -1.0, 300usize);
    let c = (Law::PowerOut(Exponent::of(3.0)), 1.0, 5.0, 3usize, 40usize);
    let segs = vec![
        (
            100,
            ParamSegment::new(key, Hz::new(a.1), Hz::new(a.2), Samples::new(a.3)).law(a.0),
        ),
        (
            1300,
            ParamSegment::new(key, Hz::new(b.1), Hz::new(b.2), Samples::new(b.3)).law(b.0),
        ),
        (
            1700,
            ParamSegment::new(key, Hz::new(c.1), Hz::new(c.2), Samples::new(0))
                .law(c.0)
                .resumed(Samples::new(c.3), Samples::new(c.4)),
        ),
    ];
    let want = |f: u64| -> f64 {
        match f {
            0..100 => 0.0,
            100..1300 => analytic(a.1, a.2, a.0, 1.0, a.3 as f64, f - 100),
            1300..1700 => analytic(b.1, b.2, b.0, 1.0, b.3 as f64, f - 1300),
            _ => analytic(c.1, c.2, c.0, c.3 as f64, c.4 as f64, f - 1700),
        }
    };
    for blocks in segment_schedules(2_000) {
        let out = render_segments(Vec::new(), segs.clone(), &blocks);
        let ctx = format!("blocks {:?}…", &blocks[..blocks.len().min(4)]);
        for (f, &v) in out.iter().enumerate() {
            let w = want(f as u64);
            assert!(
                (f64::from(v) - w).abs() <= TOL,
                "{ctx}: frame {f}: {v} vs analytic {w}"
            );
        }
        // Where linear and the curve differ most: halfway along `a` the
        // quadratic is a quarter of the way, not half.
        assert!((f64::from(out[599]) - 0.25).abs() <= TOL, "{ctx}");
        assert_eq!(out[1099], 1.0, "{ctx}: `a` lands on its end value");
        assert_eq!(out[1299], 1.0, "{ctx}: and holds it");
        assert_eq!(out[1999], 5.0, "{ctx}: `c` lands on its end value");
    }
}

/// A segment interrupted mid-block: a second segment takes over on its own
/// frame at its own (absolute) value, and a ramp after it moves on from
/// the value the segment reached — under every block schedule, the
/// interruptions landing mid-block in most.
#[test]
fn an_interrupted_segment_hands_over_on_the_frame() {
    const TOL: f64 = 1e-5;
    let key = ParamKey::<Hz>::CUTOFF;
    let segs = vec![
        (
            100,
            ParamSegment::new(key, Hz::new(0.0), Hz::new(1.0), Samples::new(1000))
                .law(Law::PowerIn(Exponent::of(2.0))),
        ),
        (
            437,
            ParamSegment::new(key, Hz::new(2.0), Hz::new(3.0), Samples::new(50))
                .law(Law::PowerOut(Exponent::of(3.0))),
        ),
    ];
    let plan = vec![(611, UnitParam::Cutoff, 0.0, 10)];
    for blocks in segment_schedules(700) {
        let out = render_segments(plan.clone(), segs.clone(), &blocks);
        let ctx = format!("blocks {:?}…", &blocks[..blocks.len().min(4)]);
        let near = |f: usize, w: f64| {
            assert!(
                (f64::from(out[f]) - w).abs() <= TOL,
                "{ctx}: frame {f}: {} vs {w}",
                out[f]
            );
        };
        let a = |f: u64| {
            analytic(
                0.0,
                1.0,
                Law::PowerIn(Exponent::of(2.0)),
                1.0,
                1000.0,
                f - 100,
            )
        };
        let b = |f: u64| {
            analytic(
                2.0,
                3.0,
                Law::PowerOut(Exponent::of(3.0)),
                1.0,
                50.0,
                f - 437,
            )
        };
        near(436, a(436));
        near(437, b(437));
        near(460, b(460));
        assert_eq!(out[486], 3.0, "{ctx}: `b` lands on its last frame");
        assert_eq!(out[610], 3.0, "{ctx}: and holds");
        // The ramp from the held 3.0: a tenth of the way to 0 per frame.
        near(611, 2.7);
        near(615, 3.0 - 3.0 * 0.5);
        assert_eq!(out[620], 0.0, "{ctx}: the ramp lands");
    }
}

/// A shaped `ParamRamp` moves from the value it starts from along its shape,
/// `from + (target - from) · shape.eval((j + 1) / len)` at frame `j` after
/// its event, and lands on its target on its last frame, under every block
/// schedule. A `PowerIn(2)` ramp from 0 to 1 over 4 frames reads exactly
/// 0.0625, 0.25, 0.5625 and 1 (IEEE-exact); a long `Exp` ramp (libm: a
/// tolerance) spans blocks; a `Hold` ramp holds its start and steps on its
/// last frame.
#[test]
fn a_shaped_ramp_hits_its_analytic_values_per_frame() {
    const TOL: f64 = 1e-5;
    let key = ParamKey::<Hz>::CUTOFF;
    let ramp = |target: f64, len: usize, shape| {
        ParamRamp::new(key, Hz::new(target), Samples::new(len)).with_shape(shape)
    };
    let shaped = vec![
        (100, ramp(1.0, 4, Law::PowerIn(Exponent::of(2.0)))),
        (200, ramp(3.0, 300, Law::Exp(Curvature::of(3.0)))),
        (600, ramp(-1.0, 150, Law::PowerOut(Exponent::of(3.0)))),
        (900, ramp(5.0, 10, Law::Hold)),
    ];
    let want = |f: u64| -> f64 {
        match f {
            0..100 => 0.0,
            100..200 => analytic(0.0, 1.0, Law::PowerIn(Exponent::of(2.0)), 1.0, 4.0, f - 100),
            200..600 => analytic(1.0, 3.0, Law::Exp(Curvature::of(3.0)), 1.0, 300.0, f - 200),
            600..900 => analytic(
                3.0,
                -1.0,
                Law::PowerOut(Exponent::of(3.0)),
                1.0,
                150.0,
                f - 600,
            ),
            _ => analytic(-1.0, 5.0, Law::Hold, 1.0, 10.0, f - 900),
        }
    };
    for blocks in segment_schedules(1_000) {
        let out = render_moves(Vec::new(), shaped.clone(), Vec::new(), &blocks);
        let ctx = format!("blocks {:?}…", &blocks[..blocks.len().min(4)]);
        assert_eq!(&out[100..104], &[0.0625, 0.25, 0.5625, 1.0], "{ctx}");
        for (f, &v) in out.iter().enumerate() {
            let w = want(f as u64);
            assert!(
                (f64::from(v) - w).abs() <= TOL,
                "{ctx}: frame {f}: {v} vs analytic {w}"
            );
        }
        assert_eq!(out[499], 3.0, "{ctx}: the `Exp` ramp lands on its target");
        assert_eq!(out[908], -1.0, "{ctx}: `Hold` holds its start");
        assert_eq!(out[909], 5.0, "{ctx}: and steps on its last frame");
    }
}

/// A shaped ramp is interrupted as a linear one is: a later ramp moves on
/// from the value the shaped ramp had reached (and along its own shape), a
/// later segment jumps to its own value, and a shaped ramp after a segment
/// starts from the value the segment reached — on its frame, under every
/// block schedule.
#[test]
fn an_interrupted_shaped_ramp_hands_over_on_the_frame() {
    const TOL: f64 = 1e-5;
    let key = ParamKey::<Hz>::CUTOFF;
    let shaped = vec![
        (
            100,
            ParamRamp::new(key, Hz::new(1.0), Samples::new(100))
                .with_shape(Law::PowerIn(Exponent::of(2.0))),
        ),
        (150, ParamRamp::new(key, Hz::new(0.0), Samples::new(10))),
        (
            300,
            ParamRamp::new(key, Hz::new(2.0), Samples::new(100))
                .with_shape(Law::PowerOut(Exponent::of(2.0))),
        ),
        (
            500,
            ParamRamp::new(key, Hz::new(0.0), Samples::new(20))
                .with_shape(Law::PowerInOut(Exponent::of(2.0))),
        ),
    ];
    let segs = vec![(
        340,
        ParamSegment::new(key, Hz::new(4.0), Hz::new(6.0), Samples::new(1000)),
    )];
    for blocks in segment_schedules(600) {
        let out = render_moves(Vec::new(), shaped.clone(), segs.clone(), &blocks);
        let ctx = format!("blocks {:?}…", &blocks[..blocks.len().min(4)]);
        let near = |f: usize, w: f64| {
            assert!(
                (f64::from(out[f]) - w).abs() <= TOL,
                "{ctx}: frame {f}: {} vs {w}",
                out[f]
            );
        };
        // Frame 149 is 50 of 100 steps along `PowerIn(2)`: 0.25.
        near(149, 0.25);
        // The linear ramp at 150 takes a tenth of the way to 0 per frame.
        near(150, 0.25 * 0.9);
        near(154, 0.25 * 0.5);
        assert_eq!(out[159], 0.0, "{ctx}: the linear ramp lands");
        // `PowerOut(2)` from 0, 40 of 100 steps in at 339, then the segment
        // jumps to its own value on its frame.
        near(339, 2.0 * (1.0 - 0.6f64.powi(2)));
        near(340, 4.0 + 2.0 / 1000.0);
        // The shaped ramp at 500 starts where the segment stood (frame 499:
        // 160 of 1000 along 4 → 6), an S-curve to 0.
        let from = 4.0 + 2.0 * 160.0 / 1000.0;
        near(499, from);
        near(500, from + (0.0 - from) * 2.0 * (1.0f64 / 20.0).powi(2));
        near(509, from * 0.5);
        assert_eq!(out[519], 0.0, "{ctx}: the S-curve lands");
    }
}

/// A param's range clamps a segment's value when the port reads it, and
/// never rewrites the segment: narrowed mid-segment, the port sits inside
/// the range; widened again, it is back on the curve where the segment has
/// run on to.
#[test]
fn a_range_clamps_a_segment_without_rewriting_it() {
    const TOL: f64 = 1e-5;
    let (cutoff, q) = (Cell::new(0.0), Cell::new(0.0));
    let (mut ed, mut exec) = probe_graph(64, &cutoff, &q);
    let shape = Law::PowerOut(Exponent::of(2.0));
    let seg = ParamSegment::new(
        ParamKey::<Hz>::CUTOFF,
        Hz::new(0.0),
        Hz::new(2.0),
        Samples::new(640),
    )
    .law(shape);
    ed.insert(
        NodeKey(1),
        "ramps",
        Unforkable(Ramps {
            plan: Vec::new(),
            segs: vec![(0, seg)],
            shaped: Vec::new(),
            events: Vec::new(),
        }),
    );
    let at = param(PROBE, UnitParam::Cutoff);
    ed.connect_param(at, EventOutputPort::new(NodeKey(1), 0))
        .unwrap();
    ed.commit().expect("commits");
    let curve = |f: u64| analytic(0.0, 2.0, shape, 1.0, 640.0, f);
    let mut frame = 0u64;
    let mut check = |out: &[f32], (lo, hi): (f64, f64), what: &str| {
        for (i, &v) in out.iter().enumerate() {
            let w = curve(frame + i as u64).clamp(lo, hi);
            assert!(
                (f64::from(v) - w).abs() <= TOL,
                "{what}, frame {}: {v} vs {w}",
                frame + i as u64
            );
        }
        frame += out.len() as u64;
    };
    let unbounded = (f64::NEG_INFINITY, f64::INFINITY);
    check(&block(&mut exec, &mut ed, 64)[0], unbounded, "on the curve");
    ed.set_param_range(at, tutti_graph::testing::line(0.0, 0.25))
        .expect("a range");
    for _ in 0..3 {
        let out = block(&mut exec, &mut ed, 64);
        assert!(out[0].iter().all(|&v| v == 0.25), "pinned to the bound");
        check(&out[0], (0.0, 0.25), "narrowed");
    }
    ed.set_param_range(at, ParamRange::UNBOUNDED)
        .expect("a range");
    let out = block(&mut exec, &mut ed, 64);
    assert!(
        out[0][0] > 1.0,
        "back on the curve, mid-flight: {}",
        out[0][0]
    );
    check(&out[0], unbounded, "widened");
}

/// Sends, on absolute frame `at`, a curve segment and then a ramp on
/// `Cutoff`, both on that frame and in that order: what a PDC delay that
/// shrinks under pending events delivers when it hands them all over at
/// offset 0. With `step_at`, a step to 7 on that earlier frame first, so the
/// source has started by `at`.
struct SegmentThenRamp {
    at: u64,
    step_at: Option<u64>,
}

impl SegmentThenRamp {
    const SHAPE: Shape = Shape::EMPTY
        .events(0, 1)
        .param_events()
        .event_capacity(tutti_graph::testing::cap_of(4));
    const OUT: tutti_graph::OutEvents = Self::SHAPE.event_output(0).expect("declared");
}

impl Node for SegmentThenRamp {
    fn shape(&self) -> Shape {
        Self::SHAPE
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, cx: &Cx<'_>, mut io: Io<'_>) -> Status {
        let start = cx.env.frame.get();
        let block = start..start + io.frames() as u64;
        if let Some(at) = self.step_at.filter(|at| block.contains(at)) {
            let o = io.offset((at - start) as usize).expect("inside");
            let step = ParamRamp::new(ParamKey::<Hz>::CUTOFF, Hz::new(7.0), Samples::new(0));
            let _ = io
                .event_out(Self::OUT)
                .push_param(ParamEvent::ramp(o, step));
        }
        if block.contains(&self.at) {
            let o = io.offset((self.at - start) as usize).expect("inside");
            let seg = ParamSegment::new(
                ParamKey::<Hz>::CUTOFF,
                Hz::new(5.0),
                Hz::new(9.0),
                Samples::new(20),
            );
            let ramp = ParamRamp::new(ParamKey::<Hz>::CUTOFF, Hz::new(0.0), Samples::new(4));
            let _ = io
                .event_out(Self::OUT)
                .push_param(ParamEvent::segment(o, seg));
            let _ = io
                .event_out(Self::OUT)
                .push_param(ParamEvent::ramp(o, ramp));
        }
        Status::Silent
    }
    fn reset(&mut self) {}
}

/// `Cutoff` as the executor renders it, for a [`SegmentThenRamp`] driving
/// the probe's port: block 1, frames 0..8, at a still base of 1; block 2,
/// frames 8..24, at the base moved 1 → 3 between the blocks (a port whose
/// source has not spoken reads the base's ramp, from 1 over the declick).
fn segment_then_ramp(at: u64, step_at: Option<u64>) -> (Vec<f32>, Vec<f32>) {
    let (cutoff, q) = (Cell::new(1.0), Cell::new(0.0));
    let (mut ed, mut exec) = probe_graph(64, &cutoff, &q);
    ed.insert(
        NodeKey(1),
        "src",
        Unforkable(SegmentThenRamp { at, step_at }),
    );
    ed.connect_param(param(PROBE, UnitParam::Cutoff), ev(1))
        .unwrap();
    ed.commit().expect("commits");
    let mut run = |n: usize| -> Vec<f32> {
        let out = common::block(&mut exec, n, 3);
        ed.collect();
        out.into_iter().next().expect("three outputs")
    };
    let first = run(8);
    cutoff.set(3.0);
    let second = run(16);
    (first, second)
}

/// `want`, bit for bit, frame by frame from absolute frame `from`.
fn assert_bits(got: &[f32], want: &[f32], from: usize) {
    assert_eq!(got.len(), want.len());
    for (j, (g, w)) in got.iter().zip(want).enumerate() {
        assert_eq!(g.to_bits(), w.to_bits(), "frame {}: {g} vs {w}", from + j);
    }
}

/// The second block of [`segment_then_ramp`] with its ramp at frame `at`,
/// 4 frames to 0 from `held`, and the base (3) before it.
fn ramp_from(at: u64, held: impl Fn(usize) -> f64) -> Vec<f32> {
    let k = (at - 8) as usize;
    let b = held(k);
    (0..16)
        .map(|j| {
            (if j < k {
                held(j)
            } else {
                let done = (j - k + 1) as f64;
                if done >= 4.0 {
                    0.0
                } else {
                    b + (0.0 - b) * (done / 4.0)
                }
            }) as f32
        })
        .collect()
}

/// The base's ramp from 1 to 3 over the declick, at frame `j` of the block
/// after the move.
fn base_ramp(j: usize) -> f64 {
    1.0 + 2.0 * ((j + 1) as f64 / declick() as f64)
}

/// A ramp that replaces a segment on the segment's own frame, as the
/// source's first events, starts from the base at that frame, exactly as
/// it would with no segment before it (a first ramp starts from the base
/// at its frame; a second event on a frame replaces the first from the same
/// value). Pinned under a base moved since the previous block, so it cannot
/// start from the previous block's base or from a value nothing wrote.
#[test]
fn a_ramp_replacing_a_first_segment_on_its_frame_starts_from_the_base() {
    let want = ramp_from(10, base_ramp);
    assert_eq!(
        want[2],
        (base_ramp(2) * 0.75) as f32,
        "the ramp's first frame, from the base's ramp at that frame"
    );
    let (first, second) = segment_then_ramp(10, None);
    assert_eq!(first, vec![1.0; 8], "the base, before any event");
    assert_bits(&second, &want, 8);
}

/// Once the source has started, a ramp that replaces a segment on the
/// segment's own frame starts from the value the source held on the frame
/// before (here a step to 7), not from the base, even as the base moves
/// under it: the base seed is for a source's first event only.
#[test]
fn a_started_sources_ramp_replacing_a_segment_on_its_frame_starts_from_its_held_value() {
    let want = ramp_from(10, |_| 7.0);
    assert_eq!(want[2], 5.25, "the ramp's first frame, from the held 7");
    let (first, second) = segment_then_ramp(10, Some(2));
    assert_eq!(
        first,
        [1.0, 1.0, 7.0, 7.0, 7.0, 7.0, 7.0, 7.0],
        "the base, then the step"
    );
    assert_bits(&second, &want, 8);
}

/// A segment replaces the base, frame by frame: before the segment's first
/// event the port is the base, from it on the segment, never both.
///
/// An event source replaces the base and takes no shaping, and a param takes no
/// audio-rate source.
#[test]
fn a_segment_replaces_the_base() {
    const TOL: f64 = 1e-5;
    let (cutoff, q) = (Cell::new(0.5), Cell::new(0.0));
    let (mut ed, mut exec) = probe_graph(64, &cutoff, &q);
    let shape = Law::PowerInOut(Exponent::of(2.0));
    let seg = ParamSegment::new(
        ParamKey::<Hz>::CUTOFF,
        Hz::new(0.0),
        Hz::new(0.5),
        Samples::new(200),
    )
    .law(shape);
    ed.insert(
        NodeKey(1),
        "ramps",
        Unforkable(Ramps {
            plan: Vec::new(),
            segs: vec![(10, seg)],
            shaped: Vec::new(),
            events: Vec::new(),
        }),
    );
    ed.connect_param(param(PROBE, UnitParam::Cutoff), ev(1))
        .unwrap();
    ed.commit().expect("commits");
    let out = render(&mut exec, &mut ed, 300, 37);
    for (f, &v) in out[0].iter().enumerate() {
        let w = if f < 10 {
            0.5
        } else {
            analytic(0.0, 0.5, shape, 1.0, 200.0, f as u64 - 10)
        };
        assert!((f64::from(v) - w).abs() <= TOL, "frame {f}: {v} vs {w}");
    }
}

// ---- a range is a control ---------------------------------------------------

/// Render one block of `n` frames through the probe graph's three outputs.
fn block(exec: &mut Executor, ed: &mut Editor, n: usize) -> [Vec<f32>; 3] {
    render(exec, ed, n, n)
}

/// The fused step's value for a source that stepped to `x`, under range
/// `(lo, hi)`: `clamp(x)`, the step's own arithmetic, so the figure is
/// exact.
fn stepped(x: f32, (lo, hi): (f32, f32)) -> f32 {
    x.clamp(lo, hi)
}

/// A range moved with `Editor::set_param_range` sends no commit — the plan
/// the executor runs is the one it had — and clamps the very next block,
/// every frame of it, while the block before it ran on the old range.
#[test]
fn a_range_move_lands_on_the_next_block_without_a_commit() {
    const SEED: u64 = 23;
    let (cutoff, q) = (Cell::new(0.0), Cell::new(0.0));
    let (mut ed, mut exec) = probe_graph(64, &cutoff, &q);
    ed.insert(NodeKey(1), "sig", Unforkable(Signal { seed: SEED }));
    let at = param(PROBE, UnitParam::Cutoff);
    ed.connect_param(at, ev(1)).unwrap();
    ed.set_param_range(at, tutti_graph::testing::line(-2.0, 2.0))
        .expect("a range");
    ed.commit().expect("commits");
    let plan = Arc::clone(ed.base().expect("a plan"));
    let mut frame = 0u64;
    let check = |out: &[Vec<f32>; 3], frame: &mut u64, range: (f32, f32), what: &str| {
        for (i, &v) in out[0].iter().enumerate() {
            let want = stepped(signal_word(SEED, *frame + i as u64), range);
            assert_eq!(
                v.to_bits(),
                want.to_bits(),
                "{what}, frame {i}: {v} vs {want}"
            );
        }
        *frame += out[0].len() as u64;
    };

    for _ in 0..2 {
        let out = block(&mut exec, &mut ed, 64);
        check(&out, &mut frame, (-2.0, 2.0), "the first range");
    }
    // The signal reaches past ±0.25 in a block, so the clamp shows.
    ed.set_param_range(at, tutti_graph::testing::line(-0.25, 0.25))
        .expect("a range");
    let out = block(&mut exec, &mut ed, 37);
    assert!(out[0].contains(&0.25) && out[0].contains(&-0.25));
    check(
        &out,
        &mut frame,
        (-0.25, 0.25),
        "the next block, every frame",
    );
    assert!(
        Arc::ptr_eq(&plan, ed.base().expect("a plan")),
        "no plan was sent for a range move"
    );
    assert_eq!(ed.in_flight(), 0);
    ed.commit().expect("a commit after a move");
    assert!(
        Arc::ptr_eq(&plan, ed.base().expect("a plan")),
        "a commit after a move sends nothing"
    );

    // A plan the range rode along with: a unit placed by a commit starts
    // with the editor's range.
    ed.insert(NodeKey(PROBE), "probe", Unforkable(Probe::new(&cutoff, &q)));
    ed.set_param_range(at, tutti_graph::testing::line(-0.5, 0.5))
        .expect("a range");
    ed.commit().expect("a regenerated probe");
    let out = block(&mut exec, &mut ed, 64);
    check(&out, &mut frame, (-0.5, 0.5), "a placed unit's first block");
}

/// A crossfade keeps the key's running param state, and with it the range
/// cells that state reads: once the fade is over, a range move reaches the
/// unit that faded in, on the next block.
#[test]
fn a_range_move_reaches_a_unit_that_faded_in() {
    let (cutoff, q) = (Cell::new(0.0), Cell::new(0.0));
    let (mut ed, mut exec) = probe_graph(64, &cutoff, &q);
    // Once, at frame 0: the fade keeps the port state that holds it.
    ed.insert(
        NodeKey(1),
        "once",
        Unforkable(Ramps::steps(&[(0, UnitParam::Cutoff, 1.0)])),
    );
    let at = param(PROBE, UnitParam::Cutoff);
    ed.connect_param(at, ev(1)).unwrap();
    ed.commit().expect("commits");
    let _ = render(&mut exec, &mut ed, 128, 64);

    let fade = tutti_graph::Fade::new(Samples::new(128));
    let (c2, q2) = (Cell::new(0.0), Cell::new(0.0));
    ed.replace(NodeKey(PROBE), Unforkable(Probe::new(&c2, &q2)), fade)
        .expect("the same params fade");
    ed.commit().expect("commits");
    let out = render(&mut exec, &mut ed, 256, 64);
    assert!(
        out[0].iter().all(|&x| x == 1.0),
        "unclamped through the fade"
    );
    assert_eq!(ed.fades_in_flight(), 0, "the fade is over");

    ed.set_param_range(at, tutti_graph::testing::line(-1.0, 0.5))
        .expect("a range");
    let out = render(&mut exec, &mut ed, 64, 64);
    assert!(
        out[0].iter().all(|&x| x == 0.5),
        "the faded-in unit clamps on the next block: {:?}",
        &out[0][..4]
    );
}

/// A unit at a key declaring the same params in another order gets range
/// cells of its own: each of its ports clamps to its own param's range,
/// from its first block and after a move — never to the range of the
/// param the replaced unit had at that port.
#[test]
fn a_reordered_param_list_clamps_each_port_to_its_own_range() {
    let (cutoff, q) = (Cell::new(0.0), Cell::new(0.0));
    let (mut ed, mut exec) = probe_graph(64, &cutoff, &q);
    // Every block: the hard swap's fresh ports hear it from their first.
    ed.insert(NodeKey(1), "one", Unforkable(Hold { value: 1.0 }));
    let (cut_at, q_at) = (param(PROBE, UnitParam::Cutoff), param(PROBE, UnitParam::Q));
    for at in [cut_at, q_at] {
        ed.connect_param(at, ev(1)).unwrap();
    }
    ed.set_param_range(cut_at, tutti_graph::testing::line(-1.0, 0.25))
        .expect("a range");
    ed.set_param_range(q_at, tutti_graph::testing::line(-1.0, 0.75))
        .expect("a range");
    ed.commit().expect("commits");
    let out = render(&mut exec, &mut ed, 64, 64);
    assert!(out[0].iter().all(|&x| x == 0.25), "Cutoff on port 0");
    assert!(out[1].iter().all(|&x| x == 0.75), "Q on port 1");

    // A hard swap to a probe declaring `Q, Cutoff`: its output 0 is `Q`.
    ed.insert(
        NodeKey(PROBE),
        "probe",
        Unforkable(Probe::reversed(&cutoff, &q)),
    );
    ed.commit().expect("commits");
    let out = render(&mut exec, &mut ed, 64, 64);
    assert!(
        out[0].iter().all(|&x| x == 0.75),
        "Q, now on port 0, clamps to Q's range: {:?}",
        &out[0][..4]
    );
    assert!(
        out[1].iter().all(|&x| x == 0.25),
        "Cutoff, now on port 1, clamps to Cutoff's range"
    );
    ed.set_param_range(q_at, tutti_graph::testing::line(-1.0, 0.5))
        .expect("a range");
    let out = render(&mut exec, &mut ed, 64, 64);
    assert!(out[0].iter().all(|&x| x == 0.5), "a move reaches Q's port");
    assert!(out[1].iter().all(|&x| x == 0.25), "and only Q's");
}

/// `Editor::set_param_range` refuses a port of a node that is not there, and
/// changes nothing when it does.
#[test]
fn a_range_move_on_a_missing_node_is_refused() {
    let (cutoff, q) = (Cell::new(0.0), Cell::new(0.0));
    let (mut ed, _exec) = probe_graph(64, &cutoff, &q);
    let gone = param(99, UnitParam::Cutoff);
    assert!(matches!(
        ed.set_param_range(gone, tutti_graph::testing::line(0.0, 1.0)),
        Err(ParamRangeError::NoSuchNode { node }) if node == NodeKey(99)
    ));
    assert!(ed.spec().params.is_empty(), "nothing recorded");
    ed.commit().expect("the graph is untouched");
}

/// A range that shrinks around an event ramp in flight (which replaces the
/// base, starting from it) pins the value to its bound, and rewrites
/// neither the base nor the ramp: when it widens again, the value is where
/// the ramp has got to, frame for frame — having run on, unclamped, the
/// whole time.
///
/// An event source replaces the base, and its first ramp starts from the
/// base.
#[test]
fn a_shrinking_range_rewrites_neither_the_base_nor_a_ramp() {
    const BASE: f32 = 0.5;
    const TARGET: f64 = 2.0;
    const LEN: usize = 640;
    let (cutoff, q) = (Cell::new(BASE), Cell::new(0.0));
    let (mut ed, mut exec) = probe_graph(64, &cutoff, &q);
    ed.insert(
        NodeKey(1),
        "ramps",
        Unforkable(Ramps {
            plan: vec![(0, UnitParam::Cutoff, TARGET, LEN)],
            segs: Vec::new(),
            shaped: Vec::new(),
            events: Vec::new(),
        }),
    );
    let at = param(PROBE, UnitParam::Cutoff);
    ed.connect_param(at, EventOutputPort::new(NodeKey(1), 0))
        .unwrap();
    ed.commit().expect("commits");
    // The ramp's value at absolute frame `f`: `Ramp::step`'s arithmetic in
    // `f64`, from the base (the port's value before its first event),
    // crossing to the lane's `f32` once.
    let target = f32::from_unit(Hz::new(TARGET));
    let ramp = |f: u64| {
        let done = f as usize + 1;
        f32::from_unit(Hz::new(if done >= LEN {
            TARGET
        } else {
            f64::from(BASE) + (TARGET - f64::from(BASE)) * (done as f64 / LEN as f64)
        }))
    };
    let unbounded = (f32::NEG_INFINITY, f32::INFINITY);
    let mut frame = 0u64;
    let check = |out: &[Vec<f32>; 3], frame: &mut u64, range: (f32, f32), what: &str| {
        for (i, &v) in out[0].iter().enumerate() {
            let want = ramp(*frame + i as u64).clamp(range.0, range.1);
            assert_eq!(
                v.to_bits(),
                want.to_bits(),
                "{what}, frame {i}: {v} vs {want}"
            );
        }
        *frame += out[0].len() as u64;
    };
    let out = block(&mut exec, &mut ed, 64);
    check(&out, &mut frame, unbounded, "ramping");
    // Shrink below the base itself: the value sits on the upper bound.
    ed.set_param_range(at, tutti_graph::testing::line(0.0, 0.25))
        .expect("a range");
    for _ in 0..4 {
        let out = block(&mut exec, &mut ed, 64);
        assert!(out[0].iter().all(|&v| v == 0.25), "pinned to the bound");
        check(&out, &mut frame, (0.0, 0.25), "shrunk");
    }
    assert_eq!(cutoff.get(), BASE, "the base control is the node's own");
    ed.set_param_range(at, ParamRange::UNBOUNDED)
        .expect("a range");
    let out = block(&mut exec, &mut ed, 64);
    assert!(
        out[0][0] > ramp(63) && out[0][0] < target,
        "back on the ramp, mid-flight: {}",
        out[0][0]
    );
    check(&out, &mut frame, unbounded, "widened");
    for _ in 0..6 {
        let out = block(&mut exec, &mut ed, 64);
        check(&out, &mut frame, unbounded, "landed");
    }
}

// ---- random driven graphs: the parallel render is the one-participant render ----

/// One generated graph: per-frame signals and ramp sources driving probes,
/// some behind a latent sibling (so their param sources are delayed by
/// PDC).
#[derive(Clone, Debug)]
struct Gen {
    signals: Vec<u64>,
    ramps: Vec<Vec<(u64, UnitParam, f64, usize)>>,
    /// Per ramp source: the curve segments it sends as well (every shape,
    /// some resumed part-way), interleaved with its ramps.
    segs: Vec<Vec<(u64, ParamSegment)>>,
    /// Per ramp source: shaped ramps it sends as well (every shape).
    shaped: Vec<Vec<(u64, ParamRamp)>>,
    /// Per probe: the latency of the sibling on its audio input (0: none).
    probes: Vec<usize>,
    /// `(probe, param, source, range)` connections, applied at step `when`
    /// (replacing the port's source) and removed at `until` (if still the
    /// port's).
    edges: Vec<GenEdge>,
    /// `(step, probe, param, new base)`.
    moves: Vec<(usize, usize, usize, f32)>,
    /// `(step, probe)`: re-insert the probe (a new generation).
    regens: Vec<(usize, usize)>,
    /// `(step, probe, latency)`: re-insert the probe's sibling at another
    /// latency, so a param source's delay appears, grows, shrinks or goes.
    lags: Vec<(usize, usize, usize)>,
    /// `(step, probe, param, range)`: move a port's range with
    /// `Editor::set_param_range` after the step's commit, no commit of its
    /// own (`None`: unbounded).
    ranges: Vec<(usize, usize, usize, Option<(f64, f64)>)>,
    blocks: Vec<usize>,
}

#[derive(Clone, Debug)]
struct GenEdge {
    probe: usize,
    param: usize,
    /// `Ok(signal)` or `Err(ramp source)`.
    source: Result<usize, usize>,
    range: Option<(f64, f64)>,
    when: usize,
    until: usize,
}

const PARAMS: [UnitParam; 2] = [UnitParam::Cutoff, UnitParam::Q];
const MAX_BLOCK: usize = 96;

/// A segment shape for generator code `k`: every variant, the libm ones
/// (a non-integer power, both signs of `Exp`) included.
fn gen_shape(k: u8) -> Law {
    match k % 8 {
        0 => Law::Linear,
        1 => Law::Hold,
        2 => Law::PowerIn(Exponent::of(2.0)),
        3 => Law::PowerOut(Exponent::of(3.0)),
        4 => Law::PowerInOut(Exponent::of(2.0)),
        5 => Law::PowerIn(Exponent::of(1.7)),
        6 => Law::Exp(Curvature::of(3.0)),
        _ => Law::Exp(Curvature::of(-2.5)),
    }
}

/// One generated segment: its frame (inside the frames a run renders, at
/// most six blocks of `MAX_BLOCK`) and the segment.
fn gen_segment() -> impl Strategy<Value = (u64, ParamSegment)> {
    (
        0u64..500,
        0usize..2,
        -3.0f64..3.0,
        -3.0f64..3.0,
        0usize..60,
        any::<u8>(),
        prop::option::of((0usize..30, 1usize..80)),
    )
        .prop_map(|(at, p, from, to, len, k, resumed)| {
            let shape = gen_shape(k);
            let seg = match PARAMS[p] {
                UnitParam::Q => ParamSegment::new(
                    ParamKey::<Q>::Q,
                    Q::new(from),
                    Q::new(to),
                    Samples::new(len),
                )
                .law(shape),
                _ => ParamSegment::new(
                    ParamKey::<Hz>::CUTOFF,
                    Hz::new(from),
                    Hz::new(to),
                    Samples::new(len),
                )
                .law(shape),
            };
            let seg = match resumed {
                Some((pos, l)) => seg.resumed(Samples::new(pos), Samples::new(l)),
                None => seg,
            };
            (at, seg)
        })
}

/// One generated shaped ramp: its frame and the ramp (every shape).
fn gen_shaped_ramp() -> impl Strategy<Value = (u64, ParamRamp)> {
    (0u64..500, 0usize..2, -3.0f64..3.0, 0usize..60, any::<u8>()).prop_map(
        |(at, p, target, len, k)| {
            let ramp = match PARAMS[p] {
                UnitParam::Q => ParamRamp::new(ParamKey::<Q>::Q, Q::new(target), Samples::new(len)),
                _ => ParamRamp::new(ParamKey::<Hz>::CUTOFF, Hz::new(target), Samples::new(len)),
            };
            (at, ramp.with_shape(gen_shape(k)))
        },
    )
}

fn generator() -> impl Strategy<Value = Gen> {
    (1usize..=3, 0usize..=2, 1usize..=3, 1usize..=6).prop_flat_map(|(ns, nr, np, steps)| {
        let signals = prop::collection::vec(1u64..10_000, ns);
        let ramps = prop::collection::vec(
            prop::collection::vec(
                (0u64..1_500, 0usize..2, -3.0f64..3.0, 0usize..40)
                    .prop_map(|(at, p, t, l)| (at, PARAMS[p], t, l)),
                0..6,
            ),
            nr,
        );
        let segs = prop::collection::vec(prop::collection::vec(gen_segment(), 0..4), nr);
        let shaped = prop::collection::vec(prop::collection::vec(gen_shaped_ramp(), 0..4), nr);
        let probes = prop::collection::vec(prop_oneof![Just(0usize), 1usize..200], np);
        let edge = (
            0..np,
            0usize..2,
            prop_oneof![
                (0..ns).prop_map(Ok),
                (0..nr.max(1)).prop_map(move |r| if nr == 0 { Ok(0) } else { Err(r) })
            ],
            prop::option::of((-2.0f64..0.0, 0.0f64..2.0)),
            0..steps,
            0..steps + 1,
        )
            .prop_map(|(probe, param, source, range, when, until)| GenEdge {
                probe,
                param,
                source,
                range,
                when,
                until,
            });
        (
            signals,
            (ramps, segs, shaped),
            probes,
            prop::collection::vec(edge, 0..8),
            prop::collection::vec((0..steps, 0..np, 0usize..2, -1.0f32..1.0), 0..4),
            prop::collection::vec((0..steps, 0..np), 0..2),
            prop::collection::vec(
                (0..steps, 0..np, prop_oneof![Just(0usize), 1usize..200]),
                0..3,
            ),
            prop::collection::vec(1usize..=MAX_BLOCK, steps),
            prop::collection::vec(
                (
                    0..steps,
                    0..np,
                    0usize..2,
                    prop::option::of(
                        (-1.5f64..0.5, -0.5f64..1.5).prop_map(|(a, b)| (a.min(b), a.max(b))),
                    ),
                ),
                0..4,
            ),
        )
            .prop_map(
                |(
                    signals,
                    (ramps, segs, shaped),
                    probes,
                    edges,
                    moves,
                    regens,
                    lags,
                    blocks,
                    ranges,
                )| {
                    Gen {
                        signals,
                        ramps,
                        segs,
                        shaped,
                        probes,
                        edges,
                        moves,
                        regens,
                        lags,
                        ranges,
                        blocks,
                    }
                },
            )
    })
}

/// Key layout: signals `100 + i`, ramp sources `200 + i`, probes `300 + i`,
/// siblings `400 + i`. Returns every step's output, channel by channel, from
/// an executor on `workers` participants.
fn render_generated(g: &Gen, workers: usize) -> Vec<Vec<Vec<f32>>> {
    let prep = prepare(MAX_BLOCK);
    let (mut ed, mut exec) = Editor::new(prep);
    common::pooled(&mut exec, workers);
    let cells: Vec<[Cell; 2]> = g
        .probes
        .iter()
        .map(|_| [Cell::new(0.5), Cell::new(-0.25)])
        .collect();
    let probe = |i: usize| Probe::new(&cells[i][0], &cells[i][1]).with_corners();

    let mut outputs = Vec::new();
    for (i, &seed) in g.signals.iter().enumerate() {
        ed.insert(NodeKey(100 + i as u64), "sig", Unforkable(Signal { seed }));
    }
    for (i, plan) in g.ramps.iter().enumerate() {
        ed.insert(
            NodeKey(200 + i as u64),
            "ramps",
            Unforkable(Ramps {
                plan: plan.clone(),
                segs: g.segs[i].clone(),
                shaped: g.shaped[i].clone(),
                events: Vec::new(),
            }),
        );
    }
    for (i, &lag) in g.probes.iter().enumerate() {
        let k = NodeKey(300 + i as u64);
        ed.insert(k, "probe", Unforkable(probe(i)));
        for c in 0..4 {
            outputs.push(PortSource::Node(OutputPort::new(k, c)));
        }
        // Every probe has a sibling (of latency 0 when it adds none), so a
        // later latency change has a node to re-insert.
        let s = NodeKey(400 + i as u64);
        ed.insert(s, "lag", Unforkable(Lag::new(lag)));
        // Fed by the first signal, so the sibling carries something.
        ed.connect_edge(EdgeId::into_port(
            InputPort::new(s, 0),
            Edge::Direct(PortSource::Node(OutputPort::new(NodeKey(100), 0))),
        ))
        .unwrap();
        ed.connect_edge(EdgeId::into_port(
            InputPort::new(k, 0),
            Edge::Direct(PortSource::Node(OutputPort::new(s, 0))),
        ))
        .unwrap();
    }
    ed.wire_declared_outputs(outputs.clone()).unwrap();

    let width = outputs.len();
    let mut rendered = Vec::new();
    for (step, &n) in g.blocks.iter().enumerate() {
        for e in &g.edges {
            let at = ParamIn {
                node: NodeKey(300 + e.probe as u64),
                param: PARAMS[e.param].into(),
            };
            let from = match e.source {
                Ok(s) => ev(100 + s as u64),
                Err(r) => ev(200 + r as u64),
            };
            if e.when == step {
                // One source per port: a later edge on the
                // port replaces whichever it had.
                ed.connect_param(at, from).unwrap();
                if let Some((lo, hi)) = e.range {
                    ed.set_param_range(at, tutti_graph::testing::line(lo, hi))
                        .expect("a range");
                }
            }
            if e.until == step && e.until > e.when {
                ed.disconnect_param(at, from);
            }
        }
        for &(s, p, k, v) in &g.moves {
            if s == step {
                cells[p][k].set(v);
            }
        }
        for &(s, p, lag) in &g.lags {
            if s == step && step > 0 {
                ed.insert(NodeKey(400 + p as u64), "lag", Unforkable(Lag::new(lag)));
            }
        }
        for &(s, p) in &g.regens {
            if s == step && step > 0 {
                // `insert` at a key is a new generation.
                ed.insert(NodeKey(300 + p as u64), "probe", Unforkable(probe(p)));
            }
        }
        ed.commit().expect("the generated graph compiles");
        // Range moves, after the commit: a control each.
        for &(s, p, k, r) in &g.ranges {
            if s == step {
                let at = ParamIn {
                    node: NodeKey(300 + p as u64),
                    param: PARAMS[k].into(),
                };
                let r = r.map_or(ParamRange::UNBOUNDED, |(lo, hi)| {
                    tutti_graph::testing::line(lo, hi)
                });
                ed.set_param_range(at, r).expect("a range");
            }
        }

        let out = common::block(&mut exec, n, width);
        ed.collect();
        rendered.push(out);
    }
    rendered
}

proptest! {
    #![proptest_config(ProptestConfig { cases: tutti_fixtures::cases(256), ..ProptestConfig::default() })]

    /// A parallel render of random driven graphs is the one-participant render, bit
    /// for bit — per-frame step sources, ramp sources, shaped ramps and curve
    /// segments (every shape, some segments resumed part-way, interrupting each
    /// other and ramps; one source per port, replacing its base, and replaced by
    /// the next one connected there), ranges, PDC-delayed sources, connections
    /// made and broken mid-stream (declicks), base moves, latency changes (param
    /// delays appearing, growing, shrinking), regenerated probes and ranges moved
    /// without a commit — on every port's value and corners (`ParamInput::corners`,
    /// the probes' third readout).
    #[test]
    fn modulated_graphs_render_alike_on_any_participant_count(g in generator()) {
        let serial = render_generated(&g, 1);
        for workers in [3, 8] {
            let parallel = render_generated(&g, workers);
            for (step, (a, b)) in serial.iter().zip(&parallel).enumerate() {
                for (c, (x, y)) in a.iter().zip(b).enumerate() {
                    for (i, (p, q)) in x.iter().zip(y).enumerate() {
                        prop_assert_eq!(
                            p.to_bits(),
                            q.to_bits(),
                            "{} participants, step {}, channel {}, frame {}: {} vs {}\n{:?}",
                            workers, step, c, i, q, p, g
                        );
                    }
                }
            }
        }
    }
}

/// `Editor::param_range_cell` hands out a read-only view of the very cell
/// the port clamps to: `set_param_range` is read back through it on the
/// spot, the next block clamps to it, and a later commit (which rewrites
/// every cell from the editor's values) leaves it reading the same range. The
/// cell exists once the node is staged and is the one the commit hands the
/// unit. A param the node does not declare, or a key not staged, has none.
///
/// The handle is read-only: a store into the cell alone would be undone by
/// the next commit, so the test writes through the supported path,
/// `set_param_range`, and asserts the handle sees it.
#[test]
fn a_range_cell_handle_is_the_ports_own() {
    const SEED: u64 = 29;
    let (cutoff, q) = (Cell::new(0.0), Cell::new(0.0));
    let (mut ed, mut exec) = probe_graph(64, &cutoff, &q);
    ed.insert(NodeKey(1), "sig", Unforkable(Signal { seed: SEED }));
    let at = param(PROBE, UnitParam::Cutoff);
    let q_at = param(PROBE, UnitParam::Q);
    let staged = ed
        .param_range_cell(at)
        .expect("a staged node's port has its cell");
    for p in [at, q_at] {
        ed.connect_param(p, ev(1)).unwrap();
    }
    ed.commit().expect("commits");
    assert!(ed.param_range_cell(param(PROBE, UnitParam::Wet)).is_none());
    assert!(ed.param_range_cell(param(1, UnitParam::Cutoff)).is_none());
    let cell = ed.param_range_cell(at).expect("a declared, committed port");
    assert!(
        cell.same_cell(&staged),
        "the commit hands the unit the staged cell"
    );
    assert_eq!(cell.current(), RangeView::unbounded(UnitParam::Cutoff));

    ed.set_param_range(at, tutti_graph::testing::line(-0.5, 0.5))
        .expect("a range");
    assert_eq!(
        cell.current(),
        RangeView::Line { lo: -0.5, hi: 0.5 },
        "read back at once"
    );

    let frame = block(&mut exec, &mut ed, 64)[0].len() as u64;
    ed.set_param_range(at, tutti_graph::testing::line(-0.25, 0.25))
        .expect("a range");
    assert_eq!(
        cell.current(),
        RangeView::Line {
            lo: -0.25,
            hi: 0.25
        }
    );
    // An unrelated commit (another node joins): the cell is rewritten from
    // the editor's values, which hold the same range.
    ed.insert(NodeKey(3), "other", Unforkable(Signal { seed: 1 }));
    ed.commit().expect("commits");
    assert_eq!(
        cell.current(),
        RangeView::Line {
            lo: -0.25,
            hi: 0.25
        },
        "a commit keeps it"
    );
    let out = block(&mut exec, &mut ed, 64);
    assert!(out[0].contains(&0.25) && out[0].contains(&-0.25));
    for (i, &v) in out[0].iter().enumerate() {
        let want = signal_word(SEED, frame + i as u64).clamp(-0.25, 0.25);
        assert_eq!(v.to_bits(), want.to_bits(), "cutoff, frame {i}");
    }
    // Q's port keeps its own (unbounded) range.
    assert!(out[1].iter().any(|v| v.abs() > 0.25), "Q is not clamped");
}

/// **A port's corners are where its trajectory changes piece, and a re-send
/// is none, whatever the blocks** (`ParamInput::corners`). A source sends a
/// 40-frame segment at 10 (one step in, so it lands on 49), the same piece
/// resumed at 20 and at 30 (a source's re-send, a resync), the piece at rest
/// on its end at 70, then a new 8-frame segment at 80 (landing on 87). The
/// corners are 10, 49, 80 and 87 at blocks of 1, 64 and 100 frames.
#[test]
fn corners_skip_a_resend_at_any_block_size() {
    let key = ParamKey::<Hz>::CUTOFF;
    let a = ParamSegment::new(key, Hz::new(100.0), Hz::new(500.0), Samples::new(40));
    let along = |frames: usize| a.resumed(a.position() + Samples::new(frames), a.length());
    let b = ParamSegment::new(key, Hz::new(500.0), Hz::new(200.0), Samples::new(8));
    let source = || Ramps {
        plan: Vec::new(),
        segs: vec![
            (10, a),
            (20, along(10)),
            (30, along(20)),
            (70, along(60)),
            (80, b),
        ],
        shaped: Vec::new(),
        events: Vec::new(),
    };
    let render = |block: usize| -> Vec<u32> {
        let (cutoff, q) = (Cell::new(0.0), Cell::new(0.0));
        let prep = prepare(128);
        let (mut ed, mut exec) = Editor::new(prep);
        let probe = Probe::new(&cutoff, &q).with_corners();
        ed.insert(NodeKey(PROBE), "probe", Unforkable(probe));
        ed.insert(NodeKey(1), "src", Unforkable(source()));
        ed.wire_declared_outputs((0..4).map(|c| PortSource::Node(port(PROBE, c))))
            .unwrap();
        ed.connect_param(param(PROBE, UnitParam::Cutoff), ev(1))
            .unwrap();
        ed.commit().expect("commits");
        let mut corners = Vec::new();
        let mut done = 0;
        while done < 128 {
            let n = block.min(128 - done);
            let out = common::block(&mut exec, n, 4);
            ed.collect();
            corners.extend(
                (0..n)
                    .filter(|&i| out[3][i] != 0.0)
                    .map(|i| (done + i) as u32),
            );
            done += n;
        }
        corners
    };
    for block in [1, 64, 100] {
        assert_eq!(render(block), [10, 49, 80, 87], "blocks of {block}");
    }
}

/// **A port's effective cell reads the lane's last frame while it drives the
/// port, held to the range, and reads no lane once it stops.** A source
/// holding 1.0 on the cutoff: before it is connected the staged cell reads no
/// lane; after the connect's declick the cell reads 1.0; a range of
/// `-0.5..=0.5` holds it to 0.5, and the base cell never moves; after the
/// disconnect's declick the cell reads no lane again. A port that is not
/// driven reads no lane throughout.
#[test]
fn an_effective_cell_reads_the_lane_and_then_no_lane() {
    let (cutoff, q) = (Cell::new(0.25), Cell::new(0.25));
    let (mut ed, mut exec) = probe_graph(64, &cutoff, &q);
    ed.insert(NodeKey(1), "one", Unforkable(Hold { value: 1.0 }));
    let at = param(PROBE, UnitParam::Cutoff);
    let cell = ed.param_effective_cell(at).expect("a staged node's port");
    assert!(
        ed.param_effective_cell(param(PROBE, UnitParam::Wet))
            .is_none()
    );
    assert!(
        ed.param_effective_cell(param(7, UnitParam::Cutoff))
            .is_none()
    );
    ed.commit().expect("commits");
    let _ = render(&mut exec, &mut ed, 128, 64);
    assert_eq!(cell.current(), None, "nothing drives the port");

    ed.connect_param(at, ev(1)).unwrap();
    ed.commit().expect("connects");
    let _ = render(&mut exec, &mut ed, 1024, 64);
    assert_eq!(cell.current(), Some(1.0), "the lane's last frame");
    assert!(
        cell.same_cell(&ed.param_effective_cell(at).expect("the same port")),
        "a commit keeps the cell"
    );
    assert_eq!(cutoff.get(), 0.25, "the base is not the lane's");

    ed.set_param_range(at, tutti_graph::testing::line(-0.5, 0.5))
        .expect("a range");
    let _ = render(&mut exec, &mut ed, 64, 64);
    assert_eq!(cell.current(), Some(0.5), "held to the range");
    assert_eq!(cutoff.get(), 0.25);

    assert!(ed.disconnect_param(at, ev(1)));
    ed.commit().expect("disconnects");
    let _ = render(&mut exec, &mut ed, 1024, 64);
    assert_eq!(cell.current(), None, "the lane is gone");
}

/// **A lane's NaN is never latched into the effective cell.** A source steps
/// the cutoff to 2.0 at frame 10, to NaN at 100 and to 3.0 at 200: after each
/// 64-frame block the cell reads 2.0, then no lane (the block's last frame is
/// NaN, and so the next's), then 3.0.
#[test]
fn a_nan_lane_is_never_latched_in_the_effective_cell() {
    let (cutoff, q) = (Cell::new(0.0), Cell::new(0.0));
    let (mut ed, mut exec) = probe_graph(64, &cutoff, &q);
    ed.insert(
        NodeKey(1),
        "ramps",
        Unforkable(Ramps {
            plan: vec![
                (10, UnitParam::Cutoff, 2.0, 0),
                (100, UnitParam::Cutoff, f64::NAN, 0),
                (200, UnitParam::Cutoff, 3.0, 0),
            ],
            segs: Vec::new(),
            shaped: Vec::new(),
            events: Vec::new(),
        }),
    );
    let at = param(PROBE, UnitParam::Cutoff);
    let cell = ed.param_effective_cell(at).expect("a staged node's port");
    ed.connect_param(at, ev(1)).unwrap();
    ed.commit().expect("commits");
    let mut seen = Vec::new();
    for _ in 0..4 {
        let _ = render(&mut exec, &mut ed, 64, 64);
        seen.push(cell.current());
    }
    assert_eq!(seen, [Some(2.0), None, None, Some(3.0)]);
}

/// A source holding `value` on the cutoff, connected, with the probe's
/// effective cell and its executor after the lane settled.
fn driven_probe(value: f64) -> (Editor, Executor, tutti_graph::EffectiveCell, Cell) {
    let (cutoff, q) = (Cell::new(0.25), Cell::new(0.25));
    let (mut ed, mut exec) = probe_graph(64, &cutoff, &q);
    ed.insert(NodeKey(1), "one", Unforkable(Hold { value }));
    let at = param(PROBE, UnitParam::Cutoff);
    let cell = ed.param_effective_cell(at).expect("a staged port");
    ed.connect_param(at, ev(1)).unwrap();
    ed.commit().expect("commits");
    let _ = render(&mut exec, &mut ed, 1024, 64);
    assert_eq!(cell.current(), Some(value as f32 as f64), "driven");
    (ed, exec, cell, cutoff)
}

/// **A driven unit replaced at its key by one nothing drives reads no lane
/// after the replace.** The key's cell was `Driven` by the old unit's state;
/// the incoming state, new to the cell, releases it on its first block. Cut
/// and crossfaded replaces both.
#[test]
fn a_driven_unit_replaced_by_an_undriven_one_reads_the_base() {
    for fade in [
        tutti_graph::Fade::new(Samples::new(0)),
        tutti_graph::Fade::new(Samples::new(128)),
    ] {
        let (mut ed, mut exec, cell, _) = driven_probe(1.0);
        let (c2, q2) = (Cell::new(0.5), Cell::new(0.5));
        ed.replace(NodeKey(PROBE), Unforkable(Probe::new(&c2, &q2)), fade)
            .expect("replaces");
        assert!(ed.disconnect_param(param(PROBE, UnitParam::Cutoff), ev(1)));
        ed.commit().expect("commits");
        let _ = render(&mut exec, &mut ed, 1024, 64);
        assert_eq!(cell.current(), None, "no lane after {fade:?}");
    }
}

/// **A driven unit replaced by a driven one reads the new lane's value, not
/// the base**, cut or crossfaded.
#[test]
fn a_driven_unit_replaced_by_a_driven_one_reads_the_lane() {
    for fade in [
        tutti_graph::Fade::new(Samples::new(0)),
        tutti_graph::Fade::new(Samples::new(128)),
    ] {
        let (mut ed, mut exec, cell, _) = driven_probe(1.0);
        let (c2, q2) = (Cell::new(0.5), Cell::new(0.5));
        ed.replace(NodeKey(PROBE), Unforkable(Probe::new(&c2, &q2)), fade)
            .expect("replaces");
        ed.commit().expect("commits");
        let _ = render(&mut exec, &mut ed, 1024, 64);
        assert_eq!(cell.current(), Some(1.0), "the lane after {fade:?}");
    }
}
