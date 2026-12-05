//! [`BlockSeq`]: the sequence word of a block that one side writes in place and
//! another copies whole. A sequence lock's one atomic and its two fences.

use crate::sync::{AtomicU64, Ordering, fence};

/// The busy mark: a write has begun and not published.
const BUSY: u64 = u64::MAX;

/// What [`BlockSeq::state`] found.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SeqState {
    /// Nothing has been published.
    Unwritten,
    /// A write has begun and not published.
    Busy,
    /// The sequence of the last published write.
    Published(u64),
}

/// The sequence word of one block: [`begin`](Self::begin) marks it busy,
/// [`publish`](Self::publish) names the write that finished, and a reader's
/// [`state`](Self::state) and [`recheck`](Self::recheck) bracket its copy.
///
/// A block's data words are the caller's: atomics (or memory every access to which
/// is atomic), stored and loaded `Relaxed` between the calls
/// below. A read racing a write then copies stale or mixed words, and the sequence
/// check discards them, so there is no data race to make undefined. Every ordering
/// the protocol needs is this word's:
///
/// - **Write:** [`begin`](BlockSeq::begin), the data words, [`publish`](BlockSeq::publish).
/// - **Read:** [`state`](BlockSeq::state), the data words,
///   [`recheck`](BlockSeq::recheck).
///
/// The ordering, stated once:
///
/// - `publish` stores with `Release` and `state` loads with `Acquire`. A reader
///   that sees a published sequence sees every data word stored before it.
/// - `begin` stores the busy mark `Relaxed`, then a `Release` fence. `recheck`
///   is an `Acquire` fence, then a `Relaxed` load. The two fences pair: a reader
///   whose data load returned a word stored after `begin` is synchronised with
///   `begin`, so the load in `recheck` returns the busy mark or a later
///   sequence, never the one the reader began with.
///
/// The mark is [`u64::MAX`]; zero is "nothing published". A published sequence is
/// neither, so a block's sequences run `1, 2, 3, ...` and a sequence that grows by
/// one per write is unique per write.
///
/// A block is published once per sequence: publishing the same sequence again
/// into a word a reader copied under it is an ABA the reader cannot see.
///
/// Plain `Release`/`Acquire` fences, not `SeqCst`: neither side has a store
/// followed by a load of another location. The models in `tests/block_seq_loom.rs`
/// run this code and fail when either fence is weakened.
///
/// All zero bytes is a word with nothing published. One writer at a time: two
/// writers' marks and publishes interleave, and a reader could accept words of
/// both.
///
/// ```
/// use tutti_rt::{BlockSeq, SeqState};
///
/// let seq = BlockSeq::new();
/// assert_eq!(seq.state(), SeqState::Unwritten);
/// seq.begin();
/// assert_eq!(seq.state(), SeqState::Busy);
/// seq.publish(1);
/// assert_eq!(seq.state(), SeqState::Published(1));
/// assert!(seq.recheck(1));
/// ```
#[derive(Debug)]
#[repr(transparent)]
pub struct BlockSeq(AtomicU64);

impl BlockSeq {
    /// A word with nothing published.
    #[must_use]
    pub fn new() -> Self {
        Self(AtomicU64::new(0))
    }

    /// Marks the block busy: until the next [`publish`](Self::publish) no reader
    /// accepts a copy. Call before the first data store of a write.
    ///
    /// The `Release` fence keeps the data stores after the mark, for a reader
    /// whose copy sees any of them (its [`recheck`](Self::recheck) pairs with it).
    #[inline]
    pub fn begin(&self) {
        self.0.store(BUSY, Ordering::Relaxed);
        fence(Ordering::Release);
    }

    /// Names the write that finished: `seq` is visible with every data store made
    /// since [`begin`](Self::begin).
    ///
    /// # Panics
    ///
    /// When `seq` is 0 (nothing published) or [`u64::MAX`] (the busy mark): a
    /// sequence that collides with either is a caller's bug, never published.
    #[inline]
    pub fn publish(&self, seq: u64) {
        assert!(
            seq != 0 && seq != BUSY,
            "BlockSeq::publish: sequence {seq} is the unwritten or the busy word"
        );
        self.0.store(seq, Ordering::Release);
    }

    /// What the word holds, loaded `Acquire`: once it is
    /// [`Published`](SeqState::Published), the data stored before that `publish`
    /// is visible.
    #[inline]
    pub fn state(&self) -> SeqState {
        match self.0.load(Ordering::Acquire) {
            0 => SeqState::Unwritten,
            BUSY => SeqState::Busy,
            seq => SeqState::Published(seq),
        }
    }

    /// The published sequence, 0 when nothing is published or a write is in
    /// flight: [`state`](Self::state) with the busy mark read as unwritten, so a
    /// peer-supplied sequence of [`u64::MAX`] never matches a block mid-write.
    #[inline]
    pub fn sequence(&self) -> u64 {
        match self.state() {
            SeqState::Published(seq) => seq,
            SeqState::Unwritten | SeqState::Busy => 0,
        }
    }

    /// Whether the word still holds `seq` after the reader copied the data: an
    /// `Acquire` fence, so the copy's loads are ordered before the load that
    /// follows. `false` for 0 and [`u64::MAX`], which no write publishes.
    #[inline]
    pub fn recheck(&self, seq: u64) -> bool {
        fence(Ordering::Acquire);
        let now = self.0.load(Ordering::Relaxed);
        now == seq && seq != 0 && seq != BUSY
    }
}

impl Default for BlockSeq {
    /// Nothing published.
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(all(test, not(loom)))]
mod tests;
