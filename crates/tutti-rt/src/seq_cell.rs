//! [`SeqWriter`] and [`SeqReader`]: a value of type `T` that one thread
//! overwrites in place and any thread reads by copy, without either side
//! allocating, locking or freeing. A sequence lock.
//!
//! Its own module because what it adds over a run of atomics is the reason it
//! exists: a read returns the value of one write, never bytes of two. The
//! `loom` model in `tests/seq_cell_loom.rs` runs this code and checks exactly
//! that.
//!
//! # Why not [`Publisher`](crate::Publisher)
//!
//! `Publisher` hands the audio thread a value the control thread built and
//! frees the retired one on the control thread. A sequence cell is for the other
//! direction: a value the *audio thread* writes each block (a VST2 plugin's
//! `audioMasterGetTime` snapshot), where publishing a fresh allocation and
//! retiring the old one would allocate and free inside the callback.
//!
//! # The storage
//!
//! The value is held as its bytes, in `u64` words: `size_of::<T>()` rounded
//! up to a whole word, the tail of the last word zero. `T` is
//! [`NoUninit`] (its bytes can be copied out: no padding) and
//! [`AnyBitPattern`] (any bytes are a `T`: what a read copies back is one),
//! so the conversion both ways is `bytemuck`'s, and the module has no
//! `unsafe`.
//!
//! # The protocol
//!
//! The sequence is a [`BlockSeq`], its own word beside the value words: zero is
//! "never written", the busy mark is "a write is copying", and the writes
//! number `1, 2, 3, ...`. The words are atomics, each stored and loaded
//! `Relaxed`, so a read racing a write copies stale or mixed words, and the
//! sequence check discards them: there is no data race to make undefined.
//!
//! - **Write:** [`begin`](BlockSeq::begin), store the words,
//!   [`publish`](BlockSeq::publish) the next number.
//! - **Read:** [`state`](BlockSeq::state) (busy → retry), load the words,
//!   [`recheck`](BlockSeq::recheck); the copy stands only if the sequence is
//!   unchanged.
//!
//! The fences and their pairing are `BlockSeq`'s. The cell is two allocations,
//! the sequence and the words, made once in [`SeqWriter::new`]; a write loads
//! through two pointers.

use std::sync::Arc;

use crate::sync::{AtomicU64, Ordering};
use crate::{BlockSeq, SeqState};
use bytemuck::{AnyBitPattern, NoUninit};

/// Bytes per storage word.
const WORD: usize = std::mem::size_of::<u64>();

/// The shared state: the sequence, and `T`'s bytes in whole words. The sequence
/// is unwritten until the first write, then the number of the last write, busy
/// mid-write.
struct Cell {
    seq: Arc<BlockSeq>,
    words: Arc<[AtomicU64]>,
}

impl Clone for Cell {
    fn clone(&self) -> Self {
        Self {
            seq: Arc::clone(&self.seq),
            words: Arc::clone(&self.words),
        }
    }
}

/// A chunk of at most [`WORD`] bytes as one word, its tail zero.
#[inline]
fn word_of(chunk: &[u8]) -> u64 {
    let mut bytes = [0; WORD];
    bytes[..chunk.len()].copy_from_slice(chunk);
    u64::from_ne_bytes(bytes)
}

/// The one writer of a sequence cell holding a `T`: it overwrites the value
/// in place, and every [`SeqReader`] it hands out copies it whole.
///
/// **One writer, structurally.** A `SeqWriter` is not `Clone`, and
/// [`write`](Self::write) takes `&mut self`, so two writes can never
/// overlap: a second writer would let a reader accept bytes of two writes
/// (the sequence going 1, 2, 3, 2 under two writers looks stable to a
/// reader). Readers are unlimited.
///
/// Wait-free on both sides; no allocation after [`new`](Self::new).
///
/// ```
/// use tutti_rt::SeqWriter;
///
/// let mut writer = SeqWriter::<[f64; 2]>::new();
/// let reader = writer.reader();
/// assert_eq!(reader.read(0), Ok(None), "never written");
/// writer.write([1.0, 2.0]);
/// assert_eq!(reader.read(0), Ok(Some([1.0, 2.0])));
/// ```
///
/// A second writer cannot be made:
///
/// ```compile_fail
/// let writer = tutti_rt::SeqWriter::<u64>::new();
/// let second = writer.clone();
/// ```
///
/// Nor can a shared writer write:
///
/// ```compile_fail
/// fn write_shared(writer: &tutti_rt::SeqWriter<u64>) {
///     writer.write(1);
/// }
/// ```
pub struct SeqWriter<T: NoUninit + AnyBitPattern> {
    cell: Cell,
    /// The number of the last completed write: the writer's own copy, so a
    /// write never loads it.
    seq: u64,
    /// What the last write stored, for [`last`](Self::last).
    last: Option<T>,
}

impl<T: NoUninit + AnyBitPattern> SeqWriter<T> {
    /// A cell nothing has been written to, and its writer. Allocates the
    /// shared cell once: a sequence word and
    /// `size_of::<T>()` rounded up to whole words for the value.
    #[must_use]
    pub fn new() -> Self {
        let words = std::mem::size_of::<T>().div_ceil(WORD);
        Self {
            cell: Cell {
                seq: Arc::new(BlockSeq::new()),
                words: (0..words).map(|_| AtomicU64::new(0)).collect(),
            },
            seq: 0,
            last: None,
        }
    }

    /// A read side of this cell. Clone it for more readers.
    pub fn reader(&self) -> SeqReader<T> {
        SeqReader {
            cell: self.cell.clone(),
            _value: std::marker::PhantomData,
        }
    }

    /// Overwrites the value in place. Wait-free; allocates and frees nothing.
    ///
    /// A reader on the writer's own thread, after this returns, reads
    /// `value` on its first copy.
    pub fn write(&mut self, value: T) {
        self.cell.seq.begin();
        for (word, chunk) in self
            .cell
            .words
            .iter()
            .zip(bytemuck::bytes_of(&value).chunks(WORD))
        {
            word.store(word_of(chunk), Ordering::Relaxed);
        }
        // Reaches the busy mark after 2^64 writes: unreachable (a write per
        // nanosecond takes ~585 years), and `publish` refuses it.
        self.seq += 1;
        self.cell.seq.publish(self.seq);
        self.last = Some(value);
    }

    /// What the last [`write`](Self::write) stored, or `None` before the
    /// first: the writer's own copy, so it is never torn and never retries.
    pub fn last(&self) -> Option<T> {
        self.last
    }
}

impl<T: NoUninit + AnyBitPattern> Default for SeqWriter<T> {
    /// Never written.
    fn default() -> Self {
        Self::new()
    }
}

impl<T: NoUninit + AnyBitPattern + std::fmt::Debug> std::fmt::Debug for SeqWriter<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SeqWriter")
            .field("seq", &self.seq)
            .field("last", &self.last)
            .finish()
    }
}

/// A [`SeqReader::read`] gave up: every copy it was allowed overlapped a
/// write. A write has begun (perhaps only the first, still in flight); a
/// later read can succeed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("every copy of the sequence cell overlapped a write")]
pub struct Contended;

/// A read side of a sequence cell: copies the value of one completed
/// [`SeqWriter::write`], never bytes of two. `Clone` for more readers; any
/// thread.
pub struct SeqReader<T> {
    cell: Cell,
    /// `fn() -> T`: a reader hands out `T`s and holds none, so it is `Send`
    /// and `Sync` whatever `T` is (the cell is atomics).
    _value: std::marker::PhantomData<fn() -> T>,
}

impl<T: NoUninit + AnyBitPattern> SeqReader<T> {
    /// The value of the last completed write. Wait-free: at most
    /// `1 + retries` copies, each discarded if a write overlapped it.
    ///
    /// - `Ok(None)`: nothing has been written yet (decided on the first
    ///   load; no retry is spent on it).
    /// - `Ok(Some(value))`: the value one write stored.
    /// - `Err(Contended)`: every copy overlapped a write. A write is a few
    ///   relaxed stores, so a reader that loses this often was descheduled
    ///   rather than raced; the caller chooses how long that is worth trying
    ///   on its thread. A reader on the writer's own thread never sees it.
    ///
    /// # Errors
    ///
    /// [`Contended`], as above.
    pub fn read(&self, retries: usize) -> Result<Option<T>, Contended> {
        for _ in 0..=retries {
            match self.try_read() {
                Attempt::Never => return Ok(None),
                Attempt::Stable(_, copy) => return Ok(Some(copy)),
                Attempt::Torn => crate::sync::spin_loop(),
            }
        }
        Err(Contended)
    }

    /// One copy attempt at the value of the last completed write, with that
    /// write's sequence. Never spins and never retries, so a caller with a
    /// block to finish loses nothing by [`Attempt::Torn`]: it tries again next
    /// block.
    ///
    /// The sequence is nonzero, never the busy mark, and unique to the write: it
    /// grows by one with every write. A caller that keeps the sequence of the last
    /// value it applied tells "already seen" by comparing, and applies a value
    /// only when the sequence differs.
    ///
    /// [`read`](Self::read) is this attempt repeated.
    pub fn try_read(&self) -> Attempt<T> {
        let before = match self.cell.seq.state() {
            SeqState::Unwritten => return Attempt::Never,
            SeqState::Busy => return Attempt::Torn,
            SeqState::Published(before) => before,
        };
        let mut copy = T::zeroed();
        for (chunk, word) in bytemuck::bytes_of_mut(&mut copy)
            .chunks_mut(WORD)
            .zip(&*self.cell.words)
        {
            let bytes = word.load(Ordering::Relaxed).to_ne_bytes();
            chunk.copy_from_slice(&bytes[..chunk.len()]);
        }
        if self.cell.seq.recheck(before) {
            Attempt::Stable(before, copy)
        } else {
            Attempt::Torn
        }
    }
}

/// What one [`SeqReader::try_read`] found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Attempt<T> {
    /// Nothing written.
    Never,
    /// A write was in progress or overlapped the copy.
    Torn,
    /// The sequence of one completed write, and its value.
    Stable(u64, T),
}

impl<T> Clone for SeqReader<T> {
    fn clone(&self) -> Self {
        Self {
            cell: self.cell.clone(),
            _value: std::marker::PhantomData,
        }
    }
}

impl<T> std::fmt::Debug for SeqReader<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SeqReader")
            .field("words", &self.cell.words.len())
            .finish()
    }
}

#[cfg(all(test, not(loom)))]
mod tests;
