//! System Exclusive: a checked complete message, and the one reassembler of
//! SysEx7 packets into such messages.

use core::iter::FusedIterator;

use alloc::boxed::Box;

use crate::field::first_non_seven_bit;
use crate::lanes::LanePool;
use crate::{Message, MessageType, MidiGroup, Sysex7Packet, SysexStatus, U7, Ump};

/// The longest SysEx7 payload (the bytes between `0xF0` and `0xF7`) a host
/// passes a [`SysexAssembler`] as its `max_message` less the two delimiters:
/// 64 KiB. It is this crate's cap on one message, not a limit the spec sets
/// (M2-104 §7.7 states no maximum); an assembler drops and counts a message
/// past its `max_message`.
pub const SYSEX7_MAX_PAYLOAD: usize = 64 * 1024;

/// The first payload byte of a Universal System Exclusive, Non-Real Time
/// message: `0x7E` (M1 p.34), and of every MIDI-CI message (M2-101 §5.2.1).
pub const UNIVERSAL_NON_REAL_TIME: u8 = 0x7E;

/// The first payload byte of a Universal System Exclusive, Real Time message:
/// `0x7F` (M1 p.34).
pub const UNIVERSAL_REAL_TIME: u8 = 0x7F;

/// The payload of an Identity Request to every device, between `F0` and `F7`
/// (M1 p.40): Universal Non-Real Time, device id `7F` (every device should
/// answer, whatever its own device id), General Information `06`, Identity
/// Request `01`.
pub const IDENTITY_REQUEST: [u8; 4] = [UNIVERSAL_NON_REAL_TIME, 0x7F, 0x06, 0x01];

/// The most bytes one SysEx7 packet adds to a buffer: six payload bytes and
/// both delimiters (a `Complete`).
const BYTES_PER_PACKET: usize = 8;

/// A complete MIDI 1.0 System Exclusive message, checked once: it starts with
/// `0xF0`, ends with `0xF7`, and every byte between is 7-bit.
///
/// It borrows its bytes, framed as they appear on a MIDI 1.0 wire. A host that
/// sends one builds it at the edge, and the check is the type's, so no function
/// below it accepts a message with or without its delimiters. Bytes without
/// the delimiters are a [`Sysex7Payload`].
///
/// # Examples
///
/// ```
/// use tutti_ump::{SysexError, SysexMessage};
///
/// let message = SysexMessage::try_from(&[0xF0, 0x7E, 0x7F, 0xF7][..]).unwrap();
/// assert_eq!(message.payload().bytes(), [0x7E, 0x7F]);
/// assert_eq!(SysexMessage::try_from(&[0x7E, 0x7F][..]), Err(SysexError::MissingStart));
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SysexMessage<'a>(&'a [u8]);

/// The bytes between the `0xF0` and `0xF7` of a SysEx7 message, checked once:
/// every byte is 7-bit (M2-104 section 7.7).
///
/// It borrows its bytes, as [`SysexMessage`] does, so it has `try_from`, a const
/// [`of`](Self::of) for literals and [`bytes`](Self::bytes), and no `new` or
/// `get`: a derived range-checked type cannot cover a slice. A host that holds
/// unchecked bytes, a plugin's for one, checks them here, and
/// [`Sysex7Packets::from_payload`] then cannot refuse.
///
/// ```
/// use tutti_ump::{Sysex7Payload, SysexError};
///
/// assert_eq!(Sysex7Payload::of(&[1, 2]).bytes(), [1, 2]);
/// assert_eq!(
///     Sysex7Payload::try_from(&[1, 0x80][..]),
///     Err(SysexError::NotSevenBit { index: 1 })
/// );
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Sysex7Payload<'a>(&'a [u8]);

impl<'a> Sysex7Payload<'a> {
    /// The payload `bytes`, for a literal.
    ///
    /// # Panics
    ///
    /// When a byte is 128 or more.
    #[must_use]
    pub const fn of(bytes: &'a [u8]) -> Self {
        assert!(
            first_non_seven_bit(bytes).is_none(),
            "a SysEx7 payload byte is below 128"
        );
        Self(bytes)
    }

    /// The payload's bytes, none of them 128 or more.
    #[must_use]
    pub const fn bytes(self) -> &'a [u8] {
        self.0
    }
}

impl<'a> TryFrom<&'a [u8]> for Sysex7Payload<'a> {
    type Error = SysexError;

    /// # Errors
    ///
    /// [`SysexError::NotSevenBit`] for the first byte that is 128 or more.
    fn try_from(bytes: &'a [u8]) -> Result<Self, SysexError> {
        match first_non_seven_bit(bytes) {
            Some(index) => Err(SysexError::NotSevenBit { index }),
            None => Ok(Self(bytes)),
        }
    }
}

impl<'a> From<Sysex7Payload<'a>> for &'a [u8] {
    fn from(payload: Sysex7Payload<'a>) -> Self {
        payload.0
    }
}

/// Why bytes are not a System Exclusive message ([`SysexMessage`]) or a SysEx7
/// payload ([`Sysex7Payload`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, thiserror::Error)]
#[non_exhaustive]
pub enum SysexError {
    /// The first byte is not `0xF0` (or there are no bytes).
    #[error("a SysEx message starts with 0xF0")]
    MissingStart,
    /// The last byte is not `0xF7`, or the only byte is the `0xF0`.
    #[error("a SysEx message ends with 0xF7")]
    MissingEnd,
    /// A data byte is 128 or more. `index` counts from the first byte given:
    /// the `0xF0` of a framed message, the first payload byte of a payload.
    #[error("the byte at {index} is 128 or more, so it is not SysEx data")]
    NotSevenBit {
        /// The position of the first byte above `0x7F`.
        index: usize,
    },
}

impl<'a> SysexMessage<'a> {
    /// The whole message, delimiters included.
    #[must_use]
    pub const fn bytes(self) -> &'a [u8] {
        self.0
    }

    /// The message without its `0xF0` and `0xF7`: the payload SysEx7 carries.
    #[must_use]
    pub fn payload(self) -> Sysex7Payload<'a> {
        // Checked in `try_from`: every byte between the delimiters is below 128.
        Sysex7Payload(self.0.split_at(1).1.split_at(self.0.len() - 2).0)
    }

    /// The message as SysEx7 packets on `group` (M2-104 section 7.7): see
    /// [`Sysex7Packets`]: [`Sysex7Packets::from_payload`] of its payload.
    #[must_use]
    pub fn packets(self, group: MidiGroup) -> Sysex7Packets<'a> {
        Sysex7Packets::from_payload(group, self.payload())
    }
}

/// The SysEx7 packets (M2-104 section 7.7) of one payload: the bytes between
/// `0xF0` and `0xF7`, without them. Made by [`SysexMessage::packets`] for a
/// checked message, or by [`Sysex7Packets::from_payload`] for a [`Sysex7Payload`].
///
/// A payload of up to six bytes is one `Complete` packet (an empty one is a
/// `Complete` with no bytes). A longer one is a `Start`, any number of
/// `Continue`, then an `End`, each carrying six bytes except the last, which
/// carries one to six. Nothing is allocated, and the packets carry no timing:
/// the caller pairs each with an offset. [`SysexAssembler`] is the inverse.
///
/// ```
/// use tutti_ump::{MidiGroup, SysexStatus, Sysex7Packets, Sysex7Payload, Message};
///
/// let mut packets = Sysex7Packets::from_payload(MidiGroup::of(0), Sysex7Payload::of(&[1; 7]));
/// assert_eq!(packets.len(), 2);
/// let Ok(Message::Sysex7(_, first)) = packets.next().unwrap().decode() else { unreachable!() };
/// assert_eq!(first.status(), SysexStatus::Start);
/// ```
#[derive(Clone, Debug)]
pub struct Sysex7Packets<'a> {
    group: MidiGroup,
    /// The payload not yet packed.
    rest: Rest<'a>,
    /// Where the run lies in its message.
    part: SysexPart,
    /// Whether a packet has been yielded, so an empty payload is one packet.
    emitted: bool,
}

/// The payload of a [`Sysex7Packets`] run, 7-bit by its owner's type.
#[derive(Clone, Copy, Debug)]
enum Rest<'a> {
    /// A [`Sysex7Payload`]'s bytes.
    Bytes(&'a [u8]),
    /// A part's values, 7-bit by their type.
    Seven(&'a [U7]),
}

impl Rest<'_> {
    const fn is_empty(&self) -> bool {
        self.len() == 0
    }

    const fn len(&self) -> usize {
        match self {
            Self::Bytes(b) => b.len(),
            Self::Seven(s) => s.len(),
        }
    }

    /// The first (up to) six values and what follows them.
    fn split(self) -> ([U7; 6], usize, Self) {
        let mut chunk = [U7::default(); 6];
        let n = self.len().min(6);
        match self {
            Self::Bytes(b) => {
                // Every byte is below 128 by the owner's check, so `masked` drops no bit.
                for (slot, &v) in chunk.iter_mut().zip(&b[..n]) {
                    *slot = U7::masked(v);
                }
                (chunk, n, Self::Bytes(&b[n..]))
            }
            Self::Seven(s) => {
                chunk[..n].copy_from_slice(&s[..n]);
                (chunk, n, Self::Seven(&s[n..]))
            }
        }
    }
}

/// Where a run of SysEx7 packets lies in its message (M2-104 section 7.7): the
/// whole of it, or one of the parts a divided message is sent in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SysexPart {
    /// The whole message.
    Only,
    /// The first part of a divided message.
    First,
    /// A part between the first and the last.
    Middle,
    /// The last part of a divided message.
    Last,
}

impl SysexPart {
    /// Whether the part's first packet is the message's first.
    const fn opens(self) -> bool {
        matches!(self, Self::Only | Self::First)
    }

    /// Whether the part's last packet is the message's last.
    const fn closes(self) -> bool {
        matches!(self, Self::Only | Self::Last)
    }
}

impl<'a> Sysex7Packets<'a> {
    /// The packets of `payload`, a [`SysexMessage`]'s or a checked
    /// [`Sysex7Payload`]. Nothing is masked and nothing is allocated.
    #[must_use]
    pub const fn from_payload(group: MidiGroup, payload: Sysex7Payload<'a>) -> Self {
        Self {
            group,
            rest: Rest::Bytes(payload.0),
            part: SysexPart::Only,
            emitted: false,
        }
    }

    /// The packets of one `part` of a message, `data` being the part's bytes.
    ///
    /// The first packet of a [`First`](SysexPart::First) part is a `Start`
    /// (a `Complete` when the part is [`Only`](SysexPart::Only)), the last
    /// packet of a [`Last`](SysexPart::Last) part an `End`, and every other
    /// packet a `Continue`; each carries six bytes except a part's last, which
    /// carries the rest. A part with no bytes is one packet with none. The
    /// caller sends a divided message's parts in order, `First` through `Last`.
    #[must_use]
    pub fn part(group: MidiGroup, data: &'a [U7], part: SysexPart) -> Self {
        Self {
            group,
            rest: Rest::Seven(data),
            part,
            emitted: false,
        }
    }
}

impl Iterator for Sysex7Packets<'_> {
    type Item = Ump;

    fn next(&mut self) -> Option<Ump> {
        if self.emitted && self.rest.is_empty() {
            return None;
        }
        let (chunk, n, rest) = self.rest.split();
        let status = SysexStatus::of_run(
            !self.part.opens() || self.emitted,
            !rest.is_empty() || !self.part.closes(),
        );
        self.rest = rest;
        self.emitted = true;
        let packet = Sysex7Packet::of_chunk(status, &chunk[..n]);
        Some(Ump::from(Message::Sysex7(self.group, packet)))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let n = match (self.emitted, self.rest.len()) {
            (true, 0) => 0,
            (_, len) => len.div_ceil(6).max(1),
        };
        (n, Some(n))
    }
}

impl ExactSizeIterator for Sysex7Packets<'_> {}
impl FusedIterator for Sysex7Packets<'_> {}

impl<'a> TryFrom<&'a [u8]> for SysexMessage<'a> {
    type Error = SysexError;

    /// # Errors
    ///
    /// [`SysexError::MissingStart`] unless the first byte is `0xF0`,
    /// [`SysexError::MissingEnd`] unless the last is `0xF7` (and it is not the
    /// same byte), and [`SysexError::NotSevenBit`] for the first byte between
    /// them that is 128 or more.
    fn try_from(bytes: &'a [u8]) -> Result<Self, SysexError> {
        let Some((&first, rest)) = bytes.split_first() else {
            return Err(SysexError::MissingStart);
        };
        if first != 0xF0 {
            return Err(SysexError::MissingStart);
        }
        let Some((&0xF7, interior)) = rest.split_last() else {
            return Err(SysexError::MissingEnd);
        };
        match first_non_seven_bit(interior) {
            Some(i) => Err(SysexError::NotSevenBit { index: i + 1 }),
            None => Ok(Self(bytes)),
        }
    }
}

impl<'a> From<SysexMessage<'a>> for &'a [u8] {
    fn from(message: SysexMessage<'a>) -> Self {
        message.0
    }
}

/// Where one complete message lies in its [`SysexAssembler`]'s buffer.
///
/// Valid until the assembler's next [`begin_block`](SysexAssembler::begin_block),
/// and only for the assembler that returned it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SysexRef {
    start: usize,
    len: usize,
}

impl SysexRef {
    /// The message at `start..start + len` of a buffer the caller owns: a
    /// host that copies a SysEx into its own byte arena names it with the
    /// type [`SysexStep::Complete`] hands out.
    ///
    /// The range is the caller's to keep valid. [`SysexAssembler::message`]
    /// reads only refs that assembler made itself, so a ref built here is
    /// read back from the caller's own buffer through [`range`](Self::range).
    #[must_use]
    pub const fn new(start: usize, len: usize) -> Self {
        Self { start, len }
    }

    /// The message's byte range in [`SysexAssembler::bytes`].
    #[must_use]
    pub const fn range(self) -> core::ops::Range<usize> {
        self.start..self.start + self.len
    }

    /// The message's length in bytes, delimiters included.
    #[must_use]
    pub const fn len(self) -> usize {
        self.len
    }

    /// Always false: a complete message holds at least its two delimiters.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.len == 0
    }
}

/// What one packet did to a [`SysexAssembler`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SysexStep {
    /// Not a SysEx7 packet: the caller converts it as usual.
    NotSysex,
    /// A packet taken in with no message to hand on yet: the start or middle
    /// of a message, a packet of one that is being dropped, or one that is not
    /// a well-formed SysEx7 packet.
    Held,
    /// A message completed: its bytes are in the buffer at this place.
    Complete(SysexRef),
}

/// What one Group's SysEx7 stream is doing, when it is doing anything.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Run {
    /// A multi-packet message in lane `lane`: its bytes so far, `0xF0` first,
    /// are the first `len` bytes of the lane.
    Assembling { lane: usize, len: usize },
    /// Dropped and already counted: its remaining packets are skipped up to
    /// its `End`.
    Discarding,
}

impl Run {
    const fn is_assembling(&self) -> bool {
        matches!(self, Self::Assembling { .. })
    }
}

/// Reassembles SysEx7 packets (M2-104 §7.7) into complete `0xF0 .. 0xF7`
/// messages, one stream per Group, inside a buffer the caller provides and
/// that is never grown.
///
/// A consumer that wants whole bytes (a plugin format, which reads one pointer
/// for the whole `process` call; MIDI-CI, which parses a message) feeds each
/// UMP of its stream to [`push`](Self::push), **not only the SysEx7 packets**,
/// and reads a completed message back as a [`SysexMessage`]. The assembler
/// allocates nothing: it owns the buffer `B` (a `Vec<u8>` or boxed slice sized
/// off the audio thread, an array) and uses its length as its room, so a
/// pointer into [`bytes`](Self::bytes) is stable until the next
/// [`begin_block`](Self::begin_block). Size it with
/// `SysexAssembler::room_for`.
///
/// # The rule (M2-104 §7.7.1)
///
/// A System Exclusive stream belongs to its Group, so two Groups' messages
/// interleave freely. On a Group, any other message or UMP of that Group
/// (but a Continue or a System Real Time message) sent between a Start and its
/// End terminates the message, while Groupless messages (MT = 0x0 and 0xF) and
/// those of a different Group may be interspersed. So a message is
/// ended, dropped and counted, by the next UMP of its Group that is not a
/// Continue or a System Real Time message (status `0xF8` to `0xFF` of type
/// `0x1`): a channel voice message, a System Common message, a Flex Data
/// message, a Complete, a Start (which then opens a new message), a SysEx8 or
/// Mixed Data Set UMP. A Utility or UMP Stream message has no Group and ends
/// nothing; neither does a reserved type, which names no Group here.
///
/// # Block contract
///
/// A [`SysexRef`] is valid until the next [`begin_block`](Self::begin_block);
/// read it before then.
///
/// # Policy
///
/// - **At most `lanes` messages are open at once**, one per Group. Each owns a
///   slot of `max_message` bytes in the buffer; a `Start` on a Group while
///   every slot is held by other Groups is dropped whole and counted, and its
///   remaining packets are skipped. A host with one stream (a plugin format
///   with no Group, a MIDI 1.0 byte stream on its one Group) asks for one
///   lane; sixteen holds every Group's message at once, at sixteen messages of
///   room.
/// - **A message spans blocks.** A run left open at the end of a block (of
///   packets: a device callback, an audio block) continues in the next, so a
///   dump longer than one block's packets arrives whole.
/// - **A gap upstream drops every open message, counted.** A queue between the
///   source and this assembler that overflows truncates its block's tail; its
///   owner calls [`lost_tail`](Self::lost_tail) after pushing the kept
///   packets, so the packets of the next block are never spliced onto a run
///   that lost some in between.
/// - **Over capacity, the whole message is dropped and counted**, never
///   truncated: its remaining packets are skipped up to its `End`. The
///   capacity is the `max_message` given to [`new`](Self::new) and the
///   buffer's room.
/// - A `Continue` or `End` with no open message on its Group (its `Start` was
///   dropped, or arrived before this assembler existed) is skipped.
///
/// Each dropped message is counted once in [`dropped`](Self::dropped).
/// [`reset`](Self::reset) drops the open messages too.
///
/// # Memory
///
/// The buffer is the block's completed messages followed by `lanes` slots of
/// `max_message` bytes. A completed message is copied out of its slot, so a
/// pointer handed on is stable for the block while the slot is free for the
/// Group's next message. The messages completed in a block are those open when
/// it began (at most `max_message` bytes each, and each lane's message ends
/// at most once) plus those its packets make (at most eight bytes a packet),
/// so a buffer of `SysexAssembler::room_for(max_message, packets_per_block,
/// lanes)` never runs out for a block of up to that many packets.
#[derive(Debug)]
pub struct SysexAssembler<B> {
    /// The completed messages of this block in the buffer before the lanes,
    /// one run slot per Group.
    pool: LanePool<B, Run>,
    /// Completed messages of this block: `buf[..len]`, within `buf[..pool.base()]`.
    len: usize,
}

impl SysexAssembler<()> {
    /// The buffer length that holds `lanes` open messages of `max_message`
    /// bytes (delimiters included) and, besides them, the completed messages of
    /// a block of `packets_per_block` packets: `max_message` for each message
    /// open when the block began, and eight bytes a packet.
    ///
    /// It is on `SysexAssembler<()>` so that a caller sizing a buffer names no
    /// buffer type: `SysexAssembler::room_for(max, packets, lanes)`.
    #[must_use]
    pub const fn room_for(max_message: usize, packets_per_block: usize, lanes: usize) -> usize {
        (2 * lanes) * max_message + packets_per_block * BYTES_PER_PACKET
    }
}

impl SysexAssembler<Box<[u8]>> {
    /// An assembler over a boxed buffer of [`room_for`](SysexAssembler::room_for)
    /// bytes, for messages of up to `max_message` bytes and blocks of up to
    /// `packets_per_block` packets, with up to `lanes` open at once. It
    /// allocates the buffer once, so call it off the audio thread.
    #[must_use]
    pub fn boxed(max_message: usize, packets_per_block: usize, lanes: usize) -> Self {
        let room = SysexAssembler::room_for(max_message, packets_per_block, lanes);
        Self::new(alloc::vec![0; room].into_boxed_slice(), max_message, lanes)
    }
}

impl<B: AsRef<[u8]> + AsMut<[u8]>> SysexAssembler<B> {
    /// An assembler over `buf` for messages of up to `max_message` bytes,
    /// delimiters included, with up to `lanes` of them open at once (at most
    /// sixteen, one per Group). Its room is `buf`'s length: `lanes` slots of
    /// `max_message` bytes come off its end, as many as fit, and the rest holds
    /// completed messages. An empty buffer drops (and counts) every message.
    #[must_use]
    pub fn new(buf: B, max_message: usize, lanes: usize) -> Self {
        Self {
            pool: LanePool::new(buf, max_message, lanes, Run::is_assembling),
            len: 0,
        }
    }

    /// The longest message this assembler hands on, in bytes.
    #[must_use]
    pub fn max_message(&self) -> usize {
        self.pool.lane_len()
    }

    /// Start a block: forget the last block's completed messages, keeping the
    /// open ones. Call it before pushing a block's packets, after the consumer
    /// has stopped reading the last block's. Never allocates.
    pub fn begin_block(&mut self) {
        self.len = 0;
    }

    /// Take in one UMP of the stream, whatever it is. Never allocates.
    ///
    /// A SysEx7 packet extends or completes its Group's message. Any other UMP
    /// is [`SysexStep::NotSysex`], for the caller to convert as usual, and ends
    /// its Group's open message unless it is a System Real Time message (see
    /// the type's rule). A malformed SysEx7 packet (a length past six, a data
    /// byte of 128 or more) is [`SysexStep::Held`] and has no effect.
    pub fn push(&mut self, ump: Ump) -> SysexStep {
        let (group, packet) = match ump.decode() {
            Ok(Message::Sysex7(group, packet)) => (group, packet),
            Ok(_) => return self.other(ump),
            Err(_) if ump.message_type() == MessageType::Sysex7 => return SysexStep::Held,
            Err(_) => return self.other(ump),
        };
        let payload = packet.data();
        let g = group.index();
        match packet.status() {
            SysexStatus::Complete => {
                self.pool.end(g);
                self.single(payload)
            }
            SysexStatus::Start => {
                self.pool.end(g);
                self.start(g, payload);
                SysexStep::Held
            }
            SysexStatus::Continue => {
                if let Some(Run::Assembling { lane, len }) = self.pool.slot(g) {
                    self.extend(g, lane, len, payload);
                }
                SysexStep::Held
            }
            SysexStatus::End => match self.pool.slot(g) {
                Some(Run::Assembling { lane, len }) => self.finish(g, lane, len, payload),
                Some(Run::Discarding) => {
                    self.pool.clear(g);
                    SysexStep::Held
                }
                None => SysexStep::Held,
            },
        }
    }

    /// An upstream queue dropped packets after the ones just pushed (it
    /// overflowed): drop every open message, counted, so packets of a later
    /// block are not spliced onto one. Call it after pushing a block's kept
    /// packets. Never allocates.
    pub fn lost_tail(&mut self) {
        self.pool.lost_tail();
    }

    /// The consumer was reset: drop the open messages (counted, like any
    /// message that never reaches it) and the block's completed ones. Never
    /// allocates.
    pub fn reset(&mut self) {
        self.lost_tail();
        self.len = 0;
    }

    /// The bytes every [`SysexRef`] of this block indexes. Its address is
    /// stable until the next [`begin_block`](Self::begin_block).
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.pool.buf()[..self.len]
    }

    /// A completed message.
    ///
    /// # Panics
    ///
    /// If `message` is not one this assembler returned this block.
    #[must_use]
    pub fn message(&self, message: SysexRef) -> SysexMessage<'_> {
        SysexMessage::try_from(&self.bytes()[message.range()])
            .expect("a completed message is F0, 7-bit bytes, F7")
    }

    /// Messages dropped whole since this assembler was made (a
    /// [`reset`](Self::reset) does not zero it): longer than
    /// [`max_message`](Self::max_message), ended before their `End` by a later
    /// UMP of their Group, found no free lane, cut by an upstream overflow
    /// ([`lost_tail`](Self::lost_tail)), open at a reset, or one that found the
    /// buffer's room for completed messages full (more packets in one block
    /// than it was sized for).
    #[must_use]
    pub fn dropped(&self) -> u64 {
        self.pool.dropped()
    }

    /// A UMP that is not a well-formed SysEx7 packet.
    fn other(&mut self, ump: Ump) -> SysexStep {
        self.pool.interrupt(ump);
        SysexStep::NotSysex
    }

    /// Open a message on Group `g`: `0xF0`, then `payload`, in a free lane.
    fn start(&mut self, g: usize, payload: &[u8]) {
        let free = self.pool.free_lane(|run| match run {
            Run::Assembling { lane, .. } => Some(*lane),
            Run::Discarding => None,
        });
        let Some(lane) = free else {
            self.pool.set(g, Run::Discarding);
            self.pool.count_drop();
            return;
        };
        let base = self.pool.lane_start(lane);
        self.pool.buf_mut()[base] = 0xF0;
        self.extend(g, lane, 1, payload);
    }

    /// Append `payload` to Group `g`'s message of `len` bytes in `lane`, or,
    /// past the message's capacity (with its `0xF7`), drop it whole and skip
    /// the rest of it.
    fn extend(&mut self, g: usize, lane: usize, len: usize, payload: &[u8]) {
        let new_len = len + payload.len();
        if new_len + 1 > self.max_message() {
            self.pool.set(g, Run::Discarding);
            self.pool.count_drop();
            return;
        }
        let at = self.pool.lane_start(lane) + len;
        self.pool.buf_mut()[at..at + payload.len()].copy_from_slice(payload);
        self.pool.set(g, Run::Assembling { lane, len: new_len });
    }

    /// Close Group `g`'s message with `payload` and `0xF7`, and move it into
    /// the completed messages.
    fn finish(&mut self, g: usize, lane: usize, len: usize, payload: &[u8]) -> SysexStep {
        self.extend(g, lane, len, payload);
        let Some(Run::Assembling { len, .. }) = self.pool.slot(g) else {
            // Over capacity: `extend` dropped it and counted.
            self.pool.clear(g);
            return SysexStep::Held;
        };
        self.pool.clear(g);
        let size = len + 1;
        if self.len + size > self.pool.base() {
            self.pool.count_drop();
            return SysexStep::Held;
        }
        let base = self.pool.lane_start(lane);
        let at = self.len;
        let buf = self.pool.buf_mut();
        buf[base + len] = 0xF7;
        buf.copy_within(base..base + size, at);
        self.len += size;
        SysexStep::Complete(SysexRef {
            start: at,
            len: size,
        })
    }

    /// Complete a one-packet message.
    fn single(&mut self, payload: &[u8]) -> SysexStep {
        let size = payload.len() + 2;
        if size > self.max_message() || self.len + size > self.pool.base() {
            self.pool.count_drop();
            return SysexStep::Held;
        }
        let start = self.len;
        let buf = self.pool.buf_mut();
        buf[start] = 0xF0;
        buf[start + 1..start + 1 + payload.len()].copy_from_slice(payload);
        buf[start + size - 1] = 0xF7;
        self.len += size;
        SysexStep::Complete(SysexRef { start, len: size })
    }
}
