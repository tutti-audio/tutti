//! The keyed param cells: a param port's address, the refusal of a range, the
//! per-key table of live ranges and each port's delivered value.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use atomic_float::AtomicF64;
use tutti_rt::{AtomicCell, AtomicWord, Collector};
use tutti_units::{ArcDegrees, Azimuth, ParamRange, UnitAddr, UnitParam};

use tutti_graph_node::{NodeKey, ParamPorts, ParamRangeCell, ParamRangeReader, RangeView};

/// A modulatable param of a node: the sink of a param edge. A node's mix is
/// no `ParamIn`: it is a [`MixIn`].
///
/// Built by [`new`](Self::new), which refuses the address a node's mix is
/// driven at, or by [`declared`](Self::declared) over a node's own list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ParamIn {
    node: NodeKey,
    param: UnitAddr,
}

impl ParamIn {
    /// `param` of `node`; `None` for [`ParamPorts::MIX_ADDR`], the address the
    /// graph reserves for a node's mix (see [`MixIn`]). Never clamps.
    ///
    /// There is no `TryFrom<(NodeKey, UnitAddr)>`: the mix address is the one
    /// way a pair is refused, which the `Option` states whole.
    #[must_use]
    pub fn new(node: NodeKey, param: UnitAddr) -> Option<Self> {
        (param != ParamPorts::MIX_ADDR).then_some(Self { node, param })
    }

    /// The node.
    #[must_use]
    pub fn node(self) -> NodeKey {
        self.node
    }

    /// Which of its declared params (a bare [`UnitParam`] is its index-0
    /// address, `param.into()`).
    #[must_use]
    pub fn param(self) -> UnitAddr {
        self.param
    }

    /// Each param `ports` declares for `node`, as its port index and key, in
    /// port order. A declared list never holds the mix address
    /// ([`ParamPortsError::Reserved`](tutti_graph_node::ParamPortsError::Reserved)),
    /// so every entry is a valid key.
    pub fn declared(
        node: NodeKey,
        ports: &ParamPorts,
    ) -> impl Iterator<Item = (u16, ParamIn)> + '_ {
        ports
            .as_slice()
            .iter()
            .zip(0u16..)
            .map(move |(&param, k)| (k, Self { node, param }))
    }
}

/// A node's mix as the sink of a mix edge: the drive of its
/// [`Mix`](tutti_units::Mix), which no node declares. It follows the rules of
/// a param port (one source, replaces the base, the declick, PDC) with the
/// mix cell ([`Editor::set_mix`](crate::Editor::set_mix)) as the base.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MixIn(pub NodeKey);

/// Why [`Editor::limit_mix`](crate::Editor::limit_mix) refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum MixRangeError {
    /// The spec has no node at the key.
    #[error("no node {} to limit the mix of", .node.0)]
    NoSuchNode {
        /// The key.
        node: NodeKey,
    },
    /// The range is an arc ([`ParamRange::Circular`]); a mix is not circular.
    #[error("the range of {at:?} is an arc, and a mix is not circular")]
    InvalidRange {
        /// The mix.
        at: MixIn,
    },
}

/// Why [`Editor::set_param_range`](crate::Editor::set_param_range) refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ParamRangeError {
    /// The spec has no node at the key.
    #[error("no node {} to set a param range on", .node.0)]
    NoSuchNode {
        /// The key.
        node: tutti_graph_node::NodeKey,
    },
    /// The range is an arc ([`ParamRange::Circular`])
    /// on a param that is not circular. A line fits any param.
    #[error("the range of {at:?} is an arc, and the param is not circular")]
    InvalidRange {
        /// The param port.
        at: ParamIn,
    },
}

/// The live range of each of one key's declared param ports: what the fused
/// step clamps a modulated value to, lent once per block.
///
/// A range is a control, as a base is: written on the control side
/// ([`Editor::set_param_range`](crate::Editor::set_param_range), and every
/// commit from the editor's table), read by the audio thread at the start of
/// the port's step, so a move lands on the next block and costs a publish, not
/// a plan. The table's range is its initial value; the plan carries no range.
///
/// One [`Publisher`](tutti_rt::Publisher) per port: both bounds are published whole, so a reader
/// never pairs one publish's `min` with another's `max` (two atomics could).
/// Each is an `Arc`, so a reader outside the graph (a control lane) reads
/// the very cell the port clamps to through a [`ParamRangeCell`].
///
/// Kept by the editor per key, and read by the state of each unit placed
/// there that declares the same params (through readers registered on the
/// control side, [`readers`](Self::readers)): a crossfade keeps the key's
/// running state, and that state reads these cells. A unit declaring a
/// different list gets fresh cells, so the unit it replaces never reads a
/// range meant for another param. The editor's collector adopts each cell
/// where [`new`](Self::new) makes it, and frees what a publish retired on its
/// tick.
#[derive(Debug)]
pub(crate) struct ParamRanges {
    declared: ParamPorts,
    cells: Box<[ParamRangeCell]>,
    /// What each port's lane last delivered, in port order.
    lanes: Box<[EffectiveCell]>,
}

impl ParamRanges {
    /// Unbounded cells for `declared`, each adopted by `collector`. Control
    /// side: allocates.
    pub(crate) fn new(declared: ParamPorts, collector: &mut Collector) -> Arc<Self> {
        let cells: Box<[ParamRangeCell]> = declared
            .as_slice()
            .iter()
            .map(|a| ParamRangeCell::adopted(RangeView::unbounded(a.param), collector))
            .collect();
        Arc::new(Self {
            declared,
            cells,
            lanes: (0..declared.len()).map(|_| EffectiveCell::new()).collect(),
        })
    }

    /// The params the cells are for, in port order.
    pub(crate) fn declared(&self) -> ParamPorts {
        self.declared
    }

    /// A read-only handle on `param`'s cell, if it is one of these ports.
    /// Control side.
    pub(crate) fn cell(&self, param: UnitAddr) -> Option<ParamRangeCell> {
        self.cells.get(self.declared.index_of(param)?).cloned()
    }

    /// A handle on `param`'s delivered value, if it is one of these ports.
    /// Control side.
    pub(crate) fn lane(&self, param: UnitAddr) -> Option<EffectiveCell> {
        self.lanes.get(self.declared.index_of(param)?).cloned()
    }

    /// One handle per port, in port order, for a unit's param state to write
    /// its lane's last value into. Control side.
    pub(crate) fn lanes(&self) -> Vec<EffectiveCell> {
        self.lanes.to_vec()
    }

    /// One reader per port, in port order, for a unit's param state.
    /// Control side: registers and allocates.
    pub(crate) fn readers(&self) -> Vec<ParamRangeReader> {
        self.cells.iter().map(ParamRangeCell::reader).collect()
    }

    /// Publishes `range` as `param`'s range when it differs from the one
    /// published; `false` if `param` is not one of these ports. Control
    /// side.
    pub(crate) fn store(&self, param: UnitAddr, range: RangeView) -> bool {
        let Some(cell) = self
            .declared
            .index_of(param)
            .and_then(|k| self.cells.get(k))
        else {
            return false;
        };
        if cell.current() != range {
            cell.publish(range);
        }
        true
    }
}

/// Whether a port's lane delivered frames at the end of the last block that
/// ran it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, AtomicWord)]
#[repr(u8)]
enum LaneState {
    /// No lane drives the port and none is fading: its value is the base.
    Idle,
    /// A lane drives the port, or its declick is still fading: the value cell
    /// holds the lane's last frame.
    Driven,
}

/// A port's lane state and the value it last delivered. "No lane" is the
/// `Idle` state, never a value, so no value stands for it.
#[derive(Debug)]
struct Delivered {
    state: AtomicCell<LaneState>,
    value: AtomicF64,
}

/// What a param port's lane delivered on the last block that ran it: the
/// effective value, which the session reads beside the base
/// ([`Editor::param_effective_cell`](crate::Editor::param_effective_cell)).
///
/// The audio thread writes it once per block, and only while the port is
/// driven or fading: the value first, then the `Driven` state, both
/// `Release`, and the reader loads the state then the value, both `Acquire`.
/// A read that races a block's write sees the value of that block or of the
/// block before, so it is at most one block old; the value is the lane's last
/// frame, after the port's range, in the unit's own width.
///
/// A lane that delivers a NaN or an infinity is not latched: the cell goes
/// back to `Idle`, and the read answers the base.
#[derive(Clone, Debug)]
pub struct EffectiveCell(Arc<Delivered>);

impl EffectiveCell {
    /// An idle cell. Control side: allocates.
    fn new() -> Self {
        Self(Arc::new(Delivered {
            state: AtomicCell::new(LaneState::Idle),
            value: AtomicF64::new(0.0),
        }))
    }

    /// The lane's last frame, as the raw of the param's unit, or `None` while
    /// no lane drives the port (the effective value is then the base).
    /// Wait-free.
    #[must_use]
    pub fn current(&self) -> Option<f64> {
        (self.0.state.load() == LaneState::Driven).then(|| self.0.value.load(Ordering::Acquire))
    }

    /// Whether `self` and `other` are the same cell.
    #[must_use]
    pub fn same_cell(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    /// Delivers `value`, a finite lane value; `fresh` when the cell was
    /// `Idle`. Audio side, wait-free.
    #[inline]
    pub(crate) fn deliver(&self, value: f64, fresh: bool) {
        self.0.value.store(value, Ordering::Release);
        if fresh {
            self.0.state.store(LaneState::Driven);
        }
    }

    /// Goes back to no lane. Audio side, wait-free.
    #[inline]
    pub(crate) fn release(&self) {
        self.0.state.store(LaneState::Idle);
    }
}

#[cfg(test)]
mod tests;

/// `range` as `param` reads it, or `None` for an arc on a line param.
///
/// A line on a circular param reads as the arc between its bounds (the
/// unbounded line is the whole circle); an arc reaching 180 degrees or
/// more either side is the whole circle.
pub(crate) fn range_view(range: ParamRange, param: UnitParam) -> Option<RangeView> {
    let (lo, hi) = match range {
        ParamRange::Line(line) if !param.is_circular() => {
            return Some(RangeView::Line {
                lo: line.lo(),
                hi: line.hi(),
            });
        }
        ParamRange::Line(line) => (line.lo(), line.hi()),
        ParamRange::Circular(_) if !param.is_circular() => return None,
        ParamRange::Circular(arc) => {
            let (centre, half) = (arc.centre().get(), arc.half().get());
            (centre - half, centre + half)
        }
    };
    let half = (hi - lo) * 0.5;
    Some(if !(lo.is_finite() && hi.is_finite()) || half >= 180.0 {
        RangeView::Circle
    } else {
        RangeView::Arc {
            centre: Azimuth::new((lo + hi) * 0.5),
            half: ArcDegrees::new(half),
        }
    })
}
