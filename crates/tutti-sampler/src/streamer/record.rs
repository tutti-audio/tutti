//! One open stream on the streamer's side: a [`Record`] in a [`Streams`]
//! table, and the pure [`step`] that decides what a command does to the table.
//!
//! `Drop for Record` is the one place a stream ends: the region (the ring's
//! writer and decoder), the pin on the cache and the fork's record all go in
//! the step that removes the record, so "link gone but region kept" cannot be
//! written. The record also holds the stream's [`StatusCell`]: what the
//! control side reads of it is written here, the level (`Opening`, `Live`,
//! `Ended`) and a decode fault by the refill, and `StreamerGone` and the close
//! by the drop.
//!
//! Work on one record runs under [`Record::contained`]: a panic faults that
//! stream and no other.
//!
//! [`step`] is the VoiceAllocator mould: no thread, no clock, no file, no channel. A
//! command arrives as a [`Cmd`], the table changes, and what the driver has to
//! do about it comes back as [`Effect`]s. What touches a file (building the
//! record of an open, capturing a loop) is the driver's, before and after.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use super::cache::StreamPin;
use super::cells::Cells;
use super::command::StreamId;
use super::control_cell::ControlCell;
use super::decode::panic_message;
use super::io::refill::Refilled;
use super::prefetch::RegionOut;
use super::status::{Served, StatusCell, StreamFailure};
use crate::Loop;
use crate::voice::PlayDirection;
use tutti_rt::{Exclusive, Reader, RingFloat};
use tutti_units::{SampleRate, Samples, SrcRatio};

/// Where a stream is in its life. A closed stream has no record, so there is
/// no `Closing`: the step that closes it removes the record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Phase {
    /// Built and in the table, not yet answered to its caller: nothing about
    /// it is refilled and only a close reaches it. Within one handler call,
    /// in production; a step table holds it as long as it likes.
    Opening,
    /// Answered (the reader is on its way to the caller): refilled, and
    /// commands apply.
    Live,
}

/// One open stream: everything the streamer holds for it.
///
/// Dropping it ends the stream (module docs).
pub(crate) struct Record<F: RingFloat> {
    phase: Phase,
    /// The ring's writer, the decoder and the resident wave.
    pub(super) out: RegionOut<F>,
    /// The stream's scalar cells, shared with its voice: the streamer reads
    /// speed and stretch from them to size a fill, and writes the conversion
    /// ratio.
    pub(super) cells: Arc<Cells>,
    /// The file's own rate: what the conversion ratio is derived from.
    file_rate: SampleRate,
    /// The file's length in frames, as the stream found it: what a loop's end
    /// is clamped to, as every tier clamps it (`LoopSpan::new`).
    pub(super) file_frames: Samples,
    /// Keeps the streamed wave pinned in the cache for exactly the stream's
    /// life, so a fully-buffered (hence cold) stream is never evicted
    /// mid-read.
    _pin: StreamPin,
    /// What the control side reads of this stream ([`StreamHandle::status`](crate::StreamHandle::status)).
    status: Arc<StatusCell>,
    /// How full the ring was at the last refill, as a fraction of its
    /// capacity: what the loop asks whether the stream is healthy by. A ring
    /// occupancy, not audio, so no sample format or unit applies.
    fill: f64,
    /// Its work panicked: faulted, and removed at the end of the cycle
    /// ([`Streams::reap`]).
    dead: bool,
    /// The loop the control side asks for, lent on each cycle. `Exclusive`
    /// keeps the streamer `Sync` (a reader is `Send`, not `Sync`): only the
    /// streamer's thread reaches it.
    looping: Exclusive<Reader<Option<Loop>>>,
    /// The cells those readers lend from, which the control side publishes to:
    /// kept until the record joins the table, where the streamer's collector
    /// adopts them ([`Adopt`](tutti_rt::Adopt)).
    asked: (ControlCell<Option<Loop>>, ControlCell<PlayDirection>),
    /// The loop the stream was last asked for, so a cycle applies a request
    /// once, when it changes. A stream starts asked for no loop, the value its
    /// cell opens holding.
    asked_loop: Option<Loop>,
    /// The direction the control side asks for, held as the loop is.
    direction: Exclusive<Reader<PlayDirection>>,
    /// The direction the stream was last asked for: forwards, the value its
    /// cell opens holding.
    asked_direction: PlayDirection,
}

impl<F: RingFloat> std::fmt::Debug for Record<F> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Record")
            .field("id", &self.id())
            .field("phase", &self.phase)
            .finish_non_exhaustive()
    }
}

/// What the control side publishes to for this stream: the ring's control (the
/// streamer is its publisher) and the loop and direction asked for. Adopted
/// once, where the record joins the table: every cell is built with the stream.
impl<F: RingFloat> tutti_rt::Adopt for Record<F> {
    fn adopt(&self, collector: &mut tutti_rt::Collector) {
        self.out.ring().control_cell().adopt(collector);
        self.asked.0.adopt(collector);
        self.asked.1.adopt(collector);
    }
}

impl<F: RingFloat> Record<F> {
    pub(super) fn new(
        out: RegionOut<F>,
        cells: Arc<Cells>,
        file_rate: SampleRate,
        file_frames: Samples,
        pin: StreamPin,
        status: Arc<StatusCell>,
        looping: &ControlCell<Option<Loop>>,
        direction: &ControlCell<PlayDirection>,
    ) -> Self {
        Self {
            phase: Phase::Opening,
            out,
            cells,
            file_rate,
            file_frames,
            _pin: pin,
            status,
            fill: 0.0,
            dead: false,
            looping: Exclusive::new(looping.reader()),
            asked: (looping.clone(), direction.clone()),
            asked_loop: None,
            direction: Exclusive::new(direction.reader()),
            asked_direction: PlayDirection::Forward,
        }
    }

    /// The loop the control side now asks for, when it differs from the one
    /// last asked. A stream starts asked for no loop.
    pub(super) fn loop_asked(&mut self) -> Option<Option<Loop>> {
        let ask = *self.looping.get_mut().lend();
        (ask != self.asked_loop).then(|| {
            self.asked_loop = ask;
            ask
        })
    }

    /// The direction the control side now asks for, when it differs from the
    /// one last asked. A stream starts asked for forwards.
    pub(super) fn direction_asked(&mut self) -> Option<PlayDirection> {
        let ask = *self.direction.get_mut().lend();
        (ask != self.asked_direction).then(|| {
            self.asked_direction = ask;
            ask
        })
    }

    /// Runs `work` on this stream under `catch_unwind`. A panic is this stream's
    /// fault, not the streamer's: the stream is faulted
    /// ([`StreamFailure::Panicked`]) and marked for removal, and `None` comes
    /// back; every other stream goes on.
    pub(super) fn contained<R>(&mut self, work: impl FnOnce(&mut Self) -> R) -> Option<R> {
        match catch_unwind(AssertUnwindSafe(|| work(self))) {
            Ok(done) => Some(done),
            Err(payload) => {
                tracing::error!(
                    "{}: the streamer's work panicked ({}); this stream is faulted, the others go on",
                    self.id(),
                    panic_message(payload.as_ref())
                );
                self.status.fault(StreamFailure::Panicked);
                self.dead = true;
                None
            }
        }
    }

    /// Publishes where a refill left the stream: a failed read is a decode
    /// fault (it stays); the file's end in the ring is `Ended`; a primed ring
    /// is `Live`. A ring not yet primed leaves the status as it was, so a
    /// stream is `Opening` until its first primed refill and `Live` after it.
    pub(super) fn settle(&mut self, refilled: &Refilled) {
        self.fill = refilled.fill;
        if !refilled.read_ok {
            self.status.fault(StreamFailure::Decode);
        }
        let ended = self
            .out
            .content()
            .current
            .end()
            .is_some_and(|end| self.out.window().1 >= end);
        if ended {
            self.status.set(Served::Ended);
        } else if refilled.primed {
            self.status.set(Served::Live);
        }
    }

    pub(super) fn id(&self) -> StreamId {
        self.out.region_id()
    }

    #[cfg(test)]
    pub(super) fn phase(&self) -> Phase {
        self.phase
    }

    /// Whether the refill follows this stream's reader.
    pub(super) fn is_live(&self) -> bool {
        self.phase == Phase::Live && !self.dead
    }

    /// How full the ring was at the last refill (0 before the first).
    pub(super) fn fill(&self) -> f64 {
        self.fill
    }

    /// Derives the conversion ratio against `session`: the file's rate over the
    /// session's. The streamer is the ratio's one writer, when the stream opens
    /// and when the session rate moves.
    pub(super) fn rerate(&self, session: SampleRate) {
        self.cells
            .set_src_ratio(SrcRatio::for_rates(self.file_rate, session));
    }
}

/// The stream is over the moment its record goes, so a voice on a ring the
/// streamer no longer feeds forks to silence as it plays live (the status says
/// it is closed), and a handle that outlives the streamer reads
/// `Faulted(StreamerGone)` (a fault already there stays). This is also how a
/// panic that escapes the per-stream containment tells every stream: it drops
/// the whole table.
impl<F: RingFloat> Drop for Record<F> {
    fn drop(&mut self) {
        self.status.fault(StreamFailure::StreamerGone);
        self.status.close();
    }
}

/// A command as the pure step sees it: data, with the file work already done.
pub(super) enum Cmd<F: RingFloat> {
    /// A stream the driver has built, in [`Phase::Opening`].
    Open(Box<Record<F>>),
    /// The open's reader reached its caller: the stream is [`Phase::Live`].
    Opened(StreamId),
    /// End the stream.
    Close(StreamId),
}

/// What the driver does after a step. Nothing here is the table's own change:
/// that has happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Effect {
    /// The stream went live (an open's reader was delivered).
    Live(StreamId),
    /// The stream's record is gone, and its region with it.
    Freed(StreamId),
}

/// Every open stream, one [`Record`] each, found by id.
///
/// A `Vec`, not a map: the parallel refill hands each worker a disjoint
/// `&mut Record` (`par_iter_mut` needs `Send`, not `Sync`), a session has tens
/// of streams, and a command finds its stream by a scan of ids that are
/// minted once and never reused.
pub(super) struct Streams<F: RingFloat> {
    records: Vec<Record<F>>,
    /// What the last step asked of the driver.
    effects: Vec<Effect>,
    /// Adopts each stream's cells (its ring's control and the loop and direction
    /// asked for) where its record joins the table, and frees what their
    /// publishes retired once no block or cycle lends it ([`tick`](Self::tick)):
    /// the streamer's cycle is the tick. Last, so it drops after the records,
    /// whose readers it outlives; a voice's reader and the stream's handle, which
    /// the session drops before the streamer, are gone by then, and a cell
    /// either still held goes back to being freed by its last handle, on the
    /// control side.
    collector: tutti_rt::Exclusive<tutti_rt::Collector>,
}

impl<F: RingFloat> Streams<F> {
    pub(super) fn new() -> Self {
        Self {
            records: Vec::new(),
            effects: Vec::with_capacity(2),
            collector: tutti_rt::Exclusive::new(tutti_rt::Collector::new()),
        }
    }

    pub(super) fn len(&self) -> usize {
        self.records.len()
    }

    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    fn position(&self, id: StreamId) -> Option<usize> {
        self.records.iter().position(|r| r.id() == id)
    }

    #[cfg(test)]
    pub(super) fn get(&self, id: StreamId) -> Option<&Record<F>> {
        self.records.iter().find(|r| r.id() == id)
    }

    pub(super) fn get_mut(&mut self, id: StreamId) -> Option<&mut Record<F>> {
        self.records.iter_mut().find(|r| r.id() == id)
    }

    pub(super) fn records(&self) -> &[Record<F>] {
        &self.records
    }

    pub(super) fn records_mut(&mut self) -> &mut [Record<F>] {
        &mut self.records
    }

    /// Frees every stream's retired cells, whether or not this cycle publishes
    /// one. A lock and a length check per ring when nothing is retired.
    pub(super) fn tick(&mut self) {
        let _ = self.collector.get_mut().tick();
    }

    /// Removes every stream whose work panicked: dropping its record frees its
    /// region, and its fault (already published) is what its handle reads.
    pub(super) fn reap(&mut self) {
        self.records.retain(|record| !record.dead);
    }

    /// Re-derives every stream's conversion ratio against `session`.
    pub(super) fn rerate(&self, session: SampleRate) {
        self.records
            .iter()
            .for_each(|record| record.rerate(session));
    }
}

/// Applies `cmd` to `streams` and says what the driver does about it.
///
/// A command for a stream the table does not hold changes nothing and asks
/// for nothing: commands race the streams they name, and an id is minted once
/// and never reused, so a late command cannot reach another stream.
pub(super) fn step<F: RingFloat>(streams: &mut Streams<F>, cmd: Cmd<F>) -> &[Effect] {
    streams.effects.clear();
    match cmd {
        Cmd::Open(record) => {
            // Minted once: a duplicate never happens, and is dropped (and
            // freed) rather than shadowing the stream already held.
            if streams.position(record.id()).is_none() {
                tutti_rt::Adopt::adopt(&*record, streams.collector.get_mut());
                streams.records.push(*record);
            }
        }
        Cmd::Opened(id) => {
            if let Some(record) = streams.get_mut(id)
                && record.phase == Phase::Opening
            {
                record.phase = Phase::Live;
                streams.effects.push(Effect::Live(id));
            }
        }
        Cmd::Close(id) => {
            if let Some(at) = streams.position(id) {
                // Dropping the record is the free.
                streams.records.swap_remove(at);
                streams.effects.push(Effect::Freed(id));
            }
        }
    }
    &streams.effects
}

#[cfg(test)]
pub(super) mod tests;
