//! Logging from the audio thread: [`RtRecord`], what a node writes through
//! [`Io::log`](tutti_graph_node::Io::log), and the rings the executor moves it into.
//!
//! The audio thread never calls a logger: a subscriber may allocate, lock or
//! write to a file. A node hands `Io::log` a fixed-size record; the
//! participant that ran the node moves its records into a ring of its own
//! after the node's `process` returns, and a control-side reader formats and
//! emits them ([`RtLogReaders`]). Counts stay the API
//! (`Counter<Losses>`, `Counter<Faults>`); the log is diagnostics, and
//! nothing reads it back.
//!
//! # Slots, rings and the gate
//!
//! Each pool participant owns a [`LogSlots`] (four records) and a ring (256
//! records, newest dropped and counted when full). Both belong to the
//! executor, sized when it is built and in
//! [`Executor::set_pool`](crate::Executor::set_pool). After the node's
//! `process` the participant moves its slots into its ring and clears them.
//!
//! The level gate is one [`LogFilter`] (the most verbose level per target)
//! the control side stores through [`RtLogReaders::drain`]; the executor loads it once per
//! block, and a call below its target's level returns at once. A new
//! executor's gate is off.

use std::sync::Arc;

use tutti_graph_node::{LogFilter, LogSlots, NodeKey, RtRecord};
use tutti_rt::{
    AtomicCell, ClaimTable, Counter, CounterWriter, Mutex, Overflow, RingReader, RingWriter,
    counter, ring,
};
use tutti_units::Frame;

/// Records one participant's ring holds.
pub(crate) const RING_CAPACITY: usize = 256;

/// Where the control side stores the [`LogFilter`] an executor loads. A
/// clone shares the cell.
#[derive(Clone, Debug)]
pub(crate) struct LogGate(Arc<AtomicCell<LogFilter>>);

impl LogGate {
    fn off() -> Self {
        Self(Arc::new(AtomicCell::new(LogFilter::OFF)))
    }

    /// Stores `filter`: the executor reads it at the start of its next block.
    pub(crate) fn set(&self, filter: LogFilter) {
        self.0.store(filter);
    }

    /// The filter last stored.
    pub(crate) fn get(&self) -> LogFilter {
        self.0.load()
    }
}

/// Where a participant's flushed records go, and the slot losses it counts.
pub(crate) struct LogSink {
    ring: RingWriter<RtRecord>,
    lost: CounterWriter<u64>,
}

impl LogSink {
    /// Moves `slots` into the ring as records of `source` in the block that
    /// starts at `block`, and counts the records the slots lost.
    #[inline]
    pub(crate) fn flush(&mut self, slots: &LogSlots, source: NodeKey, block: Frame) {
        let lost = slots.drain(source, block, |record| {
            // A full ring counts the record itself (`Overflow::DropNewest`).
            let _ = self.ring.push(record);
        });
        self.count_lost(lost);
    }

    /// Drops what `slots` hold, counting the records already lost first.
    #[inline]
    pub(crate) fn discard(&mut self, slots: &LogSlots) {
        let lost = slots.drain(NodeKey(0), Frame::new(0), drop);
        self.count_lost(lost);
    }

    fn count_lost(&mut self, lost: u64) {
        if lost != 0 {
            self.lost.add(lost);
        }
    }
}

/// One participant's slots and sink.
pub(crate) struct LogLane {
    pub(crate) slots: LogSlots,
    pub(crate) sink: LogSink,
}

impl LogLane {
    /// A lane and the reader of its ring.
    fn new() -> (Self, RtLogReader) {
        let (writer, reader) = ring(RING_CAPACITY, Overflow::DropNewest);
        let (lost, slots_lost) = counter();
        (
            Self {
                slots: LogSlots::new(),
                sink: LogSink { ring: writer, lost },
            },
            RtLogReader {
                ring: reader,
                slots_lost,
            },
        )
    }
}

/// The control side of one participant's ring: what it holds, and what was
/// lost on the way (a full ring, or a fifth record in one node call).
#[derive(Debug)]
pub(crate) struct RtLogReader {
    ring: RingReader<RtRecord>,
    slots_lost: Counter<u64>,
}

impl RtLogReader {
    /// The oldest record not yet taken.
    pub(crate) fn pop(&mut self) -> Option<RtRecord> {
        self.ring.pop()
    }

    /// Whether nothing is waiting.
    #[must_use]
    pub(crate) fn is_empty(&self) -> bool {
        self.ring.is_empty()
    }

    /// Whether the executor that wrote this ring no longer holds it: what is
    /// queued is all there will be.
    #[must_use]
    pub(crate) fn is_disconnected(&self) -> bool {
        self.ring.is_disconnected()
    }

    /// Records lost since the ring was built: refused by a full ring, plus
    /// those past a node call's fourth.
    #[must_use]
    pub(crate) fn lost(&self) -> u64 {
        self.ring.lost() + self.slots_lost.get()
    }
}

/// The control side of an executor's log, kept for as long as the executor
/// lives: it outlives every plan swap and is dropped on the control side
/// with it. It names no logging crate: [`drain`](Self::drain) hands each
/// record to a closure, and the session turns it into whatever its
/// subscriber takes.
///
/// Each sizing of the executor (its build, each
/// [`set_pool`](crate::Executor::set_pool)) makes new rings;
/// [`adopt`](Self::adopt) takes the new readers and reads out the old ones
/// before it drops them, so a record in flight is delivered by the next
/// drain, never freed unread. A clone is the same registry.
///
/// Control thread only: the audio thread never reaches it.
#[derive(Clone, Debug)]
pub struct RtLogReaders(Arc<Mutex<Registry>>);

#[derive(Debug)]
struct Registry {
    gate: LogGate,
    readers: Vec<RtLogReader>,
    /// Records read out of readers that were dropped since the last drain.
    held: Vec<RtRecord>,
    /// Losses of the readers dropped so far.
    retired_lost: u64,
    /// The total the last drain reported.
    seen_lost: u64,
    /// The records of one drain, merged.
    merged: Vec<RtRecord>,
}

impl Registry {
    fn total_lost(&self) -> u64 {
        self.retired_lost + self.readers.iter().map(RtLogReader::lost).sum::<u64>()
    }
}

impl RtLogReaders {
    /// The registry of `exec`'s rings, which it takes the readers of.
    ///
    /// Control thread; allocates.
    #[must_use]
    pub fn new<F: tutti_buffers::Float>(exec: &mut crate::Executor<F>) -> Self {
        let registry = Self(Arc::new(Mutex::new(Registry {
            gate: exec.log_gate(),
            readers: Vec::new(),
            held: Vec::new(),
            retired_lost: 0,
            seen_lost: 0,
            merged: Vec::new(),
        })));
        registry.adopt(exec);
        registry
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Registry> {
        self.0.lock()
    }

    /// Takes the readers `exec` built since the last call (after a
    /// [`set_pool`](crate::Executor::set_pool)). The readers it replaces are read
    /// out first: what they hold is delivered by the next
    /// [`drain`](Self::drain), and their losses stay counted. Does nothing
    /// when the executor was not resized.
    ///
    /// Control thread, with the executor not rendering; allocates.
    pub fn adopt<F: tutti_buffers::Float>(&self, exec: &mut crate::Executor<F>) {
        let fresh = exec.take_log_readers();
        if fresh.is_empty() {
            return;
        }
        let mut registry = self.lock();
        let Registry {
            readers,
            held,
            retired_lost,
            ..
        } = &mut *registry;
        for mut old in readers.drain(..) {
            while let Some(record) = old.pop() {
                held.push(record);
            }
            *retired_lost += old.lost();
        }
        *readers = fresh;
    }

    /// Stores `filter` where the executor loads it (the most verbose level
    /// per target the caller will emit; it applies from the executor's next
    /// block), then hands every record the rings hold to `each`, merged by
    /// frame across rings (no order is stated within one frame). Returns how
    /// many records were lost since the last call: refused by a full ring,
    /// or past a node call's fourth.
    ///
    /// Control thread; allocates the merge buffer when it grows.
    pub fn drain(&self, filter: LogFilter, mut each: impl FnMut(&RtRecord)) -> u64 {
        let mut registry = self.lock();
        registry.gate.set(filter);
        let mut merged = std::mem::take(&mut registry.merged);
        merged.clear();
        merged.append(&mut registry.held);
        for reader in &mut registry.readers {
            while let Some(record) = reader.pop() {
                merged.push(record);
            }
        }
        // A ring whose executor sizing replaced it, once read out.
        let mut gone = 0;
        registry.readers.retain(|r| {
            let done = r.is_disconnected() && r.is_empty();
            gone += if done { r.lost() } else { 0 };
            !done
        });
        registry.retired_lost += gone;
        merged.sort_by_key(RtRecord::frame);
        for record in &merged {
            each(record);
        }
        let total = registry.total_lost();
        let rise = total.saturating_sub(registry.seen_lost);
        registry.seen_lost = total;
        registry.merged = merged;
        rise
    }
}

/// An executor's logging state: a lane per participant, the claim table the
/// parallel path claims them through, the gate, and the readers of the
/// current rings not yet taken by the control side.
pub(crate) struct Logs {
    pub(crate) lanes: Vec<LogLane>,
    pub(crate) claims: ClaimTable,
    gate: LogGate,
    fresh: Vec<RtLogReader>,
}

impl Logs {
    /// For `participants` (one with no pool). Allocates.
    pub(crate) fn new(participants: usize) -> Self {
        let mut logs = Self {
            lanes: Vec::new(),
            claims: ClaimTable::new(0),
            gate: LogGate::off(),
            fresh: Vec::new(),
        };
        logs.size(participants);
        logs
    }

    /// Replaces the lanes with `participants` new ones. The old rings'
    /// readers not yet taken stay in the hand-off, so what they hold is
    /// still read. Control side; allocates.
    pub(crate) fn size(&mut self, participants: usize) {
        let n = participants.max(1);
        self.lanes = (0..n)
            .map(|_| {
                let (lane, reader) = LogLane::new();
                self.fresh.push(reader);
                lane
            })
            .collect();
        self.claims = ClaimTable::new(n);
    }

    /// Loads the gate once for the block: every lane's slots take it.
    #[inline]
    pub(crate) fn begin_block(&mut self) {
        let filter = self.gate.get();
        for lane in &mut self.lanes {
            // What a node left when it panicked mid-call belongs to no one:
            // the losses are counted, the records dropped.
            lane.sink.discard(&lane.slots);
            lane.slots.begin_block(filter);
        }
    }

    pub(crate) fn gate(&self) -> &LogGate {
        &self.gate
    }

    pub(crate) fn take_readers(&mut self) -> Vec<RtLogReader> {
        std::mem::take(&mut self.fresh)
    }
}

impl std::fmt::Debug for Logs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Logs")
            .field("lanes", &self.lanes.len())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tutti_buffers::MaxBlock;
    use tutti_graph_node::{
        ConstantTag, InPlaceTag, Io, Mask, Offset, RtLevel, RtValue, SilenceTag,
    };
    use tutti_units::Samples;

    const ALL: LogFilter = LogFilter::new(Some(RtLevel::Trace), Some(RtLevel::Trace));

    #[test]
    fn a_new_block_drops_what_a_panicked_node_left_and_keeps_its_counted_losses() {
        let mut logs = Logs::new(1);
        logs.gate().set(ALL);
        logs.begin_block();
        {
            // Five distinct records in one node call: the fifth is lost.
            let io = Io::<f32>::new(
                MaxBlock::of(Samples::new(1)),
                1,
                &[],
                &mut [],
                Mask::<SilenceTag>::NONE,
                Mask::<ConstantTag>::NONE,
                Mask::<InPlaceTag>::NONE,
                &[],
                &mut [],
            )
            .log_into(&logs.lanes[0].slots);
            for v in 0..5 {
                io.log(
                    RtLevel::Warn,
                    "x",
                    Offset::ZERO,
                    &[("channel", RtValue::I64(v))],
                );
            }
        }
        // The node panicked here: nothing flushed. The next block begins.
        logs.begin_block();
        let lane = &mut logs.lanes[0];
        assert_eq!(
            lane.slots
                .drain(NodeKey(1), Frame::new(0), |_| unreachable!()),
            0,
            "nothing is left to flush under the next node"
        );
        let mut readers = logs.take_readers();
        assert_eq!(
            readers[0].lost(),
            1,
            "the fifth record's loss was counted first"
        );
        assert!(readers[0].pop().is_none());
    }
}
