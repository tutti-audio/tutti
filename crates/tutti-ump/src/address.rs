//! A Group and a Channel within it.

use crate::{MidiChannel, MidiGroup};

/// A Group and a Channel within it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Address {
    /// The Group.
    pub group: MidiGroup,
    /// The Channel in that Group.
    pub channel: MidiChannel,
}

impl Address {
    /// `channel` in the first Group, the Group a single-group sender uses.
    #[inline]
    #[must_use]
    pub const fn first(channel: MidiChannel) -> Self {
        Address {
            group: MidiGroup::FIRST,
            channel,
        }
    }

    /// `channel` in `group`.
    #[inline]
    #[must_use]
    pub const fn new(group: MidiGroup, channel: MidiChannel) -> Self {
        Address { group, channel }
    }

    /// The Group and Channel as one table index, `0..256`: the group's
    /// [`index`](MidiGroup::index) times sixteen, plus the channel's.
    #[inline]
    #[must_use]
    pub const fn index(self) -> usize {
        self.group.index() * MidiChannel::COUNT as usize + self.channel.index()
    }

    /// The address at table position `index` ([`index`](Self::index)'s
    /// inverse), or `None` from 256 up.
    #[inline]
    #[must_use]
    pub const fn from_index(index: usize) -> Option<Self> {
        if index < 256 {
            Some(Self::from_lane(index as u8))
        } else {
            None
        }
    }

    /// The address of the table position `lane`: the Group in its high four
    /// bits, the Channel in its low four.
    #[inline]
    pub(crate) const fn from_lane(lane: u8) -> Self {
        Address {
            group: MidiGroup::masked(lane >> 4),
            channel: MidiChannel::masked(lane),
        }
    }
}

/// A channel in the first Group, as [`Address::first`].
impl From<MidiChannel> for Address {
    #[inline]
    fn from(channel: MidiChannel) -> Self {
        Address::first(channel)
    }
}
