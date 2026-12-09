//! A channel of one protocol, as a table position.

use tutti_units::Ranged;

use crate::{Address, Protocol};

/// A channel of one protocol: the position of a (protocol, Group, Channel) in a
/// table of 512 entries, MIDI 1.0 lanes first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Ranged)]
#[ranged(error = GroupChannelIndexOutOfRange, what = "within 0..512", valid = |raw| raw < 512)]
pub struct GroupChannelIndex(u16);

impl GroupChannelIndex {
    /// How many lanes there are: two protocols, sixteen Groups, sixteen Channels.
    pub const COUNT: usize = 512;

    /// The lane of `address` in `protocol`, or `None` for a protocol that has
    /// no channel voice message ([`Protocol::Reserved`]).
    #[must_use]
    pub const fn at(protocol: Protocol, address: Address) -> Option<Self> {
        match protocol {
            Protocol::Midi1 => Some(Self(address.index() as u16)),
            Protocol::Midi2 => Some(Self(256 + address.index() as u16)),
            Protocol::Reserved(_) => None,
        }
    }

    /// Every lane, in table order.
    ///
    /// ```
    /// use tutti_ump::GroupChannelIndex;
    ///
    /// assert_eq!(GroupChannelIndex::all().count(), GroupChannelIndex::COUNT);
    /// assert_eq!(GroupChannelIndex::all().next().map(GroupChannelIndex::index), Some(0));
    /// ```
    pub fn all() -> impl Iterator<Item = GroupChannelIndex> {
        (0..Self::COUNT as u16).map(GroupChannelIndex)
    }

    /// The table position, `0..`[`COUNT`](Self::COUNT).
    #[must_use]
    pub const fn index(self) -> usize {
        self.0 as usize
    }

    /// The protocol: [`Protocol::Midi1`] or [`Protocol::Midi2`].
    #[must_use]
    pub const fn protocol(self) -> Protocol {
        if self.0 >= 256 {
            Protocol::Midi2
        } else {
            Protocol::Midi1
        }
    }

    /// The Group and Channel.
    #[must_use]
    pub const fn address(self) -> Address {
        Address::from_lane((self.0 & 0xff) as u8)
    }
}
