//! The cost model.
//!
//! The compiler estimates every op's work per block from what the node
//! declared ([`Shape::cost`](crate::Shape::cost)) and its channel count, as
//! an affine function of the block length (`Work`, in `compile/coarsen.rs`). It uses them for
//! **coarsening** (`compile/coarsen.rs`): sibling tasks (one predecessor
//! set) cheaper than `GRAIN` are packed together until a task is worth
//! dispatching, where that does not lengthen the costliest path through the
//! task DAG.
//!
//! The estimates never decide whether a block spreads: with a pool, every
//! block of a plan with more than one task runs on all of its participants.
//!
//! # Why declared, not measured
//!
//! The estimate is built from a coarse declared class per node times its
//! channels times the block length. Two alternatives were weighed:
//!
//! - **Channels × frames alone** cannot tell a gain from a filter from a
//!   plugin: they differ by two to three orders of magnitude at the same
//!   width, and the one decision that matters (is a sibling worth a task of
//!   its own?) turns on exactly that difference.
//! - **Measuring** each task on the audio thread would know real costs, but
//!   needs a clock read around every task (tens of nanoseconds, the size of
//!   the tiny tasks it is meant to judge), makes the plan's shape depend on
//!   timing noise (so a test cannot pin it), and would have to restructure
//!   tasks on the audio thread or round-trip to the compiler to coarsen.
//!
//! A declared class is pure and deterministic, costs nothing per block, and
//! errs safely: the default, [`Cost::Heavy`], is the cost of a node that
//! declares nothing (a plugin, a host's node), so any two independent such
//! nodes are each worth a task of its own. Only a node that says it is
//! cheap is packed; copy and event ops are priced cheap, so sibling ones
//! pack where that does not lengthen the critical path. A wrong `Light`
//! costs at most the parallel speed-up of a graph its author said was
//! trivial.
//!
//! # The constants
//!
//! Work is counted in **units of about a nanosecond of one core** on the
//! machine the constants were calibrated on. Only their
//! ratios matter to packing: a faster core shrinks node work and
//! dispatch alike. They are a speed decision only — a render is bit for bit
//! the same at any participant count, so a wrong estimate never changes a
//! sample.

/// What a node declares about its processing cost, per sample and channel:
/// an order of magnitude the compiler's cost model works from (see
/// [`Shape::cost`](crate::Shape::cost)).
///
/// A speed hint only. Whatever a node declares, the render is bit for bit the
/// same at any participant count; a wrong class can only make a block slower.
///
/// `#[non_exhaustive]`: a finer class may come later without a breaking
/// change.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Cost {
    /// A few arithmetic operations per sample and channel: a gain, a pan, a
    /// sum, a meter. Siblings this cheap are packed into one task.
    Light,
    /// Tens of operations per sample and channel: a biquad or
    /// state-variable filter, an oscillator, a dynamics detector.
    Moderate,
    /// Expensive, or unknown: a hosted plugin (whose call crosses a process
    /// boundary), a convolution, a synth. **The default**, so a node that
    /// declares nothing is assumed worth a task of its own at any block
    /// length.
    #[default]
    Heavy,
}

impl Cost {
    /// `(fixed, per sample per channel)` work, in the model's units.
    pub(crate) const fn weights(self) -> (u64, u64) {
        match self {
            // A gain's multiply plus its loop; the call itself.
            Cost::Light => (100, 1),
            // `SvfFilterNode<f64>`: about 8 ns per frame on the bench box.
            Cost::Moderate => (200, 8),
            // A plugin: an out-of-process call is tens of microseconds
            // before any DSP. Large enough that two independent ones are
            // never packed into one task.
            Cost::Heavy => (20_000, 256),
        }
    }
}
