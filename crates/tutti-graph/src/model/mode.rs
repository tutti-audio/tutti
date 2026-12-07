//! Bypass, mute and mix as graph state: [`NodeMode`], a node's [`Mix`] (its
//! blend with the aligned input), the cell they are stored in, and the state
//! the executor keeps to apply them.
//!
//! # What a mode is
//!
//! A node is [`Active`](NodeMode::Active) (it runs), [`Muted`](NodeMode::Muted)
//! (it runs and its audio outputs are silence) or
//! [`Bypassed`](NodeMode::Bypassed) (its audio outputs are its inputs, delayed
//! by its declared latency, and its `process` is not called). The mode is **the
//! executor's** for every node but one that declares
//! [`Shape::own_bypass`](tutti_graph_node::Shape::own_bypass) (a plugin with a
//! native bypass parameter): the executor neither blends nor parks such a node
//! in `Bypassed`, but calls it as in `Active`, with no crossfade and no reset.
//! What the node does in `Bypassed` is the node's: it reads the mode from
//! [`Editor::mode`](crate::Editor::mode) on the control side, not on the
//! audio thread. `Muted` and the [`Mix`] stay the executor's for every node.
//! [`Editor::set_mode`](crate::Editor::set_mode) stores into a cell the unit
//! holds and marks nothing for commit, as a param range is; the executor
//! loads the cell once per block, before the first op, so every op of the
//! block on any thread sees one mode.
//!
//! # The blend
//!
//! What a node op writes is `y * w_y + x * w_x` per sample, `y` being the
//! node's own output and `x` the aligned input (the input delayed by the
//! declared latency `L`: the **bypass line**, or the input itself when `L` is
//! zero). A mode is a pair of steady weights: Active `(1, 0)`, Bypassed
//! `(0, 1)`, Muted `(0, 0)`. A change of mode moves the weights there over
//! [`DECLICK`](tutti_graph_node::DECLICK) (in frames at the graph's rate) along
//! [`FadeLaw::EqualAmplitude`](tutti_graph_node::FadeLaw), from the weights
//! the unit has now (a flip mid-fade never jumps):
//!
//! ```text
//! w(k) = w_from + (w_to - w_from) * g(k),   g = EqualAmplitude.gains(k, n).1
//! ```
//!
//! which for a toggle from a steady mode is exactly `(g_out, g_in)` of
//! [`FadeLaw::gains`](tutti_graph_node::FadeLaw::gains), the one function
//! the executor takes the toggle's weights from. A term whose weight is zero at both
//! ends of the fade is left out of the sum (`0 * NaN` is `NaN`), and a steady
//! mode copies (Bypassed), leaves (Active) or zero-fills (Muted), never
//! multiplies, so a steady bypass is the input bit for bit.
//!
//! # The mix
//!
//! A node's [`Mix`] `m` is a blend of the node's output `y` with the aligned
//! input `x̂`: `out = y * m + x̂ * (1 - m)` per channel through the bypass's
//! mapping. It is the weight pair of an [`Active`](NodeMode::Active) node:
//! `(m, 1 - m)`, so [`Mix::WET`] (all of the node's output) *is* `(1, 0)` and
//! [`Mix::DRY`] (all of the aligned input) *is* `(0, 1)`, Bypassed's.
//!
//! - **The mode wins.** Bypassed and Muted ignore the mix (their weights are
//!   `(0, 1)` and `(0, 0)` whatever it is), and a toggle to Active fades to
//!   the mix's weights, not to `(1, 0)`.
//! - **WET pays nothing.** A steady `Mix::WET` is the plain op: the aligned
//!   input is not kept beside the output, and nothing is blended (a node
//!   with latency feeds its bypass line, as it does at any mix). The output
//!   is the node's, bit for bit.
//! - **DRY runs the node.** A steady `Mix::DRY` writes `x̂` (a copy, bit for
//!   bit what Bypassed writes in steady state), but the node keeps being
//!   called: its state stays warm, and a move off DRY needs no reset and no
//!   warm-up. Only Bypassed parks a node.
//! - **A move ramps over one block**, as an edge's gain does: the cell is read
//!   once per block, before the first op, and
//!   `m[i] = m_prev + (m_new - m_prev) * ((i + 1) / frames)` where `m_prev`
//!   is what the previous block was given (the first block starts at its
//!   value). A fade between modes runs against these per-frame weights, so a
//!   mix that moves during one does not jump.
//!
//! # A driven mix
//!
//! A control lane can drive a node's mix: `connect_mix` at `MixIn(node)` (the
//! mix is no declared param, and has its own entry in the spec).
//! The compiler lists it as the **last** entry of the node op's `params`, at
//! the sentinel port [`ParamPortOp::MIX_PORT`](crate::ParamPortOp::MIX_PORT),
//! aligns its source to the node's arrival as any param's, and counts it in the
//! cycle check, the claims and the verifier like any read of the op. The mode
//! state keeps the lane's state, a one-port [`ParamState`] built when a plan
//! first drives the unit's mix (built on the control side with the commit and
//! taken at apply, `MixTrack::drive_with`) and kept for the unit's life.
//!
//! A driven unit never takes the plain op. Each block, before anything reads
//! the mix, the lane runs the param port's step on its source's events
//! (`ModeState::drive_step`), with the mix cell's snapshot as the base: when it
//! delivers frames they **replace** the block's ramp (`m[i]` is the lane's
//! value at frame `i`, clamped to the port's range, itself narrowed to
//! `0..=1`) and the next block ramps from the last of them; otherwise the base
//! ramp above applies (a source that goes declicks to the base over
//! [`DECLICK`](tutti_graph_node::DECLICK), as a driven edge gain does). The
//! mode still wins, and the lane runs while the node is parked. The cell is the
//! lane's knob ([`Editor::mix_cell`](crate::Editor::mix_cell)), so
//! [`Editor::set_mix`](crate::Editor::set_mix) and a route are one writer.
//!
//! # Un-bypass
//!
//! A bypassed unit is not processed (only its [`Node::poll_parked`](tutti_graph_node::Node::poll_parked) runs, once
//! per block), so its state is stale. The toggle that
//! leaves Bypassed calls [`Node::reset`](tutti_graph_node::Node::reset) before the first
//! call, keeps the aligned input audible for `L` frames (the node's output is
//! its warm-up, discarded), and then fades from the input to the output.
//! (Toggling to Muted resets too and skips the warm-up: nothing of the node
//! is heard.) A node that kept running (a toggle back while still fading
//! out, or from Muted) is not reset.
use std::sync::Arc;
use std::sync::atomic::Ordering;

use atomic_float::AtomicF64;
use tutti_rt::{AtomicCell, AtomicWord, CappedVec, Collector, ParamCell};
use tutti_units::{Mix, Samples, UnitAddr};

use crate::exec::arena::Arena;
use crate::exec::declick::{Progress, declick_gains};
use crate::exec::held::Held;
use crate::exec::param_state::ParamState;
use crate::exec::rings::AudioRing;
use crate::model::param_cells::ParamRanges;
use crate::model::pass::Pass;
use crate::model::spec::EventOutputPort;
use tutti_buffers::Float;
use tutti_graph_node::{
    NodeKey, ParamEvent, ParamPorts, ParamRangeCell, RangeView, Shape, ramp_in,
};

/// What the graph does with a node: a state the graph holds for any node, a
/// plugin included. See the module docs of `src/model/mode.rs` for what each mode
/// makes of the node's outputs.
///
/// - **`Active`**: the node runs.
/// - **`Muted`**: the node keeps running (it consumes its events, keeps its
///   state and advances its tail) and its audio outputs are silence, flagged
///   silent, so everything downstream takes its silence skip. Its event
///   outputs are untouched.
/// - **`Bypassed`**: its audio outputs are its inputs delayed by its
///   declared latency (output `c` is input `c`; an output past the input
///   width, and every output of a node with no audio input, is silence), its
///   event outputs are empty, and its `process` is not called.
///
/// Set with [`Editor::set_mode`](crate::Editor::set_mode); a node never given
/// one is `Active`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, AtomicWord)]
pub enum NodeMode {
    /// The node runs.
    #[default]
    Active,
    /// The node's audio inputs pass to its outputs, delayed by its declared
    /// latency, and its `process` is not called.
    Bypassed,
    /// The node runs and its audio outputs are silence.
    Muted,
}

impl NodeMode {
    /// The weights a steady mode holds, at mix `m` (only Active reads it).
    fn weights<F: Float>(self, m: F) -> Weights<F> {
        match self {
            Self::Active => Weights {
                node: m,
                input: F::ONE - m,
            },
            Self::Bypassed => Weights::BYPASSED,
            Self::Muted => Weights::MUTED,
        }
    }
}

/// Why [`Editor::set_mode`](crate::Editor::set_mode) refused.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ModeError {
    /// The spec has no node at the key.
    #[error("no node {} to set the mode of", .node.0)]
    NoSuchNode {
        /// The key.
        node: NodeKey,
    },
    /// The node has no pass ([`PassError`](crate::PassError)): a bypass
    /// would have to guess where its input goes.
    #[error("node {} cannot be bypassed: {error}", .node.0)]
    Unplaced {
        /// The key.
        node: NodeKey,
        /// What it would need to declare.
        error: crate::PassError,
    },
}

/// What the graph reserves for a node's [`Mix`]: the address a lane drives it
/// at, its default range, and what a mix may be. The value itself is the
/// editor's ([`Editor::set_mix`](crate::Editor::set_mix)).
#[derive(Debug)]
pub enum NodeMix {}

impl NodeMix {
    /// The address a driving lane's ramps and segments carry, and the address
    /// of the mix's port in a node op: a node's mix is keyed by its node
    /// ([`MixIn`](crate::MixIn)), never by a kind and an index it declares
    /// (index 255 of [`UnitParam::Wet`](tutti_units::UnitParam::Wet) is reserved:
    /// [`ParamPortsError::Reserved`](tutti_graph_node::ParamPortsError::Reserved), and
    /// [`ParamIn::new`](crate::ParamIn::new) refuses it), so the events that
    /// drive it name this one fixed address. A control lane for a mix is built
    /// with `UnitLaneConfig::new(NodeMix::ADDR, ..)`.
    pub const ADDR: UnitAddr = ParamPorts::MIX_ADDR;

    /// The range a mix's port gets without an entry: the whole blend.
    pub const DEFAULT_RANGE: RangeView = RangeView::Line { lo: 0.0, hi: 1.0 };

    /// `range` as the lane clamps to it: inside `0..=1` whatever was asked (a
    /// mix off the ends is not a blend), so a range a host sets wider than
    /// the blend is narrowed here, once, and the lane's step needs no second
    /// clamp.
    #[must_use]
    pub(crate) fn lane_range(range: RangeView) -> RangeView {
        match range {
            RangeView::Line { lo, hi } => RangeView::Line {
                lo: lo.clamp(0.0, 1.0),
                hi: hi.clamp(0.0, 1.0),
            },
            circular => circular,
        }
    }

    /// Whether `mix` can be one: finite and in `0..=1` (what
    /// [`Mix::new_clamped`] makes).
    #[must_use]
    pub(crate) fn is_sound(mix: Mix) -> bool {
        (0.0..=1.0).contains(&mix.get())
    }
}

/// Why [`Editor::set_mix`](crate::Editor::set_mix) refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum MixError {
    /// The spec has no node at the key.
    #[error("no node {} to set the mix of", .node.0)]
    NoSuchNode {
        /// The key.
        node: NodeKey,
    },
    /// The mix is not in `0..=1` (or is NaN): a blend position off the ends of
    /// the blend, which is [`Mix::new_clamped`]'s to make, not the graph's.
    #[error("a mix must be in 0..=1")]
    OutOfRange,
    /// A mix short of [`Mix::WET`] on a node with no pass
    /// ([`PassError`](crate::PassError)): its dry side would be a guess.
    #[error("node {} cannot be mixed with its input: {error}", .node.0)]
    Unplaced {
        /// The key.
        node: NodeKey,
        /// What it would need to declare.
        error: crate::PassError,
    },
}

/// A unit's mode and mix, shared between the editor (the one writer) and the
/// unit (the executor reads each once per block). An `AtomicCell` and the
/// mix's raw `f64` (`Mix` is not `Pod`; the cell converts at its edge): a
/// mode and a mix are controls, not rewires. **The mix cell is the mix's one
/// writer's**: [`Editor::set_mix`](crate::Editor::set_mix) stores into it.
#[derive(Clone, Debug)]
pub(crate) struct ModeCell {
    mode: Arc<AtomicCell<NodeMode>>,
    mix: Arc<AtomicF64>,
    /// The range a driven mix is clamped to: the param port's own cell over
    /// the one address [`NodeMix::ADDR`], so the lane's step clamps to it as a
    /// port does and a control lane reads it through the same
    /// [`ParamRangeCell`].
    range: Arc<ParamRanges>,
}

impl ModeCell {
    /// A cell holding `mode` and `mix`, its range cell adopted by
    /// `collector`. Control side: allocates.
    pub(crate) fn new(mode: NodeMode, mix: Mix, collector: &mut Collector) -> Self {
        let range = ParamRanges::new(ParamPorts::MIX, collector);
        range.store(NodeMix::ADDR, NodeMix::DEFAULT_RANGE);
        Self {
            mode: Arc::new(AtomicCell::new(mode)),
            mix: Arc::new(AtomicF64::new(mix.get())),
            range,
        }
    }

    /// Publish the range a driven mix is clamped to (narrowed to `0..=1`).
    /// Control side.
    pub(crate) fn store_range(&self, range: RangeView) {
        self.range.store(NodeMix::ADDR, NodeMix::lane_range(range));
    }

    /// The mix as a width-erased cell: the very cell the executor reads and
    /// [`store_mix`](Self::store_mix) writes, handed to a control lane as its
    /// knob, so [`Editor::set_mix`](crate::Editor::set_mix) and a route are
    /// one writer. Clones the `Arc`: control side.
    pub(crate) fn knob(&self) -> ParamCell {
        Arc::clone(&self.mix).into()
    }

    /// A read-only handle on the range cell, for a control lane.
    pub(crate) fn range_cell(&self) -> ParamRangeCell {
        self.range
            .cell(NodeMix::ADDR)
            .expect("the cell holds the mix's own address")
    }

    /// The range cells, for a driven lane's state.
    pub(crate) fn ranges(&self) -> &ParamRanges {
        &self.range
    }

    /// Store `mode`. Wait-free.
    pub(crate) fn store(&self, mode: NodeMode) {
        self.mode.store(mode);
    }

    /// Store `mix`. Wait-free.
    pub(crate) fn store_mix(&self, mix: Mix) {
        self.mix.store(mix.get(), Ordering::Release);
    }

    /// The mode now. Wait-free.
    #[inline]
    pub(crate) fn load(&self) -> NodeMode {
        self.mode.load()
    }

    /// The mix now. Wait-free.
    #[inline]
    pub(crate) fn load_mix(&self) -> Mix {
        Mix::new(self.mix.load(Ordering::Acquire))
    }
}

/// How much of the node's output and of the aligned input a node op writes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Weights<F: Float> {
    /// The node's own output (`y`).
    pub(crate) node: F,
    /// The aligned input (`x`).
    pub(crate) input: F,
}

impl<F: Float> Weights<F> {
    pub(crate) const BYPASSED: Self = Self {
        node: F::ZERO,
        input: F::ONE,
    };
    pub(crate) const MUTED: Self = Self {
        node: F::ZERO,
        input: F::ZERO,
    };

    /// These weights moved `g` of the way to `to`. At `g` one of the two ends
    /// of a toggle from a steady mode this is exactly `1 - g` and `g` (the
    /// `gains` of [`FadeLaw`](tutti_graph_node::FadeLaw)): `1 + (0 - 1) * g` and `0 + (1 - 0) * g`.
    fn toward(self, to: Self, g: F) -> Self {
        Self {
            node: self.node + (to.node - self.node) * g,
            input: self.input + (to.input - self.input) * g,
        }
    }
}

/// A fade in progress: from the weights the unit had when it began, to its
/// mode's, over [`DECLICK`](tutti_graph_node::DECLICK).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Ramp<F: Float> {
    from: Weights<F>,
    progress: Progress,
}

/// What a block makes of one unit, in order: `warm` frames of the aligned
/// input alone, then the frames of `ramp`, then `steady`, all against the
/// block's `mix`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Segments<F: Float> {
    pub(crate) warm: usize,
    pub(crate) ramp: Option<RampRun<F>>,
    pub(crate) steady: NodeMode,
    pub(crate) mix: MixRun<F>,
}

/// The part of a fade a block runs: from the weights the fade began at, toward
/// the weights of `heading` at each frame's mix.
#[derive(Clone, Copy, Debug)]
pub(crate) struct RampRun<F: Float> {
    from: Weights<F>,
    heading: NodeMode,
    /// The fade's progress as the block starts it: its `done` is the fade's
    /// frame the block's first ramp frame is.
    progress: Progress,
    /// The fade's length ([`Prepare::declick`](tutti_graph_node::Prepare)).
    declick: Samples,
    /// The ramp frames this block runs.
    len: usize,
}

/// A block's mix: the previous block's to this one's, across `frames`
/// (`lane::ramp_in`, as an edge's gain ramps), or, when a control lane drives it
/// and delivers this block, the lane's value at each frame (`driven`, the
/// values handed beside it: a `&[f32]` of `frames`, which every method that
/// reads a frame takes as `lane`).
#[derive(Clone, Copy, Debug)]
pub(crate) struct MixRun<F: Float> {
    from: F,
    to: F,
    frames: usize,
    driven: bool,
}

/// What a block's mix is, for the flags of the output.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MixState {
    /// Steady `Mix::WET`.
    Wet,
    /// Steady `Mix::DRY`.
    Dry,
    /// Steady, off the ends.
    Between,
    /// Moving across the block.
    Moving,
}

impl<F: Float> MixRun<F> {
    /// Whether the whole block is steady [`Mix::WET`]: nothing to blend.
    pub(crate) fn is_wet(&self) -> bool {
        !self.driven
            && Into::<f64>::into(self.from).to_bits() == 1.0f64.to_bits()
            && Into::<f64>::into(self.to).to_bits() == 1.0f64.to_bits()
    }

    /// Which of the four things a block's mix is.
    pub(crate) fn state(&self) -> MixState {
        if self.is_wet() {
            MixState::Wet
        } else if !self.is_static() {
            MixState::Moving
        } else if self.to == F::ZERO {
            MixState::Dry
        } else {
            MixState::Between
        }
    }

    /// Whether the mix does not move across the block (a driven block moves
    /// at every frame, whatever its ends are).
    fn is_static(&self) -> bool {
        !self.driven
            && Into::<f64>::into(self.from).to_bits() == Into::<f64>::into(self.to).to_bits()
    }

    /// The mix at frame `i` of the block; `lane` is the driving lane's values
    /// (read only when the block is driven).
    #[inline]
    fn at(&self, i: usize, lane: &[F]) -> F {
        if self.driven {
            lane[i]
        } else if self.is_static() {
            self.to
        } else {
            ramp_in(
                None,
                self.from,
                self.to,
                Samples::new(i),
                Samples::new(self.frames),
            )
        }
    }

    /// The mix of the block's last frame (a ramp's last sample, which
    /// `from + (to - from) * 1.0` need not make exactly `to`).
    fn last(&self, lane: &[F]) -> F {
        self.at(self.frames - 1, lane)
    }
}

impl<F: Float> Segments<F> {
    /// Whether the whole block is one steady mode.
    pub(crate) fn is_steady(&self) -> bool {
        self.warm == 0 && self.ramp.is_none()
    }

    /// Blend one output channel in place: `out` holds the node's output `y`,
    /// `x` the aligned input (`None`: silence, a channel with no input to
    /// pass).
    ///
    /// A term whose weight is zero at both ends of the fade is left out, so a
    /// NaN in a term that is off is never heard; the steady modes copy,
    /// leave or fill, never multiply. A steady Active block at a mix off the
    /// ends is `y * m + x * (1 - m)` (a channel with no `x` is `y * m`); at
    /// `Mix::WET` it leaves `out` alone and at `Mix::DRY` it copies `x`.
    /// `lane` is the driving lane's value at each frame of a driven block
    /// (empty otherwise).
    pub(crate) fn blend(&self, out: &mut [F], x: Option<&[F]>, lane: &[F]) {
        let put = |out: &mut [F], range: std::ops::Range<usize>| match x {
            Some(x) => out[range.clone()].copy_from_slice(&x[range]),
            None => out[range].fill(F::ZERO),
        };
        put(out, 0..self.warm);
        let mut at = self.warm;
        if let Some(r) = self.ramp {
            let input = x.is_some();
            for j in 0..r.len {
                let i = at + j;
                let to = r.heading.weights(self.mix.at(i, lane));
                let w = r.from.toward(
                    to,
                    declick_gains::<F>(r.progress.done(r.declick) + Samples::new(j), r.declick).1,
                );
                let node_on = r.from.node != F::ZERO || to.node != F::ZERO;
                let input_on = input && (r.from.input != F::ZERO || to.input != F::ZERO);
                let (node, input) = (w.node, w.input);
                out[i] = match (node_on, input_on) {
                    (true, true) => out[i] * node + x.map_or(F::ZERO, |x| x[i]) * input,
                    (true, false) => out[i] * node,
                    (false, true) => x.map_or(F::ZERO, |x| x[i]) * input,
                    (false, false) => F::ZERO,
                };
            }
            at += r.len;
        }
        match self.steady {
            NodeMode::Active => self.blend_active(out, x, at, lane),
            NodeMode::Muted => out[at..].fill(F::ZERO),
            NodeMode::Bypassed => put(out, at..out.len()),
        }
    }

    /// The steady Active frames from `at` on, against the block's mix.
    fn blend_active(&self, out: &mut [F], x: Option<&[F]>, at: usize, lane: &[F]) {
        let m = self.mix;
        if m.is_wet() {
            return;
        }
        if m.is_static() {
            let w = m.to;
            match x {
                _ if w == F::ONE => {}
                Some(x) if w == F::ZERO => out[at..].copy_from_slice(&x[at..]),
                None if w == F::ZERO => out[at..].fill(F::ZERO),
                Some(x) => {
                    let wx = F::ONE - w;
                    for (o, &x) in out[at..].iter_mut().zip(&x[at..]) {
                        *o = *o * w + x * wx;
                    }
                }
                None => {
                    for o in &mut out[at..] {
                        *o *= w;
                    }
                }
            }
            return;
        }
        for i in at..out.len() {
            let w = m.at(i, lane);
            out[i] = match x {
                Some(x) => out[i] * w + x[i] * (F::ONE - w),
                None => out[i] * w,
            };
        }
    }
}

/// The aligned-input path of a latent node: one ring of its declared latency
/// per channel the node passes (`min(inputs, outputs)`), fed every block with
/// the node's input. Built on the control side, never grown.
pub(crate) struct BypassLine<F: Float> {
    rings: Vec<AudioRing<F>>,
}

impl<F: Float> BypassLine<F> {
    /// The line `shape` needs: none for a node with no latency, or with no
    /// channel to pass. Control side: allocates.
    pub(crate) fn for_shape(shape: &Shape) -> Option<Self> {
        let latency = shape.latency.samples();
        let main = Pass::<F>::of_or_nothing(shape).inputs();
        (!latency.is_zero() && main > 0).then(|| Self {
            rings: (0..main).map(|_| AudioRing::new(latency)).collect(),
        })
    }
}

/// A unit's mode as the executor keeps it. Lives in the unit's record in the
/// store, as its crossfade does, and is cut by a hard edit as one is.
pub(crate) struct ModeState<F: Float> {
    cell: ModeCell,
    /// The node bypasses itself ([`Shape::own_bypass`]): `Bypassed` in the cell
    /// is read as `Active`.
    own_bypass: bool,
    /// The mode this block reads (the cell, once per block).
    seen: NodeMode,
    /// Whether this block's op is the plain one (`snapshot` decides, once).
    plain: bool,
    /// The fade between modes.
    fade: ModeFade<F>,
    /// The mix's blend, and the lane that may drive it.
    pub(crate) mix: MixTrack<F>,
    /// The aligned input.
    pub(crate) aligned: Alignment<F>,
    /// The node has not run since it was parked: un-bypassing resets it.
    stale: bool,
    /// A node with nothing to pass and nothing to silence: no outputs at
    /// all (a meter, a tap). Never parked, never muted.
    inert: bool,
    /// What each event input has been sent and not ended, to close when the
    /// node is bypassed.
    held_in: Vec<Held>,
}

/// The fade between a unit's modes: the mode its weights head for, the
/// weights as the last frame left them, and the ramp that carries them there
/// after a toggle. `warm` frames of the aligned input are heard before a
/// fade in.
struct ModeFade<F: Float> {
    /// The mode the weights are heading for.
    heading: NodeMode,
    /// The weights as the last frame left them.
    weights: Weights<F>,
    ramp: Option<Ramp<F>>,
    /// Frames of the aligned input left to hear before the fade in.
    warm: usize,
}

impl<F: Float> ModeFade<F> {
    /// Steady in `mode` at `mix`, with no ramp.
    fn steady(mode: NodeMode, mix: F) -> Self {
        Self {
            heading: mode,
            weights: mode.weights(mix),
            ramp: None,
            warm: 0,
        }
    }

    /// Whether no ramp runs and no aligned input is left to warm with.
    fn is_settled(&self) -> bool {
        self.ramp.is_none() && self.warm == 0
    }

    /// Head for `want` at a mix of `mix_to`, after `warm` frames of the
    /// aligned input; the ramp runs over `declick` frames.
    fn retarget(&mut self, want: NodeMode, mix_to: F, warm: usize, declick: Samples) {
        self.warm = warm;
        self.ramp = (self.weights != want.weights(mix_to)).then_some(Ramp {
            from: self.weights,
            progress: Progress::started(declick),
        });
        self.heading = want;
    }

    /// Whether a block with `mix` (ending at `mix_to`) needs the aligned
    /// input beside the node's output.
    fn needs_input(&self, mix: MixRun<F>, mix_to: F) -> bool {
        self.warm > 0
            || self.heading == NodeMode::Bypassed
            || (self.heading == NodeMode::Active && !mix.is_wet())
            || self.ramp.is_some_and(|r| {
                r.from.input != F::ZERO || self.heading.weights(mix_to).input != F::ZERO
            })
    }

    /// This block's segments against `mix` (`lane`: the driving lane's
    /// values), and advance the fade past them, over a ramp of `declick`
    /// frames.
    fn step(&mut self, frames: usize, declick: Samples, mix: MixRun<F>, lane: &[F]) -> Segments<F> {
        let warm = self.warm.min(frames);
        self.warm -= warm;
        let mut seg = Segments {
            warm,
            ramp: None,
            steady: self.heading,
            mix,
        };
        if warm == frames {
            return seg;
        }
        if let Some(r) = &mut self.ramp {
            let len = r.progress.remaining(declick).get().min(frames - warm);
            seg.ramp = Some(RampRun {
                from: r.from,
                heading: self.heading,
                progress: r.progress,
                declick,
                len,
            });
            r.progress.advance(Samples::new(len), declick);
            let to = self.heading.weights(mix.at(warm + len - 1, lane));
            self.weights = r.from.toward(
                to,
                declick_gains::<F>(r.progress.last_frame(declick), declick).1,
            );
            if !r.progress.running() {
                self.ramp = None;
            }
        }
        if self.ramp.is_none() {
            self.weights = self.heading.weights(mix.last(lane));
        }
        seg
    }
}

/// A unit's mix across blocks: the ends of this block's ramp, and the lane
/// that may drive it. The mix advances every block, parked or not.
pub(crate) struct MixTrack<F: Float> {
    /// The mix the previous block was given, and this block's snapshot of
    /// the cell: the ends of this block's ramp.
    from: F,
    to: F,
    /// The mix's driven lane: the param port's step over one port, built when
    /// a plan first drives this unit's mix ([`drive_with`](Self::drive_with))
    /// and kept for the unit's life, so no commit frees one on the audio
    /// thread (an idle one costs `max_block` floats and no work).
    drive: Option<ParamState<F>>,
    /// Whether this block's lane delivered frames: they replace the ramp.
    lane_on: bool,
    /// Whether the unit has run a block: a lane built for a unit that has is
    /// a connection to a running port (it declicks), not a first block.
    ran: bool,
}

impl<F: Float> MixTrack<F> {
    /// Steady at `mix`, never driven.
    fn steady(mix: F) -> Self {
        Self {
            from: mix,
            to: mix,
            drive: None,
            lane_on: false,
            ran: false,
        }
    }

    /// A block begins with the cell at `to`: the previous block's end is
    /// this one's start.
    fn begin_block(&mut self, to: F) {
        self.ran = true;
        self.lane_on = false;
        self.from = self.to;
        self.to = to;
    }

    /// The block's mix: the previous block's to this one's, across `frames`.
    fn run(&self, frames: usize) -> MixRun<F> {
        MixRun {
            from: self.from,
            to: self.to,
            frames,
            driven: self.lane_on,
        }
    }

    /// Whether the lane has nothing left to do: none, or idle.
    fn is_idle(&self) -> bool {
        self.drive.as_ref().is_none_or(|d| !d.busy())
    }

    /// A plan drives this unit's mix: take `lane`, built on the control side
    /// from [`ModeCell::ranges`], the first time it does, and keep it for the
    /// unit's life. A lane that is no longer driven keeps its state,
    /// which fades to the base and then idles. A `lane` the unit has no use
    /// for goes to `spare`, to be freed on the control side. Allocates
    /// nothing.
    pub(crate) fn drive_with(
        &mut self,
        mut lane: ParamState<F>,
        spare: &mut CappedVec<ParamState<F>>,
    ) {
        if self.drive.is_some() {
            crate::exec::place(spare, lane);
            return;
        }
        if self.ran {
            // A lane built for a unit that has run is a connection to a
            // running port (it declicks), not a first block.
            lane.resume();
        }
        self.drive = Some(lane);
    }

    /// The mix's lane for a block: the param port's step on the driving
    /// source's events (`None`: nothing drives it), run before anything reads
    /// the block's mix. When it delivers frames they are the block's mix at
    /// each frame ([`lane`](Self::lane)), clamped to the port's range, and
    /// the next block ramps from the last of them; otherwise the base, the
    /// cell's snapshot, ramps as it does undriven. A change of source fades
    /// over `declick` frames.
    #[inline]
    pub(crate) fn drive_step(
        &mut self,
        frames: usize,
        declick: Samples,
        source: Option<(EventOutputPort, &[ParamEvent])>,
    ) {
        let Some(drive) = &mut self.drive else {
            return;
        };
        drive.begin();
        drive.port(
            0,
            NodeMix::ADDR,
            frames,
            declick,
            source,
            Some(self.to.into()),
        );
        if let Some(f) = drive.narrowed(0, frames) {
            self.lane_on = true;
            self.to = f[frames - 1];
        }
    }

    /// The driving lane's value at each frame of this block: empty unless the
    /// lane delivered ([`drive_step`](Self::drive_step)).
    pub(crate) fn lane(&self, frames: usize) -> &[F] {
        self.drive
            .as_ref()
            .filter(|_| self.lane_on)
            .and_then(|d| d.narrowed(0, frames))
            .unwrap_or(&[])
    }
}

/// The aligned-input path of a unit: the node's input, delayed by its
/// declared latency (`line`), kept beside its output (`scratch`) and folded
/// onto the output channels (`folded`) as [`pass`](Pass) says. Built on the
/// control side, never grown.
pub(crate) struct Alignment<F: Float> {
    /// The declared latency.
    latency: Samples,
    /// Which input channel feeds which output channel when the node is not
    /// called ([`Pass`]).
    pass: Pass<F>,
    line: Option<BypassLine<F>>,
    /// The aligned input of a block that needs it away from the node's own
    /// slots: one slot per passed channel.
    scratch: Option<Arena<F>>,
    /// The fold of that aligned input onto the outputs, one slot per output
    /// channel: only for a pass that folds.
    folded: Option<Arena<F>>,
}

impl<F: Float> Alignment<F> {
    /// The path of `shape`. Control side: allocates its line and its scratch.
    fn new(shape: &Shape, max_block: usize) -> Self {
        let pass = Pass::<F>::of_or_nothing(shape);
        let main = pass.inputs();
        let folded = pass.folds().then(|| Arena::new(pass.outputs(), max_block));
        Self {
            latency: shape.latency.samples(),
            pass,
            line: BypassLine::for_shape(shape),
            scratch: (main > 0).then(|| Arena::new(main, max_block)),
            folded,
        }
    }

    /// Whether the node has a line to feed.
    fn has_line(&self) -> bool {
        self.line.is_some()
    }

    /// Replace the line, after a change of declared latency: the line of a
    /// commit that rebuilt it. Returns the old one, to free on the control
    /// side.
    pub(crate) fn relined(
        &mut self,
        latency: Samples,
        line: Option<BypassLine<F>>,
    ) -> Option<BypassLine<F>> {
        self.latency = latency;
        std::mem::replace(&mut self.line, line)
    }

    /// Input channels the aligned path carries.
    pub(crate) fn inputs(&self) -> usize {
        self.pass.inputs()
    }

    /// Output channels the aligned input reaches; the rest have none.
    pub(crate) fn outputs(&self) -> usize {
        self.pass.outputs()
    }

    /// Whether output channel `c`'s aligned input is silent when the inputs
    /// in `silent` (bit `i`) are.
    pub(crate) fn passes_silence(&self, c: usize, silent: u64) -> bool {
        self.pass.silent(c, silent)
    }

    /// Fold the aligned inputs onto the outputs the blend reads
    /// ([`passed`](Self::passed)); a pass that does not fold has nothing to do.
    pub(crate) fn fold(&mut self, frames: usize) {
        let Self {
            pass,
            scratch,
            folded,
            ..
        } = self;
        if let (Some(src), Some(dst)) = (scratch.as_ref(), folded.as_mut()) {
            for c in 0..pass.outputs() {
                pass.fold_into(|i| src.channel(i, frames), c, dst.channel_mut(c, frames));
            }
        }
    }

    /// Fold the aligned inputs into output channel `c`'s own slot `out`
    /// (a parked node's output). Only for a pass that [`folds`](Self::folds).
    pub(crate) fn fold_into(&self, c: usize, out: &mut [F], frames: usize) {
        let src = self
            .scratch
            .as_ref()
            .expect("a node with a channel to pass has a scratch");
        self.pass.fold_into(|i| src.channel(i, frames), c, out);
    }

    /// Whether the pass folds channels (it is not output `c` = input `c`).
    pub(crate) fn folds(&self) -> bool {
        self.pass.folds()
    }

    /// Feed channel `c`'s input through the aligned-input path: its ring
    /// takes the block (when the node has a line), and with `keep` the
    /// aligned input lands in scratch slot `c` for the blend. Returns whether
    /// the aligned input is known silent.
    pub(crate) fn align(
        &mut self,
        c: usize,
        src: &[F],
        silent: bool,
        keep: bool,
        frames: usize,
    ) -> bool {
        let Self { line, scratch, .. } = self;
        let ring = line.as_mut().and_then(|l| l.rings.get_mut(c));
        match (ring, keep) {
            (Some(ring), true) => ring.run(src, Self::slot(scratch, c, frames), silent),
            (Some(ring), false) => {
                ring.push(src, silent);
                silent
            }
            (None, true) => {
                Self::slot(scratch, c, frames).copy_from_slice(src);
                silent
            }
            (None, false) => silent,
        }
    }

    fn slot(scratch: &mut Option<Arena<F>>, c: usize, frames: usize) -> &mut [F] {
        scratch
            .as_mut()
            .expect("a node with a channel to pass has a scratch")
            .channel_mut(c, frames)
    }

    /// Output channel `c`'s aligned input, as [`align`](Self::align) (and
    /// [`fold`](Self::fold), when the pass folds) left it.
    pub(crate) fn passed(&self, c: usize, frames: usize) -> &[F] {
        self.folded
            .as_ref()
            .or(self.scratch.as_ref())
            .expect("a node with a channel to pass has a scratch")
            .channel(c, frames)
    }

    /// Channel `c`'s ring of the bypass line, for a parked node's output.
    pub(crate) fn ring(&mut self, c: usize) -> Option<&mut AudioRing<F>> {
        self.line.as_mut().and_then(|l| l.rings.get_mut(c))
    }
}

impl<F: Float> ModeState<F> {
    /// The state of a unit about to be placed: steady in `cell`'s mode, with
    /// no fade (a fork, a new unit). Control side: allocates its line, its
    /// scratch and its tables.
    pub(crate) fn new(cell: ModeCell, shape: &Shape, max_block: usize) -> Self {
        let own_bypass = shape.own_bypass;
        let mode = Self::read(own_bypass, cell.load());
        let mix = F::from_unit(cell.load_mix());
        Self {
            cell,
            own_bypass,
            seen: mode,
            plain: false,
            fade: ModeFade::steady(mode, mix),
            mix: MixTrack::steady(mix),
            aligned: Alignment::new(shape, max_block),
            // A unit that begins bypassed has not run: un-bypassing resets it.
            stale: mode == NodeMode::Bypassed,
            inert: shape.audio_out().count() == 0 && shape.event_out == 0,
            held_in: (0..shape.event_in).map(|_| Held::new()).collect(),
        }
    }

    /// The mode the executor acts on for a cell holding `mode`: a node that
    /// bypasses itself is never `Bypassed` to the executor.
    fn read(own_bypass: bool, mode: NodeMode) -> NodeMode {
        if own_bypass && mode == NodeMode::Bypassed {
            NodeMode::Active
        } else {
            mode
        }
    }

    /// Read the cell, and decide which op the block runs: once per block,
    /// before the first op, so every op of the block sees one mode. (The
    /// state moves only inside the unit's own op, after that decision.)
    #[inline]
    pub(crate) fn snapshot(&mut self) {
        self.seen = Self::read(self.own_bypass, self.cell.load());
        // The mix advances every block, parked or silent or not, so a move
        // made while the node was out has arrived when it is heard.
        self.mix.begin_block(F::from_unit(self.cell.load_mix()));
        self.plain = self.inert
            || (self.seen == NodeMode::Active
                && self.fade.heading == NodeMode::Active
                && self.mix.run(0).is_wet()
                && self.fade.is_settled()
                && !self.aligned.has_line()
                && self.held_in.is_empty()
                && self.mix.is_idle());
    }

    /// Whether this block's op is the plain one: steady Active at `Mix::WET`
    /// with nothing to feed or track, or nothing a mode could act on.
    #[inline]
    pub(crate) fn is_plain(&self) -> bool {
        self.plain
    }

    /// The mode this block reads.
    pub(crate) fn seen(&self) -> NodeMode {
        self.seen
    }

    /// The mode the unit is in: the one its weights head for.
    pub(crate) fn heading(&self) -> NodeMode {
        self.fade.heading
    }

    /// Whether the node is stale: parked and not yet reset.
    pub(crate) fn is_stale(&self) -> bool {
        self.stale
    }

    /// Mark the node stale: it was parked this block.
    pub(crate) fn park(&mut self) {
        self.stale = true;
    }

    /// Move to `want`, fading over `declick` frames. Returns whether the node
    /// must be reset before it is called (it was parked, and will be called
    /// again).
    pub(crate) fn toggle(&mut self, want: NodeMode, declick: Samples) -> bool {
        let reset = self.stale;
        let mut warm = 0;
        if reset {
            self.stale = false;
            if want == NodeMode::Active {
                warm = self.aligned.latency.get();
            }
        }
        self.fade.retarget(want, self.mix.to, warm, declick);
        reset
    }

    /// Whether the node is parked this block: Bypassed, its fade done, its
    /// event inputs all closed.
    pub(crate) fn is_parked(&self) -> bool {
        self.fade.heading == NodeMode::Bypassed && self.fade.is_settled() && !self.holds_input()
    }

    /// Whether the node's event inputs are discarded (and what they held
    /// closed): from the toggle to Bypassed on.
    pub(crate) fn discards_events(&self) -> bool {
        self.fade.heading == NodeMode::Bypassed && !self.inert
    }

    /// Whether an event input still holds a key or a pedal the node has not
    /// been sent the close of.
    pub(crate) fn holds_input(&self) -> bool {
        self.held_in.iter().any(|h| !h.is_empty())
    }

    /// Whether this block needs the aligned input beside the node's output.
    pub(crate) fn needs_input(&self) -> bool {
        self.fade.needs_input(self.mix.run(0), self.mix.to)
    }

    /// The tables of what each event input holds.
    pub(crate) fn held_in(&mut self) -> &mut [Held] {
        &mut self.held_in
    }

    /// This block's segments, and advance the state past them, a ramp running
    /// over `declick` frames.
    pub(crate) fn step(&mut self, frames: usize, declick: Samples) -> Segments<F> {
        self.fade
            .step(frames, declick, self.mix.run(frames), self.mix.lane(frames))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tutti_buffers::ChannelLayout;
    use tutti_units::{Latency, Samples};

    /// [`DECLICK`](tutti_graph_node::DECLICK) at 48 kHz.
    const DECLICK_FRAMES: Samples = Samples::new(240);

    fn shape(latency: usize) -> Shape {
        Shape::through_unassigned(ChannelLayout::MONO).latency(Latency::new(Samples::new(latency)))
    }

    /// A unit of `shape` at `mix`, steady Active, after the block's snapshot.
    fn at(shape: &Shape, mix: f64) -> (ModeCell, ModeState<f32>) {
        let cell = ModeCell::new(NodeMode::Active, Mix::new(mix), &mut Collector::new());
        let mut state = ModeState::new(cell.clone(), shape, 64);
        state.snapshot();
        (cell, state)
    }

    /// **WET pays nothing.** A plain node (no latency, no event inputs) at
    /// steady WET takes the plain op, and needs no aligned input; a latent one
    /// is never plain (it feeds its line, as it does at any mix) but at WET does
    /// not keep the aligned input beside its output. Off WET (DRY included) a
    /// block needs it, and so does the block a mix arrives back at WET on (its
    /// ramp), after which the node is plain again.
    #[test]
    fn a_node_at_wet_takes_the_plain_op_and_keeps_no_aligned_input() {
        let (_, plain) = at(&shape(0), 1.0);
        assert!(plain.is_plain());
        assert!(!plain.needs_input());

        let (_, latent) = at(&shape(480), 1.0);
        assert!(!latent.is_plain(), "a latent node feeds its line");
        assert!(!latent.needs_input(), "but keeps nothing beside its output");

        for m in [0.0, 0.25, 0.999] {
            let (_, plain) = at(&shape(0), m);
            assert!(!plain.is_plain(), "mix {m}");
            assert!(plain.needs_input(), "mix {m}");
            let (_, latent) = at(&shape(480), m);
            assert!(latent.needs_input(), "mix {m}");
        }

        let (cell, mut state) = at(&shape(0), 0.5);
        cell.store_mix(Mix::WET);
        state.snapshot();
        assert!(!state.is_plain(), "the ramp block back at WET");
        assert!(state.needs_input());
        state.step(64, DECLICK_FRAMES);
        state.snapshot();
        assert!(state.is_plain(), "and the block after it");
        assert!(!state.needs_input());
    }

    /// **A driven mix pays, an undriven one does not.** A node whose mix no
    /// plan drives keeps the plain op; one the plan drives is never plain (its
    /// lane is busy: it delivers frames every block); one whose lane was just
    /// let go is not plain until the lane has finished fading to the base
    /// (`DECLICK` frames), and is plain again after (an idle lane left
    /// behind costs nothing).
    #[test]
    fn a_node_whose_mix_is_not_driven_keeps_the_plain_op() {
        let from = EventOutputPort::new(NodeKey(1), 0);
        let (cell, mut state) = at(&shape(0), 1.0);
        assert!(state.is_plain(), "never driven");

        let lane = ParamState::lane(64, cell.ranges());
        state.mix.drive_with(lane, &mut CappedVec::with_capacity(1));
        state.snapshot();
        assert!(!state.is_plain(), "driven");
        state.mix.drive_step(64, DECLICK_FRAMES, Some((from, &[])));
        state.step(64, DECLICK_FRAMES);

        // Let go of the source: its lane fades to the base, blended, for the
        // declick and the block that sees it done.
        let fade = DECLICK_FRAMES.get().div_ceil(64) + 1;
        for block in 0..fade {
            state.snapshot();
            assert!(!state.is_plain(), "fading, block {block}");
            state.mix.drive_step(64, DECLICK_FRAMES, None);
            state.step(64, DECLICK_FRAMES);
        }
        state.snapshot();
        assert!(state.is_plain(), "faded: the plain op again");
    }

    /// A moving mix is a ramp of one block from what the previous block was
    /// given, and every block advances it, whether or not the node was called
    /// (`step`): a move made while the node was parked has arrived when it is
    /// heard.
    #[test]
    fn the_mix_advances_every_block_called_or_not() {
        let (cell, mut state) = at(&shape(0), 1.0);
        cell.store_mix(Mix::new(0.25));
        state.snapshot();
        state.snapshot(); // a block the node was not called in
        assert_eq!(
            state.step(64, DECLICK_FRAMES).mix.state(),
            MixState::Between
        );
    }
}
