//! 7-bit data behind a length field: the data of the Profile Details and Profile
//! Specific Data messages.

use std::vec::Vec;

use tutti_ump::{U7, U14, U28, first_non_seven_bit};

/// Why bytes are not Profile data.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, thiserror::Error)]
pub enum ProfileDataError {
    /// A byte has its top bit set: System Exclusive carries 7-bit data.
    #[error("a data byte has its top bit set")]
    NotSevenBit,
    /// More bytes than the message's length field holds.
    #[error("more data than the length field holds")]
    TooLong,
}

mod sealed {
    pub trait Sealed {}
}

/// The wire field that counts the bytes of a [`SevenBitData`]: [`U14`] or [`U28`].
pub trait LengthField: sealed::Sealed + Copy + Default {
    /// The most bytes the field holds.
    const MAX_LEN: usize;

    /// The field for `len` bytes, or `None` when it holds no more than that.
    fn from_len(len: usize) -> Option<Self>;
}

impl sealed::Sealed for U14 {}

impl LengthField for U14 {
    const MAX_LEN: usize = U14::MAX.get() as usize;

    fn from_len(len: usize) -> Option<Self> {
        U14::from_len(len)
    }
}

impl sealed::Sealed for U28 {}

impl LengthField for U28 {
    const MAX_LEN: usize = U28::MAX.get() as usize;

    fn from_len(len: usize) -> Option<Self> {
        U28::from_len(len)
    }
}

/// 7-bit data whose count a length field `L` carries: the Inquiry Target Data
/// of a Reply to Profile Details Inquiry (§7.7.3, [`U14`], at most 16383 bytes,
/// whose format is the target's) or the data of a Profile Specific Data message
/// (§7.12, [`U28`], at most 2^28 - 1 bytes, whose meaning is the Profile's).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SevenBitData<L: LengthField>(Vec<u8>, L);

impl<L: LengthField> TryFrom<Vec<u8>> for SevenBitData<L> {
    type Error = ProfileDataError;

    /// The data, or why it cannot be carried.
    ///
    /// # Errors
    ///
    /// [`ProfileDataError`] for a byte with its top bit set, or more than
    /// [`MAX_LEN`](Self::MAX_LEN) bytes.
    fn try_from(bytes: Vec<u8>) -> Result<Self, ProfileDataError> {
        let len = L::from_len(bytes.len()).ok_or(ProfileDataError::TooLong)?;
        if first_non_seven_bit(&bytes).is_some() {
            return Err(ProfileDataError::NotSevenBit);
        }
        Ok(Self(bytes, len))
    }
}

impl<L: LengthField> SevenBitData<L> {
    /// The most bytes the length field holds.
    pub const MAX_LEN: usize = L::MAX_LEN;

    /// The bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    /// The length as the wire field that carries it.
    pub(crate) fn wire_len(&self) -> L {
        self.1
    }

    /// The bytes, by value.
    #[must_use]
    pub fn into_bytes(self) -> Vec<u8> {
        self.0
    }
}

impl SevenBitData<U14> {
    /// The four bytes as data: they are 7-bit and fit the length field by type.
    pub(crate) fn of_four(bytes: [U7; 4]) -> Self {
        Self(bytes.map(U7::get).to_vec(), U14::masked(4))
    }
}
