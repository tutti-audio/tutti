//! The Bar Accent fields of Set Metronome (M2-104 section 7.5.5).

use core::num::NonZeroU8;

/// The Bar Accent fields of Set Metronome (§7.5.5): how a bar divides.
///
/// The three parts are the beats of each division, and they add up to the
/// beats in the bar. An undivided bar has its beat count in Part 1 and zero in
/// Parts 2 and 3; a bar divided in two has Part 3 zero; a part is never zero
/// before one that is not. The variants hold exactly those shapes, so the
/// message cannot be written with a part after a zero part, or an undivided
/// bar with a second part. A packet of another shape is read as
/// [`Reserved`](Self::Reserved), which only the decoder builds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum BarAccents {
    /// The bar is not divided: Part 1 is the bar's beat count.
    Undivided(NonZeroU8),
    /// The bar is divided in two, like 3 + 2 in 5/4.
    Two(NonZeroU8, NonZeroU8),
    /// The bar is divided in three, like 3 + 3 + 3 or 4 + 4 + 1 in 9/4.
    Three(NonZeroU8, NonZeroU8, NonZeroU8),
    /// A shape §7.5.5 does not have, as read from the wire: Part 1 zero, or a
    /// part after a zero part.
    Reserved(ReservedAccents),
}

impl BarAccents {
    /// The beats in the bar these parts add up to.
    ///
    /// ```
    /// use core::num::NonZeroU8;
    /// use tutti_ump::BarAccents;
    ///
    /// let part = |n| NonZeroU8::new(n).unwrap();
    /// assert_eq!(BarAccents::Three(part(4), part(4), part(1)).beats(), 9);
    /// ```
    #[must_use]
    pub const fn beats(self) -> u16 {
        let [a, b, c] = self.parts();
        a as u16 + b as u16 + c as u16
    }

    /// Part 1, 2 and 3 as the fields carry them, a part the bar does not have
    /// being zero.
    #[must_use]
    pub const fn parts(self) -> [u8; 3] {
        match self {
            Self::Undivided(a) => [a.get(), 0, 0],
            Self::Two(a, b) => [a.get(), b.get(), 0],
            Self::Three(a, b, c) => [a.get(), b.get(), c.get()],
            Self::Reserved(r) => r.parts(),
        }
    }

    /// The accents of three fields, or `None` for a shape §7.5.5 does not
    /// have: Part 1 zero, or a part after a zero part.
    #[must_use]
    pub const fn from_parts(parts: [u8; 3]) -> Option<Self> {
        match (
            NonZeroU8::new(parts[0]),
            NonZeroU8::new(parts[1]),
            NonZeroU8::new(parts[2]),
        ) {
            (Some(a), None, None) => Some(Self::Undivided(a)),
            (Some(a), Some(b), None) => Some(Self::Two(a, b)),
            (Some(a), Some(b), Some(c)) => Some(Self::Three(a, b, c)),
            _ => None,
        }
    }

    /// The accents of the three fields as the wire carried them: a shape
    /// §7.5.5 does not have is kept as [`Reserved`](Self::Reserved).
    pub(crate) const fn wire(parts: [u8; 3]) -> Self {
        match Self::from_parts(parts) {
            Some(accents) => accents,
            None => Self::Reserved(ReservedAccents::wire(parts)),
        }
    }
}

/// The Bar Accent fields of a Set Metronome of a shape M2-104 §7.5.5 does not
/// have (Part 1 zero, or a part after a zero part), read from the wire. Only
/// the decoder builds one, so the rest of the message stays readable and
/// re-encodes exactly, and no sender writes the shape.
///
/// ```compile_fail,E0423
/// use tutti_ump::ReservedAccents;
/// let _ = ReservedAccents([3, 0, 2]);
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(try_from = "[u8; 3]", into = "[u8; 3]"))]
pub struct ReservedAccents([u8; 3]);

// The serde form is the three parts, read back only for a shape §7.5.5 does
// not have.
#[cfg(feature = "serde")]
impl TryFrom<[u8; 3]> for ReservedAccents {
    type Error = &'static str;

    fn try_from(parts: [u8; 3]) -> Result<Self, Self::Error> {
        match crate::BarAccents::from_parts(parts) {
            None => Ok(Self(parts)),
            Some(_) => Err("these accents are a shape §7.5.5 has, not a reserved one"),
        }
    }
}

#[cfg(feature = "serde")]
impl From<ReservedAccents> for [u8; 3] {
    fn from(accents: ReservedAccents) -> Self {
        accents.0
    }
}

impl ReservedAccents {
    pub(crate) const fn wire(parts: [u8; 3]) -> Self {
        Self(parts)
    }

    /// Part 1, 2 and 3 as the wire carried them.
    #[must_use]
    pub const fn parts(self) -> [u8; 3] {
        self.0
    }
}
