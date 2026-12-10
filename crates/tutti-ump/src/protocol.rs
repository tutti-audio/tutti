//! The MIDI Protocol of a stream (M2-104 section 7.1.6.2).

use crate::Reserved;

/// The MIDI Protocol of a stream (§7.1.6.2).
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Protocol {
    /// MIDI 1.0 (`0x01`).
    Midi1,
    /// MIDI 2.0 (`0x02`).
    Midi2,
    /// A reserved value, as read.
    Reserved(Reserved),
}

impl Protocol {
    /// The Protocol a byte reads as: `0x01` MIDI 1.0, `0x02` MIDI 2.0, any
    /// other value the reserved raw as read.
    pub(crate) const fn from_raw(raw: u8) -> Self {
        match raw {
            0x01 => Self::Midi1,
            0x02 => Self::Midi2,
            n => Self::Reserved(Reserved::wire(n)),
        }
    }
}
