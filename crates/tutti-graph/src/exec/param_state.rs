//! A unit's running state for its declared param ports: the graph's base
//! smoothing, the event sources' ramps and curve segments, the range clamp
//! and the per-frame values a node reads as [`ParamInput`]. The module docs of
//! `node::param` state the rules it delivers.

use tutti_buffers::Float;
use tutti_rt::RtScope;
use tutti_units::{Normalized, ParamAddr, Samples, UnitAddr, UnitParam};

use crate::exec::declick::{Progress, declick_gains};
use crate::model::param_cells::{EffectiveCell, ParamRanges};
use crate::model::spec::EventOutputPort;
use tutti_curve::{Law, Piece};
use tutti_graph_node::{
    MAX_PARAM_PORTS, ParamEvent, ParamInput, ParamKind, ParamRangeReader, RangeView, SegmentTiming,
    arc_in, control_in, ramp_in, wrap_in,
};

/// A block's corners as the port writes them: at most one per frame, so a
/// buffer the block's length never overflows.
pub(crate) struct Corners<'a> {
    buf: &'a mut [u32],
    len: usize,
}

impl<'a> Corners<'a> {
    /// Writes into `buf`, at least as long as the block.
    pub(crate) fn new(buf: &'a mut [u32]) -> Self {
        Self { buf, len: 0 }
    }

    /// A corner at block offset `i`, at or after the last one.
    #[inline]
    fn mark(&mut self, i: usize) {
        // A block offset is below the block's length, at most `MaxBlock::MAX`
        // (`u32::MAX` frames), so it fits.
        let i = u32::try_from(i).expect("a block offset is below MaxBlock::MAX, a u32");
        if self.len == 0 || self.buf[self.len - 1] != i {
            self.buf[self.len] = i;
            self.len += 1;
        }
    }

    /// How many were written.
    pub(crate) fn len(&self) -> usize {
        self.len
    }
}

/// A curve segment's timing, as a source's running state keeps it (see
/// [`ParamSegment`](tutti_graph_node::ParamSegment)).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Curve {
    /// Its place along itself at its event's frame, and its length.
    pub(crate) timing: SegmentTiming,
}

/// One event source's ramp: its value, and the move it is on — a
/// [`ParamRamp`](tutti_graph_node::ParamRamp) along its shape from the value it had, or
/// a curve segment between its own endpoints. The move is the unit's `f64`
/// quantity throughout; a value crosses to the lane's float once, where it is
/// written (`lane::cross`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Ramp {
    value: f64,
    from: f64,
    target: f64,
    /// A ramp's length, in frames.
    len: u32,
    /// A ramp's shape.
    shape: Law,
    /// Frames done: a ramp's steps taken, a segment's frames since its
    /// event's.
    done: u32,
    active: bool,
    /// `Some` while the move is a curve segment.
    curve: Option<Curve>,
    /// Whether the source has sent its first event: from then on its value
    /// replaces the port's base.
    started: bool,
    /// Frames after its event the move arrives on.
    arrive: u32,
    /// The param it moves, set by [`render_ramps`]: a circular one takes the
    /// short arc.
    param: Option<UnitParam>,
}

impl Ramp {
    /// Whether a segment of `piece` and `curve` on this frame continues the
    /// move in flight: the same piece, bit for bit, arriving on the same
    /// frame (or both at rest on it).
    fn continues(&self, piece: Piece, curve: Curve) -> bool {
        let bits = |from: f64, to: f64, law: Law| (from.to_bits(), to.to_bits(), law);
        if !self.started
            || self.curve.is_none()
            || bits(self.from, self.target, self.shape) != bits(piece.from, piece.to, piece.law)
        {
            return false;
        }
        let arrive = curve.timing.arrival();
        if self.active {
            self.arrive.checked_sub(self.done) == Some(arrive)
        } else {
            arrive == 0
        }
    }

    /// Start a ramp to `target` along `shape` over `len` frames from this
    /// frame on, from the value the last frame had. A second ramp on the
    /// same frame replaces the first, from the same value.
    fn start(&mut self, target: f64, len: usize, shape: Law) {
        self.from = self.value;
        self.target = target;
        self.len = u32::try_from(len).unwrap_or(u32::MAX);
        self.shape = shape;
        self.done = 0;
        self.active = true;
        self.curve = None;
        self.started = true;
        self.arrive = self.len.saturating_sub(1);
    }

    /// Start a curve segment from this frame on: its own endpoints, so the
    /// value it interrupts is not read. A second event on the same frame
    /// replaces it.
    fn start_segment(&mut self, piece: Piece, curve: Curve) {
        self.from = piece.from;
        self.target = piece.to;
        self.shape = piece.law;
        self.len = 0;
        self.done = 0;
        self.active = true;
        self.curve = Some(curve);
        self.started = true;
        self.arrive = curve.timing.arrival();
    }

    /// The move's value at progress `t`: along the short arc for a circular
    /// param.
    #[inline]
    fn at(&self, t: Normalized) -> f64 {
        Piece::new(self.from, self.target)
            .law(self.shape)
            .value(self.param, t)
    }

    /// The value at this frame, after any move started on it. A ramp: its
    /// shape at `done / len` (`done` counting this frame), the target from
    /// its last step (a zero-length ramp reaches it on its first frame). A segment: its shape at its
    /// progress this frame, the target once it has arrived.
    #[inline]
    fn step(&mut self) -> f64 {
        if self.active {
            if let Some(c) = self.curve {
                // `segment_value`'s arithmetic, stepped: arrived, it holds
                // the target as a finished ramp does.
                match c.timing.progress(self.done) {
                    Some(t) => {
                        self.value = self.at(t);
                    }
                    None => {
                        self.value = self.target;
                        self.active = false;
                    }
                }
                self.done = self.done.saturating_add(1);
            } else {
                self.done += 1;
                self.value = if self.done >= self.len {
                    self.active = false;
                    self.target
                } else {
                    // `done < len`, so `t` is in `(0, 1)`, where
                    // `Linear` evaluates to `t` itself.
                    let t = Normalized::progress(
                        Samples::new(self.done as usize),
                        Samples::new(self.len as usize),
                    );
                    self.at(t)
                };
            }
        }
        self.value
    }
}

/// Whether `event` moves `param`: a ramp or curve segment addressed to it.
fn speaks_for(event: &ParamEvent, param: UnitAddr) -> bool {
    let want = ParamAddr::unit(param);
    match event.kind {
        ParamKind::Ramp(r) => r.addr() == want,
        ParamKind::Segment(s) => s.is_for(want),
        // A native port is summed and clamped by the graph: its cell is the
        // base.
        ParamKind::Offset(_) | ParamKind::Release(_) | ParamKind::Range(..) => false,
    }
}

/// Render one event source's values for a block into `out`: the ramps and
/// curve segments its events for `param` start, frame by frame, and
/// `base(i)` on each frame before its first event ever. A first ramp starts
/// from `base` at its own frame, whether or not a segment came before it
/// on that frame.
pub(crate) fn render_ramps(
    ramp: &mut Ramp,
    events: &[ParamEvent],
    param: UnitAddr,
    out: &mut [f64],
    base: impl Fn(usize) -> f64,
    corners: &mut Corners<'_>,
) {
    let want = ParamAddr::unit(param);
    ramp.param = Some(param.param);
    let mut next = events.iter().peekable();
    for (i, o) in out.iter_mut().enumerate() {
        // A re-send of a piece already at rest arrives again on its own
        // frame, which is no corner.
        let mut at_rest = false;
        while let Some(e) = next.next_if(|e| e.offset.index() <= i) {
            match e.kind {
                ParamKind::Ramp(r) if r.addr() == want => {
                    if !ramp.started {
                        ramp.value = base(i);
                    }
                    ramp.start(r.raw_target(), r.duration().get(), r.shape());
                    corners.mark(i);
                }
                ParamKind::Segment(s) if s.is_for(want) => {
                    // A segment never reads the value it interrupts, but a
                    // ramp that replaces it on this frame does: a first one
                    // starts from the base, as it would alone.
                    if !ramp.started {
                        ramp.value = base(i);
                    }
                    let curve = Curve { timing: s.timing() };
                    // A re-send of the piece in flight is no corner; the
                    // port still takes it, as it always has.
                    let continues = ramp.continues(s.piece(), curve);
                    at_rest = continues && !ramp.active;
                    ramp.start_segment(s.piece(), curve);
                    if !continues {
                        corners.mark(i);
                    }
                }
                // Another param's: a port re-sends nothing.
                ParamKind::Ramp(_) | ParamKind::Segment(_) => {}
                // An offset, a release or a range moves no base, so it
                // starts no piece and marks no corner.
                ParamKind::Offset(_) | ParamKind::Release(_) | ParamKind::Range(..) => {}
            }
        }
        *o = if ramp.started {
            let moving = ramp.active;
            let v = ramp.step();
            if moving && !ramp.active && !at_rest {
                // It arrived on this frame and holds its end from here.
                corners.mark(i);
            }
            v
        } else {
            base(i)
        };
    }
}

/// One declared param port's running state, kept with its unit across
/// blocks and plans.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PortState {
    /// The event source it last ran with (`None`: none).
    source: Option<EventOutputPort>,
    /// Whether the last block delivered frames from a source or a declick.
    modulated: bool,
    /// What the port's [`EffectiveCell`] reads, as far as this state knows.
    /// A state starts `Unknown`: the cell is the key's, and a unit placed
    /// without a crossfade replaced a state that may have left it `Driven`.
    shown: Shown,
    /// The last frame delivered.
    last: f64,
    /// Where the declick fades from; meaningful while `progress` runs.
    hold: f64,
    /// The declick's progress; idle when none runs.
    progress: Progress,
    /// Its event source's ramp: the source's own, so it is reset when the
    /// source changes and kept otherwise.
    ramp: Ramp,
    /// Its base, as the graph smooths it.
    smooth: Smooth,
}

/// What a port state knows of its [`EffectiveCell`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shown {
    /// Not written by this state yet: its first block stores either way.
    Unknown,
    Idle,
    Driven,
}

impl PortState {
    /// Whether the port is undriven with nothing running: no source, no frames
    /// last block, no declick.
    fn at_rest(&self) -> bool {
        self.source.is_none() && !self.modulated && !self.progress.running()
    }

    /// A port that has not run.
    fn new() -> Self {
        Self {
            source: None,
            modulated: false,
            shown: Shown::Unknown,
            last: 0.0,
            hold: 0.0,
            progress: Progress::default(),
            ramp: Ramp::default(),
            smooth: Smooth::new(),
        }
    }
}

/// A port's base as the graph smooths it: the value on the last frame
/// delivered, and the linear ramp from there to the base's value now, run over
/// [`Prepare::declick`](tutti_graph_node::Prepare) frames across blocks, so its length
/// does not depend on the block size. A base that moves mid-ramp starts a new
/// ramp from the last frame delivered.
#[derive(Clone, Copy, Debug)]
struct Smooth {
    /// Where the ramp started, and what it ends on.
    from: f64,
    to: f64,
    /// The value on the last frame delivered; `to` once the ramp is done.
    last: f64,
    /// The ramp's progress; idle when none runs.
    progress: Progress,
    /// Whether `last` is a value delivered, not yet seeded: the first base
    /// lands whole.
    seeded: bool,
}

impl Smooth {
    fn new() -> Self {
        Self {
            from: 0.0,
            to: 0.0,
            last: 0.0,
            progress: Progress::default(),
            seeded: false,
        }
    }

    /// A block begins with the base at `base`: it lands whole when `whole`
    /// (a port that lands whole, a unit's first block, a port leaving its
    /// source), when nothing was seeded, and when it is not finite; it
    /// starts a ramp from the last frame when it moved.
    fn begin(&mut self, base: f64, whole: bool, declick: Samples) -> BaseLine {
        if whole || !self.seeded || !base.is_finite() {
            *self = Self {
                from: base,
                to: base,
                last: base,
                progress: Progress::default(),
                seeded: true,
            };
        } else if base.to_bits() != self.to.to_bits() {
            self.from = self.last;
            self.to = base;
            self.progress.restart(declick);
        }
        BaseLine {
            from: self.from,
            to: self.to,
            done: self.progress.done(declick),
            len: declick,
            idle: self.last,
        }
    }

    /// A lane's block of `frames` frames at `base`: it moves over the block
    /// from where the last block left it (when that block delivered), and
    /// the next block starts from `base`.
    fn lane(&mut self, delivered: bool, base: f64, frames: usize) -> BaseLine {
        let line = BaseLine {
            from: if delivered { self.last } else { base },
            to: base,
            done: Samples::ZERO,
            len: Samples::new(frames),
            idle: base,
        };
        self.last = base;
        line
    }

    /// Whether the base is seeded, at rest on `base`: this block changes
    /// nothing.
    fn holds(&self, base: f64) -> bool {
        self.seeded && !self.progress.running() && base.to_bits() == self.to.to_bits()
    }

    /// Whether a ramp has frames left to run.
    fn running(&self) -> bool {
        self.progress.running()
    }

    /// The block has run its `frames` frames of `line`.
    fn end(&mut self, line: BaseLine, param: UnitParam, frames: usize, declick: Samples) {
        if self.progress.running() {
            self.last = line.at(param, frames - 1);
            self.progress.advance(Samples::new(frames), declick);
        } else {
            self.last = self.to;
        }
    }
}

/// A base's frames over one block: frame `i` of a linear ramp from `from` to
/// `to` of `len` frames, of which `done` have run before the block, landing
/// exactly on `to` on its last frame and holding it. A circular param takes
/// the short arc.
#[derive(Clone, Copy, Debug)]
struct BaseLine {
    from: f64,
    to: f64,
    done: Samples,
    len: Samples,
    /// The value the port reads undriven now: where it fades from when a
    /// source connects.
    idle: f64,
}

impl BaseLine {
    #[inline]
    fn at(self, param: UnitParam, i: usize) -> f64 {
        ramp_in(
            Some(param),
            self.from,
            self.to,
            self.done + Samples::new(i),
            self.len,
        )
    }
}

/// What a unit keeps for its declared param ports: their state and the
/// buffer their per-frame values are written into. Built on the control side
/// with the unit's commit, so the audio thread never allocates one.
#[derive(Debug)]
pub(crate) struct ParamState<F: Float> {
    ports: Vec<PortState>,
    /// What the ports delivered this block.
    delivered: PortFrames<F>,
    /// Whether any port delivered frames this block, is mid-declick, or has
    /// yet to run: a unit for which this is false and whose op lists no
    /// driven port skips the whole step, if every port lands whole.
    busy: bool,
    /// Where the unit is in its blocks: its first takes every port's source
    /// without a declick (see the module docs), and steps every port.
    run: Run,
    /// Whether a port the graph smooths has stepped: the unit steps its
    /// params every block, to see their bases move.
    smooths: bool,
    /// Each port's live range reader, in port order (see [`ParamRanges`]);
    /// empty for a unit with no declared params and for one whose ports are
    /// unbounded.
    ranges: Vec<ParamRangeReader>,
    /// Each port's delivered-value cell, in port order; empty where `ranges`
    /// is.
    lanes: Vec<EffectiveCell>,
}

/// Where a [`ParamState`] is in its blocks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Run {
    /// No block begun.
    New,
    /// The unit's first block: every port runs, and takes its source with
    /// nothing to fade from.
    First,
    /// Every later block.
    Later,
}

/// What a port delivered this block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Delivery {
    /// Nothing: the node reads the base.
    Base,
    /// Its base's ramp ([`ParamInput::Smoothing`]).
    Smoothing,
    /// A source or a declick's frames ([`ParamInput::Frames`]).
    Driven,
}

/// The per-frame values the declared ports delivered this block, and the
/// corners of their ramps: `max` slots a port. A port's frames are read only
/// when its step delivered them.
#[derive(Debug)]
struct PortFrames<F: Float> {
    /// The values, in the unit's own width.
    scratch: Vec<f64>,
    /// `scratch` in the graph's float, narrowed once per block for each port
    /// that delivered.
    narrow: Vec<F>,
    /// Each port's corners this block, `max` slots a port: at most one a
    /// frame, so a port's slots never run out.
    corners: Vec<u32>,
    /// How many of each port's corner slots this block wrote.
    corner_count: [usize; MAX_PARAM_PORTS],
    max: usize,
    /// Per port: what this block's step delivered.
    framed: [Delivery; MAX_PARAM_PORTS],
}

impl<F: Float> PortFrames<F> {
    /// Room for `ports` ports at blocks of up to `max` frames. Allocates.
    fn new(ports: usize, max: usize) -> Self {
        Self {
            scratch: vec![0.0; ports * max],
            narrow: vec![F::ZERO; ports * max],
            corners: vec![0; ports * max],
            corner_count: [0; MAX_PARAM_PORTS],
            max,
            framed: [Delivery::Base; MAX_PARAM_PORTS],
        }
    }

    /// Start a block: no port delivered frames.
    fn begin(&mut self) {
        self.framed = [Delivery::Base; MAX_PARAM_PORTS];
        self.corner_count = [0; MAX_PARAM_PORTS];
    }

    /// Port `k`'s values in the graph's float, once its block is final.
    fn narrowed(&self, k: usize, frames: usize) -> Option<&[F]> {
        (self.framed[k] != Delivery::Base)
            .then(|| &self.narrow[k * self.max..k * self.max + frames])
    }

    /// Narrows port `k`'s `frames` values (of `param`), once, after they are
    /// final. A circular param is wrapped again after the narrowing, which can
    /// round a value just under the seam onto it.
    fn narrow_port(&mut self, k: usize, frames: usize, param: UnitParam) {
        let at = k * self.max;
        let values = self.narrow[at..at + frames]
            .iter_mut()
            .zip(&self.scratch[at..at + frames]);
        for (n, &v) in values {
            *n = wrap_in(param, control_in(v));
        }
    }

    /// What each of `ports` ports reads this block.
    fn inputs(&self, ports: usize, frames: usize) -> [ParamInput<'_, F>; MAX_PARAM_PORTS] {
        let mut out = [ParamInput::Base; MAX_PARAM_PORTS];
        for (k, o) in out.iter_mut().enumerate().take(ports) {
            let at = k * self.max;
            let (values, narrow) = (
                &self.scratch[at..at + frames],
                &self.narrow[at..at + frames],
            );
            match self.framed[k] {
                Delivery::Base => {}
                Delivery::Smoothing => *o = ParamInput::Smoothing { values, narrow },
                Delivery::Driven => {
                    *o = ParamInput::Frames {
                        values,
                        narrow,
                        corners: &self.corners[at..at + self.corner_count[k]],
                    };
                }
            }
        }
        out
    }
}

impl<F: Float> Default for ParamState<F> {
    fn default() -> Self {
        Self {
            ports: Vec::new(),
            delivered: PortFrames::new(0, 0),
            busy: false,
            run: Run::New,
            smooths: false,
            ranges: Vec::new(),
            lanes: Vec::new(),
        }
    }
}

impl<F: Float> ParamState<F> {
    /// State for `ports` declared params at blocks of up to `max` frames,
    /// clamping to `ranges` (a reader per port; none: unbounded) and
    /// delivering each lane's last frame to `lanes` (a cell per port; none:
    /// nowhere). Allocates nothing when `ports` is 0.
    pub(crate) fn new(
        ports: usize,
        max: usize,
        ranges: Vec<ParamRangeReader>,
        lanes: Vec<EffectiveCell>,
    ) -> Self {
        if ports == 0 {
            return Self::default();
        }
        Self {
            ports: vec![PortState::new(); ports],
            delivered: PortFrames::new(ports, max),
            // Its first block runs the step whatever the plan says, to
            // seed each port (see `Run::First`).
            busy: true,
            run: Run::New,
            smooths: false,
            ranges,
            lanes,
        }
    }

    /// Whether the step must run although the plan drives nothing here:
    /// a declick to base after a disconnect, or a port that has not run yet.
    /// After the step, whether any port delivered frames this block.
    #[inline]
    pub(crate) fn busy(&self) -> bool {
        self.busy
    }

    /// Whether a port of the unit has its base smoothed by the graph, which
    /// is read every block ([`node_port`](Self::node_port)).
    #[inline]
    pub(crate) fn smooths(&self) -> bool {
        self.smooths
    }

    /// State for **one** port at blocks of up to `max` frames, clamping to
    /// `ranges`: an edge gain's lane, which runs the
    /// param port's step on its own.
    pub(crate) fn lane(max: usize, ranges: &ParamRanges) -> Self {
        Self::new(1, max, ranges.readers(), ranges.lanes())
    }

    /// Reads no lane from the cells: for a state that is dropped while its
    /// ports may still read `Driven`. Audio side, wait-free.
    pub(crate) fn release_lanes(&mut self) {
        for (st, lane) in self.ports.iter_mut().zip(&self.lanes) {
            if st.shown != Shown::Idle {
                lane.release();
                st.shown = Shown::Idle;
            }
        }
    }

    /// The lane has run a block undriven: its first block under a source is
    /// a connection to a running port, not a first block.
    pub(crate) fn resume(&mut self) {
        self.run = Run::Later;
    }

    /// A new node takes the key's state over (a replace): every base lands
    /// whole on its next block, as a unit's first does, since the state's
    /// last frame belongs to the node it replaces.
    pub(crate) fn reseat(&mut self) {
        for st in &mut self.ports {
            st.smooth = Smooth::new();
        }
    }

    /// Whether the state can serve blocks of up to `max` frames.
    pub(crate) fn fits(&self, max: usize) -> bool {
        self.delivered.max >= max
    }

    /// Port `k`'s values this block in the graph's float, after
    /// [`port`](Self::port): `None` when it reads its base.
    #[inline]
    pub(crate) fn narrowed(&self, k: usize, frames: usize) -> Option<&[F]> {
        self.delivered.narrowed(k, frames)
    }

    /// What each port reads this block, after [`port`](Self::port).
    pub(crate) fn inputs(&self, frames: usize) -> [ParamInput<'_, F>; MAX_PARAM_PORTS] {
        self.delivered.inputs(self.ports.len(), frames)
    }

    /// How many params it keeps state for.
    pub(crate) fn port_count(&self) -> usize {
        self.ports.len()
    }

    /// Start a block: no port delivers frames until [`port`](Self::port)
    /// says so.
    #[inline]
    pub(crate) fn begin(&mut self) {
        // Only a port that delivered last block left anything to clear.
        if self.busy {
            self.delivered.begin();
            self.busy = false;
        }
        self.run = match self.run {
            Run::New => Run::First,
            Run::First | Run::Later => Run::Later,
        };
    }

    /// Whether port `k`, which lands whole and is undriven this block, has
    /// nothing to do: its step would change no state and deliver nothing.
    /// Never in the unit's first block. A port is not at rest while its last
    /// source still stands (it changes this block), while a declick runs, or
    /// while its last block delivered (the lane is released on the block
    /// after). A port the graph smooths is never at rest: its base is read
    /// every block to see it move.
    #[inline]
    pub(crate) fn at_rest(&self, k: usize, whole: bool) -> bool {
        whole && self.run != Run::First && self.ports[k].at_rest()
    }

    /// A node that cannot say its base is never driven or smoothed: it reads
    /// its own control. No state to carry.
    fn unsaid(&mut self, k: usize) {
        let st = &mut self.ports[k];
        if st.shown != Shown::Idle
            && let Some(lane) = self.lanes.get(k)
        {
            lane.release();
        }
        *st = PortState::new();
        st.shown = Shown::Idle;
    }

    /// Run the fused step for a lane's one port over one block: its event
    /// source this plan and the source's sorted events (`None` when nothing
    /// drives it), and its base `base`, which moves over the block from where
    /// the last block left it ([`deliver`](Self::deliver)).
    pub(crate) fn port(
        &mut self,
        k: usize,
        param: UnitAddr,
        frames: usize,
        declick: Samples,
        m: Option<(EventOutputPort, &[ParamEvent])>,
        base: Option<f64>,
    ) {
        let Some(b1) = base else {
            self.unsaid(k);
            return;
        };
        let st = &mut self.ports[k];
        let line = st.smooth.lane(st.modulated, b1, frames);
        self.deliver(k, param, frames, declick, m, line);
    }

    /// Run the fused step for a node's declared port `k` (param `param`) over
    /// one block: its event source this plan and the source's sorted events
    /// (`None` when nothing drives it), and its base (`None` for a node that
    /// cannot say, which then reads its own control, undriven).
    ///
    /// The base is smoothed here, on the port, and nowhere else: a base that
    /// moved ramps linearly from the last frame delivered to its value over
    /// `declick` frames ([`Smooth`]), delivered as [`ParamInput::Smoothing`]
    /// while it runs. The port lands whole, with no ramp, when `whole` (the
    /// node's [`ParamPorts::whole`](tutti_graph_node::ParamPorts::whole)), on the unit's first block, and
    /// while it leaves a source: the source's declick alone carries that.
    /// With a source, the ramp is what the port reads before the source's
    /// first event.
    #[inline]
    pub(crate) fn node_port(
        &mut self,
        k: usize,
        param: UnitAddr,
        frames: usize,
        declick: Samples,
        m: Option<(EventOutputPort, &[ParamEvent])>,
        base: Option<f64>,
        whole: bool,
    ) {
        let Some(b1) = base else {
            self.unsaid(k);
            return;
        };
        let st = &self.ports[k];
        // The common block: nothing drives it, nothing runs, the base held.
        if m.is_none()
            && self.run != Run::First
            && st.shown == Shown::Idle
            && st.at_rest()
            && st.smooth.holds(b1)
        {
            return;
        }
        self.step_port(k, param, frames, declick, m, b1, whole);
    }

    /// [`node_port`](Self::node_port) for a port with something to do.
    #[inline(never)]
    fn step_port(
        &mut self,
        k: usize,
        param: UnitAddr,
        frames: usize,
        declick: Samples,
        m: Option<(EventOutputPort, &[ParamEvent])>,
        b1: f64,
        whole: bool,
    ) {
        self.smooths |= !whole;
        let first = self.run == Run::First;
        let st = &mut self.ports[k];
        let leaving = m.is_none() && (st.source.is_some() || st.progress.running());
        let line = st.smooth.begin(b1, whole || first || leaving, declick);
        let driven = self.deliver(k, param, frames, declick, m, line);
        if !driven && self.ports[k].smooth.running() {
            let PortFrames {
                scratch,
                max,
                framed,
                ..
            } = &mut self.delivered;
            for (i, o) in scratch[k * *max..k * *max + frames].iter_mut().enumerate() {
                *o = line.at(param.param, i);
            }
            framed[k] = Delivery::Smoothing;
            self.delivered.narrow_port(k, frames, param.param);
            self.busy = true;
        }
        self.ports[k].smooth.end(line, param.param, frames, declick);
    }

    /// The step both kinds of port share: the port's source (or the declick
    /// off it), its range and its [`EffectiveCell`], with `line` the base
    /// the port reads before its source's first event and while it fades to
    /// no source (`line.idle`: the value it reads undriven now). A circular
    /// param's frames jump by 360 across the seam (see the module docs): a
    /// consumer smooths on the arc, not on the frames. A change of source
    /// fades over `declick` frames ([`Prepare::declick`](tutti_graph_node::Prepare)).
    /// The value is held to the port's live range as it stands at this
    /// block's start ([`ParamRanges`]): clamped, or for a circular param
    /// wrapped (and held to its arc).
    ///
    /// Whether the port delivered [`Delivery::Driven`] frames.
    fn deliver(
        &mut self,
        k: usize,
        param: UnitAddr,
        frames: usize,
        declick: Samples,
        m: Option<(EventOutputPort, &[ParamEvent])>,
        line: BaseLine,
    ) -> bool {
        let st = &mut self.ports[k];
        let source = m.map(|(from, _)| from);
        if self.run == Run::First {
            // The unit's first block: nothing to fade from (module docs).
            st.source = source;
        } else if source != st.source {
            // The source changed: fade from where the port was, and start
            // the new source's ramp at rest.
            st.hold = if st.modulated { st.last } else { line.idle };
            st.progress.restart(declick);
            st.source = source;
            st.ramp = Ramp::default();
        }
        let fading = st.progress.running();
        // A source with nothing to say is not a source: until its first event
        // for this param, outside a declick, the port reads its base.
        let silent = !st.ramp.started
            && m.is_none_or(|(_, events)| !events.iter().any(|e| speaks_for(e, param)));
        if (source.is_none() || silent) && !fading {
            if st.shown != Shown::Idle
                && let Some(lane) = self.lanes.get(k)
            {
                lane.release();
                st.shown = Shown::Idle;
            }
            st.modulated = false;
            return false;
        }
        let PortFrames {
            scratch,
            corners: corner_slots,
            corner_count,
            max: slot,
            framed,
            ..
        } = &mut self.delivered;
        let out = &mut scratch[k * *slot..k * *slot + frames];
        // The live range, read once per block: a move lands on the next
        // block, and the stored base and the source's ramp are never
        // rewritten, so a range that widens again releases the value to where
        // they put it.
        let view = self
            .ranges
            .get_mut(k)
            .map_or(RangeView::unbounded(param.param), ParamRangeReader::load);
        match m {
            Some((_, events)) => {
                let mut corners = Corners::new(&mut corner_slots[k * *slot..(k + 1) * *slot]);
                render_ramps(
                    &mut st.ramp,
                    events,
                    param,
                    out,
                    |i| line.at(param.param, i),
                    &mut corners,
                );
                corner_count[k] = corners.len();
                view.constrain_lane(out);
            }
            None => {
                for (i, o) in out.iter_mut().enumerate() {
                    *o = line.at(param.param, i);
                }
            }
        }
        if fading {
            let circular = view.is_circular();
            for (i, o) in out.iter_mut().enumerate() {
                let j = st.progress.done(declick) + Samples::new(i);
                if j >= declick {
                    break;
                }
                let (out, inn) = declick_gains::<f64>(j, declick);
                *o = if circular {
                    // A crossfade of two bearings would sweep through the
                    // mean; the fade turns the short arc by the incoming gain.
                    wrap_in(
                        param.param,
                        st.hold + arc_in(param.param, st.hold, *o) * inn,
                    )
                } else {
                    st.hold * out + *o * inn
                };
            }
            st.progress.advance(Samples::new(frames), declick);
        }
        st.last = out[frames - 1];
        st.modulated = true;
        // One store a block, only while the port is driven or fading: the
        // lane's last frame, unless it is not finite, which is never latched
        // (the read then answers the base).
        if let Some(lane) = self.lanes.get(k) {
            let last = st.last;
            if last.is_finite() {
                lane.deliver(last, st.shown != Shown::Driven);
                st.shown = Shown::Driven;
            } else if st.shown != Shown::Idle {
                lane.release();
                st.shown = Shown::Idle;
            }
        }
        framed[k] = Delivery::Driven;
        self.delivered.narrow_port(k, frames, param.param);
        self.busy = true;
        true
    }
}

impl<F: Float> Drop for ParamState<F> {
    /// A unit's param state is freed on the control side: a retired unit's
    /// comes back in its commit box (`Commit::spare_params`). One that
    /// allocated nothing (no declared params) may go anywhere.
    fn drop(&mut self) {
        if !self.ports.is_empty() {
            RtScope::check_outside("a unit's param state");
        }
    }
}

#[cfg(test)]
mod tests;
