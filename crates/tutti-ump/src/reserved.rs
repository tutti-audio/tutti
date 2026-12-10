//! A value a spec table reserves, as the decoder reads it.

/// A value a table of M2-104 reserves, read from the wire: a Flex Data address
/// of 2 or 3, a key letter of 8 to 15, a Function Block direction of 0, a
/// controller number Appendix A leaves open, and so on.
///
/// Only the decoder builds one, and the readers of what an operating system
/// reports ([`read_function_block`](crate::read_function_block),
/// [`read_protocol`](crate::read_protocol)), which read it as the decoder does
/// a Function Block Info or a Stream Configuration word. A caller names a
/// reserved value (M2-104 §2.1.3) only by reading one, with the decoder,
/// [`read_function_block`](crate::read_function_block) or
/// [`read_protocol`](crate::read_protocol): every message a caller constructs
/// otherwise encodes a defined value. A message read from the wire keeps its reserved value and
/// re-encodes exactly, so a forwarder passes a later revision's message on
/// unchanged.
///
/// ```compile_fail,E0423
/// use tutti_ump::Reserved;
/// let _ = Reserved(2);
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(try_from = "u8", into = "u8"))]
pub struct Reserved(u8);

// Any `u8` is a reserved raw of some field (a value outside that field's
// table), so the serde form reads back through a conversion that cannot fail;
// `Field` and the decoder-shaped types check it against their own table.
#[cfg(feature = "serde")]
#[allow(
    clippy::infallible_try_from,
    reason = "no `From<raw>`: a value enters through `new` or `wire`; this is the serde form"
)]
impl TryFrom<u8> for Reserved {
    type Error = core::convert::Infallible;

    fn try_from(raw: u8) -> Result<Self, Self::Error> {
        Ok(Self(raw))
    }
}

#[cfg(feature = "serde")]
impl From<Reserved> for u8 {
    fn from(reserved: Reserved) -> u8 {
        reserved.0
    }
}

impl Reserved {
    pub(crate) const fn wire(raw: u8) -> Self {
        Self(raw)
    }

    /// The reserved value as the wire carried it.
    #[must_use]
    pub const fn get(self) -> u8 {
        self.0
    }
}

/// A field a table bounds, as read from the wire: a value in range, or the
/// [`Reserved`] raw outside it. Only the decoder and the readers of an operating
/// system's report ([`read_function_block`](crate::read_function_block)) build the
/// second, so a caller names a reserved raw only by reading one, and a message a
/// receiver read re-encodes exactly.
///
/// ```compile_fail,E0423
/// use tutti_ump::{Field, FunctionBlockId, Reserved};
/// let _: Field<FunctionBlockId> = Field::Reserved(Reserved(40));
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(
    feature = "serde",
    serde(
        try_from = "FieldRepr<T>",
        bound(deserialize = "T: serde::Deserialize<'de> + TryFrom<u8>")
    )
)]
pub enum Field<T> {
    /// A value in range.
    Value(T),
    /// A raw outside the range, as read.
    Reserved(Reserved),
}

impl<T: Copy> Field<T> {
    /// The value, or `None` for a reserved raw.
    #[must_use]
    pub const fn value(self) -> Option<T> {
        match self {
            Self::Value(value) => Some(value),
            Self::Reserved(_) => None,
        }
    }

    /// The field of the checked `value`, or the reserved `raw` it came from.
    pub(crate) const fn read(value: Option<T>, raw: u8) -> Self {
        match value {
            Some(value) => Self::Value(value),
            None => Self::Reserved(Reserved::wire(raw)),
        }
    }

    /// The raw byte: `get` of the value, or the reserved raw.
    pub(crate) fn raw(self, get: impl FnOnce(T) -> u8) -> u8 {
        match self {
            Self::Value(value) => get(value),
            Self::Reserved(reserved) => reserved.get(),
        }
    }
}

impl<T: Copy + TryFrom<u8>> Field<T> {
    /// The field a byte reads as: the value when it is in range, else the
    /// reserved raw as read.
    pub(crate) fn from_raw(raw: u8) -> Self {
        match T::try_from(raw) {
            Ok(value) => Self::Value(value),
            Err(_) => Self::Reserved(Reserved::wire(raw)),
        }
    }
}

impl<T> From<T> for Field<T> {
    fn from(value: T) -> Self {
        Self::Value(value)
    }
}

/// The serde form of a [`Field`], read back through the table's own check.
#[cfg(feature = "serde")]
#[derive(serde::Deserialize)]
enum FieldRepr<T> {
    Value(T),
    Reserved(Reserved),
}

#[cfg(feature = "serde")]
impl<T: TryFrom<u8>> TryFrom<FieldRepr<T>> for Field<T> {
    type Error = &'static str;

    fn try_from(repr: FieldRepr<T>) -> Result<Self, Self::Error> {
        match repr {
            FieldRepr::Value(value) => Ok(Self::Value(value)),
            FieldRepr::Reserved(reserved) if T::try_from(reserved.get()).is_err() => {
                Ok(Self::Reserved(reserved))
            }
            FieldRepr::Reserved(_) => Err("a reserved raw is outside the field's range"),
        }
    }
}
