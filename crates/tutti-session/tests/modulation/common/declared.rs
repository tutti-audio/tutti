//! What the modulation tests declare in a patch: the nodes (a source that shows
//! the value its param lane delivers, a burst for a follower to follow, a held
//! note for an envelope), the parts and figures they share.

#![allow(dead_code)]

use tutti_buffers::ChannelLayout;
use tutti_graph::{Cx, Event, Io, Node, OutEvents, Prepare, Shape, Status, declare_params};
use tutti_modulation::{Law, Lfo};
use tutti_session::{
    Declarations, Graph, MainOutput, Mention, ModulatorDecl, NodeDecl, RangeDecl, Session,
    WireStart,
};
use tutti_ump::{Message, MidiChannel, NoteNumber, U7, Voice1};
use tutti_units::LineRange;
use tutti_units::{BeatsPerCycle, Bipolar, Frame, Hz};

pub(crate) const RATE: f64 = 48_000.0;
/// A lane's control step (`tutti_modulation::CONTROL_GRID`).
pub(crate) const STEP: usize = 32;
/// A port's connect crossfade: `DECLICK` at 48 kHz.
pub(crate) const DECLICK: usize = 240;
pub(crate) const BLOCK: usize = 128;

pub(crate) type Parts = Declarations<&'static str, Graph>;

/// Updates until nothing is left to resolve: nodes committed, then lanes.
pub(crate) fn settle(s: &mut Session) {
    for _ in 0..4 {
        let _ = s.update();
    }
    assert_eq!(s.modulation_problems(), vec![], "the declarations apply");
}

/// A level node at 0.5 on `0..=1`, an LFO of four cycles a second routed into
/// its cutoff at `depth`, and the node on the main output.
pub(crate) fn lfo_patch(depth: f64) -> Parts {
    lfo_patch_in(depth, 1.0, Law::Linear)
}

/// `lfo_patch` with the range `0..=top` and the route's `curve`.
pub(crate) fn lfo_patch_in(depth: f64, top: f64, curve: Law) -> Parts {
    let level = NodeDecl::new("level", LevelConfig::new());
    let lfo = ModulatorDecl::lfo("lfo", Lfo::sine().rate(BeatsPerCycle::of(0.5)));
    let range = RangeDecl::new(
        level.ends().cutoff(),
        LineRange::new(Hz::new(0.0), Hz::new(top)).unwrap(),
    );
    let route = lfo
        .modulate(level.ends().cutoff(), Bipolar::of(depth))
        .curve(curve);
    let wire = Mention::new("level").connect(MainOutput).unfaded();
    let mut d = Parts::default();
    d.extend([level]);
    d.extend([lfo]);
    d.extend([range]);
    d.extend([route]);
    d.extend([wire]);
    d
}

/// `0.5 + depth * sin(2 pi * 4 Hz * t)` at frame `f`: a bipolar linear sine
/// route on a `0..=1` param with knob 0.5 (span 1).
pub(crate) fn lfo_value(depth: f64, f: usize) -> f64 {
    0.5 + depth * (std::f64::consts::TAU * 4.0 * f as f64 / RATE).sin()
}

/// The bound for a linear sine at 4 Hz on the 32-frame grid (a chord of the
/// sine, `h^2 / 8` of its swing) times the swing, plus `f32` rounding.
pub(crate) fn lfo_tolerance(depth: f64) -> f64 {
    let h = std::f64::consts::TAU * 4.0 * STEP as f64 / RATE;
    h * h / 8.0 * depth + 1e-4
}

/// Renders `blocks` blocks after the `done` frames already rendered, and
/// checks them against `lfo_value(depth, ..)` from frame `from`.
pub(crate) fn render_lfo(s: &mut Session, done: usize, blocks: usize, depth: f64, from: usize) {
    let out = super::render(s, blocks, BLOCK);
    for (i, &v) in out.iter().enumerate() {
        let f = done + i;
        if f < from {
            continue;
        }
        let want = lfo_value(depth, f);
        assert!(
            (f64::from(v) - want).abs() < lfo_tolerance(depth),
            "frame {f}: {v} vs {want}"
        );
    }
}

/// The value the last frame of `blocks` blocks holds.
pub(crate) fn last(s: &mut Session, blocks: usize) -> f32 {
    *super::render(s, blocks, BLOCK).last().expect("rendered")
}

/// Every frame of `blocks` blocks past the lane's first blocks and the
/// connect's declick holds `want`, to `f32` rounding.
pub(crate) fn assert_holds(s: &mut Session, blocks: usize, want: f64, what: &str) {
    let out = super::render(s, blocks, BLOCK);
    for (f, &v) in out.iter().enumerate().skip(4 * BLOCK) {
        assert!(
            (f64::from(v) - want).abs() < 1e-6 * want.abs().max(1.0),
            "{what}: frame {f} reads {v}, not {want}"
        );
    }
}

/// A mono source whose output is its `Cutoff` param port's value: the lane's
/// frames under modulation, the knob without it.
#[derive(Clone)]
pub struct Level {
    cells: LevelCells,
}

declare_params!([] Level, LevelConfig, LevelCells {
    params { Cutoff => cutoff: Hz = Hz::new(0.5) }
    options { tag: u64 = 0 }
});

impl From<LevelConfig> for Level {
    fn from(config: LevelConfig) -> Self {
        Self {
            cells: LevelCells::from_config(&config),
        }
    }
}

impl Node for Level {
    fn shape(&self) -> Shape {
        Shape::source_unassigned(ChannelLayout::MONO).param_ports(self.declared_ports())
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
        match io.param(0).narrowed() {
            Some(v) => io.output(0).copy_from_slice(v),
            None => {
                let knob = self.declared_base(0).unwrap_or(0.0);
                io.output(0).fill(knob as f32);
            }
        }
        Status::Modified
    }
    fn reset(&mut self) {}
    fn param_base(&self, port: usize) -> Option<f64> {
        self.declared_base(port)
    }
}

/// A stereo source of `level / 10` on executor frames `[from, to)`, else 0.
#[derive(Clone)]
pub struct Burst {
    from: u64,
    to: u64,
    level: u64,
    cells: BurstCells,
}

declare_params!([] Burst, BurstConfig, BurstCells {
    options { from: u64 = 4_800, to: u64 = 7_200, level: u64 = 8 }
});

impl From<BurstConfig> for Burst {
    fn from(config: BurstConfig) -> Self {
        Self {
            from: config.from,
            to: config.to,
            level: config.level,
            cells: BurstCells::from_config(&config),
        }
    }
}

impl Node for Burst {
    fn shape(&self) -> Shape {
        Shape::source_unassigned(ChannelLayout::STEREO)
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, cx: &Cx<'_>, mut io: Io<'_>) -> Status {
        let base = cx.env.frame.get();
        let level = self.level as f32 / 10.0;
        for c in 0..2 {
            for (i, x) in io.output(c).iter_mut().enumerate() {
                let f = base + i as u64;
                *x = if (self.from..self.to).contains(&f) {
                    level
                } else {
                    0.0
                };
            }
        }
        Status::Modified
    }
    fn reset(&mut self) {}
}

/// A second node type with a cutoff at the address `Level`'s has.
#[derive(Clone)]
pub struct Hum {
    cells: HumCells,
}

declare_params!([] Hum, HumConfig, HumCells {
    params { Cutoff => cutoff: Hz = Hz::new(1_000.0) }
});

impl From<HumConfig> for Hum {
    fn from(config: HumConfig) -> Self {
        Self {
            cells: HumCells::from_config(&config),
        }
    }
}

impl Node for Hum {
    fn shape(&self) -> Shape {
        Shape::source_unassigned(ChannelLayout::MONO).param_ports(self.declared_ports())
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
        io.output(0).fill(0.0);
        Status::Modified
    }
    fn reset(&mut self) {}
    fn param_base(&self, port: usize) -> Option<f64> {
        self.declared_base(port)
    }
}

/// A node that halves its input: its output differs from its aligned input, so
/// a mix between them is audible.
#[derive(Clone)]
pub struct Halve {
    layout: ChannelLayout,
    cells: HalveCells,
}

declare_params!([] Halve, HalveConfig, HalveCells {
    required { layout: ChannelLayout }
    options { tag: u64 = 0 }
});

impl From<HalveConfig> for Halve {
    fn from(config: HalveConfig) -> Self {
        Self {
            layout: config.layout,
            cells: HalveCells::from_config(&config),
        }
    }
}

impl Node for Halve {
    fn shape(&self) -> Shape {
        Shape::through_unassigned(self.layout)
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

/// A mono source of nothing that declares `LATE` frames of latency: a
/// look-ahead's bookkeeping.
#[derive(Clone)]
pub struct Late {
    cells: LateCells,
}

pub const LATE: usize = 100;

declare_params!([] Late, LateConfig, LateCells {});

impl From<LateConfig> for Late {
    fn from(config: LateConfig) -> Self {
        Self {
            cells: LateCells::from_config(&config),
        }
    }
}

impl Node for Late {
    fn shape(&self) -> Shape {
        Shape::source_unassigned(ChannelLayout::MONO)
            .latency(tutti_units::Latency::new(tutti_units::Samples::new(LATE)))
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
        io.output(0).fill(0.0);
        Status::Modified
    }
    fn reset(&mut self) {}
}

/// A note-on (note 60, velocity 100) at executor frame `on`, never released,
/// on its one event output.
#[derive(Clone)]
pub struct Held {
    on: u64,
    cells: HeldCells,
}

declare_params!([] Held, HeldConfig, HeldCells {
    options { on: u64 = 10 }
});

impl From<HeldConfig> for Held {
    fn from(config: HeldConfig) -> Self {
        Self {
            on: config.on,
            cells: HeldCells::from_config(&config),
        }
    }
}

impl Held {
    const SHAPE: Shape = Shape::EMPTY.events(0, 1);
    const OUT: OutEvents = Self::SHAPE
        .event_output(0)
        .expect("one event output is declared");
}

impl Node for Held {
    fn shape(&self) -> Shape {
        Self::SHAPE
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, cx: &Cx<'_>, mut io: Io<'_>) -> Status {
        if let Some(o) = cx.env.offset_of(Frame::new(self.on)) {
            io.event_out(Self::OUT)
                .push(Event::midi(
                    o,
                    Message::midi1(
                        MidiChannel::FIRST,
                        Voice1::note_on(NoteNumber::of(60), U7::of(100)),
                    ),
                ))
                .expect("room");
        }
        Status::Modified
    }
    fn reset(&mut self) {}
}

/// `out = (in, in)`: a mono node with a stereo output that names no placement,
/// so its dry path would be a guess (by index, the input on the left alone).
#[derive(Clone)]
pub struct Spread {
    cells: SpreadCells,
}

declare_params!([] Spread, SpreadConfig, SpreadCells {});

impl From<SpreadConfig> for Spread {
    fn from(config: SpreadConfig) -> Self {
        Self {
            cells: SpreadCells::from_config(&config),
        }
    }
}

impl Node for Spread {
    fn shape(&self) -> Shape {
        Shape::buses(
            tutti_graph::Buses::unassigned(ChannelLayout::MONO),
            tutti_graph::Buses::unassigned(ChannelLayout::STEREO),
        )
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
        let (ins, mut outs) = io.split();
        for c in 0..2 {
            outs.get(c).copy_from_slice(ins.get(0));
        }
        Status::Modified
    }
    fn reset(&mut self) {}
}

/// The cutoff end `lfo_patch` routes into.
pub(crate) fn cutoff() -> tutti_session::ParamEnd<&'static str, Hz> {
    Mention::new("level").ends::<LevelConfig>().cutoff()
}

/// A level node with its cutoff at `knob` over `0..=hi`, on the main output,
/// and a macro routed into the cutoff for each `(key, value, depth)`.
pub(crate) fn macro_patch(knob: f64, hi: f64, macros: &[(&'static str, f64, f64)]) -> Parts {
    let level = NodeDecl::new("level", LevelConfig::new().cutoff(Hz::new(knob)));
    let mut d = Parts::default();
    d.extend([RangeDecl::new(
        level.ends().cutoff(),
        LineRange::new(Hz::new(0.0), Hz::new(hi)).unwrap(),
    )]);
    for &(key, value, depth) in macros {
        let source = ModulatorDecl::macro_(key, tutti_modulation::Macro(value));
        d.extend([source.modulate(level.ends().cutoff(), Bipolar::of(depth))]);
        d.extend([source]);
    }
    d.extend([Mention::new("level").connect(MainOutput).unfaded()]);
    d.extend([level]);
    d
}

/// A constant source in any sample format, at `value`.
#[derive(Clone)]
pub struct Dc {
    value: f64,
    cells: DcCells,
}

declare_params!([] Dc, DcConfig, DcCells {
    options { value: f64 = 0.0 }
});

impl From<DcConfig> for Dc {
    fn from(config: DcConfig) -> Self {
        Self {
            value: config.value,
            cells: DcCells::from_config(&config),
        }
    }
}

impl<F: tutti_buffers::Float> Node<F> for Dc {
    fn shape(&self) -> Shape {
        Shape::source_unassigned(ChannelLayout::MONO)
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_, F>) -> Status {
        io.output(0).fill(F::from_f64(self.value));
        Status::Modified
    }
    fn reset(&mut self) {}
}

/// Multiplies a mono signal by its `Volume` param, in any sample format.
#[derive(Clone)]
pub struct Amp {
    cells: AmpCells,
}

declare_params!([] Amp, AmpConfig, AmpCells {
    params { Volume => volume: tutti_units::Amplitude = tutti_units::Amplitude::new(1.0) }
});

impl From<AmpConfig> for Amp {
    fn from(config: AmpConfig) -> Self {
        Self {
            cells: AmpCells::from_config(&config),
        }
    }
}

impl<F: tutti_buffers::Float> Node<F> for Amp {
    fn shape(&self) -> Shape {
        Shape::through_unassigned(ChannelLayout::MONO).param_ports(self.declared_ports())
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_, F>) -> Status {
        let size = io.frames();
        let driven = self
            .declared_param::<{ tutti_units::UnitParam::Volume as u16 }, _>(&io)
            .narrowed();
        // The param cell is an `f32` word, widened once per block.
        let cell = F::from_f64(self.declared_base(0).unwrap_or(1.0));
        let (ins, mut outs) = io.split();
        for (n, (o, i)) in outs
            .get(0)
            .iter_mut()
            .zip(ins.get(0))
            .enumerate()
            .take(size)
        {
            let gain = driven.map_or(cell, |lane| lane[n]);
            *o = *i * gain;
        }
        Status::Modified
    }
    fn reset(&mut self) {}
    fn param_base(&self, port: usize) -> Option<f64> {
        self.declared_base(port)
    }
}
