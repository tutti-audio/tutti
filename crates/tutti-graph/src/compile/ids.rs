//! Typed indices: [`Id`], a table index tagged with its kind, and [`Table`],
//! a `Vec` indexed only by its own kind of id.
//!
//! An id is a `u32` underneath, read with `get` (the number) or `index` (the
//! position). Two ids of different kinds do not convert, so an op index cannot
//! index the values and an audio slot cannot name an event slot. An id is not
//! plain data: it has no constructor, no `Pod` or `Zeroable` impl and no
//! public conversion from a number. It is a position in a plan's table, not
//! a minted identity like `tutti_rt::Id`.
//!
//! **An id is minted only by a table of its kind:** [`Table::push`] returns
//! the id of the row it appends, [`TableSlice::ids`] and
//! [`TableSlice::iter_enumerated`] walk the ids of the rows, and
//! [`TableSlice::id`] and [`TableSlice::search_by_key`] return the id of a row
//! that exists, or `None`. The one function that builds an id is private to
//! this module, so no other code mints one, generic or not. So an id is the
//! id of a row of *some* table of its kind, which is a row of the plan's table
//! when it came from that plan; verify does not check a plan's ids against its
//! tables, and a plan assembled from another plan's ids is not covered. Runs
//! of a list are [`Span`](crate::Span)s: made only by the list they index,
//! renamed only by the lowering as the list's elements are, and built by no
//! other code (the empty span is `Default`).
//!
//! ```compile_fail
//! use tutti_graph::{AudioSlotTag, EventSlotTag, Id};
//! fn audio(_: Id<AudioSlotTag>) {}
//! fn event(id: Id<EventSlotTag>) {
//!     audio(id);
//! }
//! ```
//!
//! ```compile_fail
//! use tutti_graph::{Id, OpTag};
//! let _ = Id::<OpTag>(0, std::marker::PhantomData);
//! ```

use bytemuck::TransparentWrapper;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::marker::PhantomData;
use std::ops::{Deref, DerefMut, Index, IndexMut};

/// A `u32` position in a table of rows of kind `K`.
///
/// `K` only names the kind: it is never built, and `Id<K>` is `Copy`, `Eq`,
/// `Ord`, `Hash` and `Send` for every `K`.
pub struct Id<K>(u32, PhantomData<fn(K)>);

impl<K> Id<K> {
    /// The id of row `index`; private, so only a table of `K` mints one.
    fn at(index: usize) -> Self {
        Self(
            u32::try_from(index).expect("a plan table past u32"),
            PhantomData,
        )
    }

    /// The raw value.
    #[must_use]
    #[allow(
        dead_code,
        reason = "the ids only the compiler names read no raw value"
    )]
    pub const fn get(self) -> u32 {
        self.0
    }

    /// The position this id names in its table.
    #[must_use]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

impl<K> Clone for Id<K> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<K> Copy for Id<K> {}

impl<K> PartialEq for Id<K> {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

impl<K> Eq for Id<K> {}

impl<K> PartialOrd for Id<K> {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl<K> Ord for Id<K> {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0.cmp(&other.0)
    }
}

impl<K> Hash for Id<K> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.hash(state);
    }
}

impl<K> fmt::Debug for Id<K> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Id").field(&self.0).finish()
    }
}

impl<K> fmt::Display for Id<K> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// The kind of an op of a plan: a position in
/// [`Plan::ops`](crate::Plan::ops).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OpTag {}

/// The kind of an audio value under construction: a position in the audio
/// values.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum AudioValueTag {}

/// The kind of an event value under construction: a position in the event
/// values.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum EventValueTag {}

/// The kind of an audio slot: a position in the audio arena.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AudioSlotTag {}

/// The kind of an event slot: a position in the event arena.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EventSlotTag {}

/// The kind of a unit of a plan: a position in
/// [`Plan::units`](crate::Plan::units), which is not its place in the unit
/// store ([`UnitIdx`](crate::UnitIdx)).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PlanUnitTag {}

/// The kind of a task: a position in the plan's coarsened task list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TaskTag {}

/// The kind of a PDC delay of audio: a position in
/// [`Plan::audio_delays`](crate::Plan::audio_delays).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AudioDelayTag {}

/// The kind of a PDC delay of events: a position in
/// [`Plan::event_delays`](crate::Plan::event_delays).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EventDelayTag {}

/// The kind of an audio feedback: a position in
/// [`Plan::audio_feedback`](crate::Plan::audio_feedback).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AudioFeedbackTag {}

/// The kind of an event feedback: a position in
/// [`Plan::event_feedback`](crate::Plan::event_feedback).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EventFeedbackTag {}

/// The kind of a tap of a plan: a position in its tap table.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PlanTapTag {}

/// The kind of an event tap of a plan: a position in its event tap table.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PlanEventTapTag {}

/// The kind of a meter of a plan: a position in its meter table.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PlanMeterTag {}

/// A `Vec<T>` that only an `Id<K>` indexes; its rows are read and written through
/// the [`TableSlice`] it derefs to.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct Table<K, T> {
    items: Vec<T>,
    ids: PhantomData<fn(K)>,
}

/// The id at `index`, for a test that needs one without a plan: the id of that
/// row of a table with that many rows.
#[cfg(test)]
pub(crate) fn id_at<K>(index: usize) -> Id<K> {
    Table::<K, ()>::filled(index + 1, ())
        .id(index)
        .expect("a row of the table")
}

/// A slice of rows that only an `Id<K>` indexes: what a hot loop holds as a local,
/// as it held a plain slice before the ids.
#[derive(PartialEq, Eq, Debug, bytemuck::TransparentWrapper)]
#[repr(transparent)]
#[transparent(Rows<T>)]
pub(crate) struct TableSlice<K, T> {
    ids: PhantomData<fn(K)>,
    items: Rows<T>,
}

/// The rows of a [`TableSlice`]; an alias because the derive reads a bracketed
/// type wrongly.
type Rows<T> = [T];

impl<K, T> Default for Table<K, T> {
    fn default() -> Self {
        Self::from(Vec::new())
    }
}

impl<K, T> From<Vec<T>> for Table<K, T> {
    fn from(items: Vec<T>) -> Self {
        Self {
            items,
            ids: PhantomData,
        }
    }
}

impl<K, T> FromIterator<T> for Table<K, T> {
    fn from_iter<It: IntoIterator<Item = T>>(iter: It) -> Self {
        Self::from(iter.into_iter().collect::<Vec<T>>())
    }
}

impl<K, T> Deref for Table<K, T> {
    type Target = TableSlice<K, T>;

    fn deref(&self) -> &TableSlice<K, T> {
        TableSlice::wrap_ref(&self.items)
    }
}

impl<K, T> DerefMut for Table<K, T> {
    fn deref_mut(&mut self) -> &mut TableSlice<K, T> {
        TableSlice::wrap_mut(&mut self.items)
    }
}

impl<K, T> Table<K, T> {
    /// A table of `len` copies of `row`.
    pub(crate) fn filled(len: usize, row: T) -> Self
    where
        T: Clone,
    {
        Self::from(vec![row; len])
    }

    /// Appends a row and returns its id.
    pub(crate) fn push(&mut self, row: T) -> Id<K> {
        let id = Id::at(self.items.len());
        self.items.push(row);
        id
    }
}

impl<K, T> TableSlice<K, T> {
    /// The rows, in id order.
    pub(crate) fn as_slice(&self) -> &[T] {
        &self.items
    }

    /// The rows, mutably, in id order.
    pub(crate) fn as_mut_slice(&mut self) -> &mut [T] {
        &mut self.items
    }

    /// The row count.
    pub(crate) fn len(&self) -> usize {
        self.items.len()
    }

    /// The rows, in id order.
    pub(crate) fn iter(&self) -> std::slice::Iter<'_, T> {
        self.items.iter()
    }

    /// The rows, mutably, in id order.
    pub(crate) fn iter_mut(&mut self) -> std::slice::IterMut<'_, T> {
        self.items.iter_mut()
    }
}

impl<K, T> TableSlice<K, T> {
    /// The row at `id`, if there is one.
    pub(crate) fn get(&self, id: Id<K>) -> Option<&T> {
        self.items.get(id.index())
    }

    /// The id of row `index`, if there is one: the one way an arithmetic
    /// position becomes an id.
    pub(crate) fn id(&self, index: usize) -> Option<Id<K>> {
        (index < self.items.len()).then(|| Id::at(index))
    }

    /// The id of the row whose key is `key`, in a table sorted by `by`.
    pub(crate) fn search_by_key<Q: Ord>(&self, key: &Q, by: impl FnMut(&T) -> Q) -> Option<Id<K>> {
        self.items.binary_search_by_key(key, by).ok().map(Id::at)
    }

    /// Every id, in order.
    pub(crate) fn ids(&self) -> impl DoubleEndedIterator<Item = Id<K>> + use<K, T> {
        (0..self.items.len()).map(Id::at)
    }

    /// Every row with its id, in order.
    pub(crate) fn iter_enumerated(&self) -> impl Iterator<Item = (Id<K>, &T)> {
        self.items
            .iter()
            .enumerate()
            .map(|(i, row)| (Id::at(i), row))
    }
}

impl<K, T> Index<Id<K>> for TableSlice<K, T> {
    type Output = T;

    fn index(&self, id: Id<K>) -> &T {
        &self.items[id.index()]
    }
}

impl<K, T> IndexMut<Id<K>> for TableSlice<K, T> {
    fn index_mut(&mut self, id: Id<K>) -> &mut T {
        &mut self.items[id.index()]
    }
}

impl<K, T> IntoIterator for Table<K, T> {
    type Item = T;
    type IntoIter = std::vec::IntoIter<T>;

    fn into_iter(self) -> Self::IntoIter {
        self.items.into_iter()
    }
}

impl<'t, K, T> IntoIterator for &'t mut Table<K, T> {
    type Item = &'t mut T;
    type IntoIter = std::slice::IterMut<'t, T>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter_mut()
    }
}

impl<'t, K, T> IntoIterator for &'t Table<K, T> {
    type Item = &'t T;
    type IntoIter = std::slice::Iter<'t, T>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<'t, K, T> IntoIterator for &'t mut TableSlice<K, T> {
    type Item = &'t mut T;
    type IntoIter = std::slice::IterMut<'t, T>;

    fn into_iter(self) -> Self::IntoIter {
        self.items.iter_mut()
    }
}

impl<'t, K, T> IntoIterator for &'t TableSlice<K, T> {
    type Item = &'t T;
    type IntoIter = std::slice::Iter<'t, T>;

    fn into_iter(self) -> Self::IntoIter {
        self.items.iter()
    }
}

/// How many times a store slot has been replaced: a plan expects the unit of
/// one generation there.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub(crate) struct Generation(u32);

impl Generation {
    /// The generation with this raw value.
    pub(crate) const fn new(raw: u32) -> Self {
        Self(raw)
    }
}

impl Id<AudioSlotTag> {
    /// The slot every unconnected audio input reads; never written.
    pub const ZERO: Self = Self(0, PhantomData);
}

impl Id<EventSlotTag> {
    /// The slot every unconnected event input reads; never written.
    pub const EMPTY: Self = Self(0, PhantomData);
}
