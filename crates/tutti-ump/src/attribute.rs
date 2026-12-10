//! A Note On or Note Off attribute (M2-104 section 7.4.14).

use crate::Pitch;

/// A Note On or Note Off attribute (§7.4.14). An attribute type of `0x00`
/// carries no data. Types `0x10` to `0x1F` are the articulation attributes of
/// the M2-123 Profile; the rest of `0x04` to `0xFF` are reserved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Attribute {
    /// Type `0x00`.
    None,
    /// Type `0x01`: manufacturer specific.
    Manufacturer(u16),
    /// Type `0x02`: specific to the active MIDI-CI Profile.
    Profile(u16),
    /// Type `0x03`: a pitch, on the wire Q7.9 in half-tone units. Encoding
    /// keeps the top 16 bits of the [`Pitch`] ([`Pitch::q7_9`]); a finer
    /// fraction is dropped.
    Pitch(Pitch),
    /// Types `0x10` to `0x1F`: an articulation of the M2-123 Profile, which
    /// [`NoteArticulation`](crate::NoteArticulation) and
    /// [`NoteOffArticulation`](crate::NoteOffArticulation) write.
    Articulation(ArticulationAttribute),
    /// A type neither M2-104 nor a Profile this crate types defines, with its
    /// data: read from the wire, and written by no sender.
    Reserved(ReservedAttribute),
}

impl Attribute {
    /// The attribute type and data as they lie on the wire (M2-104 section 7.4.1).
    pub(crate) const fn wire_parts(self) -> (u8, u16) {
        match self {
            Self::None => (0x00, 0),
            Self::Manufacturer(data) => (0x01, data),
            Self::Profile(data) => (0x02, data),
            Self::Pitch(pitch) => (0x03, pitch.q7_9()),
            Self::Reserved(r) => (r.kind(), r.data()),
            Self::Articulation(a) => (a.kind(), a.data()),
        }
    }

    /// The pitch of an [`Attribute::Pitch`] (§7.4.15.3), or `None` for any other
    /// attribute.
    #[must_use]
    pub const fn pitch(self) -> Option<Pitch> {
        match self {
            Self::Pitch(pitch) => Some(pitch),
            _ => None,
        }
    }
}

/// A Note On or Note Off attribute of an M2-123 articulation type (`0x10` to
/// `0x1F`), with its data. [`NoteArticulation::to_attribute`](crate::NoteArticulation::to_attribute) and
/// [`NoteOffArticulation::to_attribute`](crate::NoteOffArticulation::to_attribute) write one for a defined articulation;
/// the decoder reads one for any type of the range, a reserved Classification
/// included, which `NoteArticulation`'s `TryFrom<Attribute>` then refuses by name.
///
/// ```compile_fail,E0451
/// use tutti_ump::ArticulationAttribute;
/// let _ = ArticulationAttribute { kind: 0x18, data: 0 };
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(try_from = "(u8, u16)", into = "(u8, u16)"))]
pub struct ArticulationAttribute {
    kind: u8,
    data: u16,
}

// The serde form is the `(kind, data)` pair, read back only for a kind of the
// articulation range.
#[cfg(feature = "serde")]
impl TryFrom<(u8, u16)> for ArticulationAttribute {
    type Error = &'static str;

    fn try_from((kind, data): (u8, u16)) -> Result<Self, Self::Error> {
        match kind {
            0x10..=0x1F => Ok(Self { kind, data }),
            _ => Err("an articulation attribute type is 0x10 to 0x1F"),
        }
    }
}

#[cfg(feature = "serde")]
impl From<ArticulationAttribute> for (u8, u16) {
    fn from(attribute: ArticulationAttribute) -> Self {
        (attribute.kind, attribute.data)
    }
}

impl ArticulationAttribute {
    pub(crate) const fn wire(kind: u8, data: u16) -> Self {
        Self { kind, data }
    }

    /// The attribute type, `0x10..=0x1F`.
    #[must_use]
    pub const fn kind(self) -> u8 {
        self.kind
    }

    /// The attribute data.
    #[must_use]
    pub const fn data(self) -> u16 {
        self.data
    }
}

/// A Note On or Note Off attribute of a type that neither M2-104 (Table 8: `0x00`
/// to `0x03`) nor a Profile this crate types (M2-123's `0x10` to `0x1F`) defines,
/// read from the wire with its data. Only the decoder builds one.
///
/// ```compile_fail,E0451
/// use tutti_ump::ReservedAttribute;
/// let _ = ReservedAttribute { kind: 4, data: 0 };
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(try_from = "(u8, u16)", into = "(u8, u16)"))]
pub struct ReservedAttribute {
    kind: u8,
    data: u16,
}

// The serde form is the `(kind, data)` pair, read back only for a kind no
// table defines.
#[cfg(feature = "serde")]
impl TryFrom<(u8, u16)> for ReservedAttribute {
    type Error = &'static str;

    fn try_from((kind, data): (u8, u16)) -> Result<Self, Self::Error> {
        match kind {
            0x04..=0x0F | 0x20..=0xFF => Ok(Self { kind, data }),
            _ => Err("a reserved attribute type is 0x04 to 0x0F or 0x20 to 0xFF"),
        }
    }
}

#[cfg(feature = "serde")]
impl From<ReservedAttribute> for (u8, u16) {
    fn from(attribute: ReservedAttribute) -> Self {
        (attribute.kind, attribute.data)
    }
}

impl ReservedAttribute {
    pub(crate) const fn wire(kind: u8, data: u16) -> Self {
        Self { kind, data }
    }

    /// The attribute type: `0x04..=0x0F` or `0x20..=0xFF`.
    #[must_use]
    pub const fn kind(self) -> u8 {
        self.kind
    }

    /// The attribute data.
    #[must_use]
    pub const fn data(self) -> u16 {
        self.data
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_pitch_attribute_has_a_pitch() {
        assert_eq!(
            Attribute::Pitch(Pitch::from_q7_9(61 << 9)).pitch(),
            Some(Pitch::from_q7_25(61 << 25))
        );
        assert_eq!(Attribute::None.pitch(), None);
        assert_eq!(Attribute::Manufacturer(61 << 9).pitch(), None);
        assert_eq!(
            Attribute::Reserved(ReservedAttribute::wire(4, 1)).pitch(),
            None
        );
    }
}
