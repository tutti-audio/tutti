//! What the MIDI nodes ask of the transport.

use tutti_audio_device::{InputTiming, OutputClock, OutputTiming};
use tutti_graph::Samples;

use super::SessionTransport;
use crate::midi_output::MidiOutputs;

impl SessionTransport {
    /// Returns the timing of what devices send, or `None` if the session plays on no device.
    pub(crate) fn input_timing(&self) -> Option<InputTiming> {
        let state = self.state.lock();
        state.output_clock.as_ref().map(OutputClock::input_timing)
    }

    /// Returns the timing of what is sent to a device, or `None` if the session plays on no
    /// device.
    pub(crate) fn output_timing(&self) -> Option<OutputTiming> {
        let state = self.state.lock();
        state.output_clock.as_ref().map(OutputClock::output_timing)
    }

    /// Returns how far a node may be ahead of what is heard.
    pub(crate) fn graph_latency(&self) -> Samples {
        self.state.lock().transport.latency()
    }

    /// Returns the nodes that send to MIDI devices.
    pub(crate) fn midi_outputs(&self) -> &MidiOutputs {
        &self.midi_outputs
    }
}
