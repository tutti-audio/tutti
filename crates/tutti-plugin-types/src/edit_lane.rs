//! The edits a plugin reports to the host, as one ordered lane: [`edit_lane`].
//!
//! The Processor sends each [`ParamEdit`] the plugin made from its audio
//! thread through an [`EditSink`]; the Controller drains them on the control
//! side with an [`EditDrain`]. It is the direction opposite to the host's
//! writes, which are slots ([`edit_slots`](crate::edit_slots())): a report is an
//! event, and a gesture's `Begin` and `End` must all arrive, in order.
//!
//! One [`tutti_rt::Queue`] carries every edit in the order it was made. Its room
//! is the *change room* the lane is built with plus a *reserve* of
//! `2 * parameters + 16` that only a `Begin` or an `End` may use, so a flood of
//! changes never takes the room a gesture's end needs.
//!
//! - **A change the queue refused** (past the change room) is counted in the
//!   lane's `Counter<Losses>` (`params.edits-lost`) and its value is kept in a
//!   per-parameter cell, newest write wins; the next drain delivers that value
//!   after the queued edits, so the latest value of a parameter always arrives.
//! - **A `Begin` or `End` the queue refused** (the reserve was exhausted too) is
//!   repaired: the sink keeps an open flag per parameter, the drain keeps its
//!   own view of which gestures it has delivered, and a drain that finds the two
//!   differ delivers the `Begin` or `End` that makes them agree. From the first
//!   refusal until the drain takes the repair the sink queues none of that
//!   parameter's gesture edits, so none overtakes the refused one; a repair that
//!   stands for two or more edits ending where the drain stands delivers the
//!   gesture they made whole. Nothing counts it. The repair stands in for the
//!   entry, so one that raced the drain can be followed by the entry itself.
//! - **An id the activation did not declare** is refused at the send
//!   ([`UnknownParam`]) for a change, a begin and an end alike: it is never
//!   queued, parked or counted as lost. The sink tallies it for the block's
//!   [`PluginFault::UndeclaredParam`](crate::PluginFault::UndeclaredParam).
//!
//! The lane is built once per activation from the [`ParamIds`] the slots were
//! built from; the table cannot change while the activation lasts.

use std::sync::Arc;

use tutti_rt::{AtomicCell, Counter, CounterWriter, DirtySet, Queue, counter};
use tutti_units::{Losses, Normalized, ParamId};

use crate::{ParamEdit, ParamIds, UnknownParam};

const BEGIN_TAG: u64 = 1;
const CHANGE_TAG: u64 = 2;
const END_TAG: u64 = 3;
/// Set in a change's tag when it is not to be recorded.
const UNRECORDED: u64 = 0x100;
/// Set in a parked value's bits when the change is not to be recorded: a
/// [`Normalized`] is never negative, so its sign bit is free.
const PARKED_UNRECORDED: u64 = 1 << 63;

fn encode(edit: ParamEdit) -> [u64; 2] {
    let (tag, id, value) = match edit {
        ParamEdit::Begin(id) => (BEGIN_TAG, id, 0),
        ParamEdit::Change { id, value, record } => (
            if record {
                CHANGE_TAG
            } else {
                CHANGE_TAG | UNRECORDED
            },
            id,
            value.get().to_bits(),
        ),
        ParamEdit::End(id) => (END_TAG, id, 0),
    };
    [tag << 32 | u64::from(id.get()), value]
}

fn decode(raw: [u64; 2]) -> Option<ParamEdit> {
    let id = ParamId::new(raw[0] as u32);
    // `clamped`: the value was a `Normalized` when it was sent, and the audio
    // or control thread must not panic on a corrupt entry.
    let value = Normalized::clamped(f64::from_bits(raw[1]));
    Some(match raw[0] >> 32 {
        BEGIN_TAG => ParamEdit::Begin(id),
        END_TAG => ParamEdit::End(id),
        CHANGE_TAG => ParamEdit::Change {
            id,
            value,
            record: true,
        },
        t if t == CHANGE_TAG | UNRECORDED => ParamEdit::Change {
            id,
            value,
            record: false,
        },
        _ => return None,
    })
}

/// What the two ends of a lane share.
#[derive(Debug)]
struct Lane {
    ids: ParamIds,
    queue: Queue<[u64; 2]>,
    /// How many entries a change may leave queued: the rest of the queue is the
    /// reserve.
    change_room: usize,
    /// The newest change of each parameter, as its value's bits; the sink
    /// writes it for every change, so it is never older than a queued one.
    latest: Box<[AtomicCell<u64>]>,
    /// The parameters whose newest change the queue refused.
    parked: DirtySet,
    /// Whether the plugin holds each parameter's gesture, as the sink saw it.
    open: Box<[AtomicCell<bool>]>,
    /// The parameters whose `Begin` or `End` the queue refused.
    repairs: DirtySet,
    /// Per parameter, the `Begin`s and `End`s the sink has kept out of the
    /// queue since the drain last took the repair: 0 none, 1 one (the queue
    /// refused it), 2 two or more. While it is not 0 the sink queues none of the
    /// parameter's gesture edits, so none can overtake a refused one.
    owed: Box<[AtomicCell<u8>]>,
}

fn mark(set: &DirtySet, position: usize) {
    if let Some(index) = set.index(position) {
        set.set(index);
    }
}

/// A lane of `ids`' parameters whose queue holds up to `change_room` changes
/// beside the reserve a gesture's ends use, as its sending and draining ends.
///
/// # Panics
///
/// If `change_room` is zero.
#[must_use]
pub fn edit_lane(ids: &ParamIds, change_room: usize) -> (EditSink, EditDrain) {
    assert!(change_room > 0, "an edit lane holds at least one change");
    let n = ids.len();
    let lane = Arc::new(Lane {
        ids: ids.clone(),
        queue: Queue::new(change_room + 2 * n + 16),
        change_room,
        latest: (0..n).map(|_| AtomicCell::new(0)).collect(),
        parked: DirtySet::new(n),
        open: (0..n).map(|_| AtomicCell::new(false)).collect(),
        repairs: DirtySet::new(n),
        owed: (0..n).map(|_| AtomicCell::new(0)).collect(),
    });
    let (lost_writer, lost) = counter();
    (
        EditSink {
            lane: Arc::clone(&lane),
            lost: lost_writer,
            undeclared: 0,
        },
        EditDrain {
            seen_open: vec![false; n].into(),
            due_repairs: vec![false; n].into(),
            due_parked: vec![false; n].into(),
            lane,
            lost,
            undecodable: 0,
        },
    )
}

/// The audio thread's end of a lane.
#[derive(Debug)]
pub struct EditSink {
    lane: Arc<Lane>,
    lost: CounterWriter<Losses>,
    undeclared: usize,
}

impl EditSink {
    /// Sends `edit`. Wait-free; never allocates.
    ///
    /// A refused change is counted ([`EditDrain::lost`]) and its value is still
    /// delivered by the next drain; a refused `Begin` or `End` is repaired by
    /// it. Neither is an error here.
    ///
    /// # Errors
    ///
    /// [`UnknownParam`] when the activation did not declare the edit's id; it is
    /// tallied for [`take_undeclared`](Self::take_undeclared).
    pub fn send(&mut self, edit: ParamEdit) -> Result<(), UnknownParam> {
        let lane = &*self.lane;
        let Some(position) = lane.ids.position(edit.id()) else {
            self.undeclared += 1;
            return Err(UnknownParam(edit.id()));
        };
        match edit {
            ParamEdit::Begin(_) | ParamEdit::End(_) => {
                lane.open[position].store(matches!(edit, ParamEdit::Begin(_)));
                let owed = lane.owed[position].load();
                let kept_out = if owed == 0 {
                    let refused = lane.queue.push(encode(edit)).is_err();
                    if refused {
                        lane.owed[position].store(1);
                    }
                    refused
                } else {
                    lane.owed[position].store(2);
                    true
                };
                if kept_out {
                    mark(&lane.repairs, position);
                }
            }
            ParamEdit::Change { value, record, .. } => {
                let bits = value.get().to_bits();
                lane.latest[position].store(if record {
                    bits
                } else {
                    bits | PARKED_UNRECORDED
                });
                let queued =
                    lane.queue.len() < lane.change_room && lane.queue.push(encode(edit)).is_ok();
                if !queued {
                    self.lost.add(Losses::lost(1));
                    mark(&lane.parked, position);
                }
            }
        }
        Ok(())
    }

    /// The edits [refused](UnknownParam) since the last call, taken and reset:
    /// what the block (or the next one, for a flush) reports as
    /// [`PluginFault::UndeclaredParam`](crate::PluginFault::UndeclaredParam).
    pub fn take_undeclared(&mut self) -> usize {
        std::mem::take(&mut self.undeclared)
    }
}

/// The control side's end of a lane.
#[derive(Debug)]
pub struct EditDrain {
    lane: Arc<Lane>,
    /// Which gestures the drain has delivered as open, by table position.
    seen_open: Box<[bool]>,
    /// The repairs and parked values taken at the start of the current drain.
    due_repairs: Box<[bool]>,
    due_parked: Box<[bool]>,
    lost: Counter<Losses>,
    undecodable: u64,
}

impl EditDrain {
    /// Hands each edit queued when the call began to `apply`, oldest first;
    /// what the producer pushes meanwhile waits for the next call, so a hot
    /// producer cannot extend it. Then the `Begin` and `End` a refused one left
    /// missing, then the latest value of each parameter whose change was refused.
    ///
    /// The repairs and parked values are taken before the queue's length is
    /// read, so every entry queued ahead of a refusal is in what the call
    /// applies and none waits behind the value or repair that stands after it.
    ///
    /// An entry that decodes to no known [`ParamEdit`] is dropped and counted in
    /// [`undecodable`](Self::undecodable): only a producer of another version
    /// could write one.
    pub fn drain(&mut self, mut apply: impl FnMut(ParamEdit)) {
        let lane = &*self.lane;
        for index in lane.repairs.take() {
            self.due_repairs[index.get()] = true;
        }
        for index in lane.parked.take() {
            self.due_parked[index.get()] = true;
        }
        for _ in 0..lane.queue.len() {
            let Some(raw) = lane.queue.pop() else {
                break;
            };
            match decode(raw) {
                Some(edit) => {
                    if let Some(position) = lane.ids.position(edit.id()) {
                        match edit {
                            ParamEdit::Begin(_) => self.seen_open[position] = true,
                            ParamEdit::End(_) => self.seen_open[position] = false,
                            ParamEdit::Change { .. } => {}
                        }
                    }
                    apply(edit);
                }
                None => self.undecodable = self.undecodable.saturating_add(1),
            }
        }
        for position in 0..self.due_repairs.len() {
            if !std::mem::take(&mut self.due_repairs[position]) {
                continue;
            }
            let owed = lane.owed[position].swap(0);
            let open = lane.open[position].load();
            let seen = self.seen_open[position];
            let id = lane.ids.at(position);
            let edge = |begin: bool| {
                if begin {
                    ParamEdit::Begin(id)
                } else {
                    ParamEdit::End(id)
                }
            };
            // Two or more kept-out edits that end where the drain stands left a
            // whole gesture undelivered: deliver its other edge, then its own.
            if owed >= 2 && open == seen {
                apply(edge(!seen));
                apply(edge(seen));
            } else if open != seen {
                apply(edge(open));
            }
            self.seen_open[position] = open;
        }
        for position in 0..self.due_parked.len() {
            if !std::mem::take(&mut self.due_parked[position]) {
                continue;
            }
            let bits = lane.latest[position].load();
            let change = ParamEdit::change(
                lane.ids.at(position),
                Normalized::clamped(f64::from_bits(bits & !PARKED_UNRECORDED)),
            );
            apply(if bits & PARKED_UNRECORDED == 0 {
                change
            } else {
                change.unrecorded()
            });
        }
    }

    /// The changes the lane refused for want of room (`params.edits-lost`): each
    /// one's latest value was still delivered. Cumulative.
    #[must_use]
    pub fn lost(&self) -> Losses {
        self.lost.get()
    }

    /// Entries dropped because they decoded to no known edit.
    #[must_use]
    pub fn undecodable(&self) -> u64 {
        self.undecodable
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u32) -> ParamId {
        ParamId::new(n)
    }

    fn table(n: u32) -> ParamIds {
        ParamIds::new((0..n).map(id))
    }

    fn drained(drain: &mut EditDrain) -> Vec<ParamEdit> {
        let mut got = Vec::new();
        drain.drain(|e| got.push(e));
        got
    }

    /// A lane of no change room is refused at construction.
    #[test]
    #[should_panic(expected = "an edit lane holds at least one change")]
    fn a_lane_of_no_change_room_is_refused() {
        let _ = edit_lane(&table(1), 0);
    }

    /// An edit survives the lane in order: each gesture end, a change with its
    /// value to the bit, a `u32::MAX` id, and the flag of one not to be recorded.
    ///
    /// Spec: tutti.params.edit#1
    #[test]
    fn edits_round_trip_in_order() {
        let ids = ParamIds::new([id(u32::MAX), id(2)]);
        let (mut sink, mut drain) = edit_lane(&ids, 4);
        let sent = [
            ParamEdit::Begin(id(u32::MAX)),
            ParamEdit::change(id(u32::MAX), Normalized::of(0.3)),
            ParamEdit::change(id(2), Normalized::of(0.7)).unrecorded(),
            ParamEdit::End(id(u32::MAX)),
        ];
        for edit in sent {
            sink.send(edit).unwrap();
        }
        assert_eq!(drained(&mut drain), sent);
        assert_eq!(drain.undecodable(), 0);
        assert_eq!(drain.lost(), Losses::NONE);
    }

    /// An entry with an unknown tag is dropped and counted, and the edits around
    /// it still arrive.
    #[test]
    fn an_unknown_entry_is_dropped_and_counted() {
        assert_eq!(decode([99 << 32, 0]), None);
        let (mut sink, mut drain) = edit_lane(&table(2), 4);
        let good = ParamEdit::change(id(1), Normalized::of(0.5));
        sink.send(good).unwrap();
        drain.lane.queue.push([99 << 32, 0]).unwrap();
        sink.send(good).unwrap();
        assert_eq!(drained(&mut drain), [good, good]);
        assert_eq!(drain.undecodable(), 1);
    }

    /// A drain applies what was queued when it began, not what arrives during it.
    #[test]
    fn a_drain_is_bounded_by_what_was_queued() {
        let (mut sink, mut drain) = edit_lane(&table(2), 8);
        let edit = ParamEdit::change(id(1), Normalized::of(0.5));
        sink.send(edit).unwrap();
        sink.send(edit).unwrap();
        let mut applied = 0;
        drain.drain(|_| {
            applied += 1;
            let _ = sink.send(edit);
        });
        assert_eq!(applied, 2);
        assert_eq!(drained(&mut drain).len(), 2, "the pushes wait for the next");
    }

    /// A full lane never refuses a gesture's end, and the latest change of a
    /// parameter is delivered whatever the queue refused.
    ///
    /// Spec: tutti.params.edit#1, tutti.params.edit#3
    #[test]
    fn a_full_lane_never_refuses_a_gesture_end_and_delivers_the_latest_change() {
        let (mut sink, mut drain) = edit_lane(&table(2), 3);
        sink.send(ParamEdit::Begin(id(0))).unwrap();
        for step in 0..10 {
            let value = Normalized::of(f64::from(step) / 10.0);
            sink.send(ParamEdit::change(id(0), value)).unwrap();
        }
        sink.send(ParamEdit::End(id(0))).unwrap();
        let got = drained(&mut drain);
        assert_eq!(got.first(), Some(&ParamEdit::Begin(id(0))));
        assert!(got.contains(&ParamEdit::End(id(0))), "the end arrived");
        assert_eq!(
            got.last(),
            Some(&ParamEdit::change(id(0), Normalized::of(0.9))),
            "the newest value is the last delivered"
        );
    }

    /// A flood of changes: the refused ones are counted, exactly, and the latest
    /// value of each parameter is delivered once after the queued ones.
    ///
    /// Spec: tutti.params.edit#3
    #[test]
    fn a_flood_of_changes_counts_the_refused_and_delivers_the_latest_per_parameter() {
        let (mut sink, mut drain) = edit_lane(&table(2), 4);
        for step in 0..20 {
            let value = Normalized::of(f64::from(step) / 40.0);
            sink.send(ParamEdit::change(id(step % 2), value)).unwrap();
        }
        assert_eq!(drain.lost(), Losses::lost(16));
        let got = drained(&mut drain);
        assert_eq!(got.len(), 4 + 2, "the queued four, then one per parameter");
        assert_eq!(
            got[4],
            ParamEdit::change(id(0), Normalized::of(18.0 / 40.0))
        );
        assert_eq!(
            got[5],
            ParamEdit::change(id(1), Normalized::of(19.0 / 40.0))
        );
        assert!(
            drained(&mut drain).is_empty(),
            "a parked value is taken once"
        );
    }

    /// A parked change keeps its recording flag.
    #[test]
    fn a_parked_change_keeps_its_flag() {
        let (mut sink, mut drain) = edit_lane(&table(1), 1);
        sink.send(ParamEdit::change(id(0), Normalized::of(0.1)))
            .unwrap();
        sink.send(ParamEdit::change(id(0), Normalized::of(0.2)).unrecorded())
            .unwrap();
        let got = drained(&mut drain);
        assert_eq!(
            got[1],
            ParamEdit::change(id(0), Normalized::of(0.2)).unrecorded()
        );
    }

    /// A flood of `Begin`s and `End`s past the reserve: every gesture end that
    /// ends the plugin's last state is delivered, in order, by the repair, and
    /// nothing counts it.
    ///
    /// Spec: tutti.params.edit#1
    #[test]
    fn a_refused_begin_and_end_are_repaired_in_order() {
        let (mut sink, mut drain) = edit_lane(&table(2), 1);
        // Fill the queue to its hard cap with gestures of parameter 0.
        let cap = drain.lane.queue.capacity();
        for _ in 0..cap / 2 {
            sink.send(ParamEdit::Begin(id(0))).unwrap();
            sink.send(ParamEdit::End(id(0))).unwrap();
        }
        assert_eq!(drain.lane.queue.len(), cap - cap % 2);
        sink.send(ParamEdit::Begin(id(0))).unwrap();
        sink.send(ParamEdit::Begin(id(1))).unwrap();
        let got = drained(&mut drain);
        assert_eq!(
            &got[got.len() - 2..],
            [ParamEdit::Begin(id(0)), ParamEdit::Begin(id(1))],
            "the begins the queue refused arrive, in id order, after what it held"
        );
        // The queue is empty again: the ends are refused only if it fills.
        for _ in 0..cap {
            sink.send(ParamEdit::Begin(id(0))).unwrap();
        }
        sink.send(ParamEdit::End(id(1))).unwrap();
        sink.send(ParamEdit::End(id(0))).unwrap();
        let got = drained(&mut drain);
        assert_eq!(
            &got[got.len() - 2..],
            [ParamEdit::End(id(0)), ParamEdit::End(id(1))],
            "the ends the queue refused arrive"
        );
        assert_eq!(drain.lost(), Losses::NONE, "the repair is counted nowhere");
    }

    /// A refused `End` followed by a `Begin` of the same parameter delivers both,
    /// in order: the gesture end is not lost to the sink's final open state.
    ///
    /// Spec: tutti.params.edit#1
    #[test]
    fn a_refused_end_then_a_begin_delivers_both() {
        let (mut sink, mut drain) = edit_lane(&table(2), 1);
        sink.send(ParamEdit::Begin(id(0))).unwrap();
        assert_eq!(drained(&mut drain), [ParamEdit::Begin(id(0))]);
        for _ in 0..drain.lane.queue.capacity() {
            sink.send(ParamEdit::Begin(id(1))).unwrap();
        }
        sink.send(ParamEdit::End(id(0))).unwrap();
        sink.send(ParamEdit::Begin(id(0))).unwrap();
        let got = drained(&mut drain);
        assert_eq!(
            &got[got.len() - 2..],
            [ParamEdit::End(id(0)), ParamEdit::Begin(id(0))]
        );
    }

    /// A value parked while the drain runs is delivered after every change
    /// queued before it, so the newest value is the last applied.
    ///
    /// Spec: tutti.params.edit#3
    #[test]
    fn a_parked_value_is_never_followed_by_an_older_queued_change() {
        let (mut sink, mut drain) = edit_lane(&table(1), 2);
        let value = |v: f64| ParamEdit::change(id(0), Normalized::of(v));
        sink.send(value(0.1)).unwrap();
        sink.send(value(0.2)).unwrap();
        sink.send(value(0.3)).unwrap();
        let mut got = Vec::new();
        let mut sent = false;
        drain.drain(|e| {
            got.push(e);
            if !std::mem::replace(&mut sent, true) {
                sink.send(value(0.4)).unwrap();
                sink.send(value(0.5)).unwrap();
            }
        });
        got.extend(drained(&mut drain));
        assert_eq!(got.last(), Some(&value(0.5)));
    }

    /// An undeclared id is refused for a change, a begin and an end: named,
    /// tallied once for the block, never queued, parked, or counted as lost.
    #[test]
    fn an_undeclared_id_is_refused_and_tallied_not_lost() {
        let (mut sink, mut drain) = edit_lane(&table(2), 4);
        let ghost = id(99);
        assert_eq!(
            sink.send(ParamEdit::change(ghost, Normalized::of(0.5))),
            Err(UnknownParam(ghost))
        );
        assert_eq!(sink.send(ParamEdit::Begin(ghost)), Err(UnknownParam(ghost)));
        assert_eq!(sink.send(ParamEdit::End(ghost)), Err(UnknownParam(ghost)));
        assert_eq!(sink.take_undeclared(), 3);
        assert_eq!(sink.take_undeclared(), 0, "taken and reset");
        assert!(drained(&mut drain).is_empty());
        assert_eq!(drain.lost(), Losses::NONE);
    }

    /// Sending allocates nothing, even when every send is refused (the crate's
    /// test binary installs `RtAllocCheck`).
    #[test]
    fn sending_allocates_nothing() {
        let (mut sink, _drain) = edit_lane(&table(4), 2);
        assert_no_alloc::assert_no_alloc(|| {
            for step in 0..64 {
                let edit = ParamEdit::change(id(step % 4), Normalized::of(0.5));
                let _ = sink.send(edit);
                let _ = sink.send(ParamEdit::Begin(id(step % 4)));
                let _ = sink.send(ParamEdit::End(id(99)));
            }
        });
    }
}
