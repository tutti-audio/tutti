//! Test and stimulus nodes: sources that feed a graph a known signal, and the
//! plumbing (pass-through, fan-out, sink) a test graph is wired out of.
//!
//! Available with the `testing` feature; enable it from `[dev-dependencies]`.
//!
//! - [`Const`] and [`Osc`] are sources: a constant, or a sine, saw, square or
//!   triangle ([`OscillatorWave`]) in its naive closed form.
//! - [`Through`], [`Split`] and [`Sink`] are plumbing: pass-through, fan-out
//!   from one input, and a sink with no outputs.
//!
//! Widths are runtime: every node takes a [`ChannelLayout`], so a stereo tone
//! is one node, `Osc::sine(Hz::new(440.0)).with_layout(ChannelLayout::STEREO)`.
//! Each is a plain graph [`Node`] and its own [`IntoNode`], forkable by clone
//! (none shares state with its clones), so a test graph is built the same way
//! a production one is: `GraphBuilder::add(Osc::sine(..))`.
//!
//! # Examples
//!
//! ```
//! use tutti_buffers::MaxBlock;
//! use tutti_units::{Hz, SampleRate, Samples};
//! use tutti_buffers::ChannelLayout;
//! use tutti_graph_node::Prepare;
//! use tutti_graph::GraphBuilder;
//! use tutti_nodes::testing::Osc;
//!
//! let mut g = GraphBuilder::new(ChannelLayout::EMPTY, ChannelLayout::STEREO);
//! let tone = g.add(Osc::sine(Hz::new(440.0)).with_layout(ChannelLayout::STEREO));
//! g.pipe_output(tone);
//! let mut r = g
//!     .renderer(Prepare::new(SampleRate::SR_48K, MaxBlock::of(Samples::new(64))))
//!     .expect("builds");
//! let out = r.render(64);
//! assert_eq!(out.len(), 2);
//! ```
//!
//! # Not for production audio
//!
//! The oscillators are **naive** — not band-limited. A saw or square here
//! aliases above a few kHz, which a test wants (the samples are a closed-form
//! function of the phase, so an expected value can be written down) and a
//! synth does not. `tutti-polysynth` owns the audio-rate oscillators an
//! instrument plays.

use std::sync::atomic::Ordering;
use tutti_buffers::{Float, Sample};
use tutti_dsp::OscillatorWave;

use tutti_buffers::ChannelLayout;
use tutti_graph_node::{
    Cx, ForkByClone, IntoNode, Io, Node, NodeParts, ParamSet, Prepare, Shape, Status,
};
use tutti_units::{
    Amplitude, Azimuth, Elevation, Hz, Phase, PhaseIncrement, PhaseStep, RunningPhase, SampleRate,
    UnitAddr, UnitParam,
};

/// Aims a panner at `azimuth` and `elevation` through its [`ParamSet`]: the
/// two writes a test makes together, straight into the two cells (a bearing
/// `ParamSet::set` refuses, NaN, can still arrive there). The panner wraps the
/// bearing and clamps the height when it reads them.
///
/// # Panics
///
/// If `params` has no `Azimuth` or `Elevation` cell.
pub fn aim(params: &ParamSet, azimuth: Azimuth, elevation: Elevation) {
    write_cell(params, UnitParam::Azimuth, azimuth.get());
    write_cell(params, UnitParam::Elevation, elevation.get());
}

/// Writes `value` into `param`'s cell, where `ParamSet::set` would refuse it
/// (NaN, an infinity, a figure its unit's range excludes): the cell is how a
/// modulation lane or a plugin host delivers a hostile value to a node.
///
/// # Panics
///
/// If `params` has no cell at `param`.
pub fn write_cell(params: &ParamSet, param: impl Into<UnitAddr>, value: f64) {
    let param = param.into();
    let cell = params
        .cell(param)
        .unwrap_or_else(|| panic!("the node addresses {param:?}"));
    cell.store(value, Ordering::Release);
}

/// A constant source: no inputs, one output per channel, each holding its
/// value forever.
///
/// The value is a raw **sample**, not a unit: a DC level can be negative, so it
/// is not an [`Amplitude`] (a gain, floored at zero), and it is multiplied onto
/// nothing, so it is not any other control either. It is the signal itself —
/// the thing the unit newtypes describe properties *of*.
#[derive(Clone, Debug, PartialEq)]
pub struct Const {
    values: Vec<f32>,
}

impl Const {
    /// Creates a constant `value` on every channel of `layout`.
    pub fn new(value: f32, layout: impl Into<ChannelLayout>) -> Self {
        let channels = layout.into().count() as usize;
        Self {
            values: vec![value; channels],
        }
    }

    /// Creates a one-channel constant.
    pub fn mono(value: f32) -> Self {
        Self::new(value, ChannelLayout::MONO)
    }

    /// Creates a constant with one value per channel, so channels can be told
    /// apart. The width is `values.len()`.
    ///
    /// `values` is one frame in any [`Sample`] format, the shape
    /// [`Interleaved::frame`](tutti_buffers::Interleaved::frame) hands out.
    pub fn frame<S: Sample>(values: &[S]) -> Self {
        Self {
            values: values.iter().map(|v| v.convert_to::<f32>()).collect(),
        }
    }
}

impl IntoNode for Const {
    type Controls = ();
    fn into_parts(self) -> NodeParts<()> {
        ForkByClone(self).into_parts()
    }
}

impl Node for Const {
    /// Nothing drives a source, so there is nothing to drain: what it emits
    /// *is* the signal, and it stops when the render does — `Tail::None`, the
    /// convention a graph's tail walk relies on (`Unbounded` here would make
    /// every graph with a stimulus in it unspendable).
    fn shape(&self) -> Shape {
        Shape::source_unassigned(
            ChannelLayout::try_from(self.values.len()).expect("a stimulus has few channels"),
        )
        .cost(tutti_graph_node::Cost::Light)
    }

    fn prepare(&mut self, _: &Prepare) {}

    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
        for (c, &v) in self.values.iter().enumerate() {
            io.output(c).fill(v);
        }
        Status::Modified
    }

    fn reset(&mut self) {}
}

/// The naive closed form of `wave` at `phase` in cycles, `0..1`: no
/// band-limiting, so a test reads the exact shape.
#[inline]
fn naive(wave: OscillatorWave, phase: Phase) -> f64 {
    let turns = phase.get();
    match wave {
        OscillatorWave::Sine => phase.sin(),
        OscillatorWave::Saw => 2.0 * turns - 1.0,
        OscillatorWave::Square => {
            if turns < 0.5 {
                1.0
            } else {
                -1.0
            }
        }
        OscillatorWave::Triangle => 1.0 - 4.0 * (turns - 0.5).abs(),
    }
}

/// A fixed-frequency oscillator: no inputs, the same signal on every channel
/// of its layout.
///
/// The phase starts at [`RunningPhase::START`] unless [`with_phase`](Self::with_phase)
/// says otherwise, and is a [`RunningPhase`], so a long render does not
/// drift. The start phase is deterministic: a stimulus a test measures should
/// start where the test says.
///
/// **Starts at the placeholder [`SampleRate::DEFAULT`]** until it is
/// prepared ([`Node::prepare`], which a graph does at insert).
#[derive(Clone, Debug, PartialEq)]
pub struct Osc {
    waveform: OscillatorWave,
    frequency: Hz,
    amplitude: Amplitude,
    layout: ChannelLayout,
    sample_rate: SampleRate,
    /// Where the cycle starts, and where `reset` returns it.
    start: RunningPhase,
    /// Position in the cycle, advanced by one step per sample.
    phase: RunningPhase,
}

impl Osc {
    /// Creates a mono, unity-amplitude oscillator of `waveform` at `frequency`.
    #[must_use]
    pub fn new(waveform: OscillatorWave, frequency: Hz) -> Self {
        Self {
            waveform,
            frequency,
            amplitude: Amplitude::UNITY,
            layout: ChannelLayout::MONO,
            sample_rate: SampleRate::DEFAULT,
            start: RunningPhase::START,
            phase: RunningPhase::START,
        }
    }

    /// Creates a sine oscillator.
    pub fn sine(frequency: Hz) -> Self {
        Self::new(OscillatorWave::Sine, frequency)
    }

    /// Creates a naive (not band-limited) saw oscillator.
    pub fn saw(frequency: Hz) -> Self {
        Self::new(OscillatorWave::Saw, frequency)
    }

    /// Creates a naive (not band-limited) square oscillator.
    pub fn square(frequency: Hz) -> Self {
        Self::new(OscillatorWave::Square, frequency)
    }

    /// Creates a naive (not band-limited) triangle oscillator.
    pub fn triangle(frequency: Hz) -> Self {
        Self::new(OscillatorWave::Triangle, frequency)
    }

    /// Scales the output by `amplitude`.
    #[must_use]
    pub fn with_amplitude(mut self, amplitude: Amplitude) -> Self {
        self.amplitude = amplitude;
        self
    }

    /// Starts the cycle at `phase` rather than 0. A sine sampled off its peaks is how
    /// a test gets a true peak that falls *between* samples.
    ///
    /// `phase` is in turns and is wrapped into `[0, 1)` here, so `1.25` and
    /// `-0.75` both start a quarter-cycle in. `Phase` is a bare `pub` newtype, so an
    /// unwrapped value is constructible, and the naive closed forms assume `0..1`.
    #[must_use]
    pub fn with_phase(mut self, phase: Phase) -> Self {
        self.start = RunningPhase::at(phase);
        self.phase = self.start;
        self
    }

    /// Puts the signal on every channel of `layout`.
    #[must_use]
    pub fn with_layout(mut self, layout: impl Into<ChannelLayout>) -> Self {
        self.layout = layout.into();
        self
    }

    /// The next sample, advancing the phase.
    #[inline]
    fn next(&mut self) -> f32 {
        let y =
            naive(self.waveform, Phase::new(f64::from_phase(self.phase))) * self.amplitude.get();
        self.phase = self
            .phase
            .advance(PhaseStep::from(PhaseIncrement::per_sample(
                self.frequency,
                self.sample_rate,
            )));
        y as f32
    }
}

impl IntoNode for Osc {
    type Controls = ();
    fn into_parts(self) -> NodeParts<()> {
        ForkByClone(self).into_parts()
    }
}

impl Node for Osc {
    /// A generator at zero latency; `Tail::None`, as [`Const`]'s.
    fn shape(&self) -> Shape {
        Shape::source_unassigned(self.layout).cost(tutti_graph_node::Cost::Moderate)
    }

    fn prepare(&mut self, prepare: &Prepare) {
        self.sample_rate = prepare.sample_rate();
    }

    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
        let channels = usize::from(self.layout.count());
        for i in 0..io.frames() {
            let y = self.next();
            for c in 0..channels {
                io.output(c)[i] = y;
            }
        }
        Status::Modified
    }

    fn reset(&mut self) {
        self.phase = self.start;
    }
}

/// A pass-through node: `N` inputs copied unchanged to `N` outputs.
///
/// The node a test uses where it needs *a* node of a given width and no
/// processing: a sink port to declare wiring into, a stand-in for a track.
#[derive(Clone, Debug, PartialEq)]
pub struct Through {
    layout: ChannelLayout,
}

impl Through {
    /// Creates a pass-through `layout` wide.
    pub fn new(layout: impl Into<ChannelLayout>) -> Self {
        Self {
            layout: layout.into(),
        }
    }

    /// Creates a one-channel pass-through.
    pub fn mono() -> Self {
        Self::new(ChannelLayout::MONO)
    }
}

impl IntoNode for Through {
    type Controls = ();
    fn into_parts(self) -> NodeParts<()> {
        ForkByClone(self).into_parts()
    }
}

impl Node for Through {
    /// A copy stops with its input: `Tail::None`.
    fn shape(&self) -> Shape {
        Shape::through_unassigned(self.layout).cost(tutti_graph_node::Cost::Light)
    }

    fn prepare(&mut self, _: &Prepare) {}

    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
        let (ins, mut outs) = io.split();
        for c in 0..usize::from(self.layout.count()) {
            outs.get(c).copy_from_slice(ins.get(c));
        }
        Status::Modified
    }

    fn reset(&mut self) {}
}

/// A fan-out node: one input copied to every channel of `layout`.
#[derive(Clone, Debug, PartialEq)]
pub struct Split {
    layout: ChannelLayout,
}

impl Split {
    /// Creates a fan-out from one input to `layout`'s channels.
    pub fn new(layout: impl Into<ChannelLayout>) -> Self {
        Self {
            layout: layout.into(),
        }
    }
}

impl IntoNode for Split {
    type Controls = ();
    fn into_parts(self) -> NodeParts<()> {
        ForkByClone(self).into_parts()
    }
}

impl Node for Split {
    /// A copy stops with its input: `Tail::None`.
    fn shape(&self) -> Shape {
        Shape::buses(
            tutti_graph_node::Buses::unassigned(ChannelLayout::MONO),
            tutti_graph_node::Buses::unassigned(self.layout),
        )
        .cost(tutti_graph_node::Cost::Light)
    }

    fn prepare(&mut self, _: &Prepare) {}

    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
        let (ins, mut outs) = io.split();
        for c in 0..usize::from(self.layout.count()) {
            outs.get(c).copy_from_slice(ins.get(0));
        }
        Status::Modified
    }

    fn reset(&mut self) {}
}

/// A sink node: `N` inputs, no outputs; consumes whatever is wired into it.
#[derive(Clone, Debug, PartialEq)]
pub struct Sink {
    layout: ChannelLayout,
}

impl Sink {
    /// Creates a sink `layout` wide.
    pub fn new(layout: impl Into<ChannelLayout>) -> Self {
        Self {
            layout: layout.into(),
        }
    }

    /// Creates a one-channel sink.
    pub fn mono() -> Self {
        Self::new(ChannelLayout::MONO)
    }
}

impl IntoNode for Sink {
    type Controls = ();
    fn into_parts(self) -> NodeParts<()> {
        ForkByClone(self).into_parts()
    }
}

impl Node for Sink {
    fn shape(&self) -> Shape {
        Shape::sink_unassigned(self.layout).cost(tutti_graph_node::Cost::Light)
    }

    fn prepare(&mut self, _: &Prepare) {}

    fn process(&mut self, _: &Cx<'_>, _: Io<'_>) -> Status {
        Status::Modified
    }

    fn reset(&mut self) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::TAU;
    use tutti_buffers::MaxBlock;
    use tutti_buffers::Planes;
    use tutti_graph::Renderer;
    use tutti_units::Samples;

    /// `node` alone in a graph at `rate`, in blocks of `block` frames.
    fn solo<N: IntoNode<Controls = ()>>(node: N, rate: SampleRate, block: usize) -> Renderer {
        let (mut solo, ..) =
            Renderer::alone(node, Prepare::new(rate, MaxBlock::of(Samples::new(64))));
        solo.set_block(Samples::new(block));
        solo
    }

    /// The oscillator's samples are the closed form of its phase, on every
    /// channel, and a render in blocks of one frame agrees with a render in
    /// one block, sample for sample.
    #[test]
    fn oscillator_samples_are_the_closed_form_of_the_phase() {
        let sr = SampleRate::SR_8K;
        // 1 kHz at 8 kHz: exactly 8 samples per cycle, so the phases are
        // k/8 and every expected value is exact.
        for (osc, expect) in [
            (
                Osc::sine(Hz::new(1_000.0)),
                (0..16)
                    .map(|k| ((k % 8) as f64 / 8.0 * TAU).sin() as f32)
                    .collect::<Vec<_>>(),
            ),
            (
                Osc::saw(Hz::new(1_000.0)),
                (0..16).map(|k| 2.0 * (k % 8) as f32 / 8.0 - 1.0).collect(),
            ),
            (
                Osc::square(Hz::new(1_000.0)),
                (0..16)
                    .map(|k| if k % 8 < 4 { 1.0 } else { -1.0 })
                    .collect(),
            ),
            (
                Osc::triangle(Hz::new(1_000.0)),
                [-1.0, -0.5, 0.0, 0.5, 1.0, 0.5, 0.0, -0.5].repeat(2),
            ),
        ] {
            let stereo = osc.clone().with_layout(ChannelLayout::STEREO);
            let ticked = solo(stereo.clone(), sr, 1).render(16);
            let blocked = solo(stereo, sr, 16).render(16);
            for (k, &e) in expect.iter().enumerate() {
                let frame = [ticked[0][k], ticked[1][k]];
                assert!(
                    (frame[0] - e).abs() < 1e-6 && frame[1] == frame[0],
                    "{:?} block of one, frame {k}: {frame:?}, expected {e}",
                    osc.waveform
                );
                for (c, ch) in blocked.iter().enumerate() {
                    assert!(
                        (ch[k] - e).abs() < 1e-6,
                        "{:?} process ch{c} frame {k}: {}, expected {e}",
                        osc.waveform,
                        ch[k]
                    );
                }
            }
        }
    }

    /// Amplitude scales, the sample rate sets the pitch, and `reset` returns
    /// the phase to its start.
    #[test]
    fn amplitude_rate_and_reset_are_honoured() {
        let mut osc = Osc::sine(Hz::new(1_000.0)).with_amplitude(Amplitude::new(0.25));
        osc.prepare(&Prepare::new(
            SampleRate::of(4_000.0),
            MaxBlock::of(Samples::new(64)),
        ));
        let first: Vec<f32> = (0..4).map(|_| osc.next()).collect();
        // Quarter-cycle steps: 0, +peak, 0, −peak.
        let expect = [0.0, 0.25, 0.0, -0.25];
        for (k, &e) in expect.iter().enumerate() {
            assert!((first[k] - e).abs() < 1e-6, "frame {k}");
        }
        let _ = osc.next(); // off the cycle's start
        Node::reset(&mut osc);
        let replay: Vec<f32> = (0..4).map(|_| osc.next()).collect();
        assert_eq!(replay, first);
    }

    /// Plumbing widths come from the layout, and each node moves the samples
    /// it claims to.
    #[test]
    fn plumbing_moves_the_samples_it_claims() {
        let sr = SampleRate::SR_48K;
        let width = |s: Shape| (s.audio_in().count(), s.audio_out().count());
        let dc = Const::frame(&[0.5, -0.25]);
        assert_eq!(width(dc.shape()), (0, 2));
        let out = solo(dc, sr, 8).render(8);
        assert_eq!((out[0][7], out[1][7]), (0.5, -0.25));

        let ramp: Vec<f32> = (0..8).map(|i| i as f32).collect();
        let neg: Vec<f32> = ramp.iter().map(|x| -x).collect();

        let through = Through::new(ChannelLayout::STEREO);
        assert_eq!(width(through.shape()), (2, 2));
        let out = solo(through, sr, 8).render_input(Planes::new(&[&ramp, &neg]).unwrap());
        assert_eq!(out, vec![ramp.clone(), neg]);

        let split = Split::new(ChannelLayout::QUAD);
        assert_eq!(width(split.shape()), (1, 4));
        let out = solo(split, sr, 8).render_input(Planes::new(&[&ramp]).unwrap());
        for (c, ch) in out.iter().enumerate() {
            assert_eq!(ch[5], 5.0, "split channel {c}");
        }

        assert_eq!(width(Sink::new(ChannelLayout::from(6u16)).shape()), (6, 0));
    }

    /// The start phase is wrapped into `[0, 1)`, both when set and after
    /// `reset`: `1.25` and `-0.75` start where `0.25` does.
    ///
    /// A saw shows it, because its closed form is only a ramp on `0..1`: from
    /// an unwrapped `1.25` it would emit `2·1.25 − 1 = 1.5`.
    ///
    /// A tiny negative start (`-1e-9`) is the last instant of a cycle, so the
    /// saw starts at the top of its ramp, +1.0, rather than at −1.0.
    ///
    /// The edge row does not tell a start of `1.0 - ε` from `1.0`, which the saw also emits
    /// as +1.0; that `Phase::wrapped` stays under 1.0 is pinned in `tutti-units`.
    #[test]
    fn with_phase_wraps_into_one_cycle_and_reset_restores_it() {
        let quarter = 2.0 * 0.25 - 1.0; // the saw's value at 0.25 turns
        for start in [0.25f64, 1.25, -0.75, 3.25] {
            let mut osc = Osc::saw(Hz::new(1_000.0)).with_phase(Phase::new(start));
            osc.prepare(&Prepare::new(
                SampleRate::SR_8K,
                MaxBlock::of(Samples::new(64)),
            ));
            let first = osc.next();
            assert!((first - quarter).abs() < 1e-6, "start {start}: {first}");
            let _ = osc.next();
            Node::reset(&mut osc);
            let again = osc.next();
            assert!((again - quarter).abs() < 1e-6, "reset {start}: {again}");
        }
        // A tiny negative is just under a whole cycle, not at 1.0.
        let mut edge = Osc::saw(Hz::new(1_000.0)).with_phase(Phase::new(-1e-9));
        assert!((edge.next() - 1.0).abs() < 1e-6);
    }
}
