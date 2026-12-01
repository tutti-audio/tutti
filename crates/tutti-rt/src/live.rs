//! [`LiveWriter`] and [`LiveReader`]: one handle family for a value the control side
//! writes and the audio thread reads.
//!
//! The value's type says how it crosses, through [`Live`]. A word is any [`AtomicWord`]
//! (a unit, a `bool`, a fieldless enum): the cell is one atomic, a
//! [`set`](LiveWriter::set) is wait-free, and a [`read`](LiveReader::read) returns the
//! value by copy.
//!
//! A word writer is built with [`LiveWriter::new`]. A reader is made only by its writer
//! ([`LiveWriter::reader`]), or by [`LiveReader::fixed`] for a value nothing republishes,
//! both on the control side: they allocate the shared cell's `Arc`.
//!
//! No atomic is new here: a word is an [`AtomicCell`], under its own loom model.

use crate::{AtomicCell, AtomicWord};
use std::sync::Arc;

/// How a value of one type crosses from the control side to the audio thread.
///
/// Implemented once for every [`AtomicWord`], the value being its own marker.
pub trait Live: Sized + Send + Sync + 'static {
    /// What a [`LiveWriter::set`] takes.
    type Value;
    /// The shared cell the control side writes. Cloning shares it.
    type Cell: Clone + Send + Sync;
    /// What the audio thread holds: a handle on the cell, registered on the control side.
    type Reader: Send;
    /// What a block reads.
    type Read<'r>
    where
        Self: 'r;

    /// Replaces the value.
    fn set(cell: &Self::Cell, value: Self::Value);

    /// A reader of `cell`. Control side.
    fn reader(cell: &Self::Cell) -> Self::Reader;

    /// A cell holding `value`. Control side.
    fn cell(value: Self::Value) -> Self::Cell;

    /// The value in force. Audio-thread safe: no allocation, no wait, no free.
    fn read(reader: &mut Self::Reader) -> Self::Read<'_>;
}

impl<T: AtomicWord + Send + Sync + 'static> Live for T {
    type Value = T;
    type Cell = Arc<AtomicCell<T>>;
    type Reader = Arc<AtomicCell<T>>;
    type Read<'r> = T;

    fn set(cell: &Self::Cell, value: T) {
        cell.store(value);
    }

    fn reader(cell: &Self::Cell) -> Self::Reader {
        Arc::clone(cell)
    }

    fn cell(value: T) -> Self::Cell {
        Arc::new(AtomicCell::new(value))
    }

    fn read(reader: &mut Self::Reader) -> T {
        reader.load()
    }
}

/// The control side of a [`Live`] value: sets it, and mints the audio side's readers.
///
/// Cloning shares the cell, so every holder of a writer (a session slot, a UI handle)
/// writes the one value; the last write wins.
///
/// ```
/// use tutti_rt::LiveWriter;
///
/// let on = LiveWriter::new(false);
/// let mut reader = on.reader();
/// on.set(true);
/// assert!(reader.read());
/// ```
pub struct LiveWriter<T: Live>(T::Cell);

impl<T: Live> Clone for LiveWriter<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<T: Live> std::fmt::Debug for LiveWriter<T>
where
    T::Cell: std::fmt::Debug,
{
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("LiveWriter").field(&self.0).finish()
    }
}

impl<T: Live> LiveWriter<T> {
    /// Replaces the value; a reader sees it at its next read. Wait-free for a word.
    ///
    /// # Panics
    ///
    /// For a word, when `value`'s [`AtomicWord`] impl does not decode its own encoding
    /// (a unit built through an unchecked `from_raw` outside its range).
    #[track_caller]
    pub fn set(&self, value: T::Value) {
        T::set(&self.0, value);
    }

    /// A reader of this value, registered here: control side, allocates.
    #[must_use]
    pub fn reader(&self) -> LiveReader<T> {
        LiveReader(T::reader(&self.0))
    }
}

impl<T: AtomicWord + Send + Sync + 'static> LiveWriter<T> {
    /// A word cell holding `value`. Control side: allocates the cell.
    ///
    /// # Panics
    ///
    /// When `T`'s [`AtomicWord`] impl does not decode its own encoding.
    #[must_use]
    #[track_caller]
    pub fn new(value: T) -> Self {
        Self(T::cell(value))
    }

    /// The value now, by copy. Wait-free.
    #[must_use]
    pub fn get(&self) -> T {
        self.0.load()
    }
}

/// The audio side of a [`Live`] value: reads it once per block.
///
/// A word reader clones: every clone reads the same cell.
pub struct LiveReader<T: Live>(T::Reader);

impl<T: Live> Clone for LiveReader<T>
where
    T::Reader: Clone,
{
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<T: Live> std::fmt::Debug for LiveReader<T>
where
    T::Reader: std::fmt::Debug,
{
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("LiveReader").field(&self.0).finish()
    }
}

impl<T: AtomicWord + Send + Sync + 'static> LiveReader<T> {
    /// The value now, from the control side: what a node's fork and a declaration's base
    /// read through `&self`. Wait-free.
    #[must_use]
    pub fn get(&self) -> T {
        self.0.load()
    }
}

impl<T: Live> LiveReader<T> {
    /// A reader of `value` alone, for a value nothing republishes: no writer. Control
    /// side: allocates.
    #[must_use]
    pub fn fixed(value: T::Value) -> Self {
        Self(T::reader(&T::cell(value)))
    }

    /// The value in force, a copy for a word. Wait-free, no allocation, no free.
    pub fn read(&mut self) -> T::Read<'_> {
        T::read(&mut self.0)
    }
}

#[cfg(all(test, not(loom)))]
mod tests;
