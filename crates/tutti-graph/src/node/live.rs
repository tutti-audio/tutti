//! The two typed ends of one param's cell: [`LiveWriter`] on the control side,
//! [`LiveReader`] in the node.

use std::marker::PhantomData;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use atomic_float::AtomicF64;
use tutti_rt::ParamCell;

use crate::node::declare::{Cells, ParamValue};

/// The control side of a param's cell, read and written as the `T` its row
/// declares: what a controls struct holds.
///
/// It is the same [`ParamCell`] a [`ParamSet`](crate::ParamSet) addresses the
/// row by, so a write through the set, a lane's knob and [`set`](Self::set)
/// land in one place. A clone shares the cell; [`detached`](Self::detached)
/// copies it apart.
pub struct LiveWriter<T: ParamValue> {
    cell: ParamCell,
    value: PhantomData<fn() -> T>,
}

impl<T: ParamValue> LiveWriter<T> {
    /// A cell holding `value`: control thread (allocates).
    #[must_use]
    pub fn new(value: T) -> Self {
        Self {
            cell: ParamCell::from(Arc::new(AtomicF64::new(value.to_cell()))),
            value: PhantomData,
        }
    }

    /// Stores `value`; the node reads it on its next block.
    pub fn set(&self, value: T) {
        self.cell.store(value.to_cell(), Ordering::Release);
    }

    /// The value the cell holds now.
    #[must_use]
    pub fn get(&self) -> T {
        T::from_cell(self.cell.load(Ordering::Acquire))
    }

    /// The node's end of this cell. Clones the `Arc`: control thread.
    #[must_use]
    pub fn reader(&self) -> LiveReader<T> {
        LiveReader {
            cell: self.cell.clone(),
            value: PhantomData,
        }
    }

    /// The untyped cell, shared: what a [`ParamSet`](crate::ParamSet) row
    /// holds. Clones the `Arc`: control thread.
    #[must_use]
    pub fn cell(&self) -> ParamCell {
        self.cell.clone()
    }

    /// A writer over a fresh cell holding the value now: control thread
    /// (allocates).
    #[must_use]
    pub fn detached(&self) -> Self {
        Self {
            cell: self.cell.detached(),
            value: PhantomData,
        }
    }
}

/// A stepped row's cell, as a declaration's row holds it.
impl<T: ParamValue> Cells<T> for &LiveWriter<T> {
    fn base(&self) -> Option<f64> {
        Some(self.get().to_cell())
    }

    fn cell(&self) -> Option<ParamCell> {
        Some(LiveWriter::cell(self))
    }
}

impl<T: ParamValue> Clone for LiveWriter<T> {
    fn clone(&self) -> Self {
        Self {
            cell: self.cell.clone(),
            value: PhantomData,
        }
    }
}

impl<T: ParamValue + std::fmt::Debug> std::fmt::Debug for LiveWriter<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("LiveWriter").field(&self.get()).finish()
    }
}

/// The node's end of a param's cell: [`get`](Self::get) is a wait-free load.
pub struct LiveReader<T: ParamValue> {
    cell: ParamCell,
    value: PhantomData<fn() -> T>,
}

impl<T: ParamValue> LiveReader<T> {
    /// The value the cell holds now: one atomic load, no allocation.
    #[must_use]
    pub fn get(&self) -> T {
        T::from_cell(self.cell.load(Ordering::Acquire))
    }
}

impl<T: ParamValue> Clone for LiveReader<T> {
    fn clone(&self) -> Self {
        Self {
            cell: self.cell.clone(),
            value: PhantomData,
        }
    }
}

impl<T: ParamValue + std::fmt::Debug> std::fmt::Debug for LiveReader<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("LiveReader").field(&self.get()).finish()
    }
}
