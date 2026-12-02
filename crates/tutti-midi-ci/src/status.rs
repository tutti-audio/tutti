//! ACK and NAK (M2-101 §5.10 and §5.11, Tables 13 to 16): the two share one
//! body, an original sub-ID#2, a status code and data, five bytes of detail and
//! a text.

use std::vec::Vec;

use tutti_ump::{U7, U14};

use super::pe::{ChunkNo, PeRequestId};
use super::{MessageText, PeTerminator, ProfileId, TimeoutWait};

mod sealed {
    pub trait Sealed {}
}

/// The status of a [`StatusMessage`]: [`AckStatus`] for an ACK (Table 14), or
/// [`NakStatus`] for a NAK (Table 16).
pub trait StatusCode: sealed::Sealed + Copy + Default {
    /// What the message is called: `"Ack"` or `"Nak"`.
    const NAME: &'static str;

    /// The status a status code and data on the wire say.
    fn from_wire(code: U7, data: U7) -> Self;

    /// The status code.
    fn code(self) -> U7;

    /// The status data.
    fn data(self) -> U7;
}

/// An ACK or a NAK (M2-101 §5.10 and §5.11, Tables 13 to 16): the spec lays the
/// two bodies out field for field alike, and what differs is the codes and the
/// sub-ID#2. [`StatusMessage<AckStatus>`] is the positive answer or the notice
/// of an activity under way, such as a Timeout Wait, and its message is defined
/// for mechanisms published elsewhere, whose own specifications explain its use.
/// [`StatusMessage<NakStatus>`] is the answer to a message a device does not
/// understand: everything past its first byte was added in Message Format
/// Version 2, an older device sent an empty NAK, and each absent field reads as
/// zero or empty.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StatusMessage<S: StatusCode> {
    /// `Original Transaction Sub-ID#2 Classification`: the sub-ID#2 of the
    /// message this answers (ACK, §5.10.1), or of the message being NAK'd, 0 if
    /// unknown, which with the other fields links the NAK to the original
    /// Transaction (NAK, §5.11.1).
    pub original_sub_id2: U7,
    /// The status code and its data: why.
    pub status: S,
    /// The details for each Sub ID Classification: 5 bytes whose meaning
    /// depends on the original sub-ID#2 (the Profile ID, or a Property
    /// Exchange stream id and chunk number; reserved for Process
    /// Inquiry). Zero when a transaction has no detail to add.
    pub details: [U7; 5],
    /// The human-readable reason (Message Length and Message Text).
    pub message: MessageText,
}

impl<S: StatusCode> ::std::fmt::Display for StatusMessage<S> {
    fn fmt(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        write!(
            f,
            "{} with status {:#04x}",
            S::NAME,
            self.status.code().get()
        )
    }
}

impl<S: StatusCode> StatusMessage<S> {
    /// A message for the original sub-ID#2 `sub_id2` with a status,
    /// no details and no text.
    #[must_use]
    pub fn new(sub_id2: U7, status: S) -> Self {
        Self {
            original_sub_id2: sub_id2,
            status,
            ..Self::default()
        }
    }

    /// With the 5-byte detail block.
    #[must_use]
    pub fn details(mut self, details: [U7; 5]) -> Self {
        self.details = details;
        self
    }

    /// With a text.
    #[must_use]
    pub fn message(mut self, message: MessageText) -> Self {
        self.message = message;
        self
    }

    /// Whether the five details name `profile` (§5.10.3, §5.11.3) or are zeroes,
    /// which a peer with nothing to name sends.
    pub(crate) fn names_profile(&self, profile: ProfileId) -> bool {
        let bytes = self.details.map(U7::get);
        bytes == profile.to_bytes() || bytes == [0; 5]
    }

    /// The Request ID and chunk number the five details carry for Property
    /// Exchange, or `None` when they are not a Request ID and a chunk number.
    pub(crate) fn pe_request(&self) -> Option<(PeRequestId, Option<ChunkNo>)> {
        let request_id = PeRequestId::new(self.details[0].get())?;
        let chunk = U14::from_le7([self.details[1].get(), self.details[2].get()])?;
        Some((request_id, ChunkNo::new(chunk.get())))
    }

    /// The body of Table 13 or Table 15.
    pub(crate) fn encode_body(&self, out: &mut impl Extend<u8>) {
        out.extend([
            self.original_sub_id2.get(),
            self.status.code().get(),
            self.status.data().get(),
        ]);
        out.extend(self.details.iter().map(|d| d.get()));
        let mut text = Vec::new();
        self.message.encode(&mut text);
        // The length is a 14-bit field; the text of a message we hold
        // is at most 103 bytes, and one read from a peer fits it.
        let len = U14::saturating_from_len(text.len());
        out.extend(len.to_le7());
        out.extend(text.into_iter().take(usize::from(len.get())));
    }

    /// Reads the body, or `None` when it is malformed: a byte with its
    /// top bit set, or a Message Length that runs past the message.
    ///
    /// A body that stops before a field defaults it, as §5.3 has a receiver
    /// read only the fields of the received version.
    pub(crate) fn decode_body(b: &[u8]) -> Option<Self> {
        let status = super::read::status_body(b)?;
        Some(Self {
            original_sub_id2: status.sub_id2,
            status: S::from_wire(status.status_code, status.status_data),
            details: status.details,
            message: status.message,
        })
    }
}

/// An ACK's status code and status data (M2-101 §5.10.2, Table 14).
///
/// A pair the table names is its variant; any other pair is
/// [`Other`](Self::Other), which holds it as it came, so every status read
/// writes back as it was.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum AckStatus {
    /// `0x00`: success, do not retry.
    #[default]
    Ack,
    /// `0x10`: Timeout Wait. The status data is the time to wait.
    TimeoutWait(TimeoutWait),
    /// `0x11`: Flow Control, send the next Chunks (Property Exchange).
    FlowControlNextChunks,
    /// A status code and data the table does not name.
    Other {
        /// The status code.
        code: U7,
        /// The status data.
        data: U7,
    },
}

impl sealed::Sealed for AckStatus {}

impl AckStatus {
    /// The status code.
    #[must_use]
    pub const fn code(self) -> U7 {
        match self {
            Self::Ack => U7::of(0x00),
            Self::TimeoutWait(_) => U7::of(0x10),
            Self::FlowControlNextChunks => U7::of(0x11),
            Self::Other { code, .. } => code,
        }
    }

    /// The status data.
    #[must_use]
    pub const fn data(self) -> U7 {
        match self {
            Self::TimeoutWait(wait) => U7::of(wait.tenths()),
            Self::Ack | Self::FlowControlNextChunks => U7::of(0x00),
            Self::Other { data, .. } => data,
        }
    }
}

impl StatusCode for AckStatus {
    const NAME: &'static str = "Ack";

    fn from_wire(code: U7, data: U7) -> Self {
        match (code.get(), data.get()) {
            (0x00, 0x00) => Self::Ack,
            (0x10, wait) => {
                TimeoutWait::new(wait).map_or(Self::Other { code, data }, Self::TimeoutWait)
            }
            (0x11, 0x00) => Self::FlowControlNextChunks,
            _ => Self::Other { code, data },
        }
    }

    fn code(self) -> U7 {
        Self::code(self)
    }

    fn data(self) -> U7 {
        Self::data(self)
    }
}

/// A NAK's status code and status data (M2-101 §5.11.2, Table 16).
///
/// A pair the table names is its variant; any other pair (including the
/// reserved codes `0x60` to `0x7F`) is [`Other`](Self::Other), which holds it
/// as it came, so every status read writes back as it was.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum NakStatus {
    /// `0x00`: generic failure, do not retry.
    #[default]
    Nak,
    /// `0x01`: the MIDI-CI message is not supported.
    MessageNotSupported,
    /// `0x02`: the MIDI-CI version is not supported.
    VersionNotSupported,
    /// `0x03`: the Channel, Group or Function Block is not in use.
    NotInUse,
    /// `0x04`: the Profile is not supported on the requested Channel, Group
    /// or Function Block.
    ProfileNotSupported,
    /// `0x12`: Flow Control, resend the most recent Chunk.
    ResendLastChunk,
    /// `0x20`: the responder (status data 0) or the initiator (status data 1)
    /// terminates the transaction.
    Terminate(PeTerminator),
    /// `0x21`: Property Exchange Chunks are out of sequence and cannot be
    /// recovered.
    ChunksOutOfSequence,
    /// `0x40`: an error occurred and a retry is recommended.
    Retry,
    /// `0x41`: the message was malformed.
    Malformed,
    /// `0x42`: a timeout has occurred.
    Timeout,
    /// `0x43`: busy, try again after the status data's time.
    Busy(TimeoutWait),
    /// A status code and data the table does not name.
    Other {
        /// The status code.
        code: U7,
        /// The status data.
        data: U7,
    },
}

impl sealed::Sealed for NakStatus {}

impl NakStatus {
    /// The status code.
    #[must_use]
    pub const fn code(self) -> U7 {
        match self {
            Self::Nak => U7::of(0x00),
            Self::MessageNotSupported => U7::of(0x01),
            Self::VersionNotSupported => U7::of(0x02),
            Self::NotInUse => U7::of(0x03),
            Self::ProfileNotSupported => U7::of(0x04),
            Self::ResendLastChunk => U7::of(0x12),
            Self::Terminate(_) => U7::of(0x20),
            Self::ChunksOutOfSequence => U7::of(0x21),
            Self::Retry => U7::of(0x40),
            Self::Malformed => U7::of(0x41),
            Self::Timeout => U7::of(0x42),
            Self::Busy(_) => U7::of(0x43),
            Self::Other { code, .. } => code,
        }
    }

    /// The status data.
    #[must_use]
    pub const fn data(self) -> U7 {
        match self {
            Self::Terminate(PeTerminator::Initiator) => U7::of(0x01),
            Self::Busy(wait) => U7::of(wait.tenths()),
            Self::Other { data, .. } => data,
            _ => U7::of(0x00),
        }
    }
}

impl StatusCode for NakStatus {
    const NAME: &'static str = "Nak";

    fn from_wire(code: U7, data: U7) -> Self {
        let other = Self::Other { code, data };
        match (code.get(), data.get()) {
            (0x00, 0x00) => Self::Nak,
            (0x01, 0x00) => Self::MessageNotSupported,
            (0x02, 0x00) => Self::VersionNotSupported,
            (0x03, 0x00) => Self::NotInUse,
            (0x04, 0x00) => Self::ProfileNotSupported,
            (0x12, 0x00) => Self::ResendLastChunk,
            (0x20, 0x00) => Self::Terminate(PeTerminator::Responder),
            (0x20, 0x01) => Self::Terminate(PeTerminator::Initiator),
            (0x21, 0x00) => Self::ChunksOutOfSequence,
            (0x40, 0x00) => Self::Retry,
            (0x41, 0x00) => Self::Malformed,
            (0x42, 0x00) => Self::Timeout,
            (0x43, wait) => TimeoutWait::new(wait).map_or(other, Self::Busy),
            _ => other,
        }
    }

    fn code(self) -> U7 {
        Self::code(self)
    }

    fn data(self) -> U7 {
        Self::data(self)
    }
}

#[cfg(test)]
mod tests;
