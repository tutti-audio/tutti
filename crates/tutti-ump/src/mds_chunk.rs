//! The fields of a Mixed Data Set chunk header (M2-104 section 7.9).

use core::num::NonZeroU16;

use tutti_units::Ranged;

use crate::ManufacturerId;

/// The bytes of a Mixed Data Set UMP: a chunk's header is one UMP.
const UMP_BYTES: u16 = 16;
/// The data bytes one payload UMP carries: the UMP less its two prefix bytes
/// (message type, Group, status and MDS id).
pub(crate) const PAYLOAD_BYTES: usize = 14;

/// The size in bytes of a chunk that carries `len` data bytes: its header, and
/// each payload UMP's two prefix bytes with its data.
const fn chunk_bytes(len: usize) -> usize {
    UMP_BYTES as usize + len + 2 * len.div_ceil(PAYLOAD_BYTES)
}
/// The most payload UMPs one chunk holds: its size, header included, is a
/// 16-bit field.
const MAX_UMPS: u16 = (u16::MAX - UMP_BYTES) / UMP_BYTES;

/// The size of a Mixed Data Set chunk in bytes, header included
/// (section 7.9, "Number of Valid Bytes in this Message Chunk").
///
/// A chunk is a header UMP of 16 bytes and then payload UMPs of 16 bytes
/// each, the last one padded: the size counts the bytes of those UMPs, the
/// two prefix bytes of every payload UMP among them. This is the reading of
/// the section's "multiple of 16" and its "16 (header bytes only)". So the
/// smallest chunk is 16 bytes, a header with no payload, and a size that ends
/// one byte into a payload UMP's prefix ([`new`](Self::new) refuses
/// `16 + 16n + 1`) has no data to carry.
///
/// ```
/// use tutti_ump::MdsChunkSize;
///
/// let size = MdsChunkSize::from_data_len(30).unwrap();
/// assert_eq!(size.get(), 16 + 2 * 16 + 4);
/// assert_eq!((size.payload_umps(), size.data_len()), (3, 30));
/// assert_eq!(MdsChunkSize::new(15), None);
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Ranged)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(try_from = "u16", into = "u16"))]
#[ranged(
    error = NotChunkSize,
    what = "a Mixed Data Set chunk size: at least 16, and not one byte into a payload UMP",
    valid = |raw| raw >= UMP_BYTES && (raw - UMP_BYTES) % UMP_BYTES != 1
)]
pub struct MdsChunkSize(u16);

impl MdsChunkSize {
    /// A chunk of a header and no payload: 16 bytes.
    pub const HEADER_ONLY: Self = Self(UMP_BYTES);

    /// The size of a chunk that carries `len` data bytes, or `None` when it
    /// does not fit 16 bits.
    #[must_use]
    pub const fn from_data_len(len: usize) -> Option<Self> {
        let bytes = chunk_bytes(len);
        if bytes > u16::MAX as usize {
            None
        } else {
            Some(Self(bytes as u16))
        }
    }

    /// The payload UMPs that follow the header: as many as it takes to deliver
    /// the size.
    #[must_use]
    pub const fn payload_umps(self) -> u16 {
        (self.0 - UMP_BYTES).div_ceil(UMP_BYTES)
    }

    /// The data bytes the payload UMPs carry: the size less the header and
    /// the prefix of each payload UMP. The rest of the last UMP is padding.
    #[must_use]
    pub const fn data_len(self) -> u16 {
        self.0 - UMP_BYTES - 2 * self.payload_umps()
    }
}

/// How many chunks a set has (section 7.9, "Number of Chunks in Mixed Data
/// Set"): a count, or unknown for streaming data, which the last chunk
/// resolves by declaring its own number.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum MdsChunks {
    /// Zero on the wire: not known yet.
    Unknown,
    /// The count, from 1.
    Of(NonZeroU16),
}

impl MdsChunks {
    /// The count a wire word means: zero is unknown. Every word is one.
    #[must_use]
    pub const fn new(raw: u16) -> Self {
        match NonZeroU16::new(raw) {
            Some(n) => Self::Of(n),
            None => Self::Unknown,
        }
    }

    /// The wire word.
    #[must_use]
    pub const fn get(self) -> u16 {
        match self {
            Self::Unknown => 0,
            Self::Of(n) => n.get(),
        }
    }
}

/// A chunk's number (section 7.9, "Number of This Chunk"): counted from 1, or
/// zero in a final chunk of a set whose data the sender cannot vouch for
/// (section 7.9.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum MdsChunk {
    /// Zero on the wire: the set ends here and its data is not verified.
    Unverified,
    /// The chunk's number, from 1.
    Number(NonZeroU16),
}

impl MdsChunk {
    /// The chunk a wire word means. Every word is one.
    #[must_use]
    pub const fn new(raw: u16) -> Self {
        match NonZeroU16::new(raw) {
            Some(n) => Self::Number(n),
            None => Self::Unverified,
        }
    }

    /// The wire word.
    #[must_use]
    pub const fn get(self) -> u16 {
        match self {
            Self::Unverified => 0,
            Self::Number(n) => n.get(),
        }
    }
}

/// Whose data a Mixed Data Set is: the manufacturer, device and the two sub
/// ids of its header (section 7.9). With a Universal System Exclusive
/// manufacturer id the device id and sub ids are the MMA/AMEI specification's;
/// with a manufacturer's own they are the manufacturer's.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct MdsIdentity {
    /// The 16-bit manufacturer id (section 7.10).
    pub manufacturer: ManufacturerId,
    /// The device id; `0xFFFF` calls every device.
    pub device: u16,
    /// Sub id 1.
    pub sub_id_1: u16,
    /// Sub id 2.
    pub sub_id_2: u16,
}

/// How many payload UMPs a chunk of [`MixedDataPackets`](crate::MixedDataPackets) holds (`1..=4094`):
/// the most a 16-bit chunk size reaches.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Ranged)]
#[ranged(
    error = MdsChunkUmpsOutOfRange,
    what = "within 1..=4094",
    valid = |raw| raw >= 1 && raw <= MAX_UMPS
)]
pub struct MdsChunkUmps(u16);

impl MdsChunkUmps {
    /// The most data bytes such a chunk carries.
    pub(crate) const fn data_len(self) -> usize {
        self.0 as usize * PAYLOAD_BYTES
    }

    /// The first chunk of `data`: its bytes (at most [`data_len`](Self::data_len)),
    /// its size and the bytes after it. A chunk of at most 4094 payload UMPs
    /// is at most `16 + 16 * 4094` bytes, which fits 16 bits.
    pub(crate) fn take(self, data: &[u8]) -> (&[u8], MdsChunkSize, &[u8]) {
        let (chunk, rest) = data.split_at(data.len().min(self.data_len()));
        let size = MdsChunkSize(chunk_bytes(chunk.len()) as u16);
        (chunk, size, rest)
    }
}
