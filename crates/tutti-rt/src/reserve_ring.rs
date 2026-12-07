//! [`reserve_ring()`]: an ordered single-producer single-consumer lane of
//! commands over a [`ring()`](crate::ring()), where a *level* may be refused and an
//! *edge* never is.
//!
//! The commands are of three marks ([`Mark`]) over a table of keys:
//!
//! - a **level** is a value of a key whose newest write is all that matters (a
//!   parameter's value): when the ring is short of room it is refused and
//!   counted lost, and the key's newest level is delivered by the next drain
//!   after the queued commands;
//! - an **open** and a **close** are the edges of a bracket on a key (a
//!   gesture's begin and end): every one is delivered, in order, whatever the
//!   ring is short of.
//!
//! # The protocol
//!
//! The ring holds the levels' room plus a *reserve* of `2 * keys + 16` that only
//! an edge uses: a level is pushed only while the writer's
//! [`vacant`](crate::RingWriter::vacant) exceeds the reserve (a lower bound, so
//! the test errs toward refusing), and an edge while any slot is free. A level
//! accepted at `vacant > reserve` leaves at least the reserve free, so an edge is
//! refused only when the reserve is spent by edges the drain has not taken.
//!
//! - **A refused level** is counted in [`Counter<Losses>`](crate::Counter) and
//!   its key is marked *parked*. The sender writes the key's level word before it
//!   pushes, so the word is never older than a queued level of the key.
//! - **A refused edge** is *kept out*: the sender records the edge's side in
//!   the key's `held` cell, raises the key's `owed` count (1 for the refused
//!   edge, 2 for two or more) and marks the key for *repair*. While `owed` is
//!   not zero the sender queues none of the key's edges, so none overtakes a
//!   refused one and a queued open cannot hide a refused close.
//! - **A drain** takes the repair and parked marks, then reads the ring's
//!   length, so every command queued before a refusal is in what the call
//!   delivers. It then applies the queued commands (at most the length it read,
//!   so a hot sender cannot extend it), then each repair, then each parked
//!   level. A repair swaps the key's `owed` to zero, which lets the sender queue
//!   edges again, and delivers the edge that makes the delivered side equal
//!   `held`; when two or more kept-out edges end where the drain stands, it
//!   delivers the whole bracket they made. A repair stands in for the refused
//!   edge, so one that raced the drain can be followed by that edge's duplicate
//!   bracket, never by a lost edge.
//!
//! No step is a store-then-load pair that must see the other thread's store, so
//! none needs a `SeqCst` fence: the sender reads only its own `owed` writes and
//! the drain's zero (a stale read keeps an edge out for one more drain), the
//! sender raises `owed` with `fetch_max`, a read-modify-write that orders after
//! the drain's reset so a kept-out edge is never wiped by it, and the drain
//! reads `held` after the `AcqRel` swap that observes the raise made after
//! `held` was written. The model fails if the drain reads the ring's length
//! before it takes the marks, or if the raise is a plain store.
//!
//! Every loop is bounded by the key count or the ring's length, both fixed
//! when the lane is built. The model in `tests/reserve_ring_loom.rs` runs this
//! code.

use std::sync::Arc;
use tutti_derive::OpaqueDebug;

use tutti_units::Losses;

use crate::atomic_cell::AtomicWord;
use crate::dirty_set::DirtySet;
use crate::gauge::{Counter, CounterWriter, counter};
use crate::ring::{Overflow, RingReader, RingWriter, ring};
use crate::sync::{AtomicBool, AtomicU8, AtomicU64, Ordering};

/// What a command is to the lane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark<L> {
    /// A value of the key, with the level word the newest of them leaves.
    Level(L),
    /// The edge that opens the key's bracket.
    Open,
    /// The edge that closes the key's bracket.
    Close,
}

/// What a drain hands out, in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery<T, L> {
    /// A command the sender queued.
    Queued(T),
    /// An edge a refused one left missing: the key's bracket opens (`open`) or
    /// closes.
    Repair {
        /// The key.
        key: usize,
        /// Whether the edge opens the bracket.
        open: bool,
    },
    /// The newest level of a key whose level was refused.
    Level {
        /// The key.
        key: usize,
        /// The level.
        level: L,
    },
}

/// A key the lane was not built with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("key {0} is not one of the lane's keys")]
pub struct UnknownKey(pub usize);

#[derive(Clone, Copy)]
enum Kind {
    Level,
    Open,
    Close,
}

#[derive(Clone, Copy)]
struct Entry<T> {
    key: usize,
    kind: Kind,
    command: T,
}

/// What the two ends share, per key.
struct Shared {
    /// The newest level word of each key.
    levels: Box<[AtomicU64]>,
    /// The side of the key's newest kept-out edge: true for an open.
    held: Box<[AtomicBool]>,
    /// The edges kept out of the ring since the drain last took the repair:
    /// 0 none, 1 one, 2 two or more.
    owed: Box<[AtomicU8]>,
    parked: DirtySet,
    repairs: DirtySet,
}

fn mark(set: &DirtySet, key: usize) {
    if let Some(index) = set.index(key) {
        set.set(index);
    }
}

/// A lane of `keys` keys whose ring holds `change_room` levels beside the reserve
/// of `2 * keys + 16` that edges use, as its sending and draining ends.
///
/// The keys of `open` start as keys whose bracket the consumer already holds
/// open: a refused close of one is repaired as a close, though no open was
/// delivered by this lane.
///
/// # Panics
///
/// If `change_room` is zero, or a key of `open` is past the lane's keys.
///
/// ```
/// use tutti_rt::{Delivery, Mark, reserve_ring};
///
/// let (mut sender, mut taker) = reserve_ring::<char, u64>(1, 1, []);
/// sender.send(0, 'o', Mark::Open).unwrap();
/// for step in 0..40 {
///     sender.send(0, 'v', Mark::Level(step)).unwrap();
/// }
/// sender.send(0, 'c', Mark::Close).unwrap();
/// let mut got = Vec::new();
/// taker.drain(|d| got.push(d));
/// assert_eq!(got.first(), Some(&Delivery::Queued('o')));
/// assert!(got.contains(&Delivery::Queued('c')), "the close arrived");
/// assert_eq!(got.last(), Some(&Delivery::Level { key: 0, level: 39 }));
/// assert_eq!(taker.lost(), tutti_units::Losses::lost(40));
/// ```
#[must_use]
pub fn reserve_ring<T: Copy + Send, L: AtomicWord>(
    keys: usize,
    change_room: usize,
    open: impl IntoIterator<Item = usize>,
) -> (ReserveWriter<T, L>, ReserveReader<T, L>) {
    assert!(change_room > 0, "a reserve ring holds at least one level");
    let mut seen_open = vec![false; keys];
    for key in open {
        seen_open[key] = true;
    }
    let reserve = 2 * keys + 16;
    let shared = Arc::new(Shared {
        levels: (0..keys).map(|_| AtomicU64::new(0)).collect(),
        held: (0..keys).map(|_| AtomicBool::new(false)).collect(),
        owed: (0..keys).map(|_| AtomicU8::new(0)).collect(),
        parked: DirtySet::new(keys),
        repairs: DirtySet::new(keys),
    });
    let (writer, reader) = ring(change_room + reserve, Overflow::Refuse);
    let (lost_writer, lost) = counter();
    (
        ReserveWriter {
            shared: Arc::clone(&shared),
            writer,
            reserve,
            lost: lost_writer,
            _level: std::marker::PhantomData,
        },
        ReserveReader {
            shared,
            reader,
            lost,
            seen_open: seen_open.into(),
            due_repairs: vec![false; keys].into(),
            due_parked: vec![false; keys].into(),
            _level: std::marker::PhantomData,
        },
    )
}

/// The sending end of a [`reserve_ring()`]: one thread, never cloned.
#[derive(OpaqueDebug)]
pub struct ReserveWriter<T, L> {
    shared: Arc<Shared>,
    writer: RingWriter<Entry<T>>,
    reserve: usize,
    lost: CounterWriter<Losses>,
    _level: std::marker::PhantomData<fn(L)>,
}

impl<T: Copy + Send, L: AtomicWord> ReserveWriter<T, L> {
    /// Sends `command` of `mark` on `key`. Wait-free; never allocates.
    ///
    /// A refused level is counted ([`ReserveReader::lost`]) and still
    /// delivered, as its key's newest, by the next drain; a refused edge is
    /// repaired by it. Neither is an error here.
    ///
    /// # Errors
    ///
    /// [`UnknownKey`] when `key` is past the lane's keys; nothing is sent.
    pub fn send(&mut self, key: usize, command: T, mark_of: Mark<L>) -> Result<(), UnknownKey> {
        let shared = &*self.shared;
        let (Some(level), Some(held), Some(owed)) = (
            shared.levels.get(key),
            shared.held.get(key),
            shared.owed.get(key),
        ) else {
            return Err(UnknownKey(key));
        };
        match mark_of {
            Mark::Level(value) => {
                level.store(value.to_word(), Ordering::Release);
                let queued = self.writer.vacant() > self.reserve
                    && self
                        .writer
                        .push(Entry {
                            key,
                            kind: Kind::Level,
                            command,
                        })
                        .is_ok();
                if !queued {
                    self.lost.add(Losses::lost(1));
                    mark(&shared.parked, key);
                }
            }
            Mark::Open | Mark::Close => {
                let open = matches!(mark_of, Mark::Open);
                let kept_out = if owed.load(Ordering::Acquire) == 0 {
                    let kind = if open { Kind::Open } else { Kind::Close };
                    let refused = self.writer.push(Entry { key, kind, command }).is_err();
                    if refused {
                        held.store(open, Ordering::Release);
                        owed.fetch_max(1, Ordering::AcqRel);
                    }
                    refused
                } else {
                    held.store(open, Ordering::Release);
                    owed.fetch_max(2, Ordering::AcqRel);
                    true
                };
                if kept_out {
                    mark(&shared.repairs, key);
                }
            }
        }
        Ok(())
    }
}

/// The draining end of a [`reserve_ring()`]: one thread, never cloned.
#[derive(OpaqueDebug)]
pub struct ReserveReader<T, L> {
    shared: Arc<Shared>,
    reader: RingReader<Entry<T>>,
    lost: Counter<Losses>,
    /// Which keys' brackets the consumer holds open: those the lane was built
    /// with, and those the drain has delivered as open.
    seen_open: Box<[bool]>,
    /// The repairs and parked levels taken at the start of the current drain.
    due_repairs: Box<[bool]>,
    due_parked: Box<[bool]>,
    _level: std::marker::PhantomData<fn() -> L>,
}

impl<T: Copy + Send, L: AtomicWord> ReserveReader<T, L> {
    /// Hands each command queued when the call began to `apply`, oldest first;
    /// what the sender pushes meanwhile waits for the next call. Then each edge
    /// a refused one left missing ([`Delivery::Repair`], in key order), then the
    /// newest level of each key whose level was refused ([`Delivery::Level`]).
    pub fn drain(&mut self, mut apply: impl FnMut(Delivery<T, L>)) {
        let shared = &*self.shared;
        for index in shared.repairs.take() {
            self.due_repairs[index.get()] = true;
        }
        for index in shared.parked.take() {
            self.due_parked[index.get()] = true;
        }
        let queued = self.reader.len();
        let seen_open = &mut self.seen_open;
        self.reader.pop_each(queued, |entry| {
            match entry.kind {
                Kind::Open => seen_open[entry.key] = true,
                Kind::Close => seen_open[entry.key] = false,
                Kind::Level => {}
            }
            apply(Delivery::Queued(entry.command));
        });
        for key in 0..self.due_repairs.len() {
            if !std::mem::take(&mut self.due_repairs[key]) {
                continue;
            }
            let owed = shared.owed[key].swap(0, Ordering::AcqRel);
            if owed == 0 {
                continue;
            }
            let open = shared.held[key].load(Ordering::Acquire);
            let seen = self.seen_open[key];
            if owed >= 2 && open == seen {
                apply(Delivery::Repair { key, open: !seen });
                apply(Delivery::Repair { key, open: seen });
            } else if open != seen {
                apply(Delivery::Repair { key, open });
            }
            self.seen_open[key] = open;
        }
        for key in 0..self.due_parked.len() {
            if !std::mem::take(&mut self.due_parked[key]) {
                continue;
            }
            if let Some(level) = L::from_word(shared.levels[key].load(Ordering::Acquire)) {
                apply(Delivery::Level { key, level });
            }
        }
    }

    /// The levels the lane refused for want of room: each key's newest was still
    /// delivered. Cumulative, never reset on read.
    #[must_use]
    pub fn lost(&self) -> Losses {
        self.lost.get()
    }
}

#[cfg(all(test, not(loom)))]
mod tests;
