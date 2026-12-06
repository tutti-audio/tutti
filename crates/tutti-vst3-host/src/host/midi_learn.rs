//! VST3 `IMidiLearn` support: forwarding live MIDI-CC input to the plugin so it
//! can bind the next incoming controller to the parameter the user is editing.
//!
//! The SDK pins `IMidiLearn::onLiveMIDIControllerInput` as a **UI-thread** call
//! (`[UI-thread & (Initialized | Connected)]` in `ivstmidilearn.h`), and the plugin
//! decides for itself whether it is learning, answering `kResultFalse` when it is
//! not. But the host only *sees* incoming controllers on the **realtime audio
//! thread** (in [`super::midi_mapping`]). Those two facts are the entire design:
//!
//! - **Capture (RT thread):** every live controller the plugin node did not map
//!   (Control Change, channel pressure, pitch bend; Group 1, so event bus 0 only)
//!   is pushed to a bounded [`ring`]: wait-free and allocation-free. No operation
//!   of the app gates it. A push into a full ring is refused, never waited on,
//!   and counted in [`Losses`] (the newest is the one lost).
//! - **Forward (main thread):** [`Vst3Loaded::flush_edits`](tutti_plugin_types::EditPasses::flush_edits)
//!   and [`Vst3Loaded::poll_plugin_notifications`](super::loaded::Vst3Loaded::poll_plugin_notifications)
//!   drain the ring and make the actual `onLiveMIDIControllerInput` call,
//!   honouring the SDK's threading contract.
//!
//! A producer exists only for a plugin whose controller answers `IMidiLearn`.
//! Each activation builds a fresh ring and replaces the consumer's reader, so a
//! controller still pending at re-activation is dropped, not forwarded; the loss
//! count is cumulative over the instance's life across activations.

use tutti_rt::{Overflow, RingReader, RingWriter, Tally, TallyWriter, ring, tally};
use tutti_ump::MidiChannel;
use tutti_units::Losses;
use tutti_vst3_ffi::MidiLearn;

/// Bound on the in-flight controller ring. Learning only needs a recent
/// controller, so a small ring is plenty; a push that finds it full is refused
/// (the unread ones stay) and counted.
const CC_QUEUE_CAPACITY: usize = 64;

/// A captured live controller: `(channel, controller_number)`. The value is
/// irrelevant for learning: the plugin only needs to know *which* controller
/// moved.
type CapturedCc = (i16, i16);

/// RT-thread half: captures live controllers into the ring. Lives in the audio
/// scratch ([`super::instance`]'s `AudioIO`) so the process loop reaches it
/// allocation-free.
///
/// Made by [`MidiLearnConsumer::producer`] at activation time (the consumer
/// outlives it: it is built at load, the producer exists only while the plugin
/// is active).
pub(super) struct MidiLearnProducer {
    writer: RingWriter<CapturedCc>,
    dropped: TallyWriter<Losses>,
}

impl MidiLearnProducer {
    /// Captures a single live controller `(channel, controller)`. Allocation-free
    /// (a push into the preallocated ring); a full ring refuses the push rather
    /// than blocking the audio thread, and the refusal is counted as lost.
    ///
    /// `controller` is a VST3 `ControllerNumbers` index (0-127 plus the
    /// synthetic aftertouch/pitch-bend slots) passed through verbatim; the
    /// plugin decides what it accepts.
    #[inline]
    pub(super) fn capture(&mut self, channel: MidiChannel, controller: usize) {
        if self
            .writer
            .push((i16::from(channel.get()), controller as i16))
            .is_err()
        {
            self.dropped.add(Losses::lost(1));
        }
    }
}

/// Main-thread half: forwards captured controllers to the plugin's
/// `IMidiLearn`. Lives in [`super::loaded::Vst3Loaded`], built once at load and
/// surviving activate/deactivate cycles, each of which takes a fresh
/// [`producer`](Self::producer) for the audio scratch.
pub(super) struct MidiLearnConsumer {
    controller: Option<MidiLearn>,
    reader: RingReader<CapturedCc>,
    dropped: Tally<Losses>,
}

impl MidiLearnConsumer {
    /// Builds the consumer from the plugin's `IMidiLearn` (queried off
    /// `IEditController`), or `None` if the plugin does not implement it, in
    /// which case no producer is made and nothing is forwarded.
    pub(super) fn new(controller: Option<MidiLearn>) -> Self {
        let (_, reader) = ring(CC_QUEUE_CAPACITY, Overflow::Refuse);
        Self {
            controller,
            reader,
            dropped: tally(),
        }
    }

    /// The RT-side [`MidiLearnProducer`] for this activation, or `None` for a
    /// plugin without `IMidiLearn`. It writes into a fresh ring whose reader
    /// replaces this consumer's: a controller still pending from the earlier
    /// activation is dropped, uncounted, with the old reader.
    pub(super) fn producer(&mut self) -> Option<MidiLearnProducer> {
        self.controller.is_some().then(|| self.open())
    }

    fn open(&mut self) -> MidiLearnProducer {
        let (writer, reader) = ring(CC_QUEUE_CAPACITY, Overflow::Refuse);
        self.reader = reader;
        MidiLearnProducer {
            writer,
            dropped: self.dropped.writer(),
        }
    }

    /// The controllers the capture lost to a full ring, over the instance's life
    /// and across activations; never reset.
    pub(super) fn dropped(&self) -> Losses {
        self.dropped.get()
    }

    /// Drains every captured controller and forwards it to the plugin's
    /// `IMidiLearn` on this (main/UI) thread, honouring the SDK's threading
    /// contract. Without an `IMidiLearn` the drain still runs and nothing is
    /// forwarded. Returns the number drained.
    pub(super) fn forward_pending(&mut self) -> usize {
        let mut count = 0;
        while let Some((channel, cc)) = self.reader.pop() {
            // busIndex 0: a live controller is reported against the first event
            // bus, the same contract IMidiMapping uses (see midi_mapping.rs).
            if let Some(controller) = self.controller.as_ref() {
                controller.live_controller_input(channel, cc);
            }
            count += 1;
        }
        count
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// **A controller the ring cannot hold is lost and counted, without panicking
    /// or allocating, and the count keeps accumulating across activations**:
    /// four times the capacity sent loses all but the capacity, and a second
    /// `producer` replaces the ring without resetting the count.
    #[test]
    fn overflow_drops_without_panic() {
        let mut consumer = MidiLearnConsumer::new(None);
        let sent = CC_QUEUE_CAPACITY * 4;
        let mut producer = consumer.open();
        for i in 0..sent {
            producer.capture(MidiChannel::of(0), i % 128);
        }
        let held = consumer.forward_pending();
        assert_eq!(
            held, CC_QUEUE_CAPACITY,
            "the ring holds exactly its capacity"
        );
        assert_eq!(
            consumer.dropped(),
            Losses::lost((sent - held) as u64),
            "every controller the ring could not hold is counted"
        );

        let mut second = consumer.open();
        for i in 0..sent {
            second.capture(MidiChannel::of(0), i % 128);
        }
        let held_again = consumer.forward_pending();
        assert_eq!(
            consumer.dropped(),
            Losses::lost((2 * sent - held - held_again) as u64),
            "the count carries over a new activation"
        );
    }
}
