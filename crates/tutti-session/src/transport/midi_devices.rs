//! What the MIDI nodes and the followed device ask of the transport.

use std::any::Any;
use std::sync::{Arc, OnceLock};

use tutti_audio_device::{InputTiming, OutputClock, OutputTiming};
use tutti_graph::Samples;
use tutti_midi_connection::InputEvent;

use super::SessionTransport;
use crate::events::{Event, EventSender};
use crate::key::NodeId;
use crate::midi_output::MidiOutputs;

/// What the transport of a session holds for MIDI devices.
#[derive(Default)]
pub(super) struct SessionMidi {
    pub(super) outputs: MidiOutputs,
    /// Tells the app what happens to the device that is followed.
    pub(super) followed_notifier: OnceLock<Box<dyn Fn(InputEvent) + Send + Sync>>,
    /// The [`EventSender`] of the session, whose type has that of its ids.
    events: OnceLock<Arc<dyn Any + Send + Sync>>,
}

impl SessionTransport {
    /// Gives the MIDI devices what tells the app of them. It is called once, as the session is
    /// made.
    pub(crate) fn set_event_sender<Id: NodeId>(&self, events: &Arc<EventSender<Event<Id>>>) {
        let _ = self.midi.events.set(Arc::clone(events) as Arc<_>);
        let events = Arc::clone(events);
        let notify = move |event| events.send(&Event::FollowedDevice(event));
        let _ = self.midi.followed_notifier.set(Box::new(notify));
    }

    /// Returns what tells the app of the session with ids of this type.
    pub(crate) fn event_sender<Id: NodeId>(&self) -> Arc<EventSender<Event<Id>>> {
        let events = self.midi.events.get().cloned();
        let events = events.and_then(|events| events.downcast().ok());
        events.expect("a node is planned by the session that its ids are of")
    }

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
        &self.midi.outputs
    }
}
