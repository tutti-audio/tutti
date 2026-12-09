//! Curve segments ([`ParamSegment`]) on a hosted plugin's event input, as
//! the parameter points a plugin takes.
//!
//! CLAP and VST3 parameter changes (and VST2's, through the same queue) are
//! point values: the plugin holds each until the next. A segment is a move
//! over many frames, possibly many chunks, so the node keeps the segments in
//! flight here and sends points along each until it arrives (a ramp with a
//! duration is followed as the segment it makes from the parameter's
//! current value, `param_input`):
//!
//! - its value on its event frame (a grid point when the play clock's count
//!   there is a multiple of 32, a corner otherwise);
//! - its value on every frame in flight whose play clock count is a
//!   multiple of 32 (a grid point, dropped first past the queue's room);
//! - its value on each chunk's last frame while it is in flight (the
//!   formats hold the last point to the chunk's end);
//! - its end value on the frame it arrives ([`ParamSegment::arrives_after`]),
//!   after which it is dropped: the plugin holds the end value exactly.
//!
//! The grid is the play clock's, not the chunk's, so
//! what a plugin hears does not depend on the chunk except at the chunk's
//! last frame. A control lane's pieces run from one grid frame (or corner)
//! to the next, so a lane's segment never has a grid frame inside it: it
//! reaches the plugin as its start, the chunk edge and nothing else. A
//! shaped segment scheduled by hand is held at most 32 frames between
//! points, as the lane's grid holds. The queue's room (`param_delivery::points_for`,
//! `ceil(chunk / 32) + 1 + 256`) holds a lane's
//! grid, the chunk edge and 256 corners; past it grid points are dropped
//! before corners, counted (`ParamDeliveryStats::grid_points_dropped`).
//!
//! A later ramp or segment for the same parameter interrupts it on its
//! frame, as in a graph param port.
//!
//! **Base and offset.** A parameter has two parts in flight: the base (a ramp
//! or segment) and the offset ([`ParamKind::Offset`](tutti_graph_node::ParamKind::Offset)).
//! Each is followed as above; a point on a frame of either (its start, a
//! grid frame, the chunk's last frame, an arrival) carries the value both
//! have on that frame, which the delivery sums and holds to the range
//! (`Slot::sum`, placed by `ParamDelivery::moved`). A part that arrived is held by the
//! delivery at its end value.
//!
//! **Bounds, and what happens past them.**
//!
//! - **Segments in flight:** one slot per parameter address, holding its base
//!   and its offset (a later segment of the same part replaces it), as many slots as the node has
//!   parameter slots (`ParamDelivery::room`: the plugin's parameter count,
//!   read at load, and some spare), allocated by
//!   [`prepare`](SegmentPoints::prepare) on the control thread. A segment
//!   is tracked only on an address with a parameter slot, so they cannot
//!   run out; were they to, the segment is sent **as a ramp: its end value
//!   at once, on its event frame**, so the parameter never holds its start
//!   value. On the audio thread nothing allocates.
//! - **Parameters per chunk:** none beyond the plugin's own. A chunk has a
//!   queue for every parameter (`ParamDelivery`, sized at bind), so a point
//!   for a tracked segment always has a queue; a segment on an address the
//!   node has no slot for is refused at its start and counted
//!   (`ParamDeliveryStats::points_dropped`). Points pass through the node's
//!   changes-only filter like any other: a flat stretch sends nothing.
//!
//! A re-prepare or a reset drops every segment in flight.

use tutti_graph_node::ParamSegment;
use tutti_rt::CappedVec;
use tutti_units::Samples;

use super::param_delivery::ParamDelivery;
#[cfg(test)]
use tutti_plugin_types::fake::at_frame;
use tutti_units::ParamId;

/// Segment slots the unit tests prepare: a figure past any they fill.
#[cfg(test)]
const MAX_SEGMENTS: usize = 1024;

/// One of the two parts of a parameter's delivered value a segment moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part {
    /// The level the sender stands on.
    Base,
    /// What the sender adds to it ([`ParamKind::Offset`](tutti_graph_node::ParamKind::Offset)).
    Offset,
}

/// One segment in flight.
#[derive(Clone, Copy, Debug)]
struct Run {
    segment: ParamSegment,
    /// The node's absolute frame of the segment's event.
    start: u64,
    /// The absolute frame it arrives on, if it does.
    end: Option<u64>,
}

impl Run {
    /// `segment` starting on absolute frame `frame`.
    fn new(segment: ParamSegment, frame: u64) -> Self {
        Self {
            segment,
            start: frame,
            end: Some(frame + segment.arrives_after().get() as u64),
        }
    }

    /// The segment's value on absolute frame `frame`.
    fn value_at(&self, frame: u64) -> Option<f64> {
        let j = frame.checked_sub(self.start)?;
        Some(
            self.segment
                .raw_value_after(Samples::new(usize::try_from(j).unwrap_or(usize::MAX))),
        )
    }
}

/// The segments in flight on one parameter: its base and its offset.
#[derive(Clone, Copy, Debug)]
struct Track {
    address: ParamId,
    base: Option<Run>,
    offset: Option<Run>,
    /// The first absolute frame not yet considered for a point.
    next: u64,
}

impl Track {
    fn run(&self, part: Part) -> Option<&Run> {
        match part {
            Part::Base => self.base.as_ref(),
            Part::Offset => self.offset.as_ref(),
        }
    }

    fn run_mut(&mut self, part: Part) -> &mut Option<Run> {
        match part {
            Part::Base => &mut self.base,
            Part::Offset => &mut self.offset,
        }
    }

    fn is_empty(&self) -> bool {
        self.base.is_none() && self.offset.is_none()
    }

    /// Whether a segment of the track arrives on `frame`.
    fn arrives_on(&self, frame: u64) -> bool {
        [self.base, self.offset]
            .into_iter()
            .flatten()
            .any(|r| r.end == Some(frame))
    }

    /// The point on absolute frame `frame` (chunk frame `at`): the value
    /// each segment in flight has there, then what has arrived is done: the
    /// plugin holds its end value. The union of the two parts' frames is the
    /// frames this is called on.
    fn point(
        &mut self,
        changes: &mut ParamDelivery,
        chunk: Samples,
        frame: u64,
        at: usize,
        grid: bool,
    ) {
        let value = |r: Option<Run>| r.and_then(|r| r.value_at(frame));
        let Some(at) = changes.chunk_offset(at, chunk) else {
            return;
        };
        match (value(self.base), value(self.offset)) {
            (Some(base), Some(offset)) => {
                changes.base_and_offset(self.address, at, base, offset, grid);
            }
            (Some(base), None) if grid => {
                changes.grid_point(self.address, at, base);
            }
            (Some(base), None) => {
                changes.point(self.address, at, base);
            }
            (None, Some(offset)) => {
                changes.offset(self.address, at, offset);
            }
            (None, None) => {}
        }
        for part in [Part::Base, Part::Offset] {
            let run = self.run_mut(part);
            if run.is_some_and(|r| r.end.is_some_and(|e| e <= frame)) {
                *run = None;
            }
        }
    }
}

/// The segments in flight on a plugin node's event input. See the module
/// docs.
#[derive(Debug, Default)]
pub(crate) struct SegmentPoints {
    /// The slots, sized by [`prepare`](Self::prepare); live ones first.
    tracks: CappedVec<Track>,
    /// The current chunk's length: where its last frame is.
    chunk: Samples,
}

impl SegmentPoints {
    /// Size the slots for `slots` parameters and drop any segment in flight. Control
    /// thread: allocates (once; a later call with the same size reuses).
    pub(crate) fn prepare(&mut self, slots: usize) {
        if self.tracks.capacity() == slots {
            self.tracks.clear();
        } else {
            self.tracks = CappedVec::with_capacity(slots);
        }
    }

    /// Drop every segment in flight (a reset). Allocation-free.
    pub(crate) fn clear(&mut self) {
        self.tracks.clear();
    }

    /// A chunk of `chunk` frames begins.
    pub(crate) fn begin(&mut self, chunk: Samples) {
        self.chunk = chunk;
    }

    /// A ramp or segment for `address` lands: the base segment it was on, if
    /// any, stops here.
    pub(super) fn interrupt(&mut self, address: ParamId) {
        self.stop(address, Part::Base);
    }

    /// The hold on `address` ends: the offset segment in
    /// flight stops here.
    pub(super) fn release(&mut self, address: ParamId) {
        self.stop(address, Part::Offset);
    }

    fn stop(&mut self, address: ParamId, part: Part) {
        self.tracks.retain_mut(|t| {
            if t.address == address {
                *t.run_mut(part) = None;
            }
            !t.is_empty()
        });
    }

    /// The value the base segment in flight on `address` gives absolute
    /// frame `frame`, if one is on it there.
    pub(super) fn value_at(&self, address: ParamId, frame: u64) -> Option<f64> {
        let t = self.tracks.iter().find(|t| t.address == address)?;
        t.run(Part::Base)?.value_at(frame)
    }

    /// The base `segment` for `address` begins at absolute frame `frame`,
    /// chunk frame `at`: its first point (a grid point when `grid` and not on
    /// the chunk's last frame: dropped first past the queue's room), and the
    /// segment followed from the next frame on unless it has already arrived.
    /// With no slot free it is sent as a ramp: its end value, now. An address
    /// the delivery has no slot for is refused (counted there).
    pub(super) fn start_base(
        &mut self,
        changes: &mut ParamDelivery,
        address: ParamId,
        segment: ParamSegment,
        frame: u64,
        at: usize,
        grid: bool,
    ) {
        self.start_part(
            changes,
            Part::Base,
            address,
            Run::new(segment, frame),
            at,
            grid,
        );
    }

    /// As [`start_base`](Self::start_base), for the part the delivery adds to
    /// the base.
    pub(super) fn start_offset(
        &mut self,
        changes: &mut ParamDelivery,
        address: ParamId,
        segment: ParamSegment,
        frame: u64,
        at: usize,
        grid: bool,
    ) {
        self.start_part(
            changes,
            Part::Offset,
            address,
            Run::new(segment, frame),
            at,
            grid,
        );
    }

    fn start_part(
        &mut self,
        changes: &mut ParamDelivery,
        part: Part,
        address: ParamId,
        run: Run,
        at: usize,
        grid: bool,
    ) {
        let Run {
            segment,
            start: frame,
            ..
        } = run;
        if !changes.knows(address) {
            return;
        }
        self.stop(address, part);
        let arrives = segment.arrives_after();
        let index = match self.tracks.iter().position(|t| t.address == address) {
            Some(i) => i,
            None => {
                let track = Track {
                    address,
                    base: None,
                    offset: None,
                    next: frame + 1,
                };
                // Past the cap the fallback (module docs), not a refused push.
                if !self.tracks.push(track) {
                    let end = segment.raw_value_after(Samples::new(u32::MAX as usize));
                    if let Some(at) = changes.chunk_offset(at, self.chunk) {
                        match part {
                            Part::Base => changes.point(address, at, end),
                            Part::Offset => changes.offset(address, at, end),
                        };
                    }
                    return;
                }
                self.tracks.len() - 1
            }
        };
        // On the chunk's last frame it is a corner, grid frame or not, as
        // the chunk edge is in `points`: a parameter's last point in a
        // chunk is never the one dropped first, so a full queue still ends
        // the chunk on its latest value. A segment that is a step is a corner.
        let grid = grid && at != self.chunk.get().saturating_sub(1) && arrives != Samples::new(0);
        let track = &mut self.tracks.as_mut_slice()[index];
        *track.run_mut(part) = Some(run);
        track.next = frame + 1;
        track.point(changes, self.chunk, frame, at, grid);
        if track.is_empty() {
            self.tracks.swap_remove(index);
        }
    }

    /// The points the segments in flight put on absolute frames
    /// `from..to`, the first of them at chunk frame `at`. `grid` says
    /// whether an absolute frame's play clock count is a multiple of 32.
    pub(super) fn points(
        &mut self,
        changes: &mut ParamDelivery,
        from: u64,
        to: u64,
        at: usize,
        grid: impl Fn(u64) -> bool,
    ) {
        if from >= to {
            return;
        }
        let chunk = self.chunk;
        let last = chunk.get().saturating_sub(1);
        self.tracks.retain_mut(|t| {
            let mut f = t.next.max(from);
            while f < to {
                let c = at + (f - from) as usize;
                let arrived = t.arrives_on(f);
                // The arrival and the chunk edge are corners: never dropped.
                let on_grid = !arrived && c != last && grid(f);
                if arrived || c == last || on_grid {
                    t.point(changes, chunk, f, c, on_grid);
                    if t.is_empty() {
                        return false;
                    }
                }
                f += 1;
            }
            t.next = to;
            true
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::DeliveryCounters;
    use std::sync::Arc;
    use tutti_graph_node::{Exponent, Law};
    use tutti_plugin_types::ParameterChanges;
    use tutti_units::ParamId;

    const A: ParamId = ParamId::new(7);

    /// A delivery with a slot for each of `ids`, and the spares.
    fn delivery(ids: impl IntoIterator<Item = u32>) -> ParamDelivery {
        ParamDelivery::new(
            ids.into_iter().map(ParamId::new),
            Arc::new(DeliveryCounters::default()),
        )
    }

    /// `(chunk frame, value)` of `address`'s queue in the chunk being filled.
    fn queue(d: &mut ParamDelivery, address: ParamId) -> Vec<(u32, f64)> {
        d.changes()
            .queues
            .iter()
            .find(|q| q.param_id == address)
            .map(|q| {
                q.points
                    .iter()
                    .map(|p| (p.sample_offset.get(), p.value.get()))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// No frame on the play grid (a test about something else).
    fn no_grid(_: u64) -> bool {
        false
    }

    /// The chunk goes, as the bridge takes it: swapped for an empty buffer.
    fn hand_off(d: &mut ParamDelivery) -> ParameterChanges {
        let mut sent = ParameterChanges::reserved_bridged(d.room(), d.points());
        std::mem::swap(d.changes(), &mut sent);
        d.handed_off(true);
        sent
    }

    /// **A segment starting on the chunk's last frame is a corner, grid
    /// frame or not**, so a full queue still ends the chunk on it: one
    /// parameter's queue filled to its room with corners, then a segment
    /// starting on the 64-frame chunk's last frame, which is a play-grid
    /// frame. Its start takes the latest point's place (merged); as a grid
    /// point it would be dropped, and the chunk would end on the value
    /// before it.
    #[test]
    fn a_start_on_the_chunk_s_last_frame_is_a_corner() {
        let seg = ParamSegment::by_id(ParamId::new(7), 0.5, 1.0, Samples::new(100));
        let mut sp = SegmentPoints::default();
        let mut d = delivery([7]);
        sp.prepare(MAX_SEGMENTS);
        let room = d.prepare(64);
        d.begin();
        sp.begin(Samples::new(64));
        // Alternating values to the room, on frames before the last.
        for k in 0..room {
            let v = if k.is_multiple_of(2) { 0.25 } else { 0.75 };
            d.point(A, at_frame((k * 62 / room) as i32), v);
        }
        assert_eq!(queue(&mut d, A).len(), room);
        sp.start_base(&mut d, A, seg, 63, 63, true);
        let first = seg.raw_value_after(Samples::new(0));
        assert_eq!(queue(&mut d, A).last(), Some(&(63, first)));
        assert_eq!(queue(&mut d, A).len(), room);
    }

    /// A segment spanning several chunks sends its start, its value on each
    /// play-grid frame (every 32nd absolute frame here) and each chunk's
    /// last frame while it is in flight, and its end value exactly on the
    /// frame it arrives; nothing else, and nothing after.
    ///
    /// The points between are the play clock's 32-frame grid, which does not
    /// move with the chunk.
    #[test]
    fn a_segment_sends_points_until_it_lands() {
        let seg = ParamSegment::by_id(ParamId::new(7), 0.0, 1.0, Samples::new(150))
            .law(Law::PowerIn(Exponent::of(2.0)));
        let grid = |f: u64| f.is_multiple_of(32);
        let mut sp = SegmentPoints::default();
        let mut d = delivery([7]);
        sp.prepare(MAX_SEGMENTS);
        let chunk = 64;
        let mut chunks = Vec::new();
        for k in 0..4u64 {
            d.begin();
            sp.begin(Samples::new(chunk));
            let base = k * chunk as u64;
            if k == 0 {
                // The event on frame 10.
                sp.points(&mut d, 0, 10, 0, grid);
                sp.start_base(&mut d, A, seg, 10, 10, false);
                sp.points(&mut d, 10, 64, 10, grid);
            } else {
                sp.points(&mut d, base, base + 64, 0, grid);
            }
            chunks.push(queue(&mut d, A));
            hand_off(&mut d);
        }
        let at = |k: u64, c: u32| k as u32 * 64 + c - 10;
        for (k, q) in chunks.iter().enumerate().take(3) {
            for &(c, v) in q {
                let want = seg.raw_value_after(Samples::new(at(k as u64, c) as usize));
                assert_eq!(v, want, "chunk {k}, frame {c}");
            }
        }
        // Chunk 0: the event, grid frame 32, the last frame; chunk 1: grid
        // frames 64 and 96, its last frame; chunk 2: grid frame 128, then
        // the arrival.
        let frames = |k: usize| chunks[k].iter().map(|p| p.0).collect::<Vec<u32>>();
        assert_eq!(frames(0), [10, 32, 63]);
        assert_eq!(frames(1), [0, 32, 63]);
        assert_eq!(frames(2), [0, 31]);
        // It arrives 149 frames after frame 10: frame 159, chunk 2 frame 31.
        assert_eq!(chunks[2].last(), Some(&(31, 1.0)), "lands on its frame");
        assert!(chunks[2].iter().all(|p| p.0 <= 31));
        assert!(chunks[3].is_empty(), "nothing after it arrives");
    }

    /// A later event for the same parameter stops the segment on its frame;
    /// another parameter's segment carries on.
    #[test]
    fn an_interrupting_event_stops_the_segment() {
        let b = ParamId::new(8);
        let seg = ParamSegment::by_id(ParamId::new(7), 0.0, 1.0, Samples::new(500));
        let mut sp = SegmentPoints::default();
        let mut d = delivery([7, 8]);
        sp.prepare(MAX_SEGMENTS);
        d.begin();
        sp.begin(Samples::new(64));
        sp.start_base(&mut d, A, seg, 0, 0, false);
        sp.start_base(&mut d, b, seg, 0, 0, false);
        sp.points(&mut d, 1, 20, 1, no_grid);
        sp.interrupt(A);
        sp.points(&mut d, 20, 64, 20, no_grid);
        assert!(queue(&mut d, A).iter().all(|p| p.0 < 20));
        assert_eq!(queue(&mut d, b).last().map(|p| p.0), Some(63));
    }

    /// **Two hundred segments moving at once each land their end value on
    /// their own arrival frame**, with every point along the way: a chunk
    /// has a queue for every parameter, so none is starved. (This replaces
    /// the 16-queue chunk, past which a starved segment's end value landed
    /// a chunk or more late.)
    #[test]
    fn two_hundred_segments_each_land_on_their_frame() {
        let n = 200u32;
        let addr = |k: u32| ParamId::new(100 + k);
        // Address `k` arrives `400 - k` frames after frame 0.
        let seg = |k: u32| {
            ParamSegment::by_id(addr(k), 0.0, 1.0, Samples::new(401 - k as usize))
                .law(Law::PowerIn(Exponent::of(2.0)))
        };
        let mut sp = SegmentPoints::default();
        let mut d = delivery((0..n).map(|k| 100 + k));
        sp.prepare(d.room());
        let mut landed_at = vec![None; n as usize];
        let mut latest = vec![f64::NAN; n as usize];
        for chunk in 0..8u64 {
            d.begin();
            sp.begin(Samples::new(64));
            let base = chunk * 64;
            if chunk == 0 {
                for k in 0..n {
                    sp.start_base(&mut d, addr(k), seg(k), 0, 0, false);
                }
                sp.points(&mut d, 1, 64, 1, no_grid);
            } else {
                sp.points(&mut d, base, base + 64, 0, no_grid);
            }
            for k in 0..n {
                let points = queue(&mut d, addr(k));
                if chunk == 0 {
                    assert_eq!(
                        points.first().map(|p| p.0),
                        Some(0),
                        "{k} starts on frame 0"
                    );
                }
                for (c, v) in points {
                    let at = base + c as u64;
                    assert_eq!(
                        v,
                        seg(k).raw_value_after(Samples::new(at as usize)),
                        "{k} at {at}"
                    );
                    latest[k as usize] = v;
                    if v == 1.0 && landed_at[k as usize].is_none() {
                        landed_at[k as usize] = Some(at);
                    }
                }
            }
            hand_off(&mut d);
        }
        for k in 0..n {
            assert_eq!(latest[k as usize], 1.0, "address {k} reached its end value");
            let arrival = seg(k).arrives_after().get() as u64;
            assert_eq!(
                landed_at[k as usize],
                Some(arrival),
                "address {k} on its frame"
            );
        }
    }

    /// A segment that finds every slot taken is sent as a ramp: its end
    /// value at once, on its event frame, never its start value held.
    #[test]
    fn a_segment_past_the_slots_is_sent_as_a_ramp() {
        let mut sp = SegmentPoints::default();
        let mut d = delivery([1, 2, 3]);
        sp.prepare(2);
        let seg = |id: u32| ParamSegment::by_id(ParamId::new(id), 0.0, 1.0, Samples::new(500));
        d.begin();
        sp.begin(Samples::new(64));
        for id in [1, 2, 3] {
            sp.start_base(&mut d, ParamId::new(id), seg(id), 5, 5, false);
        }
        assert_eq!(queue(&mut d, ParamId::new(3)), vec![(5, 1.0)]);
        assert!(queue(&mut d, ParamId::new(1))[0].1 < 0.01);
    }
}
