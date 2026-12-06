//! Edge gain: [`EdgeGain`],
//! the spec data beside an edge, and the executor's side of a weighted lane
//! (its cell, its state across blocks, and the weighted sum kernel).
//!
//! # What a weight is
//!
//! An edge with an entry in [`GraphSpec::gains`](crate::GraphSpec::gains) is a
//! **weighted lane** of its sink's sum:
//! `acc = acc + w * a`, two roundings, never fused, in source order. A weight
//! of exactly `1.0` runs the plain add (no multiply), and an edge with no
//! entry is a plain addend. The entry is structural (adding or removing one
//! recompiles); its `base` is a control: [`Editor::set_edge_gain`] stores it
//! into a cell the executor reads once at the start of the block.
//!
//! [`Editor::set_edge_gain`]: crate::Editor::set_edge_gain
//!
//! # Per block
//!
//! Each block the executor **snapshots** every lane's cell
//! ([`SumLane::snapshot`]) before the first op, on the calling thread, so a
//! store in the middle of a block reaches no op and one-participant and parallel
//! cannot disagree. The sum then asks the lane for its [`Weight`]
//! ([`SumLane::weight`]):
//!
//! ```text
//! w[i] = w_prev + (w_new - w_prev) * ((i + 1) as f32 / frames as f32)
//! ```
//!
//! where `w_prev` is the weight the previous block was given (the snapshot it
//! read, not the last sample of its ramp), kept in the lane across commits
//! that keep the edge. A lane's first block starts at its value, and a
//! static weight (`w_prev == w_new`) skips the ramp. The ramp is a linear
//! `Piece`, and its last frame is exactly `w_new`. It is evaluated
//! per sample from that expression: no per-lane scratch is needed, so
//! nothing allocates on the audio thread.
//!
//! The lane's state advances every block, **whether or not its addend is
//! silent** (a silent addend is skipped, its weight still moves).
//!
//! # A driven lane
//!
//! An entry with a [`source`](EdgeGain::source) is **driven**: an event
//! output (a control lane) whose ramps and segments, addressed to
//! [`EdgeGain::ADDR`], replace the base from the first one on, clamped to the
//! entry's `range`. That is the param port's step, not a copy of it: a driven
//! lane keeps a one-port [`ParamState`], and the sum asks it for the lane's
//! value at every frame ([`Weight::Frames`]), with the port's rules (the
//! declick over [`DECLICK`](tutti_graph_node::DECLICK) when the source
//! changes or goes, the base before the first event, a first block that
//! starts at its value). The state is sized when the plan is applied, so
//! nothing allocates on the audio thread.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use tutti_buffers::Float;
use tutti_curve::FadeLaw;

use atomic_float::AtomicF64;

use tutti_rt::{AtomicCell, AtomicWord, CappedVec, Collector, ParamCell};
use tutti_units::{Gain, LineRange, Samples, UnitAddr, UnitParam};

use crate::exec::declick::{Progress, declick_between};
use crate::exec::param_state::ParamState;
use crate::model::param_cells::{EffectiveCell, ParamRanges};
use crate::model::spec::EventOutputPort;
use tutti_graph_node::{ParamEvent, ParamPorts, ParamRangeCell, RangeView, fade_in, ramp_in};

/// A fade an edge's lane runs over [`DECLICK`](tutti_graph_node::DECLICK), counted from the
/// lane's first block under it. It is a value the editor holds for the lane (a
/// cell the executor snapshots once per block, as the base is), so changing it
/// on an edge that already has an entry is no recompile.
///
/// The fade is the lane's own and is not an event: a lane **starts** a fade
/// when the kind it reads differs from the one it last acted on, from the
/// weight its previous block ended on (a new lane has none: `In` starts at
/// `0.0`, `Out` at the base). `In` runs to the base the lane reads, `Out` to
/// `0.0` and stays there until the editor drops the edge
/// ([`Editor::finish_fades`](crate::Editor::finish_fades)); both are then
/// reported to the editor once, and an edge with `None` is the lane's
/// ordinary one-block ramp.
///
/// A lane a modulation drives has the param port's own frames, which a fade
/// does not scale: its fade is over at its first block (a hard step).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, AtomicWord)]
pub enum EdgeFade {
    /// No fade: the lane's weight moves by its ordinary ramp across a block.
    #[default]
    None,
    /// The edge was just connected: its weight rises from `0.0` to the base.
    In,
    /// The edge is being disconnected: its weight falls from where it is to
    /// `0.0`, and the edge leaves the spec once it has.
    Out,
}

/// What the spec holds of an edge's gain lane: the `source` that drives it.
///
/// Spec data beside the edge, keyed by [`EdgeId`](crate::EdgeId) in
/// [`GraphSpec::gains`](crate::GraphSpec::gains), not inside
/// [`Edge`](crate::Edge). An edge **with** an entry is a weighted lane of its
/// sink's sum; one without is plain. The lane's base (a linear multiplier, `1.0`
/// the plain sum, a negative one inverting polarity), the `range` a driven
/// value is clamped to and its [`EdgeFade`] are values the editor holds
/// ([`Editor::set_edge_gain`](crate::Editor::set_edge_gain),
/// [`Editor::set_edge_gain_range`](crate::Editor::set_edge_gain_range),
/// [`Editor::set_edge_fade`](crate::Editor::set_edge_fade)).
///
/// The base is a control and is never clamped, as a param's base is not:
/// the range clamps only a value a `source` drives.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct EdgeGain {
    /// The event output that drives the gain, replacing the base from its
    /// first event on ([`GraphSpec::connect_edge_gain`](crate::GraphSpec::connect_edge_gain)).
    /// Its node must be in the graph; `None` reads the base.
    pub source: Option<EventOutputPort>,
}

impl EdgeGain {
    /// The address a driving lane's ramps and segments carry: an edge's gain
    /// is addressed by its edge, never by a kind and an index on a node (no
    /// `UnitParam` kind is new), so the events that drive it name this one
    /// fixed address and are read by the lane they are wired to. A control
    /// lane for an edge is built with
    /// `UnitLaneConfig::new(EdgeGain::ADDR, ..)`.
    pub const ADDR: UnitAddr = UnitAddr::first(UnitParam::Volume);

    /// The range an edge gain gets until one is set: finite, so `w * s` cannot
    /// meet infinity, and polarity is allowed (about +18 dB either way).
    ///
    /// # Panics
    ///
    /// Never: the bounds are in order.
    #[must_use]
    pub fn default_range() -> LineRange<Gain> {
        LineRange::new(Gain::new(-8.0), Gain::new(8.0)).expect("-8 is below 8")
    }
}

/// Why an edge-gain control ([`Editor::set_edge_gain`](crate::Editor::set_edge_gain),
/// [`set_edge_gain_range`](crate::Editor::set_edge_gain_range),
/// [`set_edge_fade`](crate::Editor::set_edge_fade)) refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum EdgeGainError {
    /// The edge is not in the spec.
    #[error("no edge {id:?} to weight")]
    NoSuchEdge {
        /// The edge.
        id: crate::EdgeId,
    },
    /// The edge is a lane a bus edge produced: its weight is the fold's, not
    /// the author's (fade the bus edge with
    /// [`Editor::set_bus_fade`](crate::Editor::set_bus_fade)).
    #[error("edge {id:?} is a bus lane, whose weight is the fold's")]
    BusLane {
        /// The lane.
        id: crate::EdgeId,
    },
    /// The base is not finite: an infinite weight turns a silent addend into
    /// NaN on the audio thread.
    #[error("the base of edge {id:?} is not finite")]
    NotFinite {
        /// The edge.
        id: crate::EdgeId,
    },
}

/// One lane's live controls: its base, which [`Editor::set_edge_gain`] stores
/// into and the executor snapshots once per block, and the range a driven
/// value is clamped to.
///
/// The cell holds the base as an `f64` (an `AtomicF64`, the [`Gain`]'s own
/// width, which is what a control lane's knob is). **The base is the lane's
/// knob, and the cell is its one writer's**: [`Editor::set_edge_gain`] writes
/// it and a route's lane reads it, so a routed
/// modulation moves around the base and the base is what the gain returns to. The
/// range is the param port's own cell ([`ParamRanges`] over the one address
/// [`EdgeGain::ADDR`]), so the driven step clamps to it as a port does and a
/// control lane reads it through the same [`ParamRangeCell`].
///
/// [`Editor::set_edge_gain`]: crate::Editor::set_edge_gain
#[derive(Clone, Debug)]
pub(crate) struct GainCell {
    base: Arc<AtomicF64>,
    range: Arc<ParamRanges>,
    fade: Arc<AtomicCell<EdgeFade>>,
}

impl GainCell {
    /// A cell holding `base` and `range`, its range cell adopted by
    /// `collector`. Control side: allocates.
    pub(crate) fn new(base: Gain, range: LineRange<Gain>, collector: &mut Collector) -> Self {
        let ranges = ParamRanges::new(ParamPorts::of(&[EdgeGain::ADDR]), collector);
        ranges.store(EdgeGain::ADDR, RangeView::of_line(range));
        Self {
            base: Arc::new(AtomicF64::new(base.get())),
            range: ranges,
            fade: Arc::new(AtomicCell::new(EdgeFade::None)),
        }
    }

    /// Store `fade`. Wait-free.
    pub(crate) fn store_fade(&self, fade: EdgeFade) {
        self.fade.store(fade);
    }

    /// The fade now. Wait-free.
    #[inline]
    fn load_fade(&self) -> EdgeFade {
        self.fade.load()
    }

    /// Store `base`. Wait-free.
    pub(crate) fn store(&self, base: Gain) {
        self.base.store(base.get(), Ordering::Release);
    }

    /// Publish `range`. Control side.
    pub(crate) fn store_range(&self, range: LineRange<Gain>) {
        self.range.store(EdgeGain::ADDR, RangeView::of_line(range));
    }

    /// The base now. Wait-free.
    #[inline]
    pub(crate) fn load(&self) -> Gain {
        Gain::new(self.base.load(Ordering::Acquire))
    }

    /// The base as a width-erased cell: the very cell the executor reads and
    /// [`store`](Self::store) writes, handed to a control lane as its knob (a
    /// native param's knob is the node's own cell, and an edge's is its
    /// gain). Clones the `Arc`: control side.
    pub(crate) fn knob(&self) -> ParamCell {
        Arc::clone(&self.base).into()
    }

    /// A read-only handle on the range cell, for a control lane.
    pub(crate) fn range_cell(&self) -> ParamRangeCell {
        self.range
            .cell(EdgeGain::ADDR)
            .expect("the cell holds the gain's own address")
    }

    /// A handle on the weight the lane's source last delivered.
    pub(crate) fn effective_cell(&self) -> EffectiveCell {
        self.range
            .lane(EdgeGain::ADDR)
            .expect("the cell holds the gain's own address")
    }

    /// The range cells, for a driven lane's state.
    fn ranges(&self) -> &ParamRanges {
        &self.range
    }
}

/// What one addend is multiplied by in one block.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Weight<'a, F: Float> {
    /// Exactly `1.0`, static: the plain add, no multiply.
    Unit,
    /// A static weight other than `1.0`: `w * a`, no ramp.
    Static(F),
    /// Moving across the block from the weight the previous block was given
    /// to this one's.
    Ramp {
        /// The previous block's weight.
        from: F,
        /// This block's.
        to: F,
    },
    /// A declick fade (`EdgeFade`) under way: from `start` to `goal` over
    /// `len` frames, `k` of them done before this block. Frame `i` of the
    /// block is fade frame `k + i`, at [`FadeLaw::EqualAmplitude`]'s gains:
    /// never `start` or `goal` inside the fade, and exactly `goal` from `len`
    /// on.
    Fade {
        /// The weight the fade left from.
        start: F,
        /// The weight it arrives at.
        goal: F,
        /// Fade frames before this block.
        k: Samples,
        /// The fade's length, [`DECLICK`](tutti_graph_node::DECLICK) in frames.
        len: Samples,
    },
    /// A driven lane: the weight at each frame, already clamped to the
    /// lane's range (the param port's step).
    Frames(&'a [F]),
}

/// A weighted lane's state, kept in the executor by [`EdgeId`](crate::EdgeId)
/// and carried across every commit that keeps the edge.
///
/// A plain addend of a weighted op (an edge with no entry, or the previous
/// result of a chain) has a lane with no cell: weight [`Weight::Unit`] and
/// no state.
#[derive(Debug)]
pub(crate) struct SumLane<F: Float> {
    /// The live controls; `None` for a plain addend.
    cell: Option<GainCell>,
    /// The base as this block's snapshot read it.
    target: F,
    /// The weight the previous block was given; `None` before the lane's
    /// first block (which has no ramp).
    prev: Option<F>,
    /// The param port's state, for a lane a source drives (or one still
    /// fading to its base after the source went): sized with the plan.
    drive: Option<ParamState<F>>,
    /// The fade kind as this block's snapshot read it.
    want: EdgeFade,
    /// The declick fade's bookkeeping.
    fade: FadeState<F>,
}

/// A lane's declick fade across blocks, carried across a commit that keeps the
/// edge.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FadeState<F: Float> {
    /// The kind the lane last acted on.
    seen: EdgeFade,
    /// Where the running fade left from; meaningful while `progress` runs.
    start: F,
    /// The fade's progress, over [`DECLICK`](tutti_graph_node::DECLICK) at the graph's
    /// rate ([`Prepare::declick`](tutti_graph_node::Prepare)).
    progress: Progress,
    /// A fade that ended, until the executor has told the editor.
    finished: Option<EdgeFade>,
}

impl<F: Float> FadeState<F> {
    /// No fade running.
    fn new() -> Self {
        Self {
            seen: EdgeFade::default(),
            start: F::ZERO,
            progress: Progress::default(),
            finished: None,
        }
    }
}

impl<F: Float> SumLane<F> {
    /// An addend with no entry: weight `1.0`, no state.
    pub(crate) fn plain() -> Self {
        Self {
            cell: None,
            target: F::ONE,
            prev: None,
            drive: None,
            want: EdgeFade::None,
            fade: FadeState::new(),
        }
    }

    /// A lane reading `cell`, starting at its value. `driven` says whether
    /// this plan's lane has a source; `max` is the prepared block, which
    /// sizes the driven state's values.
    /// A lane the same edge had in the plan it replaces takes
    /// that one's state with [`adopt`](Self::adopt). Control side: allocates
    /// the driven state.
    pub(crate) fn weighted(cell: GainCell, driven: bool, max: usize) -> Self {
        Self {
            target: F::from_unit(cell.load()),
            want: cell.load_fade(),
            drive: driven.then(|| ParamState::lane(max, cell.ranges())),
            cell: Some(cell),
            prev: None,
            fade: FadeState::new(),
        }
    }

    /// Take over what the same edge's lane held (`carried`) when a commit
    /// keeps the edge. A driven lane keeps its state across the commit; an
    /// undriven one keeps it only while it fades to its base. A lane that
    /// has run before resumes (a source connected now is a connection to a
    /// running port); a new one is on its first block. A state this lane
    /// does not keep goes to `spare`, to be freed on the control side
    /// (`spare` has room: one for each lane that carries).
    ///
    /// A fade keeps its progress and reads the new plan's declick length at
    /// its next block. A driven state is kept only when it serves blocks of
    /// `max` frames and `same_declick` says the plan it ran under had this
    /// plan's declick length.
    pub(crate) fn adopt(
        &mut self,
        carried: Carried<F>,
        max: usize,
        same_declick: bool,
        spare: &mut CappedVec<ParamState<F>>,
    ) {
        let Carried { prev, drive, fade } = carried;
        self.prev = prev;
        self.fade = fade;
        match drive {
            Some(state)
                if (self.drive.is_some() || state.busy()) && same_declick && state.fits(max) =>
            {
                if let Some(old) = self.drive.replace(state) {
                    crate::exec::place(spare, old);
                }
            }
            other => {
                if let Some(mut old) = other {
                    old.release_lanes();
                    crate::exec::place(spare, old);
                }
                if prev.is_some()
                    && let Some(state) = &mut self.drive
                {
                    state.resume();
                }
            }
        }
    }

    /// What the lane holds for the next plan's lane of the same edge.
    pub(crate) fn carry(&mut self) -> Carried<F> {
        Carried {
            prev: self.prev,
            drive: self.drive.take(),
            fade: self.fade,
        }
    }

    /// The fade that ended and has not been reported yet.
    #[inline]
    pub(crate) fn finished(&self) -> Option<EdgeFade> {
        self.fade.finished
    }

    /// The editor has been told: stop offering it.
    #[inline]
    pub(crate) fn acknowledge(&mut self) {
        self.fade.finished = None;
    }

    /// Read the cell, once, for this block. Called before the first op, so a
    /// store while the block runs reaches no op of it.
    #[inline]
    pub(crate) fn snapshot(&mut self) {
        if let Some(cell) = &self.cell {
            self.target = F::from_unit(cell.load());
            self.want = cell.load_fade();
        }
    }

    /// This block's weight, and the lane's state moved on to the next block.
    /// Reads the snapshot, never the cell. `source` is the lane's driving
    /// event output and its events this block, when the plan has one.
    /// `declick` is the plan's declick length ([`Prepare::declick`](tutti_graph_node::Prepare)).
    ///
    /// A lane with a driven state runs the param port's step first
    /// ([`ParamState::port`]): when it delivers frames the weight is those
    /// frames (and the lane's `prev` is the last of them, so a lane that
    /// stops being driven carries on from where it was); otherwise the base,
    /// as for an undriven lane.
    #[inline]
    pub(crate) fn weight<'a>(
        &'a mut self,
        frames: usize,
        declick: Samples,
        source: Option<(EventOutputPort, &[ParamEvent])>,
    ) -> Weight<'a, F> {
        if self.cell.is_none() {
            return Weight::Unit;
        }
        let want = self.want;
        // An `Out` lane's goal is silence whatever its base.
        let to = if want == EdgeFade::Out {
            F::ZERO
        } else {
            self.target
        };
        if let Some(drive) = &mut self.drive {
            drive.begin();
            drive.port(0, EdgeGain::ADDR, frames, declick, source, Some(to.into()));
            if let Some(f) = drive.narrowed(0, frames) {
                self.prev = f.last().copied();
                // The port's frames are not scaled by a fade: it is over.
                self.fade.progress.cut();
                if want != self.fade.seen {
                    self.fade.seen = want;
                    self.fade.finished = (want != EdgeFade::None).then_some(want);
                }
                return Weight::Frames(f);
            }
        }
        if want != self.fade.seen {
            self.fade.seen = want;
            self.fade.progress.cut();
            if want != EdgeFade::None {
                let start = match want {
                    EdgeFade::In => self.prev.unwrap_or(F::ZERO),
                    _ => self.prev.unwrap_or(self.target),
                };
                if Into::<f64>::into(start).to_bits() == Into::<f64>::into(to).to_bits() {
                    self.fade.finished = Some(want);
                    self.prev = Some(to);
                } else {
                    self.fade.start = start;
                    self.fade.progress.restart(declick);
                    self.fade.finished = None;
                }
            }
        }
        if self.fade.progress.running() {
            let (start, progress) = (self.fade.start, self.fade.progress);
            let w = Weight::Fade {
                start,
                goal: to,
                k: progress.done(declick),
                len: declick,
            };
            self.fade.progress.advance(Samples::new(frames), declick);
            let progress = self.fade.progress;
            if progress.running() {
                self.prev = Some(declick_between(
                    start,
                    to,
                    progress.last_frame(declick),
                    declick,
                ));
            } else {
                self.fade.finished = Some(want);
                self.prev = Some(to);
            }
            return w;
        }
        let from = self.prev.unwrap_or(to);
        self.prev = Some(to);
        if from != to {
            Weight::Ramp { from, to }
        } else if to == F::ONE {
            Weight::Unit
        } else {
            Weight::Static(to)
        }
    }
}

/// What a lane hands the next plan's lane of the same edge.
#[derive(Debug)]
pub(crate) struct Carried<F: Float> {
    /// The weight the lane was last given.
    pub(crate) prev: Option<F>,
    /// Its driven state, if it had one.
    pub(crate) drive: Option<ParamState<F>>,
    /// Its declick fade.
    pub(crate) fade: FadeState<F>,
}

/// The first live addend: `out = +F::ZERO + w * a`, or `out = +F::ZERO + w * out`
/// when `a` is `None` (the in-place form, `out` already holds the addend).
///
/// The `+0.0 +` is the fold's start and turns a `-0.0` product into `+0.0`.
#[inline]
pub(crate) fn first<F: Float>(out: &mut [F], a: Option<&[F]>, w: Weight<'_, F>) {
    let frames = out.len();
    match (a, w) {
        (Some(a), Weight::Unit) => {
            for (o, &x) in out.iter_mut().zip(a) {
                *o = F::ZERO + x;
            }
        }
        (None, Weight::Unit) => {
            for o in out.iter_mut() {
                *o += F::ZERO;
            }
        }
        (Some(a), Weight::Static(w)) => {
            for (o, &x) in out.iter_mut().zip(a) {
                *o = F::ZERO + w * x;
            }
        }
        (None, Weight::Static(w)) => {
            for o in out.iter_mut() {
                *o = F::ZERO + w * *o;
            }
        }
        (Some(a), Weight::Ramp { from, to }) => {
            for (i, (o, &x)) in out.iter_mut().zip(a).enumerate() {
                *o = F::ZERO + ramp_in(None, from, to, Samples::new(i), Samples::new(frames)) * x;
            }
        }
        (None, Weight::Ramp { from, to }) => {
            for (i, o) in out.iter_mut().enumerate() {
                *o = F::ZERO + ramp_in(None, from, to, Samples::new(i), Samples::new(frames)) * *o;
            }
        }
        (
            Some(a),
            Weight::Fade {
                start,
                goal,
                k,
                len,
            },
        ) => {
            for (i, (o, &x)) in out.iter_mut().zip(a).enumerate() {
                *o = F::ZERO
                    + fade_in(
                        FadeLaw::EqualAmplitude,
                        start,
                        goal,
                        k + Samples::new(i),
                        len,
                    ) * x;
            }
        }
        (
            None,
            Weight::Fade {
                start,
                goal,
                k,
                len,
            },
        ) => {
            for (i, o) in out.iter_mut().enumerate() {
                *o = F::ZERO
                    + fade_in(
                        FadeLaw::EqualAmplitude,
                        start,
                        goal,
                        k + Samples::new(i),
                        len,
                    ) * *o;
            }
        }
        (Some(a), Weight::Frames(w)) => {
            for ((o, &x), &w) in out.iter_mut().zip(a).zip(w) {
                *o = F::ZERO + w * x;
            }
        }
        (None, Weight::Frames(w)) => {
            for (o, &w) in out.iter_mut().zip(w) {
                *o = F::ZERO + w * *o;
            }
        }
    }
}

/// A later live addend: `out = out + w * a`, a multiply and an add, two
/// roundings (Rust never contracts them into a fused multiply-add).
#[inline]
pub(crate) fn add<F: Float>(out: &mut [F], a: &[F], w: Weight<'_, F>) {
    let frames = out.len();
    match w {
        Weight::Unit => {
            for (o, &x) in out.iter_mut().zip(a) {
                *o += x;
            }
        }
        Weight::Static(w) => {
            for (o, &x) in out.iter_mut().zip(a) {
                *o += w * x;
            }
        }
        Weight::Ramp { from, to } => {
            for (i, (o, &x)) in out.iter_mut().zip(a).enumerate() {
                *o += ramp_in(None, from, to, Samples::new(i), Samples::new(frames)) * x;
            }
        }
        Weight::Fade {
            start,
            goal,
            k,
            len,
        } => {
            for (i, (o, &x)) in out.iter_mut().zip(a).enumerate() {
                *o += fade_in(
                    FadeLaw::EqualAmplitude,
                    start,
                    goal,
                    k + Samples::new(i),
                    len,
                ) * x;
            }
        }
        Weight::Frames(w) => {
            for ((o, &x), &w) in out.iter_mut().zip(a).zip(w) {
                *o += w * x;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// [`DECLICK`](tutti_graph_node::DECLICK) at 48 kHz.
    const DECLICK: Samples = Samples::new(240);

    fn amp(v: f32) -> Gain {
        Gain::new(f64::from(v))
    }

    fn lane(base: f32) -> (GainCell, SumLane<f32>) {
        let cell = GainCell::new(amp(base), EdgeGain::default_range(), &mut Collector::new());
        (cell.clone(), SumLane::weighted(cell, false, 8))
    }

    /// The lane reads the snapshot, never the cell: a store after the
    /// snapshot (a store in the middle of the block) reaches no op.
    #[test]
    fn a_store_after_the_snapshot_waits_for_the_next_block() {
        let (cell, mut lane) = lane(0.5);
        lane.snapshot();
        cell.store(amp(2.0));
        assert_eq!(lane.weight(8, DECLICK, None), Weight::Static(0.5));
        lane.snapshot();
        assert_eq!(
            lane.weight(8, DECLICK, None),
            Weight::Ramp { from: 0.5, to: 2.0 }
        );
    }

    /// First block: no ramp; unity is the plain add; a static weight is
    /// static; a move ramps from the weight the previous block was given.
    #[test]
    fn first_block_has_no_ramp_and_a_static_weight_skips_it() {
        let (cell, mut lane) = lane(0.25);
        lane.snapshot();
        assert_eq!(lane.weight(8, DECLICK, None), Weight::Static(0.25));
        lane.snapshot();
        assert_eq!(lane.weight(8, DECLICK, None), Weight::Static(0.25));
        cell.store(amp(1.0));
        lane.snapshot();
        assert_eq!(
            lane.weight(8, DECLICK, None),
            Weight::Ramp {
                from: 0.25,
                to: 1.0
            }
        );
        lane.snapshot();
        assert_eq!(lane.weight(8, DECLICK, None), Weight::Unit);
    }

    /// A lane with a fade in flight, adopted into a plan at half the sample
    /// rate (a declick of 120 frames, not 240), fades over the new length,
    /// keeps its progress, and a progress past the new length still runs one
    /// block at the goal and reports the fade finished.
    #[test]
    fn an_adopted_fade_runs_over_the_new_declick_and_keeps_its_progress() {
        const HALF: Samples = Samples::new(120);
        let (cell, mut old) = lane(1.0);
        cell.store_fade(EdgeFade::In);
        let adopt = |old: &mut SumLane<f32>| {
            let mut new = SumLane::<f32>::weighted(cell.clone(), false, 8);
            new.adopt(old.carry(), 8, false, &mut CappedVec::with_capacity(1));
            new
        };

        // 64 of 240 frames done: under the new length, so the fade goes on.
        old.snapshot();
        assert!(matches!(old.weight(64, DECLICK, None), Weight::Fade { .. }));
        let mut kept = adopt(&mut old);
        kept.snapshot();
        assert_eq!(
            kept.weight(32, HALF, None),
            Weight::Fade {
                start: 0.0,
                goal: 1.0,
                k: Samples::new(64),
                len: HALF
            }
        );
        assert_eq!(kept.finished(), None);

        // 200 of 240 done: past the new 120, so the next block is the last,
        // at the goal, and the fade is reported.
        let (cell, mut old) = lane(1.0);
        cell.store_fade(EdgeFade::In);
        old.snapshot();
        old.weight(100, DECLICK, None);
        old.snapshot();
        old.weight(100, DECLICK, None);
        let mut late = SumLane::<f32>::weighted(cell, false, 8);
        late.adopt(old.carry(), 8, false, &mut CappedVec::with_capacity(1));
        late.snapshot();
        assert_eq!(
            late.weight(8, HALF, None),
            Weight::Fade {
                start: 0.0,
                goal: 1.0,
                k: Samples::new(200),
                len: HALF
            }
        );
        assert_eq!(late.finished(), Some(EdgeFade::In));
    }

    #[test]
    fn a_plain_lane_is_unity_and_keeps_no_state() {
        let mut lane = SumLane::<f32>::plain();
        lane.snapshot();
        assert_eq!(lane.weight(8, DECLICK, None), Weight::Unit);
        assert_eq!(lane.carry().prev, None);
    }

    #[test]
    fn the_cell_returns_what_was_stored() {
        let cell = GainCell::new(amp(-1.5), EdgeGain::default_range(), &mut Collector::new());
        assert_eq!(cell.load(), amp(-1.5));
        cell.store(amp(0.125));
        assert_eq!(cell.load(), amp(0.125));
    }

    /// The kernel's ramp is the doc's expression, sample for sample.
    #[test]
    fn the_ramp_is_the_documented_expression() {
        let frames = 8usize;
        let a = vec![1.0f32; frames];
        let mut out = vec![0.0f32; frames];
        first(&mut out, Some(&a), Weight::Ramp { from: 0.0, to: 1.0 });
        for (i, &o) in out.iter().enumerate() {
            let want = 0.0 + (0.0 + (1.0f32 - 0.0) * ((i + 1) as f32 / frames as f32)) * 1.0;
            assert_eq!(o.to_bits(), want.to_bits(), "frame {i}");
        }
    }
}
