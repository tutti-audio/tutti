//! Compiler-owned parameter ports.
//!
//! A node declares the params a graph may drive
//! ([`Shape::params`](crate::Shape::params), by [`UnitAddr`]: a [`UnitParam`]
//! kind and an index among the node's params of that kind). A
//! [`GraphSpec`](crate::GraphSpec) can then drive any of them from another
//! node's event output ([`GraphSpec::connect_param`](crate::GraphSpec::connect_param)),
//! and the compiler turns each driven param into one fused step of the
//! node's op:
//!
//! ```text
//!   value[i] = constrain(held[i], range)   (clamp; wrap for a circular param)
//!   held[i]  = the event source's value, from its first event on
//!            = base_ramp[i], before that
//! ```
//!
//! A source with nothing to say is not a source: a port delivers these frames
//! only through a connect or disconnect declick and from its source's first
//! event on. A source that has not spoken leaves the port on its base, as an
//! unconnected port reads.
//!
//! **The base is smoothed by the graph**, on every port that does not land
//! whole ([`ParamPorts::whole`]): a move of the node's cell ramps
//! linearly from the last frame delivered to the new value over
//! [`Prepare::declick`](crate::Prepare) frames, counted across blocks, and
//! reaches the node as [`ParamInput::Smoothing`], which is not a drive. A
//! retarget mid-ramp continues from the last frame. There is no ramp on a
//! unit's first block, after a prepare or a replace, or in a fork, and a port
//! leaving its source is carried by the source's declick alone. Before a
//! source's first event, a driven port's base is the same ramp.
//!
//! A circular param ([`UnitParam::is_circular`], `Azimuth`) is wrapped onto
//! `-180..180`, never clamped, and its moves take the short arc. **The port's
//! frames jump by 360 where a move crosses the seam**: a ramp from 170 to
//! -170 reads ..., 179.9, -179.9, ... a step of about 360 between neighbouring
//! frames though the bearing moved a fraction of a degree. A consumer that
//! smooths or interpolates the value must ramp on the arc
//! ([`UnitParam::arc`], [`Azimuth::shortest_arc_to`]) and wrap on read, not
//! subtract frames.
//!
//! An event source **replaces** the base: a port takes at
//! most one. Modulation (offsets, depth, LFOs) is not the graph's: a
//! control lane sums it and sends the value.
//!
//! The rules are documented on
//! [`GraphSpec::connect_param`](crate::GraphSpec::connect_param).
//!
//! The step is fused into the node op rather than being an op of its own:
//! its only output is the per-frame values the node reads in the same op, so
//! a separate op would need a slot, an ordering edge and a verifier rule for
//! a buffer nothing else can read. Its source is a read of the node op, so
//! the colouring and the verifier cover it like any input.

use std::sync::Arc;

use crate::model::mode::NodeMix;
use tutti_buffers::Float;
use tutti_rt::{Adopt, Collector, Publisher, Reader};
use tutti_units::{ArcDegrees, Azimuth, LineRange, ParamRange, Quantity, UnitAddr, UnitParam};

use crate::exec::lane::wrap_in;

/// Most params one node can declare modulatable: 32 addresses.
///
/// Sized for a multiband dynamics node: four bands of six params (threshold,
/// knee, ratio, attack, release, make-up) and three crossover frequencies is
/// 27. Everything sized from it is stack or plan data of a fixed few words per
/// port: the [`ParamPorts`] list (two bytes an entry, so [`Shape`](crate::Shape)
/// stays `Copy`), the per-block input array, and the executor's view-holding
/// bound (`par.rs`). 32 is also the most `[bool; N]: Default` allows, which
/// `ParamState` derives.
pub const MAX_PARAM_PORTS: usize = 32;

/// The params a node lets the graph modulate, in **port order** — the index
/// [`Io::param`](crate::Io::param) and [`Node::param_base`](crate::Node::param_base)
/// take. A fixed-capacity list, so [`Shape`](crate::Shape) stays `Copy`.
///
/// Each is a [`UnitAddr`], so a node with several params of one kind (a
/// threshold per band) declares each at its own index. Two bytes per entry,
/// and one bit per port for the ports that land whole.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ParamPorts {
    len: u8,
    /// Bit `k`: port `k` lands whole (see [`whole`](Self::whole)).
    whole: u32,
    ids: [UnitAddr; MAX_PARAM_PORTS],
}

impl ParamPorts {
    /// No modulatable params.
    pub const NONE: Self = Self {
        len: 0,
        whole: 0,
        ids: [UnitAddr::first(UnitParam::Cutoff); MAX_PARAM_PORTS],
    };

    /// The one port of a node's mix lane, [`NodeMix::ADDR`]: what only the
    /// graph may list (a node's own list refuses it).
    pub(crate) const MIX: Self = Self {
        len: 1,
        whole: 0,
        ids: [NodeMix::ADDR; MAX_PARAM_PORTS],
    };

    /// `ids`, each at index 0, in this order. A node with several params of a
    /// kind lists them with [`of`](Self::of).
    ///
    /// # Panics
    ///
    /// Where [`try_new`](Self::try_new) returns an error (in a `const`
    /// context, at compile time — where a node's list usually is).
    #[must_use]
    pub const fn new(ids: &[UnitParam]) -> Self {
        Self::unwrap(Self::try_new(ids))
    }

    /// `addrs`, in this order: [`new`](Self::new) for params at any index.
    ///
    /// # Panics
    ///
    /// Where [`try_of`](Self::try_of) returns an error.
    #[must_use]
    pub const fn of(addrs: &[UnitAddr]) -> Self {
        Self::unwrap(Self::try_of(addrs))
    }

    const fn unwrap(r: Result<Self, ParamPortsError>) -> Self {
        match r {
            Ok(p) => p,
            Err(ParamPortsError::TooMany { .. }) => {
                panic!("more modulatable params than MAX_PARAM_PORTS")
            }
            Err(ParamPortsError::Duplicate(_)) => panic!("a param is declared modulatable twice"),
            Err(ParamPortsError::Reserved(_)) => {
                panic!("a param is declared at an address the graph reserves")
            }
        }
    }

    /// [`new`](Self::new), without the panic. Widens each kind to its index-0
    /// address and calls [`try_of`](Self::try_of) (a `const fn` cannot map a
    /// slice).
    ///
    /// # Errors
    ///
    /// [`ParamPortsError::TooMany`] for a list of more than
    /// [`MAX_PARAM_PORTS`], [`ParamPortsError::Duplicate`] for one naming a
    /// param twice.
    pub const fn try_new(ids: &[UnitParam]) -> Result<Self, ParamPortsError> {
        if ids.len() > MAX_PARAM_PORTS {
            return Err(ParamPortsError::TooMany { count: ids.len() });
        }
        let mut addrs = Self::NONE.ids;
        let mut i = 0;
        while i < ids.len() {
            addrs[i] = UnitAddr::first(ids[i]);
            i += 1;
        }
        let (head, _) = addrs.split_at(ids.len());
        Self::try_of(head)
    }

    /// [`of`](Self::of), without the panic.
    ///
    /// # Errors
    ///
    /// [`ParamPortsError::TooMany`] for a list of more than
    /// [`MAX_PARAM_PORTS`], [`ParamPortsError::Duplicate`] for one naming an
    /// address (kind **and** index) twice: the same kind at another index is
    /// another param, and [`ParamPortsError::Reserved`] for
    /// [`NodeMix::ADDR`], the address a node's mix is driven at.
    pub const fn try_of(addrs: &[UnitAddr]) -> Result<Self, ParamPortsError> {
        if addrs.len() > MAX_PARAM_PORTS {
            return Err(ParamPortsError::TooMany { count: addrs.len() });
        }
        let mut out = Self::NONE;
        let mut i = 0;
        while i < addrs.len() {
            let mut j = 0;
            while j < i {
                if addrs[j].to_u16() == addrs[i].to_u16() {
                    return Err(ParamPortsError::Duplicate(addrs[i]));
                }
                j += 1;
            }
            if addrs[i].to_u16() == NodeMix::ADDR.to_u16() {
                return Err(ParamPortsError::Reserved(addrs[i]));
            }
            out.ids[i] = addrs[i];
            i += 1;
        }
        out.len = addrs.len() as u8;
        Ok(out)
    }

    /// These ports, with the ports whose bits are set in `mask` (bit `k`: port
    /// `k`) landing **whole**: the graph never smooths their base, so a move
    /// of the node's own cell reaches it on the block it happens in, as a
    /// step. A node marks a param whole when it smooths it itself or when its
    /// value cannot be interpolated (a choice, an encoded `None`). Bits past
    /// the last port are ignored.
    #[must_use]
    pub const fn whole(mut self, mask: u32) -> Self {
        let ports = if self.len as usize == MAX_PARAM_PORTS {
            u32::MAX
        } else {
            (1u32 << self.len) - 1
        };
        self.whole = mask & ports;
        self
    }

    /// Whether port `k` lands whole ([`whole`](Self::whole)).
    #[inline]
    #[must_use]
    pub(crate) const fn lands_whole(&self, k: usize) -> bool {
        self.whole >> k & 1 == 1
    }

    /// The params, in port order.
    #[must_use]
    pub fn as_slice(&self) -> &[UnitAddr] {
        &self.ids[..self.len as usize]
    }

    /// How many.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.len as usize
    }

    /// Whether there are none.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The port index of `param`, if it is declared. A bare [`UnitParam`] is
    /// its index-0 address.
    pub fn index_of(&self, param: impl Into<UnitAddr>) -> Option<usize> {
        let param = param.into();
        self.as_slice().iter().position(|&p| p == param)
    }
}

/// Why a list cannot be a node's [`ParamPorts`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ParamPortsError {
    /// More params than [`MAX_PARAM_PORTS`].
    #[error("{count} modulatable params past a node's {}", MAX_PARAM_PORTS)]
    TooMany {
        /// How many were listed.
        count: usize,
    },
    /// An address (kind and index) listed twice.
    #[error("{0:?} is declared modulatable twice")]
    Duplicate(UnitAddr),
    /// [`NodeMix::ADDR`]: the graph's own, which a node's mix is driven at.
    #[error("{0:?} is reserved for a node's mix")]
    Reserved(UnitAddr),
}

impl Default for ParamPorts {
    fn default() -> Self {
        Self::NONE
    }
}

/// A param cell's value with its unit erased, as a quantity: what
/// [`Node::param_base`](crate::Node::param_base) says, which crosses into a
/// lane's data with `F::from_unit`. The crossing for a unit-erased cell value,
/// inside this crate only.
#[derive(Clone, Copy, Debug)]
pub(crate) struct CellValue(pub(crate) f64);

impl Quantity for CellValue {
    fn value(self) -> f64 {
        self.0
    }
}

/// A [`ParamRange`] as a param reads it: the one form a block's loop
/// constrains values by, resolved once when the range is set, with the arc's
/// centre and half-span worked out.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub enum RangeView {
    /// A line: values are clamped to `lo..=hi`.
    Line {
        /// The lowest value.
        lo: f64,
        /// The highest value.
        hi: f64,
    },
    /// The whole circle: values are wrapped onto `-180..180`.
    Circle,
    /// An arc of the circle: values are wrapped, then held to the arc.
    Arc {
        /// The arc's middle (not wrapped).
        centre: Azimuth,
        /// Its half-span, in `0..180` degrees (0 included: a single bearing).
        half: ArcDegrees,
    },
}

impl RangeView {
    /// No clamp, as `param` reads it: the whole circle for a circular param,
    /// the unbounded line for the rest. A port's range before one is set, and
    /// an unranged lane's.
    #[must_use]
    pub fn unbounded(param: UnitParam) -> Self {
        if param.is_circular() {
            Self::Circle
        } else {
            Self::Line {
                lo: f64::NEG_INFINITY,
                hi: f64::INFINITY,
            }
        }
    }

    /// `range` as `param` reads it, or `None` for an arc on a line param.
    ///
    /// A line on a circular param reads as the arc between its bounds (the
    /// unbounded line is the whole circle); an arc reaching 180 degrees or
    /// more either side is the whole circle.
    #[must_use]
    pub(crate) fn resolve(range: ParamRange, param: UnitParam) -> Option<Self> {
        let (lo, hi) = match range {
            ParamRange::Line(line) if !param.is_circular() => {
                return Some(Self::Line {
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
            Self::Circle
        } else {
            Self::Arc {
                centre: Azimuth::new((lo + hi) * 0.5),
                half: ArcDegrees::new(half),
            }
        })
    }

    /// A typed line as the view reads it.
    #[must_use]
    pub(crate) fn of_line<U: Quantity>(range: LineRange<U>) -> Self {
        Self::Line {
            lo: range.lo().value(),
            hi: range.hi().value(),
        }
    }

    /// Whether the range is of a circular param: an arc or the whole circle.
    #[must_use]
    pub(crate) fn is_circular(self) -> bool {
        matches!(self, Self::Circle | Self::Arc { .. })
    }

    /// How far the range reaches: `hi - lo` for a line (infinite when
    /// unbounded), the arc's length for an arc, 360 for the whole circle. What
    /// a modulation depth scales by.
    #[must_use]
    pub fn span(self) -> f64 {
        match self {
            Self::Line { lo, hi } => hi - lo,
            Self::Circle => 360.0,
            Self::Arc { half, .. } => (half * 2.0).get(),
        }
    }

    /// `value` held to the range: clamped for a line; wrapped onto the circle
    /// (`-180..180`) for the whole circle; wrapped and held to the nearer end
    /// of an arc, by the short way round.
    #[inline]
    #[must_use]
    pub fn constrain<F: Float>(self, value: F) -> F {
        match self {
            Self::Line { lo, hi } => {
                value.clamp(F::from_unit(CellValue(lo)), F::from_unit(CellValue(hi)))
            }
            Self::Circle => wrap_in(UnitParam::Azimuth, value),
            Self::Arc { centre, half } => {
                // The arc is in the unit's `f64`; the lane value widens to it
                // and the result narrows once.
                let d = centre.shortest_arc_to(Azimuth::new(value.into()));
                F::from_unit(centre.rotate_by(d.clamp(-half, half)))
            }
        }
    }

    /// [`constrain`](Self::constrain) over a lane: the line's bounds are
    /// read into `F` once, not per value.
    #[inline]
    pub(crate) fn constrain_lane<F: Float>(self, lane: &mut [F]) {
        if let Self::Line { lo, hi } = self {
            let (lo, hi) = (F::from_unit(CellValue(lo)), F::from_unit(CellValue(hi)));
            for v in lane {
                *v = v.clamp(lo, hi);
            }
        } else {
            for v in lane {
                *v = self.constrain(*v);
            }
        }
    }

    /// Whether `value` is within the range: between the bounds for a line, on
    /// the arc for an arc, and any finite bearing for the whole circle.
    #[must_use]
    pub fn contains(self, value: f64) -> bool {
        match self {
            Self::Line { lo, hi } => (lo..=hi).contains(&value),
            Self::Circle => value.is_finite(),
            Self::Arc { centre, half } => {
                let d = centre.shortest_arc_to(Azimuth::new(value));
                d >= -half && d <= half
            }
        }
    }
}

/// What a node reads for one of its params this block
/// ([`Io::param`](crate::Io::param)).
///
/// Values are `f64`, the unit's own width, at any graph float; a reader that
/// runs per sample in the graph's float reads [`narrowed`](Self::narrowed),
/// which the graph fills once per block.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ParamInput<'a, F: Float = f32> {
    /// Nothing modulates it and its base is at rest: use the param's own
    /// control (the base), as the node would with no graph around it. The
    /// fast path.
    Base,
    /// Nothing drives it, and the graph is moving its base: the base's value
    /// at each frame of the block, a linear ramp from where the last block
    /// left it to the cell's value over the declick. Not a drive: it has no
    /// corners, [`is_driven`](Self::is_driven) is false, and a param that
    /// lands whole is never smoothed.
    Smoothing {
        /// The value at each frame.
        values: &'a [f64],
        /// `values` in the graph's float.
        narrow: &'a [F],
    },
    /// The param's value at each frame of the block, and its corners. A
    /// circular param's values are wrapped, so they step by about 360 across
    /// the seam (see the module docs).
    Frames {
        /// The value at each frame.
        values: &'a [f64],
        /// `values` in the graph's float.
        narrow: &'a [F],
        /// The block offsets where the delivered trajectory changes piece,
        /// ascending, at most one per frame (see [`corners`](Self::corners)).
        corners: &'a [u32],
    },
}

impl<'a, F: Float> ParamInput<'a, F> {
    /// The value on the block's **last** frame, when it has frames: what a
    /// block-rate control reads, and where a block-rate cell's own ramp ends.
    /// `None`: nothing modulates or smooths it, read the cell.
    #[inline]
    #[must_use]
    pub fn last_frame(self) -> Option<f64> {
        self.frames().and_then(|v| v.last().copied())
    }

    /// The per-frame values, when the param is driven or its base is being
    /// smoothed.
    #[inline]
    #[must_use]
    pub fn frames(self) -> Option<&'a [f64]> {
        match self {
            Self::Base => None,
            Self::Smoothing { values, .. } | Self::Frames { values, .. } => Some(values),
        }
    }

    /// [`frames`](Self::frames) in the graph's float, narrowed once per block
    /// by the graph: what a per-sample reader that runs in `F` reads.
    #[inline]
    #[must_use]
    pub fn narrowed(self) -> Option<&'a [F]> {
        match self {
            Self::Base => None,
            Self::Smoothing { narrow, .. } | Self::Frames { narrow, .. } => Some(narrow),
        }
    }

    /// Whether a source drives it this block: [`Frames`](Self::Frames), not a
    /// base the graph is smoothing. A node that steps or reports a tail for a
    /// driven param asks this, not [`frames`](Self::frames).
    #[inline]
    #[must_use]
    pub fn is_driven(self) -> bool {
        matches!(self, Self::Frames { .. })
    }

    /// The block offsets, ascending, where the trajectory its event source
    /// delivered **changes piece**:
    ///
    /// - a ramp event's frame;
    /// - a segment event's frame, unless it continues the piece in flight:
    ///   the same `from`, `to` and law, bit for bit, arriving on the same
    ///   frame (a source's resumed re-send, a resync), which is no corner, so
    ///   corners do not depend on where blocks or commits fell;
    /// - the frame a ramp or segment in flight arrives on (from there it
    ///   holds its end).
    ///
    /// Read after the port's delay, as the values are. A base's ramp, a
    /// connection's declick and the range clamp make none. Empty when nothing
    /// drives it. At most one per frame, so never more than the block's
    /// length.
    #[inline]
    #[must_use]
    pub fn corners(self) -> &'a [u32] {
        match self {
            Self::Base | Self::Smoothing { .. } => &[],
            Self::Frames { corners, .. } => corners,
        }
    }
}

/// A read-only handle on one param port's live range cell, for the control
/// side: a control lane's source for the span it scales by and, through
/// [`reader`](Self::reader), the reader its node lends once per block. Handed
/// out by [`Editor::param_range_cell`](crate::Editor::param_range_cell).
///
/// Read-only on purpose: the editor's table is the range's one writer
/// ([`Editor::set_param_range`](crate::Editor::set_param_range) stores into
/// the table and this cell together, and every commit rewrites the cell from
/// the table), so a publish that went to the cell alone would be undone by the
/// next commit.
#[derive(Clone, Debug)]
pub struct ParamRangeCell(Arc<Publisher<RangeView>>);

impl ParamRangeCell {
    /// A cell holding `range`, adopted by `collector`. Control side:
    /// allocates.
    pub(crate) fn adopted(range: RangeView, collector: &mut Collector) -> Self {
        let cell = Arc::new(Publisher::new(range));
        cell.adopt(collector);
        Self(cell)
    }

    /// Publishes `range`. Control side.
    pub(crate) fn publish(&self, range: RangeView) {
        self.0.publish(range);
    }

    /// The range now: both bounds as one publish left them. Control side
    /// (it locks); the audio thread reads through a
    /// [`ParamRangeReader`].
    #[must_use]
    pub fn current(&self) -> RangeView {
        *self.0.current()
    }

    /// A reader of the cell, registered here for the thread that will lend
    /// it. Control side: allocates.
    pub fn reader(&self) -> ParamRangeReader {
        ParamRangeReader(self.0.reader())
    }

    /// Whether `self` and `other` are the same cell.
    #[must_use]
    pub fn same_cell(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    /// A cell of its own holding the range now, in no editor's table: what a
    /// fork reads, so a range set after the fork does not reach it. Control
    /// side: it locks and allocates.
    #[must_use]
    pub fn detached(&self) -> Self {
        Self(Arc::new(Publisher::new(self.current())))
    }
}

/// A param port's live range as the audio thread reads it: a [`Reader`] on
/// the port's cell, registered on the control side
/// ([`ParamRangeCell::reader`]) and kept by the node that clamps. It lends
/// once per block and never keeps the loan across blocks. It keeps its cell
/// alive, so it is dropped where its node is: on the control side, when a
/// commit hands the retired unit back.
#[derive(Debug)]
pub struct ParamRangeReader(Reader<RangeView>);

impl ParamRangeReader {
    /// The range this block: both bounds as one publish left them. Wait-free
    /// and free-free.
    #[inline]
    pub fn load(&mut self) -> RangeView {
        *self.0.lend()
    }
}

#[cfg(test)]
mod tests;
