//! [`EchoWatch`]: tells a clock a session sent from the same clock heard again.

use std::collections::VecDeque;

use tutti_midi_protocol::{Addressed, MmcCommands, MtcFullMessage, Universal, UniversalRead, read};
use tutti_ump::{Flex, FlexTempo, Message, SysexAssembler, SysexStep, System, U14, Ump};
use tutti_units::Seconds;

/// The longest message the watch assembles, delimiters included.
const SYSEX_MAX: usize = 16;
const SYSEX_ROOM: usize = 2 * SYSEX_MAX + 8;

/// How long a sent message is kept: past every window plus block.
const RETAIN: Seconds = Seconds::new(1.0);

/// A message that is one decision of a clock, not a stream: what an echo of
/// is told from a source's own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Decision {
    Start,
    Continue,
    Stop,
    SongPosition(U14),
    FullMessage(MtcFullMessage),
    SetTempo(FlexTempo),
    MachineControl(MmcCommands),
}

/// One Group's stream, assembled to its [`Decision`]s.
#[derive(Debug)]
struct Reader {
    sysex: SysexAssembler<[u8; SYSEX_ROOM]>,
}

impl Reader {
    fn new() -> Self {
        Self {
            sysex: SysexAssembler::new([0; SYSEX_ROOM], SYSEX_MAX, 1),
        }
    }

    /// The decision `ump` completes, if it is one.
    fn read(&mut self, ump: Ump) -> Option<Decision> {
        self.sysex.begin_block();
        match self.sysex.push(ump) {
            SysexStep::Complete(done) => match read(self.sysex.message(done)) {
                UniversalRead::Universal(Addressed {
                    message: Universal::MtcFullMessage(full),
                    ..
                }) => Some(Decision::FullMessage(full)),
                UniversalRead::Universal(Addressed {
                    message: Universal::MachineControl(commands),
                    ..
                }) => Some(Decision::MachineControl(commands)),
                _ => None,
            },
            SysexStep::Held => None,
            SysexStep::NotSysex => match ump.decode() {
                Ok(Message::System(_, System::Start)) => Some(Decision::Start),
                Ok(Message::System(_, System::Continue)) => Some(Decision::Continue),
                Ok(Message::System(_, System::Stop)) => Some(Decision::Stop),
                Ok(Message::System(_, System::SongPosition(position))) => {
                    Some(Decision::SongPosition(position))
                }
                Ok(Message::Flex(_, Flex::SetTempo(tempo))) => Some(Decision::SetTempo(tempo)),
                _ => None,
            },
        }
    }
}

/// Whether a message heard is one the session itself sent just before: its
/// clock coming back on the input it follows.
///
/// A clock follower that is fed its own output chases itself: each locate it
/// makes is a locate the session's clock sends, which comes back and locates
/// again. The watch is given what the session sent ([`sent`](Self::sent)) and
/// what the follower hears ([`heard`](Self::heard)), each with its time on one
/// clock, and says when a heard message repeats a sent one.
///
/// It reads the **decisions** of a clock: Start, Continue, Stop, a Song
/// Position, an MTC Full Message, a Flex Set Tempo and a Machine Control
/// command (a LOCATE with its target time, Play, Stop and Deferred Play: the
/// commands of one message, compared whole, whoever it is addressed to). A heard message is an echo when a sent
/// one of the same content (the kind, the Song Position's value, the Full
/// Message's time, the Set Tempo's field) left at most [`WINDOW`](Self::WINDOW) before it and not
/// after it. A source never repeats one of these unprompted, and a source
/// that answers one the session sent is by cause an echo. Timing Clocks and
/// Quarter Frames are not read: once the follower locks, a source's and the
/// session's carry the same tempo and position, so no timing tells an echo
/// from a peer that follows the session. **A loop that returns only Timing
/// Clocks and Quarter Frames, with Start, Continue, Stop, Song Position and
/// Full Message filtered out on the way, is not found**: it drives the tempo
/// down by the loop's lag a beat (at most 2% a step, `BeatClockFollower`'s trim),
/// and an MTC one locates only past its slip.
///
/// All time is an argument: the watch has no clock.
#[derive(Debug)]
pub struct EchoWatch {
    sent: VecDeque<(Decision, Seconds)>,
    sending: Reader,
    hearing: Reader,
}

impl EchoWatch {
    /// How long after a message left an equal one heard counts as its echo: 50 ms,
    /// and the block the input places its arrival late by
    /// ([`heard`](Self::heard)). Well above the round trip of a USB or an OS port
    /// (a few milliseconds) and of a network link on one LAN, and far below how
    /// often a person or a peer repeats a locate. What the window does not hold is
    /// jitter past it, which is no echo of this watch: a wire that is that late is
    /// a peer.
    pub const WINDOW: Seconds = Seconds::new(0.05);

    /// A watch that has seen nothing.
    #[must_use]
    pub fn new() -> Self {
        Self {
            sent: VecDeque::new(),
            sending: Reader::new(),
            hearing: Reader::new(),
        }
    }

    /// Notes that the session sent `ump` at `at`, the time it left the output
    /// (the render time plus the output's latency).
    pub fn sent(&mut self, ump: Ump, at: Seconds) {
        self.forget(at);
        if let Some(decision) = self.sending.read(ump) {
            self.sent.push_back((decision, at));
        }
    }

    /// Whether `ump`, which the follower heard at `at`, is an echo of a message
    /// the session sent: one of equal content that left at most
    /// [`WINDOW`](Self::WINDOW) plus `block` before it and not after it. `block`
    /// is the length of the input's block: an input places an arrival at the end
    /// of the block it came in, up to a block late.
    pub fn heard(&mut self, ump: Ump, at: Seconds, block: Seconds) -> bool {
        self.forget(at);
        let Some(decision) = self.hearing.read(ump) else {
            return false;
        };
        self.sent.iter().any(|&(sent, left)| {
            sent == decision && left <= at && at - left <= Self::WINDOW + block
        })
    }

    /// Drops what left more than [`RETAIN`] before `at`: far past any window and
    /// block.
    fn forget(&mut self, at: Seconds) {
        while self
            .sent
            .front()
            .is_some_and(|&(_, left)| at - left > RETAIN)
        {
            self.sent.pop_front();
        }
    }
}

impl Default for EchoWatch {
    fn default() -> Self {
        Self::new()
    }
}
