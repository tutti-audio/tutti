//! A Web MIDI input's messages as UMP, each on the instant the browser stamped it.
//!
//! A `MIDIMessageEvent` carries one complete MIDI 1.0 message (SysEx whole) and a
//! DOMHighResTimeStamp: milliseconds on the page's `performance.now()` clock. The bytes
//! become MIDI 1.0 UMP as a winmm input's do ([`ByteIn`]), and the stamp becomes an
//! `Instant` through a [`Paired`] reading of the page's clock taken as the message is
//! handled, so the handler's own delay is not added to the stamp.

use std::time::Duration;

use tutti_platform::Instant;
use tutti_ump::Ump;

use super::super::legacy_port::bytes::ByteIn;
use super::ports::PortSnapshot;
use crate::InputFault;
use crate::stamp::Paired;

/// The time a DOMHighResTimeStamp of `ms` milliseconds is, or `None` where it is not
/// one (negative or not finite). The one place a browser's float becomes a `Duration`.
pub(in crate::backend) fn dom_time(ms: f64) -> Option<Duration> {
    Duration::try_from_secs_f64(ms / 1000.0).ok()
}

/// What an input does with the messages the browser hands it.
#[derive(Debug)]
pub(in crate::backend) struct Arrivals {
    bytes: ByteIn,
}

impl Arrivals {
    /// An input at the start of its stream.
    pub(in crate::backend) fn new() -> Self {
        Self {
            bytes: ByteIn::new(),
        }
    }

    /// Hands `push` the UMP of the message `data`, stamped `stamp_ms`, seen at `seen`,
    /// each with the instant it arrived: the stamp placed by `paired`, the page's clock
    /// read with `Instant` while the message was handled, and never after `seen`. A stamp
    /// that is not a time (see [`dom_time`]), or no reading of the clock, arrives when
    /// seen.
    pub(in crate::backend) fn deliver(
        &mut self,
        data: &[u8],
        stamp_ms: f64,
        seen: Instant,
        paired: Option<Paired>,
        mut push: impl FnMut(Ump, Instant),
    ) {
        let at = paired
            .zip(dom_time(stamp_ms))
            .map_or(seen, |(paired, stamped)| paired.arrival(stamped).min(seen));
        for ump in self.bytes.long(data) {
            push(ump, at);
        }
    }
}

/// Why an input that reads `port` has stopped, when it has: the browser reports the
/// device gone as the port's state becoming `"disconnected"`.
pub(in crate::backend) fn departed(port: &PortSnapshot) -> Option<InputFault> {
    (!port.connected).then_some(InputFault::DriverClosed)
}
