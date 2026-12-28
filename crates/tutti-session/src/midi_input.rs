//! MIDI keyboards and controllers as nodes.

use std::fmt;
use std::num::NonZeroUsize;
use std::sync::Arc;

use tutti_audio_device::InputTiming;
use tutti_graph::{Frame, RenderMode};
use tutti_midi_connection::tutti_midi_os::{Error, Port, PortId};
use tutti_midi_connection::web_time::Instant;
use tutti_midi_connection::{
    ConnectionState as MidiState, InputConfig, InputConnection, InputEvent, Ports,
};
use tutti_nodes_inlet::{EventInlet, EventInletWriter};
use tutti_param::{Controls, ParamList};
use tutti_rt_lock::Mutex;
use tutti_timeline::tutti_units::Losses;
use tutti_ump::Ump;

use crate::events::Event;
use crate::key::{Key, NodeId};
use crate::midi_connection::{NodeConnection, event_sender};
use crate::midi_output::may_end_a_note;
use crate::patch::{BuiltNode, NodeContext, Patch, PlanError, PlannedNode, RunningNode};
use crate::transport::SessionTransport;

/// How many keyboards have a queue of their own into the node. More of them share.
const WRITERS: NonZeroUsize = NonZeroUsize::new(8).expect("not zero");

/// How many messages of a keyboard can wait for the next block. With this, the writers cost an input
/// about 370 kB.
const CAPACITY: usize = 128;

/// Makes a patch with one node that plays what comes from MIDI keyboards and other controllers.
///
/// It has one event output, to [wire](crate::wire) to a synthesizer or to a node that changes
/// notes. `config` chooses one device or all of them, also those that are plugged in later. `ports`
/// are the MIDI ports of the computer: open them once in a program, and use them for all its nodes
/// and sessions.
///
/// The session listens to the devices while the node is in the patch. If one is unplugged, the
/// notes and pedals that were down on it are let go. A patch with another `config` hands it to the
/// connection, which lets those go too of each port that it closes, and the node stays. Other
/// `ports` make a new node. [`Event::MidiInput`](crate::Event::MidiInput) tells what happens to the
/// connection.
///
/// The distance between two messages stays as they were played, and does not depend on the size of
/// a block. Only messages that the system delivers more than 10 ms late, or more than a buffer of
/// the sound card if that is longer, are played as soon as they come. Without a sound card,
/// messages are not kept for later.
///
/// If too many messages come and one is lost, all notes and pedals that are down on its device are
/// let go if it could have been the end of one. No more than 128 notes of a device can sound at
/// once: the ones after them are not played, and count as [lost](MidiInputControls::losses). Two
/// devices that hold the same key of the same channel sound one key, and the first that lets it go
/// ends it.
///
/// Eight devices have a queue of their own into the node. From the ninth on, two share one:
/// unplugging either of them, or a lost message of either, ends the notes of both.
///
/// If the app also calls `connect_input` on these `ports` itself, its function must not use the
/// session or the controls of this node: they can wait for that function to return.
///
/// An [offline](crate::SessionBuilder::offline) session listens to no device.
///
/// # Examples
///
/// Playing a synthesizer with all keyboards that are plugged in:
///
/// ```no_run
/// use tutti_nodes_instrument::tutti_voice_allocation::VoiceConfig;
/// use tutti_nodes_instrument::{Instrument, InstrumentControls, MelodicPatch, SynthVoice};
/// use tutti_session::{
///     Key, MidiInputConfig, MidiInputControls, MidiPorts, Session, Speakers, midi_input, node,
///     wire,
/// };
///
/// const KEYBOARD: Key<MidiInputControls> = Key::new(1);
/// const SYNTH: Key<InstrumentControls> = Key::new(2);
///
/// # fn start(session: &Session) -> Result<(), Box<dyn std::error::Error>> {
/// let ports = MidiPorts::open()?;
/// session.patch((
///     midi_input(KEYBOARD, &ports, MidiInputConfig::default()),
///     node(SYNTH, VoiceConfig::default(), |config| {
///         let (voice, _) = SynthVoice::new();
///         Instrument::new(*config, MelodicPatch, voice)
///     }),
///     wire(KEYBOARD, SYNTH),
///     wire(SYNTH, Speakers),
/// ))?;
/// # Ok(())
/// # }
/// ```
pub fn midi_input<Id: NodeId>(
    key: Key<MidiInputControls, Id>,
    ports: &Ports,
    config: InputConfig,
) -> Patch<Id> {
    let settings = MidiInputSettings {
        id: key.id().clone(),
        config,
        ports: ports.clone(),
        node: Mutex::new(None),
    };
    Patch::with_node(key.id().clone(), settings, plan_node)
}

struct MidiInputSettings<Id> {
    id: Id,
    config: InputConfig,
    ports: Ports,
    /// What closes the connection with the node. The settings of a node that is kept share it.
    node: Mutex<Option<Arc<ConnectionCloser>>>,
}

impl<Id> PartialEq for MidiInputSettings<Id> {
    fn eq(&self, other: &Self) -> bool {
        (&self.config, &self.ports) == (&other.config, &other.ports)
    }
}

struct ConnectionCloser(NodeConnection<InputConnection>);

impl Drop for ConnectionCloser {
    fn drop(&mut self) {
        drop(self.0.remove());
    }
}

/// Keeps the running node for another config on the same ports, which only its connection has to
/// know.
fn plan_node<Id: NodeId>(
    settings: &MidiInputSettings<Id>,
    running: Option<RunningNode<'_>>,
    context: &NodeContext,
) -> Result<PlannedNode, PlanError> {
    let running =
        running.and_then(RunningNode::downcast::<MidiInputSettings<Id>, MidiInputControls>);
    if let Some((old, controls)) = running
        && old.ports == settings.ports
        // A connection that ended takes no other config.
        && !matches!(controls.state(), Some(MidiState::Ended(_)))
    {
        settings.node.lock().clone_from(&old.node.lock());
        let (controls, config) = (controls.clone(), settings.config.clone());
        return Ok(PlannedNode::Kept(Box::new(move || {
            controls.set_config(config);
            true
        })));
    }
    let (inlet, writers) = EventInlet::with_writers(WRITERS, CAPACITY);
    let receiver = Arc::new(Mutex::new(MessageReceiver {
        writers,
        transport: Arc::clone(&context.transport),
        timing: context.transport.input_timing(),
        ports: Vec::new(),
        lost: Losses::default(),
    }));
    let is_offline = context.config.mode() == RenderMode::Offline;
    let connection = if is_offline {
        NodeConnection::none()
    } else {
        NodeConnection::new()
    };
    let controls = MidiInputControls {
        connection: connection.clone(),
        config: Arc::new(Mutex::new(settings.config.clone())),
        receiver: Arc::clone(&receiver),
        transport: Arc::clone(&context.transport),
    };
    let built = BuiltNode::new(inlet, controls);
    if is_offline {
        return Ok(PlannedNode::New(built));
    }
    *settings.node.lock() = Some(Arc::new(ConnectionCloser(connection.clone())));
    let (ports, config) = (settings.ports.clone(), settings.config.clone());
    let (id, events) = (settings.id.clone(), event_sender::<Id>(context));
    Ok(PlannedNode::New(built.when_accepted(move || {
        // Held until the connection is there, so that who reads an event finds it.
        let connecting = Arc::new(Mutex::new(()));
        let held = connecting.lock();
        let gate = Arc::clone(&connecting);
        let new_connection = ports.connect_input(config, move |event| {
            // What the devices send is for the node alone.
            let is_told = !matches!(
                event,
                InputEvent::Received { .. } | InputEvent::PacketsLost { .. }
            );
            let told = is_told.then(|| event.clone());
            receiver.lock().receive(event);
            if let Some(event) = told {
                drop(gate.lock());
                let id = id.clone();
                events.send(&Event::MidiInput { id, event });
            }
        });
        let new_connection = Arc::new(new_connection);
        connection.set(&new_connection);
        // Before the connection can be dropped, as it is if the node is gone already: that
        // waits for the function, which may wait for this.
        drop(held);
    })))
}

/// The controls of a [`midi_input`]. It has no parameters, and says how the devices are.
#[derive(Clone)]
pub struct MidiInputControls {
    connection: NodeConnection<InputConnection>,
    /// What the last patch said.
    config: Arc<Mutex<InputConfig>>,
    receiver: Arc<Mutex<MessageReceiver>>,
    transport: Arc<SessionTransport>,
}

impl MidiInputControls {
    /// Returns where the connection of the node is: `None` if there is none, as in an
    /// [offline](crate::SessionBuilder::offline) session, once the session is closed, or once the
    /// node is out of the patch. Why one ended stays to be read.
    ///
    /// After the MIDI system has failed, open new [`MidiPorts`](crate::MidiPorts) and patch the
    /// node with them.
    #[must_use]
    pub fn state(&self) -> Option<MidiState> {
        self.connection
            .state(&self.transport, InputConnection::state)
    }

    /// Returns which devices the node listens to, as the last patch said.
    #[must_use]
    pub fn config(&self) -> InputConfig {
        self.config.lock().clone()
    }

    fn set_config(&self, config: InputConfig) {
        self.config.lock().clone_from(&config);
        if let Some(connection) = self.connection.get() {
            connection.set_config(config);
        }
    }

    /// Returns the ports that the node listens to now.
    #[must_use]
    pub fn open_ports(&self) -> Vec<Port> {
        let ports = self
            .connection
            .get()
            .map(|connection| connection.open_ports());
        ports.unwrap_or_default()
    }

    /// Returns the ports that could not be opened, such as one that another program uses, and why.
    /// They are tried again.
    #[must_use]
    pub fn ports_not_opened(&self) -> Vec<(Port, Error)> {
        let ports = self
            .connection
            .get()
            .map(|connection| connection.ports_not_opened());
        ports.unwrap_or_default()
    }

    /// Returns how many messages were lost, because too many came or the session had no sound card,
    /// and how many were played late.
    ///
    /// It counts from when the node was made, and only grows.
    #[must_use]
    pub fn losses(&self) -> Losses {
        let receiver = self.receiver.lock();
        let writers = receiver.writers.iter().map(EventInletWriter::losses);
        writers.fold(receiver.lost, |sum, losses| sum + losses)
    }
}

impl Controls for MidiInputControls {
    fn list(&self, _: &mut ParamList) {}
}

impl fmt::Debug for MidiInputControls {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MidiInputControls")
            .field("open_ports", &self.open_ports())
            .field("state", &self.state())
            .finish_non_exhaustive()
    }
}

/// Puts what the devices send into the queues of the node, on the thread that received it.
struct MessageReceiver {
    /// Each knows the notes and pedals that are down on what it has written, and ends them.
    writers: Vec<EventInletWriter>,
    transport: Arc<SessionTransport>,
    /// Says when to play a message, unless the session plays on no device.
    timing: Option<InputTiming>,
    /// Which writer each open port has.
    ports: Vec<(PortId, usize)>,
    lost: Losses,
}

impl MessageReceiver {
    fn receive(&mut self, event: InputEvent) {
        match event {
            InputEvent::Opened(port) => {
                let writer = self.find_free_writer();
                self.ports.push((port.id, writer));
            }
            InputEvent::Received {
                port, packet, at, ..
            } => self.play(port, packet, at),
            // The end of a note can have been among them.
            InputEvent::PacketsLost { port, losses, .. } => {
                self.lost += losses;
                self.end_notes(port);
            }
            InputEvent::Closed { port, .. } => {
                self.end_notes(port.id);
                self.ports.retain(|(id, _)| *id != port.id);
            }
            _ => {}
        }
    }

    /// Returns a writer that no open port has, or else one that the fewest have.
    fn find_free_writer(&self) -> usize {
        let count_ports = |writer: &usize| {
            let ports = self.ports.iter();
            ports.filter(|(_, taken)| taken == writer).count()
        };
        (0..self.writers.len())
            .min_by_key(count_ports)
            .expect("there is at least one")
    }

    fn play(&mut self, port: PortId, packet: Ump, at: Instant) {
        let latency = self.transport.graph_latency();
        let timing = self.timing.as_mut();
        let frame = timing.and_then(|timing| timing.frame(at, latency));
        let writer = self.find_writer(port);
        let is_sent = match (frame, writer) {
            (Some(frame), Some(writer)) => writer.push(frame, packet).is_ok(),
            _ => false,
        };
        if !is_sent {
            self.lost += Losses::lost(1);
            if may_end_a_note(packet) {
                self.end_notes(port);
            }
        }
    }

    fn find_writer(&mut self, port: PortId) -> Option<&mut EventInletWriter> {
        let (_, writer) = *self.ports.iter().find(|(id, _)| *id == port)?;
        self.writers.get_mut(writer)
    }

    /// Lets go the notes and pedals of the port, and of those that share its writer.
    fn end_notes(&mut self, port: PortId) {
        let frame = self.next_open_frame();
        if let Some(writer) = self.find_writer(port) {
            writer.end_notes(frame);
        }
    }

    fn next_open_frame(&mut self) -> Frame {
        let latency = self.transport.graph_latency();
        match &mut self.timing {
            Some(timing) => timing.earliest_frame(latency),
            None => self.transport.next_open_frame(),
        }
    }
}
