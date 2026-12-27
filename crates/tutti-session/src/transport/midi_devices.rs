//! What the MIDI nodes ask of the transport.

use std::time::Duration;

use tutti_audio_device::OutputStatus;
use tutti_audio_device::web_time::Instant;
use tutti_graph::Samples;
use tutti_timeline::tutti_units::Frame;

use super::{SessionTransport, to_samples};
use crate::midi_output::MidiOutputs;

/// Messages from a device that are no older than this keep their distance, however small the buffer
/// of the sound card is.
const MIN_MESSAGE_AGE: Duration = Duration::from_millis(10);

impl SessionTransport {
    /// Returns the frame to play what a device sent at `at`, so that it is heard `delay` after it
    /// was played, or `None` if there is no sound card.
    ///
    /// `delay` is the caller's, and starts as zero. It is changed no more than it has to be, so
    /// that messages keep their distance.
    pub(crate) fn arrival_frame(&self, at: Instant, delay: &mut Samples) -> Option<Frame> {
        let mut state = self.state.lock();
        let earliest = state.next_open_frame();
        let status = state.output_clock.as_ref()?.status()?;
        let heard = status.frame_at(Instant::now());
        let Some((heard, heard_then)) = heard.zip(status.frame_at(at)) else {
            // Nothing is heard yet.
            return Some(earliest);
        };
        let sample_rate = state.transport.transport().sample_rate();
        let max_age = status
            .max_callback
            .max(to_samples(MIN_MESSAGE_AGE, sample_rate));
        // It grows with how long messages take to get here, up to `max_age`. One that took longer
        // was stuck, and does not delay those that come after it.
        let max_delay = earliest.saturating_samples_since(heard) + max_age;
        let needed = earliest.saturating_samples_since(heard_then);
        if needed <= max_delay {
            *delay = needed.max(*delay);
        }
        *delay = (*delay).min(max_delay);
        // While the sound card stalls, the clock runs on without it.
        let latest = earliest + max_age;
        Some((heard_then + *delay).clamp(earliest, latest))
    }

    /// Returns what the device has rendered and what is heard now, or `None` without a device.
    pub(crate) fn output_status(&self) -> Option<OutputStatus> {
        self.state.lock().output_clock.as_ref()?.status()
    }

    /// Returns the nodes that send to MIDI devices.
    pub(crate) fn midi_outputs(&self) -> &MidiOutputs {
        &self.midi_outputs
    }
}
