//! The edits a plugin reports to the host, as one ordered lane: [`edit_lane`].
//!
//! The Processor sends each [`ParamEdit`] the plugin made from its audio
//! thread through an [`EditSink`]; the Controller drains them on the control
//! side with an [`EditDrain`]. It is the direction opposite to the host's
//! writes, which are slots ([`edit_slots`](crate::edit_slots())): a report is an
//! event, and a gesture's `Begin` and `End` must all arrive, in order.
//!
//! The lane is a [`tutti_rt::reserve_ring()`] keyed by [`ParamIds`] position,
//! whose protocol its docs state: a `Begin` or an `End` is an edge that is
//! never lost, a `Change` a level whose newest value of each parameter is.
//! This module adds only what an edit means.
//!
//! - **A change the ring refused** (past the change room) is counted in the
//!   lane's `Counter<Losses>` (`params.edits-lost`) and its newest value, with
//!   its recording flag, is delivered by the next drain after the queued edits.
//! - **A `Begin` or `End` the ring refused** is delivered by the drain as the
//!   edge that makes the delivered gesture agree with the plugin's; nothing
//!   counts it.
//! - **An id the activation did not declare** is refused at the send
//!   ([`UnknownParam`]) for a change, a begin and an end alike: it is never
//!   queued, parked or counted as lost. The sink tallies it for the block's
//!   [`PluginFault::UndeclaredParam`](crate::PluginFault::UndeclaredParam).
//!
//! A host may keep one lane from load to drop, over the [`ParamIds`] the plugin
//! declares: its ids change only while no activation holds the sink, which an
//! activation's slots are built to agree with.

use tutti_rt::{AtomicWord, Delivery, Mark, ReserveReader, ReserveWriter, reserve_ring};
use tutti_units::{Losses, Normalized, ParamId};

use crate::{ParamEdit, ParamIds, UnknownParam};

/// The sign bit of a [`Normalized`]'s bits once `-0.0` is folded to `+0.0`
/// (`to_word` adds `0.0`), so it is never set by the value: it marks a change
/// not to be recorded.
const UNRECORDED: u64 = 1 << 63;

/// A change's value and its recording flag: the newest level of a parameter,
/// held in one word.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Level {
    value: Normalized,
    record: bool,
}

impl AtomicWord for Level {
    fn to_word(self) -> u64 {
        let bits = (self.value.get() + 0.0).to_bits();
        if self.record { bits } else { bits | UNRECORDED }
    }

    fn from_word(word: u64) -> Option<Self> {
        Some(Self {
            value: Normalized::new(f64::from_bits(word & !UNRECORDED))?,
            record: word & UNRECORDED == 0,
        })
    }
}

/// One edit [`EditDrain::drain`] delivers, and how it got there.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Drained {
    /// The edit went through the ring, or is the `Begin` or `End` a refused one
    /// left missing.
    Queued(ParamEdit),
    /// The latest value of a parameter whose change the ring refused: the
    /// refusal is in [`EditDrain::lost`] already.
    Replayed(ParamEdit),
}

impl Drained {
    /// The edit, however it was delivered.
    #[must_use]
    pub fn edit(self) -> ParamEdit {
        match self {
            Self::Queued(edit) | Self::Replayed(edit) => edit,
        }
    }
}

/// A lane of `ids`' parameters whose ring holds up to `change_room` changes
/// beside the reserve a gesture's ends use, as its sending and draining ends.
///
/// The ids of `open` are the parameters whose gesture the consumer holds open
/// already: an `End` the ring refuses for one is repaired as an `End`, though
/// the lane delivered no `Begin`. An id `ids` does not declare is ignored.
///
/// # Panics
///
/// If `change_room` is zero.
#[must_use]
pub fn edit_lane(
    ids: &ParamIds,
    change_room: usize,
    open: impl IntoIterator<Item = ParamId>,
) -> (EditSink, EditDrain) {
    let open = open.into_iter().filter_map(|id| ids.position(id));
    let (writer, reader) = reserve_ring(ids.len(), change_room, open);
    (
        EditSink {
            ids: ids.clone(),
            lane: writer,
            undeclared: 0,
        },
        EditDrain {
            ids: ids.clone(),
            lane: reader,
        },
    )
}

/// The audio thread's end of a lane.
#[derive(Debug)]
pub struct EditSink {
    ids: ParamIds,
    lane: ReserveWriter<ParamEdit, Level>,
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
        let sent = self.ids.position(edit.id()).and_then(|key| {
            let mark = match edit {
                ParamEdit::Begin(_) => Mark::Open,
                ParamEdit::End(_) => Mark::Close,
                ParamEdit::Change { value, record, .. } => Mark::Level(Level { value, record }),
            };
            self.lane.send(key, edit, mark).ok()
        });
        sent.ok_or_else(|| {
            self.undeclared += 1;
            UnknownParam(edit.id())
        })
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
    ids: ParamIds,
    lane: ReserveReader<ParamEdit, Level>,
}

impl EditDrain {
    /// Hands each edit queued when the call began to `apply`, oldest first;
    /// what the producer pushes meanwhile waits for the next call, so a hot
    /// producer cannot extend it. Then the `Begin` and `End` a refused one left
    /// missing, then the latest value of each parameter whose change was refused.
    /// Each is a [`Drained`], which says whether the edit is such a replay: its
    /// refusal is [`lost`](Self::lost) already.
    pub fn drain(&mut self, mut apply: impl FnMut(Drained)) {
        let ids = &self.ids;
        self.lane.drain(|delivery| match delivery {
            Delivery::Queued(edit) => apply(Drained::Queued(edit)),
            Delivery::Repair { key, open } => apply(Drained::Queued(if open {
                ParamEdit::Begin(ids.at(key))
            } else {
                ParamEdit::End(ids.at(key))
            })),
            Delivery::Level { key, level } => {
                let change = ParamEdit::change(ids.at(key), level.value);
                let change = if level.record {
                    change
                } else {
                    change.unrecorded()
                };
                apply(Drained::Replayed(change));
            }
        });
    }

    /// The changes the lane refused for want of room (`params.edits-lost`): each
    /// one's latest value was still delivered. Cumulative.
    #[must_use]
    pub fn lost(&self) -> Losses {
        self.lane.lost()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tutti_units::ParamId;

    fn id(n: u32) -> ParamId {
        ParamId::new(n)
    }

    fn table(n: u32) -> ParamIds {
        ParamIds::new((0..n).map(id))
    }

    fn drained(drain: &mut EditDrain) -> Vec<ParamEdit> {
        let mut got = Vec::new();
        drain.drain(|d| got.push(d.edit()));
        got
    }

    /// A recorded `-0.0` keeps its recording flag through the word: the sign
    /// bit belongs to the flag alone.
    #[test]
    fn recorded_negative_zero_stays_recorded() {
        let level = Level {
            value: Normalized::new(-0.0).unwrap(),
            record: true,
        };
        let back = Level::from_word(level.to_word()).unwrap();
        assert!(back.record);
        assert_eq!(back.value.get(), 0.0);
    }

    /// An edit survives the lane in order: each gesture end, a change with its
    /// value to the bit, a `u32::MAX` id, and the flag of one not to be recorded.
    ///
    /// Spec: tutti.params.edit#1
    #[test]
    fn edits_round_trip_in_order() {
        let ids = ParamIds::new([id(u32::MAX), id(2)]);
        let (mut sink, mut drain) = edit_lane(&ids, 4, []);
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
        assert_eq!(drain.lost(), Losses::NONE);
    }

    /// A full lane never refuses a gesture's end, and the latest change of a
    /// parameter is delivered whatever the ring refused.
    ///
    /// Spec: tutti.params.edit#1, tutti.params.edit#3
    #[test]
    fn a_full_lane_never_refuses_a_gesture_end_and_delivers_the_latest_change() {
        let (mut sink, mut drain) = edit_lane(&table(2), 3, []);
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
        let (mut sink, mut drain) = edit_lane(&table(2), 4, []);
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
    }

    /// A parked change keeps its recording flag.
    ///
    /// Spec: tutti.params.edit#3
    #[test]
    fn a_parked_change_keeps_its_flag() {
        let (mut sink, mut drain) = edit_lane(&table(1), 1, []);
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

    /// A flood of gesture begins past the reserve: every gesture's end arrives,
    /// in order, by the repair, and nothing counts it.
    ///
    /// Spec: tutti.params.edit#1
    #[test]
    fn a_flood_of_gestures_delivers_every_end_in_order_and_counts_nothing() {
        let ids = table(2);
        let (mut sink, mut drain) = edit_lane(&ids, 1, []);
        let capacity = 1 + 2 * ids.len() + 16;
        sink.send(ParamEdit::Begin(id(1))).unwrap();
        for _ in 1..capacity {
            sink.send(ParamEdit::Begin(id(0))).unwrap();
        }
        sink.send(ParamEdit::End(id(1))).unwrap();
        sink.send(ParamEdit::End(id(0))).unwrap();
        let got = drained(&mut drain);
        assert_eq!(
            got[got.len() - 2..],
            [ParamEdit::End(id(0)), ParamEdit::End(id(1))],
            "the ends the ring refused arrive, in parameter order"
        );
        assert_eq!(drain.lost(), Losses::NONE, "the repair is counted nowhere");
    }

    /// A lane built with a gesture open repairs a refused `End` of it as an
    /// `End`, though it delivered no `Begin`; an undeclared id in `open` is
    /// ignored.
    ///
    /// Spec: tutti.params.edit#1
    #[test]
    fn a_lane_built_with_a_gesture_open_repairs_its_refused_end() {
        let ids = table(2);
        let (mut sink, mut drain) = edit_lane(&ids, 1, [id(1), id(99)]);
        let capacity = 1 + 2 * ids.len() + 16;
        for _ in 0..capacity {
            sink.send(ParamEdit::Begin(id(0))).unwrap();
        }
        sink.send(ParamEdit::End(id(1))).unwrap();
        let got = drained(&mut drain);
        assert_eq!(got.last(), Some(&ParamEdit::End(id(1))));
        assert_eq!(drain.lost(), Losses::NONE);
    }

    /// An undeclared id is refused for a change, a begin and an end: named,
    /// tallied once for the block, never queued, parked, or counted as lost.
    #[test]
    fn an_undeclared_id_is_refused_and_tallied_not_lost() {
        let (mut sink, mut drain) = edit_lane(&table(2), 4, []);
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

    /// A [`Level`] holds a value and its flag in one word, for every value.
    #[test]
    fn a_level_survives_its_word() {
        for value in [0.0, 1e-300, 0.25, 1.0] {
            for record in [true, false] {
                let level = Level {
                    value: Normalized::of(value),
                    record,
                };
                assert_eq!(Level::from_word(level.to_word()), Some(level));
            }
        }
    }

    /// Sending allocates nothing, even when every send is refused (the crate's
    /// test binary installs `RtAllocCheck`).
    #[test]
    fn sending_allocates_nothing() {
        let (mut sink, _drain) = edit_lane(&table(4), 2, []);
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
