//! What the MIDI nodes and the followed device ask of the transport.

use std::any::Any;
use std::sync::{Arc, OnceLock, Weak};
use std::thread::Thread;

use tutti_audio_device::{InputTiming, OutputClock, OutputTiming};
use tutti_graph::Samples;
use tutti_midi_connection::{InputEvent, OutputEvent};
use tutti_rt_lock::Mutex;

use super::SessionTransport;
use crate::events::{Event, EventSender};
use crate::key::NodeId;
use crate::midi_connection::{CloseConnection, NodeConnections};
use crate::midi_output::MidiOutputs;

/// What the transport of a session holds for MIDI devices.
#[derive(Default)]
pub(super) struct SessionMidi {
    pub(super) outputs: MidiOutputs,
    pub(super) node_connections: NodeConnections,
    /// Held while messages for a followed device are sent, so that they go in their order. It is
    /// taken before the transport's lock.
    pub(super) device_send_order: Mutex<()>,
    /// Tells the app what happens to the device that is followed.
    pub(super) followed_notifier: OnceLock<Box<dyn Fn(InputEvent) + Send + Sync>>,
    /// Tells the app what happens to the output to the device that is followed.
    pub(super) controlled_notifier: OnceLock<Box<dyn Fn(OutputEvent) + Send + Sync>>,
    /// The thread that runs the driver, if one does.
    driver_thread: OnceLock<Thread>,
    /// The [`EventSender`] of the session, whose type has that of its ids.
    events: OnceLock<Arc<dyn Any + Send + Sync>>,
}

impl SessionTransport {
    /// Keeps the connection of a node, to close it when the driver is over.
    pub(crate) fn add_node_connection(&self, connection: Weak<dyn CloseConnection>) {
        self.midi.node_connections.add(connection);
    }

    /// Gives the MIDI devices what tells the app of them. It is called once, as the session is
    /// made.
    pub(crate) fn set_event_sender<Id: NodeId>(&self, events: &Arc<EventSender<Event<Id>>>) {
        let _ = self.midi.events.set(Arc::clone(events) as Arc<_>);
        let followed = Arc::clone(events);
        let notify = move |event| followed.send(&Event::FollowedDevice(event));
        let _ = self.midi.followed_notifier.set(Box::new(notify));
        let controlled = Arc::clone(events);
        let notify = move |event| controlled.send(&Event::ControlledDevice(event));
        let _ = self.midi.controlled_notifier.set(Box::new(notify));
    }

    pub(crate) fn set_driver_thread(&self, thread: Thread) {
        // A driver runs once, so there is no other thread.
        let _ = self.midi.driver_thread.set(thread);
    }

    /// Makes the thread that runs the driver look at the follower now. It does not wait, and can
    /// be called from the function of a connection.
    pub(super) fn wake_driver(&self) {
        if let Some(thread) = self.midi.driver_thread.get() {
            thread.unpark();
        }
    }

    /// Takes what happened on the output to the followed device.
    pub(crate) fn controlled_event(&self, event: OutputEvent) {
        if let Some(notify) = self.midi.controlled_notifier.get() {
            notify(event);
        }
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
        state.clock.card().map(OutputClock::input_timing)
    }

    /// Returns the timing of what is sent to a device, or `None` if the session plays on no
    /// device.
    pub(crate) fn output_timing(&self) -> Option<OutputTiming> {
        let state = self.state.lock();
        state.clock.card().map(OutputClock::output_timing)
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
