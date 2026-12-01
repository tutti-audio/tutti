//! [`LiveWriter`] and [`LiveReader`]: one handle family for a value the control side
//! writes and the audio thread reads.
//!
//! A value is any [`AtomicWord`] (a unit, a `bool`, a fieldless enum): the cell is one
//! atomic, a [`set`](LiveWriter::set) is wait-free, and a [`read`](LiveReader::read)
//! returns the value by copy.
//!
//! A writer is built with [`LiveWriter::new`]. A reader is made only by its writer
//! ([`LiveWriter::reader`]), or by [`LiveReader::fixed`] for a value nothing republishes,
//! both on the control side: they allocate the shared cell's `Arc`.
//!
//! No atomic is new here: the cell is an [`AtomicCell`], under its own loom model.

use crate::{AtomicCell, AtomicWord};
use std::sync::Arc;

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
/// assert!(reader.get());
/// ```
pub struct LiveWriter<T: AtomicWord>(Arc<AtomicCell<T>>);

impl<T: AtomicWord> Clone for LiveWriter<T> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<T: AtomicWord + std::fmt::Debug> std::fmt::Debug for LiveWriter<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("LiveWriter").field(&self.0).finish()
    }
}

impl<T: AtomicWord> LiveWriter<T> {
    /// A cell holding `value`. Control side: allocates the cell.
    ///
    /// # Panics
    ///
    /// When `T`'s [`AtomicWord`] impl does not decode its own encoding.
    #[must_use]
    #[track_caller]
    pub fn new(value: T) -> Self {
        Self(Arc::new(AtomicCell::new(value)))
    }

    /// Replaces the value; a reader sees it at its next read. Wait-free.
    ///
    /// # Panics
    ///
    /// When `value`'s [`AtomicWord`] impl does not decode its own encoding (a unit
    /// built through an unchecked `from_raw` outside its range).
    #[track_caller]
    pub fn set(&self, value: T) {
        self.0.store(value);
    }

    /// The value now, by copy. Wait-free.
    #[must_use]
    pub fn get(&self) -> T {
        self.0.load()
    }

    /// A reader of this value, registered here: control side, allocates nothing but
    /// the handle.
    #[must_use]
    pub fn reader(&self) -> LiveReader<T> {
        LiveReader(Arc::clone(&self.0))
    }
}

/// The audio side of a [`LiveWriter`]: reads its value once per block.
///
/// A reader clones: every clone reads the same cell.
pub struct LiveReader<T: AtomicWord>(Arc<AtomicCell<T>>);

impl<T: AtomicWord> Clone for LiveReader<T> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<T: AtomicWord + std::fmt::Debug> std::fmt::Debug for LiveReader<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("LiveReader").field(&self.0).finish()
    }
}

impl<T: AtomicWord> LiveReader<T> {
    /// A reader of `value` alone, for a value nothing republishes: no writer. Control
    /// side: allocates.
    #[must_use]
    pub fn fixed(value: T) -> Self {
        Self(Arc::new(AtomicCell::new(value)))
    }

    /// The value in force, by copy. Wait-free, no allocation, no free. Also what a
    /// node's fork and a declaration's base read through `&self`.
    #[must_use]
    pub fn get(&self) -> T {
        self.0.load()
    }
}

#[cfg(all(test, not(loom)))]
mod tests;
