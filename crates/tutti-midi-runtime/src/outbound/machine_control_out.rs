//! [`MachineControlSender`]: the MIDI Machine Control commands that make a
//! device follow this transport (RP-013 pp.20 and 28), from what the transport
//! did between two looks at it.
//!
//! The sender holds no clock and sends nothing: each [`observe`](MachineControlSender::observe)
//! takes the transport as it is at one frame and returns the message the
//! change since the last look calls for, held inline ([`MmcPayload`]), so a look
//! allocates nothing and can run on the audio thread.
//!
//! - A transport that started sends **PLAY**; one that stopped, **STOP**.
//! - A position that is not where rolling or standing still would have left it
//!   is a locate: **LOCATE (target)** to its time code, and while the transport
//!   rolls (or starts rolling in the same look) **DEFERRED PLAY** after it, so
//!   the device plays once it has got there.
//! - The first look sends nothing: there is no change to report.
//!
//! A stop that also moved the position sends STOP alone. MMC carries no time of
//! its own: the message belongs on the frame the look was made at.
//! [`SyncOut`](crate::SyncOut) looks once per transport segment of a block, so a
//! change on frame `N` of a block is a message on frame `N`.

use tutti_units::{Frame, SampleRate, Seconds};

use super::mtc_stamp::{MtcStamp, NoStamp};
use tutti_midi_protocol::{MmcCommands, MmcPayload, Recipient};

/// Why a look at the transport could not be sent as Machine Control: it moved
/// to a time no frame count holds, or the project has no stamp to state a
/// time code with. The look is taken (the next one compares against it), and
/// nothing is sent.
#[derive(Clone, Copy, Debug, PartialEq, thiserror::Error)]
pub enum NoTimeCode {
    /// The transport moved to a time no frame count holds (NaN, an infinity,
    /// 2^53 frames or more).
    #[error("{0:?} has no time code")]
    Position(Seconds),
    /// The project has no stamp: no timecode, or one at a rate MTC has no
    /// code for.
    #[error(transparent)]
    Stamp(#[from] NoStamp),
}

/// What the transport was at a look.
#[derive(Clone, Copy, Debug)]
struct Seen {
    playing: bool,
    seconds: Seconds,
    frame: Frame,
}

/// Turns the transport's changes into Machine Control commands.
///
/// ```
/// use tutti_midi_protocol::Recipient;
/// use tutti_midi_runtime::{MachineControlSender, MtcStamp};
/// use tutti_music::{SmpteFrameRate, SmpteTimecode};
/// use tutti_units::{Frame, SampleRate, Seconds};
///
/// let stamp = MtcStamp::try_from(Some(SmpteTimecode::origin(SmpteFrameRate::Fps30)));
/// let mut sender = MachineControlSender::new(Recipient::AllCall);
/// let rate = SampleRate::SR_48K;
/// assert_eq!(sender.observe(stamp, false, Seconds::new(0.0), Frame::new(0), rate), Ok(None));
/// let started = sender.observe(stamp, true, Seconds::new(0.0), Frame::new(512), rate).unwrap().unwrap();
/// assert_eq!(started, [0x7F, 0x7F, 0x06, 0x02]);
/// ```
#[derive(Clone, Copy, Debug)]
pub struct MachineControlSender {
    to: Recipient,
    last: Option<Seen>,
}

impl MachineControlSender {
    /// How far a position may be from where it should be before it is a locate:
    /// a millisecond (tutti's choice: it is far over the rounding of a
    /// position, and far under a frame).
    pub const LOCATE_TOLERANCE: Seconds = Seconds::new(0.001);

    /// A sender to `to`.
    #[must_use]
    pub fn new(to: Recipient) -> Self {
        Self { to, last: None }
    }

    /// Sends to `to` from the next look on, keeping what the last look saw:
    /// a change of recipient is no transport change.
    pub(crate) fn retarget(&mut self, to: Recipient) {
        self.to = to;
    }

    /// Forgets the last look: the next one compares against nothing and
    /// sends nothing, as the first of a new sender.
    pub(crate) fn reset(&mut self) {
        self.last = None;
    }

    /// Where the commands go.
    #[must_use]
    pub fn to(&self) -> Recipient {
        self.to
    }

    /// Looks at the transport: whether it `playing`, its position in `seconds`
    /// and the graph `frame` count the look was made at, on a graph at `rate`,
    /// with the `stamp` a Locate states its target from (the project's, lent
    /// each block: a change of stamp is no transport change, since the
    /// position stays the transport's own). The payload of the message the change since the last look calls for, if
    /// any, to be sent on `frame`: pack it with `Sysex7Packets::from_payload`.
    /// Allocates nothing.
    ///
    /// # Errors
    ///
    /// [`NoTimeCode`] when a Locate has no target: the transport moved to a
    /// time no frame count holds ([`NoTimeCode::Position`]) or the project has
    /// no stamp ([`NoTimeCode::Stamp`]). Nothing is sent, and
    /// [`SyncOut`](crate::SyncOut) counts it refused. Play and Stop need no
    /// stamp.
    pub fn observe(
        &mut self,
        stamp: Result<MtcStamp, NoStamp>,
        playing: bool,
        seconds: Seconds,
        frame: Frame,
        rate: SampleRate,
    ) -> Result<Option<MmcPayload>, NoTimeCode> {
        let now = Seen {
            playing,
            seconds,
            frame,
        };
        let Some(before) = self.last.replace(now) else {
            return Ok(None);
        };
        if before.playing && !playing {
            return Ok(Some(MmcCommands::stop().payload(self.to)));
        }
        let expected = if before.playing {
            before.seconds
                + Frame::new(frame.get().saturating_sub(before.frame.get())).to_seconds(rate)
        } else {
            before.seconds
        };
        let moved = (now.seconds - expected).get().abs() > Self::LOCATE_TOLERANCE.get();
        if moved {
            let target = stamp?
                .position(now.seconds)
                .ok_or(NoTimeCode::Position(now.seconds))?;
            Ok(Some(MmcCommands::locate(target, playing).payload(self.to)))
        } else if playing && !before.playing {
            Ok(Some(MmcCommands::play().payload(self.to)))
        } else {
            Ok(None)
        }
    }
}
