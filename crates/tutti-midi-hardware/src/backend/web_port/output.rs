//! A Web MIDI output's UMP as MIDI 1.0 bytes, each sent with the time the browser holds it to.
//!
//! `MIDIOutput.send(data, timestamp)` takes one complete message and a
//! DOMHighResTimeStamp (milliseconds on `performance.now()`): the browser holds the
//! message until then, and sends at once when the stamp is 0 or past. So the output has
//! no timer of its own: each packet goes to the browser as it is taken, as to ALSA's
//! queue, with the instant it is due as the page's clock reads it ([`Paired`]).

use std::time::Duration;

use tutti_midi_runtime::{Outgoing, SendAt, Taken};
use tutti_rt::{Counter, CounterWriter, counter};
use tutti_units::Losses;

use super::super::legacy_port::bytes::{ByteOut, Wire};
use super::failure::SendFailure;
use crate::stamp::Paired;

/// The milliseconds a DOMHighResTimeStamp of the clock's reading `time` is.
pub(in crate::backend) fn dom_ms(time: Duration) -> f64 {
    time.as_secs_f64() * 1000.0
}

/// An output's translation of UMP to the messages `send` takes, and what it could not send.
#[derive(Debug)]
pub(in crate::backend) struct Outbound {
    bytes: ByteOut,
    failed: CounterWriter<Losses>,
}

/// What an [`Outbound`] could not send.
#[derive(Debug)]
pub(in crate::backend) struct Counts {
    unrepresentable: Counter<Losses>,
    failed: Counter<Losses>,
}

impl Counts {
    /// The messages with no MIDI 1.0 form and the sends the browser did not make.
    pub(in crate::backend) fn total(&self) -> Losses {
        self.unrepresentable.get() + self.failed.get()
    }
}

impl Outbound {
    /// A translation with no message open, and the counts of what it could not send.
    pub(in crate::backend) fn new() -> (Self, Counts) {
        let (bytes, unrepresentable) = ByteOut::new();
        let (failed, count) = counter();
        (
            Self { bytes, failed },
            Counts {
                unrepresentable,
                failed: count,
            },
        )
    }

    /// Hands `send` each message of `events` as bytes, with the clock reading it is due
    /// at (`None` to go at once), and takes them all: a message the browser refuses is
    /// counted, and it is not sent again.
    ///
    /// `pair` is read once, at the first packet that has a time: the page's clock
    /// against `Instant`, for the batch ([`Paired`]).
    pub(in crate::backend) fn queue(
        &mut self,
        events: &[Outgoing],
        pair: impl Fn() -> Option<Paired>,
        mut send: impl FnMut(&[u8], Option<Duration>) -> Result<(), SendFailure>,
    ) -> Taken {
        let mut paired = None;
        let mut taken = Taken::NONE;
        for message in Outgoing::messages(events) {
            taken = taken.through(message);
            for packet in message.packets() {
                let due = match packet.send {
                    SendAt::Now => None,
                    SendAt::At(at) => {
                        let paired = paired.get_or_insert_with(&pair);
                        paired.and_then(|paired| paired.departure(at))
                    }
                };
                let sent = self.bytes.encode(packet.ump, |wire| match wire {
                    Wire::Short(ump) => match ump.midi1_bytes() {
                        Some(bytes) => send(bytes.as_slice(), due),
                        None => Err(SendFailure::Invalid),
                    },
                    Wire::Long(message) => send(message.into(), due),
                });
                if let Err(failure) = sent {
                    self.failed.add(failure.losses());
                }
            }
        }
        taken
    }
}
