//! [`MidiSet`]: a subset of the sixteen channels or groups, one bit each, over the
//! [`MidiSlot`] its members implement. [`FunctionBlockSet`]: a subset of the thirty-two
//! Function Block numbers.

use core::{
    fmt,
    hash::{Hash, Hasher},
    marker::PhantomData,
};

use crate::{FunctionBlockCount, FunctionBlockId, MidiChannel, MidiGroup};

mod sealed {
    pub trait Sealed {}
}

/// A value that names one of sixteen slots: a [`MidiChannel`] or a [`MidiGroup`].
pub trait MidiSlot: sealed::Sealed + Copy {
    /// The member's slot, 0 to 15.
    fn slot(self) -> u8;

    /// Every member, lowest first.
    fn members() -> impl Iterator<Item = Self> + Clone;
}

impl sealed::Sealed for MidiChannel {}

impl MidiSlot for MidiChannel {
    fn slot(self) -> u8 {
        self.get()
    }

    fn members() -> impl Iterator<Item = Self> + Clone {
        Self::all()
    }
}

impl sealed::Sealed for MidiGroup {}

impl MidiSlot for MidiGroup {
    fn slot(self) -> u8 {
        self.get()
    }

    fn members() -> impl Iterator<Item = Self> + Clone {
        Self::all()
    }
}

/// A subset of the sixteen [`MidiChannel`]s or the sixteen [`MidiGroup`]s, one bit each.
pub struct MidiSet<T>(u16, PhantomData<T>);

impl<T: MidiSlot> MidiSet<T> {
    /// No member.
    pub const EMPTY: Self = Self(0, PhantomData);
    /// All sixteen.
    pub const ALL: Self = Self(u16::MAX, PhantomData);

    /// Adds `item`.
    #[inline]
    pub fn insert(&mut self, item: T) {
        self.0 |= 1 << item.slot();
    }

    /// Removes `item`.
    #[inline]
    pub fn remove(&mut self, item: T) {
        self.0 &= !(1 << item.slot());
    }

    /// Whether `item` is a member.
    #[inline]
    #[must_use]
    pub fn contains(self, item: T) -> bool {
        self.0 >> item.slot() & 1 != 0
    }

    /// Whether there is no member.
    #[inline]
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// The members, lowest first.
    pub fn iter(self) -> impl Iterator<Item = T> + Clone {
        T::members().filter(move |&item| self.contains(item))
    }
}

impl<T> Clone for MidiSet<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for MidiSet<T> {}

impl<T> Default for MidiSet<T> {
    fn default() -> Self {
        Self(0, PhantomData)
    }
}

impl<T> PartialEq for MidiSet<T> {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

impl<T> Eq for MidiSet<T> {}

impl<T> Hash for MidiSet<T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.hash(state);
    }
}

impl<T> fmt::Debug for MidiSet<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("MidiSet")
            .field(&format_args!("{:#018b}", self.0))
            .finish()
    }
}

/// A set of [`FunctionBlockId`]s: 32 bits wide, one for each block number 0 to 31.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct FunctionBlockSet(u32);

impl FunctionBlockSet {
    /// No member.
    pub const EMPTY: Self = Self(0);

    /// Adds `block`.
    #[inline]
    pub const fn insert(&mut self, block: FunctionBlockId) {
        self.0 |= 1 << block.get();
    }

    /// Whether every block numbered below `count` is a member. An Endpoint that
    /// declares `count` blocks numbers them from 0, so this answers whether all of
    /// them are in the set.
    #[must_use]
    pub const fn covers(self, count: FunctionBlockCount) -> bool {
        let n = count.get();
        let below = if n >= 32 { u32::MAX } else { (1u32 << n) - 1 };
        self.0 & below == below
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_function_block_set_covers_the_blocks_below_a_count() {
        let mut set = FunctionBlockSet::EMPTY;
        assert!(set.covers(FunctionBlockCount::of(0)));
        assert!(!set.covers(FunctionBlockCount::of(1)));
        set.insert(FunctionBlockId::of(1));
        assert!(!set.covers(FunctionBlockCount::of(2)));
        set.insert(FunctionBlockId::of(0));
        assert!(set.covers(FunctionBlockCount::of(2)));
        assert!(!set.covers(FunctionBlockCount::of(3)));
        for id in 0..32 {
            set.insert(FunctionBlockId::of(id));
        }
        assert!(set.covers(FunctionBlockCount::MAX));
    }

    #[test]
    fn a_set_holds_each_member_once_and_iterates_them_in_order() {
        let mut set = MidiSet::<MidiChannel>::EMPTY;
        assert!(set.is_empty());
        set.insert(MidiChannel::of(0));
        set.insert(MidiChannel::of(15));
        set.insert(MidiChannel::of(7));
        assert!(set.iter().eq([0, 7, 15].map(MidiChannel::of)));
        set.remove(MidiChannel::of(7));
        assert!(!set.contains(MidiChannel::of(7)));
        assert!(set.contains(MidiChannel::of(15)));
        assert_eq!(MidiSet::<MidiChannel>::ALL.iter().count(), 16);
        assert_eq!(MidiSet::<MidiGroup>::ALL.iter().count(), 16);
        let mut groups = MidiSet::<MidiGroup>::EMPTY;
        groups.insert(MidiGroup::of(3));
        groups.insert(MidiGroup::of(3));
        assert_eq!(groups.iter().count(), 1);
    }
}
