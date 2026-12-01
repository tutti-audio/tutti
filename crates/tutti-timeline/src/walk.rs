//! The tempo walk: a [`FrameClock`] that follows a
//! [`TempoMap`] that changes tempo, as one pure function of the map, the
//! grid, the rate and the frame.
//!
//! The live [`TransportClock`](super::clock::TransportClock) and the
//! [`OfflineTimeline`](super::OfflineTimeline) both call it, so a live render
//! and an offline one of the same map cannot disagree. A constant map never
//! reaches it: the clocks run their own closed form, untouched, and a
//! constant-tempo render is what it always was, bit for bit.
//!
//! The walk keeps two numbers: `frame`, the map frame the playhead is on, and
//! `phase`, how far the clock's exact position sits before that frame. Both are
//! set where the clock's beat is placed (a seek or a loop wrap: `frame` is
//! `frame_at_or_after` of the exact beat) and `frame` moves with the clock. The
//! beat is the clock's, derived in closed form from the segment the walk
//! starts; a cell boundary seats it at the map's beat `phase` before the
//! boundary frame, so the fraction of a frame a wrap carries is never dropped
//! and a loop's passes add up to the map's exact period. At each cell boundary
//! ([`CELL_GRID`] frames, and where a point of the map starts) it asks
//! `TempoView::chord_cell` for the cell's tempo and, when that differs from the clock's,
//! starts a segment on the map's beat. A step cell carries its segment's tempo
//! to the bit, so a step interior never restarts; there is no hysteresis here
//! (a map is an immutable value, and a tempo that moved by an ulp moved on
//! purpose).

use tutti_graph::{Offset, TransportChanges, TransportPosition};
use tutti_music::{FRAME_TOLERANCE, FrameClock, LoopRange};
use tutti_tempo::{CellGrid, TempoMap, TempoView};
use tutti_units::{Beat, Frame, Samples, Seconds};

/// The one cell grid: a cell is at most this many frames, whatever the block
/// length (one engine constant, never per block).
pub(crate) const CELL_GRID: CellGrid = CellGrid::of(128);

/// The tempo changes inside a block, found ahead of the render
/// ([`TransportAudio::tempo_ahead`](super::TransportAudio::tempo_ahead)).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct UpcomingTempo {
    /// The changes that fit, in time order (none at offset 0).
    pub changes: TransportChanges,
    /// Where the block must end because the next change does not fit: the
    /// frame it would start on. The change is the next block's first.
    pub limit: Option<usize>,
}

impl UpcomingTempo {
    /// No change, and the block runs whole.
    pub const NONE: Self = Self {
        changes: TransportChanges::NONE,
        limit: None,
    };
}

/// Where a clock is on a map's timeline. `Copy`, so a look ahead walks a copy.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct TempoWalk {
    /// The map frame the playhead is on. Negative before beat 0 (a count-in),
    /// where the first point's tempo holds.
    frame: i64,
    /// The time from the clock's exact position up to `frame`'s: below a frame,
    /// and zero when the clock is on the frame or before beat 0.
    phase: Seconds,
}

impl TempoWalk {
    /// Seek `clock` to the exact `beat` and take the map's tempo there.
    pub(crate) fn seek(&mut self, map: &TempoMap, clock: &mut FrameClock, beat: Beat) {
        clock.seat(beat);
        self.sync_tempo(map, clock);
    }

    /// Find `clock`'s current beat on `map`'s timeline and take the tempo in
    /// force there, leaving the clock's beat as it is: after a seek, a loop
    /// wrap, a rate change or a map swap. `true` when the tempo moved.
    ///
    /// The playhead snaps to the map's frame grid: the next cell boundary seats
    /// the clock on the map's beat there.
    pub(crate) fn sync_tempo(&mut self, map: &TempoMap, clock: &mut FrameClock) -> bool {
        self.place(map, clock, false)
    }

    /// [`sync_tempo`](Self::sync_tempo), and with `carry` the clock's distance
    /// before its frame is kept as the `phase`, so the playhead stays on its
    /// exact position: a loop wrap, whose overshoot is a fraction of a frame.
    fn place(&mut self, map: &TempoMap, clock: &mut FrameClock, carry: bool) -> bool {
        let rate = clock.sample_rate();
        let beat = clock.beat();
        let mut view = map.view(rate);
        (self.frame, self.phase) = if beat.get() < 0.0 {
            (view.frames_between(Beat::new(0.0), beat), Seconds::ZERO)
        } else {
            let frame = view.frame_at_or_after(beat);
            let to_frame = Seconds::new(frame.get() as f64 / rate.get()) - view.seconds_at(beat);
            let on_frame = !carry || to_frame.get() * rate.get() < FRAME_TOLERANCE;
            (
                frame.get() as i64,
                if on_frame { Seconds::ZERO } else { to_frame },
            )
        };
        self.sync(&mut view, clock, true)
    }

    /// Take the tempo of the cell the playhead is on. `exact`: the clock's beat
    /// was just placed and stays; otherwise the playhead is on a cell's first
    /// frame and the segment starts on the map's beat there.
    fn sync(&mut self, view: &mut TempoView, clock: &mut FrameClock, exact: bool) -> bool {
        let (tempo, beat) = match u64::try_from(self.frame) {
            Ok(f) => {
                let cell = view.chord_cell(Frame::new(f), CELL_GRID);
                let beat = if self.phase == Seconds::ZERO {
                    cell.beat
                } else {
                    let at = Seconds::new(f as f64 / view.rate().get());
                    view.beat_at_seconds(at - self.phase)
                };
                (cell.tempo, Some(beat))
            }
            Err(_) => (view.map().tempo_at(Beat::new(0.0)), None),
        };
        if tempo == clock.tempo() {
            return false;
        }
        if let (false, Some(beat)) = (exact, beat) {
            clock.seat(beat);
        }
        clock.set_tempo(tempo);
        true
    }

    /// Frames from the playhead to the end of its cell (at least 1).
    fn frames_to_edge(&mut self, view: &mut TempoView) -> usize {
        match u64::try_from(self.frame) {
            Ok(f) => {
                let cell = view.chord_cell(Frame::new(f), CELL_GRID);
                (cell.end.get() - f).max(1) as usize
            }
            Err(_) => self.frame.unsigned_abs() as usize,
        }
    }

    /// Advance `clock` `frames` forward, wrapping at `looping`, and following the
    /// map's tempo cell by cell. With `stop`, return right after the first
    /// frame the tempo changed on (the clock standing on it); otherwise advance
    /// all `frames`. Returns the frames advanced and whether the tempo changed.
    pub(crate) fn advance(
        &mut self,
        map: &TempoMap,
        clock: &mut FrameClock,
        frames: usize,
        looping: Option<LoopRange>,
        stop: bool,
    ) -> (usize, bool) {
        let mut view = map.view(clock.sample_rate());
        let (mut advanced, mut changed) = (0, false);
        while advanced < frames {
            let edge = self.frames_to_edge(&mut view);
            let chunk = (frames - advanced).min(edge);
            match clock.advance_to_wrap(Samples::new(chunk), looping) {
                Some(wrapped) => {
                    let w = wrapped.get();
                    advanced += w;
                    self.frame += w as i64;
                    // A wrap lands a fraction of a frame past the loop start: the
                    // walk carries it.
                    changed |= self.place(map, clock, true);
                }
                None => {
                    advanced += chunk;
                    self.frame += chunk as i64;
                    if chunk == edge {
                        changed |= self.sync(&mut view, clock, false);
                    }
                }
            }
            if changed && stop {
                break;
            }
        }
        (advanced, changed)
    }

    /// The tempo changes inside the next `frames` of a rolling `clock`, at most
    /// `cap` of them. `transport` builds the transport from the clock after a
    /// change. Walks a copy, with the code [`advance`](Self::advance) runs for real, so
    /// a render that rolls to a change's offset finds the same change there.
    pub(crate) fn ahead(
        &self,
        map: &TempoMap,
        clock: &FrameClock,
        frames: usize,
        looping: Option<LoopRange>,
        cap: usize,
        transport: impl Fn(&FrameClock) -> TransportPosition,
    ) -> UpcomingTempo {
        let (mut walk, mut clock) = (*self, *clock);
        let mut out = UpcomingTempo::NONE;
        let mut at = 0;
        while at < frames {
            let (advanced, changed) = walk.advance(map, &mut clock, frames - at, looping, true);
            at += advanced;
            if !changed || at >= frames {
                break;
            }
            if out.changes.len() >= cap {
                out.limit = Some(at);
                break;
            }
            let offset =
                Offset::new(Samples::new(at), Samples::new(frames)).expect("inside the block");
            let _ = out.changes.push(offset, transport(&clock));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tutti_tempo::{TempoPoint, Transition};
    use tutti_units::{Bpm, SampleRate};

    /// The wrap frame of a looped ramp stays within a frame of `n` times the
    /// exact period: the loop over beats 2 to 4 of a ramp from 97 to 120 BPM
    /// takes `P = seconds_at(4) - seconds_at(2)` seconds, a non-whole number of
    /// frames, and the `k`-th wrap, played from beat 0, lands on the first frame at or after
    /// `seconds_at(4) + (k - 1) P`.
    #[test]
    fn the_wrap_frame_of_a_looped_ramp_stays_within_a_frame_of_n_periods() {
        let rate = SampleRate::SR_48K;
        let point = |beat: f64, bpm: f64, transition| TempoPoint {
            beat: Beat::new(beat),
            tempo: Bpm::of(bpm),
            transition,
        };
        let map = TempoMap::new([
            point(0.0, 97.0, Transition::RampTime { end: None }),
            point(8.0, 120.0, Transition::Step),
        ])
        .expect("a map");
        let region = LoopRange::new(Beat::new(2.0), Beat::new(4.0)).expect("a loop");
        let mut view = map.view(rate);
        let period =
            (view.seconds_at(region.end()) - view.seconds_at(region.start())).get() * rate.get();
        assert!(
            (0.1..0.9).contains(&period.fract()),
            "the period {period} must carry a fraction of a frame"
        );

        let mut clock = FrameClock::new(Beat::new(0.0), Bpm::of(97.0), rate);
        let mut walk = TempoWalk::default();
        walk.seek(&map, &mut clock, Beat::new(0.0));
        let first = view.seconds_at(region.end()).get() * rate.get();
        let (mut at, mut wraps) = (0_u64, 0_u64);
        while wraps < 8 {
            let before = clock.beat();
            walk.advance(&map, &mut clock, 1, Some(region), false);
            at += 1;
            if clock.beat() < before {
                wraps += 1;
                let exact = first + (wraps - 1) as f64 * period;
                let drift = at as f64 - exact;
                assert!(
                    (0.0..=1.0).contains(&drift),
                    "wrap {wraps} fell on frame {at}, exact {exact}"
                );
            }
        }
    }
}
